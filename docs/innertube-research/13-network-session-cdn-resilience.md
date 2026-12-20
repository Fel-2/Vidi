# 13 — Network transport, session/cookie lifecycle, and CDN resilience

Research + documentation only for Vidi `v0.6.11` (working tree at `e937a4b`).
No source files or git state were modified by this task. No live requests were
sent to YouTube, googlevideo, or any third-party host while writing this
document. All runtime evidence below came from local synthetic servers and a
small standalone probe using the same `reqwest 0.12.28` build features under
`/tmp/opencode/network/` (see §10). Anything fetched from YouTube earlier is
treated as untrusted data and no session values, cookie values, API keys, or
signed media URLs are reproduced here.

Notation: **[V]** verified (current source, local crate source, or local mock
probe), **[P]** proposal (not implemented), **[?]** unverified / needs a
controlled check.

Scope note: docs 01/02 already cover the InnerTube client/PO-token policy,
cookie-jar design at the session-model level, and request budgets; docs
05/06 cover the current proxy behavior, mid-stream URL refresh, and format
identity; doc 09 covers lifecycle and security gaps (localhost proxy auth,
detached tasks, etc.). This document complements them with the **transport
layer**: HTTP client construction and features, proxy/TLS/DNS/IP behavior,
connection pooling, cookie handling at the HTTP level, CDN retry/backoff and
response validation, and error observability/cancellation. Where a topic is
already analyzed in detail in an earlier doc, it is referenced instead of
duplicated.

---

## 0. Executive summary

| # | Sev | Finding | Evidence | Fixes |
|---|---|---|---|---|
| 1 | P0 | Direct playback through the localhost proxy breaks or leaks through a user's proxy env when `http_proxy`/`all_proxy` is set without `NO_PROXY` including loopback. `reqwest` and `mpv`/libcurl also disagree on proxy env case: `reqwest` prefers `HTTP_PROXY`; libcurl ignores uppercase `HTTP_PROXY` for HTTP. Metadata can egress through one proxy while mpv/local proxy egresses through another (or direct), risking signed-URL IP-binding 403s. | `[V]` source + mock probes: reqwest with only `HTTP_PROXY` routes loopback to proxy; libcurl/mpv with lowercase `http_proxy` routes `http://127.0.0.1` to proxy; `NO_PROXY=127.0.0.1` fixes it. | §2.5: append loopback to both `NO_PROXY`/`no_proxy` for child `mpv`/`ffmpeg`; document/validate proxy env; consider explicit proxy policy. |
| 2 | P0 | Media transport disables connection reuse twice (`pool_max_idle_per_host(0)` + `Connection: close`), so every 1 MiB chunk does a fresh DNS lookup, TCP connect, and TLS handshake. Metadata is HTTP/1.1 only, so concurrent API calls cannot multiplex. | `[V]` `stream_proxy.rs:77-85,460`; `innertube.rs:12-19,157-162`; `Cargo.toml:17`; `cargo tree -e features`. | §2.4/§4.1/§4.4: keep-alive media client, remove `Connection: close`, shared client pool; test h2 for metadata only. |
| 3 | P1 | `reqwest` is compiled without `http2`, compression (`gzip`/`brotli`/`deflate`), `cookies`, `socks`, `hickory-dns`, or `system-proxy`. Consequences: homepage 915 KiB is downloaded uncompressed inside a 20 s total timeout; `ALL_PROXY=socks5://…` fails with `unsupported scheme socks5`; no RFC-compliant cookie jar; no DNS cache. | `[V]` `Cargo.toml:17`, `cargo tree`, mock `Accept-Encoding` + gzip probe, `ALL_PROXY=socks5` probe, saved home artifact size. | §2.2/§2.8: enable needed features, split clients per workload, reject unsupported proxy types with a clear message. |
| 4 | P1 | TLS trust uses only bundled `webpki-roots`; system CAs and `SSL_CERT_FILE` are ignored, so corporate MITM proxies/custom CAs/captive portals fail with a hidden certificate error. Certificate errors are classified as transient and retried by the resolver/proxy. | `[V]` `Cargo.toml:17` -> `rustls-tls-webpki-roots`; local self-signed probe with `SSL_CERT_FILE` still failed `UnknownIssuer`; `fetch_player_data` maps all send errors to `Transient`; `open_upstream` retries all `send()` errors. | §2.6/§5: enable `rustls-tls-native-roots` (union with webpki, honors `SSL_CERT_FILE`/`SSL_CERT_DIR`), classify cert errors as permanent, surface actionable message. |
| 5 | P1 | Error formatting leaks full request URLs (including the `key=<API key>` query on `/player`) and hides root causes: `anyhow` contexts print only the outermost message; `reqwest::Error` `Display` includes the URL but not the TLS/DNS source. | `[V]` `innertube.rs:686-691,770-774`; probe output shows `Display` URL without source vs `Debug` `UnknownIssuer`. | §5.2/§5.4: central redaction (`host` only) and source-chain formatting; never log/display signed URLs, API keys, visitorData, cookies. |
| 6 | P1 | Timeouts/cancellation are poorly matched to slow links: homepage+player+metadata share one 20 s total timeout; Kicks/Twitch/PeerTube create `Client::new()` per call with **no timeout at all**; `while_buffering` cannot be cancelled; worst-case direct resolve can issue 2 homepage + 6 player calls sequentially (up to ~160 s if each hits 20 s) plus yt-dlp fallback. | `[V]` `innertube.rs:15,159,768-829`; `kick.rs:11`, `twitch.rs:10`, `peertube.rs:29`; `player.rs:360-415`. | §2.3/§5.5: client-specific timeouts (`connect`/`read`/total), shared misc client, cancellation token and outer budget; compress homepage. |
| 7 | P1 | Cookies/session: `collect_cookies` drops empty values (good, so current empty `__Secure-YEC` is skipped) but ignores `Expires`/`Max-Age`/domain/path and does not merge `Set-Cookie` from redirects or `/player` responses; reqwest auto-follow drops intermediate `Set-Cookie` (verified). `SESSION_CACHE` has no single-flight, so concurrent resolves duplicate homepage fetches; a failed forced refresh errors instead of optionally using the still-fresh cached snapshot. | `[V]` `innertube.rs:239-256,288-312`; redirect probe; docs 01/02 session sections. | §3: explicit cookie jar + manual bounded redirect loop (or reqwest `cookies` feature), single-flight refresh, merge response cookies/visitorData. |
| 8 | P1 | CDN retry/backoff ignores `Retry-After`, uses flat 100/200 ms sleeps without jitter, retries every transport error (including TLS/DNS), lets prefetched chunk tasks retry in lockstep, and has no shared per-host cooldown. Clean early EOF that makes tiny progress is retried without a failure counter. | `[V]` `stream_proxy.rs:406-483,485-534,551-610`. | §4.2/§4.3: typed upstream errors, Retry-After parser, full-jitter exponential backoff, shared cooldown gate, total attempt budget per chunk/stream, count short EOFs. |
| 9 | P1 | Range/response validation gaps: `Content-Range` accepts `end < start`, does not check `Content-Length` vs range, media client does not reject `Content-Encoding != identity`, `HEAD` performs a real upstream range fetch, `Range` unit is case-sensitive, and `parse_range(None, 0)` can underflow if reached (`total==0` is special-cased at the caller). | `[V]` `stream_proxy.rs:298-317,413-446,612-640`; docs 05 edge table. | §4.3: strict validators, skip upstream on `HEAD`, case-insensitive `bytes`, checked arithmetic, explicit tests. |
| 10 | P1 | Request cancellation/prefetch ownership: `StreamProxy::drop` only aborts the accept loop; connection handlers and prefetch tasks are detached, seeks can leave old upstream reads running, and local connection semaphore overflow silently drops clients. No max upstream concurrency gate. | `[V]` `stream_proxy.rs:20-27,216-230,536-549`; docs 06/09 notes. | §4.4: per-connection `JoinSet`/abort-on-drop, per-proxy upstream semaphore, cancellation tests. |
| 11 | P2 | DNS/IP: `GaiResolver` uses blocking `getaddrinfo` with no cache; happy-eyeballs 300 ms fallback exists in hyper-util defaults, but per-chunk new connections nullify reuse; no IPv4/IPv6 preference; stale pooled sockets after network switch can consume the full total timeout. | `[V]` hyper-util `dns.rs`/`http.rs`; probe/source. | §2.7: keep-alive reduces lookups; add metadata `read_timeout` and short idle timeout; optional `hickory-dns` only if measurements justify. |
| 12 | P2 | Request header/identity inconsistency: four UAs/versions (`Chrome/124` API, `Chrome/131` homepage, profile UAs player/proxy), metadata `post()` has no visitor/cookies/Origin/PREF; player has Origin but no PREF cookie; no explicit `Accept-Encoding: identity` on media. | `[V]` `innertube.rs:7,16,33-38,317-319,674-685,839-853`. | §2.8: single header policy table, current UA/client version coherence, PREF carried in jar, media disables compression explicitly. |

Highest-leverage sequence: **§2.5 local-proxy env bypass + §2.3/§2.4 client builders + §5.2 error redaction/classification + §4.2 typed retry/Retry-After + §3 cookie/session jar + §4.3 validators/EOF caps**, then cancellation/ownership and tuning.

---

## 1. Methodology and local evidence

### 1.1 Scope of static review

Reviewed current working tree:

- `Cargo.toml` / `Cargo.lock` and the vendored crate sources for `reqwest 0.12.28`,
  `hyper-util 0.1.20` (repo lock; probe compiled with the same reqwest and
  `hyper-util 0.1.22`, source behavior checked in both), `rustls-native-certs
  0.8.5`, `tower-http` follow-redirect.
- `src/innertube.rs` (clients, session/cookies, direct resolver, general `post`).
- `src/stream_proxy.rs` (client, probing, range serving, retries, chunk tasks).
- `src/player.rs` (child process spawning, mpv args, retry classifier, timing).
- `src/events/actions.rs` (direct watch flow, error swallowing/fallback).
- `src/download.rs`, `src/preview.rs`, `src/sponsorblock.rs`, `src/kick.rs`,
  `src/twitch.rs`, `src/peertube.rs`, `src/update.rs`, `src/config.rs`,
  `src/main.rs`, `src/youtube.rs` (other network call sites).

### 1.2 Local synthetic probes (no YouTube traffic)

Artifacts live in `/tmp/opencode/network/`:

- `mock_server.py`: Python HTTP/1.1 mock on `127.0.0.1:{18080,18081}`; handles
  `/plain`, `/gzip` (always gzip body), POST `/redirect302` and
  `/redirect302cross`, logs request headers.
- `mock_proxy.py`: minimal forward proxy on `127.0.0.1:{18090,18091}` that logs
  request lines and returns `proxied`.
- `https_server.py`, `cert.pem`, `key.pem`: self-signed HTTPS server on
  `127.0.0.1:18443` with `CA:FALSE` end-entity cert.
- `probe/`: standalone Rust binary using
  `reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }`
  with `http1_only().timeout(5s)` and `user_agent("probe/1")`.
- `server.log`, `proxy.log`: request logs.

Verified probe results:

| Probe | Result | Implication |
|---|---|---|
| `GET /plain` | 200 JSON; request headers only `accept: */*`, `user-agent`, `host`; **no `Accept-Encoding`** | No compression feature -> homepage uncompressed. |
| `GET /gzip` with server forcing `Content-Encoding: gzip` | 200; `.text()` returns raw compressed bytes (mojibake), no decompression | Without `gzip`/`brotli` features, unsolicited compressed responses are unusable; media client must also explicitly reject non-identity encoding. |
| `POST /redirect302` with cookie `A=1` | 302 followed as **GET** `/final`; `Content-Type`, request body dropped; `Cookie: A=1` kept; `Referer` auto-added; `Set-Cookie: A=1` on the 302 **not applied** to `/final` | Auto-redirect silently changes API POST to GET and drops redirect cookies (no cookie feature/jar). |
| POST `/redirect302cross` | 302 to port 18081 followed as GET; `Cookie` header removed cross-host/port; `Referer` added | reqwest's `remove_sensitive_headers` protects cookies cross-origin (good), but redirect target is unrestricted. |
| `HTTP_PROXY=http://127.0.0.1:18090`, no `NO_PROXY`, URL `http://127.0.0.1:18080/plain` | Request goes to proxy (`body=proxied`); loopback is **not** implicitly bypassed | reqwest has no implicit loopback bypass. |
| Same with `NO_PROXY=127.0.0.1` | Direct to target | Explicit `NO_PROXY` works (including loopback). |
| Both `HTTP_PROXY=…:18090` and `http_proxy=…:18091` | Uppercase proxy 18090 used by reqwest | `hyper-util` `get_first_env(&["HTTP_PROXY","http_proxy"])` prefers uppercase. |
| `ALL_PROXY=socks5://127.0.0.1:18090` | Error: `unsupported scheme socks5` (is_connect=true) | `reqwest` `socks` feature is not enabled in Vidi. |
| `HTTP_PROXY=…` for `https://` target only (no `HTTPS_PROXY`/`ALL_PROXY`) | Proxy not used; direct TLS attempted | HTTP proxy env does not apply to HTTPS targets. |
| HTTPS self-signed (`CA:FALSE`, SAN IP 127.0.0.1), no trust | Error `InvalidCertificate(UnknownIssuer)`, `is_connect=true`, `Display` hides cause | Certificate errors are connect errors; need source-chain inspection. |
| Same with `SSL_CERT_FILE=/tmp/opencode/network/cert.pem` | Still `UnknownIssuer` | `rustls-tls` webpki-only build ignores `SSL_CERT_FILE`. |

