//! Watch-progress tracking via the mpv JSON IPC socket.
//!
//! When a video is played, mpv is started with `--input-ipc-server` and a
//! background task polls `time-pos`/`duration` every couple of seconds,
//! persisting the position to disk. The next "Watch" of the same video
//! resumes from the stored position with `--start`. Videos watched past 90%
//! are considered finished and their entry is removed.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEntry {
    /// Playback position in seconds.
    pub position: f64,
    /// Total duration in seconds (0 when unknown).
    pub duration: f64,
    /// Unix timestamp of the last update.
    pub updated_at: u64,
}

const FINISHED_FRACTION: f64 = 0.90;
/// Don't bother resuming inside the first 30 seconds.
const MIN_RESUME_SECS: f64 = 30.0;
/// Keep at most this many progress entries (oldest dropped first).
const MAX_ENTRIES: usize = 500;

pub fn progress_file() -> PathBuf {
    crate::config::youtube_cache_dir().join("watch_progress.json")
}

pub fn load_progress() -> HashMap<String, ProgressEntry> {
    std::fs::read_to_string(progress_file())
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

fn save_progress(map: &HashMap<String, ProgressEntry>) {
    let path = progress_file();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    if let Ok(json) = serde_json::to_string(map) {
        std::fs::write(path, json).ok();
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Record the current position for a video; removes the entry once the
/// position passes the finished threshold.
pub fn update_entry(video_id: &str, position: f64, duration: f64) {
    let mut map = load_progress();
    let finished = duration > 0.0 && position / duration >= FINISHED_FRACTION;
    if finished {
        map.remove(video_id);
    } else {
        map.insert(
            video_id.to_string(),
            ProgressEntry {
                position,
                duration,
                updated_at: now_unix(),
            },
        );
        if map.len() > MAX_ENTRIES {
            let mut by_age: Vec<(String, u64)> =
                map.iter().map(|(k, v)| (k.clone(), v.updated_at)).collect();
            by_age.sort_by_key(|(_, t)| *t);
            for (k, _) in by_age.iter().take(map.len() - MAX_ENTRIES) {
                map.remove(k);
            }
        }
    }
    save_progress(&map);
}

/// Position (seconds) to resume `video_id` from, if it is worth resuming.
pub fn resume_position(video_id: &str) -> Option<f64> {
    let map = load_progress();
    let entry = map.get(video_id)?;
    if entry.position < MIN_RESUME_SECS {
        return None;
    }
    if entry.duration > 0.0 && entry.position / entry.duration >= FINISHED_FRACTION {
        return None;
    }
    Some(entry.position)
}

/// Fresh, unique IPC socket path for one mpv invocation.
pub fn socket_path() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    crate::config::youtube_cache_dir().join(format!("mpv-{}-{}.sock", std::process::id(), nanos))
}

/// mpv arguments enabling the IPC server on `socket`.
pub fn mpv_ipc_args(socket: &std::path::Path) -> Vec<String> {
    vec![format!("--input-ipc-server={}", socket.display())]
}

/// Live playback state polled from mpv over IPC, shared with whoever is
/// drawing the now-playing animation.
#[derive(Debug, Clone, Default)]
pub struct PlaybackState {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub paused: bool,
    pub volume: Option<f64>,
    /// The IPC socket connected at least once.
    pub connected: bool,
    /// The polling task has ended (mpv gone, or never appeared).
    pub finished: bool,
}

const REQ_TIME_POS: i64 = 201;
const REQ_DURATION: i64 = 202;
const REQ_PAUSE: i64 = 203;
const REQ_VOLUME: i64 = 204;

/// Fold one IPC reply line into `state`. Unrelated lines (events, replies
/// to commands sent by the caller) are ignored.
pub fn apply_ipc_reply(state: &mut PlaybackState, json: &serde_json::Value) {
    let Some(data) = json.get("data") else { return };
    match json.get("request_id").and_then(|i| i.as_i64()) {
        Some(REQ_TIME_POS) => state.position = data.as_f64(),
        Some(REQ_DURATION) => state.duration = data.as_f64(),
        Some(REQ_PAUSE) => {
            if let Some(paused) = data.as_bool() {
                state.paused = paused;
            }
        }
        Some(REQ_VOLUME) => state.volume = data.as_f64(),
        _ => {}
    }
}

fn poll_request() -> String {
    format!(
        "{{\"command\":[\"get_property\",\"time-pos\"],\"request_id\":{REQ_TIME_POS}}}\n\
         {{\"command\":[\"get_property\",\"duration\"],\"request_id\":{REQ_DURATION}}}\n\
         {{\"command\":[\"get_property\",\"pause\"],\"request_id\":{REQ_PAUSE}}}\n\
         {{\"command\":[\"get_property\",\"volume\"],\"request_id\":{REQ_VOLUME}}}\n"
    )
}

/// Spawn a background mpv IPC session on `socket`: polls position/duration/
/// pause/volume into a shared [`PlaybackState`] and writes any command lines
/// sent on the returned channel (one JSON object per line, newline added
/// here). The task ends by itself when mpv exits or never appears.
#[cfg(unix)]
pub fn spawn_ipc_session(
    socket: PathBuf,
) -> (
    std::sync::Arc<std::sync::Mutex<PlaybackState>>,
    tokio::sync::mpsc::UnboundedSender<String>,
) {
    use std::collections::VecDeque;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let state = std::sync::Arc::new(std::sync::Mutex::new(PlaybackState::default()));
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let task_state = state.clone();
    tokio::spawn(async move {
        // mpv creates the socket shortly after startup. Commands sent
        // before the connection lands buffer in the channel meanwhile.
        let mut stream = None;
        for _ in 0..30 {
            match UnixStream::connect(&socket).await {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            }
        }
        let Some(stream) = stream else {
            task_state.lock().unwrap().finished = true;
            let _ = std::fs::remove_file(&socket);
            return;
        };
        task_state.lock().unwrap().connected = true;

        let (read_half, mut write_half) = stream.into_split();
        let mut lines = BufReader::new(read_half).lines();
        let mut pending: VecDeque<String> = VecDeque::new();

        'outer: loop {
            let mut request = String::new();
            while let Some(cmd) = pending.pop_front() {
                request.push_str(&cmd);
                request.push('\n');
            }
            while let Ok(cmd) = cmd_rx.try_recv() {
                request.push_str(&cmd);
                request.push('\n');
            }
            request.push_str(&poll_request());
            if write_half.write_all(request.as_bytes()).await.is_err() {
                break;
            }

            // Read replies (interleaved with events) for a short window.
            // A command arriving mid-window is written straight away, so
            // `q` in the animation does not wait for the next poll.
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(400);
            loop {
                tokio::select! {
                    line = tokio::time::timeout_at(deadline, lines.next_line()) => {
                        match line {
                            Ok(Ok(Some(line))) => {
                                if let Ok(json) =
                                    serde_json::from_str::<serde_json::Value>(&line)
                                {
                                    let mut st = task_state.lock().unwrap();
                                    apply_ipc_reply(&mut st, &json);
                                }
                            }
                            Ok(Ok(None)) | Ok(Err(_)) => break 'outer, // socket closed
                            Err(_) => break, // poll window over
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(cmd) => {
                                let line = format!("{cmd}\n");
                                if write_half.write_all(line.as_bytes()).await.is_err() {
                                    break 'outer;
                                }
                            }
                            None => {
                                // Sender dropped; keep polling state.
                                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                                break;
                            }
                        }
                    }
                }
            }

            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }

        {
            let mut st = task_state.lock().unwrap();
            st.connected = false;
            st.finished = true;
        }
        let _ = std::fs::remove_file(&socket);
    });
    (state, cmd_tx)
}

#[cfg(not(unix))]
pub fn spawn_ipc_session(
    _socket: PathBuf,
) -> (
    std::sync::Arc<std::sync::Mutex<PlaybackState>>,
    tokio::sync::mpsc::UnboundedSender<String>,
) {
    let state = std::sync::Arc::new(std::sync::Mutex::new(PlaybackState {
        finished: true,
        ..Default::default()
    }));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    (state, tx)
}

/// Poll the mpv IPC socket until mpv exits, persisting progress as we go.
#[cfg(unix)]
pub async fn track(socket: PathBuf, video_id: String) {
    let (state, _cmd_tx) = spawn_ipc_session(socket);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let (position, duration, finished) = {
            let st = state.lock().unwrap();
            (st.position, st.duration, st.finished)
        };
        if let Some(p) = position {
            update_entry(&video_id, p, duration.unwrap_or(0.0));
        }
        if finished {
            break;
        }
    }
}

