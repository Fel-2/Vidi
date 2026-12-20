use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::AbortHandle;

use crate::innertube::DirectStream;

const CHUNK_SIZE: u64 = 1024 * 1024;
const FIRST_CHUNK_SIZE: u64 = 256 * 1024;
const PREFETCH: usize = 2;
const MAX_CONNECTIONS: usize = 32;
const CHANNEL_CAPACITY: usize = 64;

static LAST_PROXY_ERROR: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
    std::sync::OnceLock::new();
static PROXY_FATAL_ERROR: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
    std::sync::OnceLock::new();

pub(crate) fn fatal_error() -> Option<String> {
    PROXY_FATAL_ERROR
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

pub(crate) fn clear_proxy_fatal() {
    if let Ok(mut g) = PROXY_FATAL_ERROR
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
    {
        *g = None;
    }
}

fn set_fatal_error(message: impl Into<String>) {
    let message = message.into();
    note_error(message.clone());
    log_error_to_cache(&message);
    if let Ok(mut g) = PROXY_FATAL_ERROR
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
    {
        if g.is_none() {
            *g = Some(message);
        }
    }
}

fn note_error(message: impl Into<String>) {
    let slot = LAST_PROXY_ERROR.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(message.into());
    }
}

pub(crate) fn take_last_error() -> Option<String> {
    let slot = LAST_PROXY_ERROR.get_or_init(|| std::sync::Mutex::new(None));
    slot.lock().ok().and_then(|mut g| g.take())
}

fn log_error_to_cache(message: &str) {
    let path = crate::config::youtube_cache_dir().join("proxy-last-error.log");
    let _ = crate::state_store::ensure_private_file(&path);
    let line = format!(
        "{} {}\n",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        message
    );
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub(crate) struct StreamProxy {
    pub video_url: String,
    pub audio_url: Option<String>,
    abort: AbortHandle,
    tasks: Arc<Mutex<Vec<AbortHandle>>>,
}

impl Drop for StreamProxy {
    fn drop(&mut self) {
        self.abort.abort();
        if let Ok(mut tasks) = self.tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
    }
}

fn spawn_tracked<F>(tasks: &Arc<Mutex<Vec<AbortHandle>>>, fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let handle = tokio::spawn(fut).abort_handle();
    if let Ok(mut list) = tasks.lock() {
        list.retain(|h| !h.is_finished());
        list.push(handle);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Track {
    Video,
    Audio,
}

#[derive(Clone)]
pub(crate) struct Source {
    url: String,
    user_agent: String,
    total: u64,
    content_type: String,
}

struct RefreshSpec {
    video_id: String,
    quality: String,
}

#[derive(Default)]
struct RefreshState {
    refreshes: usize,
    last_refresh: Option<std::time::Instant>,
    generation: u64,
}

struct Sources {
    client: reqwest::Client,
    video: Mutex<Source>,
    audio: Option<Mutex<Source>>,
    video_path: String,
    audio_path: String,
    expected_host: String,
    connections: Arc<Semaphore>,
    upstream_slots: Arc<Semaphore>,
    tasks: Arc<Mutex<Vec<AbortHandle>>>,
    refresh: Option<RefreshSpec>,
    refresh_state: tokio::sync::Mutex<RefreshState>,
}

impl Sources {
    fn track_source(&self, track: Track) -> Option<Source> {
        match track {
            Track::Video => self.video.lock().ok().map(|s| s.clone()),
            Track::Audio => self
                .audio
                .as_ref()
                .and_then(|m| m.lock().ok().map(|s| s.clone())),
        }
    }

    fn replace_source(&self, track: Track, source: Source) {
        match track {
            Track::Video => {
                if let Ok(mut guard) = self.video.lock() {
                    *guard = source;
                }
            }
            Track::Audio => {
                if let Some(slot) = &self.audio {
                    if let Ok(mut guard) = slot.lock() {
                        *guard = source;
                    }
                }
            }
        }
    }

    async fn refresh_track(&self, track: Track, failed_url: &str) -> Result<Source> {
        let Some(spec) = self.refresh.as_ref() else {
            anyhow::bail!("no direct refresh context for stream");
        };
        let mut state = self.refresh_state.lock().await;
        let current = self.track_source(track).context("missing stream track")?;
        if current.url != failed_url {
            return Ok(current);
        }
        if state.refreshes >= 4
            || state
                .last_refresh
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
        {
            anyhow::bail!("stream URL refresh budget/cooldown exhausted");
        }
        let fresh = crate::innertube::resolve_direct_stream(&spec.video_id, &spec.quality)
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        let old_video = self
            .track_source(Track::Video)
            .context("missing video track")?;
        if !fresh
            .video_content_type
            .eq_ignore_ascii_case(&old_video.content_type)
            || fresh.video_length != Some(old_video.total)
            || fresh.audio_url.is_some() != self.audio.is_some()
        {
            anyhow::bail!("refreshed stream format changed; restart playback required");
        }
        if let Some(old_audio) = self.track_source(Track::Audio) {
            let Some(new_audio_ctype) = fresh.audio_content_type.as_deref() else {
                anyhow::bail!("refreshed stream missing audio format");
            };
            if fresh.audio_length != Some(old_audio.total)
                || !new_audio_ctype.eq_ignore_ascii_case(&old_audio.content_type)
            {
                anyhow::bail!("refreshed audio format changed; restart playback required");
            }
        }
        let ua = fresh.user_agent.clone();
        self.replace_source(
            Track::Video,
            Source {
                url: fresh.video_url,
                user_agent: ua.clone(),
                total: old_video.total,
                content_type: old_video.content_type,
            },
        );
        if let (Some(old_audio), Some(new_audio_url)) =
            (self.track_source(Track::Audio), fresh.audio_url)
        {
            self.replace_source(
                Track::Audio,
                Source {
                    url: new_audio_url,
                    user_agent: ua,
                    total: old_audio.total,
                    content_type: old_audio.content_type,
                },
            );
        }
        state.refreshes += 1;
        state.last_refresh = Some(std::time::Instant::now());
        state.generation += 1;
        self.track_source(track)
            .context("track missing after refresh")
    }
}

struct ChunkStream {
    rx: mpsc::Receiver<Result<Vec<u8>, String>>,
}

fn random_token() -> String {
    use std::io::Read;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = [0u8; 24];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        if file.read_exact(&mut bytes).is_ok() {
            return bytes
                .iter()
                .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
                .collect();
        }
    }
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ ((std::process::id() as u64) << 32);
    (0..24)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ALPHABET[(x as usize + i) % ALPHABET.len()] as char
        })
        .collect()
}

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

