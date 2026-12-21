use crate::app::{
    quality_options, App, AppEvent, ChannelActionsScreen, ChatScreen, KickStreamActionsScreen,
    KickVodActionsScreen, ListContext, QualitySelectScreen, Screen, SearchContext,
    SearchInputScreen, TwitchStreamActionsScreen, TwitchVodActionsScreen, VideoActionsScreen,
};
use crate::models::{
    ChannelTabLoadMore, ItemData, KickStream, KickVod, Platform, TwitchStream, Video,
};
use crate::ui::{
    channel_action_items, kick_stream_action_items, kick_vod_action_items,
    peertube_channel_action_items, twitch_stream_action_items, twitch_vod_action_items,
    VIDEO_ACTION_ITEMS,
};
use crate::{chat, kick, peertube, player, twitch, youtube};
use anyhow::Result;
use crossterm::event::{self, KeyCode};

use super::open_url_in_browser;

async fn attempt_watch(
    app: &App,
    video: &Video,
    quality: &str,
    clients: &str,
    resume: Option<f64>,
) -> Result<(std::process::ExitStatus, String)> {
    crate::stream_proxy::clear_proxy_fatal();
    let log = player::log_path();
    let _ = crate::state_store::ensure_private_file(&log);
    let mut args = player::mpv_watch_args(&video.url, &video.title, quality, clients);
    player::extend_mpv_options(
        &mut args,
        player::mpv_sponsorblock_args(&app.config.youtube.sponsorblock, &video.url),
    );
    player::push_mpv_option(&mut args, format!("--log-file={}", log.display()));
    if let Some(start) = resume {
        player::push_mpv_option(&mut args, format!("--start={}", start as u64));
    }
    if app.config.youtube.watch_progress && !video.id.is_empty() {
        let socket = crate::progress::socket_path();
        player::extend_mpv_options(&mut args, crate::progress::mpv_ipc_args(&socket));
        tokio::spawn(crate::progress::track(socket, video.id.clone()));
    }
    let animated = app.config.youtube.playback_animation;
    let status =
        player::launch_player_status_watched(args, &video.title, animated, Some(&log)).await;
    let log_text = tokio::fs::read_to_string(&log).await.unwrap_or_default();
    let _ = tokio::fs::remove_file(&log).await;
    Ok((status?, log_text))
}

async fn attempt_watch_direct(
    app: &App,
    video: &Video,
    stream: &crate::innertube::DirectStream,
    resume: Option<f64>,
) -> Result<(bool, String)> {
    let log = player::log_path();
    let _ = crate::state_store::ensure_private_file(&log);
    let video_id =
        youtube::video_id_from_arg(&video.id).or_else(|| youtube::video_id_from_arg(&video.url));
    crate::stream_proxy::clear_proxy_fatal();
    let sponsorblock_config = app.config.youtube.sponsorblock.clone();
    let sponsorblock_future = async {
        match video_id.clone() {
            Some(id) => crate::sponsorblock::fetch_segments(&id, &sponsorblock_config).await,
            None => Vec::new(),
        }
    };
    let refresh_id = video_id.clone().unwrap_or_default();
    let quality = app.config.youtube.video_quality.clone();
    let (proxy_result, sponsor_segments) = if stream.passthrough {
        let segments = sponsorblock_future.await;
        (Ok(None), segments)
    } else {
        let (proxy, segments) = tokio::join!(
            crate::stream_proxy::StreamProxy::start_refresh(stream, &refresh_id, &quality),
            sponsorblock_future
        );
        (proxy.map(Some), segments)
    };
    let proxy = proxy_result?;
    let mut args = match proxy.as_ref() {
        Some(proxy) => player::mpv_direct_watch_args(
            &proxy.video_url,
            proxy.audio_url.as_deref(),
            &video.title,
        ),
        None => {
            let mut args = player::mpv_direct_watch_args(&stream.video_url, None, &video.title);
            if !stream.user_agent.is_empty() {
                player::push_mpv_option(&mut args, format!("--user-agent={}", stream.user_agent));
            }
            args
        }
    };
    let mut chapters_path = None;
    if !sponsor_segments.is_empty() {
        let path = log.with_extension("chapters");
        let metadata = crate::sponsorblock::chapters_metadata(&sponsor_segments);
        let _ = crate::state_store::ensure_private_file(&path);
        if tokio::fs::write(&path, metadata).await.is_ok() {
            player::push_mpv_option(&mut args, format!("--chapters-file={}", path.display()));
            chapters_path = Some(path);
        }
    }
    player::push_mpv_option(&mut args, format!("--log-file={}", log.display()));
    if let Some(start) = resume {
        player::push_mpv_option(&mut args, format!("--start={}", start as u64));
    }
    if app.config.youtube.watch_progress && !video.id.is_empty() {
        let socket = crate::progress::socket_path();
        player::extend_mpv_options(&mut args, crate::progress::mpv_ipc_args(&socket));
        tokio::spawn(crate::progress::track(socket, video.id.clone()));
    }
    let animated = app.config.youtube.playback_animation;
    let status =
        player::launch_player_status_watched(args, &video.title, animated, Some(&log)).await;
    drop(proxy);
    if let Some(path) = &chapters_path {
        let _ = tokio::fs::remove_file(path).await;
    }
    let log_read = tokio::fs::read_to_string(&log).await;
    let log_ok = log_read.is_ok();
    let mut log_text = log_read.unwrap_or_default();
    if let Some(proxy_err) = crate::stream_proxy::take_last_error() {
        log_text.push_str(&format!("\n[proxy] {proxy_err}\n"));
    }
    let preserve = crate::config::youtube_cache_dir().join("mpv-last-playback.log");
    if log_ok {
        let _ = crate::state_store::ensure_private_file(&preserve);
        let lines: Vec<&str> = log_text.lines().collect();
        let tail = lines
            .iter()
            .rev()
            .take(400)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let _ = tokio::fs::write(&preserve, tail).await;
    }
    let _ = tokio::fs::remove_file(&log).await;
    let status = status?;
    let mut success = status.success();
    if success && log_ok && stream.audio_url.is_some() && !log_text.contains("][cplayer] ● Audio")
    {
        success = false;
        log_text.push_str("\n[e][cplayer] Failed to open audio stream\n");
    }
    Ok((success, log_text))
}