mpv/libcurl proxy behavior against the same mocks (`mpv --no-config --ytdl=no`):

| Env | mpv request to `http://127.0.0.1:18080/plain` | Evidence |
|---|---|---|
| `http_proxy=http://127.0.0.1:18090`, no `NO_PROXY` | libmpv request (`Range: bytes=0-`, UA `libmpv`) went to the proxy | `proxy.log` |
| same, `NO_PROXY=127.0.0.1` | libmpv request went direct | `server.log`; `NO_PROXY=127.0.0.1` worked even though only uppercase `NO_PROXY` was set |
| `HTTP_PROXY=…` only (uppercase) | libmpv request went direct; a separate browser-UA request hit proxy only because my ad-hoc test omitted `--ytdl=no` (Python yt-dlp honors uppercase) | Important: Vidi direct path passes `--ytdl=no`, so libcurl's HTTP behavior is what matters |
| `mpv --http-proxy=` with lowercase `http_proxy` | Still sent to env proxy | Passing empty `--http-proxy` does not disable env proxy; set `NO_PROXY`/`no_proxy` instead |

Saved homepage artifact from earlier research (`/tmp/opencode/auth/home.html`,
not re-fetched): 914,864 bytes decompressed, 266,236 bytes gzip -6 (~29 % of
raw; YouTube served brotli when curl advertised `--compressed`). Vidi's
uncompressed request transfers ~915 KB per homepage fetch.

### 1.3 Not verified live

- Whether googlevideo currently supports HTTP/2 for these Range requests, and
  whether multiplexing media over one H2 connection is faster than several
  HTTP/1.1 keep-alive connections on this laptop: **[?]** (needs a small,
  rate-limited controlled probe with request count logging; secondary to
  enabling keep-alive).
- Exact googlevideo signed-URL IP-binding behavior on this account/IP: **[?]**
  (signed URLs contain `ip=`-style binding parameters; avoid mixing egress IPs
  between player API call and media fetch by construction).
- ffmpeg's proxy-env handling for localhost URLs: **[?]** (mpv/libcurl was
  verified; set loopback `NO_PROXY` for all child processes regardless).
- Behavior of `hickory-dns` resolver on split-tunnel/VPN networks: **[?]**.

---

## 2. HTTP client construction, build features, pooling and environment

### 2.1 Current client inventory [V]

| Client | Created | HTTP/2 | Compression | Cookies | Timeouts | Pool | Used by | Problems |
|---|---|---|---|---|---|---|---|---|
| `innertube::http_client()` `innertube.rs:9-20` | static `OnceLock` | off (`.http1_only()`, feature absent) | off | off | total 20 s only; no connect/read | `pool_max_idle_per_host(32)`, idle 90 s default | `post()` search/browse/playlist/channel; `preview::download_image()` thumbnails; `sponsorblock::fetch_segments()` | One 20 s total timeout for tiny JSON and 4K JPEG/WebP downloads; no gzip/H2; UA Chrome/124 inconsistent with `CLIENT_VERSION` 2026; no session headers; shares pool with media-less UI calls. |
| `innertube::direct_http_client()` `innertube.rs:154-163` | static `OnceLock` | off | off | off (manual `Cookie` header) | total 20 s only | default `usize::MAX` idle/host, 90 s idle timeout | homepage GET (`fetch_player_session`), `/player` POST (`fetch_player_data`) | 915 KB homepage without gzip inside 20 s total; redirect cookies lost; no per-phase timeout; no response size cap; `Set-Cookie`/JSON decode order; default pool unbounded in theory. |
| `stream_proxy::proxy_http_client()` `stream_proxy.rs:77-85` | **new per `StreamProxy::start`** | off (`.http1_only()`) | off | off | connect 10 s, `read_timeout` 30 s, no total | `pool_max_idle_per_host(0)` + explicit `Connection: close` | `probe_source`, every chunk upstream request | No connection reuse; new DNS+TCP+TLS per chunk; no explicit `Accept-Encoding: identity`; inherits proxy env; retries all errors. |
| `kick::get_json()` `kick.rs:11` | `reqwest::Client::new()` **per call** | off (feature) | off | off | **none** | new client, pool discarded per call | Kick API/feed | Hangs indefinitely on a dead route; no TLS/connection reuse; no total timeout; default UA builder? per-request UA header. |
| `twitch::gql()` `twitch.rs:10` | `Client::new()` **per GQL call** | off | off | off | **none** | new pool per call | Twitch GQL search/live | Same; multi-query operations rebuild clients/TLS each call. |
| `peertube::api_get()` `peertube.rs:29` | `Client::new()` **per call** | off | off | off | **none** | new pool per call | PeerTube search/channel | Same; user-configured instances with slow servers hang forever. |
| `update::newer_release()` `update.rs:13-19` | new client per 24 h check | off | off | off | total 10 s | ephemeral | update check | Fine (one-shot) but duplicates builder; UA `vidi/version`. |
| Child `mpv` (`player.rs:41-108,563-650,762-788`) | inherits env | libcurl handles h2/http1 | libcurl supports gzip/br/zstd | none for proxy URL | mpv defaults | libcurl per process | direct playback, yt-dlp path | Inherits `http_proxy`/`no_proxy`; lowercase `http_proxy` hijacks localhost proxy URL; `--http-proxy=` does not disable env proxy. |
| Child `ffmpeg` (`download.rs:88,123`) | inherits env | libavformat | n/a | none | ffmpeg defaults | per process | direct download via local proxy | Same loopback proxy-env risk; unknown proxy env support **[?]**. |
| Child `yt-dlp` (`player.rs:893`, ytdlp args) | inherits env | Python/urllib | n/a | browser cookies only user path | yt-dlp own | per process | fallback | Uses uppercase/lowercase proxy env via Python; egress can differ from mpv's libcurl if env casing differs. |

General observations:

- Only the two YouTube metadata clients are shared statics; Kick/Twitch/PeerTube
  build a fresh `Client` per call, so every request pays TLS setup (or, without
  TLS reuse, CPU) and, more importantly, **none of them have any timeout**, so a
  half-open TCP connection can hang a background task forever. `[V]`
- `preview::download_image()` uses the shared `http_client()` with a 20 s total
  timeout; 20 s is both generous for JSON and short for slow-link image
  previews, and image decode (`image::load_from_memory`) runs on a Tokio worker
  without `spawn_blocking` (`preview.rs:352-380`). Network timeout and CPU work
  are coupled. `[V]` (decode blocking is outside this doc's main scope but
  relevant to perceived network stalls.)

### 2.2 Cargo feature matrix [V]

`Cargo.toml:17`:

```toml
reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }
```

`cargo tree -e features -i reqwest --offline` shows enabled reqwest features:
`json`, `rustls-tls`, `rustls-tls-webpki-roots`,
`rustls-tls-webpki-roots-no-provider`, `__rustls`, `__rustls-ring`, `__tls`.
Lock versions: `reqwest 0.12.28`, `hyper 1.8.1`, `hyper-util 0.1.20`,
`rustls 0.23.37`, `tokio-rustls 0.26.4`, `webpki-roots 1.0.9`.

Disabled (all `[V]` via feature source/grep):

| Feature | Current effect | Recommendation |
|---|---|---|
| `http2` | `reqwest` has only HTTP/1.1 in this build (plus explicit `.http1_only()`), no multiplexing for feed/search/player/homepage. | Enable for metadata/session clients; consider testing media separately (§4.4). |
| `gzip`, `brotli`, `deflate` (and optional `zstd`) | No `Accept-Encoding` sent; 915 KB homepage uncompressed; if a middlebox sends compressed body anyway, `.text()`/`.json()` gets raw bytes (probe verified). | Enable `gzip` + `brotli` for metadata/session clients; disable explicitly on media client; optionally add a `Content-Encoding: identity` header on media ranges. |
| `cookies` | No cookie jar; manual `collect_cookies()` only parses final response headers. | Either enable `cookies` with a scoped jar, or implement explicit cookie jar + manual redirect loop (§3). |
| `socks` | `ALL_PROXY=socks5://…` / `socks5h://` fails with `unsupported scheme socks5` (probe). Proxy parser accepts the URI; connector lacks feature. | Enable `socks` so VPN/Tor users work, or detect the env scheme at startup and emit a clear actionable error before any request. |
| `system-proxy` | Only env-var proxy discovery; on Linux that is typical, on macOS/Windows OS-configured proxies are ignored. | Optional; enable if cross-platform system proxy support is desired. |
| `hickory-dns` | Default `GaiResolver` = blocking `getaddrinfo` per new connection, no cache, no custom resolver timeout. | Not needed after keep-alive; consider later only if DNS stalls on VPN/split-DNS are observed. |
| `rustls-tls-native-roots` | `rustls-tls` enables only `webpki-roots`; system store and `SSL_CERT_FILE`/`SSL_CERT_DIR` ignored (probe). | Enable in addition to `rustls-tls` (root store becomes webpki + native; `rustls-native-certs` explicitly reads `SSL_CERT_FILE`/`SSL_CERT_DIR`). |
| `charset` | `.text()` has no encoding conversion (YouTube is UTF-8; low impact). | Not needed unless non-UTF-8 error pages need decoding. |

Note that reqwest's default features also include `charset`, `http2`,
`system-proxy`, and `default-tls`; Vidi deliberately replaced TLS with rustls,
which is fine, but dropping the rest silently changes behavior compared with a
typical `reqwest` build.

### 2.3 Proposed client topology and timeout policy [P]

Split clients by workload instead of reusing one generic client:

1. **`youtube_api_client`** — general InnerTube `post()` and (if adopted) shared
   session identity/visitor headers.
   - `http2` enabled, no `.http1_only()`; `gzip`+`brotli`;
   - `connect_timeout(Duration::from_secs(5))`,
     `read_timeout(Duration::from_secs(10))`,
     `timeout(Duration::from_secs(20))` (total per request, so pagination of
     5 pages is 5 bounded requests, not one unbounded stream);
   - `pool_max_idle_per_host(32)`, `pool_idle_timeout(30..90 s)`;
   - current WEB UA and client version consistent (`§2.8`);
   - no cookie jar unless metadata is made session-coherent; do not mix account
     cookies into ambient list calls.
2. **`direct_session_client`** — homepage GET + `/player` POST with an explicit
   session cookie jar (shared only between those two calls, synchronized with
   the session snapshot).
   - `http2`, `gzip`+`brotli`;
   - `connect_timeout(5 s)`, `read_timeout(15 s)`, total 45 s for homepage
     (915 KB -> ~266 KB compressed), 20 s for `/player` JSON;
   - redirect policy = none/custom (manual redirect loop, §3.3);
   - response byte cap (for example 4 MiB HTML, 8 MiB JSON) to avoid unbounded
     memory from bad/malicious responses;
   - `referer` auto-add disabled (`referer(false)`) or controlled explicitly so
     redirects cannot add unexpected headers.
3. **`media_client`** — one shared static or one client retained across the
   whole process (or at least one per `StreamProxy` **shared by all range
   tasks**; current code already shares within one `StreamProxy`):
   - keep HTTP/1.1 for parallel chunk range requests initially (multiple TCP
     connections avoid H2 head-of-line/flow-control coupling; test H2 later
     `[?]`);
   - `gzip(false)` / `brotli(false)` (must compile features in but disable on
     this client); send `Accept-Encoding: identity` explicitly;
   - `connect_timeout(10 s)`, `read_timeout(30 s)`, **no total timeout**
     (a 1 MiB chunk on a 32 KB/s link takes ~32 s, and read_timeout resets per
     read; a total timeout would kill legitimate slow downloads);
   - `pool_max_idle_per_host(8)`, `pool_idle_timeout(30 s)`, **no
     `Connection: close`** on requests, `tcp_keepalive` defaults (15 s interval
     / 30 s user timeout on Linux) are appropriate;
   - per-request headers: `Range`, `User-Agent` (profile UA), optional
     `Accept-Encoding: identity`; no Cookie/Referer/Origin to googlevideo.
4. **`misc_client`** (or one per platform) — Kick/Twitch/PeerTube:
   - static `OnceLock`, `connect_timeout(5 s)`, `read_timeout(10 s)`,
     `timeout(15 s)`; `Accept: application/json`, configured UA where
     applicable; optional `gzip`/`http2`; one retry with jitter for idempotent
     GETs only.
5. **`update_client`** — keep one-shot 10 s total timeout; or reuse
   `misc_client` with `vidi/<version>` default UA.

Sketch (illustrative; not applied):

```rust
fn media_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .http1_only()
            .gzip(false)
            .brotli(false)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(30))
            // keep process env proxy support; document NO_PROXY for loopback only for children
            .build()
            .expect("media reqwest client")
    })
}

// In open_upstream:
client.get(&source.url)
    .header(USER_AGENT, &source.user_agent)
    .header(ACCEPT_ENCODING, "identity")
    .header(RANGE, format!("bytes={start}-{end}"))
    // no Connection: close
    .send()
    .await
```