fn validate_upstream_url(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).context("invalid upstream URL")?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        anyhow::bail!("unsupported upstream URL scheme");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        anyhow::bail!("upstream URL contains credentials");
    }
    let Some(host) = parsed.host_str() else {
        anyhow::bail!("upstream URL has no host");
    };
    if private_host(host) {
        anyhow::bail!("upstream URL points to a private address");
    }
    Ok(())
}

fn sanitize_content_type(value: &str) -> String {
    let base = value.split(';').next().unwrap_or("").trim();
    let cleaned: String = base.chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        "application/octet-stream".to_string()
    } else {
        cleaned
    }
}

fn proxy_http_client() -> reqwest::Client {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 4 {
            return attempt.error(std::io::Error::other("too many redirects"));
        }
        if validate_upstream_url(attempt.url().as_str()).is_err() {
            return attempt.error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "blocked upstream redirect",
            ));
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .http1_only()
        .redirect(policy)
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest client")
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.trim();
    let (unit, rest) = value.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let range = rest.trim();
    let (span, total) = range.split_once('/')?;
    let total: u64 = total.trim().parse().ok()?;
    if total == 0 {
        return None;
    }
    let (start, end) = span.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end: u64 = end.trim().parse().ok()?;
    if end < start || end >= total {
        return None;
    }
    Some((start, end, total))
}

