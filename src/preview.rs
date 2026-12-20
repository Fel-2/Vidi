use crate::app::{App, AppEvent, GraphicsProtocol, ListScreen, PreviewEntry, Screen};
use crate::config;
use crate::models::{ItemData, Video};

pub fn trigger_preview_for_selected(app: &mut App, ls: &ListScreen) {
    let filtered = ls.filtered_items();
    if ls.selected >= filtered.len() {
        return;
    }
    match &filtered[ls.selected].data {
        ItemData::Video(ref v) => trigger_preview(app, v),
        ItemData::TwitchStream(ref s) if s.is_live => {
            let cache_key = format!("twitch_{}", s.login);
            let url = format!(
                "https://static-cdn.jtvnw.net/previews-ttv/live_user_{}-640x360.jpg",
                s.login
            );
            trigger_preview_raw(app, cache_key, url);
        }
        ItemData::TwitchVod(ref v) if !v.thumbnail.is_empty() => {
            let cache_key = format!("twitchvod_{}", v.id);
            trigger_preview_raw(app, cache_key, v.thumbnail.clone());
        }
        ItemData::TwitchGame(ref g) if !g.box_art.is_empty() => {
            trigger_preview_raw(app, twitch_game_cache_key(&g.name), g.box_art.clone());
        }
        ItemData::KickStream(ref s) => {
            let image = if s.is_live && !s.thumbnail.is_empty() {
                Some(s.thumbnail.clone())
            } else if !s.avatar.is_empty() {
                Some(s.avatar.clone())
            } else {
                None
            };
            if let Some(url) = image {
                trigger_preview_raw(app, kick_stream_cache_key(&s.slug), url);
            }
        }
        ItemData::KickVod(ref v) if !v.thumbnail.is_empty() => {
            trigger_preview_raw(app, kick_vod_cache_key(&v.id), v.thumbnail.clone());
        }
        ItemData::Channel(ref c) => match c.avatar {
            Some(ref url) => trigger_preview_raw(app, channel_cache_key(&c.url), url.clone()),
            None => trigger_channel_preview(app, &c.url),
        },
        _ => {}
    }
}

pub fn twitch_game_cache_key(name: &str) -> String {
    format!("twitchgame_{}", sanitize(name))
}

pub fn kick_stream_cache_key(slug: &str) -> String {
    format!("kick_{}", sanitize(slug))
}

pub fn kick_vod_cache_key(id: &str) -> String {
    format!("kickvod_{}", sanitize(id))
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

pub fn channel_cache_key(channel_url: &str) -> String {
    let trimmed = channel_url.trim_end_matches('/');
    let host = trimmed
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or_default();
    let name = trimmed.rsplit('/').next().unwrap_or(channel_url);
    let id: String = format!("{}_{}", host, name)
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '@' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    format!("channel_{}", id)
}

fn trigger_channel_preview(app: &mut App, channel_url: &str) {
    if !crate::player::is_youtube_url(channel_url) {
        return;
    }
    let cache_key = channel_cache_key(channel_url);
    if !should_fetch(app, &cache_key) {
        return;
    }
    app.preview_cache.insert(
        cache_key.clone(),
        PreviewEntry {
            ready: false,
            retry_at: None,
        },
    );
    let tx = app.tx.clone();
    let cache_dir = config::youtube_preview_cache_dir();
    let channel_url = channel_url.to_string();
    tokio::spawn(async move {
        let Some(avatar_url) = crate::youtube::channel_avatar_url(&channel_url).await else {
            let _ = tx.send(AppEvent::PreviewFailed {
                video_id: cache_key,
            });
            return;
        };
        let ready = fetch_thumbnail(&cache_key, &avatar_url, &cache_dir).await;
        let _ = tx.send(if ready {
            AppEvent::PreviewReady {
                video_id: cache_key,
            }
        } else {
            AppEvent::PreviewFailed {
                video_id: cache_key,
            }
        });
    });
}

pub fn trigger_preview(app: &mut App, video: &Video) {
    if video.thumbnail.is_empty() || !should_fetch(app, &video.id) {
        return;
    }
    app.preview_cache.insert(
        video.id.clone(),
        PreviewEntry {
            ready: false,
            retry_at: None,
        },
    );
    let tx = app.tx.clone();
    let video_id = video.id.clone();
    let thumbnail_url = video.thumbnail.clone();
    let cache_dir = config::youtube_preview_cache_dir();
    tokio::spawn(async move {
        let ready = fetch_thumbnail(&video_id, &thumbnail_url, &cache_dir).await;
        let _ = tx.send(if ready {
            AppEvent::PreviewReady { video_id }
        } else {
            AppEvent::PreviewFailed { video_id }
        });
    });
}

pub fn trigger_preview_raw(app: &mut App, cache_key: String, thumbnail_url: String) {
    if !should_fetch(app, &cache_key) {
        return;
    }
    app.preview_cache.insert(
        cache_key.clone(),
        PreviewEntry {
            ready: false,
            retry_at: None,
        },
    );
    let tx = app.tx.clone();
    let cache_dir = config::youtube_preview_cache_dir();
    tokio::spawn(async move {
        let ready = fetch_thumbnail(&cache_key, &thumbnail_url, &cache_dir).await;
        let _ = tx.send(if ready {
            AppEvent::PreviewReady {
                video_id: cache_key,
            }
        } else {
            AppEvent::PreviewFailed {
                video_id: cache_key,
            }
        });
    });
}

const PLACEHOLDER_DIMS: (u32, u32) = (120, 90);

pub const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);