Keepalive caveat: googlevideo may close idle connections aggressively; treat
stale-socket errors as normal transient connect errors and retry on a fresh
connection without counting them as content failure beyond the normal attempt
budget (`§4.2`). The current `MAX_CONNECTIONS=32` local semaphore is not an
upstream limit; add a per-`StreamProxy` upstream semaphore (for example 6–8
concurrent range requests shared between video and audio) rather than opening
`PREFETCH` per local connection without bound.

### 2.4 Connection pooling / HTTP/2 / DNS cache [V]/[P]

- Metadata clients (HTTP/1.1, keep-alive) reuse connections for `www.youtube.com`
  across homepage/player/metadata; `http_client` is shared by thumbnails and
  SponsorBlock (`i.ytimg.com`, `sponsor.ajay.app`) too. Feed fan-out
  (`fetch_subscription_feed` with `max_concurrent` semaphore, `youtube.rs:373+`)
  spawns many `post()` calls in parallel; with HTTP/1.1 each active call gets
  its own TCP+TLS connection, so an 8-way feed refresh does 8 handshakes per
  run unless pooled connections are free. Enabling HTTP/2 on the API client lets
  all concurrent feed calls multiplex over one/few connections and cuts
  handshake/DNS work. `[V]` code pattern; benefit `[P]`.
- Media client currently has **zero reuse**: `pool_max_idle_per_host(0)` plus
  `Connection: close` force a new connection for every chunk; every new
  connection resolves DNS (GaiResolver, no cache) and performs a rustls
  handshake. For a 2-hour 1080p video at ~5 Mbps, 1 MiB chunks = ~1,800
  requests = ~1,800 DNS+TCP+TLS cycles (audio adds ~100). On high-latency
  links, handshake RTTs directly cut effective throughput and make seeks/startup
  slow. Removing both settings and retaining a pool fixes this; measure with a
  local mock counting accepted TCP connections (`§8`). `[V]` mechanism;
  throughput gain `[P]`.
- `StreamProxy` creates a new `reqwest::Client` per stream; if a shared
  `media_client()` static is used, keep-alive connections can be reused across
  seek/restart/episodes to the same CDN host. Beware `pool_idle_timeout` and
  per-host max idle; no stale data crosses URL generations because ranges are
  explicit and validated. `[P]`
- No DNS cache exists in default `GaiResolver`; `reqwest` has a `hickory-dns`
  feature but that adds resolver configuration/DoH complexity. Keep
  keep-alive-based reuse first; if metadata pools still show repeated lookups
  or DNS stalls on VPN reconnects, consider `hickory-dns` with short cache
  TTL and explicit timeout. `[P]/[?]`

### 2.5 Proxy environment behavior and security [V]/[P]

Source facts (hyper-util `proxy/matcher.rs` in repo's 0.1.20 and probe's 0.1.22):

- Proxy env is read when each `reqwest::Client` is built (`Matcher::from_system`).
  Vidi's static clients capture env the first time they are initialized; changing
  `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY` later in the process has no effect until
  restart. `[V]`
- Precedence is `ALL_PROXY`/`all_proxy`, `HTTPS_PROXY`/`https_proxy`,
  `HTTP_PROXY`/`http_proxy`, `NO_PROXY`/`no_proxy`, with uppercase checked
  first. `[V]`
- If `REQUEST_METHOD` is set in the environment, hyper-util treats the process
  as CGI and disables all env proxies. This is a good CGI hardening behavior
  but surprising if Vidi is launched from a wrapper that leaks CGI env vars.
  `[V]`
- HTTP proxy applies only to `http://` destinations; HTTPS destinations require
  `HTTPS_PROXY` or `ALL_PROXY`. Verified with probe. `[V]`
- Proxy URL auth (`user:pass@host`) is supported and turned into Basic proxy
  auth; proxy URI parsing strips path/query. `[V]` source.
- `NO_PROXY` supports IPs, CIDRs, domains/subdomains, and `*`; empty
  `NO_PROXY` matches nothing. Loopback is **not** automatically bypassed
  (`127.0.0.1`, `localhost`, `::1` must be listed). Verified. `[V]`
- `rustls` + proxy: TLS to the destination goes through an HTTP `CONNECT` tunnel
  for HTTPS targets; no TLS interception unless the user installs a trusted CA
  for the proxy (§2.6). `[V]` source.

**Concrete failure A — local proxy hijacked by user proxy env [V]:**
User starts Vidi from a shell with `export http_proxy=http://127.0.0.1:8888`
(or `all_proxy=...`) and no loopback `NO_PROXY`. `watch_video` resolves direct
stream (via reqwest to https://youtube, likely direct when only lowercase
`http_proxy` is set), starts `StreamProxy` at `http://127.0.0.1:<port>/…`, and
launches `mpv`. libcurl in mpv sends the request for the localhost proxy URL to
`http://127.0.0.1:8888` instead of Vidi's local proxy. Result: playback fails
with a generic open error; user sees yt-dlp fallback also fail or stall. If the
env is set only as uppercase `HTTP_PROXY`, libcurl ignores it (HTTP) while
reqwest uses it for HTTP targets and yt-dlp/Python honors it; behavior differs
by protocol and tool.

**Concrete failure B — proxy egress mismatch / IP-bound 403 [P + ?]:**
`HTTP_PROXY` uppercase and `http_proxy` lowercase point to different proxies, or
only uppercase is set. Reqwest metadata/homepage/player use proxy A (uppercase
wins), while mpv/libcurl ignores uppercase HTTP_PROXY and reaches the local proxy
directly, whose upstream chunk requests use reqwest (proxy A). Wait: media
upstream requests are made by reqwest in `StreamProxy`, so metadata and media
both use reqwest's proxy selection. The mismatch risk is with the **fallback
yt-dlp path** (Python honors uppercase `HTTP_PROXY`) and mpv's own requests for
passthrough live manifests (`stream.passthrough == true`, direct googlevideo
URL passed to mpv), which use libcurl's proxy selection. If those two egress
via different IPs and CDN URLs are IP-bound, 403/geo inconsistency can occur.
Same reasoning applies to `NO_PROXY` lists that match one tool's case rules but
not the other's. `[V]` casing difference; IP-binding consequence `[?]` to be
confirmed with one controlled probe if desired.

**Concrete failure C — SOCKS5/Tor setup [V]:**
User has `ALL_PROXY=socks5://127.0.0.1:9050` (common on privacy setups). Every
reqwest call in Vidi fails with `unsupported scheme socks5`; the only working
path is yt-dlp fallback (if Python can use it), and the direct error is
classified `Transient` and retried. Fix: enable reqwest `socks` feature; or
detect unsupported proxy scheme at startup and print:
`Vidi: ALL_PROXY uses socks5, which this build does not support (enable reqwest
socks feature or unset ALL_PROXY)`.

**Proposed fixes [P]:**

1. **Child-process loopback bypass:** when spawning `mpv` (both animated and
   external paths in `player.rs:41-108,563-650,762-788`), `ffmpeg`
   (`download.rs:88,123`), and optionally any helper that may fetch the local
   proxy URL, add a helper:
   ```rust
   fn loopback_no_proxy_env(cmd: &mut Command) {
       for key in ["NO_PROXY", "no_proxy"] {
           let existing = std::env::var(key).unwrap_or_default();
           let merged = merge_no_proxy(&existing, &["127.0.0.1", "localhost", "::1"]);
           cmd.env(key, merged);
       }
   }
   ```
   Preserve existing entries, dedupe, support IPv6 brackets, do not override a
   user `NO_PROXY=*` (adding loopback is harmless). This was verified with mpv:
   `NO_PROXY=127.0.0.1` made libcurl bypass even when only lowercase
   `http_proxy` was set. Passing `--http-proxy=` did **not** disable env proxy.
2. **Startup diagnostics / optional config override:** if an active proxy env
   uses an unsupported scheme (socks without feature) or malformed URI, warn
   once at startup and expose a clear error instead of an opaque connect
   failure. Do not log proxy credentials.
3. **Document proxy variables** in README/help: HTTPS needs `HTTPS_PROXY` or
   `ALL_PROXY`; loopback children get automatic `NO_PROXY` injection; changing
   env requires restart because static clients capture env at build; both
   uppercase and lowercase should be kept consistent if set.
4. Optional: for users who want deterministic separation, add a `PROXY_MODE`
   (`env` default / `direct` / `system`) or `YTDLP_PROXY` pass-through; avoid
   inventing new proxy config unless requested. `direct` would call
   `.no_proxy()` on builders and clear env for child processes.
5. Security: Vidi never sends `Cookie`/auth to the proxy except
   `Proxy-Authorization`; do not print env values; ensure any new debug log
   redacts proxy credentials (`url` userinfo).

### 2.6 TLS/root store, certificate errors [V]/[P]

- `Cargo.toml` uses `rustls-tls` = `rustls-tls-webpki-roots`; webpki roots are
  compiled into the binary. Linux distro CA additions, corporate CA injected by
  `update-ca-certificates`, and per-user `SSL_CERT_FILE`/`SSL_CERT_DIR` are not
  consulted. Probe: local self-signed server with `SSL_CERT_FILE` pointed at the
  cert still returned `InvalidCertificate(UnknownIssuer)`. `[V]`
- `rustls-native-certs 0.8.5` (the crate behind reqwest feature
  `rustls-tls-native-roots`) explicitly loads system store and, on Unix, honors
  `SSL_CERT_FILE`/`SSL_CERT_DIR` (`src/lib.rs:8-56,198-206`). Enabling both
  features unions native roots with webpki roots (reqwest source extends root
  store for each enabled flag). Recommended for a public app: enable
  `rustls-tls-native-roots` and keep `webpki-roots` as fallback; document
  `SSL_CERT_FILE` support. If one wants to avoid trusting OS extras, stay
  webpki-only but add explicit per-URL/custom CA config; default desktop UX
  favors native roots. `[V]` crate behavior; `[P]` for Vidi.
- Certificate error classification: reqwest reports TLS failure as
  `is_connect() == true` **and** `is_request() == true` (probe); `Display` is
  only "error sending request for url (…)" while `Debug`/source chain carries
  `InvalidCertificate(UnknownIssuer)` / `CaUsedAsEndEntity` /
  `NotValidForName`. `fetch_player_data` maps any send error to
  `ResolveErrorKind::Transient` (`innertube.rs:686-691`), and `open_upstream`
  retries all send errors 3 times (`stream_proxy.rs:448-483`). Under a corporate
  MITM proxy with an untrusted root, Vidi will burn 3 attempts per chunk and up
  to 6 player attempts + 2 homepage attempts, always showing a generic error.
  `[V]`
- Fix matches §5:
  - enable native roots (and/or custom CA bundle env/config) as above;
  - error classifier: `ResolveErrorKind::Tls` / `NetError::Tls` permanent,
    message like `TLS certificate verification failed for www.youtube.com.
    If you are behind a proxy with a private CA, set SSL_CERT_FILE or install
    the CA; Vidi does not accept invalid certificates.`; never retry TLS errors
    in `open_upstream`/resolver session loop;
  - include the certificate error kind in the message (but never the URL).
- Captive portals: HTTPS to YouTube behind a captive portal often fails TLS
  verification or returns an HTML login page with HTTP 200 via an interception
  proxy. If TLS succeeds via user-installed CA, homepage parse fails with
  "homepage did not expose an API key" (currently classified transient and
  retried). Classifying "2xx HTML without ytcfg" as `CaptivePortal/ParseError`
  with a distinct message helps. `[P]`

### 2.7 DNS, IPv4/IPv6, happy eyeballs, network switches [V]/[P]/[?]

- Default resolver: `hyper-util` `GaiResolver` calls blocking
  `to_socket_addrs()` in `spawn_blocking` for every new connection; no DNS
  cache or TTL, no per-lookup timeout beyond outer request timeout. On a slow
  or dead DNS server, the blocking thread can outlive the cancelled future.
  `[V]` crate source.
- Happy eyeballs: `hyper-util` `HttpConnector` defaults
  `happy_eyeballs_timeout = Some(300 ms)` and `ConnectingTcp` splits addresses
  by preference (`Config::local_address_ipv6/v4`) and races preferred vs
  fallback families after delay; addresses within a family are tried
  sequentially, with `connect_timeout` divided by number of addresses in that
  family. `[V]` crate source. Vidi does not override these defaults. Good:
  broken IPv6 with working IPv4 should fall back after ~300 ms rather than
  hanging. Caveats: if DNS returns only broken AAAA records, there is no A to
  try; if the metadata client has no `connect_timeout`, a single hung connect
  consumes the 20 s total timeout (happy-eyeballs timer still applies only when
  both families exist). `[V]`
- No explicit IPv4-only/IPv6-only option; typically not needed. If CDN IPv6
  causes failures on a dual-stack host, the diagnostic should distinguish
  connect timeout/addrinfo; adding `IPV4_ONLY`/`IPV6_ONLY` config would require
  a custom resolver/connector (high complexity) — avoid unless real reports
  justify it. `[P]`