async fn probe_source(client: &reqwest::Client, url: &str, user_agent: &str) -> Result<Source> {
    validate_upstream_url(url)?;
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .context("probing video source failed")?;
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("video source probe returned HTTP {}", status);
    }
    let content_type = sanitize_content_type(
        resp.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream"),
    );
    let total = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let value = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .context("probe response was missing Content-Range")?;
        let (start, _, total) =
            parse_content_range(value).context("probe returned an invalid Content-Range")?;
        if start != 0 {
            anyhow::bail!("probe Content-Range did not start at zero");
        }
        total
    } else {
        resp.headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .context("probe response did not report its length")?
    };
    Ok(Source {
        url: url.to_string(),
        user_agent: user_agent.to_string(),
        total,
        content_type,
    })
}

async fn source_for(
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
    content_type: &str,
    length: Option<u64>,
) -> Result<Source> {
    validate_upstream_url(url)?;
    match length {
        Some(total) if total > 0 => Ok(Source {
            url: url.to_string(),
            user_agent: user_agent.to_string(),
            total,
            content_type: sanitize_content_type(if content_type.is_empty() {
                "application/octet-stream"
            } else {
                content_type
            }),
        }),
        _ => probe_source(client, url, user_agent).await,
    }
}

impl StreamProxy {
    pub(crate) async fn start_refresh(
        stream: &DirectStream,
        video_id: &str,
        quality: &str,
    ) -> Result<Self> {
        let spec = (!video_id.is_empty()).then(|| RefreshSpec {
            video_id: video_id.to_string(),
            quality: quality.to_string(),
        });
        Self::start_internal(stream, spec).await
    }

    async fn start_internal(stream: &DirectStream, refresh: Option<RefreshSpec>) -> Result<Self> {
        clear_proxy_fatal();
        let client = proxy_http_client();
        let video = source_for(
            &client,
            &stream.video_url,
            &stream.user_agent,
            &stream.video_content_type,
            stream.video_length,
        )
        .await
        .context("video stream setup failed")?;
        let audio = match stream.audio_url.as_deref() {
            Some(url) => Some(
                source_for(
                    &client,
                    url,
                    &stream.user_agent,
                    stream.audio_content_type.as_deref().unwrap_or(""),
                    stream.audio_length,
                )
                .await
                .context("audio stream setup failed")?,
            ),
            None => None,
        };
        let has_audio = audio.is_some();
        let token = random_token();
        let video_path = format!("/{token}/video");
        let audio_path = format!("/{token}/audio");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("binding local stream proxy")?;
        let addr = listener
            .local_addr()
            .context("local stream proxy address")?;
        let tasks = Arc::new(Mutex::new(Vec::new()));
        let sources = Arc::new(Sources {
            client,
            video: Mutex::new(video),
            audio: audio.map(Mutex::new),
            video_path: video_path.clone(),
            audio_path: audio_path.clone(),
            expected_host: addr.to_string(),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            upstream_slots: Arc::new(Semaphore::new(6)),
            tasks: tasks.clone(),
            refresh,
            refresh_state: tokio::sync::Mutex::new(RefreshState::default()),
        });
        let handle = tokio::spawn(async move {
            serve(listener, sources).await;
        });
        Ok(Self {
            video_url: format!("http://{addr}{video_path}"),
            audio_url: has_audio.then(|| format!("http://{addr}{audio_path}")),
            abort: handle.abort_handle(),
            tasks,
        })
    }
}

async fn serve(listener: TcpListener, sources: Arc<Sources>) {
    loop {
        let Ok((mut socket, peer)) = listener.accept().await else {
            break;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let sources = sources.clone();
        let permit = match sources.connections.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let _ = write_all_timeout(
                    &mut socket,
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
                continue;
            }
        };
        let tasks = sources.tasks.clone();
        spawn_tracked(&tasks, async move {
            let _ = handle_connection(&mut socket, &sources).await;
            drop(permit);
        });
    }
}

async fn write_all_timeout(socket: &mut TcpStream, data: &[u8]) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(30), socket.write_all(data))
        .await
        .map_err(|_| anyhow::anyhow!("proxy write timed out"))?
        .context("writing proxy response")
}

async fn read_request_head(socket: &mut TcpStream) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut tmp)).await;
        let n = match read {
            Ok(Ok(n)) => n,
            Ok(Err(err)) => return Err(err).context("reading proxy request"),
            Err(_) => anyhow::bail!("proxy request timed out"),
        };
        if n == 0 {
            return Ok(buf);
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            return Ok(buf);
        }
        if buf.len() > 16 * 1024 {
            anyhow::bail!("request too large");
        }
    }
}