const CACHE_MAX_BYTES: u64 = 128 * 1024 * 1024;
const CACHE_MAX_FILES: usize = 500;
const CACHE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 86400);

const CACHE_EXT: &str = "png";

const MAX_STORED_EDGE: u32 = 640;

fn cache_path(dir: &std::path::Path, key: &str) -> std::path::PathBuf {
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let safe = if safe.is_empty() {
        "preview".to_string()
    } else {
        safe
    };
    dir.join(format!("{}.{}", safe, CACHE_EXT))
}

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

fn private_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            let seg = ip.segments();
            ip.is_loopback()
                || ip.is_unspecified()
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

fn allowed_thumbnail_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    !private_host(host)
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

fn downscale(img: &image::DynamicImage) -> image::DynamicImage {
    if img.width() <= MAX_STORED_EDGE && img.height() <= MAX_STORED_EDGE {
        return img.clone();
    }
    img.thumbnail(MAX_STORED_EDGE, MAX_STORED_EDGE)
}

fn encode_png(img: &image::DynamicImage) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;

    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    PngEncoder::new_with_quality(
        &mut std::io::Cursor::new(&mut out),
        CompressionType::Best,
        FilterType::Paeth,
    )
    .write_image(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )
    .ok()?;
    Some(out)
}

pub fn image_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

pub fn prune_thumbnail_cache(dir: &std::path::Path) -> (usize, u64) {
    prune_with(dir, CACHE_MAX_AGE, CACHE_MAX_FILES, CACHE_MAX_BYTES)
}

fn prune_with(
    dir: &std::path::Path,
    max_age: std::time::Duration,
    max_files: usize,
    max_bytes: u64,
) -> (usize, u64) {
    let mut entries: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for e in rd.flatten() {
        match e.path().extension().and_then(|x| x.to_str()) {
            Some(CACHE_EXT) => {}
            _ => continue,
        }
        if let Ok(md) = e.metadata() {
            let mtime = md.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            entries.push((mtime, md.len(), e.path()));
        }
    }
    entries.sort_by_key(|(mtime, _, _)| *mtime);

    let now = std::time::SystemTime::now();
    let mut gone = vec![false; entries.len()];
    let (mut removed, mut freed) = (0usize, 0u64);
    let (mut live, mut total) = (
        entries.len(),
        entries.iter().map(|(_, l, _)| *l).sum::<u64>(),
    );

    for (i, (mtime, len, path)) in entries.iter().enumerate() {
        if now.duration_since(*mtime).unwrap_or_default() < max_age {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            gone[i] = true;
            removed += 1;
            freed += *len;
            live -= 1;
            total = total.saturating_sub(*len);
        }
    }

    for i in 0..entries.len() {
        if live <= max_files && total <= max_bytes {
            break;
        }
        if gone[i] {
            continue;
        }
        let (_, len, path) = &entries[i];
        if std::fs::remove_file(path).is_ok() {
            removed += 1;
            freed += *len;
            live -= 1;
            total = total.saturating_sub(*len);
        }
    }

    (removed, freed)
}