async fn watch_video(app: &mut App, video: &Video, quality: &str) {
    player::reset_playback_stopped();
    let mut resume = if app.config.youtube.watch_progress && !video.id.is_empty() {
        crate::progress::resume_position(&video.id)
    } else {
        None
    };

    let mut last_failure: Option<(bool, String)> = None;
    let mut direct_error: Option<String> = None;
    let mut launch_error: Option<String> = None;
    let mut played_successfully = false;
    let mut stopped = false;
    let video_id =
        youtube::video_id_from_arg(&video.id).or_else(|| youtube::video_id_from_arg(&video.url));
    if let Some(video_id) = video_id {
        for attempt in 0..2 {
            let resolved = player::while_buffering(
                &video.title,
                crate::innertube::resolve_direct_stream(&video_id, quality),
            )
            .await;
            player::mark_tui_suspended();
            let Some(resolved) = resolved else {
                player::mark_playback_stopped();
                stopped = true;
                break;
            };
            let stream = match resolved {
                Ok(stream) => stream,
                Err(err) => {
                    direct_error = Some(err.to_string());
                    break;
                }
            };
            match attempt_watch_direct(app, video, &stream, resume).await {
                Ok((success, log)) => {
                    last_failure = Some((success, log.clone()));
                    if success {
                        played_successfully = true;
                        break;
                    }
                    if player::is_playback_stopped() {
                        stopped = true;
                        break;
                    }
                    if attempt == 1 || !player::should_retry_playback(&log) {
                        break;
                    }
                }
                Err(err) => {
                    direct_error = Some(err.to_string());
                    break;
                }
            }
            if player::is_playback_stopped() {
                stopped = true;
                break;
            }
            if app.config.youtube.watch_progress && !video.id.is_empty() {
                resume = crate::progress::resume_position(&video.id);
            }
        }
    }

    if !played_successfully && !stopped && !player::is_playback_stopped() {
        let primary = app.config.youtube.ytdlp_client.trim().to_string();
        let mut attempts: Vec<String> = vec![String::new()];
        for clients in [
            primary.as_str(),
            player::YTDLP_CLIENTS,
            player::YTDLP_CLIENTS_FALLBACK,
        ] {
            let clients = clients.trim();
            if !clients.is_empty() && !attempts.iter().any(|a| a.eq_ignore_ascii_case(clients)) {
                attempts.push(clients.to_string());
            }
        }
        for (index, clients) in attempts.iter().enumerate() {
            match attempt_watch(app, video, quality, clients, resume).await {
                Ok((status, log)) => {
                    let success = status.success();
                    last_failure = Some((success, log.clone()));
                    if success {
                        played_successfully = true;
                        break;
                    }
                    if player::is_playback_stopped() {
                        stopped = true;
                        break;
                    }
                    let last_attempt = index + 1 == attempts.len();
                    if last_attempt {
                        break;
                    }
                    if player::failure_is_permanent(&log) && !player::is_bot_check_log(&log) {
                        break;
                    }
                }
                Err(err) => {
                    launch_error = Some(err.to_string());
                    break;
                }
            }
            if app.config.youtube.watch_progress && !video.id.is_empty() {
                resume = crate::progress::resume_position(&video.id);
            }
        }
    }

    if !played_successfully && !stopped && !player::is_playback_stopped() {
        let fallback_summary = match &last_failure {
            Some((false, log)) => {
                player::playback_error_summary(log).or_else(|| Some("Playback failed.".to_string()))
            }
            _ => None,
        }
        .or_else(|| launch_error.clone());
        match (fallback_summary, direct_error) {
            (Some(fallback), Some(direct)) => {
                app.set_error(format!("Playback failed: {fallback} (direct: {direct})"))
            }
            (Some(fallback), None) => app.set_error(format!("Playback failed: {fallback}")),
            (None, Some(direct)) => app.set_error(format!("Playback failed: {direct}")),
            (None, None) => app.set_error("Playback failed."),
        }
    }

    if played_successfully && !stopped && !player::is_playback_stopped() {
        if app.config.youtube.update_recent {
            youtube::add_to_recent(video, app.config.youtube.no_of_recent).ok();
        }
        app.watched_ids.insert(video.id.clone());
    }
}

