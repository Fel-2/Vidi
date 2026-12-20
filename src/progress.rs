use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEntry {
    pub position: f64,
    pub duration: f64,
    pub updated_at: u64,
}

const FINISHED_FRACTION: f64 = 0.90;
const MIN_RESUME_SECS: f64 = 30.0;
const MAX_ENTRIES: usize = 500;

pub fn progress_file() -> PathBuf {
    crate::config::youtube_cache_dir().join("watch_progress.json")
}

pub fn load_progress() -> HashMap<String, ProgressEntry> {
    let path = progress_file();
    let Ok(content) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let Ok(serde_json::Value::Object(entries)) = serde_json::from_str(&content) else {
        crate::state_store::preserve_corrupt_json(&path);
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for (key, value) in entries {
        let Ok(entry) = serde_json::from_value::<ProgressEntry>(value) else {
            continue;
        };
        if !entry.position.is_finite()
            || !entry.duration.is_finite()
            || entry.position < 0.0
            || entry.duration < 0.0
        {
            continue;
        }
        map.insert(key, entry);
    }
    map
}

fn save_progress(map: &HashMap<String, ProgressEntry>) {
    let path = progress_file();
    if let Ok(json) = serde_json::to_string(map) {
        let _ = crate::state_store::atomic_write_string(&path, &json);
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn update_entry(video_id: &str, position: f64, duration: f64) {
    if video_id.is_empty()
        || !position.is_finite()
        || !duration.is_finite()
        || position < 0.0
        || duration <= 0.0
    {
        return;
    }
    let path = progress_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _lock = match crate::state_store::state_lock(&path) {
        Ok(lock) => lock,
        Err(_) => return,
    };
    let mut map = load_progress();
    let finished = position / duration >= FINISHED_FRACTION;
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

pub fn resume_position(video_id: &str) -> Option<f64> {
    let map = load_progress();
    let entry = map.get(video_id)?;
    if !entry.position.is_finite() || !entry.duration.is_finite() {
        return None;
    }
    if entry.position < MIN_RESUME_SECS || entry.duration <= 0.0 {
        return None;
    }
    if entry.position / entry.duration >= FINISHED_FRACTION {
        return None;
    }
    Some(entry.position)
}

pub fn socket_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;
    static COUNTER: OnceLock<AtomicU64> = OnceLock::new();
    let n = COUNTER
        .get_or_init(|| AtomicU64::new(1))
        .fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    crate::config::youtube_cache_dir().join(format!(
        "mpv-{}-{}-{}.sock",
        std::process::id(),
        nanos,
        n
    ))
}

pub fn mpv_ipc_args(socket: &std::path::Path) -> Vec<String> {
    vec![format!("--input-ipc-server={}", socket.display())]
}

#[derive(Debug, Clone, Default)]
pub struct PlaybackState {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub paused: bool,
    pub volume: Option<f64>,
    pub connected: bool,
    pub finished: bool,
}

const REQ_TIME_POS: i64 = 201;
const REQ_DURATION: i64 = 202;
const REQ_PAUSE: i64 = 203;
const REQ_VOLUME: i64 = 204;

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

#[cfg(unix)]
pub fn spawn_ipc_session(
    socket: PathBuf,
) -> (
    std::sync::Arc<std::sync::Mutex<PlaybackState>>,
    tokio::sync::mpsc::UnboundedSender<String>,
) {
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    type SessionEntry = (
        Weak<Mutex<PlaybackState>>,
        tokio::sync::mpsc::UnboundedSender<String>,
    );
    static IPC_SESSIONS: OnceLock<Mutex<HashMap<PathBuf, SessionEntry>>> = OnceLock::new();
    let sessions = IPC_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = sessions.lock() {
        if let Some((weak, tx)) = map.get(&socket) {
            if let Some(state) = weak.upgrade() {
                let active = state.lock().map(|st| !st.finished).unwrap_or(false);
                if active {
                    return (state, tx.clone());
                }
            }
        }
    }

    let state = std::sync::Arc::new(std::sync::Mutex::new(PlaybackState::default()));
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    if let Ok(mut map) = sessions.lock() {
        map.insert(socket.clone(), (Arc::downgrade(&state), cmd_tx.clone()));
    }
    let task_state = state.clone();
    let task_socket = socket.clone();
    tokio::spawn(async move {
        let mut stream = None;
        for _ in 0..30 {
            match UnixStream::connect(&task_socket).await {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            }
        }
        let Some(stream) = stream else {
            task_state.lock().unwrap().finished = true;
            let _ = std::fs::remove_file(&task_socket);
            if let Ok(mut map) = sessions.lock() {
                map.remove(&task_socket);
            }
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
                            Ok(Ok(None)) | Ok(Err(_)) => break 'outer,
                            Err(_) => break,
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
        let _ = std::fs::remove_file(&task_socket);
        if let Ok(mut map) = sessions.lock() {
            map.remove(&task_socket);
        }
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

#[cfg(unix)]
pub async fn track(socket: PathBuf, video_id: String) {
    let (state, _cmd_tx) = spawn_ipc_session(socket);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let (position, duration, finished) = {
            let st = state.lock().unwrap();
            (st.position, st.duration, st.finished)
        };
        if let (Some(p), Some(d)) = (position, duration) {
            update_entry(&video_id, p, d);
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

    #[test]
    fn progress_file_roundtrip() {
        let id = format!("test-{}", std::process::id());
        update_entry(&id, 120.0, 600.0);
        assert_eq!(resume_position(&id), Some(120.0));
        update_entry(&id, 590.0, 600.0);
        assert_eq!(resume_position(&id), None);

        update_entry(&id, 10.0, 600.0);
        assert_eq!(resume_position(&id), None);
        update_entry(&id, 595.0, 600.0);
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