fn should_fetch(app: &App, key: &str) -> bool {
    match app.preview_cache.get(key) {
        None => true,
        Some(e) if e.ready => false,
        Some(e) => match e.retry_at {
            None => false,
            Some(at) => std::time::Instant::now() >= at,
        },
    }
}

fn thumbnail_candidates(url: &str) -> Vec<String> {
    let mut out = vec![url.to_string()];
    let Some((id, _)) = url
        .strip_prefix("https://i.ytimg.com/vi/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return out;
    };
    if id.is_empty() {
        return out;
    }
    for name in [
        "maxresdefault.jpg",
        "hq720.jpg",
        "hqdefault.jpg",
        "mqdefault.jpg",
    ] {
        let candidate = format!("https://i.ytimg.com/vi/{}/{}", id, name);
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

fn cached_thumbnail_is_real(path: &std::path::Path) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => matches!(image_dims(&bytes), Some(d) if d != PLACEHOLDER_DIMS),
        Err(_) => false,
    }
}

async fn download_image(url: &str, dest: &std::path::Path) -> bool {
    if !allowed_thumbnail_url(url) {
        return false;
    }
    let Ok(mut resp) = crate::innertube::http_client().get(url).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    if resp
        .content_length()
        .is_some_and(|len| len as usize > MAX_IMAGE_BYTES)
    {
        return false;
    }
    let mut bytes = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                    return false;
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => return false,
        }
    }
    let Some((w, h)) = image_dims(&bytes) else {
        return false;
    };
    if (w, h) == PLACEHOLDER_DIMS {
        return false;
    }

    let payload = if is_png(&bytes) && w <= MAX_STORED_EDGE && h <= MAX_STORED_EDGE {
        bytes.to_vec()
    } else {
        let Ok(img) = image::load_from_memory(&bytes) else {
            return false;
        };
        let Some(png) = encode_png(&downscale(&img)) else {
            return false;
        };
        png
    };

    tokio::fs::write(dest, &payload).await.is_ok() && dest.exists()
}

async fn fetch_thumbnail(video_id: &str, thumbnail_url: &str, cache_dir: &std::path::Path) -> bool {
    let _ = tokio::fs::create_dir_all(cache_dir).await;
    let img_path = cache_path(cache_dir, video_id);
    if cached_thumbnail_is_real(&img_path) {
        return true;
    }
    for url in thumbnail_candidates(thumbnail_url) {
        if download_image(&url, &img_path).await {
            return true;
        }
    }
    false
}

fn selected_video_id(app: &App) -> Option<String> {
    if let Screen::List(ref ls) = app.current_screen() {
        let filtered = ls.filtered_items();
        if let Some(item) = filtered.get(ls.selected) {
            return match &item.data {
                ItemData::Video(v) => Some(v.id.clone()),
                ItemData::TwitchStream(s) if s.is_live => Some(format!("twitch_{}", s.login)),
                ItemData::TwitchVod(v) if !v.thumbnail.is_empty() => {
                    Some(format!("twitchvod_{}", v.id))
                }
                ItemData::TwitchGame(g) if !g.box_art.is_empty() => {
                    Some(twitch_game_cache_key(&g.name))
                }
                ItemData::KickStream(s) => {
                    let image = (s.is_live && !s.thumbnail.is_empty()) || !s.avatar.is_empty();
                    image.then(|| kick_stream_cache_key(&s.slug))
                }
                ItemData::KickVod(v) if !v.thumbnail.is_empty() => Some(kick_vod_cache_key(&v.id)),
                ItemData::Channel(c) => Some(channel_cache_key(&c.url)),
                _ => None,
            };
        }
    }
    None
}

fn image_aspect_fit(bytes: &[u8], max_c: u16, max_r: u16) -> (u16, u16) {
    let (img_w, img_h) = match image_dims(bytes) {
        Some((w, h)) => (w as f32, h as f32),
        None => (16.0, 9.0),
    };

    let cols_per_row = (img_w / img_h) * 2.0;

    let c_from_r = (max_r as f32 * cols_per_row).round() as u16;
    let r_from_c = (max_c as f32 / cols_per_row).round() as u16;

    if c_from_r <= max_c {
        (c_from_r.max(1), max_r.max(1))
    } else {
        (max_c.max(1), r_from_c.max(1))
    }
}