#[derive(Debug, Clone)]
struct UpstreamFailure {
    status: Option<u16>,
    message: String,
}

impl UpstreamFailure {
    fn new(status: Option<u16>, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn refreshable(&self) -> bool {
        matches!(self.status, Some(401 | 403 | 410))
    }
}

impl std::fmt::Display for UpstreamFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UpstreamFailure {}

async fn open_track_range(
    sources: &Sources,
    track: Track,
    start: u64,
    end: u64,
) -> Result<(reqwest::Response, OwnedSemaphorePermit)> {
    let permit = sources
        .upstream_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| anyhow::anyhow!("upstream limiter closed"))?;
    let source = sources
        .track_source(track)
        .context("stream track missing")?;
    match open_upstream(&sources.client, &source, start, end).await {
        Ok(resp) => Ok((resp, permit)),
        Err(err) if err.refreshable() => {
            drop(permit);
            let refreshed = match sources.refresh_track(track, &source.url).await {
                Ok(source) => source,
                Err(refresh_err) => {
                    let message = format!("upstream 403/410 refresh failed: {refresh_err}");
                    set_fatal_error(message.clone());
                    anyhow::bail!("{message}");
                }
            };
            let permit = sources
                .upstream_slots
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| anyhow::anyhow!("upstream limiter closed"))?;
            match open_upstream(&sources.client, &refreshed, start, end).await {
                Ok(resp) => Ok((resp, permit)),
                Err(err) => {
                    if err.refreshable() {
                        set_fatal_error(format!("refreshed stream URL rejected: {err}"));
                    }
                    Err(anyhow::Error::new(err))
                }
            }
        }
        Err(err) => Err(anyhow::Error::new(err)),
    }
}