pub(super) async fn watch_live_stream(app: &mut App, stream: &TwitchStream, detached: bool) {
    let client_id = app.config.twitch.client_id.clone();
    let archive = twitch::fetch_current_vod(&client_id, &stream.login)
        .await
        .ok()
        .flatten();

    let args = match archive {
        Some(id) => {
            let url = format!("https://www.twitch.tv/videos/{id}");
            let quality = player::twitch_quality_to_height(&app.config.twitch.quality);
            let mut args = player::mpv_watch_args(&url, &stream.title, &quality, "");
            if app.config.youtube.watch_progress {
                let key = format!("twitchvod_{id}");
                if let Some(start) = crate::progress::resume_position(&key) {
                    player::push_mpv_option(&mut args, format!("--start={}", start as u64));
                }
                let socket = crate::progress::socket_path();
                player::extend_mpv_options(&mut args, crate::progress::mpv_ipc_args(&socket));
                tokio::spawn(crate::progress::track(socket, key));
            }
            args
        }
        None => {
            let url = twitch::twitch_stream_url(&stream.login);
            player::streamlink_args(&url, &app.config.twitch.quality, &app.config.twitch.player)
        }
    };

    if detached {
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        player::spawn_detached(&args_str).ok();
    } else {
        let animated = app.config.youtube.playback_animation;
        let title = if stream.title.is_empty() {
            stream.login.clone()
        } else {
            stream.title.clone()
        };
        let _ = player::launch_player(args, &title, animated).await;
    }
}

pub(super) async fn watch_kick_stream(app: &mut App, stream: &KickStream, detached: bool) {
    let url = kick::kick_stream_url(&stream.slug);
    let quality = player::live_quality(&app.config.kick.quality);
    let args = player::streamlink_args(&url, &quality, &app.config.kick.player);
    if detached {
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        player::spawn_detached(&args_str).ok();
    } else {
        let animated = app.config.youtube.playback_animation;
        let title = if stream.title.is_empty() {
            stream.slug.clone()
        } else {
            stream.title.clone()
        };
        let _ = player::launch_player(args, &title, animated).await;
    }
}

pub(super) async fn watch_kick_vod(app: &mut App, vod: &KickVod) {
    let quality = player::twitch_quality_to_height(&app.config.kick.quality);
    let resolved =
        player::while_buffering(&vod.title, player::resolve_stream_urls(&vod.url, &quality)).await;
    player::mark_tui_suspended();
    let Some(resolved) = resolved else {
        return;
    };
    let urls = match resolved {
        Ok(urls) => urls,
        Err(e) => {
            app.set_error(format!("Could not resolve VOD: {}", e));
            return;
        }
    };
    let playback_url = &urls[0];
    let audio_url = urls.get(1).map(|s| s.as_str());

    let mut args = player::mpv_direct_watch_args(playback_url, audio_url, &vod.title);
    if app.config.youtube.watch_progress && !vod.id.is_empty() {
        let key = format!("kickvod_{}", vod.id);
        if let Some(start) = crate::progress::resume_position(&key) {
            player::push_mpv_option(&mut args, format!("--start={}", start as u64));
        }
        let socket = crate::progress::socket_path();
        player::extend_mpv_options(&mut args, crate::progress::mpv_ipc_args(&socket));
        tokio::spawn(crate::progress::track(socket, key));
    }
    let animated = app.config.youtube.playback_animation;
    let _ = player::launch_player(args, &vod.title.clone(), animated).await;
}