pub fn kitty_update_display(app: &mut App) {
    if app.graphics == GraphicsProtocol::None {
        return;
    }

    let selected_id = selected_video_id(app);

    let Some(ref video_id) = selected_id else {
        if app.kitty_displayed.is_some() {
            clear_preview(app);
            app.kitty_displayed = None;
        }
        return;
    };

    if app.kitty_displayed.as_deref() == Some(video_id.as_str()) {
        return;
    }

    clear_preview(app);
    app.kitty_displayed = None;

    let Some(entry) = app.preview_cache.get(video_id) else {
        return;
    };
    if !entry.ready {
        return;
    }

    let Some((tx, ty, tw, th)) = app.preview_thumb_area else {
        return;
    };

    let img_path = cache_path(&config::youtube_preview_cache_dir(), video_id);
    if !img_path.exists() {
        app.preview_cache.remove(video_id);
        return;
    }

    let Ok(bytes) = std::fs::read(&img_path) else {
        return;
    };

    let (display_c, display_r) = image_aspect_fit(&bytes, tw, th);

    match app.graphics {
        GraphicsProtocol::Kitty => emit_kitty_image(&bytes, tx, ty, display_c, display_r),
        GraphicsProtocol::ITerm2 => emit_iterm2_image(&bytes, tx, ty, display_c, display_r),
        GraphicsProtocol::None => return,
    }

    app.kitty_displayed = Some(video_id.clone());
}

fn emit_kitty_image(bytes: &[u8], tx: u16, ty: u16, display_c: u16, display_r: u16) {
    use base64::Engine;
    use std::io::Write;

    let data_b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    let b64_bytes = data_b64.as_bytes();

    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "\x1b[{};{}H", ty + 1, tx + 1);

    const CHUNK: usize = 4096;
    let num_chunks = (b64_bytes.len() + CHUNK - 1).max(1) / CHUNK;
    for (i, chunk) in b64_bytes.chunks(CHUNK).enumerate() {
        let m = if i + 1 < num_chunks { 1 } else { 0 };
        let s = std::str::from_utf8(chunk).unwrap_or("");
        if i == 0 {
            let _ = write!(
                stdout,
                "\x1b_Ga=T,i=1,t=d,f=100,c={},r={},q=2,m={};{}\x1b\\",
                display_c, display_r, m, s
            );
        } else {
            let _ = write!(stdout, "\x1b_Gm={};{}\x1b\\", m, s);
        }
    }
    let _ = stdout.flush();
}

fn emit_iterm2_image(bytes: &[u8], tx: u16, ty: u16, display_c: u16, display_r: u16) {
    use base64::Engine;
    use std::io::Write;

    let data_b64 = base64::engine::general_purpose::STANDARD.encode(bytes);

    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "\x1b[{};{}H", ty + 1, tx + 1);
    let _ = write!(
        stdout,
        "\x1b]1337;File=inline=1;width={};height={};preserveAspectRatio=1;size={}:{}\x07",
        display_c,
        display_r,
        bytes.len(),
        data_b64
    );
    let _ = stdout.flush();
}