async fn handle_connection(socket: &mut TcpStream, sources: &Arc<Sources>) -> Result<()> {
    let buf = read_request_head(socket).await?;
    if buf.is_empty() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
        send_error(socket, 405, "Method Not Allowed").await?;
        return Ok(());
    }
    let mut range_header = None;
    let mut host = None;
    let mut has_origin = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("range") {
                range_header = Some(value.to_string());
            } else if name.eq_ignore_ascii_case("host") {
                host = Some(value.to_string());
            } else if name.eq_ignore_ascii_case("origin") {
                has_origin = true;
            }
        }
    }
    if has_origin {
        send_error(socket, 403, "Forbidden").await?;
        return Ok(());
    }
    let Some(host) = host else {
        send_error(socket, 400, "Bad Request").await?;
        return Ok(());
    };
    if !host.eq_ignore_ascii_case(&sources.expected_host) {
        send_error(socket, 403, "Forbidden").await?;
        return Ok(());
    }
    let path_only = path.split('?').next().unwrap_or(path);
    let (track, source) = if path_only == sources.video_path {
        let Some(source) = sources.track_source(Track::Video) else {
            send_error(socket, 404, "Not Found").await?;
            return Ok(());
        };
        (Track::Video, source)
    } else if path_only == sources.audio_path {
        let Some(source) = sources.track_source(Track::Audio) else {
            send_error(socket, 404, "Not Found").await?;
            return Ok(());
        };
        (Track::Audio, source)
    } else {
        send_error(socket, 404, "Not Found").await?;
        return Ok(());
    };
    if source.total == 0 {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
            source.content_type
        );
        write_all_timeout(socket, head.as_bytes()).await?;
        return Ok(());
    }
    let partial = range_header.is_some();
    let (start, end) = match parse_range(range_header.as_deref(), source.total) {
        Ok(range) => range,
        Err(()) => {
            let head = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nConnection: close\r\n\r\n",
                source.total
            );
            write_all_timeout(socket, head.as_bytes()).await?;
            return Ok(());
        }
    };
    let first_end = start.saturating_add(FIRST_CHUNK_SIZE - 1).min(end);
    let length = end.saturating_sub(start).saturating_add(1);
    let content_range = if partial {
        format!(
            "Content-Range: bytes {}-{}/{}\r\n",
            start, end, source.total
        )
    } else {
        String::new()
    };
    let status = if partial {
        "HTTP/1.1 206 Partial Content"
    } else {
        "HTTP/1.1 200 OK"
    };
    let head = format!(
        "{status}\r\nContent-Type: {}\r\nContent-Length: {length}\r\n{content_range}Accept-Ranges: bytes\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        source.content_type
    );
    if method.eq_ignore_ascii_case("HEAD") {
        write_all_timeout(socket, head.as_bytes()).await?;
        return Ok(());
    }
    let (mut first_resp, first_permit) =
        match open_track_range(sources, track, start, first_end).await {
            Ok(value) => value,
            Err(err) => {
                let message = err.to_string();
                note_error(format!("upstream setup failed: {message}"));
                log_error_to_cache(&format!("upstream setup failed: {message}"));
                let code = if message.contains("403") {
                    403
                } else if message.contains("410") {
                    410
                } else {
                    502
                };
                let reason = if code == 403 {
                    "Forbidden"
                } else if code == 410 {
                    "Gone"
                } else {
                    "Bad Gateway"
                };
                send_error(socket, code, reason).await?;
                return Ok(());
            }
        };
    let initial_data = loop {
        match first_resp.chunk().await {
            Ok(Some(chunk)) if chunk.is_empty() => continue,
            Ok(Some(chunk)) => {
                break chunk.to_vec();
            }
            Ok(None) => {
                note_error("upstream returned empty body");
                send_error(socket, 502, "Bad Gateway").await?;
                return Ok(());
            }
            Err(err) => {
                note_error(format!("upstream first byte failed: {}", err.without_url()));
                send_error(socket, 502, "Bad Gateway").await?;
                return Ok(());
            }
        }
    };
    write_all_timeout(socket, head.as_bytes()).await?;
    if stream_response_to_socket(
        sources,
        track,
        first_resp,
        first_permit,
        Some(initial_data),
        start,
        first_end,
        socket,
    )
    .await
    .is_err()
    {
        note_error("upstream stream interrupted");
        log_error_to_cache("upstream stream interrupted");
        return Ok(());
    }
    let mut pos = first_end + 1;
    let next_end = end;
    let mut next_pos = pos;
    let mut in_flight = VecDeque::new();
    while in_flight.len() < PREFETCH && next_pos <= next_end {
        let chunk_end = next_pos.saturating_add(CHUNK_SIZE - 1).min(next_end);
        in_flight.push_back(spawn_chunk_stream(
            sources,
            track,
            next_pos,
            chunk_end,
            &sources.tasks,
        ));
        next_pos = chunk_end + 1;
    }
    while let Some(mut stream) = in_flight.pop_front() {
        let chunk_end = pos.saturating_add(CHUNK_SIZE - 1).min(next_end);
        let needed = chunk_end.saturating_sub(pos).saturating_add(1);
        let mut received = 0u64;
        while let Some(message) = stream.rx.recv().await {
            let data = match message {
                Ok(data) => data,
                Err(err) => {
                    note_error(format!("chunk failed: {err}"));
                    log_error_to_cache(&format!("chunk failed: {err}"));
                    return Ok(());
                }
            };
            if data.is_empty() {
                continue;
            }
            if write_all_timeout(socket, &data).await.is_err() {
                return Ok(());
            }
            received += data.len() as u64;
        }
        if received < needed {
            return Ok(());
        }
        pos = chunk_end + 1;
        if next_pos <= next_end {
            let ce = next_pos.saturating_add(CHUNK_SIZE - 1).min(next_end);
            in_flight.push_back(spawn_chunk_stream(
                sources,
                track,
                next_pos,
                ce,
                &sources.tasks,
            ));
            next_pos = ce + 1;
        }
    }
    Ok(())
}

fn retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_EARLY
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