- Network switches/VPN/suspend-resume: metadata client keeps idle HTTP/1.1
  connections for 90 s (pool idle timeout) and no `read_timeout` (only total
  20 s). If a pooled connection is blackholed after an interface/route change,
  a request written on it can hang until the 20 s total timeout. `hyper-util`
  retries canceled requests on reused connections when `retry_canceled_requests`
  is true (default), which helps when the peer/FIN is detected, but not for
  silent blackholes. `[V]` pool/retry source; exact OS behavior `[?]`.
  Proposed: set `read_timeout(10–15 s)` and `pool_idle_timeout(30 s)` on
  metadata clients; keep total timeouts; on a connect/timeout error, drop/replace
  or rely on hyper opening a fresh connection; add one jittered retry for
  idempotent metadata GET/POST. The media client opens new connections per
  range (or keep-alive drops stale ones) and has `read_timeout(30 s)`, so it
  recovers on the next range after a switch, but rapid `100/200 ms` retries
  during an outage are too eager (`§4.2`). `[P]`
- VPN/proxy runtime switch: static OnceLock clients keep the proxy matcher and
  DNS results resolved at build time; reassigning `HTTP_PROXY`/`HTTPS_PROXY` in
  the process does nothing. Document "restart Vidi after changing proxy";
  alternatively build clients at startup/reload (`Arc<RwLock<Client>>`) if a
  live proxy toggle is ever added. `[V]/[P]`

### 2.8 Compression and request-header consistency [V]/[P]

- Compression: with no gzip/brotli features, requests carry no
  `Accept-Encoding` (probe `server.log`). Homepage saved HTML is 914,864 bytes;
  gzip -6 is 266,236 bytes; YouTube served `Content-Encoding: br` when curl
  advertised `--compressed`, and its response headers include `Server: ESF`,
  `Cache-Control: no-cache, no-store...` (homepage). At 50 KB/s, raw ~18.3 s
  vs gzip ~5.3 s, before TLS/RTT; 20 s total timeout is tight on slow mobile
  links and fails outright below ~46 KB/s. At 30 KB/s raw ~30.5 s fails; gzip
  ~8.9 s succeeds with headroom. Enabling `gzip`+`brotli` for metadata/session
  clients is a high-value slow-link fix. `[V]` sizes/feature; `[P]` latency
  arithmetic. Media responses are already compressed video/audio and Range
  requests must not be transparently decoded: disable each decompression flag
  on media client and send `Accept-Encoding: identity`; if an upstream still
  returns `Content-Encoding` non-identity, reject the range response rather
  than write compressed bytes into the media stream (`§4.3`). `[P]`
- Request headers today:
  - homepage (`innertube.rs:315-320`): UA Chrome/131 Linux, `Accept-Language:
    en-US`, `Cookie: PREF=hl=en&gl=US`.
  - `/player` (`innertube.rs:674-685`): per-profile UA (Safari/native),
    `Content-Type: application/json`, `Accept-Language: en-US,en;q=0.9`,
    `x-youtube-client-name`, `x-youtube-client-version`, `X-Goog-Visitor-Id`,
    `Origin: https://www.youtube.com`, optional `Cookie` (collected cookies,
    **without** `PREF`).
  - general `post()` (`innertube.rs:839-853`): UA Chrome/124 (builder default),
    `Content-Type: application/json` from `.json()`, no `Accept-Language`, no
    `Origin`, no `X-Goog-Visitor-Id`, no cookies, no `key` query param; client
    context version `2.20261217.11.00` (current) with UA Chrome/124 (stale)
    `[V]`.
  - media (`stream_proxy.rs:456-462`): `User-Agent` profile + `Range` +
    `Connection: close`; no `Accept-Encoding`, `Referer`, `Origin`, or cookies.
    `[V]`
  - headers are mostly coherent at the profile level (docs 01/02 analyze client
    context/PO-token headers); this doc's concern is transport-level
    inconsistencies: different Chrome versions across clients, missing
    `Accept-Encoding`, missing `PREF` on player (docs 01 §2.4), metadata lacking
    session identity (docs 02 §4 recommends sharing it), and `Referer: true`
    default in reqwest adding cross-origin Referer on redirects (probe).
  - Proposed policy table [P]:
    - one UA constant per client family; update API UA to same modern Chromium
      version as homepage/profile, or derive from ytcfg for WEB;
    - `direct_session_client`: send `PREF=hl=en&gl=US` from jar on both
      homepage and `/player`; keep `Origin` on player; `Accept-Language` same
      everywhere; no manual `Cookie` header once jar is in use;
    - `/player`: preserve per-profile UA/context headers; capture response
      `Set-Cookie` + `responseContext.visitorData` (`§3`); disable auto-referer
      or set consistent Referer;
    - `post()`: if session identity is adopted, send current client version,
      visitor id/cookies consistently and add `Origin`/`Accept-Language`;
    - media: keep minimal headers (UA+Range+Accept-Encoding identity), never
      cookies/auth/referer (signed URL already authorizes; avoids leaking
      account/visitor state to CDN and avoids fingerprint changes).
- `Referer`/`Origin`: player request body already contains
  `playbackContext.contentPlaybackContext.referer = https://www.youtube.com/watch?v=<id>`;
  header `Origin` is set on POST. Homepage GET has no Referer (normal). Auto
  redirect Referer is added by reqwest (`redirect.rs` `with_referer`), which
  could reveal internal API URL path to redirect targets, though URLs are
  public except the signed media URL (check media redirect: signed URL in
  `Referer` header? reqwest referer strips sensitive headers but default
  referer on redirect from a signed googlevideo URL could include the signed
  URL/query as Referer! Probe showed `referer: http://host/redirect302` on
  redirect. For media redirect, `Referer` could contain signed parameters in
  plaintext to another host; disable `referer(false)` on media/direct clients
  or restrict redirects to https and same/known hosts `[P]`/`[?]`). This is a
  concrete privacy/secret-leak risk if a CDN redirect is followed.

---

## 3. Session, cookie, and visitor-data lifecycle (transport details)

Docs 01/02 already define the session model and anti-bot strategy. This
section records the HTTP-level mechanics and concrete failure modes.

### 3.1 Current mechanics [V]

- `PlayerSession { api_key, visitor_data, sts, cookies: String }` cached for
  300 s in a global `OnceLock<std::sync::Mutex<Option<CachedSession>>>`
  (`innertube.rs:288-312`).
- `fetch_player_session()` (`innertube.rs:314-362`):
  - `GET https://www.youtube.com/` with `DIRECT_WEB_UA`,
    `Accept-Language: en-US`, `Cookie: PREF=hl=en&gl=US`.
  - Checks only `status.is_success()`; follows redirects automatically
    (reqwest default up to 10); no final-host check.
  - `collect_cookies(&resp)` (`innertube.rs:239-256`) iterates `Set-Cookie`
    headers of the **final response only**, splits on `;`, keeps first
    `name=value` pair, skips empty name/value, joins with `; `. It ignores
    `Expires`, `Max-Age`, `Domain`, `Path`, `Secure`, `HttpOnly`,
    `SameSite`, `Partitioned`.
  - Reads whole HTML via `resp.text().await` (unbounded, no size cap), merges
    `ytcfg.set` JSON, extracts API key/visitorData/STS.
- `fetch_player_data()` (`innertube.rs:648-710`):
  - sends profile UA/client headers/visitor id/Origin/cookie header;
  - maps HTTP 429 → `RateLimited`, 401/403 → `StaleSession`, other non-success
    → `ClientRejected`; **all `send()` errors** (DNS, connect, TLS, total
    timeout, redirect limit, proxy) → `Transient`;
  - `resp.json()` errors (including JSON decode, body timeout/truncated body)
    → `Transient`;
  - never inspects response `Set-Cookie`, `responseContext.visitorData`,
    `responseContext.mainAppWebResponseContext.loggedOut`, or `Retry-After`.
- `resolve_direct_stream()` (`innertube.rs:755-837`):
  - `session_attempt` 0/1; refreshes session (`cached_player_session(true)`) on
    `StaleSession`/`Transient` from any profile (after all 3 profiles), with
    150 ms sleep; homepage fetch failures retried once after 150 ms;
  - up to 6 `/player` + 2 homepage requests per resolve, all sequential;
  - no global timeout/cancellation; docs 02 recommends one refresh budget/backoff
    and warns about bot-check amplification.
- `cached_player_session(refresh=true)` race: cache lock is released before
  `fetch_player_session().await`; N concurrent calls each issue a homepage
  fetch and each overwrite the cache. `[V]`
- Refresh failure: if refresh is requested and `fetch_player_session()` fails,
  `cached_player_session` returns the error; the previously cached (possibly
  still-valid) session is left in place but not returned to the caller. `[V]`

### 3.2 Transport-level failure scenarios [V]

1. **Consent/redirect on homepage (`[V]` redirect mechanics, `[?]` current
   regional prevalence):** If `https://www.youtube.com/` responds 302 to
   `consent.youtube.com` or another host, reqwest follows it automatically;
   the final response's body is parsed for ytcfg. Because no cookie feature is
   enabled, `Set-Cookie` headers on the 302 are lost, cross-host redirect strips
   the manually sent `Cookie: PREF=...` (probe verified cross-port strip), and
   the ytcfg parse fails with "did not expose an API key" (classified transient
   and retried once). Docs 01/02 note missing `SOCS=CAI`/consent state; the
   transport angle is that automatic redirect handling gives no visibility or
   control over the hop, applies no host allowlist, and drops redirect cookies.
2. **`/player` rotation ignored:** If YouTube rotates visitor identity via
   response `Set-Cookie` (for example `VISITOR_INFO1_LIVE`) or
   `responseContext.visitorData`, `fetch_player_data` discards both; the next
   request sends stale visitorData/cookies mixed with a newer server state.
   This is also docs 01/02 policy, but implementation detail: you must inspect
   `resp.headers()` before consuming `resp.json()` (or use a jar) — currently
   the code goes straight to `.json()`. `[V]`
3. **Expired deletion cookies:** Current `collect_cookies` drops empty values,
   so the observed empty expired `__Secure-YEC=` is not sent; docs 01 correctly
   describes this (doc 09's "forwards expired __Secure-YEC" line is stale for
   the current code). However `collect_cookies` still forwards any non-empty
   cookie with past `Expires` or `Max-Age<=0`, ignores `Domain=...` (including
   `youtube.com` vs `.youtube.com`), and ignores `Path`. If a response sends an
   expired non-empty deletion cookie (`__Secure-YEC=deleted; Max-Age=0`),
   Vidi will keep sending it on every player call for up to 5 min. `[V]`
4. **Concurrent direct resolves / download + watch:** `watch_video` is awaited
   on the UI task, but downloads are spawned with `tokio::spawn`
   (`events/actions.rs:450,495`), and multiple Download actions can run
   concurrently; an expired session causes each task to fetch the homepage.
   Cold start with no cache also races if future code parallelizes resolves.
   `[V]` code pattern; duplicate homepage requests at most one per concurrent
   caller.
5. **Refresh failure during transient outage:** Session TTL expires during a
   brief network blip; the forced refresh fails, and the whole resolve fails
   even though the old session might still work for an idempotent player
   request. Conversely if old session is genuinely stale, retrying it wastes a
   request. Policy decision `[P]`: keep stale snapshot with `stale_expires`
   grace (e.g., 60–120 s) and allow at most one refreshed retry; or prefer
   failing clearly on network outage rather than sending stale visitor data.
6. **Session cache TTL vs transport cost:** Every 5 min of active use triggers
   a ~915 KB uncompressed homepage fetch (plus 2–3 homepage attempts on failure
   at 150 ms spacing). With compression + TTL 15–30 min + jitter (docs 02
   recommendation) network traffic and cold-start cost drop substantially.
   `[V]` current constants/size; `[P]` policy.

### 3.3 Proposed explicit session cookie jar + manual redirects [P]

Two implementation options; recommended is explicit session jar + manual
bounded redirect loop because it preserves session-tuple coherence and makes
redirect/cookie behavior testable without a hidden global jar:

```rust
#[derive(Clone, Debug, Default)]
struct CookieJar {
    // keyed by (name, domain, path) or simpler name -> entry
    entries: BTreeMap<String, CookieEntry>,
}
struct CookieEntry {
    name: String,
    value: String,
    expires: Option<SystemTime>, // from Expires or Max-Age
    domain: String,
    path: String,
    secure: bool,
}
```

- Parse `Set-Cookie` with the `cookie` crate (`cookie::Cookie::parse` handles
  quoted values, attributes; `reqwest`'s `cookies` feature already depends on
  it, or add `cookie` directly). Handle multiple `Set-Cookie` headers exactly.
- Drop empty names/values; drop expired (`expires <= now`, `Max-Age <= 0`);
  ignore deletion directives by removing existing entry; match host
  (`youtube.com` / `.youtube.com` rules) and path; cap count (e.g., 32) and
  header length (~4 KiB); deterministic order.
- Start jar with `PREF=hl=en&gl=US` instead of sending a separate header; apply
  jar to both homepage and `/player` (only `youtube.com` host). Never persist
  to disk, never log values.
