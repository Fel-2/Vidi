use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::models::{Channel, Video};

const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";
const CLIENT_VERSION: &str = "2.20250520.01.00";

pub(crate) fn http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .http1_only()
            .pool_max_idle_per_host(32)
            .timeout(std::time::Duration::from_secs(20))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36")
            .build()
            .expect("reqwest client")
    })
}

fn client_context() -> Value {
    json!({
        "client": {
            "clientName": "WEB",
            "clientVersion": CLIENT_VERSION,
            "hl": "en",
            "gl": "US",
        }
    })
}

const DIRECT_WEB_UA: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const IOS_PRODUCER_UA: &str =
    "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
const VISIONOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

#[derive(Debug)]
pub(crate) struct DirectStream {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub video_content_type: String,
    pub audio_content_type: Option<String>,
    pub video_length: Option<u64>,
    pub audio_length: Option<u64>,
    pub user_agent: String,
}

struct ClientProfile {
    client_name: &'static str,
    client_version: &'static str,
    client_number: &'static str,
    user_agent: &'static str,
}

const VISIONOS_PROFILE: ClientProfile = ClientProfile {
    client_name: "VISIONOS",
    client_version: "1.02",
    client_number: "101",
    user_agent: VISIONOS_UA,
};

const IOS_PRODUCER_PROFILE: ClientProfile = ClientProfile {
    client_name: "IOS_PRODUCER",
    client_version: "0.147.945",
    client_number: "92",
    user_agent: IOS_PRODUCER_UA,
};

fn direct_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .http1_only()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("reqwest client")
    })
}

fn find_matching_brace(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn extract_ytcfg(html: &str) -> Value {
    let mut merged = serde_json::Map::new();
    let mut offset = 0;
    while let Some(pos) = html[offset..].find("ytcfg.set(") {
        let start = offset + pos + "ytcfg.set(".len();
        let bytes = html.as_bytes();
        let mut i = start;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'{' {
            if let Some(end) = find_matching_brace(html, i) {
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&html[i..=end]) {
                    for (k, v) in map {
                        merged.insert(k, v);
                    }
                }
                offset = end + 1;
                continue;
            }
        }
        offset = start;
    }
    Value::Object(merged)
}

fn find_number_after(html: &str, needle: &str) -> Option<u64> {
    let idx = html.find(needle)? + needle.len();
    let rest = html[idx..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn find_json_string(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let idx = html.find(&needle)? + needle.len();
    let end = html[idx..].find('"')?;
    Some(html[idx..idx + end].to_string())
}

fn collect_cookies(resp: &reqwest::Response) -> String {
    let mut parts = Vec::new();
    for value in resp.headers().get_all("set-cookie").iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        let pair = text.split(';').next().unwrap_or("").trim();
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if !name.is_empty() && !value.is_empty() {
            parts.push(format!("{name}={value}"));
        }
    }
    parts.join("; ")
}

fn random_cpn() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ ((std::process::id() as u64) << 32);
    (0..16)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ALPHABET[(x as usize + i) % ALPHABET.len()] as char
        })
        .collect()
}

#[derive(Clone)]
struct PlayerSession {
    api_key: String,
    visitor_data: String,
    sts: u64,
    cookies: String,
}

struct CachedSession {
    session: PlayerSession,
    fetched: std::time::Instant,
}

const SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(300);

static SESSION_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedSession>>> =
    std::sync::OnceLock::new();

async fn cached_player_session(refresh: bool) -> Result<PlayerSession> {
    let cache = SESSION_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if !refresh {
        if let Ok(guard) = cache.lock() {
            if let Some(cached) = guard.as_ref() {
                if cached.fetched.elapsed() < SESSION_TTL {
                    return Ok(cached.session.clone());
                }
            }
        }
    }
    let session = fetch_player_session().await?;
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedSession {
            session: session.clone(),
            fetched: std::time::Instant::now(),
        });
    }
    Ok(session)
}

async fn fetch_player_session() -> Result<PlayerSession> {
    let resp = direct_http_client()
        .get("https://www.youtube.com/")
        .header(reqwest::header::USER_AGENT, DIRECT_WEB_UA)
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US")
        .header(reqwest::header::COOKIE, "PREF=hl=en&gl=US")
        .send()
        .await
        .context("YouTube homepage request failed")?;
    if !resp.status().is_success() {
        anyhow::bail!("YouTube homepage returned HTTP {}", resp.status());
    }
    let cookies = collect_cookies(&resp);
    let html = resp.text().await.context("reading YouTube homepage")?;
    let cfg = extract_ytcfg(&html);
    let api_key = cfg
        .get("INNERTUBE_API_KEY")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| find_json_string(&html, "INNERTUBE_API_KEY"))
        .context("YouTube homepage did not expose an API key")?;
    let visitor_data = cfg
        .get("VISITOR_DATA")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            cfg.pointer("/INNERTUBE_CONTEXT/client/visitorData")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| find_json_string(&html, "VISITOR_DATA"))
        .context("YouTube homepage did not expose visitor data")?;
    let sts = cfg
        .get("STS")
        .and_then(Value::as_u64)
        .or_else(|| {
            cfg.get("STS")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
        })
        .or_else(|| find_number_after(&html, "\"STS\":"))
        .context("YouTube homepage did not expose a signature timestamp")?;
    Ok(PlayerSession {
        api_key,
        visitor_data,
        sts,
        cookies,
    })
}

