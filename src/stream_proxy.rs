use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use crate::innertube::DirectStream;

const CHUNK_SIZE: u64 = 1024 * 1024;
const FIRST_CHUNK_SIZE: u64 = 256 * 1024;
const PREFETCH: usize = 4;

pub(crate) struct StreamProxy {
    pub video_url: String,
    pub audio_url: Option<String>,
    abort: tokio::task::AbortHandle,
}

impl Drop for StreamProxy {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

#[derive(Clone)]
struct Source {
    url: String,
    user_agent: String,
    total: u64,
    content_type: String,
}

struct Sources {
    client: reqwest::Client,
    video: Source,
    audio: Option<Source>,
}

struct ChunkStream {
    rx: UnboundedReceiver<Result<Vec<u8>, String>>,
}

fn proxy_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .http1_only()
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest client")
}

async fn probe_source(client: &reqwest::Client, url: &str, user_agent: &str) -> Result<Source> {
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
        .context("probing video source failed")?;
    if !resp.status().is_success() {
        anyhow::bail!("video source probe returned HTTP {}", resp.status());
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .trim()
        .to_string();
    let total = resp
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('/').next())
        .and_then(|v| v.parse::<u64>().ok())
        .or_else(|| {
            resp.headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
        })
        .context("video source did not report its length")?;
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
    match length {
        Some(total) => Ok(Source {
            url: url.to_string(),
            user_agent: user_agent.to_string(),
            total,
            content_type: if content_type.is_empty() {
                "application/octet-stream".to_string()
            } else {
                content_type.to_string()
            },
        }),
        None => probe_source(client, url, user_agent).await,
    }
}

impl StreamProxy {
    pub(crate) async fn start(stream: &DirectStream) -> Result<Self> {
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
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("binding local stream proxy")?;
        let addr = listener
            .local_addr()
            .context("local stream proxy address")?;
        let sources = Arc::new(Sources {
            client,
            video,
            audio,
        });
        let handle = tokio::spawn(async move {
            serve(listener, sources).await;
        });
        Ok(Self {
            video_url: format!("http://{addr}/video"),
            audio_url: has_audio.then(|| format!("http://{addr}/audio")),
            abort: handle.abort_handle(),
        })
    }
}

async fn serve(listener: TcpListener, sources: Arc<Sources>) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            break;
        };
        let sources = sources.clone();
        tokio::spawn(async move {
            let _ = handle_connection(&mut socket, &sources).await;
        });
    }
}

async fn handle_connection(socket: &mut TcpStream, sources: &Sources) -> Result<()> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 16 * 1024 {
            anyhow::bail!("request too large");
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let mut range_header = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range_header = Some(value.trim().to_string());
                break;
            }
        }
    }
    let source = match path {
        p if p.starts_with("/video") => &sources.video,
        p if p.starts_with("/audio") => match sources.audio.as_ref() {
            Some(source) => source,
            None => {
                send_error(socket, 404, "Not Found").await?;
                return Ok(());
            }
        },
        _ => {
            send_error(socket, 404, "Not Found").await?;
            return Ok(());
        }
    };
    if source.total == 0 {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            source.content_type
        );
        socket.write_all(head.as_bytes()).await?;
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
            socket.write_all(head.as_bytes()).await?;
            return Ok(());
        }
    };
    let length = end - start + 1;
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
        "{status}\r\nContent-Type: {}\r\nContent-Length: {length}\r\n{content_range}Accept-Ranges: bytes\r\nConnection: close\r\n\r\n",
        source.content_type
    );
    socket.write_all(head.as_bytes()).await?;
    if method.eq_ignore_ascii_case("HEAD") {
        return Ok(());
    }

    let first_end = (start + FIRST_CHUNK_SIZE - 1).min(end);
    if stream_chunk_to_socket(&sources.client, source, start, first_end, socket)
        .await
        .is_err()
    {
        return Ok(());
    }
    let mut pos = first_end + 1;
    let mut next_pos = pos;
    let mut in_flight = VecDeque::new();
    while in_flight.len() < PREFETCH && next_pos <= end {
        let chunk_end = (next_pos + CHUNK_SIZE - 1).min(end);
        in_flight.push_back(spawn_chunk_stream(
            &sources.client,
            source,
            next_pos,
            chunk_end,
        ));
        next_pos = chunk_end + 1;
    }
    while let Some(mut stream) = in_flight.pop_front() {
        let chunk_end = (pos + CHUNK_SIZE - 1).min(end);
        let needed = chunk_end - pos + 1;
        let mut received = 0u64;
        while let Some(message) = stream.rx.recv().await {
            let data = match message {
                Ok(data) => data,
                Err(_) => return Ok(()),
            };
            if data.is_empty() {
                continue;
            }
            if socket.write_all(&data).await.is_err() {
                return Ok(());
            }
            received += data.len() as u64;
        }
        if received < needed {
            return Ok(());
        }
        pos = chunk_end + 1;
        if next_pos <= end {
            let ce = (next_pos + CHUNK_SIZE - 1).min(end);
            in_flight.push_back(spawn_chunk_stream(&sources.client, source, next_pos, ce));
            next_pos = ce + 1;
        }
    }
    Ok(())
}