#[cfg(not(unix))]
pub async fn track(_socket: PathBuf, _video_id: String) {}

#[cfg(test)]
mod tests {
    use super::*;

    // Single test: the progress file is shared on disk and parallel tests
    // doing load-modify-write cycles would race each other.
    #[test]
    fn progress_file_roundtrip() {
        let id = format!("test-{}", std::process::id());
        update_entry(&id, 120.0, 600.0);
        assert_eq!(resume_position(&id), Some(120.0));
        // Finished → entry removed.
        update_entry(&id, 590.0, 600.0);
        assert_eq!(resume_position(&id), None);

        // Early positions are not worth resuming.
        update_entry(&id, 10.0, 600.0);
        assert_eq!(resume_position(&id), None);
        update_entry(&id, 595.0, 600.0); // cleanup
    }

    #[test]
    fn socket_paths_unique() {
        assert_ne!(socket_path(), socket_path());
    }

    #[test]
    fn ipc_replies_update_playback_state() {
        let mut st = PlaybackState::default();
        let reply = |id: i64, data: serde_json::Value| serde_json::json!({"request_id": id, "data": data, "error": "success"});
        apply_ipc_reply(&mut st, &reply(REQ_TIME_POS, serde_json::json!(42.5)));
        apply_ipc_reply(&mut st, &reply(REQ_DURATION, serde_json::json!(600)));
        apply_ipc_reply(&mut st, &reply(REQ_PAUSE, serde_json::json!(true)));
        apply_ipc_reply(&mut st, &reply(REQ_VOLUME, serde_json::json!(80)));
        assert_eq!(st.position, Some(42.5));
        assert_eq!(st.duration, Some(600.0));
        assert!(st.paused);
        assert_eq!(st.volume, Some(80.0));

        // Events and unknown request ids leave the state alone.
        apply_ipc_reply(
            &mut st,
            &serde_json::json!({"event": "property-change", "data": 1}),
        );
        apply_ipc_reply(&mut st, &reply(999, serde_json::json!(0)));
        assert_eq!(st.position, Some(42.5));
        assert!(st.paused);
    }

    #[test]
    fn poll_request_asks_for_all_properties() {
        let req = poll_request();
        for prop in ["time-pos", "duration", "pause", "volume"] {
            assert!(req.contains(prop), "{prop} missing from {req}");
        }
        assert_eq!(req.lines().count(), 4);
    }
}