fn height_limit(quality: &str) -> Option<u64> {
    let q = quality.trim();
    if q.is_empty() || q.eq_ignore_ascii_case("best") {
        return None;
    }
    let digits: String = q.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn format_content_type(format: &Value) -> String {
    format
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .trim()
        .to_string()
}

fn format_length(format: &Value) -> Option<u64> {
    format.get("contentLength").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

pub(crate) fn parse_direct_stream(
    data: &Value,
    quality: &str,
    user_agent: &str,
) -> Result<DirectStream> {
    let status = data
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if status != "OK" {
        let reason = data
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown reason");
        anyhow::bail!("YouTube returned {}: {}", status, reason);
    }
    let adaptive = data
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let muxed = data
        .pointer("/streamingData/formats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let limit = height_limit(quality);
    let mut best_video: Option<(String, u64, u64, u64, String, Option<u64>)> = None;
    for format in adaptive.iter().chain(muxed.iter()) {
        let Some(mime) = format.get("mimeType").and_then(Value::as_str) else {
            continue;
        };
        if !mime.starts_with("video/") {
            continue;
        }
        if format
            .get("drmFamilies")
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false)
        {
            continue;
        }
        let Some(url) = format.get("url").and_then(Value::as_str) else {
            continue;
        };
        let height = format.get("height").and_then(Value::as_u64).unwrap_or(0);
        if limit.is_some_and(|l| height > l) {
            continue;
        }
        let fps = format.get("fps").and_then(Value::as_u64).unwrap_or(0);
        let bitrate = format.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
        let better = best_video
            .as_ref()
            .map(|(_, h, f, b, _, _)| (height, fps, bitrate) > (*h, *f, *b))
            .unwrap_or(true);
        if better {
            best_video = Some((
                url.to_string(),
                height,
                fps,
                bitrate,
                format_content_type(format),
                format_length(format),
            ));
        }
    }
    let mut best_audio: Option<(String, bool, u64, String, Option<u64>)> = None;
    for format in adaptive.iter() {
        let Some(mime) = format.get("mimeType").and_then(Value::as_str) else {
            continue;
        };
        if !mime.starts_with("audio/") {
            continue;
        }
        if format
            .get("drmFamilies")
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false)
        {
            continue;
        }
        let Some(url) = format.get("url").and_then(Value::as_str) else {
            continue;
        };
        let bitrate = format.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
        let default_track = format
            .pointer("/audioTrack/audioIsDefault")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let better = best_audio
            .as_ref()
            .map(|(_, d, b, _, _)| (default_track, bitrate) > (*d, *b))
            .unwrap_or(true);
        if better {
            best_audio = Some((
                url.to_string(),
                default_track,
                bitrate,
                format_content_type(format),
                format_length(format),
            ));
        }
    }
    let (video_url, _, _, _, video_content_type, video_length) =
        best_video.context("YouTube returned no playable video format")?;
    let (audio_url, _, _, audio_content_type, audio_length) =
        best_audio.context("YouTube returned no playable audio format")?;
    Ok(DirectStream {
        video_url,
        audio_url: Some(audio_url),
        video_content_type,
        audio_content_type: Some(audio_content_type),
        video_length,
        audio_length,
        user_agent: user_agent.to_string(),
    })
}

fn direct_client_context(profile: &ClientProfile, visitor_data: &str) -> Value {
    if profile.client_name == "VISIONOS" {
        json!({
            "clientName": "VISIONOS",
            "clientVersion": profile.client_version,
            "deviceMake": "Apple",
            "deviceModel": "RealityDevice17,1",
            "userAgent": profile.user_agent,
            "osName": "visionOS",
            "osVersion": "26.5.23O471",
            "visitorData": visitor_data,
            "hl": "en",
            "gl": "US"
        })
    } else {
        json!({
            "clientName": profile.client_name,
            "clientVersion": profile.client_version,
            "deviceMake": "Apple",
            "deviceModel": "iPhone16,2",
            "userAgent": profile.user_agent,
            "osName": "iPhone",
            "osVersion": "18.3.2.22D82",
            "visitorData": visitor_data,
            "hl": "en",
            "gl": "US"
        })
    }
}

async fn fetch_player_data(
    session: &PlayerSession,
    video_id: &str,
    profile: &ClientProfile,
) -> Result<Value> {
    let body = json!({
        "videoId": video_id,
        "cpn": random_cpn(),
        "contentCheckOk": true,
        "racyCheckOk": true,
        "context": {
            "client": direct_client_context(profile, &session.visitor_data),
            "user": {"lockedSafetyMode": false}
        },
        "playbackContext": {
            "contentPlaybackContext": {
                "html5Preference": "HTML5_PREF_WANTS",
                "signatureTimestamp": session.sts,
                "referer": format!("https://www.youtube.com/watch?v={video_id}")
            }
        }
    });
    let url = format!(
        "https://www.youtube.com/youtubei/v1/player?key={}&prettyPrint=false&id={}",
        session.api_key, video_id
    );
    let mut request = direct_http_client()
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::USER_AGENT, profile.user_agent)
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header("x-youtube-client-name", profile.client_number)
        .header("x-youtube-client-version", profile.client_version)
        .header("X-Goog-Visitor-Id", &session.visitor_data)
        .header("Origin", "https://www.youtube.com");
    if !session.cookies.is_empty() {
        request = request.header(reqwest::header::COOKIE, &session.cookies);
    }
    let resp = request
        .body(body.to_string())
        .send()
        .await
        .context("YouTube player request failed")?;
    if !resp.status().is_success() {
        anyhow::bail!("YouTube player returned HTTP {}", resp.status());
    }
    resp.json()
        .await
        .context("YouTube player returned invalid JSON")
}

pub(crate) async fn resolve_direct_stream(video_id: &str, quality: &str) -> Result<DirectStream> {
    if video_id.is_empty() {
        anyhow::bail!("missing YouTube video id");
    }
    let mut last_error = None;
    let mut refresh = false;
    for attempt in 0..3 {
        let session = match cached_player_session(refresh).await {
            Ok(session) => session,
            Err(err) => {
                last_error = Some(err);
                refresh = true;
                continue;
            }
        };
        refresh = true;
        for profile in [&VISIONOS_PROFILE, &IOS_PRODUCER_PROFILE] {
            let result = async {
                let data = fetch_player_data(&session, video_id, profile).await?;
                parse_direct_stream(&data, quality, profile.user_agent)
            }
            .await;
            match result {
                Ok(stream) => return Ok(stream),
                Err(err) => last_error = Some(err),
            }
        }
        if attempt < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    }
    if let Some(err) = last_error {
        Err(err)
    } else {
        anyhow::bail!("no direct YouTube stream resolved")
    }
}

async fn post(endpoint: &str, mut body: Value) -> Result<Value> {
    body["context"] = client_context();
    let url = format!("{}/{}?prettyPrint=false", INNERTUBE_BASE, endpoint);
    let resp = http_client()
        .post(&url)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("innertube {} request failed", endpoint))?;
    if !resp.status().is_success() {
        anyhow::bail!("innertube {} returned HTTP {}", endpoint, resp.status());
    }
    resp.json()
        .await
        .with_context(|| format!("innertube {} returned invalid JSON", endpoint))
}

fn collect_key<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                if k == key {
                    out.push(val);
                }
                collect_key(val, key, out);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_key(val, key, out);
            }
        }
        _ => {}
    }
}

fn find_continuation(v: &Value) -> Option<String> {
    let mut tokens = Vec::new();
    collect_key(v, "continuationCommand", &mut tokens);
    tokens
        .first()
        .and_then(|c| c.get("token"))
        .and_then(|t| t.as_str())
        .map(|s| s.to_string())
}