- Replace reqwest automatic redirects on the direct client with a manual loop
  (`.redirect(reqwest::redirect::Policy::none())`), max 5 hops, only `https`
  (reject downgrade), same-host or explicit `consent.youtube.com`/`accounts`
  handling, preserving method/body only on 307/308; for 301/302/303 on a POST
  API call treat as an error (do not silently convert `/player` to GET). Collect
  `Set-Cookie` on **every** hop into the jar. Detect redirect loops and report
  final host/status in the error (host only, no signed query).
- For `/player` response: inspect `resp.headers()` (Set-Cookie) before reading
  body; parse body via bounded reader; if `responseContext.visitorData` is
  present and non-empty, update snapshot visitorData atomically with the jar;
  keep the session snapshot immutable per request (clone or Arc) so a request
  never mixes visitorData from one snapshot with cookies from another; commit
  rotation back to cache only if snapshot epoch matches (avoid concurrent
  regressions).
- Alternative: enable reqwest `cookies` feature and use an `Arc<Jar>` via
  `cookie_provider`. That handles redirects and expiry automatically (probe
  shows no cookie feature currently), but a global jar shared across
  concurrent requests can mix session snapshots and metadata calls; if used,
  scope it to the direct client and still enforce snapshot/visitor consistency.
- Single-flight refresh: replace `std::sync::Mutex<Option<...>>` with a
  `tokio::sync::Mutex<SessionSlot>` or `Notify`+generation state machine; first
  caller captures refresh responsibility and awaits homepage fetch, other
  callers wait for that generation instead of each fetching. Do not hold the
  mutex across unrelated waits longer than necessary; cancellation of one
  caller should not cancel a shared refresh (spawn refresh task or let leader
  continue). Add jitter (e.g., ±10–20% of TTL) and a failure backoff/cooldown
  shared across callers; docs 02 §7.3 recommends concrete budgets/Retry-After.
- Session fetch should use `direct_session_client` with compression and timeouts
  from §2.3; cap HTML size; treat 2xx HTML without ytcfg as parse/consent
  class, not generic transient.

---

## 4. CDN and stream delivery resilience

### 4.1 Chunk transport and connection reuse [V]/[P]

Current mechanics (`stream_proxy.rs`):

- Constants: `CHUNK_SIZE = 1 MiB`, `FIRST_CHUNK_SIZE = 256 KiB`, `PREFETCH = 4`,
  `MAX_CONNECTIONS = 32`, `CHANNEL_CAPACITY = 64` messages.
- `StreamProxy::start` builds one `Client` per stream with
  `.http1_only().pool_max_idle_per_host(0).connect_timeout(10s).read_timeout(30s)`.
- `handle_connection`:
  - reads request headers with a 5 s per-read timeout, 16 KiB cap;
  - parses only `Range`, accepts GET/HEAD only, routes exact token paths;
  - total==0 handled specially before range parsing;
  - sends `Content-Length` for requested span, `Content-Range` only for partial
    requests, `Accept-Ranges: bytes`, `Connection: close` to local client;
  - opens upstream first chunk (≤256 KiB or full span), validates, sends
    response headers, streams first chunk, then prefetches up to 4 × 1 MiB chunks
    via detached `tokio::spawn` tasks and bounded `mpsc` channels.
- Every `open_upstream` request adds `Connection: close` and the client pool is
  disabled; each chunk task is a fresh connection, DNS lookup, TLS handshake;
  `probe_source` and `start` also use this client.
- Chunk tasks write each reqwest body chunk as a message through a bounded
  channel capacity 64 (not "unbounded"; doc 05's old note is stale; a message
  can be ~8–64 KiB depending on hyper buffer, so buffered memory is bounded by
  capacity × chunk size plus one chunk per task). Backpressure works when the
  client reads slowly: sender blocks after 64 queued messages, upstream TCP
  backpressure eventually stalls.
- However, detached tasks are not owned/cancelled by the connection; if the
  client disconnects or seeks, a task blocked upstream stops on next
  `tx.send` failure, but one blocked waiting for response headers/body read may
  linger until connect/read timeout. A seek opens a new local connection with
  its own first chunk + 4 prefetches while old prefetch tasks may still be
  consuming bandwidth for a short period. `[V]`
- Local semaphore `connections` is acquired with `try_acquire_owned`; when
  exhausted, accepted socket is simply dropped (`continue`) without an HTTP 503;
  each local connection can spawn up to 5 upstream requests (first + 4 prefetch)
  per track; no global upstream concurrency limit. `[V]`

Proposed [P]:

- Use shared keep-alive `media_client` (§2.3), remove `Connection: close` and
  `pool_max_idle_per_host(0)`. Keep HTTP/1.1 per chunk for parallel-range
  throughput; verify connection reuse reduces TCP accepts and TTFB in mock
  tests. For each `StreamProxy`, keep one client shared by video/audio and all
  chunk tasks (already shared within `StreamProxy`; move to shared static only
  if cross-episode reuse desired).
- Add per-proxy upstream semaphore (e.g., 6–8) acquired around
  `open_upstream`+body read in chunk tasks, shared by both tracks, so audio
  prefetch cannot starve video and abandoned seeks cannot open unbounded
  sockets.
- Track local connection handlers and all chunk tasks in a `JoinSet` owned by
  the handler/`StreamProxy`; abort on handler drop and on `StreamProxy` drop
  (store an `AbortHandle`/`CancellationToken` shared with listener). Ensure
  child tasks select on cancellation while reading upstream. On seek/local
  disconnect, stop prefetched range reads immediately rather than waiting for
  next body chunk/read timeout. `[V]` current lifecycle; fix `[P]`.
- On local connection limit overflow, write `HTTP/1.1 503 Service Unavailable`
  with `Retry-After: 1` instead of silently closing; this gives mpv a clearer
  error and allows retry. `[P]`
- Set `Accept-Encoding: identity` and reject non-identity response; do not
  enable decompression on media client. `[P]`
- Seek patterns: each new local connection starts a fresh first chunk at the
  requested byte offset; keep `FIRST_CHUNK_SIZE` small (256 KiB currently good
  for TTFB/seek discard); avoid prefetching until first chunk headers/bytes
  succeed (current order does that). With keep-alive, benchmark whether
  512 KiB/1 MiB chunks are better on this laptop and on high-RTT links; keep
  constants centralized and add mock benchmark harness (`§8`). `[P]`

### 4.2 Retry, backoff, Retry-After, shared cooldown [V]/[P]

Current behavior (`stream_proxy.rs:406-483,485-534,551-610`):

- `open_upstream` makes up to 3 attempts in a loop (`for attempt in 0..3`),
  sleeping 100 ms then 200 ms between attempts; no jitter, no global budget.
- On non-success validation, `retryable_status` returns true for 408, 425, 429,
  and any 5xx; anything else (401/403/404/410/416/451/etc.) breaks immediately.
- On `send()` error, it retries **all** errors (DNS failure, TLS certificate
  error, connection refused, timeout, invalid URL) up to 3 times with same
  sleeps.
- It ignores `Retry-After` on 429/503 (also ignores headers on validation
  because only `resp.status()` is examined; the response is dropped).
- `stream_response_to_socket` and `stream_chunk_to_channel` read body chunks;
  on read error or no-progress EOF they increment `failures` up to >3 (4
  attempt cycles) with sleeps 100/200/300 ms; on clean EOF **with** progress
  (`pos > before`) they do not increment failures, immediately issue another
  `open_upstream` from `pos`, with no backoff and no cap (§4.3).
- Each chunk task is independent: on a transient 503, up to 4 prefetched chunks
  for a track plus audio prefetch can retry in lockstep (`100/200 ms` after
  responses), producing request bursts; mpv/libcurl may also retry the local
  request on truncated body, multiplying upstream requests. Docs 05 measured
  this amplification pattern with old retry rules; the current retry loops
  still have no cross-chunk coordination.
- On failure before headers are sent (first chunk), handler replies HTTP 502
  `Bad Gateway`; typed reason (TLS/DNS/429/403/range mismatch) is lost. After
  headers are sent (later chunk or mid-first-chunk), socket is closed mid-body
  and client sees `IncompleteRead`/early EOF; no status or reason reaches mpv.

Proposed [P]:

1. **Typed upstream errors** (see §5.3) carrying status, host, retry-after,
   and kind; preserve ability for doc 06 refresh coordinator to distinguish
   expiry (`403/410/FormatChanged`) from transient (`429/5xx/timeout`) and
   never refresh immediately on `429`.
2. **Retry policy:**
   - parse `Retry-After` (integer seconds, and HTTP-date; add a small date
     parser or tolerate only numeric initially with fallback jitter). For 429
     and 503, wait `max(Retry-After, backoff)`; cap wait so user can fail fast
     (e.g., if wait > 30–60 s, return typed `RateLimited` to trigger a clear
     message rather than hanging a chunk silently). `[P]`
   - exponential backoff with **full jitter**: base 200–250 ms, factor 2,
     cap ~4 s, only for retryable statuses/transient network errors; never
     retry TLS certificate errors, DNS NXDOMAIN/invalid host, 401/403/404/410/
     416/451. `Retry-After` takes precedence.
   - collapse nested retry loops into one budget per range request: e.g.,
     `MAX_HTTP_ATTEMPTS_PER_CHUNK = 4` total across open + body reconnect, and
     `MAX_RECONNECTS_PER_STREAM = 12–16` per local connection (tunable); each
     attempt logged with reason in debug log. `[P]`
   - shared per-source/backoff gate: an `Arc<Cooldown>` (`Mutex<Option<Instant>>`)
     in `Sources` consulted by every chunk task before opening; on 429/503 set
     gate to `now + wait + jitter`, on other retryable failures small jittered
     gate; if gate exceeds remaining patience return typed error. This prevents
     4 prefetch retry waves in lockstep. `[P]`
3. **Retry timing tests** with mock server: 403/410 no retries; 429 with
   `Retry-After: 2` no request before 2 s and one shared cooldown across 4
   concurrent chunk tasks; 503 retries jittered/capped; TLS error 1 attempt;
   total per-chunk requests ≤ configured budget; clean EOF tiny-progress capped.
4. `Retry-After` on first-chunk failure: translate to local 503 + `Retry-After`
   header to mpv when possible (before sending media headers), or typed error
   surfaced in UI/log if mpv exits; after headers, close and record reason.
5. Keep media URL re-resolution separate (doc 06): `open_upstream` should not
   swallow 403/410 as generic error; expose typed `Expired` so refresh
   coordinator can swap generation, and never retry 403 with same URL in a
   loop.

### 4.3 206/Content-Range/Content-Length, Range edges, HEAD, early EOF [V]/[P]

Current validation/routing behavior (all source-verified):