fn spawn_chunk_stream(
    client: &reqwest::Client,
    source: &Source,
    start: u64,
    end: u64,
) -> ChunkStream {
    let (tx, rx) = unbounded_channel();
    let client = client.clone();
    let source = source.clone();
    tokio::spawn(async move {
        let _ = stream_chunk_to_channel(&client, &source, start, end, tx).await;
    });
    ChunkStream { rx }
}

async fn stream_chunk_to_channel(
    client: &reqwest::Client,
    source: &Source,
    start: u64,
    end: u64,
    tx: tokio::sync::mpsc::UnboundedSender<Result<Vec<u8>, String>>,
) -> Result<()> {
    let mut pos = start;
    let mut retries = 0;
    while pos <= end {
        let request = client
            .get(&source.url)
            .header(reqwest::header::USER_AGENT, &source.user_agent)
            .header(reqwest::header::RANGE, format!("bytes={pos}-{end}"))
            .header("Connection", "close")
            .send()
            .await;
        let mut resp = match request {
            Ok(resp) if resp.status().is_success() => resp,
            Ok(resp) => {
                retries += 1;
                if retries >= 4 {
                    let _ = tx.send(Err(format!("upstream HTTP {}", resp.status())));
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            Err(err) => {
                retries += 1;
                if retries >= 4 {
                    let _ = tx.send(Err(err.to_string()));
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let before = pos;
        let mut read_error = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let remaining = (end - pos + 1) as usize;
                    let take = chunk.len().min(remaining);
                    let data = chunk[..take].to_vec();
                    pos += take as u64;
                    if tx.send(Ok(data)).is_err() {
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
        if read_error.is_some() || pos == before {
            retries += 1;
            if retries >= 4 {
                let message = read_error
                    .map(|err| err.to_string())
                    .unwrap_or_else(|| "upstream chunk ended early".to_string());
                let _ = tx.send(Err(message));
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Ok(())
}

async fn stream_chunk_to_socket(
    client: &reqwest::Client,
    source: &Source,
    start: u64,
    end: u64,
    socket: &mut TcpStream,
) -> Result<()> {
    let mut pos = start;
    let mut retries = 0;
    while pos <= end {
        let request = client
            .get(&source.url)
            .header(reqwest::header::USER_AGENT, &source.user_agent)
            .header(reqwest::header::RANGE, format!("bytes={pos}-{end}"))
            .header("Connection", "close")
            .send()
            .await;
        let mut resp = match request {
            Ok(resp) if resp.status().is_success() => resp,
            Ok(resp) => {
                retries += 1;
                if retries >= 4 {
                    anyhow::bail!("upstream chunk returned HTTP {}", resp.status());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            Err(err) => {
                retries += 1;
                if retries >= 4 {
                    return Err(err).context("upstream chunk request failed");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let before = pos;
        let mut read_error = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let remaining = (end - pos + 1) as usize;
                    let take = chunk.len().min(remaining);
                    socket
                        .write_all(&chunk[..take])
                        .await
                        .context("writing proxy response")?;
                    pos += take as u64;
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
        if read_error.is_some() || pos == before {
            retries += 1;
            if retries >= 4 {
                match read_error {
                    Some(err) => return Err(err).context("reading upstream chunk"),
                    None => anyhow::bail!("upstream chunk ended early"),
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Ok(())
}

fn parse_range(header: Option<&str>, total: u64) -> Result<(u64, u64), ()> {
    let Some(header) = header else {
        return Ok((0, total - 1));
    };
    let spec = header.trim().strip_prefix("bytes=").ok_or(())?;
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
    socket.write_all(head.as_bytes()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_range;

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
}