fn text_of(v: &Value) -> Option<String> {
    if let Some(s) = v.get("simpleText").and_then(|s| s.as_str()) {
        return Some(s.to_string());
    }
    let runs = v.get("runs")?.as_array()?;
    let joined: String = runs
        .iter()
        .filter_map(|r| r.get("text").and_then(|t| t.as_str()))
        .collect();
    (!joined.is_empty()).then_some(joined)
}

fn thumb_dims(t: &Value) -> Option<(u32, u32)> {
    let w = t.get("width")?.as_u64()? as u32;
    let h = t.get("height")?.as_u64()? as u32;
    (w > 0 && h > 0).then_some((w, h))
}

fn thumb_is_widescreen(w: u32, h: u32) -> bool {
    ((w as f64 / h as f64) - 16.0 / 9.0).abs() < 0.15
}

pub(crate) fn best_thumbnail(sources: &[Value]) -> Option<String> {
    let clean = |t: &Value| -> Option<String> {
        let u = t.get("url")?.as_str()?;
        Some(u.split('?').next().unwrap_or(u).to_string())
    };
    let mut best_wide: Option<(u32, &Value)> = None;
    let mut best_any: Option<(u32, &Value)> = None;
    for t in sources {
        let Some((w, h)) = thumb_dims(t) else {
            continue;
        };
        if w > best_any.map_or(0, |(bw, _)| bw) {
            best_any = Some((w, t));
        }
        if thumb_is_widescreen(w, h) && w > best_wide.map_or(0, |(bw, _)| bw) {
            best_wide = Some((w, t));
        }
    }
    best_wide
        .or(best_any)
        .map(|(_, t)| t)
        .and_then(clean)
        .or_else(|| sources.last().and_then(clean))
}

fn thumbnail_from_renderer(v: &Value) -> Option<String> {
    best_thumbnail(
        v.get("thumbnail")
            .and_then(|t| t.get("thumbnails"))
            .and_then(|t| t.as_array())?,
    )
}

pub fn parse_relative_time(text: &str, now: i64) -> Option<i64> {
    let mut words = text.split_whitespace().peekable();
    let mut n: Option<i64> = None;
    let mut unit: Option<&str> = None;
    while let Some(w) = words.next() {
        if let Ok(parsed) = w.parse::<i64>() {
            n = Some(parsed);
            unit = words.next();
            break;
        }
    }
    let n = n?;
    let unit = unit?.trim_end_matches('s');
    let secs = match unit {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        "day" => 86400,
        "week" => 7 * 86400,
        "month" => 30 * 86400,
        "year" => 365 * 86400,
        _ => return None,
    };
    Some(now - n * secs)
}

pub fn parse_view_count(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn decode_sp(sp: &str) -> String {
    sp.replace("%253D", "=").replace("%3D", "=")
}

fn channel_url_from(renderer: &Value) -> String {
    for key in ["ownerText", "longBylineText", "shortBylineText"] {
        if let Some(byline) = renderer.get(key) {
            let mut endpoints = Vec::new();
            collect_key(byline, "browseEndpoint", &mut endpoints);
            if let Some(ep) = endpoints.first() {
                if let Some(base) = ep.get("canonicalBaseUrl").and_then(|u| u.as_str()) {
                    return format!("https://www.youtube.com{}", base);
                }
                if let Some(id) = ep.get("browseId").and_then(|i| i.as_str()) {
                    return format!("https://www.youtube.com/channel/{}", id);
                }
            }
        }
    }
    String::new()
}

fn channel_name_from(renderer: &Value) -> String {
    for key in ["ownerText", "longBylineText", "shortBylineText"] {
        if let Some(name) = renderer.get(key).and_then(text_of) {
            return name;
        }
    }
    String::new()
}

fn renderer_is_short(r: &Value) -> bool {
    let mut reels = Vec::new();
    collect_key(r, "reelWatchEndpoint", &mut reels);
    if !reels.is_empty() {
        return true;
    }
    r.get("thumbnailOverlays")
        .and_then(|o| o.as_array())
        .map(|overlays| {
            overlays.iter().any(|o| {
                o.pointer("/thumbnailOverlayTimeStatusRenderer/style")
                    .and_then(|s| s.as_str())
                    == Some("SHORTS")
            })
        })
        .unwrap_or(false)
}

fn video_from_renderer(r: &Value, now: i64) -> Option<Video> {
    let id = r.get("videoId")?.as_str()?.to_string();
    let title = r
        .get("title")
        .and_then(text_of)
        .unwrap_or_else(|| "(no title)".to_string());
    let timestamp = r
        .get("publishedTimeText")
        .and_then(text_of)
        .and_then(|t| parse_relative_time(&t, now));
    let duration_string = r.get("lengthText").and_then(text_of).unwrap_or_default();
    let view_count = r
        .get("viewCountText")
        .and_then(text_of)
        .and_then(|t| parse_view_count(&t));
    let thumbnail = thumbnail_from_renderer(r)
        .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", id));

    Some(Video {
        url: format!("https://www.youtube.com/watch?v={}", id),
        title,
        channel: channel_name_from(r),
        channel_url: channel_url_from(r),
        upload_date: timestamp
            .map(crate::youtube::timestamp_to_yyyymmdd)
            .unwrap_or_default(),
        duration_string,
        view_count,
        thumbnail,
        playlist_url: None,
        playlist_title: None,
        description: r
            .get("detailedMetadataSnippets")
            .and_then(|s| s.as_array())
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("snippetText"))
            .and_then(text_of),
        timestamp,
        is_short: renderer_is_short(r),
        id,
    })
}

fn video_from_shorts_lockup(r: &Value, _now: i64) -> Option<Video> {
    let mut endpoints = Vec::new();
    collect_key(r, "reelWatchEndpoint", &mut endpoints);
    let id = endpoints
        .first()
        .and_then(|e| e.get("videoId"))
        .and_then(|i| i.as_str())?
        .to_string();
    let title = r
        .pointer("/overlayMetadata/primaryText/content")
        .and_then(|t| t.as_str())
        .unwrap_or("(short)")
        .to_string();
    let view_count = r
        .pointer("/overlayMetadata/secondaryText/content")
        .and_then(|t| t.as_str())
        .and_then(parse_short_view_count);
    Some(Video {
        url: format!("https://www.youtube.com/watch?v={}", id),
        title,
        thumbnail: format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", id),
        view_count,
        is_short: true,
        ..Default::default()
    })
    .map(|mut v| {
        v.id = id;
        v
    })
}