pub(super) async fn handle_video_actions(
    app: &mut App,
    key: event::KeyEvent,
    mut va: VideoActionsScreen,
) {
    let actions: &[&str] = VIDEO_ACTION_ITEMS;

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if va.selected > 0 {
                va.selected -= 1;
            }
            *app.current_screen_mut() = Screen::VideoActions(va);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if va.selected + 1 < actions.len() {
                va.selected += 1;
            }
            *app.current_screen_mut() = Screen::VideoActions(va);
        }
        KeyCode::Enter => {
            let action = actions[va.selected];
            video_action_execute(app, &va.video.clone(), action).await;
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

pub(super) async fn handle_quality_select(
    app: &mut App,
    key: event::KeyEvent,
    mut qs: QualitySelectScreen,
) {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if qs.selected > 0 {
                qs.selected -= 1;
            }
            *app.current_screen_mut() = Screen::QualitySelect(qs);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if qs.selected + 1 < qs.options.len() {
                qs.selected += 1;
            }
            *app.current_screen_mut() = Screen::QualitySelect(qs);
        }
        KeyCode::Enter => {
            let quality = qs.options[qs.selected].clone();
            let video = qs.video.clone();
            watch_video(app, &video, &quality).await;
            app.pop_screen();
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

pub(super) async fn watch_videos_sequence(app: &mut App, videos: &[Video], quality: &str) -> usize {
    player::reset_playback_stopped();
    let mut consumed = 0;
    for (idx, video) in videos.iter().enumerate() {
        watch_video(app, video, quality).await;
        if player::take_playback_stopped() {
            return idx;
        }
        consumed = idx + 1;
    }
    consumed
}

async fn run_ytdlp_download(
    url: &str,
    download_dir: &std::path::Path,
    clients: &str,
    sponsorblock: &str,
    audio_only: bool,
) -> Result<()> {
    let mut args = if audio_only {
        player::ytdlp_download_audio_args(url, download_dir, clients)
    } else {
        player::ytdlp_download_args(url, download_dir, clients)
    };
    args.extend(player::ytdlp_sponsorblock_args(sponsorblock, url));
    let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    player::run_background(&args_str).await
}

pub(super) async fn video_action_execute(app: &mut App, video: &Video, action: &str) {
    let quality = &app.config.youtube.video_quality.clone();
    let download_dir = app.config.youtube.download_directory.clone();
    let sponsorblock = app.config.youtube.sponsorblock.clone();
    let clients = app.config.youtube.ytdlp_client.clone();

    match action {
        "Watch" => {
            watch_video(app, video, quality).await;
        }
        "Watch (Select Quality)" => {
            app.push_screen(Screen::QualitySelect(QualitySelectScreen {
                video: video.clone(),
                options: quality_options(),
                selected: 0,
            }));
        }
        "Play All" => {
            let playlist_url = video.playlist_url.as_deref().unwrap_or(&video.url);
            let animated = app.config.youtube.playback_animation;
            if animated {
                let playlist_url = playlist_url.to_string();
                let title = video.title.clone();
                let fetched =
                    player::while_buffering(&title, youtube::fetch_playlist(&playlist_url, 100))
                        .await;
                player::mark_tui_suspended();
                match fetched {
                    Some(Ok(videos)) if !videos.is_empty() => {
                        watch_videos_sequence(app, &videos, quality).await;
                    }
                    Some(Ok(_)) => app.set_info("Playlist is empty."),
                    Some(Err(err)) => app.set_error(format!("Playlist failed: {err}")),
                    None => {}
                }
            } else {
                let mut args =
                    player::mpv_watch_args(playlist_url, &video.title, quality, &clients);
                player::extend_mpv_options(
                    &mut args,
                    player::mpv_sponsorblock_args(&sponsorblock, playlist_url),
                );
                let _ = player::launch_player(args, &video.title.clone(), animated).await;
            }
        }
        "Download" => {
            let url = video.url.clone();
            let video_clone = video.clone();
            let dl_dir = download_dir.clone();
            let tx = app.tx.clone();
            let title = video.title.clone();
            let sb = sponsorblock.clone();
            let clients = clients.clone();
            let quality = quality.to_string();
            tokio::spawn(async move {
                let _ = tx.send(AppEvent::DownloadStarted(format!("Downloading: {}", title)));
                let direct_error = if sb.trim().is_empty() {
                    match crate::download::download(&video_clone, &quality, &dl_dir, false).await {
                        Ok(_) => {
                            let _ = tx.send(AppEvent::StatusMessage(format!(
                                "Download complete: {}",
                                title
                            )));
                            return;
                        }
                        Err(err) => Some(err.to_string()),
                    }
                } else {
                    None
                };
                match run_ytdlp_download(&url, &dl_dir, &clients, &sb, false).await {
                    Ok(_) => {
                        let _ = tx.send(AppEvent::StatusMessage(format!(
                            "Download complete: {}",
                            title
                        )));
                    }
                    Err(e) => {
                        let detail = match direct_error {
                            Some(direct) => format!("{e} (direct: {direct})"),
                            None => e.to_string(),
                        };
                        let _ = tx.send(AppEvent::Error(format!(
                            "Download failed: {} — {}",
                            title, detail
                        )));
                    }
                }
            });
        }
        "Download (Audio Only)" => {
            let url = video.url.clone();
            let video_clone = video.clone();
            let dl_dir = download_dir.clone();
            let tx = app.tx.clone();
            let title = video.title.clone();
            let sb = sponsorblock.clone();
            let clients = clients.clone();
            let quality = quality.to_string();
            tokio::spawn(async move {
                let _ = tx.send(AppEvent::DownloadStarted(format!(
                    "Downloading audio: {}",
                    title
                )));
                let direct_error = if sb.trim().is_empty() {
                    match crate::download::download(&video_clone, &quality, &dl_dir, true).await {
                        Ok(_) => {
                            let _ = tx.send(AppEvent::StatusMessage(format!(
                                "Audio download complete: {}",
                                title
                            )));
                            return;
                        }
                        Err(err) => Some(err.to_string()),
                    }
                } else {
                    None
                };
                match run_ytdlp_download(&url, &dl_dir, &clients, &sb, true).await {
                    Ok(_) => {
                        let _ = tx.send(AppEvent::StatusMessage(format!(
                            "Audio download complete: {}",
                            title
                        )));
                    }
                    Err(e) => {
                        let detail = match direct_error {
                            Some(direct) => format!("{e} (direct: {direct})"),
                            None => e.to_string(),
                        };
                        let _ = tx.send(AppEvent::Error(format!(
                            "Audio download failed: {} — {}",
                            title, detail
                        )));
                    }
                }
            });
        }
        "Download All" => {
            let playlist_url = video
                .playlist_url
                .clone()
                .unwrap_or_else(|| video.url.clone());
            let dl_dir = download_dir.clone();
            let tx = app.tx.clone();
            let sb = sponsorblock.clone();
            let clients = clients.clone();
            tokio::spawn(async move {
                let mut args = player::ytdlp_download_args(&playlist_url, &dl_dir, &clients);
                args.extend(player::ytdlp_sponsorblock_args(&sb, &playlist_url));
                let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                let _ = tx.send(AppEvent::DownloadStarted("Downloading all…".to_string()));
                match player::run_background(&args_str).await {
                    Ok(_) => {
                        let _ = tx.send(AppEvent::StatusMessage(
                            "Download all complete.".to_string(),
                        ));
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::Error(format!("Download all failed: {}", e)));
                    }
                }
            });
        }
        "Download All (Audio Only)" => {
            let playlist_url = video
                .playlist_url
                .clone()
                .unwrap_or_else(|| video.url.clone());
            let dl_dir = download_dir.clone();
            let tx = app.tx.clone();
            let sb = sponsorblock.clone();
            let clients = clients.clone();
            tokio::spawn(async move {
                let mut args = player::ytdlp_download_audio_args(&playlist_url, &dl_dir, &clients);
                args.extend(player::ytdlp_sponsorblock_args(&sb, &playlist_url));
                let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                let _ = tx.send(AppEvent::DownloadStarted(
                    "Downloading all audio…".to_string(),
                ));
                match player::run_background(&args_str).await {
                    Ok(_) => {
                        let _ = tx.send(AppEvent::StatusMessage(
                            "Download all audio complete.".to_string(),
                        ));
                    }
                    Err(e) => {
                        let _ =
                            tx.send(AppEvent::Error(format!("Download all audio failed: {}", e)));
                    }
                }
            });
        }
        "Save" => {
            youtube::save_video(video).ok();
            app.saved_ids.insert(video.id.clone());
            app.set_success(format!("Saved: {}", video.title));
        }
        "UnSave" => {
            youtube::unsave_video(&video.id).ok();
            app.saved_ids.remove(&video.id);
            app.set_success(format!("Removed from saved: {}", video.title));
        }
        "Save Playlist" => {
            youtube::save_playlist_as_custom(video).ok();
            app.set_success("Playlist saved to custom playlists.");
        }
        "Add to Queue" => {
            if app.queue.iter().any(|q| q.id == video.id) {
                app.set_info(format!("Already queued: {}", video.title));
            } else {
                app.queue.push(video.clone());
                app.set_success(format!("Queued ({}): {}", app.queue.len(), video.title));
            }
        }
        "Open in Browser" => {
            let url = video.url.clone();
            open_url_in_browser(&url);
            app.set_info(format!("Opening: {}", url));
        }
        "Back" => {
            app.pop_screen();
        }
        _ => {}
    }
}

pub(super) async fn handle_channel_actions(
    app: &mut App,
    key: event::KeyEvent,
    mut ca: ChannelActionsScreen,
) {
    let items = match ca.platform {
        Platform::Youtube => channel_action_items(ca.subscribed, app.config.youtube.show_shorts),
        Platform::Peertube => peertube_channel_action_items(ca.subscribed),
    };
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if ca.selected > 0 {
                ca.selected -= 1;
            }
            *app.current_screen_mut() = Screen::ChannelActions(ca);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if ca.selected + 1 < items.len() {
                ca.selected += 1;
            }
            *app.current_screen_mut() = Screen::ChannelActions(ca);
        }
        KeyCode::Enter => {
            let tab = &items[ca.selected];
            let channel_url = ca.channel.url.clone();

            if ca.platform == Platform::Peertube {
                peertube_channel_action(app, &mut ca, tab.clone()).await;
                return;
            }

            if tab == "Subscribe" {
                match youtube::subscribe_channel(&channel_url) {
                    Ok(()) => {
                        ca.subscribed = true;
                        app.set_success(format!("Subscribed to {}", ca.channel.name));
                        *app.current_screen_mut() = Screen::ChannelActions(ca);
                    }
                    Err(e) => app.set_error(format!("Failed to subscribe: {e}")),
                }
                return;
            }

            if tab == "Unsubscribe" {
                match youtube::unsubscribe_channel(&channel_url) {
                    Ok(()) => {
                        ca.subscribed = false;
                        app.set_success(format!("Unsubscribed from {}", ca.channel.name));
                        *app.current_screen_mut() = Screen::ChannelActions(ca);
                        drop_channel_from_parent_list(app, &channel_url);
                    }
                    Err(e) => app.set_error(format!("Failed to unsubscribe: {e}")),
                }
                return;
            }

            if tab == "Search" {
                app.push_screen(Screen::SearchInput(SearchInputScreen {
                    prompt: format!("Search {}", ca.channel.name),
                    input: String::new(),
                    context: SearchContext::ChannelSearch(channel_url),
                }));
                return;
            }

            let tab_path = match tab.as_str() {
                "Videos" => "/videos",
                "Shorts" => "/shorts",
                "Streams" => "/streams",
                "Playlists" => "/playlists",
                _ => return,
            };

            let tx = app.tx.clone();
            let url = format!("{}{}", channel_url.trim_end_matches('/'), tab_path);
            let limit = app.config.youtube.no_of_search_results as u32;
            let tab_name = tab.clone();
            let channel_url_clone = channel_url.clone();
            app.loading = Some(format!("Loading {}…", tab));

            tokio::spawn(async move {
                match youtube::fetch_playlist(&url, limit).await {
                    Ok(items) => {
                        let clm = Some(ChannelTabLoadMore {
                            url: url.clone(),
                            context: ListContext::ChannelTab(channel_url_clone.clone()),
                            title: tab_name.clone(),
                            current_playlist_end: limit,
                            page_size: limit,
                            label: "── Load More ──".to_string(),
                        });
                        let _ = tx.send(AppEvent::VideoResults {
                            items,
                            context: ListContext::ChannelTab(channel_url_clone),
                            title: tab_name,
                            channel_load_more: clm,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::Error(e.to_string()));
                    }
                }
            });
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

fn drop_channel_from_parent_list(app: &mut App, channel_url: &str) {
    let target = channel_url.trim().trim_end_matches('/');
    let Some(Screen::List(ls)) = app
        .screen_stack
        .iter_mut()
        .rev()
        .find(|s| matches!(s, Screen::List(_)))
    else {
        return;
    };
    if !matches!(ls.context, ListContext::SelectChannelToBrowse) {
        return;
    }
    ls.items.retain(|i| match &i.data {
        ItemData::Channel(ch) => ch.url.trim().trim_end_matches('/') != target,
        _ => true,
    });
    let rows = ls.total_rows();
    if ls.selected >= rows {
        ls.selected = rows.saturating_sub(1);
    }
    ls.scroll_offset = ls.scroll_offset.min(ls.selected);
}

pub(super) async fn handle_twitch_stream_actions(
    app: &mut App,
    key: event::KeyEvent,
    mut sa: TwitchStreamActionsScreen,
) {
    let items = twitch_stream_action_items(twitch::is_followed(&sa.stream.login));
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if sa.selected > 0 {
                sa.selected -= 1;
            }
            *app.current_screen_mut() = Screen::TwitchStreamActions(sa);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sa.selected + 1 < items.len() {
                sa.selected += 1;
            }
            *app.current_screen_mut() = Screen::TwitchStreamActions(sa);
        }
        KeyCode::Enter => {
            let action = &items[sa.selected];

            match action.as_str() {
                "Watch Stream" => {
                    watch_live_stream(app, &sa.stream, false).await;
                }
                "Open Chat" => {
                    let channel = sa.stream.login.clone();
                    let tx = app.tx.clone();
                    let chat_screen = ChatScreen {
                        channel: channel.clone(),
                        messages: std::collections::VecDeque::new(),
                        scroll_offset: 0,
                        connected: false,
                        status: "Connecting…".to_string(),
                    };
                    app.pop_screen();
                    app.push_screen(Screen::TwitchChat(chat_screen));
                    chat::spawn_chat_task(channel, tx);
                }
                "Watch + Chat" => {
                    watch_live_stream(app, &sa.stream, true).await;

                    let channel = sa.stream.login.clone();
                    let tx = app.tx.clone();
                    let chat_screen = ChatScreen {
                        channel: channel.clone(),
                        messages: std::collections::VecDeque::new(),
                        scroll_offset: 0,
                        connected: false,
                        status: "Connecting…".to_string(),
                    };
                    app.pop_screen();
                    app.push_screen(Screen::TwitchChat(chat_screen));
                    chat::spawn_chat_task(channel, tx);
                }
                "Watch VODs" => {
                    let login = sa.stream.login.clone();
                    app.push_screen(Screen::List(super::list::build_vod_type_list(&login)));
                }
                "Follow" => {
                    match twitch::follow(&sa.stream.login) {
                        Ok(_) => app.set_success(format!("Followed {}", sa.stream.login)),
                        Err(e) => app.set_error(format!("Follow failed: {}", e)),
                    }
                    *app.current_screen_mut() = Screen::TwitchStreamActions(sa);
                }
                "Unfollow" => {
                    match twitch::unfollow(&sa.stream.login) {
                        Ok(_) => app.set_success(format!("Unfollowed {}", sa.stream.login)),
                        Err(e) => app.set_error(format!("Unfollow failed: {}", e)),
                    }
                    *app.current_screen_mut() = Screen::TwitchStreamActions(sa);
                }
                "Back" => {
                    app.pop_screen();
                }
                _ => {}
            }
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

pub(super) async fn handle_twitch_vod_actions(
    app: &mut App,
    key: event::KeyEvent,
    mut va: TwitchVodActionsScreen,
) {
    let items = twitch_vod_action_items();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if va.selected > 0 {
                va.selected -= 1;
            }
            *app.current_screen_mut() = Screen::TwitchVodActions(va);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if va.selected + 1 < items.len() {
                va.selected += 1;
            }
            *app.current_screen_mut() = Screen::TwitchVodActions(va);
        }
        KeyCode::Enter => {
            let action = &items[va.selected];
            match action.as_str() {
                "Watch VOD" => {
                    let quality = app.config.youtube.video_quality.clone();
                    let mut args = player::mpv_watch_args(&va.vod.url, &va.vod.title, &quality, "");
                    if app.config.youtube.watch_progress && !va.vod.id.is_empty() {
                        let key = format!("twitchvod_{}", va.vod.id);
                        if let Some(start) = crate::progress::resume_position(&key) {
                            player::push_mpv_option(&mut args, format!("--start={}", start as u64));
                        }
                        let socket = crate::progress::socket_path();
                        player::extend_mpv_options(
                            &mut args,
                            crate::progress::mpv_ipc_args(&socket),
                        );
                        tokio::spawn(crate::progress::track(socket, key));
                    }
                    let animated = app.config.youtube.playback_animation;
                    let _ = player::launch_player(args, &va.vod.title.clone(), animated).await;
                }
                "Download" => {
                    let url = va.vod.url.clone();
                    let dl_dir = app.config.youtube.download_directory.clone();
                    let tx = app.tx.clone();
                    let title = va.vod.title.clone();
                    tokio::spawn(async move {
                        let args = player::ytdlp_download_args(&url, &dl_dir, "");
                        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                        let _ = tx.send(AppEvent::DownloadStarted(format!(
                            "Downloading VOD: {}",
                            title
                        )));
                        match player::run_background(&args_str).await {
                            Ok(_) => {
                                let _ = tx.send(AppEvent::StatusMessage(
                                    "VOD download complete.".to_string(),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvent::Error(format!(
                                    "VOD download failed: {} — {}",
                                    title, e
                                )));
                            }
                        }
                    });
                }
                "Open in Browser" => {
                    let url = va.vod.url.clone();
                    open_url_in_browser(&url);
                }
                "Back" => {
                    app.pop_screen();
                }
                _ => {}
            }
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

pub(super) async fn handle_kick_stream_actions(
    app: &mut App,
    key: event::KeyEvent,
    mut sa: KickStreamActionsScreen,
) {
    let items = kick_stream_action_items(kick::is_followed(&sa.stream.slug));
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if sa.selected > 0 {
                sa.selected -= 1;
            }
            *app.current_screen_mut() = Screen::KickStreamActions(sa);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if sa.selected + 1 < items.len() {
                sa.selected += 1;
            }
            *app.current_screen_mut() = Screen::KickStreamActions(sa);
        }
        KeyCode::Enter => {
            let action = &items[sa.selected];
            match action.as_str() {
                "Watch Stream" => {
                    watch_kick_stream(app, &sa.stream, false).await;
                }
                "Watch VODs" => {
                    let slug = sa.stream.slug.clone();
                    app.pop_screen();
                    super::list::kick_vods_for(app, &slug);
                }
                "Follow" => {
                    match kick::follow(&sa.stream.slug) {
                        Ok(_) => app.set_success(format!("Followed {}", sa.stream.slug)),
                        Err(e) => app.set_error(format!("Follow failed: {}", e)),
                    }
                    *app.current_screen_mut() = Screen::KickStreamActions(sa);
                }
                "Unfollow" => {
                    match kick::unfollow(&sa.stream.slug) {
                        Ok(_) => app.set_success(format!("Unfollowed {}", sa.stream.slug)),
                        Err(e) => app.set_error(format!("Unfollow failed: {}", e)),
                    }
                    *app.current_screen_mut() = Screen::KickStreamActions(sa);
                }
                "Back" => {
                    app.pop_screen();
                }
                _ => {}
            }
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

pub(super) async fn handle_kick_vod_actions(
    app: &mut App,
    key: event::KeyEvent,
    mut va: KickVodActionsScreen,
) {
    let items = kick_vod_action_items();
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if va.selected > 0 {
                va.selected -= 1;
            }
            *app.current_screen_mut() = Screen::KickVodActions(va);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if va.selected + 1 < items.len() {
                va.selected += 1;
            }
            *app.current_screen_mut() = Screen::KickVodActions(va);
        }
        KeyCode::Enter => {
            let action = &items[va.selected];
            match action.as_str() {
                "Watch VOD" => {
                    watch_kick_vod(app, &va.vod).await;
                }
                "Download" => {
                    let url = va.vod.url.clone();
                    let dl_dir = app.config.youtube.download_directory.clone();
                    let tx = app.tx.clone();
                    let title = va.vod.title.clone();
                    tokio::spawn(async move {
                        let args = player::ytdlp_download_args(&url, &dl_dir, "");
                        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                        let _ = tx.send(AppEvent::DownloadStarted(format!(
                            "Downloading VOD: {}",
                            title
                        )));
                        match player::run_background(&args_str).await {
                            Ok(_) => {
                                let _ = tx.send(AppEvent::StatusMessage(
                                    "VOD download complete.".to_string(),
                                ));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvent::Error(format!(
                                    "VOD download failed: {} — {}",
                                    title, e
                                )));
                            }
                        }
                    });
                }
                "Open in Browser" => {
                    let url = va.vod.url.clone();
                    open_url_in_browser(&url);
                }
                "Back" => {
                    app.pop_screen();
                }
                _ => {}
            }
        }
        KeyCode::Esc => {
            app.pop_screen();
        }
        _ => {}
    }
}

async fn peertube_channel_action(app: &mut App, ca: &mut ChannelActionsScreen, action: String) {
    let handle = peertube::parse_handle(&ca.channel.url).unwrap_or_else(|| ca.channel.url.clone());

    match action.as_str() {
        "Videos" => {
            let tx = app.tx.clone();
            let limit = app.config.youtube.no_of_search_results as u32;
            let title = ca.channel.name.clone();
            app.loading = Some(format!("Loading {}…", handle));
            tokio::spawn(async move {
                match peertube::fetch_channel_videos(&handle, limit).await {
                    Ok(items) => {
                        let _ = tx.send(AppEvent::VideoResults {
                            items,
                            context: ListContext::VideoActions,
                            title,
                            channel_load_more: None,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::Error(e.to_string()));
                    }
                }
            });
        }
        "Subscribe" => match peertube::subscribe(&handle) {
            Ok(()) => {
                ca.subscribed = true;
                app.set_success(format!("Subscribed to {}", handle));
                *app.current_screen_mut() = Screen::ChannelActions(ca.clone());
            }
            Err(e) => app.set_error(format!("Failed to subscribe: {e}")),
        },
        "Unsubscribe" => match peertube::unsubscribe(&handle) {
            Ok(()) => {
                ca.subscribed = false;
                app.set_success(format!("Unsubscribed from {}", handle));
                *app.current_screen_mut() = Screen::ChannelActions(ca.clone());
            }
            Err(e) => app.set_error(format!("Failed to unsubscribe: {e}")),
        },
        "Open in Browser" => {
            let url = ca.channel.url.clone();
            open_url_in_browser(&url);
            app.set_info(format!("Opening: {}", url));
        }
        _ => {}
    }
}
