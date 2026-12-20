use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::models::{Channel, Video};

const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";
const CLIENT_VERSION: &str = "2.20261217.11.00";

pub(crate) fn http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(32)
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(20))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36")
            .build()
            .expect("reqwest client")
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
    pub passthrough: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolveErrorKind {
    BotCheck,
    LoginRequired,
    AgeGate,
    Unplayable,
    RateLimited,
    Captcha,
    NoFormats,
    NeedsJs,
    SabrOnly,
    Drm,
    ClientRejected,
    StaleSession,
    Transient,
}

#[derive(Debug)]
pub(crate) struct ResolveError {
    pub kind: ResolveErrorKind,
    pub message: String,
}

impl ResolveError {
    fn new(kind: ResolveErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ResolveError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ClientKey {
    VisionOsYtDlp,
    VisionOsGrayjay,
    IosProducer,
    AndroidTestsuite,
    IosTestsuite,
    VisionOsTestsuite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestShape {
    YtDlp,
    Grayjay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaybackShape {
    None,
    Html5Only,
}

#[derive(Debug, Clone, Copy)]
struct ClientProfile {
    key: ClientKey,
    client_name: &'static str,
    client_version: &'static str,
    client_number: &'static str,
    user_agent: &'static str,
    device_make: Option<&'static str>,
    device_model: Option<&'static str>,
    os_name: Option<&'static str>,
    os_version: Option<&'static str>,
    android_sdk: Option<u32>,
    request_shape: RequestShape,
    send_client_headers: bool,
    send_origin: bool,
    send_api_format_version: bool,
    send_visitor_header: bool,
    visitor_in_body: bool,
    context_user: bool,
    context_gl: Option<&'static str>,
    playback: PlaybackShape,
    player_params: Option<&'static str>,
}

const VISIONOS_YTDLP: ClientProfile = ClientProfile {
    key: ClientKey::VisionOsYtDlp,
    client_name: "VISIONOS",
    client_version: "1.02",
    client_number: "101",
    user_agent: VISIONOS_UA,
    device_make: Some("Apple"),
    device_model: Some("RealityDevice17,1"),
    os_name: Some("visionOS"),
    os_version: Some("26.5.23O471"),
    android_sdk: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    player_params: None,
};

const VISIONOS_GRAYJAY: ClientProfile = ClientProfile {
    key: ClientKey::VisionOsGrayjay,
    client_name: "VISIONOS",
    client_version: "1.04",
    client_number: "101",
    user_agent: "com.google.visionos.youtube/1.04 (RealityDevice17,1; U; CPU visionOS 26_6_0 like Mac OS X; US) gzip",
    device_make: Some("Apple"),
    device_model: Some("RealityDevice17,1"),
    os_name: Some("visionOS"),
    os_version: Some("26.6.0"),
    android_sdk: None,
    request_shape: RequestShape::Grayjay,
    send_client_headers: false,
    send_origin: false,
    send_api_format_version: true,
    send_visitor_header: false,
    visitor_in_body: true,
    context_user: true,
    context_gl: Some("US"),
    playback: PlaybackShape::None,
    player_params: None,
};

const VISIONOS_YTDLP_TESTSUITE: ClientProfile = ClientProfile {
    key: ClientKey::VisionOsTestsuite,
    client_name: "VISIONOS",
    client_version: "1.02",
    client_number: "101",
    user_agent: VISIONOS_UA,
    device_make: Some("Apple"),
    device_model: Some("RealityDevice17,1"),
    os_name: Some("visionOS"),
    os_version: Some("26.5.23O471"),
    android_sdk: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    player_params: Some("2AMB"),
};

const ANDROID_TESTSUITE: ClientProfile = ClientProfile {
    key: ClientKey::AndroidTestsuite,
    client_name: "ANDROID",
    client_version: "21.26.364",
    client_number: "3",
    user_agent: "com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip",
    device_make: None,
    device_model: None,
    os_name: Some("Android"),
    os_version: Some("11"),
    android_sdk: Some(30),
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    player_params: Some("2AMB"),
};

const IOS_TESTSUITE: ClientProfile = ClientProfile {
    key: ClientKey::IosTestsuite,
    client_name: "IOS",
    client_version: "21.26.4",
    client_number: "5",
    user_agent: "com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    device_make: Some("Apple"),
    device_model: Some("iPhone16,2"),
    os_name: Some("iPhone"),
    os_version: Some("18.3.2.22D82"),
    android_sdk: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    player_params: Some("2AMB"),
};

const IOS_PRODUCER_PROFILE: ClientProfile = ClientProfile {
    key: ClientKey::IosProducer,
    client_name: "IOS_PRODUCER",
    client_version: "0.147.945",
    client_number: "92",
    user_agent: IOS_PRODUCER_UA,
    device_make: Some("Apple"),
    device_model: Some("iPhone16,2"),
    os_name: Some("iPhone"),
    os_version: Some("18.3.2.22D82"),
    android_sdk: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    player_params: None,
};

const DIRECT_PROFILES: [&ClientProfile; 6] = [
    &VISIONOS_YTDLP_TESTSUITE,
    &ANDROID_TESTSUITE,
    &IOS_TESTSUITE,
    &VISIONOS_YTDLP,
    &VISIONOS_GRAYJAY,
    &IOS_PRODUCER_PROFILE,
];

#[derive(Clone)]
struct VideoCandidate {
    url: String,
    content_type: String,
    length: Option<u64>,
    height: u64,
    fps: u64,
    bitrate: u64,
}

#[derive(Clone)]
struct AudioCandidate {
    url: String,
    content_type: String,
    length: Option<u64>,
    rank: (u8, u8, u8, u64),
}

fn direct_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .read_timeout(std::time::Duration::from_secs(15))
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

fn find_json_string(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let idx = html.find(&needle)? + needle.len();
    let end = html[idx..].find('"')?;
    Some(html[idx..idx + end].to_string())
}

#[derive(Clone, Debug)]
struct CookieEntry {
    value: String,
    expires: Option<std::time::SystemTime>,
}

#[derive(Clone, Debug, Default)]
struct CookieJar {
    entries: std::collections::BTreeMap<String, CookieEntry>,
}

fn parse_http_date(raw: &str) -> Option<std::time::SystemTime> {
    use std::time::{Duration, UNIX_EPOCH};
    let (_, rest) = raw.trim().split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 4 {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month: i64 = match parts[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    let mut hms = parts[3].split(':');
    let hour: i64 = hms.next()?.parse().ok()?;
    let minute: i64 = hms.next()?.parse().ok()?;
    let second: i64 = hms.next()?.parse().ok()?;
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour * 3600 + minute * 60 + second;
    if secs < 0 {
        None
    } else {
        Some(UNIX_EPOCH + Duration::from_secs(secs as u64))
    }
}

impl CookieJar {
    fn seed_defaults() -> Self {
        let mut jar = Self::default();
        jar.set("PREF", "hl=en&tz=UTC");
        jar.set("SOCS", "CAI");
        jar
    }

    fn set(&mut self, name: &str, value: &str) {
        self.entries.insert(
            name.to_string(),
            CookieEntry {
                value: value.to_string(),
                expires: None,
            },
        );
    }

    fn merge_headers(&mut self, headers: &reqwest::header::HeaderMap) -> usize {
        let mut merged = 0;
        for value in headers.get_all("set-cookie").iter() {
            let Ok(text) = value.to_str() else {
                continue;
            };
            let parts: Vec<&str> = text.split(';').collect();
            let Some(pair) = parts.first() else {
                continue;
            };
            let Some((name, raw_value)) = pair.split_once('=') else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let value = raw_value.trim();
            let mut expired = value.is_empty();
            let mut max_age: Option<i64> = None;
            let mut expires: Option<std::time::SystemTime> = None;
            for attr in parts.iter().skip(1) {
                let attr = attr.trim();
                if let Some((k, v)) = attr.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("max-age") {
                        if let Ok(secs) = v.trim().parse::<i64>() {
                            max_age = Some(secs);
                        }
                    } else if k.trim().eq_ignore_ascii_case("expires") {
                        expires = parse_http_date(v.trim());
                    }
                }
            }
            if max_age.is_some_and(|s| s <= 0) {
                expired = true;
            }
            if let Some(exp) = expires {
                if exp <= std::time::SystemTime::now() {
                    expired = true;
                }
            }
            if expired {
                self.entries.remove(name);
            } else {
                self.entries.insert(
                    name.to_string(),
                    CookieEntry {
                        value: value.to_string(),
                        expires: max_age
                            .map(|s| {
                                std::time::SystemTime::now()
                                    + std::time::Duration::from_secs(s.max(0) as u64)
                            })
                            .or(expires),
                    },
                );
                merged += 1;
            }
        }
        merged
    }

    fn header_value(&self) -> String {
        let now = std::time::SystemTime::now();
        self.entries
            .iter()
            .filter(|(_, c)| c.expires.is_none_or(|e| e > now))
            .map(|(k, c)| format!("{k}={}", c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn random_cpn() -> String {
    use std::io::Read;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    let mut bytes = [0u8; 16];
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
    cookies: CookieJar,
}

struct CachedSession {
    session: PlayerSession,
    fetched: std::time::Instant,
}

const SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(900);

static SESSION_CACHE: std::sync::OnceLock<tokio::sync::Mutex<Option<CachedSession>>> =
    std::sync::OnceLock::new();

async fn cached_player_session(refresh: bool) -> Result<PlayerSession> {
    let cache = SESSION_CACHE.get_or_init(|| tokio::sync::Mutex::new(None));
    if !refresh {
        let guard = cache.lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.fetched.elapsed() < SESSION_TTL {
                return Ok(cached.session.clone());
            }
        }
    }
    let mut guard = cache.lock().await;
    if !refresh {
        if let Some(cached) = guard.as_ref() {
            if cached.fetched.elapsed() < SESSION_TTL {
                return Ok(cached.session.clone());
            }
        }
    }
    let session = fetch_player_session().await?;
    *guard = Some(CachedSession {
        session: session.clone(),
        fetched: std::time::Instant::now(),
    });
    Ok(session)
}

async fn persist_session_snapshot(session: &PlayerSession) {
    let cache = SESSION_CACHE.get_or_init(|| tokio::sync::Mutex::new(None));
    let mut guard = cache.lock().await;
    if let Some(cached) = guard.as_mut() {
        cached.session = session.clone();
    }
}

async fn fetch_player_session() -> Result<PlayerSession> {
    let mut jar = CookieJar::seed_defaults();
    let resp = direct_http_client()
        .get("https://www.youtube.com/")
        .header(reqwest::header::USER_AGENT, DIRECT_WEB_UA)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-us,en;q=0.5")
        .header("Sec-Fetch-Mode", "navigate")
        .header(reqwest::header::COOKIE, jar.header_value())
        .send()
        .await
        .map_err(|err| anyhow::anyhow!("YouTube homepage request failed: {}", err.without_url()))?;
    if !resp.status().is_success() {
        anyhow::bail!("YouTube homepage returned HTTP {}", resp.status());
    }
    jar.merge_headers(resp.headers());
    let html = resp
        .text()
        .await
        .map_err(|err| anyhow::anyhow!("reading YouTube homepage: {}", err.without_url()))?;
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
        .or_else(|| {
            jar.entries
                .get("VISITOR_INFO1_LIVE")
                .map(|c| c.value.clone())
        })
        .context("YouTube homepage did not expose visitor data")?;
    Ok(PlayerSession {
        api_key,
        visitor_data,
        cookies: jar,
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

fn format_bitrate(format: &Value) -> u64 {
    format
        .get("averageBitrate")
        .and_then(Value::as_u64)
        .or_else(|| format.get("bitrate").and_then(Value::as_u64))
        .unwrap_or(0)
}

fn url_has_n_challenge(url: &str) -> bool {
    if let Ok(parsed) = reqwest::Url::parse(url) {
        if parsed
            .query_pairs()
            .any(|(key, value)| key == "n" && !value.is_empty())
        {
            return true;
        }
        let path = parsed.path();
        return path.contains("/n/");
    }
    url.contains("&n=") || url.contains("?n=")
}

fn format_needs_js(format: &Value) -> bool {
    if format
        .get("signatureCipher")
        .or_else(|| format.get("cipher"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    format
        .get("url")
        .and_then(Value::as_str)
        .is_some_and(url_has_n_challenge)
}

fn format_direct_url(format: &Value) -> Option<&str> {
    if format
        .get("drmFamilies")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false)
    {
        return None;
    }
    if format_needs_js(format) {
        return None;
    }
    format
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
}

fn nominal_height(format: &Value) -> u64 {
    let height = format.get("height").and_then(Value::as_u64).unwrap_or(0);
    let width = format.get("width").and_then(Value::as_u64).unwrap_or(0);
    if width > 0 && height > 0 {
        width.min(height)
    } else if height > 0 {
        height
    } else {
        format
            .get("qualityLabel")
            .and_then(Value::as_str)
            .map(|label| {
                label
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }
}

fn consider_video(
    best: &mut Option<VideoCandidate>,
    format: &Value,
    limit: Option<u64>,
) -> Option<()> {
    let mime = format.get("mimeType").and_then(Value::as_str)?;
    if !mime.starts_with("video/") {
        return None;
    }
    let url = format_direct_url(format)?;
    let height = nominal_height(format);
    if limit.is_some_and(|l| height > l) {
        return None;
    }
    let fps = format.get("fps").and_then(Value::as_u64).unwrap_or(0);
    let bitrate = format_bitrate(format);
    let better = best
        .as_ref()
        .map(|c| (height, fps, bitrate) > (c.height, c.fps, c.bitrate))
        .unwrap_or(true);
    if better {
        *best = Some(VideoCandidate {
            url: url.to_string(),
            content_type: format_content_type(format),
            length: format_length(format),
            height,
            fps,
            bitrate,
        });
    }
    Some(())
}

fn audio_candidate(format: &Value) -> Option<AudioCandidate> {
    let mime = format.get("mimeType").and_then(Value::as_str)?;
    if !mime.starts_with("audio/") {
        return None;
    }
    let url = format_direct_url(format)?;
    let track = format.get("audioTrack");
    let display_name = track
        .and_then(|t| t.get("displayName"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let descriptive = display_name.contains("descriptive");
    let original = display_name.contains("original");
    let default_track = track
        .and_then(|t| t.get("audioIsDefault"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let track_rank = if descriptive {
        0
    } else if original {
        3
    } else if default_track {
        2
    } else {
        1
    };
    let is_drc = format
        .get("isDrc")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_vb = format.get("isVb").and_then(Value::as_bool).unwrap_or(false);
    let clean_rank = u8::from(!is_drc && !is_vb);
    let channels = format
        .get("audioChannels")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let stereo_rank = u8::from(channels == 0 || channels <= 2);
    let bitrate = format_bitrate(format);
    Some(AudioCandidate {
        url: url.to_string(),
        content_type: format_content_type(format),
        length: format_length(format),
        rank: (track_rank, clean_rank, stereo_rank, bitrate),
    })
}

fn normalize_reason(text: &str) -> String {
    text.to_lowercase().replace('\u{2019}', "'")
}

fn value_text(value: &Value) -> Option<String> {
    value
        .get("simpleText")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/runs/0/text").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn playability_reason_text(data: &Value) -> String {
    if let Some(reason) = data
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
    {
        return reason.to_string();
    }
    for ptr in [
        "/playabilityStatus/errorScreen/playerErrorMessageRenderer/reason",
        "/playabilityStatus/errorScreen/playerErrorMessageRenderer/subreason",
        "/playabilityStatus/errorScreen/playerInterstitialRenderer/content/interstitialViewModel/title",
        "/playabilityStatus/errorScreen/playerInterstitialRenderer/content/interstitialViewModel/description",
    ] {
        if let Some(text) = data.pointer(ptr).and_then(value_text) {
            return text;
        }
    }
    "unknown reason".to_string()
}

fn has_captcha(data: &Value) -> bool {
    data.pointer("/playabilityStatus/playerCaptchaViewModel")
        .is_some()
        || data
            .pointer("/playabilityStatus/errorScreen/playerCaptchaViewModel")
            .is_some()
}

fn classify_playability_failure(data: &Value, status: &str, reason: &str) -> ResolveErrorKind {
    let lower = normalize_reason(reason);
    if lower.contains("not a bot") {
        return ResolveErrorKind::BotCheck;
    }
    if has_captcha(data) || lower.contains("captcha") {
        return ResolveErrorKind::Captcha;
    }
    if lower.contains("try again later") || lower.contains("too many requests") {
        return ResolveErrorKind::RateLimited;
    }
    if status == "AGE_CHECK_REQUIRED"
        || status == "AGE_VERIFICATION_REQUIRED"
        || lower.contains("age-restricted")
        || lower.contains("age restricted")
    {
        return ResolveErrorKind::AgeGate;
    }
    if status == "LOGIN_REQUIRED" {
        return ResolveErrorKind::LoginRequired;
    }
    ResolveErrorKind::Unplayable
}

pub(crate) fn parse_direct_stream(
    data: &Value,
    quality: &str,
    user_agent: &str,
) -> std::result::Result<DirectStream, ResolveError> {
    let status = data
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if status != "OK" {
        let reason = playability_reason_text(data);
        let kind = classify_playability_failure(data, status, &reason);
        return Err(ResolveError::new(
            kind,
            format!("YouTube returned {status}: {reason}"),
        ));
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
    let mut needs_js = 0usize;
    let mut drm = 0usize;
    for format in adaptive.iter().chain(muxed.iter()) {
        if format
            .get("drmFamilies")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            drm += 1;
            continue;
        }
        if format_needs_js(format) {
            needs_js += 1;
        }
    }
    let limit = height_limit(quality);
    let mut adaptive_video = None;
    for format in &adaptive {
        consider_video(&mut adaptive_video, format, limit);
    }
    let mut muxed_video = None;
    for format in &muxed {
        consider_video(&mut muxed_video, format, limit);
    }
    let mut best_audio: Option<AudioCandidate> = None;
    for format in &adaptive {
        let Some(candidate) = audio_candidate(format) else {
            continue;
        };
        let better = best_audio
            .as_ref()
            .map(|c| candidate.rank > c.rank)
            .unwrap_or(true);
        if better {
            best_audio = Some(candidate);
        }
    }
    if let (Some(video), Some(audio)) = (adaptive_video, best_audio) {
        return Ok(DirectStream {
            video_url: video.url,
            audio_url: Some(audio.url),
            video_content_type: video.content_type,
            audio_content_type: Some(audio.content_type),
            video_length: video.length,
            audio_length: audio.length,
            user_agent: user_agent.to_string(),
            passthrough: false,
        });
    }
    if let Some(video) = muxed_video {
        return Ok(DirectStream {
            video_url: video.url,
            audio_url: None,
            video_content_type: video.content_type,
            audio_content_type: None,
            video_length: video.length,
            audio_length: None,
            user_agent: user_agent.to_string(),
            passthrough: false,
        });
    }
    let has_sabr = data
        .pointer("/streamingData/serverAbrStreamingUrl")
        .and_then(Value::as_str)
        .is_some_and(|u| !u.is_empty());
    if needs_js > 0 {
        return Err(ResolveError::new(
            ResolveErrorKind::NeedsJs,
            "YouTube returned only JavaScript-challenged (n/signature) formats",
        ));
    }
    if has_sabr {
        return Err(ResolveError::new(
            ResolveErrorKind::SabrOnly,
            "YouTube returned only SABR streaming formats",
        ));
    }
    if drm > 0 {
        return Err(ResolveError::new(
            ResolveErrorKind::Drm,
            "YouTube returned only DRM-protected formats",
        ));
    }
    Err(ResolveError::new(
        ResolveErrorKind::NoFormats,
        "YouTube returned no playable direct video and audio formats",
    ))
}

fn direct_client_context(profile: &ClientProfile, session: &PlayerSession) -> Value {
    let mut client = serde_json::Map::new();
    client.insert("clientName".into(), json!(profile.client_name));
    client.insert("clientVersion".into(), json!(profile.client_version));
    if let Some(v) = profile.device_make {
        client.insert("deviceMake".into(), json!(v));
    }
    if let Some(v) = profile.device_model {
        client.insert("deviceModel".into(), json!(v));
    }
    if let Some(v) = profile.os_name {
        client.insert("osName".into(), json!(v));
    }
    if let Some(v) = profile.os_version {
        client.insert("osVersion".into(), json!(v));
    }
    if let Some(v) = profile.android_sdk {
        client.insert("androidSdkVersion".into(), json!(v));
    }
    if profile.request_shape == RequestShape::YtDlp {
        client.insert("userAgent".into(), json!(profile.user_agent));
    }
    client.insert("hl".into(), json!("en"));
    if profile.request_shape == RequestShape::YtDlp {
        client.insert("timeZone".into(), json!("UTC"));
        client.insert("utcOffsetMinutes".into(), json!(0));
    }
    if profile.visitor_in_body {
        client.insert("visitorData".into(), json!(session.visitor_data));
    }
    if let Some(gl) = profile.context_gl {
        client.insert("gl".into(), json!(gl));
    }
    Value::Object(client)
}

fn player_request_url(profile: &ClientProfile, session: &PlayerSession, video_id: &str) -> String {
    match profile.request_shape {
        RequestShape::YtDlp => {
            "https://www.youtube.com/youtubei/v1/player?prettyPrint=false".to_string()
        }
        RequestShape::Grayjay => format!(
            "https://www.youtube.com/youtubei/v1/player?key={}&prettyPrint=false&t={}&id={}",
            session.api_key,
            &random_cpn()[..12],
            video_id
        ),
    }
}

fn player_request_body(profile: &ClientProfile, session: &PlayerSession, video_id: &str) -> Value {
    let client = direct_client_context(profile, session);
    let mut context = serde_json::Map::new();
    context.insert("client".into(), client);
    if profile.context_user {
        context.insert("user".into(), json!({"lockedSafetyMode": false}));
    }
    let mut body = serde_json::Map::new();
    body.insert("videoId".into(), json!(video_id));
    if profile.request_shape == RequestShape::Grayjay {
        body.insert("cpn".into(), json!(random_cpn()));
    }
    if let Some(params) = profile.player_params {
        body.insert("params".into(), json!(params));
    }
    body.insert("contentCheckOk".into(), json!(true));
    body.insert("racyCheckOk".into(), json!(true));
    body.insert("context".into(), Value::Object(context));
    if profile.playback == PlaybackShape::Html5Only {
        body.insert(
            "playbackContext".into(),
            json!({
                "contentPlaybackContext": {
                    "html5Preference": "HTML5_PREF_WANTS"
                }
            }),
        );
    }
    Value::Object(body)
}

async fn fetch_player_data(
    session: &mut PlayerSession,
    video_id: &str,
    profile: &ClientProfile,
) -> std::result::Result<Value, ResolveError> {
    let url = player_request_url(profile, session, video_id);
    let body = player_request_body(profile, session, video_id);
    let mut request = direct_http_client()
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::USER_AGENT, profile.user_agent);
    if profile.request_shape == RequestShape::YtDlp {
        request = request
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-us,en;q=0.5")
            .header("Sec-Fetch-Mode", "navigate");
    } else {
        request = request.header(reqwest::header::ACCEPT_LANGUAGE, "en-US, en;q=0.9");
    }
    if profile.send_client_headers {
        request = request
            .header("X-YouTube-Client-Name", profile.client_number)
            .header("X-YouTube-Client-Version", profile.client_version);
    }
    if profile.send_origin {
        request = request.header("Origin", "https://www.youtube.com");
    }
    if profile.send_visitor_header {
        request = request.header("X-Goog-Visitor-Id", &session.visitor_data);
    }
    if profile.send_api_format_version {
        request = request.header("X-Goog-Api-Format-Version", "2");
    }
    if profile.request_shape == RequestShape::YtDlp {
        let cookies = session.cookies.header_value();
        if !cookies.is_empty() {
            request = request.header(reqwest::header::COOKIE, cookies);
        }
    }
    let resp = request.body(body.to_string()).send().await.map_err(|err| {
        ResolveError::new(
            ResolveErrorKind::Transient,
            format!("YouTube player request failed: {}", err.without_url()),
        )
    })?;
    session.cookies.merge_headers(resp.headers());
    let status = resp.status();
    if !status.is_success() {
        let kind = match status.as_u16() {
            429 => ResolveErrorKind::RateLimited,
            401 => ResolveErrorKind::StaleSession,
            500..=599 => ResolveErrorKind::Transient,
            _ => ResolveErrorKind::ClientRejected,
        };
        return Err(ResolveError::new(
            kind,
            format!("YouTube player returned HTTP {status}"),
        ));
    }
    let json: Value = resp.json().await.map_err(|err| {
        ResolveError::new(
            ResolveErrorKind::Transient,
            format!(
                "YouTube player returned invalid JSON: {}",
                err.without_url()
            ),
        )
    })?;
    if let Some(visitor) = json
        .pointer("/responseContext/visitorData")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
    {
        session.visitor_data = visitor.to_string();
    }
    Ok(json)
}

fn manifest_direct_stream(data: &Value, user_agent: &str) -> Option<DirectStream> {
    let (url, content_type) = if let Some(url) = data
        .pointer("/streamingData/hlsManifestUrl")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    {
        (url, "application/vnd.apple.mpegurl")
    } else {
        let url = data
            .pointer("/streamingData/dashManifestUrl")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())?;
        (url, "application/dash+xml")
    };
    if url_has_n_challenge(url) {
        return None;
    }
    Some(DirectStream {
        video_url: url.to_string(),
        audio_url: None,
        video_content_type: content_type.to_string(),
        audio_content_type: None,
        video_length: None,
        audio_length: None,
        user_agent: user_agent.to_string(),
        passthrough: true,
    })
}

fn has_manifest_url(data: &Value) -> bool {
    data.pointer("/streamingData/hlsManifestUrl")
        .and_then(Value::as_str)
        .is_some_and(|u| !u.is_empty())
        || data
            .pointer("/streamingData/dashManifestUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.is_empty())
}

fn response_is_live(data: &Value) -> bool {
    data.pointer("/videoDetails/isLive")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || data
            .pointer("/microformat/playerMicroformatRenderer/liveBroadcastDetails/isLiveNow")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

const MAX_PLAYER_POSTS_PER_RESOLVE: usize = 3;
const PROFILE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(120);

static PROFILE_COOLDOWNS: std::sync::OnceLock<
    tokio::sync::Mutex<std::collections::HashMap<ClientKey, std::time::Instant>>,
> = std::sync::OnceLock::new();

async fn profile_in_cooldown(key: ClientKey) -> bool {
    let map =
        PROFILE_COOLDOWNS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let guard = map.lock().await;
    guard
        .get(&key)
        .is_some_and(|until| *until > std::time::Instant::now())
}

async fn mark_profile_cooldown(key: ClientKey) {
    let map =
        PROFILE_COOLDOWNS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().await;
    guard.insert(key, std::time::Instant::now() + PROFILE_COOLDOWN);
}

async fn clear_profile_cooldown(key: ClientKey) {
    let map =
        PROFILE_COOLDOWNS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().await;
    guard.remove(&key);
}

fn error_priority(kind: ResolveErrorKind) -> u8 {
    match kind {
        ResolveErrorKind::RateLimited => 10,
        ResolveErrorKind::BotCheck => 9,
        ResolveErrorKind::LoginRequired => 8,
        ResolveErrorKind::Captcha => 7,
        ResolveErrorKind::AgeGate => 6,
        ResolveErrorKind::Drm => 5,
        ResolveErrorKind::NeedsJs => 4,
        ResolveErrorKind::SabrOnly => 3,
        ResolveErrorKind::Unplayable => 2,
        ResolveErrorKind::NoFormats => 1,
        ResolveErrorKind::ClientRejected => 1,
        ResolveErrorKind::StaleSession => 0,
        ResolveErrorKind::Transient => 0,
    }
}

fn remember_error(best: &mut Option<ResolveError>, err: ResolveError) {
    let replace = match best {
        None => true,
        Some(current) => error_priority(err.kind) > error_priority(current.kind),
    };
    if replace {
        *best = Some(err);
    }
}

async fn resolve_with_profile(
    session: &mut PlayerSession,
    video_id: &str,
    quality: &str,
    profile: &ClientProfile,
) -> std::result::Result<DirectStream, ResolveError> {
    let data = fetch_player_data(session, video_id, profile).await?;
    if let Some(id) = data
        .pointer("/videoDetails/videoId")
        .and_then(Value::as_str)
    {
        if id != video_id {
            return Err(ResolveError::new(
                ResolveErrorKind::ClientRejected,
                format!("YouTube returned player data for a different video: {id}"),
            ));
        }
    }
    if response_is_live(&data) {
        if let Some(stream) = manifest_direct_stream(&data, profile.user_agent) {
            return Ok(stream);
        }
        if has_manifest_url(&data) {
            return Err(ResolveError::new(
                ResolveErrorKind::NeedsJs,
                "YouTube live manifest requires a JavaScript challenge solver",
            ));
        }
        return Err(ResolveError::new(
            ResolveErrorKind::NoFormats,
            "YouTube live streams are not supported by direct playback yet",
        ));
    }
    match parse_direct_stream(&data, quality, profile.user_agent) {
        Ok(stream) => Ok(stream),
        Err(err) if err.kind == ResolveErrorKind::NoFormats => {
            if let Some(stream) = manifest_direct_stream(&data, profile.user_agent) {
                Ok(stream)
            } else if has_manifest_url(&data) {
                Err(ResolveError::new(
                    ResolveErrorKind::NeedsJs,
                    "YouTube manifest requires a JavaScript challenge solver",
                ))
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

pub(crate) async fn resolve_direct_stream(
    video_id: &str,
    quality: &str,
) -> std::result::Result<DirectStream, ResolveError> {
    if video_id.is_empty() {
        return Err(ResolveError::new(
            ResolveErrorKind::ClientRejected,
            "missing YouTube video id",
        ));
    }
    let mut session = match cached_player_session(false).await {
        Ok(session) => session,
        Err(err) => {
            return Err(ResolveError::new(
                ResolveErrorKind::Transient,
                format!("YouTube homepage request failed: {err}"),
            ));
        }
    };
    let mut best_error: Option<ResolveError> = None;
    let mut posts = 0usize;
    let mut session_refreshed = false;
    let mut attempted = false;
    for profile in DIRECT_PROFILES {
        if posts >= MAX_PLAYER_POSTS_PER_RESOLVE {
            break;
        }
        if profile_in_cooldown(profile.key).await {
            continue;
        }
        attempted = true;
        loop {
            if posts >= MAX_PLAYER_POSTS_PER_RESOLVE {
                break;
            }
            posts += 1;
            let result = resolve_with_profile(&mut session, video_id, quality, profile).await;
            persist_session_snapshot(&session).await;
            match result {
                Ok(stream) => {
                    clear_profile_cooldown(profile.key).await;
                    return Ok(stream);
                }
                Err(err)
                    if err.kind == ResolveErrorKind::StaleSession
                        && !session_refreshed
                        && posts < MAX_PLAYER_POSTS_PER_RESOLVE =>
                {
                    session_refreshed = true;
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    match cached_player_session(true).await {
                        Ok(fresh) => {
                            session = fresh;
                            continue;
                        }
                        Err(refresh_err) => {
                            remember_error(
                                &mut best_error,
                                ResolveError::new(
                                    ResolveErrorKind::Transient,
                                    format!("YouTube homepage refresh failed: {refresh_err}"),
                                ),
                            );
                            break;
                        }
                    }
                }
                Err(err) => {
                    if err.kind == ResolveErrorKind::BotCheck {
                        mark_profile_cooldown(profile.key).await;
                    }
                    let stop = matches!(
                        err.kind,
                        ResolveErrorKind::RateLimited
                            | ResolveErrorKind::LoginRequired
                            | ResolveErrorKind::AgeGate
                            | ResolveErrorKind::Captcha
                    );
                    remember_error(&mut best_error, err);
                    if stop {
                        return Err(best_error.unwrap_or_else(|| {
                            ResolveError::new(ResolveErrorKind::Unplayable, "playback failed")
                        }));
                    }
                    break;
                }
            }
        }
    }
    if !attempted {
        return Err(ResolveError::new(
            ResolveErrorKind::BotCheck,
            "YouTube client profiles are cooling down after bot checks; try again shortly",
        ));
    }
    Err(best_error.unwrap_or_else(|| {
        ResolveError::new(
            ResolveErrorKind::NoFormats,
            "no direct YouTube stream resolved",
        )
    }))
}

async fn post(endpoint: &str, mut body: Value) -> Result<Value> {
    let session = cached_player_session(false).await.ok();
    let mut client = json!({
        "clientName": "WEB",
        "clientVersion": CLIENT_VERSION,
        "hl": "en",
        "gl": "US",
        "timeZone": "UTC",
        "utcOffsetMinutes": 0,
    });
    if let Some(session) = session.as_ref() {
        client["visitorData"] = json!(session.visitor_data);
    }
    body["context"] = json!({ "client": client });
    let url = format!("{}/{}?prettyPrint=false", INNERTUBE_BASE, endpoint);
    let mut req = http_client()
        .post(&url)
        .header(reqwest::header::USER_AGENT, DIRECT_WEB_UA)
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-us,en;q=0.5")
        .header("X-YouTube-Client-Name", "1")
        .header("X-YouTube-Client-Version", CLIENT_VERSION)
        .header("Origin", "https://www.youtube.com");
    if let Some(session) = session.as_ref() {
        req = req
            .header("X-Goog-Visitor-Id", &session.visitor_data)
            .header(reqwest::header::COOKIE, session.cookies.header_value());
    }
    let resp = req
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

fn continuation_token_from_command(command: &Value) -> Option<String> {
    command
        .get("token")
        .and_then(Value::as_str)
        .or_else(|| {
            command
                .pointer("/innertubeCommand/continuationCommand/token")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

fn find_continuation(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            for key in ["continuationItemRenderer", "continuationItemViewModel"] {
                if let Some(item) = map.get(key) {
                    let command = item.get("continuationCommand").or_else(|| {
                        item.get("continuationEndpoint")
                            .and_then(|e| e.get("continuationCommand"))
                    });
                    if let Some(token) = command.and_then(continuation_token_from_command) {
                        return Some(token);
                    }
                }
            }
            if let Some(command) = map.get("continuationCommand") {
                if let Some(token) = continuation_token_from_command(command) {
                    return Some(token);
                }
            }
            for val in map.values() {
                if let Some(token) = find_continuation(val) {
                    return Some(token);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_continuation),
        _ => None,
    }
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
        let _ = crate::state_store::atomic_write_string(&path, &json);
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
    let tab_url = format!(
        "{}/{}",
        channel_url.trim_end_matches('/'),
        match tab {
            ChannelTab::Videos => "videos",
            ChannelTab::Shorts => "shorts",
            ChannelTab::Streams => "streams",
        }
    );
    for v in &mut videos {
        if v.channel_url.is_empty() {
            v.channel_url = channel_url.trim_end_matches('/').to_string();
        }
        v.playlist_url = Some(tab_url.clone());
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

        let nested = json!({"items": [{"continuationItemViewModel": {
            "continuationCommand": {"innertubeCommand": {"continuationCommand": {"token": "nested"}}}
        }}]});
        assert_eq!(find_continuation(&nested).as_deref(), Some("nested"));
    }

    #[test]
    fn direct_stream_skips_drc_and_voice_boost_audio() {
        let data = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"adaptiveFormats": [
                {"mimeType": "video/mp4", "url": "https://v", "width": 1920, "height": 1080, "bitrate": 1000},
                {"mimeType": "audio/webm", "url": "https://a-normal", "bitrate": 144306},
                {"mimeType": "audio/webm", "url": "https://a-drc", "bitrate": 144327, "isDrc": true},
                {"mimeType": "audio/mp4", "url": "https://a-vb", "bitrate": 131018, "isVb": true}
            ]}
        });
        let stream = parse_direct_stream(&data, "1080", "ua").unwrap();
        assert_eq!(stream.audio_url.as_deref(), Some("https://a-normal"));
    }

    #[test]
    fn direct_stream_supports_muxed_fallback_and_vertical_cap() {
        let muxed = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"formats": [
                {"mimeType": "video/mp4; codecs=\"avc1, mp4a\"", "url": "https://muxed", "width": 640, "height": 360, "bitrate": 500}
            ]}
        });
        let stream = parse_direct_stream(&muxed, "360", "ua").unwrap();
        assert_eq!(stream.video_url, "https://muxed");
        assert!(stream.audio_url.is_none());

        let vertical = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"adaptiveFormats": [
                {"mimeType": "video/mp4", "url": "https://vertical", "width": 1080, "height": 1920, "bitrate": 1000},
                {"mimeType": "audio/mp4", "url": "https://a", "bitrate": 1000}
            ]}
        });
        let stream = parse_direct_stream(&vertical, "1080", "ua").unwrap();
        assert_eq!(stream.video_url, "https://vertical");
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
    fn cookie_jar_seeds_defaults_and_handles_attributes() {
        let mut jar = CookieJar::seed_defaults();
        let header = jar.header_value();
        assert!(header.contains("PREF=hl=en&tz=UTC"));
        assert!(header.contains("SOCS=CAI"));
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(
            "set-cookie",
            reqwest::header::HeaderValue::from_static(
                "VISITOR_INFO1_LIVE=abc; Path=/; Max-Age=3600",
            ),
        );
        headers.append(
            "set-cookie",
            reqwest::header::HeaderValue::from_static("__Secure-YEC=; Path=/; Max-Age=0"),
        );
        headers.append(
            "set-cookie",
            reqwest::header::HeaderValue::from_static("OLD=1; Max-Age=0"),
        );
        jar.merge_headers(&headers);
        let header = jar.header_value();
        assert!(header.contains("VISITOR_INFO1_LIVE=abc"));
        assert!(!header.contains("__Secure-YEC"));
        assert!(!header.contains("OLD="));
    }

    #[test]
    fn ytdlp_native_player_request_matches_reference_shape() {
        let session = PlayerSession {
            api_key: "key".into(),
            visitor_data: "visitor".into(),
            cookies: CookieJar::seed_defaults(),
        };
        let url = player_request_url(&VISIONOS_YTDLP, &session, "vid12345678");
        assert_eq!(
            url,
            "https://www.youtube.com/youtubei/v1/player?prettyPrint=false"
        );
        let body = player_request_body(&VISIONOS_YTDLP, &session, "vid12345678");
        assert_eq!(body["videoId"], "vid12345678");
        assert!(body.get("cpn").is_none());
        assert!(body.get("context").unwrap().get("user").is_none());
        let client = &body["context"]["client"];
        assert_eq!(client["clientName"], "VISIONOS");
        assert_eq!(client["timeZone"], "UTC");
        assert_eq!(client["utcOffsetMinutes"], 0);
        assert!(client.get("gl").is_none());
        assert!(client.get("visitorData").is_none());
        let playback = &body["playbackContext"]["contentPlaybackContext"];
        assert_eq!(playback["html5Preference"], "HTML5_PREF_WANTS");
        assert!(playback.get("signatureTimestamp").is_none());
        assert!(playback.get("referer").is_none());
    }

    #[test]
    fn grayjay_visionos_request_has_body_visitor_and_cpn() {
        let session = PlayerSession {
            api_key: "key".into(),
            visitor_data: "visitor".into(),
            cookies: CookieJar::seed_defaults(),
        };
        let url = player_request_url(&VISIONOS_GRAYJAY, &session, "vid12345678");
        assert!(url.contains("key=key"));
        assert!(url.contains("id=vid12345678"));
        assert!(url.contains("t="));
        let body = player_request_body(&VISIONOS_GRAYJAY, &session, "vid12345678");
        assert!(body.get("cpn").is_some());
        assert!(body.get("playbackContext").is_none());
        let client = &body["context"]["client"];
        assert_eq!(client["clientVersion"], "1.04");
        assert_eq!(client["visitorData"], "visitor");
        assert_eq!(client["gl"], "US");
        assert_eq!(body["context"]["user"]["lockedSafetyMode"], false);
    }

    #[test]
    fn parse_classifies_js_sabr_drm_and_error_screens() {
        let video = json!({"mimeType": "video/mp4; codecs=\"avc1\"", "url": "https://x/v?n=challenge", "height": 1080});
        let audio = json!({"mimeType": "audio/webm; codecs=\"opus\"", "url": "https://x/a?n=challenge", "bitrate": 100});
        let data = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"adaptiveFormats": [video, audio]}
        });
        assert_eq!(
            parse_direct_stream(&data, "1080", "ua").unwrap_err().kind,
            ResolveErrorKind::NeedsJs
        );

        let sabr = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {
                "serverAbrStreamingUrl": "https://x/abr",
                "adaptiveFormats": [{"mimeType": "video/mp4", "bitrate": 100}]
            }
        });
        assert_eq!(
            parse_direct_stream(&sabr, "1080", "ua").unwrap_err().kind,
            ResolveErrorKind::SabrOnly
        );

        let drm = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"formats": [{"mimeType": "video/mp4", "drmFamilies": ["widevine"]}]}
        });
        assert_eq!(
            parse_direct_stream(&drm, "1080", "ua").unwrap_err().kind,
            ResolveErrorKind::Drm
        );

        let error_screen = json!({
            "playabilityStatus": {
                "status": "ERROR",
                "errorScreen": {
                    "playerErrorMessageRenderer": {
                        "reason": {"simpleText": "Sign in to confirm you\u{2019}re not a bot"}
                    }
                }
            }
        });
        assert_eq!(
            parse_direct_stream(&error_screen, "1080", "ua")
                .unwrap_err()
                .kind,
            ResolveErrorKind::BotCheck
        );

        let captcha = json!({
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "playerCaptchaViewModel": {"captcha": "x"}
            }
        });
        assert_eq!(
            parse_direct_stream(&captcha, "1080", "ua")
                .unwrap_err()
                .kind,
            ResolveErrorKind::Captcha
        );

        let rate = json!({
            "playabilityStatus": {"status": "UNPLAYABLE", "reason": "This content isn't available, try again later"}
        });
        assert_eq!(
            parse_direct_stream(&rate, "1080", "ua").unwrap_err().kind,
            ResolveErrorKind::RateLimited
        );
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