| Case | Current behavior | Issue / proposed fix |
|---|---|---|
| `probe_source` 206 missing `Content-Range` | Error (`probe returned invalid Content-Range`) | No HEAD/retry fallback; if metadata length was absent, source setup fails instead of trying HEAD/probe again. `[P]`: probe with GET Range then HEAD fallback on 405/400/501/missing header; use `Content-Range` total; if 200 with Content-Length accept; cap probes and avoid reading full body. |
| `source_for` trusts metadata `contentLength` | Never probes when `Some(total)` | Stale/wrong `contentLength` makes every upstream chunk fail `resp_total != total` (see `validate` below), never corrected until doc 06 refresh. `[P]`: on first total mismatch, either re-probe or return typed `FormatChanged/Refresh` to doc 06 coordinator instead of generic 502; never silently continue. |
| `probe_source` accepts any 2xx, including 200 | If server ignores `bytes=0-0` and returns 200, uses `Content-Length` as total | If `Content-Length` is compressed/transcoded size (rare) or absent -> error; could also read one byte; accept only if length sane and `Content-Encoding` identity. `[P]` |
| `probe_source` returns 3xx? reqwest follows redirects automatically up to 10 | Probes signed URL via redirect; final validated | Need policy/allowlist for redirects; avoid forwarding `Referer` (signed URL). `[P]` |
| `validate_upstream_response` 206 | Requires `resp_start == start`, `resp_end <= end`, `resp_total == total`; **does not reject `resp_end < resp_start`**, does not check `Content-Length` vs `resp_end-resp_start+1`, does not check `Content-Type`/`Content-Encoding` | Tighten: require `resp_end >= resp_start`; optionally require `resp_end == end` or accept shorter only if body finishes and total matches; if `Content-Length` present require exact span length; reject `Content-Encoding` non-identity for media; record first `Content-Type`/`ETag` and reject changes across chunks. `[P]` |
| `validate_upstream_response` 200 | Accepts only `start == 0`; otherwise error | Good; for start==0 with full body, `stream_response_to_socket` truncates to requested end (works for first 256 KiB) and discards rest; okay but if server returns 200 for later prefetch start>0 -> error/retry. Could reject all 200 when Range requested >0 before reading body (currently does). `[P]` add test that first chunk 200 body cap doesn't leak bytes. |
| `Range` parsing (`parse_range`) | Case-sensitive `bytes=`; supports `bytes=a-b`,`a-`,`-n`; first of comma list; clamps end to total-1; rejects start>=total, suffix==0, reverse, other units; `parse_range(None, 0)` would underflow (`total-1`) if called, but `handle_connection` short-circuits `total==0` | RFC 9110 range unit is case-insensitive: accept `Bytes=` etc. (`eq_ignore_ascii_case` on `bytes`); reject/ignore whitespace after `bytes`? standard grammar doesn't allow; keep strict but test; use `total.checked_sub(1)`; multi-range: mpv uses single range; returning first only is acceptable for a proxy but note clients requesting multipart get incomplete semantics; could return 416 or first range with single 206 (current doc 05 test). Add `If-Range`? mpv unlikely; ignore. `[P]` |
| Suffix range on empty file | `total==0` branch sends 200 `Content-Length: 0` even for Range; no `Content-Range` | Fine; for invalid Range on empty file might expect 416; low priority. `[P]` |
| HEAD request | Parses method, then **opens upstream first range** (`open_upstream`) before sending headers, then returns headers and drops response (body unread) | Wastes upstream connection+TLS+bytes on every HEAD; if total known from metadata, no upstream request is needed; if total unknown, probe once (or skip for HEAD and send 200 with metadata values). `[P]`: check method after range/headers; respond `HEAD` with `Content-Length`/`Content-Type` from source (and `Content-Range` if partial) without `open_upstream`. Note `Content-Type` may be `application/octet-stream` if metadata omitted; probe only if unknown. |
| `stream_response_to_socket` early clean EOF with progress | Loops immediately to `open_upstream` from new `pos`; no failure count/backoff because `read_error || pos == before` false | If server truncates cleanly to tiny progress repeatedly (1 byte/response), unbounded requests; fix count every short/EOF response as a retry event, cap attempts, require minimum progress or total bytes, jitter backoff. `[P]` |
| `stream_chunk_to_channel` same clean EOF | Same infinite-progress loop; sends errors only after >3 failures with no progress | Same fix; additionally stop on cancellation and cap total attempts per range. `[P]` |
| Mid-body read error with progress | `read_error` increments failures and backoff; retries from `pos` via `open_upstream` | Good; but `failures > 3` allows 4 read error cycles and `open_upstream` itself retries 3 => nested budgets; unify. `[P]` |
| Clean EOF *with* progress in `stream_response_to_socket` after `open_upstream` error | `open_upstream` error propagates via `?` and handler returns Ok (socket close) | Surface typed error/reason; avoid silent close where cache can report. `[P]` |
| `Content-Length` mismatch / truncated HTTP body | reqwest/hyper usually returns `IncompleteMessage` on `resp.chunk()` if Content-Length not satisfied; treated as `read_error` | Good; verify with mock server tests where server sends fewer bytes than declared vs closes cleanly; classify as `Truncated`. `[P]` |
| Server sends `Content-Encoding: gzip` on Range | No decompression configured; proxy writes raw compressed bytes while claiming `Content-Type: video/mp4`, offsets corrupt | Reject non-identity `Content-Encoding` in `validate_upstream_response`/probe; send `Accept-Encoding: identity`; test with mock. `[P]` |
| Upstream returns invalid `Content-Range` (`bytes */total` or total `*`) | `parse_content_range` requires numeric total and `start-end/total`, returns None -> validation error; `retryable_status` sees 206 (not retryable), breaks | Fine to reject; include typed parse error. For 416 from upstream `Content-Range: bytes */total` handled? `validate` fails non-success, status 416 not retryable -> 502; fine. `[P]` |
| `HEAD`/`GET` local response headers | Always `Connection: close` to mpv; no `Date`, `Accept-Ranges: bytes`; Content-Type sanitized from upstream metadata (`sanitize_content_type` strips params and control chars, fallback octet-stream) | Local close is okay (mpv opens new per range/seek); could keep-alive locally if mpv reuses; not critical. `[P]` low priority. |
| Local request header read | 5 s per-read timeout, 16 KiB cap; if client sends no final CRLF, times out; no total read timeout across slow-drip | Fine; consider 5 s total header deadline and 8 KiB; malformed method/path returns 404/405; no auth (doc 09). `[P]` low. |

### 4.4 Chunk size, concurrency tuning, seek behavior [V]/[P]

- Current defaults: 256 KiB first chunk, 1 MiB chunks, prefetch 4 per track,
  channel capacity 64 messages. Doc 05 benchmarked these values on a synthetic
  upstream (pre-keepalive) and found them reasonable; no need to change blindly
  before fixing connection reuse/retry. `[V]` constants; `[P]` retest.
- After keep-alive:
  - smaller chunks (512 KiB) reduce abandoned bytes on frequent seeks and
    improve recovery granularity, but increase HTTP request overhead; larger
    chunks (2 MiB) reduce requests but increase tail discard and buffering;
    1 MiB is a reasonable default; measure with local mock at 1 Mbps / 40 ms
    RTT and 8 Mbps / 10 ms RTT. `[P]`
  - `PREFETCH=4` per track can mean 8 simultaneous upstream connections
    (video+audio) plus audio tiny prefetch; on a bandwidth-limited link,
    prefetch competes with the first playable chunk and audio. Consider a
    shared prefetch budget across tracks (e.g., 4–6 total in-flight ranges) or
    adaptive prefetch tied to observed throughput/rebuffer; keep first chunk
    priority (`FIRST_CHUNK_SIZE` before spawning prefetch, current). `[P]/[?]`
  - Because chunk tasks are detached, seek bursts create old + new prefetch
    tasks; fix ownership/cancellation first (`§4.1`), then re-benchmark. `[P]`
- Audio/video alignment: both tracks are independently HTTP-range-served at
  the same byte offsets requested by mpv; retries always use exact
  `bytes=pos-end`; no cross-track byte coupling exists at the HTTP layer.
  Mid-stream failure of only audio closes audio body early; currently mpv may
  see audio EOF while video continues (doc 05/06 startup watcher only detects
  audio EOF near startup). With typed errors + refresh coordinator (doc 06),
  restart both mpv inputs from the same time-pos; do not independently swap
  audio/video URLs without generation matching. `[V]` proxy behavior;
  coordination `[P]`.

### 4.5 CDN redirect/host rotation, IPv6, proxy headers, live passthrough [V]/[P]/[?]

- Signed googlevideo URLs are typically direct (probed 206 in earlier docs);
  reqwest follows any 3xx automatically up to 10 hops. `[V]` default; current
  CDN redirect behavior `[?]` not re-probed. Risks:
  - automatic redirect can downgrade HTTPS to HTTP for media (reqwest default
    does not require HTTPS; `.https_only(true)` or custom policy needed);
  - `Referer: true` default may put the original signed URL in a Referer header
    on redirect (privacy/signed URL leak); disable on media/session clients;
  - `Set-Cookie`/auth stripped cross-origin is good; media sends no cookies
    anyway;
  - redirect adds RTTs to every chunk if URL is redirected per request; could
    cache final URL after validating same content-range/total, restricted to
    `https` and `*.googlevideo.com`, for the lifetime of the source. `[P]/[?]`
- Live passthrough (`DirectStream.passthrough`, HLS/DASH manifest URL) bypasses
  `StreamProxy` and gives the signed manifest URL directly to `mpv`
  (`events/actions.rs:72-96`). That means proxy env/no_proxy, TLS roots, DNS,
  redirects, and timeouts are those of mpv/libcurl, not Vidi's reqwest; signed
  manifest URL could contain sensitive tokens; do not log it. Also no refresh
  built-in (doc 06 §7.4). `[V]`
- IPv6 CDN: see §2.7; happy-eyeballs 300 ms is enabled by default. If CDN host
  resolves to many addresses, `connect_timeout / addrs.len()` in hyper-util
  means each address gets a smaller slice (e.g., 10 s / 4 = 2.5 s) before next;
  acceptable but test slow IPv6 route if users report stalls. `[V]` mechanism;
  real IPv6 path `[?]`.
- Proxy/client behavior: request headers to googlevideo currently only UA and
  Range; no cookies (good). Consider adding `Accept-Encoding: identity` and no
  `Referer`/`Origin`; keep UA matching the innerTube profile that issued the
  signed URL (GVS may check consistency; current code does preserve profile UA
  into `DirectStream.user_agent` and both probe/chunks use it). `[V]/[P]`
- `probe_source` and `start` source setup is sequential for video then audio
  when lengths are missing; each probe adds TLS RTT. With shared media client +
  keepalive, not a big issue; if both lengths missing, probe in parallel
  (`tokio::try_join!`) for faster startup. `[P]`

### 4.6 Integration boundary with URL refresh (doc 06) [P]

Doc 06 defines the refresh coordinator and generation-aware proxy state. From
the transport layer, the required seams are:

- `open_upstream`/chunk task returns a typed `UpstreamError` including HTTP
  status/Retry-After/host/range, not a flattened `anyhow` string; 403/410 map to
  `Expired` (candidate for refresh once), 429 to `RateLimited` (cooldown, no
  immediate refresh), 5xx/timeout/connect to retryable `Transient`, range/length
  mismatch to `FormatChanged`, TLS/DNS to permanent/terminal network categories.
- `stream_chunk_to_channel` must send typed errors rather than `Err(String)` so
  the consumer can trigger a single refresh/restart decision without parsing
  text; cancellation is observable as a distinct `Cancelled` (don't retry/refresh
  on normal seek disconnect).
- `Source` should carry generation/format identity from `DirectStream` per doc
  06; a successful refresh swaps both video and audio under lock and invalidates
  old generation tasks; never log old/new signed URLs.
- When refresh fails permanently, surface a classified message (expired/geo/
  rate-limited) instead of raw `502`/EOF; keep doc 06's one-refresh-per-failure
  budget.

---

## 5. Error classification, observability, and cancellation

### 5.1 Current signals [V]

Resolver (`innertube.rs:52-93,648-710,755-837`):

- `ResolveErrorKind`: `BotCheck`, `LoginRequired`, `AgeGate`, `Unplayable`,
  `RateLimited`, `NoFormats`, `ClientRejected`, `StaleSession`, `Transient`.
- `/player` HTTP status map: 429 -> RateLimited; 401/403 -> StaleSession;
  other non-2xx -> ClientRejected.
- Every reqwest send error (DNS, connect, TLS cert, timeout, proxy, redirect,
  body read error) and every JSON decode/body error -> `Transient`.
- Homepage fetch errors (any reason) are wrapped as a single `Transient`
  message and retried once; root cause mostly lost (see §5.2).
- `refreshable()` only StaleSession/Transient; BotCheck does not refresh, but
  tries all 3 profiles first, then falls back to yt-dlp in `watch_video`.
- `/player` 403 from InnerTube is mapped `StaleSession` (refresh), but docs
  02 notes 403 could be permission/PO-token; refresh once bounded.
- Media/proxy layer returns plain strings; no classification reaches
  `watch_video`. `player.rs` classifies only mpv log text with
  `PERMANENT_FAILURES`/`RETRYABLE_FAILURES` (`player.rs:997-1006`);
  `attempt_watch_direct` errors are swallowed by `let Ok(...) else { break; }`
  (`actions.rs:160-162`), so proxy startup failures often produce no useful
  message unless yt-dlp also fails.

### 5.2 Observability bugs [V]

1. **URL / API key leak in surfaced errors:** `fetch_player_data` formats
   `format!("YouTube player request failed: {err}")` using `reqwest::Error`
   `Display`. As probe showed, reqwest Display is
   `error sending request for url (https://www.youtube.com/youtubei/v1/player?key=...&pretty_print=false&id=...)`.
   `watch_video` displays `direct_error` in the TUI (`actions.rs:213-214`).
   API key is public-ish but docs 01 say keep it out of logs/errors; more
   importantly the signed media URL can appear in reqwest Display for proxy
   probe/open errors if ever formatted, leaking IP/expiry/signature tokens into
   terminal/error UI/screenshots. `[V]`
2. **Root cause hidden / duplicated context:** `anyhow::Error` implements
   `Display` as outermost context only. `fetch_player_session` adds
   `.context("YouTube homepage request failed")?`; `resolve_direct_stream` does
   `format!("YouTube homepage request failed: {err}")`, producing
   `YouTube homepage request failed: YouTube homepage request failed` and
   dropping TLS/DNS/timeout source. `post()` contexts (`innertube search
   request failed`) similarly hide HTTP/TLS detail in UI (`AppEvent::Error`).
   Need `format_error_chain` (`{:#}` or manual `source()` traversal). `[V]`
3. **TLS/DNS distinction absent:** `is_connect()` is true for both DNS, TCP
   refusal, and TLS certificate errors (probe); code never inspects sources, so
   permanent TLS/misconfiguration is retried and reported as generic network
   error. `[V]`
4. **No debug/log visibility:** project has no `tracing`/`log` setup for network
   paths; errors only bubble to UI strings, many are dropped (`let Ok(...)`,
   SponsorBlock returns empty on any error, preview returns false, yt-dlp
   fallback hides direct error on success). Troubleshooting slow-link/CDN/bot
   issues from user reports is guesswork. `[V]`
5. **Silent close mid-body:** proxy closes socket on chunk errors; mpv log shows
   generic `HTTP error 4xx`/`Failed to open`/`partial file`; exact cause
   (429 vs 403 vs TLS vs truncation) is lost and `should_retry_playback` only
   substring-matches log lines. `[V]`
6. **`resolve_direct_stream` `last_error` selection:** returns error from the
   last profile attempted, not necessarily the most informative; e.g., profile
   A returns BotCheck (specific), profile B returns ClientRejected (generic) ->
   user sees generic. Docs 02 §7 recommends choosing/aggregating best error;
   transport classifier should preserve kind/priority. `[V]`