fn clear_preview(app: &App) {
    use std::io::Write;

    let mut stdout = std::io::stdout();
    match app.graphics {
        GraphicsProtocol::Kitty => {
            let _ = write!(stdout, "\x1b_Ga=d,d=a,q=2\x1b\\");
        }
        GraphicsProtocol::ITerm2 => {
            if let Some((tx, ty, tw, th)) = app.preview_thumb_area {
                let blank = " ".repeat(tw as usize);
                for row in 0..th {
                    let _ = write!(stdout, "\x1b[{};{}H{}", ty + row + 1, tx + 1, blank);
                }
            }
        }
        GraphicsProtocol::None => {}
    }
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_keep_requested_url_first_then_ytimg_fallbacks() {
        let c = thumbnail_candidates("https://i.ytimg.com/vi/dQw4w9WgXcQ/hq720.jpg");
        assert_eq!(c[0], "https://i.ytimg.com/vi/dQw4w9WgXcQ/hq720.jpg");
        assert_eq!(c[1], "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg");
        assert!(c.contains(&"https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_string()));
        assert!(c.contains(&"https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg".to_string()));
    }

    #[test]
    fn candidates_are_deduplicated() {
        let c = thumbnail_candidates("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg");
        assert_eq!(c.len(), 4);
        let mut sorted = c.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), c.len());
    }

    #[test]
    fn candidates_for_non_youtube_urls_are_untouched() {
        let url = "https://static-cdn.jtvnw.net/previews-ttv/live_user_x-640x360.jpg";
        assert_eq!(thumbnail_candidates(url), vec![url]);
        assert_eq!(thumbnail_candidates("not a url"), vec!["not a url"]);
    }

    #[test]
    fn candidates_skip_ytimg_urls_without_an_id() {
        assert_eq!(
            thumbnail_candidates("https://i.ytimg.com/vi//hq.jpg").len(),
            1
        );
    }

    fn app_with(entry: Option<PreviewEntry>) -> App {
        let mut app = App::new(config::Config::default());
        if let Some(e) = entry {
            app.preview_cache.insert("k".to_string(), e);
        }
        app
    }

    #[test]
    fn fetch_is_skipped_while_in_flight_or_ready() {
        assert!(should_fetch(&app_with(None), "k"));
        assert!(!should_fetch(
            &app_with(Some(PreviewEntry {
                ready: false,
                retry_at: None
            })),
            "k"
        ));
        assert!(!should_fetch(
            &app_with(Some(PreviewEntry {
                ready: true,
                retry_at: None
            })),
            "k"
        ));
    }

    #[test]
    fn fetch_is_blocked_until_the_backoff_expires() {
        let cooling = app_with(Some(PreviewEntry {
            ready: false,
            retry_at: Some(std::time::Instant::now() + RETRY_BACKOFF),
        }));
        assert!(!should_fetch(&cooling, "k"));

        let elapsed = app_with(Some(PreviewEntry {
            ready: false,
            retry_at: Some(std::time::Instant::now() - RETRY_BACKOFF),
        }));
        assert!(should_fetch(&elapsed, "k"), "expired backoff must retry");
    }

    fn seed(dir: &std::path::Path, n: usize) {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]));
        for i in 0..n {
            img.save(dir.join(format!("f{:02}.png", i))).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn survivors(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    const FOREVER: std::time::Duration = std::time::Duration::from_secs(100 * 365 * 86400);

    #[test]
    fn prune_respects_the_file_count_cap_and_keeps_the_newest() {
        let dir = std::env::temp_dir().join("vidi-prune-count");
        seed(&dir, 12);
        let (removed, freed) = prune_with(&dir, FOREVER, 5, u64::MAX);
        assert_eq!(removed, 7);
        assert!(freed > 0);
        let left = survivors(&dir);
        assert_eq!(left.len(), 5);
        assert_eq!(
            left,
            vec!["f07.png", "f08.png", "f09.png", "f10.png", "f11.png"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_respects_the_byte_cap() {
        let dir = std::env::temp_dir().join("vidi-prune-bytes");
        seed(&dir, 10);
        let one = std::fs::metadata(dir.join("f00.png")).unwrap().len();
        let (removed, freed) = prune_with(&dir, FOREVER, usize::MAX, one * 4);
        assert!(removed >= 5, "pruned {removed}");
        assert!(freed >= one * 5);
        let left = survivors(&dir);
        assert!(left.len() <= 5, "left {}", left.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_drops_everything_past_the_age_cap() {
        let dir = std::env::temp_dir().join("vidi-prune-age");
        seed(&dir, 4);
        let (removed, _) = prune_with(&dir, std::time::Duration::ZERO, usize::MAX, u64::MAX);
        assert_eq!(removed, 4);
        assert!(survivors(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_keeps_a_small_fresh_cache_intact() {
        let dir = std::env::temp_dir().join("vidi-prune-noop");
        seed(&dir, 5);
        std::fs::write(dir.join("notes.txt"), b"unrelated").unwrap();
        let (removed, freed) = prune_with(&dir, FOREVER, 100, u64::MAX);
        assert_eq!((removed, freed), (0, 0));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 6, "txt untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_on_a_missing_dir_is_a_noop() {
        assert_eq!(
            prune_with(
                &std::env::temp_dir().join("vidi-prune-absent"),
                FOREVER,
                0,
                0
            ),
            (0, 0)
        );
    }

    pub(super) fn encode(w: u32, h: u32, fmt: image::ImageFormat) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::new_rgb8(w, h)
            .write_to(&mut std::io::Cursor::new(&mut out), fmt)
            .unwrap();
        out
    }

    #[test]
    fn dims_are_read_from_jpeg_png_and_webp() {
        for fmt in [
            image::ImageFormat::Jpeg,
            image::ImageFormat::Png,
            image::ImageFormat::WebP,
        ] {
            assert_eq!(
                image_dims(&encode(1280, 720, fmt)),
                Some((1280, 720)),
                "{:?}",
                fmt
            );
        }
    }

    #[test]
    fn dims_reject_non_images_and_empty_input() {
        assert_eq!(image_dims(b"not an image at all"), None);
        assert_eq!(image_dims(&[]), None);
    }

    #[test]
    fn aspect_fit_uses_real_dimensions_not_a_png_header() {
        let jpeg = encode(1280, 720, image::ImageFormat::Jpeg);
        assert_eq!(
            image_aspect_fit(&jpeg, 40, 10),
            image_aspect_fit(&encode(1280, 720, image::ImageFormat::Png), 40, 10)
        );
        let tall = encode(480, 640, image::ImageFormat::Jpeg);
        let (c, r) = image_aspect_fit(&tall, 40, 10);
        assert!(
            (1..=40).contains(&c) && (1..=10).contains(&r),
            "{}x{}",
            c,
            r
        );
    }

    #[test]
    fn aspect_fit_falls_back_to_16_9_for_unreadable_data() {
        assert_eq!(image_aspect_fit(b"garbage", 40, 8), (28, 8));
        assert_eq!(
            image_aspect_fit(b"", 40, 8),
            image_aspect_fit(&encode(1280, 720, image::ImageFormat::Jpeg), 40, 8)
        );
    }

    #[test]
    fn cached_placeholder_is_rejected_so_it_gets_refetched() {
        for (tag, fmt) in [
            ("jpg", image::ImageFormat::Jpeg),
            ("png", image::ImageFormat::Png),
        ] {
            let p =
                std::env::temp_dir().join(format!("vidi-preview-test-ph-{}.{}", tag, CACHE_EXT));
            std::fs::write(&p, encode(PLACEHOLDER_DIMS.0, PLACEHOLDER_DIMS.1, fmt)).unwrap();
            assert!(!cached_thumbnail_is_real(&p), "{}", tag);
            let _ = std::fs::remove_file(&p);
        }
    }

    #[test]
    fn cached_real_thumbnail_is_accepted() {
        let p = std::env::temp_dir().join(format!("vidi-preview-test-real.{}", CACHE_EXT));
        std::fs::write(&p, encode(1280, 720, image::ImageFormat::Jpeg)).unwrap();
        assert!(cached_thumbnail_is_real(&p));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn missing_and_corrupt_cache_entries_are_rejected() {
        assert!(!cached_thumbnail_is_real(
            &std::env::temp_dir().join("vidi-does-not-exist.img")
        ));
        let junk = std::env::temp_dir().join(format!("vidi-preview-test-junk.{}", CACHE_EXT));
        std::fs::write(&junk, b"not an image at all, definitely not").unwrap();
        assert!(!cached_thumbnail_is_real(&junk));
        let _ = std::fs::remove_file(&junk);
    }

    #[test]
    fn prune_ignores_non_cache_files() {
        let dir = std::env::temp_dir().join("vidi-prune-legacy");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("a.{}", CACHE_EXT)), b"x").unwrap();
        std::fs::write(dir.join("keep.txt"), b"z").unwrap();
        std::fs::write(dir.join("notes.md"), b"z").unwrap();
        let (removed, _) = prune_with(&dir, FOREVER, 0, 0);
        assert_eq!(removed, 1, "only the .png is a cache entry");
        assert!(dir.join("keep.txt").exists());
        assert!(dir.join("notes.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoded_pngs_are_capped_to_the_stored_edge() {
        let big = image::DynamicImage::new_rgb8(1280, 720);
        let out = encode_png(&downscale(&big)).unwrap();
        assert!(is_png(&out));
        assert_eq!(image_dims(&out), Some((640, 360)));
    }

    #[test]
    fn downscaling_never_upscales_a_small_source() {
        let small = image::DynamicImage::new_rgb8(320, 180);
        let out = encode_png(&downscale(&small)).unwrap();
        assert_eq!(image_dims(&out), Some((320, 180)));
    }

    #[test]
    fn downscaling_preserves_portrait_aspect() {
        let tall = image::DynamicImage::new_rgb8(1080, 1920);
        let out = encode_png(&downscale(&tall)).unwrap();
        assert_eq!(image_dims(&out), Some((360, 640)));
    }

    #[test]
    fn encoded_png_is_much_smaller_than_the_full_size_original() {
        let mut img = image::RgbImage::new(1280, 720);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 251) as u8, (y % 253) as u8, ((x ^ y) % 247) as u8]);
        }
        let big = image::DynamicImage::ImageRgb8(img);
        let full = encode_png(&big).unwrap();
        let capped = encode_png(&downscale(&big)).unwrap();
        assert!(
            capped.len() * 2 < full.len(),
            "capped {} should be well under full {}",
            capped.len(),
            full.len()
        );
    }

    #[test]
    fn is_png_only_matches_png() {
        assert!(is_png(&encode(4, 4, image::ImageFormat::Png)));
        assert!(!is_png(&encode(4, 4, image::ImageFormat::Jpeg)));
        assert!(!is_png(b""));
    }
}

#[cfg(test)]
mod net {
    use super::tests::encode;
    use super::*;

    #[tokio::test]
    #[ignore = "needs network"]
    async fn fetch_smoke() {
        let dir = std::env::temp_dir().join("vidi-preview-net");
        let _ = tokio::fs::create_dir_all(&dir).await;

        let key = "fallback-probe";
        let dest = cache_path(&dir, key);
        let _ = tokio::fs::remove_file(&dest).await;
        assert!(
            fetch_thumbnail(
                key,
                "https://i.ytimg.com/vi/jNQXAC9IVRw/maxresdefault.jpg",
                &dir
            )
            .await,
            "fallback chain should reach hqdefault"
        );
        assert!(cached_thumbnail_is_real(&dest));
        assert_ne!(
            image_dims(&std::fs::read(&dest).unwrap()),
            Some(PLACEHOLDER_DIMS),
            "placeholder must never be cached"
        );

        let key = "no-such-video";
        let dest = cache_path(&dir, key);
        let _ = tokio::fs::remove_file(&dest).await;
        assert!(
            !fetch_thumbnail(
                key,
                "https://i.ytimg.com/vi/aaaaaaaaaaa/maxresdefault.jpg",
                &dir
            )
            .await,
            "a video with no thumbnail must not report success"
        );
        assert!(
            !cached_thumbnail_is_real(&dest),
            "nothing decodable should have been written"
        );

        let key = "stale-placeholder";
        let dest = cache_path(&dir, key);
        std::fs::write(
            &dest,
            encode(
                PLACEHOLDER_DIMS.0,
                PLACEHOLDER_DIMS.1,
                image::ImageFormat::Jpeg,
            ),
        )
        .unwrap();
        assert!(!cached_thumbnail_is_real(&dest));
        assert!(
            fetch_thumbnail(
                key,
                "https://i.ytimg.com/vi/jNQXAC9IVRw/maxresdefault.jpg",
                &dir
            )
            .await
        );
        assert!(
            cached_thumbnail_is_real(&dest),
            "stale placeholder should have been refetched"
        );

        let key = "raw-probe";
        let dest = cache_path(&dir, key);
        let _ = tokio::fs::remove_file(&dest).await;
        let url = "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg";
        assert!(fetch_thumbnail(key, url, &dir).await, "fetch failed");
        let stored = std::fs::read(&dest).unwrap();
        assert!(is_png(&stored), "these terminals only accept PNG");
        assert_eq!(
            image_dims(&stored),
            Some((MAX_STORED_EDGE, 360)),
            "16:9 capped to the longest edge"
        );
        let served = crate::innertube::http_client()
            .get(url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let full = encode_png(&image::load_from_memory(&served).unwrap()).unwrap();
        println!(
            "NET  source {} KiB -> stored {} KiB (full-size PNG would be {} KiB)",
            served.len() / 1024,
            stored.len() / 1024,
            full.len() / 1024
        );
        assert!(
            stored.len() * 2 < full.len(),
            "downscaled PNG {} should be well under full-size PNG {}",
            stored.len(),
            full.len()
        );
    }
}