fn validate_upstream_response(
    resp: &reqwest::Response,
    start: u64,
    end: u64,
    total: u64,
) -> Result<()> {
    let status = resp.status();
    if let Some(encoding) = resp
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
    {
        let encoding = encoding.trim();
        if !encoding.is_empty() && !encoding.eq_ignore_ascii_case("identity") {
            anyhow::bail!("upstream returned encoded content: {encoding}");
        }
    }
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let value = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .context("upstream response missing Content-Range")?;
        let (resp_start, resp_end, resp_total) =
            parse_content_range(value).context("upstream response has invalid Content-Range")?;
        if resp_start != start {
            anyhow::bail!("upstream Content-Range started at {resp_start}, expected {start}");
        }
        if resp_end > end && start == resp_start {
            // Upstream may legally return a larger range than requested; callers cap to `end`.
        }
        if resp_end < resp_start {
            anyhow::bail!("upstream Content-Range ended before its start");
        }
        if resp_total != total {
            anyhow::bail!("upstream total length {resp_total} differed from {total}");
        }
        Ok(())
    } else if status == reqwest::StatusCode::OK {
        if start != 0 {
            anyhow::bail!("upstream ignored Range at offset {start}");
        }
        Ok(())
    } else {
        anyhow::bail!("upstream returned HTTP {status}")
    }
}

fn retry_after_secs(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.min(30))
}

async fn open_upstream(
    client: &reqwest::Client,
    source: &Source,
    start: u64,
    end: u64,
) -> Result<reqwest::Response, UpstreamFailure> {
    let mut last_error = None;
    for attempt in 0..3 {
        let result = client
            .get(&source.url)
            .header(reqwest::header::USER_AGENT, &source.user_agent)
            .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .header(reqwest::header::CONNECTION, "close")
            .send()
            .await;
        match result {
            Ok(resp) => match validate_upstream_response(&resp, start, end, source.total) {
                Ok(()) => return Ok(resp),
                Err(err) => {
                    let status = resp.status();
                    let code = status.as_u16();
                    let retry_after = retry_after_secs(&resp);
                    last_error = Some(UpstreamFailure::new(Some(code), err.to_string()));
                    if matches!(code, 401 | 403 | 410) || !retryable_status(status) {
                        break;
                    }
                    if attempt < 2 {
                        let delay = retry_after.unwrap_or(100 + 100 * attempt as u64);
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        continue;
                    }
                }
            },
            Err(err) => {
                let debug = format!("{err:?}");
                if debug.contains("UnknownIssuer") || debug.contains("InvalidCertificate") {
                    last_error = Some(UpstreamFailure::new(
                        None,
                        "upstream TLS certificate validation failed",
                    ));
                    break;
                }
                let clean = err.without_url();
                last_error = Some(UpstreamFailure::new(
                    None,
                    format!("upstream request failed: {clean}"),
                ));
            }
        }
        if attempt < 2 {
            let jitter = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as u64)
                .unwrap_or(0)
                % 75)
                + 1;
            tokio::time::sleep(Duration::from_millis(100 * (attempt as u64 + 1) + jitter)).await;
        }
    }
    Err(last_error.unwrap_or_else(|| UpstreamFailure::new(None, "upstream request failed")))
}

#[allow(clippy::too_many_arguments)]
async fn stream_response_to_socket(
    sources: &Arc<Sources>,
    track: Track,
    mut resp: reqwest::Response,
    mut _permit: OwnedSemaphorePermit,
    initial: Option<Vec<u8>>,
    start: u64,
    end: u64,
    socket: &mut TcpStream,
) -> Result<()> {
    let mut pos = start;
    if let Some(data) = initial {
        if !data.is_empty() {
            let remaining = (end.saturating_sub(pos)).saturating_add(1) as usize;
            let take = data.len().min(remaining);
            write_all_timeout(socket, &data[..take]).await?;
            pos += take as u64;
            if pos > end {
                return Ok(());
            }
        }
    }
    let mut failures = 0;
    loop {
        let mut read_error = false;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let remaining = (end.saturating_sub(pos)).saturating_add(1) as usize;
                    let take = chunk.len().min(remaining);
                    write_all_timeout(socket, &chunk[..take]).await?;
                    pos += take as u64;
                    if pos > end {
                        return Ok(());
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    read_error = true;
                    break;
                }
            }
        }
        if pos > end {
            return Ok(());
        }
        failures += 1;
        if failures > 3 {
            if read_error {
                anyhow::bail!("upstream stream errored at offset {pos}");
            }
            anyhow::bail!("upstream stream ended early at offset {pos}");
        }
        tokio::time::sleep(Duration::from_millis(100 * failures)).await;
        let (new_resp, new_permit) = open_track_range(sources, track, pos, end).await?;
        resp = new_resp;
        _permit = new_permit;
    }
}