fn video_from_lockup(r: &Value, now: i64) -> Option<Video> {
    let content_type = r.get("contentType").and_then(|t| t.as_str()).unwrap_or("");
    let is_short = content_type == "LOCKUP_CONTENT_TYPE_SHORTS";
    if content_type != "LOCKUP_CONTENT_TYPE_VIDEO" && !is_short {
        return None;
    }
    let id = r.get("contentId")?.as_str()?.to_string();
    let meta = r.pointer("/metadata/lockupMetadataViewModel");
    let title = meta
        .and_then(|m| m.pointer("/title/content"))
        .and_then(|t| t.as_str())
        .unwrap_or("(no title)")
        .to_string();

    let mut parts = Vec::new();
    if let Some(rows) = meta.and_then(|m| m.get("metadata")) {
        collect_key(rows, "metadataParts", &mut parts);
    }
    let texts: Vec<&Value> = parts
        .iter()
        .filter_map(|p| p.as_array())
        .flatten()
        .filter_map(|p| p.get("text"))
        .collect();

    let mut view_count = None;
    let mut timestamp = None;
    let mut channel = String::new();
    let mut channel_url = String::new();
    for t in texts {
        let Some(content) = t.get("content").and_then(|c| c.as_str()) else {
            continue;
        };
        if let Some(ep) = t
            .pointer("/commandRuns/0/onTap/innertubeCommand/browseEndpoint")
            .filter(|_| channel.is_empty())
        {
            channel = content.to_string();
            channel_url = ep
                .get("canonicalBaseUrl")
                .and_then(|u| u.as_str())
                .map(|base| format!("https://www.youtube.com{}", base))
                .or_else(|| {
                    ep.get("browseId")
                        .and_then(|i| i.as_str())
                        .map(|id| format!("https://www.youtube.com/channel/{}", id))
                })
                .unwrap_or_default();
        } else if view_count.is_none() && (content.contains("view") || content.contains("watching"))
        {
            view_count = parse_short_view_count(content);
        } else if timestamp.is_none() {
            timestamp = parse_relative_time(content, now);
        }
    }

    let mut badges = Vec::new();
    if let Some(image) = r.get("contentImage") {
        collect_key(image, "thumbnailBadgeViewModel", &mut badges);
    }
    let duration_string = badges
        .iter()
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .find(|t| t.contains(':') || t.eq_ignore_ascii_case("LIVE"))
        .unwrap_or_default()
        .to_string();

    let thumbnail = r
        .pointer("/contentImage/thumbnailViewModel/image/sources")
        .and_then(|s| s.as_array())
        .and_then(|arr| best_thumbnail(arr))
        .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", id));

    Some(Video {
        url: format!("https://www.youtube.com/watch?v={}", id),
        title,
        channel,
        channel_url,
        upload_date: timestamp
            .map(crate::youtube::timestamp_to_yyyymmdd)
            .unwrap_or_default(),
        duration_string,
        view_count,
        thumbnail,
        timestamp,
        is_short,
        id,
        ..Default::default()
    })
}

pub fn parse_short_view_count(text: &str) -> Option<u64> {
    let first = text.split_whitespace().next()?;
    let (num_part, mult) = match first.chars().last()? {
        'K' | 'k' => (&first[..first.len() - 1], 1_000f64),
        'M' | 'm' => (&first[..first.len() - 1], 1_000_000f64),
        'B' | 'b' => (&first[..first.len() - 1], 1_000_000_000f64),
        _ => (first, 1f64),
    };
    let n: f64 = num_part.replace(',', "").parse().ok()?;
    Some((n * mult) as u64)
}

fn videos_from_response(resp: &Value, now: i64) -> Vec<Video> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for key in [
        "videoRenderer",
        "gridVideoRenderer",
        "playlistVideoRenderer",
    ] {
        let mut renderers = Vec::new();
        collect_key(resp, key, &mut renderers);
        for r in renderers {
            if let Some(v) = video_from_renderer(r, now) {
                if seen.insert(v.id.clone()) {
                    out.push(v);
                }
            }
        }
    }
    let mut shorts = Vec::new();
    collect_key(resp, "shortsLockupViewModel", &mut shorts);
    for r in shorts {
        if let Some(v) = video_from_shorts_lockup(r, now) {
            if seen.insert(v.id.clone()) {
                out.push(v);
            }
        }
    }
    let mut lockups = Vec::new();
    collect_key(resp, "lockupViewModel", &mut lockups);
    for r in lockups {
        if let Some(v) = video_from_lockup(r, now) {
            if seen.insert(v.id.clone()) {
                out.push(v);
            }
        }
    }
    out
}

async fn paginate(endpoint: &str, first_body: Value, limit: usize) -> Result<Vec<Video>> {
    let now = now_unix();
    let mut resp = post(endpoint, first_body).await?;
    let mut videos = videos_from_response(&resp, now);
    let mut pages = 0;
    while videos.len() < limit && pages < 5 {
        let Some(token) = find_continuation(&resp) else {
            break;
        };
        resp = post(endpoint, json!({ "continuation": token })).await?;
        let more = videos_from_response(&resp, now);
        if more.is_empty() {
            break;
        }
        let existing: std::collections::HashSet<String> =
            videos.iter().map(|v| v.id.clone()).collect();
        videos.extend(more.into_iter().filter(|v| !existing.contains(&v.id)));
        pages += 1;
    }
    videos.truncate(limit);
    Ok(videos)
}

pub async fn search_videos(query: &str, sp: &str, limit: usize) -> Result<Vec<Video>> {
    let mut body = json!({ "query": query });
    let params = decode_sp(sp);
    if !params.is_empty() {
        body["params"] = json!(params);
    }
    let videos = paginate("search", body, limit).await?;
    if videos.is_empty() {
        anyhow::bail!("innertube search returned no videos");
    }
    Ok(videos)
}

pub async fn search_channels(query: &str, limit: usize) -> Result<Vec<Channel>> {
    let resp = post("search", json!({ "query": query, "params": "EgIQAg==" })).await?;
    let mut renderers = Vec::new();
    collect_key(&resp, "channelRenderer", &mut renderers);
    let channels: Vec<Channel> = renderers
        .iter()
        .filter_map(|r| {
            let name = r.get("title").and_then(text_of)?;
            let url = r
                .pointer("/navigationEndpoint/browseEndpoint/canonicalBaseUrl")
                .and_then(|u| u.as_str())
                .map(|base| format!("https://www.youtube.com{}", base))
                .or_else(|| {
                    r.get("channelId")
                        .and_then(|i| i.as_str())
                        .map(|id| format!("https://www.youtube.com/channel/{}", id))
                })?;
            Some(Channel {
                name,
                url,
                avatar: None,
            })
        })
        .take(limit)
        .collect();
    if channels.is_empty() {
        anyhow::bail!("innertube channel search returned no channels");
    }
    Ok(channels)
}