### 5.3 Proposed typed network error model [P]

```rust
#[derive(Debug, Clone)]
pub(crate) enum NetErrorKind {
    Dns,                 // unknown host, resolver failure
    Connect,             // refused/unreachable/reset before response
    TlsCertificate,      // UnknownIssuer/NotValidForName/handshake fail due cert
    Timeout { phase: Phase }, // connect/read/total
    ProxyConfig,         // unsupported socks/malformed proxy env
    Redirect,            // too many/unsafe redirect
    HttpStatus { status: u16, retry_after: Option<Duration> },
    BodyTruncated,
    RangeMismatch { expected: Range, got: Option<String> },
    ContentEncodingNotIdentity,
    JsonDecode,
    Cancelled,
}

pub(crate) enum Phase { Connect, Read, Total }
```

Classifier rules:

- `e.is_timeout()` -> Timeout (inspect `e.is_connect()` and phase context if
  available);
- source chain contains certificate/UnknownIssuer/NotValidForName/etc. ->
  TlsCertificate; never retried;
- source chain contains `dns error`/`failed to lookup address`/`name or service
  not known` -> Dns; permanent-ish (retry only once with backoff if desired);
- `e.is_connect()` otherwise -> Connect;
- `e.is_redirect()` -> Redirect;
- `e.is_body()`/`is_decode()`/hyper `IncompleteMessage`/JSON error ->
  BodyTruncated/JsonDecode;
- proxy URI unsupported scheme detected at startup -> ProxyConfig;
- HTTP status -> typed status with parsed Retry-After; map to resolver kinds:
  429/503 -> RateLimited (honor Retry-After/cooldown), 401/403 -> StaleSession
  (with caution: 403 may be permission), 5xx/408 -> Transient, others ->
  ClientRejected/Permanent.
- Keep human message composed from kind + host (redacted), e.g.:
  - TLS: "TLS certificate verification failed for www.youtube.com (set
    SSL_CERT_FILE or install the CA; Vidi does not ignore certificate errors)"
  - DNS: "Could not resolve www.youtube.com (DNS/network is offline)"
  - Proxy: "Proxy environment uses unsupported SOCKS scheme..."
  - Timeout: "Network request to www.youtube.com timed out after 20s"
  - CDN 429: "YouTube CDN rate-limited this stream (retry in 60s)"
  - Range: "Stream source changed or returned inconsistent byte range"
  - Truncated: "Stream ended early; retrying failed"
- Use this in `fetch_player_data`, `fetch_player_session`, `post`, `probe_source`,
  `open_upstream`, and proxy connection handler (`typed error -> local 502/503`
  with reason in error body? `mpv` may display? At least internal log and error
  status code: 502 vs 503+Retry-After vs 416).

### 5.4 Redaction and debug logging [P]

- Central helpers:
  ```rust
  fn redact_url(raw: &str) -> String {
      url::Url::parse(raw).ok()
          .map(|u| format!("{}://{}{}", u.scheme(), u.host_str().unwrap_or("?"), u.path()))
          .unwrap_or_else(|| "<invalid-url>".into())
  }
  fn error_chain(err: &dyn std::error::Error) -> String { /* join Display of source chain, no URLs? redact each */ }
  ```
  Never include query strings or userinfo. `reqwest::Error` Display includes
  URL; either use class/host message only or strip URL with `redact_url`.
- Do not log/display: cookies, `Set-Cookie`, `visitorData`, `X-Goog-Visitor-Id`,
  API key query, signed googlevideo URLs/query, `Authorization`, proxy
  credentials. Also truncate/avoid raw response bodies (could include session
  values/HTML).
- Optional debug log (enabled by env `VIDI_NET_DEBUG=1` or config) to a file in
  cache dir (not stderr, which corrupts the TUI) with structured lines:
  timestamp, event (`homepage`, `player`, `media_range`, `session_refresh`),
  host (no path/query), attempt, duration ms, status, bytes, error kind,
  cooldown/backoff decision. Rotate/size cap; tests assert no secret fields.
- `error_chain` plus typed kind ensures slow-link reports show "timeout/TLS/DNS"
  instead of only "failed". For UI messages keep concise first line; debug log
  has the full chain.

### 5.5 Cancellation and request lifecycle [P]

- `while_buffering` (`player.rs:360-415`) animates while awaiting resolver but
  polls no keys/cancel channel; a slow-stuck resolve cannot be cancelled from
  UI. Add cancellation token (`tokio_util::sync::CancellationToken` or
  watch/oneshot) polled alongside terminal key events (Esc/q/Ctrl-C), with
  `tokio::select!` around the resolver future; on cancel drop future/abort child
  tasks and restore TUI; show "Cancelled" not failure. If adding a key handler
  while raw mode is active is nontrivial, at least wrap resolve in an outer
  timeout budget (e.g., 45–60 s configurable) whose expiry produces a clear
  timeout error instead of 160 s. `[P]`
- All spawned metadata tasks (`events/list.rs`, `events/search.rs`,
  `events/actions.rs`) run detached and send results via `AppEvent`; add
  request/generation IDs and abort previous in-flight fetch on screen
  change/navigation/quit, or ignore stale results by generation. Currently
  navigation can leave old requests completing and updating `loading`/lists.
  `[P]`
- `StreamProxy` connection handlers and chunk tasks: ownership/cancel as in
  §4.1; `Drop` should abort listener + all connection tasks; per-connection
  task should cancel its chunk prefetch tasks on disconnect/seek; use
  `tokio::task::JoinSet` or `AbortOnDrop` handles. `[P]`
- `spawn_blocking` DNS lookups cannot be cancelled; keep timeouts on outer
  futures and avoid unbounded retries while offline; optionally `hickory-dns`
  with async timeout if needed. `[P]/[?]`
- Process-level offline behavior: if no network, homepage fetch fails after
  timeout; don't multiply attempts (2 homepage + 6 player max currently only
  if session succeeds; if homepage fails 2 attempts); respect backoff across
  app-level actions; show single offline message rather than per-item errors.

---

## 6. Concrete end-to-end failure scenarios

1. **Slow 3G mobile hotspot (cold start):**
   - Vidi starts, update check and discovery/homepage fetch.
   - `fetch_player_session` GET `www.youtube.com` transfers ~915 KB
     uncompressed with a 20 s total timeout and no `Accept-Encoding`. At
     ~40–45 KB/s + TLS handshake it exceeds 20 s -> `Transient`; resolver
     retries homepage once after 150 ms, fails again (~40 s), then yt-dlp
     fallback may be attempted, user sees playback failure.
   - Fix: gzip/brotli feature + 45 s homepage budget + cancellation/timeout
     messaging; optionally progress indicator. `[V]` sizes/timeouts; `[P]` fix.
2. **Corporate proxy with internal CA:**
   - User sets `HTTPS_PROXY=http://proxy.corp:8080`, CA installed in system
     trust store (`/etc/ssl/certs` or `SSL_CERT_FILE`).
   - Vidi's webpki-only rustls does not trust it; every request fails
     `InvalidCertificate(UnknownIssuer)`, classified Transient; resolver
     retries 3 profiles / refreshes / proxy retries 3 per chunk; UI shows
     generic request error (or URL with API key in player path).
   - Fix: native roots feature + TLS classification + actionable message. `[V]`
     probe/source; `[P]` fix.
3. **Tor/VPN SOCKS5 environment:**
   - `ALL_PROXY=socks5://127.0.0.1:9050`; reqwest fails immediately with
     `unsupported scheme socks5`; resolver treats as Transient, homepage retry
     fails, fallback yt-dlp uses Python's socks support and may play, masking
     the direct-path failure; if yt-dlp unavailable, user sees generic error.
   - Fix: enable `socks` feature or startup diagnostics. `[V]` probe.
4. **Local proxy hijacked by `http_proxy` without NO_PROXY:**
   - Direct resolve succeeds; `StreamProxy` binds `127.0.0.1:<port>`; mpv with
     lowercase `http_proxy` sends localhost request to external proxy; proxy
     returns error/HTML; startup watcher sees `Failed to open`/format error and
     retries/falls back; possible local stream URL/range request leak to
     proxy (headers no cookies, but traffic/token path in URL goes to proxy
     since HTTP proxy receives full absolute URL including random token path;
     this leaks the local proxy token/path to the user's configured proxy
     server!). Fix: append loopback to `NO_PROXY`/`no_proxy` for child env;
     test. `[V]` mock/mpv; security implication `[P]`.
5. **CDN 429 with Retry-After during playback:**
   - First chunk gets 429 `Retry-After: 60`; `open_upstream` ignores header,
     retries at 100 ms/200 ms (3 requests), returns 502; mpv retries local
     request, multiplying. Midstream, 4 prefetched chunks each retry 3 times in
     <1 s; user sees stall/failure, CDN sees burst.
   - Fix: Retry-After + shared cooldown gate + typed error + no immediate URL
     refresh; `429` UI message with wait time. `[V]` code; `[P]` fix.
6. **Network switch / suspend-resume:**
   - Metadata client holds idle HTTP/1.1 connection; after Wi-Fi switch/VPN
     reconnect, next request uses blackholed socket and waits up to 20 s total
     timeout (no read timeout); retry may reuse another stale socket. Media
     chunks open new connections per chunk (currently) so recover, but retries
     at 100/200 ms fail during DHCP/route bring-up.
   - Fix: read timeout + pool idle timeout + fresh-connection retry with
     jittered backoff; surface offline/timeout. `[V]` pool/timeout source.
7. **`/player` responds 302/consent redirect:**
   - Reqwest auto-follows redirect; because POST is converted to GET on
     301/302/303 (verified) the `/player` request loses its JSON body and
     returns HTML/empty 200; `.json()` fails Transient; visitor/cookie cookies
     from redirect lost. Homepage similarly follows to consent page and fails
     ytcfg extraction.
   - Fix: manual redirect loop restricted to GET on appropriate 3xx for
     homepage (and never silently convert `/player` POST), collect per-hop
     Set-Cookie, handle consent. `[V]` mock; `[P]` fix.
8. **Server returns short 206 repeatedly:**
   - Upstream answers `Range: bytes=1000-…` with 206 that sends 1 byte then
     clean close; both streaming loops advance `pos` by 1, don't increment
     failures, and issue another request immediately; thousands of upstream
     requests with no backoff, unbounded until end of range.
   - Fix: count any short EOF as retry event with attempts/backoff cap and
     minimum-progress threshold. `[V]` code path; `[P]` fix.
9. **Expired signed URL mid-playback:**
   - 403/410 on chunk; current proxy returns typed-less Err/string, closes
     socket; chunk tasks duplicate failing requests; no refresh (doc 06).
   - Fix: typed `Expired` error, doc 06 single-flight refresh + generation swap,
     no retry/refresh storm, restart/refresh status to user. `[V]` proxy code;
     `[P]` design in doc 06 + typed seam.
10. **Concurrent download + playback after session TTL:**
    - Download task and watch action both see expired `SESSION_CACHE`; both
      call `fetch_player_session()` concurrently (lock released before await),
      issuing duplicate homepage GETs (915 KB each uncompressed). Cache result
      races last-writer-wins.
    - Fix: single-flight session refresh and larger TTL/jitter; reuse snapshot.
      `[V]` code; `[P]` fix.

---

## 7. Prioritized implementation plan and touchpoints

### Phase 0 — quick, low-risk correctness/safety [P]

| Item | Touchpoints | Notes/tests |
|---|---|---|
| Append loopback to `NO_PROXY`/`no_proxy` for child `mpv`/`ffmpeg` commands (preserve existing, both cases) | `player.rs:41-108,563-650,762-788`; `download.rs:88,123` | Unit test env merge; mock mpv/proxy env integration; verify `http_proxy` lower/upper and `all_proxy`. |
| Remove `Connection: close` on upstream media requests; change `proxy_http_client` to keepalive pool; add explicit `Accept-Encoding: identity` | `stream_proxy.rs:77-85,456-462` | Mock server count TCP accepts; test Range response still validated; test no headers leaked. |
| Add timeouts (connect/read/total) to Kick/Twitch/PeerTube and reuse static clients | `kick.rs:10-23`, `twitch.rs:10-21`, `peertube.rs:29-40` | Mock delayed server test; ensure existing tests pass. |
| Fix error redaction + source chain helper; use in resolver/proxy error strings and UI surfacing | `innertube.rs:686-691,770-774`; `events/actions.rs:140-215`; `stream_proxy.rs` contexts | Unit tests assert no `key=`, no signed URL, includes `UnknownIssuer`/`timed out`/status; snapshot messages. |
| Classify TLS/DNS/timeout/permanent errors; stop retrying TLS/DNS/4xx in `open_upstream`; add `Retry-After` extraction even if only numeric | `innertube.rs:52-93,648-710`; `stream_proxy.rs:406-483` | Mock TLS cert error/409/403/429; counters show 1 attempt for TLS/403, waits honored for 429. |
| Enable reqwest features `gzip`, `brotli` metadata; disable on media; optionally `socks`/native roots | `Cargo.toml:17` | Feature/gzip mock test; TLS `SSL_CERT_FILE` test; socks mock. |
| HEAD skip upstream; case-insensitive `bytes=`; `checked_sub` in `parse_range` | `stream_proxy.rs:298-317,612-640` | Unit tests + mock server request-count test. |