fn spawn_chunk_stream(
    sources: &Arc<Sources>,
    track: Track,
    start: u64,
    end: u64,
    tasks: &Arc<Mutex<Vec<AbortHandle>>>,
) -> ChunkStream {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    let sources = sources.clone();
    spawn_tracked(tasks, async move {
        let _ = stream_chunk_to_channel(&sources, track, start, end, tx).await;
    });
    ChunkStream { rx }
}

async fn stream_chunk_to_channel(
    sources: &Arc<Sources>,
    track: Track,
    start: u64,
    end: u64,
    tx: mpsc::Sender<Result<Vec<u8>, String>>,
) -> Result<()> {
    let mut pos = start;
    let mut failures = 0;
    while pos <= end {
        let (mut resp, _permit) = match open_track_range(sources, track, pos, end).await {
            Ok(value) => value,
            Err(err) => {
                let _ = tx.send(Err(err.to_string())).await;
                return Ok(());
            }
        };
        let mut read_error = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let remaining = (end.saturating_sub(pos)).saturating_add(1) as usize;
                    let take = chunk.len().min(remaining);
                    let data = chunk[..take].to_vec();
                    pos += take as u64;
                    if tx.send(Ok(data)).await.is_err() {
                        return Ok(());
                    }
                    if pos > end {
                        break;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    read_error = Some(err);
                    break;
                }
            }
        }
        if pos > end {
            break;
        }
        failures += 1;
        if failures > 3 {
            let message = read_error
                .map(|err| err.without_url().to_string())
                .unwrap_or_else(|| "upstream chunk ended early".to_string());
            let _ = tx.send(Err(message)).await;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100 * failures)).await;
    }
    Ok(())
}

fn parse_range(header: Option<&str>, total: u64) -> Result<(u64, u64), ()> {
    if total == 0 {
        return Err(());
    }
    let Some(header) = header else {
        return Ok((0, total - 1));
    };
    let header = header.trim();
    let (unit, rest) = header.split_once('=').ok_or(())?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return Err(());
    }
    let spec = rest.trim();
    let spec = spec.split(',').next().ok_or(())?.trim();
    let (left, right) = spec.split_once('-').ok_or(())?;
    if left.is_empty() {
        let suffix: u64 = right.trim().parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = total.saturating_sub(suffix);
        return Ok((start, total - 1));
    }
    let start: u64 = left.trim().parse().map_err(|_| ())?;
    if start >= total {
        return Err(());
    }
    let end = if right.trim().is_empty() {
        total - 1
    } else {
        right.trim().parse::<u64>().map_err(|_| ())?.min(total - 1)
    };
    if end < start {
        return Err(());
    }
    Ok((start, end))
}

async fn send_error(socket: &mut TcpStream, code: u16, reason: &str) -> Result<()> {
    let head =
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    write_all_timeout(socket, head.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::{parse_content_range, parse_range};

    #[test]
    fn parses_range_headers() {
        assert_eq!(parse_range(None, 100), Ok((0, 99)));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), Ok((10, 19)));
        assert_eq!(parse_range(Some("bytes=90-"), 100), Ok((90, 99)));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Ok((90, 99)));
        assert_eq!(parse_range(Some("bytes=0-999"), 100), Ok((0, 99)));
        assert!(parse_range(Some("bytes=100-"), 100).is_err());
        assert!(parse_range(Some("items=0-1"), 100).is_err());
    }

    #[test]
    fn parses_content_range_headers() {
        assert_eq!(parse_content_range("bytes 0-10/100"), Some((0, 10, 100)));
        assert_eq!(parse_content_range("bytes 90-99/100"), Some((90, 99, 100)));
        assert_eq!(parse_content_range("bytes */100"), None);
        assert_eq!(parse_content_range("nonsense"), None);
    }
}