const LIVE_BROWSE_ID: &str = "UC4R8DWoMoI7CAwX8_LjQHig";

pub async fn live_now(limit: usize) -> Result<Vec<Video>> {
    let videos = paginate("browse", json!({ "browseId": LIVE_BROWSE_ID }), limit).await?;
    if videos.is_empty() {
        anyhow::bail!("innertube live destination returned no videos");
    }
    Ok(videos)
}

fn lockup_is_live(r: &Value) -> bool {
    let mut badges = Vec::new();
    if let Some(image) = r.get("contentImage") {
        collect_key(image, "thumbnailBadgeViewModel", &mut badges);
    }
    badges.iter().any(|b| {
        b.get("badgeStyle")
            .and_then(|s| s.as_str())
            .is_some_and(|s| s.contains("LIVE"))
            || b.get("text")
                .and_then(|t| t.as_str())
                .is_some_and(|t| t.eq_ignore_ascii_case("LIVE"))
    })
}

fn renderer_is_live(r: &Value) -> bool {
    let mut badges = Vec::new();
    collect_key(r, "metadataBadgeRenderer", &mut badges);
    if badges.iter().any(|b| {
        b.get("style")
            .and_then(|s| s.as_str())
            .is_some_and(|s| s.contains("LIVE"))
            || b.get("label")
                .and_then(|t| t.as_str())
                .is_some_and(|t| t.eq_ignore_ascii_case("LIVE"))
    }) {
        return true;
    }
    r.get("viewCountText")
        .and_then(text_of)
        .is_some_and(|t| t.contains("watching"))
}

fn live_from_response(resp: &Value, now: i64) -> Vec<Video> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut renderers = Vec::new();
    collect_key(resp, "videoRenderer", &mut renderers);
    for r in renderers {
        if renderer_is_live(r) {
            if let Some(v) = video_from_renderer(r, now) {
                if seen.insert(v.id.clone()) {
                    out.push(v);
                }
            }
        }
    }
    let mut lockups = Vec::new();
    collect_key(resp, "lockupViewModel", &mut lockups);
    for r in lockups {
        if lockup_is_live(r) {
            if let Some(v) = video_from_lockup(r, now) {
                if seen.insert(v.id.clone()) {
                    out.push(v);
                }
            }
        }
    }
    out
}

pub async fn channel_live(channel_url: &str, limit: usize) -> Result<Vec<Video>> {
    let browse_id = resolve_browse_id(channel_url).await?;
    let resp = post(
        "browse",
        json!({ "browseId": browse_id, "params": ChannelTab::Streams.params() }),
    )
    .await?;
    let mut videos = live_from_response(&resp, now_unix());
    videos.truncate(limit);
    Ok(videos)
}

pub async fn playlist_videos(playlist_id: &str, limit: usize) -> Result<Vec<Video>> {
    let browse_id = if playlist_id.starts_with("VL") {
        playlist_id.to_string()
    } else {
        format!("VL{}", playlist_id)
    };
    let mut videos = paginate("browse", json!({ "browseId": browse_id }), limit).await?;
    if videos.is_empty() {
        anyhow::bail!("innertube playlist returned no videos");
    }
    let watch_url = format!("https://www.youtube.com/playlist?list={}", playlist_id);
    for v in &mut videos {
        v.playlist_url = Some(watch_url.clone());
    }
    Ok(videos)
}

fn browse_id_cache_file() -> std::path::PathBuf {
    crate::config::youtube_cache_dir().join("browse_ids.json")
}

fn load_browse_id_cache() -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(browse_id_cache_file())
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

fn save_browse_id_cache(map: &std::collections::HashMap<String, String>) {
    let path = browse_id_cache_file();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    if let Ok(json) = serde_json::to_string(map) {
        std::fs::write(path, json).ok();
    }
}

pub fn browse_id_from_url(url: &str) -> Option<String> {
    let rest = url.split("/channel/").nth(1)?;
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    id.starts_with("UC").then_some(id)
}