### Phase 1 — transport architecture [P]

1. Split clients into `youtube_api_client`, `direct_session_client`,
   `media_client`, `misc_client` with timeout/feature policy (§2.3); use shared
   media client or per-proxy client with pool; keep h2 for metadata only.
2. Add session cookie jar + bounded manual redirect loop (or scoped reqwest
   cookie jar) and single-flight session refresh with generation/slot;
   capture `/player` response `Set-Cookie` and `responseContext.visitorData`;
   preserve same-session tuple; optional stale grace. `[P]`
3. Add response size caps (`homepage` HTML, JSON) and bounded body reading;
   avoid unbounded `resp.text()`/`resp.json()` on malicious/bad middlebox.
4. Add per-request abort/cancellation and outer resolve budget; `while_buffering`
   cancel key/timeout; cancel stale UI fetch tasks with generation IDs.
5. Add explicit session/header consistency table implementation (§2.8), PREF
   cookie carried to player, `referer(false)` on client builders that don't
   need it; media redirect policy (https only/safe hosts).

### Phase 2 — CDN resilience and observability [P]

1. Typed `UpstreamError` with status/Retry-After/phase; `open_upstream` returns
   it; consumer sends typed result; map into local 502/503 (+Retry-After before
   headers) or close+debug after headers; integrate with doc 06 refresh boundary.
2. Shared `Cooldown` gate in `Sources`; full-jitter backoff; `Retry-After`
   parser (numeric + HTTP-date); per-chunk and per-stream attempt budgets;
   count short clean EOFs; reject non-identity `Content-Encoding`; tighten
   Content-Range/Content-Length/Content-Type consistency.
3. Ownership/cancellation: handler `JoinSet` for chunk tasks and upstream
   semaphore; abort on drop/seek; local 503 on connection limit; StreamProxy
   drop aborts all; tests for leaked socket/task cleanup.
4. Chunk/prefetch benchmark after keepalive (chunk 512 KiB/1 MiB/2 MiB;
   prefetch shared 2–6; RTT 10/40/100 ms; bandwidth 1/3/8 Mbps) and pick
   defensible defaults; keep first chunk 256 KiB.
5. Optional debug network log with redaction; counters/metrics internal
   (homepage count, retries, 429/403, bytes, TLS errors) renderable only in
   debug view/flag; never log secrets.

### Phase 3 — validation and cleanup [P]

- Run `cargo test` and add local mock tests in Rust (or Python harness) under
  `/tmp/opencode/network/`; no live YouTube tests in CI.
- Verify docs/README update for proxy env (`HTTPS_PROXY`/`ALL_PROXY`, loopback
  auto-bypass for child processes, restart required after env change), native
  root/SSL_CERT_FILE, SOCKS feature support, slower-network behavior.
- Review `git diff` source changes separately; this task only added this doc.

---

## 8. Test plan (all local, no YouTube requests)

Use `/tmp/opencode/network/` helpers (mock_server.py, mock_proxy.py,
https_server.py, probe) or port minimal cases into Rust `#[tokio::test]`
with `std::net::TcpListener`/`tokio::net::TcpListener`. Important: do not run
tests against live `www.youtube.com`/googlevideo; isolate env (`NO_PROXY`,
`proxy`) per test via subprocess or serial guard because `std::env::set_var`
is process-global.

### 8.1 Pure unit tests (no network)

- `parse_range`: None, `bytes=a-b`, `bytes=a-`, `bytes=-n`, `bytes=-0`,
  `bytes=100-`, `Bytes=0-1`, spaces, reverse, overflow, `total=0` (no panic),
  multi-range first-only behavior.
- `parse_content_range`: valid, `*/total`, total `*`, `end < start`, missing,
  whitespace.
- `redact_url` / `error_chain`: hide query/userinfo/API key/fragment; include
  source chain string; no secrets.
- Cookie parser: Set-Cookie attributes (Expires past/future, Max-Age 0/negative,
  empty value, quoted value, `Domain=.youtube.com` vs `youtube.com` vs
  `evil.com`, Path, Secure, duplicates last-wins, deletion removes entry, count
  and header size caps, multiple headers).
- NO_PROXY merge helper: preserve existing entries, add 127.0.0.1/localhost/::1,
  dedupe, handle empty/`*`; both env cases set.
- Retry-After parser: integer seconds, zero, huge cap, HTTP-date parser,
  invalid/missing; jitter bounds.
- Header construction tests: media request has UA, Range,
  `Accept-Encoding: identity`, no `Cookie`/`Referer`/`Connection: close`;
  metadata session requests have expected UA/version/PREF/Origin/visitor.

### 8.2 Mock server / client tests

- **Proxy env:** local HTTP target + proxy; test `HTTP_PROXY`/`http_proxy`
  precedence, `NO_PROXY` exceptions, `ALL_PROXY=socks5` error/feature behavior,
  `REQUEST_METHOD` CGI behavior, HTTPS target requires `HTTPS_PROXY`, malformed
  proxy URI. Test loopback child env by invoking `mpv` with fake args or a
  small helper binary that wraps libcurl; assert no request hits mock proxy.
- **TLS:** local self-signed HTTPS; webpki-only build fails; after enabling
  native roots, `SSL_CERT_FILE`/`SSL_CERT_DIR` succeeds; classifier returns
  `TlsCertificate` permanent (no retries). Expired/name-mismatch variants.
- **Compression:** mock returns gzip/brotli for JSON/HTML when enabled; assert
  decode works and `Accept-Encoding` present; media client test: assert no
  `Accept-Encoding` gzip and reject `Content-Encoding: gzip` on 206.
- **Timeouts/cancellation:** slow header/server trickle; assert total timeout
  fires for metadata; media chunk no total timeout but read timeout fires after
  no data for configured interval; slow trickle bounded by io timeout/cancel;
  cancellation token stops task promptly; Kick/Twitch/PeerTube clients time
  out instead of hanging.
- **Redirects:** POST /player 302/303 does not become GET (manual loop/error);
  307/308 preserves method/body; redirect to http rejected; cross-host cookie
  stripping; per-hop Set-Cookie collected; max hops error classified;
  Referer disabled/media signed query not leaked.
- **Session concurrency:** N=8 concurrent `resolve_direct_stream` with expired
  cache -> exactly 1 homepage request; refresh failure -> bounded behavior and
  no cache corruption; TTL jitter bounds; cookie rotation merges atomically;
  `/player` response Set-Cookie/visitorData captured before body consumed.
- **Media keepalive/limits:** local HTTP server counts accepted TCP connections
  and requests for N sequential chunk ranges; assert connection reuse; assert
  403/410 produce 1 attempt; 429 Retry-After honored by all concurrent chunk
  tasks via shared cooldown; 5xx retry count/backoff; TLS/DNS errors single
  attempt; upstream concurrency <= configured semaphore; local connection >32
  gets 503.
- **Range/body edges:** mock modes: ignore Range (200), short 206 with valid
  Content-Range, reversed Content-Range, wrong total, wrong Content-Length,
  clean truncation after N bytes, 1-byte trickle per request, mid-body reset,
  invalid Content-Encoding, 416 upstream, 0-byte file, suffix range, HEAD
  (assert 0 upstream requests when length known), multi-range, slow client
  disconnect/seek (assert prefetch task count/bytes stop), audio+video
  independent cancellation.
- **Error surfacing:** simulate each `NetErrorKind`; assert UI/error message is
  redacted, concise, includes cause class and host only; no URL query.
- **Cold-start slow link:** mock throttled homepage (e.g., 30 KB/s) with a
  gzipped response and timeout; assert success under proposed budget and
  failure message with timeout when exceeded; optional progress/cancel test.
- **Network switch simulation:** server closes idle connection silently (socket
  not FIN) after first response; assert next metadata request times out within
  configured read/total and retry opens new connection when server recovers;
  short pool idle timeout tested.

### 8.3 Manual/controlled smoke checks (not for this doc task)

Only after changes, with minimal requests and logs disabled/redacted: one
homepage+player probe and one 1 MiB range against a known public video to
confirm TLS roots/gzip/h2/keepalive behavior; record request/connection counts
only, never signed URLs/keys/cookies. Rate-limit and stop on 429/bot-check.

---

## 9. Open questions [?, verify before large changes]

1. Does googlevideo support HTTP/2 for Range media, and do parallel H2 streams
   outperform HTTP/1.1 keep-alive pool on high-latency links? (`§4.4`)
2. Does enabling `rustls-tls-native-roots` change trust behavior on this Artix
   machine (ca-certificates package / p11-kit) and honor `SSL_CERT_FILE`?
   (Crate source says yes; verify with local cert and packaged roots.)
3. Does YouTube/homepage send `Set-Cookie`/visitorData rotation on `/player`
   responses frequently in the current flow, and does adopting it reduce bot
   checks? (Measure with minimal controlled probes; docs 01/02 policy.)
4. What is the real frequency of consent-host redirects from this user's
   regions/network, and is `SOCS=CAI` sufficient? (`§3.2`; docs 02)
5. Do user proxy setups commonly use uppercase vs lowercase env, SOCKS, or
   PAC/system proxy? Determines whether to enable `socks`/`system-proxy`
   feature by default or only document.
6. Exact upstream behavior on CDN 302 redirects and `Retry-After` headers for
   googlevideo 429/503; test with local mock first, live only if necessary.
7. Is `while_buffering` key polling/cancellation feasible with current terminal
   mode/animation loop, or is an outer timeout + non-cancellable fetch the
   immediate pragmatic step? (`player.rs:360-415`)
8. Does ffmpeg honor proxy env for localhost URLs (likely no, but append
   `NO_PROXY` for child processes anyway)? `[?]`

---

## 10. Artifacts and reproduction

Directory `/tmp/opencode/network/` (temporary, not committed):

```
mock_server.py        HTTP mock target (127.0.0.1:18080/18081)
mock_proxy.py         forward proxy mock (127.0.0.1:18090/18091)
https_server.py       self-signed HTTPS target (127.0.0.1:18443)
cert.pem / key.pem    self-signed CA:FALSE cert with SAN 127.0.0.1/localhost
probe/Cargo.toml      reqwest 0.12 minimal features probe crate
probe/src/main.rs     probe binary: GET/POST, prints status/headers/error chain
probe/target/...      compiled probe
server.log            mock target request log (includes cookies only if sent by probe)
proxy.log             mock proxy request log
https.pid / mpv*.out  local test process artifacts
```

Key reproduction commands (all local, no external network):

```sh
# Build probe with same reqwest feature set as Vidi
cd /tmp/opencode/network/probe
CARGO_TARGET_DIR=/tmp/opencode/network/target cargo build --offline

# Start mocks (ports as above), then:
P=/tmp/opencode/network/target/debug/probe
$P http://127.0.0.1:18080/plain
$P http://127.0.0.1:18080/gzip
$P http://127.0.0.1:18080/redirect302 post
$P http://127.0.0.1:18080/redirect302cross post
env -u NO_PROXY -u no_proxy HTTP_PROXY=http://127.0.0.1:18090 $P http://127.0.0.1:18080/plain
env -u NO_PROXY -u no_proxy ALL_PROXY=socks5://127.0.0.1:18090 $P http://127.0.0.1:18080/plain
SSL_CERT_FILE=/tmp/opencode/network/cert.pem $P https://127.0.0.1:18443/plain

# mpv localhost proxy-env check (mock proxy on 18090)
env -u NO_PROXY -u no_proxy -u HTTP_PROXY http_proxy=http://127.0.0.1:18090 \
  mpv --no-config --ytdl=no --frames=0 --vo=null --ao=null \
  http://127.0.0.1:18080/plain
env -u NO_PROXY -u no_proxy -u HTTP_PROXY NO_PROXY=127.0.0.1 \
  http_proxy=http://127.0.0.1:18090 mpv --no-config --ytdl=no --frames=0 \
  --vo=null --ao=null http://127.0.0.1:18080/plain

# Feature evidence
cargo tree -e features -i reqwest --offline
```

No source files were modified; this document is the only deliverable.

---

## 11. Cross-references

- `01-clients-and-player.md`: homepage ytcfg, Set-Cookie observation, session
  TTL/cookie jar policy, client contexts/headers.
- `02-botcheck-and-auth.md`: error taxonomy, request budgeting, Retry-After
  policy, single-flight session recommendation, auth/PO-token scope.
- `05-proxy-and-mpv.md`: legacy proxy benchmark/edge tests (note some line
  numbers/behavior are stale relative to current working tree); mpv config
  interactions.
- `06-url-refresh-and-long-playback.md`: current proxy description, refresh
  coordinator/generation swap, format identity, integration seam (`§4.6` here).
- `09-remaining-parity-edge-cases.md`: proxy lifecycle/security, localhost auth,
  error UX, config/start-time gaps (note its `__Secure-YEC` forwarding note is
  stale: current code drops empty values).
- `07-subtitles-audio-quality-ui.md` / `08-downloads-all-and-sponsorblock.md`:
  subtitle fetches, auth/PO-token caveats, download and SponsorBlock HTTP use
  (some may benefit from the same client/timeout/redaction changes).