pub async fn resolve_browse_id(channel_url: &str) -> Result<String> {
    let url = channel_url.trim_end_matches('/');
    if let Some(id) = browse_id_from_url(url) {
        return Ok(id);
    }
    if let Some(id) = load_browse_id_cache().get(url) {
        return Ok(id.clone());
    }
    let resp = post("navigation/resolve_url", json!({ "url": url })).await?;
    let mut endpoints = Vec::new();
    collect_key(&resp, "browseEndpoint", &mut endpoints);
    let id = endpoints
        .first()
        .and_then(|e| e.get("browseId"))
        .and_then(|i| i.as_str())
        .filter(|i| i.starts_with("UC"))
        .context("could not resolve channel URL to browseId")?
        .to_string();
    let mut cache = load_browse_id_cache();
    cache.insert(url.to_string(), id.clone());
    save_browse_id_cache(&cache);
    Ok(id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelTab {
    Videos,
    Shorts,
    Streams,
}

impl ChannelTab {
    fn params(self) -> &'static str {
        match self {
            ChannelTab::Videos => "EgZ2aWRlb3PyBgQKAjoA",
            ChannelTab::Shorts => "EgZzaG9ydHPyBgUKA5oBAA==",
            ChannelTab::Streams => "EgdzdHJlYW1z8gYECgJ6AA==",
        }
    }

    pub fn from_url(url: &str) -> Option<(String, ChannelTab)> {
        let url = url.trim_end_matches('/');
        for (suffix, tab) in [
            ("/videos", ChannelTab::Videos),
            ("/shorts", ChannelTab::Shorts),
            ("/streams", ChannelTab::Streams),
        ] {
            if let Some(base) = url.strip_suffix(suffix) {
                return Some((base.to_string(), tab));
            }
        }
        None
    }
}

pub async fn channel_tab_videos(
    channel_url: &str,
    tab: ChannelTab,
    limit: usize,
) -> Result<Vec<Video>> {
    let browse_id = resolve_browse_id(channel_url).await?;
    let resp_videos = paginate(
        "browse",
        json!({ "browseId": browse_id, "params": tab.params() }),
        limit,
    )
    .await?;
    if resp_videos.is_empty() {
        anyhow::bail!("innertube channel tab returned no videos");
    }
    let mut videos = resp_videos;
    for v in &mut videos {
        if v.channel_url.is_empty() {
            v.channel_url = channel_url.trim_end_matches('/').to_string();
        }
    }
    Ok(videos)
}

pub async fn channel_meta(channel_url: &str) -> Result<(String, Option<String>)> {
    let browse_id = resolve_browse_id(channel_url).await?;
    let resp = post("browse", json!({ "browseId": browse_id })).await?;
    let meta = resp
        .pointer("/metadata/channelMetadataRenderer")
        .context("no channelMetadataRenderer in browse response")?;
    let name = meta
        .get("title")
        .and_then(|t| t.as_str())
        .context("channel metadata missing title")?
        .to_string();
    let avatar = meta
        .pointer("/avatar/thumbnails")
        .and_then(|t| t.as_array())
        .and_then(|arr| arr.last())
        .and_then(|t| t.get("url"))
        .and_then(|u| u.as_str())
        .map(|s| s.to_string());
    Ok((name, avatar))
}

#[derive(Debug, PartialEq, Eq)]
pub enum UrlKind {
    ChannelTab(String, ChannelTab),
    Playlist(String),
    SearchResults { query: String, sp: String },
    Unsupported,
}

pub fn classify_url(url: &str) -> UrlKind {
    if let Some((base, tab)) = ChannelTab::from_url(url) {
        return UrlKind::ChannelTab(base, tab);
    }
    if let Some(list) = url
        .split("list=")
        .nth(1)
        .map(|r| r.split('&').next().unwrap_or(r).to_string())
    {
        return UrlKind::Playlist(list);
    }
    if url.contains("/results?search_query=") {
        let q_raw = url
            .split("search_query=")
            .nth(1)
            .map(|r| r.split('&').next().unwrap_or(r))
            .unwrap_or_default();
        let sp = url
            .split("&sp=")
            .nth(1)
            .map(|r| r.split('&').next().unwrap_or(r))
            .unwrap_or_default();
        let query = percent_decode_plus(q_raw);
        return UrlKind::SearchResults {
            query,
            sp: sp.to_string(),
        };
    }
    UrlKind::Unsupported
}

fn percent_decode_plus(s: &str) -> String {
    let mut bytes = Vec::with_capacity(s.len());
    let mut iter = s.bytes();
    while let Some(b) = iter.next() {
        match b {
            b'+' => bytes.push(b' '),
            b'%' => {
                let hi = iter.next();
                let lo = iter.next();
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    let hex = [hi, lo];
                    if let Ok(s) = std::str::from_utf8(&hex) {
                        if let Ok(v) = u8::from_str_radix(s, 16) {
                            bytes.push(v);
                            continue;
                        }
                    }
                }
                bytes.push(b'%');
            }
            other => bytes.push(other),
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ytcfg_merges_blocks_and_handles_braces_inside_strings() {
        let html = r#"<script>ytcfg.set({"INNERTUBE_API_KEY":"key1","INNERTUBE_CONTEXT":{"client":{"visitorData":"vis%3D"}},"x":"a}b"}); var other = {"INNERTUBE_API_KEY":"no"}; ytcfg.set({"STS":20802001,"VISITOR_DATA":"vis%3D"});</script>"#;
        let cfg = extract_ytcfg(html);
        assert_eq!(
            cfg.get("INNERTUBE_API_KEY").and_then(Value::as_str),
            Some("key1")
        );
        assert_eq!(cfg.get("STS").and_then(Value::as_u64), Some(20_802_001));
        assert_eq!(
            cfg.get("VISITOR_DATA").and_then(Value::as_str),
            Some("vis%3D")
        );
    }

    #[test]
    fn direct_stream_picks_best_video_within_limit_and_best_audio() {
        let data = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"adaptiveFormats": [
                {"mimeType": "video/mp4", "url": "https://v1080", "height": 1080, "fps": 30, "bitrate": 5000},
                {"mimeType": "video/mp4", "url": "https://v1080-lower", "height": 1080, "fps": 30, "bitrate": 2500},
                {"mimeType": "video/mp4", "url": "https://v2160", "height": 2160, "fps": 30, "bitrate": 9000},
                {"mimeType": "video/mp4", "url": "https://v720", "height": 720, "fps": 30, "bitrate": 3000},
                {"mimeType": "video/mp4", "signatureCipher": "x", "height": 1080, "bitrate": 9999},
                {"mimeType": "audio/mp4", "url": "https://a-low", "bitrate": 50000},
                {"mimeType": "audio/mp4", "url": "https://a-high", "bitrate": 130000},
                {"mimeType": "audio/mp4", "signatureCipher": "x", "bitrate": 999999}
            ]}
        });
        let stream = parse_direct_stream(&data, "1080", "ua").unwrap();
        assert_eq!(stream.video_url, "https://v1080");
        assert_eq!(stream.audio_url.as_deref(), Some("https://a-high"));
        assert_eq!(stream.user_agent, "ua");

        let best = parse_direct_stream(&data, "best", "ua").unwrap();
        assert_eq!(best.video_url, "https://v2160");
        let capped = parse_direct_stream(&data, "720", "ua").unwrap();
        assert_eq!(capped.video_url, "https://v720");

        let mut data = data;
        data["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "mimeType": "audio/mp4",
                "url": "https://a-dub",
                "bitrate": 140000,
                "audioTrack": {"audioIsDefault": false}
            }));
        let stream = parse_direct_stream(&data, "1080", "ua").unwrap();
        assert_eq!(stream.audio_url.as_deref(), Some("https://a-high"));
    }

    #[test]
    fn direct_stream_reports_login_required_reason() {
        let data = json!({
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "reason": "Sign in to confirm you\u{2019}re not a bot"
            }
        });
        let err = parse_direct_stream(&data, "1080", "ua").unwrap_err();
        let message = err.to_string();
        assert!(message.contains("LOGIN_REQUIRED"), "{message}");
        assert!(message.contains("not a bot"), "{message}");
    }

    #[test]
    fn relative_time_days() {
        assert_eq!(
            parse_relative_time("3 days ago", 1_000_000),
            Some(1_000_000 - 3 * 86400)
        );
    }

    #[test]
    fn relative_time_streamed_prefix() {
        assert_eq!(
            parse_relative_time("Streamed 2 weeks ago", 2_000_000),
            Some(2_000_000 - 2 * 7 * 86400)
        );
    }

    #[test]
    fn relative_time_singular() {
        assert_eq!(
            parse_relative_time("1 hour ago", 10_000),
            Some(10_000 - 3600)
        );
    }

    #[test]
    fn relative_time_garbage() {
        assert_eq!(parse_relative_time("LIVE", 10_000), None);
        assert_eq!(parse_relative_time("", 10_000), None);
    }

    #[test]
    fn view_count_commas() {
        assert_eq!(parse_view_count("1,234,567 views"), Some(1_234_567));
    }

    #[test]
    fn view_count_no_views() {
        assert_eq!(parse_view_count("No views"), None);
    }

    #[test]
    fn short_view_count_millions() {
        assert_eq!(parse_short_view_count("1.2M views"), Some(1_200_000));
    }

    #[test]
    fn short_view_count_plain() {
        assert_eq!(parse_short_view_count("512 views"), Some(512));
    }

    #[test]
    fn decode_sp_double_encoded() {
        assert_eq!(decode_sp("EgIIAg%253D%253D"), "EgIIAg==");
        assert_eq!(decode_sp("CAI%253D"), "CAI=");
        assert_eq!(decode_sp(""), "");
    }

    #[test]
    fn text_of_simple() {
        assert_eq!(text_of(&json!({"simpleText": "hi"})).as_deref(), Some("hi"));
    }

    #[test]
    fn text_of_runs() {
        let v = json!({"runs": [{"text": "a"}, {"text": "b"}]});
        assert_eq!(text_of(&v).as_deref(), Some("ab"));
    }

    #[test]
    fn video_renderer_basic() {
        let r = json!({
            "videoId": "abc123",
            "title": {"runs": [{"text": "Test Video"}]},
            "publishedTimeText": {"simpleText": "1 day ago"},
            "lengthText": {"simpleText": "10:00"},
            "viewCountText": {"simpleText": "1,000 views"},
            "ownerText": {"runs": [{"text": "Chan", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCx", "canonicalBaseUrl": "/@chan"}}}]},
            "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/abc123/hq720.jpg?sqp=x"}]}
        });
        let v = video_from_renderer(&r, 86400 * 10).unwrap();
        assert_eq!(v.id, "abc123");
        assert_eq!(v.title, "Test Video");
        assert_eq!(v.channel, "Chan");
        assert_eq!(v.channel_url, "https://www.youtube.com/@chan");
        assert_eq!(v.duration_string, "10:00");
        assert_eq!(v.view_count, Some(1000));
        assert_eq!(v.timestamp, Some(86400 * 9));
        assert_eq!(v.thumbnail, "https://i.ytimg.com/vi/abc123/hq720.jpg");
    }

    #[test]
    fn best_thumbnail_prefers_widescreen_over_4_3() {
        let r = json!({"thumbnail": {"thumbnails": [
            {"url": "https://i.ytimg.com/vi/abc/hqdefault.jpg", "width": 480, "height": 360},
            {"url": "https://i.ytimg.com/vi/abc/mqdefault.jpg", "width": 320, "height": 180}
        ]}});
        assert_eq!(
            thumbnail_from_renderer(&r).as_deref(),
            Some("https://i.ytimg.com/vi/abc/mqdefault.jpg")
        );
    }

    #[test]
    fn best_thumbnail_takes_largest_widescreen() {
        let r = json!({"thumbnail": {"thumbnails": [
            {"url": "https://i.ytimg.com/vi/abc/hq720.jpg?sqp=x", "width": 1280, "height": 720},
            {"url": "https://i.ytimg.com/vi/abc/hq1080.jpg?sqp=y", "width": 1920, "height": 1080},
            {"url": "https://i.ytimg.com/vi/abc/hqdefault.jpg", "width": 480, "height": 360}
        ]}});
        assert_eq!(
            thumbnail_from_renderer(&r).as_deref(),
            Some("https://i.ytimg.com/vi/abc/hq1080.jpg")
        );
    }

    #[test]
    fn best_thumbnail_falls_back_to_widest_when_none_is_widescreen() {
        let r = json!({"thumbnail": {"thumbnails": [
            {"url": "https://i.ytimg.com/vi/abc/hqdefault.jpg", "width": 480, "height": 360},
            {"url": "https://i.ytimg.com/vi/abc/sddefault.jpg", "width": 640, "height": 480}
        ]}});
        assert_eq!(
            thumbnail_from_renderer(&r).as_deref(),
            Some("https://i.ytimg.com/vi/abc/sddefault.jpg")
        );
    }

    #[test]
    fn best_thumbnail_skips_zero_dimensions() {
        let r = json!({"thumbnail": {"thumbnails": [
            {"url": "https://i.ytimg.com/vi/abc/hqdefault.jpg", "width": 0, "height": 0},
            {"url": "https://i.ytimg.com/vi/abc/hq720.jpg", "width": 1280, "height": 720}
        ]}});
        assert_eq!(
            thumbnail_from_renderer(&r).as_deref(),
            Some("https://i.ytimg.com/vi/abc/hq720.jpg")
        );
    }

    #[test]
    fn best_thumbnail_empty_array_is_none() {
        assert_eq!(
            thumbnail_from_renderer(&json!({"thumbnail": {"thumbnails": []}})),
            None
        );
        assert_eq!(thumbnail_from_renderer(&json!({})), None);
    }

    #[test]
    fn video_renderer_no_id_is_none() {
        assert!(video_from_renderer(&json!({"title": {"simpleText": "x"}}), 0).is_none());
    }

    #[test]
    fn video_renderer_not_short_by_default() {
        let r = json!({"videoId": "v1", "title": {"simpleText": "x"}});
        assert!(!video_from_renderer(&r, 0).unwrap().is_short);
    }

    #[test]
    fn video_renderer_short_via_overlay() {
        let r = json!({
            "videoId": "v1",
            "title": {"simpleText": "x"},
            "thumbnailOverlays": [
                {"thumbnailOverlayTimeStatusRenderer": {"style": "SHORTS"}}
            ]
        });
        assert!(video_from_renderer(&r, 0).unwrap().is_short);
    }

    #[test]
    fn video_renderer_short_via_reel_endpoint() {
        let r = json!({
            "videoId": "v1",
            "title": {"simpleText": "x"},
            "navigationEndpoint": {"reelWatchEndpoint": {"videoId": "v1"}}
        });
        assert!(video_from_renderer(&r, 0).unwrap().is_short);
    }

    #[test]
    fn shorts_lockup_marked_short() {
        let r = json!({
            "onTap": {"innertubeCommand": {"reelWatchEndpoint": {"videoId": "s1"}}},
            "overlayMetadata": {"primaryText": {"content": "A short"}}
        });
        assert!(video_from_shorts_lockup(&r, 0).unwrap().is_short);
    }

    #[test]
    fn browse_id_direct() {
        assert_eq!(
            browse_id_from_url("https://www.youtube.com/channel/UCabc_-123/videos").as_deref(),
            Some("UCabc_-123")
        );
    }

    #[test]
    fn browse_id_handle_is_none() {
        assert_eq!(browse_id_from_url("https://www.youtube.com/@handle"), None);
    }

    #[test]
    fn classify_channel_tab() {
        assert_eq!(
            classify_url("https://www.youtube.com/@x/videos"),
            UrlKind::ChannelTab("https://www.youtube.com/@x".into(), ChannelTab::Videos)
        );
    }

    #[test]
    fn classify_playlist() {
        assert_eq!(
            classify_url("https://www.youtube.com/playlist?list=PL123&foo=1"),
            UrlKind::Playlist("PL123".into())
        );
    }

    #[test]
    fn classify_search() {
        assert_eq!(
            classify_url(
                "https://www.youtube.com/results?search_query=hello+world&sp=EgIQAw%253D%253D"
            ),
            UrlKind::SearchResults {
                query: "hello world".into(),
                sp: "EgIQAw%253D%253D".into()
            }
        );
    }

    #[test]
    fn classify_unsupported() {
        assert_eq!(
            classify_url("https://www.youtube.com/@x/playlists"),
            UrlKind::Unsupported
        );
    }

    #[test]
    fn percent_decode_utf8() {
        assert_eq!(percent_decode_plus("caf%C3%A9+now"), "café now");
    }

    #[test]
    fn collect_nested() {
        let v = json!({"a": {"videoRenderer": {"videoId": "1"}}, "b": [{"videoRenderer": {"videoId": "2"}}]});
        let mut out = Vec::new();
        collect_key(&v, "videoRenderer", &mut out);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn continuation_token_found() {
        let v = json!({"x": {"continuationCommand": {"token": "tok"}}});
        assert_eq!(find_continuation(&v).as_deref(), Some("tok"));
    }

    fn lockup(content_type: &str) -> Value {
        json!({
            "contentId": "aB5LGrHISqY",
            "contentType": content_type,
            "contentImage": {"thumbnailViewModel": {
                "image": {"sources": [{"url": "https://i.ytimg.com/vi/aB5LGrHISqY/hq.jpg?sqp=x"}]},
                "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [
                    {"thumbnailBadgeViewModel": {"text": "7:02"}}
                ]}}]
            }},
            "metadata": {"lockupMetadataViewModel": {
                "title": {"content": "A title"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [
                    {"metadataParts": [
                        {"text": {"content": "Some Channel", "commandRuns": [{"onTap": {"innertubeCommand":
                            {"browseEndpoint": {"browseId": "UCxyz", "canonicalBaseUrl": "/@some"}}}}]}},
                        {"text": {"content": "672K views"}},
                        {"text": {"content": "1 day ago"}}
                    ]}
                ]}}
            }}
        })
    }

    #[test]
    fn lockup_video_parsed() {
        let v = video_from_lockup(&lockup("LOCKUP_CONTENT_TYPE_VIDEO"), 1_000_000).unwrap();
        assert_eq!(v.id, "aB5LGrHISqY");
        assert_eq!(v.title, "A title");
        assert_eq!(v.channel, "Some Channel");
        assert_eq!(v.channel_url, "https://www.youtube.com/@some");
        assert_eq!(v.duration_string, "7:02");
        assert_eq!(v.view_count, Some(672_000));
        assert_eq!(v.timestamp, Some(1_000_000 - 86400));
        assert_eq!(v.thumbnail, "https://i.ytimg.com/vi/aB5LGrHISqY/hq.jpg");
        assert!(!v.is_short);
    }

    #[test]
    fn lockup_thumbnail_prefers_largest_widescreen_source() {
        let mut v = lockup("LOCKUP_CONTENT_TYPE_VIDEO");
        v["contentImage"]["thumbnailViewModel"]["image"]["sources"] = json!([
            {"url": "https://i.ytimg.com/vi/aB5LGrHISqY/hqdefault.jpg?sqp=a", "width": 480, "height": 360},
            {"url": "https://i.ytimg.com/vi/aB5LGrHISqY/maxresdefault.jpg?sqp=b", "width": 1280, "height": 720}
        ]);
        let v = video_from_lockup(&v, 1_000_000).unwrap();
        assert_eq!(
            v.thumbnail,
            "https://i.ytimg.com/vi/aB5LGrHISqY/maxresdefault.jpg"
        );
    }

    #[test]
    fn lockup_shorts_flagged() {
        let v = video_from_lockup(&lockup("LOCKUP_CONTENT_TYPE_SHORTS"), 1_000_000).unwrap();
        assert!(v.is_short);
    }

    #[test]
    fn lockup_playlist_skipped() {
        assert!(video_from_lockup(&lockup("LOCKUP_CONTENT_TYPE_PLAYLIST"), 1_000_000).is_none());
    }

    fn live_lockup() -> Value {
        json!({
            "contentId": "live1",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {"thumbnailViewModel": {
                "image": {"sources": [
                    {"url": "https://i.ytimg.com/vi/live1/hq720.jpg", "width": 1280, "height": 720}
                ]},
                "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [
                    {"thumbnailBadgeViewModel": {
                        "text": "LIVE",
                        "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE"
                    }}
                ]}}]
            }},
            "metadata": {"lockupMetadataViewModel": {
                "title": {"content": "Live right now"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [
                    {"metadataParts": [{"text": {"content": "7.3K watching"}}]}
                ]}}
            }}
        })
    }

    #[test]
    fn lockup_live_badge_detected() {
        assert!(lockup_is_live(&live_lockup()));
        assert!(!lockup_is_live(&lockup("LOCKUP_CONTENT_TYPE_VIDEO")));
    }

    #[test]
    fn live_lockup_reads_viewers_not_a_date() {
        let v = video_from_lockup(&live_lockup(), 1_000_000).unwrap();
        assert_eq!(v.view_count, Some(7_300));
        assert_eq!(v.timestamp, None);
        assert_eq!(v.duration_string, "LIVE");
    }

    #[test]
    fn renderer_live_detection() {
        let badged = json!({
            "videoId": "v1",
            "title": {"simpleText": "x"},
            "badges": [{"metadataBadgeRenderer": {
                "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE"
            }}]
        });
        assert!(renderer_is_live(&badged));
        let watching = json!({
            "videoId": "v2",
            "title": {"simpleText": "x"},
            "viewCountText": {"simpleText": "1,234 watching"}
        });
        assert!(renderer_is_live(&watching));
        let vod = json!({
            "videoId": "v3",
            "title": {"simpleText": "x"},
            "viewCountText": {"simpleText": "1,234 views"}
        });
        assert!(!renderer_is_live(&vod));
    }

    #[test]
    fn live_from_response_keeps_only_live_entries() {
        let resp = json!({"contents": [
            {"lockupViewModel": live_lockup()},
            {"lockupViewModel": lockup("LOCKUP_CONTENT_TYPE_VIDEO")}
        ]});
        let live = live_from_response(&resp, 1_000_000);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].id, "live1");
    }
}
