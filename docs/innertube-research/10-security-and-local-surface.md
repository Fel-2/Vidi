# 10 — Local security, privacy, and untrusted-input robustness audit

Status: research + documentation only. No source, git state, or credentials were changed.
Verified against the working tree at the time of the audit (HEAD `e937a4b` plus the
existing uncommitted changes in `src/`); line numbers shift with edits, so function
names and code paths are the primary references.

This document deliberately complements, rather than repeats, docs 01–09:

- Docs 04/05/06/09 cover stream-proxy correctness, throughput, URL refresh, and
  some proxy/mpv lifecycle issues.
- Docs 01/02/09 cover InnerTube sessions/cookies/bot checks and mention local
  proxy visibility at a high level.
- Docs 03/04/07/08 cover feature parity, subtitles/audio/download UX, and some
  filename/sanitization proposals.

This audit focuses on **attack surface and robustness**: what an untrusted
remote metadata source, malicious local process, imported file, or malformed
network payload can actually make Vidi do. Findings are labeled:

- **[V]** verified in the current code and/or by a local synthetic test
- **[P]** concrete proposal / hardening step (not implemented)
- **[?]** unverified or depends on an external implementation detail

## 0. Executive summary

The largest issues are not about YouTube bot checks. They are ordinary
local-surface and untrusted-metadata failures:

| # | Finding | Severity | Status |
|---|---|---|---|
| 1 | **Terminal escape injection in the buffering/now-playing screens.** Untrusted video/stream titles are interpolated raw into strings passed to `execute!(Print(line))`, bypassing ratatui's control-character filtering. Titles come from YouTube/PeerTube/Twitch/Kick metadata. | High | **[V]** |
| 2 | **Thumbnail previews fetch arbitrary URLs, even when `ENABLE_PREVIEW=false`.** Thumbnail URLs are attacker-controlled for PeerTube/search results and can point at localhost/RFC1918. `resp.bytes()` is unbounded and `video.id` is used directly as a cache filename (path traversal / arbitrary `.png` write). | High / Medium | **[V]** |
| 3 | **Untrusted metadata URLs are passed as positional arguments to `mpv`, `yt-dlp`, and `xdg-open` with no scheme/host validation and no `--` terminator.** A federated PeerTube result can supply an arbitrary `url`; leading `-` URLs become options for `yt-dlp`/`mpv`; `file:`/other schemes reach `xdg-open`. | High / Medium | **[V]** |
| 4 | **mpv logs are world-readable (0644), contain full signed URLs, proxy tokens, and titles, and are not pruned because `main.rs` calls `prune_stale_mpv_files` on the preview-image directory instead of the cache directory.** A 39 MB stale log with thousands of URL references was found locally. | Medium-High | **[V]** |
| 5 | **Direct downloads write to the final path with `ffmpeg -y`, follow symlinks, have no temp/atomic rename, collide silently, and delete on error.** Verified that a pre-existing symlink target is overwritten. Filename sanitization preserves bidi/zero-width chars and has no length cap. | Medium | **[V]** |
| 6 | **StreamProxy localhost hardening gaps.** Loopback bind, exact token path, GET/HEAD-only, connection cap, 16 KiB request cap, and content-type sanitization are present and good. Gaps: non-crypto token PRNG, token exposed in argv/logs, no Host/Origin check, default upstream redirect policy (SSRF), no write/idle timeout (slow-reader DoS), integer overflow on hostile upstream length, detached tasks survive proxy drop. | Medium | **[V]** |
| 7 | **Persistence files are created 0644/dirs 0755 with non-atomic read-modify-write** (viewing history, search history, subscriptions, progress). No cookies/secrets are persisted (good), but privacy leakage and concurrent-instance corruption exist. | Medium-Low | **[V]** |
| 8 | **Process/mpv IPC and related surfaces.** mpv IPC socket is 0600 on this machine and can execute mpv commands (including `run`), but path is pid+nanos and in a 0755 cache dir; chapters metadata does not escape `FFMETADATA1`; startup log parser is string-based; `update::install_command` embeds the executable directory inside `sh -c '...'` without shell escaping. | Medium-Low | **[V]** |
| 9 | **Subscription import/parser accepts arbitrary URLs/names**, including newlines in names and non-YouTube/leading-dash URLs that later reach `yt-dlp` positional arguments. | Medium-Low | **[V]** |
| 10 | **Dependency/feature notes.** `reqwest` uses `rustls-tls` (good, no native-tls), but multiple clients use default redirect behavior; PeerTube/Kick/Twitch clients have no request timeout; image decoder default limit is 512 MiB allocation with no dimension limit; `image`/`reqwest` bodies are unbounded. | Low-Medium | **[V]** |

Verified positives worth keeping (regression tests should lock them in):

- `StreamProxy` binds only `127.0.0.1:0` and matches the exact `/<token>/video`
  and `/<token>/audio` paths; `/video/...` is not routed (`src/stream_proxy.rs:189-210, 271-285`).
  This corrects stale notes in docs 05/09 about path routing bugs and "no
  connection limit" — current code has `MAX_CONNECTIONS = 32` and a 5 s / 16 KiB
  request-head cap.
- Proxy accepts only `GET`/`HEAD`, strips `;` parameters and control chars from
  `Content-Type`, and sends fixed numeric headers otherwise.
- `ffmpeg`, `mpv`, `yt-dlp`, `streamlink`, and `xdg-open` are all spawned via
  direct `Command` argv (no shell) except the explicit update path
  (`sh -c` in `src/events/list.rs:879`).
- `sanitize_component` replaces `/`, `\`, NUL, `:`, `*`, `?`, `"`, `<`, `>`,
  `|`, and all Unicode control chars, and trims leading/trailing dots.
- InnerTube cookies/session live in memory only; no auth cookies are written
  to disk or passed to `mpv`/`ffmpeg`/`yt-dlp`.
- Thin PeerTube/YouTube metadata JSON is parsed with `serde_json`; no unsafe
  deserialization / eval / HTML rendering.
- mpv IPC socket created by mpv here is mode **0600** (tested locally).

---

## 1. Localhost StreamProxy (`src/stream_proxy.rs`)

### 1.1 What is verified

- **Bind/interface:** `TcpListener::bind("127.0.0.1:0")`
  (`src/stream_proxy.rs:191`). IPv4 loopback only; port ephemeral.
- **Token/path:** `random_token()` (`src/stream_proxy.rs:50-65`) seeds a
  xorshift64 state with `SystemTime::now().as_nanos() ^ (pid << 32)`, then emits
  24 chars from `[A-Za-z0-9]`. Paths are `/{token}/video` and
  `/{token}/audio` (`src/stream_proxy.rs:188-190`).
- **Path matching:** `path_only = path.split('?').next()` then exact equality
  against the two stored paths (`src/stream_proxy.rs:271-285`). There is no
  path canonicalization, traversal, or prefix matching. Query strings are
  ignored; trailing slash or extra segments get 404.
- **Methods:** anything except case-insensitive `GET`/`HEAD` gets 405
  (`src/stream_proxy.rs:267-270`). `HEAD` still opens the upstream request, writes
  headers (including `Content-Length`), then returns without body.
- **Request limits:** `read_request_head` has a 5 s timeout per read, 16 KiB cap,
  and requires `\r\n\r\n` (`src/stream_proxy.rs:233-254`). It does not parse a
  request body or Content-Length; that is fine for GET/HEAD but see DoS below.
- **Connection cap:** `Semaphore::new(32)` acquired with `try_acquire_owned`;
  excess accepted sockets are dropped immediately (`src/stream_proxy.rs:203, 216-231`).
  This differs from docs 05 §2.5/09 §4.5, which describe the older unlimited
  version.
- **Response header sanitization:** `sanitize_content_type` takes the part
  before `;`, keeps the first base type, removes all `char::is_control()`, and
  falls back to `application/octet-stream` (`src/stream_proxy.rs:67-75`). The
  response is built with numeric ranges only (`src/stream_proxy.rs:340-344`).
  CR/LF header injection through the upstream/local range is therefore
  prevented.
- **Range parser:** supports `bytes=a-b`, `bytes=a-`, `bytes=-n`, clamps end to
  `total-1`, rejects invalid/unsatisfiable with 416, single range only
  (`src/stream_proxy.rs:612-640`).
- **Upstream:** `proxy_http_client()` uses `http1_only`, no idle pool,
  10 s connect timeout, 30 s read timeout (`src/stream_proxy.rs:77-85`). It
  follows reqwest's default redirect policy (not explicitly disabled), sends
  `Range` and `User-Agent`, and retries 3 times on errors/retryable statuses
  (`src/stream_proxy.rs:448-483`).
- **Upstream response validation:** checks `Content-Range` start/end/total and
  refuses a `200` to a non-zero start (`src/stream_proxy.rs:413-446`).
- **Lifecycle:** `Drop` aborts only the listener task (`src/stream_proxy.rs:23-27`).
  Existing connection handlers, prefetch tasks, and sockets are detached.

### 1.2 Findings and failure scenarios

#### F1.1 Token is weak, non-secret, and leaks into process args/logs [V]

**Scenario:** Any local process (and on a default Linux `/proc`, another local
user with access to `/proc/<pid>/cmdline`) can read mpv's argv while playback
is active. The proxy URL `http://127.0.0.1:<port>/<token>/video` appears
verbatim in mpv's command line. mpv also logs its full command line into the
`--log-file` path, so the token and title are written to a persistent 0644 log
file (see F4/§3). `probe_source` errors/ffmpeg stderr tails may also echo the
local URL into the TUI.

The token itself is only 64 bits of xorshift state expanded over 24 chars; it
is not cryptographically random. This does not make remote brute force
practical over TCP, but it does mean "unguessable token" is not a real security
boundary against local users or a leaked argv/log.

**Impact:** Local user/process can consume the signed video stream, infer what
is being watched from URLs/argv, or hold connections. Cross-user risk depends
on `/proc` mount options and home/cache directory permissions; same-user local
processes always win anyway.

**Fix [P]:**
- Use `getrandom`/OS-backed `OsRng` (or `/dev/urandom`) for at least 256 bits of
  URL-safe token; do not use time/pid xorshift.
- Prefer a Unix-domain socket or inherited pipe for mpv if feasible; if TCP is
  kept, accept that the token is a capability visible to same-user processes,
  and avoid logging command lines containing the token.
- Scrub/avoid printing proxy URLs in user-visible error strings and logs.

#### F1.2 No Host/Origin validation; browser/DNS-rebinding exposure [V]

**Scenario:** A malicious web page can issue a no-CORS GET to
`http://127.0.0.1:<port>/<token>/video` if it learns/guesses the token (or if a
stream URL is leaked via screen sharing/history). Vidi does not check `Host`
or `Origin`; the proxy responds with media. Cross-origin reads are blocked by
the browser because there are no CORS headers, so it is normally a bandwidth
/ traffic side effect, not direct response theft. DNS rebinding is prevented
only by the token being unknown to the page; checking `Host` is cheap defense
in depth.

**Fix [P]:**
- Reject requests whose `Host` is not exactly `127.0.0.1:<port>` (or an
  explicitly allowed `localhost:<port>`), and reject any request with an
  `Origin` header or non-loopback peer address.
- Consider requiring a per-start random header/cookie or single-use nonce if
  mpv supports it; otherwise document that loopback + token is not a
  cross-origin boundary.
- Add `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`.

#### F1.3 Upstream URL validation / redirect SSRF [V]

**Scenario:** `StreamProxy::start` trusts `DirectStream.video_url` /
`audio_url` from InnerTube JSON without validating scheme or host. These URLs
are normally `https://*.googlevideo.com/...`, but a compromised/malformed
response, a future extractor, or a test/mock path could supply
`http://127.0.0.1:<port>/...` or an internal host. `reqwest`'s default client
policy follows up to 10 redirects, so an upstream redirect can also bounce a
request to a local or private address while carrying the `Range` and
`User-Agent` headers. There is no block on private/loopback/link-local IPs,
no HTTPS requirement, and no separate redirect policy.

The same general problem is much more practically reachable through preview
thumbnails and PeerTube URLs (see §5/§2); the proxy is a second SSRF sink.

**Fix [P]:**
- Parse upstream URLs with `url::Url`; require `https` (or `http` only for
  explicit local tests) and reject non-standard schemes and embedded
  credentials.
- Restrict upstream hosts to expected media/CDN suffixes where feasible, or
  at least ensure resolved destination is not loopback/private/link-local
  unless an explicit test/debug switch is set.
- Configure a custom redirect policy that re-validates each hop (or disable
  redirects and handle only known-safe redirects); do not forward sensitive
  headers across hosts.

#### F1.4 Slow-reader / connection-exhaustion / detached-task DoS [V]

**Scenario:** 32 connections are allowed. Each accepted connection can be a
slowloris-style reader after headers: there is no write timeout, and
`stream_response_to_socket` / chunk streams block on `socket.write_all` and
keep prefetch tasks/upstream connections alive. A local process (or a local
web page if it has the token) can open 32 connections and stall them,
preventing mpv from receiving the stream. Disconnecting one client stops that
handler eventually via write error, but prefetch tasks can linger in
connect/read timeouts. `StreamProxy::drop` only aborts the listener; already
accepted connections and prefetch tasks survive until their own socket/read
timeouts.

`stream_chunk_to_channel` buffers up to `CHANNEL_CAPACITY = 64` chunks per
prefetch task per connection; `PREFETCH = 4`; each queued item is a
`Vec<u8>` whose size is whatever reqwest yields (not capped to 1 MiB). With 32
slow connections this is a memory/bandwidth amplification surface.

**Fix [P]:**
- Add a write timeout (and total connection deadline / idle timeout) to all
  `write_all` calls and chunk senders.
- Cap per-connection and global buffered bytes; coalesce chunks to bounded
  size before queueing; consider lowering prefetch for stalled clients.
- Hold a cancellation token/`JoinSet` per `StreamProxy` and abort all handler +
  prefetch tasks on `Drop`; close active sockets on drop.
- Limit accepted sockets per source and close with 503 instead of silently
  dropping; add tests with slow mock clients.

#### F1.5 Integer overflow / hostile upstream length [V]

**Scenario:** `source.total` can come from upstream `Content-Length` or
`Content-Range` during probe, or from InnerTube `contentLength` metadata
(`src/stream_proxy.rs:94-159`). In `handle_connection`, after parsing Range,
`let first_end = (start + FIRST_CHUNK_SIZE - 1).min(end);` and
`let length = end - start + 1;` use unchecked arithmetic
(`src/stream_proxy.rs:318-326`). If a malicious/odd upstream reports
`total = u64::MAX`, a client request like `Range: bytes=18446744073709551614-`
makes `start` near `u64::MAX`; `start + 262143` overflows (panic in debug,
wrap in release), and `end - start + 1` can wrap. `parse_content_range` also
does not reject `end < start` or implausible totals. `source.total == 0` is
handled before range parsing.

**Fix [P]:**
- Use `checked_add`/`checked_sub`/`saturating_*` everywhere; recover as 416
  or 502 rather than panicking/wrapping.
- Reject `total == 0` probe with an error instead of serving a zero-length
  successful response; validate `start <= end < total` in
  `parse_content_range` and cap absurd lengths (e.g. reject > available disk
  or known sane bound if appropriate).
- Add unit tests for `total = u64::MAX`, `start = u64::MAX - 1`, malformed
  `Content-Range: bytes 10-5/100`, and `bytes */total`.

#### F1.6 Request parsing details [V]

- Request line is split on whitespace; extra tokens are ignored, and
  HTTP version is not validated. Header names are trimmed and matched
  case-insensitively only for `Range`.
- `String::from_utf8_lossy` is used on the entire head; non-UTF-8 paths become
  replacement chars and cannot match the token path (safe fail-closed).
- Header injection from the client is not possible (only `Range` is read), and
  response headers cannot contain CR/LF thanks to sanitization. Still, reject
  malformed request lines/oversized headers explicitly with 400 rather than
  relying on timeout/404.
- Request head reading appends bytes until `\r\n\r\n`; a client that sends
  headers plus a body/pipelined bytes has those bytes ignored and the socket
  closed after response. Fine for GET/HEAD.

#### F1.7 Logging/error leakage [V]

`open_upstream` errors include reqwest error context and are turned into a
generic 502 for the client; `stream_chunk_to_channel` sends error strings over
the channel but the receiver drops them (`Err(_) => return Ok(())`). No server
log line is emitted from the proxy itself, which is good. However, the URL
appears in mpv argv/logs and may appear in ffmpeg stderr tails returned by
`download.rs` (e.g. input URL) or in mpv logs. Ensure no new
`eprintln!/tracing` logs add `source.url`, query strings, or token paths.

### 1.8 StreamProxy tests to add [P]

Using local synthetic servers under `/tmp/opencode/security` (no YouTube
requests):

1. Bind check: listener only accepts on `127.0.0.1`; verify non-loopback
   Host/Origin behavior after hardening.
2. Token/path: exact matches for `/token/video`, `/token/audio`; 404 for
   `/video`, `/token/video/extra`, `/token/../video`, trailing slash, query
   allowed; method matrix GET/HEAD/POST/PUT/OPTIONS -> 405 for others.
3. Header injection: mock upstream returns `Content-Type` with `\r\n`,
   control chars, and parameters; assert response has single sanitized header
   and no injected line. Also ensure numeric headers cannot be influenced.
4. Range edge cases: suffix, open-ended, end clamp, multiple ranges, invalid
   syntax, unsatisfiable, total=0, total=u64::MAX; assert no panic/overflow.
5. Upstream SSRF/redirect: mock upstream returns 302 to a second local server;
   assert policy rejects non-loopback/private or follow policy is explicit.
6. Slow client: connect, send valid GET, never read; assert handler times out
   and proxy remains usable; fill `MAX_CONNECTIONS` and confirm eviction/503.
7. Drop/cancellation: connect and read slowly, drop `StreamProxy`, assert
   handler and upstream connections stop promptly.
8. HEAD behavior: verify headers, no body, and that upstream request count is
   bounded.

---

## 2. Download and file safety (`src/download.rs`, `src/player.rs`, `src/events/actions.rs`)

### 2.1 Verified behavior

- Direct download resolves a YouTube id via `video_id_from_arg` (11-char
  validation), starts a loopback `StreamProxy`, then runs `ffmpeg` directly
  (`Command::new("ffmpeg")`, no shell) with argv:
  - audio: `-nostdin -y -hide_banner -loglevel error -i <proxy audio/video>
    -vn -c:a libmp3lame -b:a 192k -metadata title=<raw title> <path>`
  - video: `-nostdin -y -hide_banner -loglevel error -i <proxy video>
    [-i <proxy audio> -map ...|-map 0:v:0 -map 0:a:0?] -c copy <path>`
- Output layout: `<download_dir>/{videos,audio}/individual/<channel>/<title>.<ext>`;
  `sanitize_component` filters `/ \ \0 : * ? " < > |` and all `char::is_control`,
  trims whitespace and leading/trailing `.`; fallback `Unknown Channel`/video id.
- `output_extension` chooses only `mp4`, `webm`, or `mkv` from content-type
  substrings.
- `run_ytdlp_download`/yt-dlp path passes URL and flags via direct argv, no
  shell. `ytdlp_download_args` uses `--output <dir>/videos/individual/%(channel)s/%(title)s.%(ext)s`;
  yt-dlp performs its own filename sanitization.
- **Local verification** (`/tmp/opencode/security`):
  - Replicated `sanitize_component` in a standalone Rust snippet:
    `../escape` -> `_escape`; `..`/`.` -> fallback; `a/b` -> `a_b`;
    `title\x1b[31mred` -> `title_[31mred` (ESC replaced, rest harmless);
    `line\nbreak` -> `line_break`; `C1\u0085x` -> `C1_x`;
    **`rtl\u202etxt.exe` preserved U+202E**, **`zero\u200bwidth` preserved
    U+200B**, and a 300-byte `a` title stayed 300 bytes (no cap).
  - ffmpeg symlink test: creating `out.mp4 -> target.txt` with
    `ffmpeg -y -i tiny.mp4 -c copy out.mp4` **overwrote `target.txt` through
    the symlink** (`link still symlink True`, target became an MP4).

### 2.2 Findings and failure scenarios

#### F2.1 `-y` final-path write, symlink following, no atomic/temp file [V]

**Scenario:** A download writes directly to the final path with `-y`. If a
symlink already exists at `<dir>/<title>.<ext>` (created by a local process,
sync tool, or malicious shared download directory), ffmpeg follows it and
overwrites the target as the user. If ffmpeg fails after creating/truncating
the output, `download()` runs `remove_file(&path)` (`src/download.rs:108,142`),
which can delete a pre-existing file or leave a partial file on SIGKILL/crash.
There is no `.part` temp file nor atomic `rename`, and no file permission
hardening beyond umask (usually 0644 in a 0755 directory).

**Failure scenario:** user has an existing `Title.mp4`; a new download of the
same sanitized channel/title silently truncates it, then if ffmpeg fails,
the code removes it. Another process watching the download directory sees a
partially written file (or symlink target) change.

**Fixes [P]:**
- Create temp output in the destination directory with `O_EXCL`/`O_NOFOLLOW`
  and mode 0600 (or create a private temp subdir), pass that path to ffmpeg,
  `fsync`/close, then atomically `rename` to final; never follow a pre-existing
  final symlink (check with `symlink_metadata` and refuse).
- Remove only the temp path on failure, never the final path or an existing
  file.
- Add collision policy: default skip or suffix `" [video_id]"`; optional
  explicit overwrite only after checking regular file (not symlink). Serialize
  concurrent downloads to the same path or reserve names before spawning.
- Create download directories with 0700/0755 as appropriate; ensure final
  file mode is not more permissive than 0644 (or preserve user umask as
  documented).

#### F2.2 Filename component weaknesses: bidi, zero-width, length, collisions [V]

- Control chars are replaced, so terminal escape/newline in filenames is
  handled. However Unicode format controls (bidi overrides U+202E, isolates,
  zero-width U+200B) survive and can visually spoof extensions (e.g.
  `video\u202fmp4.exe` style tricks) on GUI file managers.
- No byte-length truncation: Linux `NAME_MAX=255`; a 300-byte title (plus
  `.mp4`) causes ffmpeg to fail with path-too-long, and channel/title can be
  arbitrarily long from metadata.
- Two videos/channels that sanitize to the same name silently overwrite (with
  `-y`), and batch `Download All` uses yt-dlp, which also has its own
  collision behavior. `Download All` filename templates include untrusted
  `%(channel)s/%(title)s` and can collide or create surprising names; yt-dlp
  sanitizes separators itself, but no collision suffix is enforced.
- `.`-only / `..`-only fallback is good; Windows reserved names (`CON`, `NUL`,
  trailing dot/space) are not handled (low risk on Linux, relevant for synced
  folders).
- Metadata values (`-metadata title=<raw video.title>`) are passed as a single
  argv value after `-metadata`, so no shell/option injection, but raw
  control/newline/bidi stay inside media metadata and may be displayed by
  other players.

**Fixes [P]:**
- Extend sanitizer: replace/remove Unicode `Cf` format chars (or at least bidi
  controls/zero-width), normalize Unicode, collapse repeated separators,
  enforce byte caps (e.g. title 180 bytes, channel 100 bytes, UTF-8 boundary
  aware, truncate before extension), handle reserved names/portability.
- Precompute collision-free paths with video id suffix; skip existing unless
  explicit overwrite config.
- Sanitize metadata strings for control/bidi characters before passing to
  ffmpeg/yt-dlp.

#### F2.3 Positional-URL option injection in yt-dlp/mpv/xdg-open [V]

**Scenario:** `youtube::run_yt_dlp(url, ...)` builds argv as
`yt-dlp <url> -J --flat-playlist ...` (`src/youtube.rs:10-30`).
`player::ytdlp_download_args` and `_audio_args` put `<url>` as the second
argument (`yt-dlp <url> --output ...`, `src/player.rs:1042-1088`).
`resolve_stream_url` puts `<url>` last but after `-f <selector> -g` with no
`--` (`src/player.rs:891-899`). `mpv_watch_args` puts `<url>` immediately
after `"mpv"` (`src/player.rs:861-871`). `open_url_in_browser` passes
`url` directly to `xdg-open` (`src/events/mod.rs:550-560`).

If any URL comes from untrusted metadata/imported file and begins with `-`,
the subprocess parser may treat it as an option rather than a URL. The
practical source is PeerTube: `src/peertube.rs:139-143` accepts
`v.get("url")` verbatim (non-empty string, no scheme/host validation); search
results from SepiaSearch/default federation can carry attacker-controlled
origin URLs. `video.url` is then used by Watch/Download/Open in Browser, and
even YouTube download URLs are passed to yt-dlp without `--`. Imported
NewPipe/OPML CSV subscriptions (`src/subs_import.rs`) can also contain
arbitrary URLs; subscription fetching later passes them to yt-dlp.

**Impact:** option injection into yt-dlp/mpv/xdg-open. Examples: yt-dlp options
that read local files (`--cookies`, `--config-locations`), write paths, or run
post-processing commands (`--exec`), depending on the subcommand/flags; mpv
options can load scripts/config files or alter playback; `xdg-open` may open
arbitrary local files or schemes (`file:///etc/passwd`) or interpret a
leading-dash argument as an option. Even without option injection, arbitrary
URLs mean Vidi will fetch attacker-chosen HTTP(S) targets (SSRF/local file
read via yt-dlp/mpv) when the user presses watch/download/open-browser.

**Fixes [P]:**
- Add a shared `validate_media_url`/`safe_url` helper: require `http`/`https`
  (allow `http` only for explicitly configured local PeerTube instance),
  reject userinfo, restrict hosts for YouTube/PeerTube contexts or at least
  require scheme and disallow leading `-`; normalize with `url::Url`.
- Pass `--` before positional URLs to `yt-dlp`, `mpv`, and `xdg-open`
  (verify each binary's support; argparse and mpv support `--`; `xdg-open`
  should reject leading-dash/unknown schemes before spawn).
- Validate PeerTube `url`, `channel.url`, `thumbnailPath`, `avatar` fields
  against the instance host or absolute http(s) policy before storing/using
  them. Do not allow `javascript:`, `file:`, `data:`, etc.
- For `is_youtube_url`, replace substring `contains("youtube.com")` with
  parsed-host allowlist (`youtube.com`, `*.youtube.com`, `youtu.be`,
  `youtube-nocookie.com`) so attacker URLs cannot select YouTube extractor
  args/SponsorBlock behavior (`src/player.rs:1008-1011`).

#### F2.4 `download_dir` / config path edge cases [V]

- `DOWNLOAD_DIRECTORY` accepts relative paths and `~` expansion only
  (`src/config.rs:370-373, 567-574`). A relative path starting with `-` yields
  output args beginning with `-`; ffmpeg output path is positional with no
  `--` and could be parsed as an option. This requires a hostile/odd user
  config, not remote input, but validate/canonicalize to an absolute path and
  add `--` before ffmpeg outputs (or use `file:`? no, keep absolute path).
- `create_dir_all` follows symlinks in configured download dir/channel path;
  symlinks in a shared download tree are a normal filesystem risk; temp+rename
  and `O_NOFOLLOW` on final path mitigate.
- `ffmpeg`/`yt-dlp` inherit the full environment. No shell is involved, so no
  command injection via env; but credentials/API tokens in parent environment
  are inherited by subprocesses (expected for CLI tools; document/consider
  stripping in future).

#### F2.5 Batch direct downloads / yt-dlp stderr [V]

- `Download All` currently only uses yt-dlp (`src/events/actions.rs`), not the
  direct stream proxy; yt-dlp `--output` template and URL share the positional
  argument concern above. Error handling suppresses stderr via
  `run_background` (`src/player.rs:777-789`), hiding useful failure context
  (docs 08).
- A single download's direct failure is surfaced as `direct_error` appended to
  yt-dlp error; error text may include local paths/URLs but not persistent
  logs.

### 2.6 Download tests to add [P]

1. Unit tests for sanitizer on `/`, `\`, NUL, controls, `..`, `.`, Unicode
   bidi/zero-width, long UTF-8 boundary, collisions, reserved names.
2. Temp+rename tests: pre-existing regular file/symlink at target; failure
   leaves pre-existing file untouched; no partial final file; mode checks.
3. Mock `ffmpeg`/`yt-dlp` binaries in `/tmp/opencode/security/bin` that log
   argv and exit; assert URLs are passed after `--`, no leading-dash option
   interpretation, no shell metachar expansion, output path absolute.
4. Synthetic metadata tests (PeerTube-like JSON) for `video.url`/thumbnail
   validation and filename sanitization.
5. Permission tests under controlled umask (022/077) for created dirs/files.

---

## 3. Process / mpv IPC / terminal output (`src/player.rs`, `src/progress.rs`, `src/events/actions.rs`)

### 3.1 Terminal escape injection — HIGH [V]

`run_now_playing` and `while_buffering` render the now-playing/loading panel by
building raw strings (`now_playing_lines`) and passing them directly to

```rust
execute!(stdout(), MoveTo(0, i as u16), Clear(ClearType::CurrentLine), Print(line))
```

(`src/player.rs:360-405` and `~461-535`). `now_playing_lines` inserts
`crate::app::truncate(title, content_w)` into a plain string (`src/player.rs:240-242`)
and only appends its own SGR color codes. `truncate` preserves all control
characters (`src/app.rs:620-628`).

Unlike ratatui's `Buffer::set_stringn` — which explicitly filters graphemes
containing `char::is_control()` and zero-width symbols (verified in ratatui
0.29 source) — this path bypasses ratatui entirely. A title containing
`ESC ] 52 ; c ; ... BEL` (OSC 52 clipboard write), `ESC ] 0 ; ...` (title
change), cursor movement, or other terminal control sequences is emitted raw
while buffering/playing. Titles come from YouTube InnerTube JSON, PeerTube,
Twitch GQL/streamlink, Kick API, and search results; JSON `\u001b` escapes
decode to real ESC bytes. `truncate` operates on `chars`, not bytes, so it
does not strip them.

**Impact:** arbitrary terminal control-sequence injection from untrusted video
metadata. Depending on terminal/emulator, this can modify clipboard, spoof
screen content, change terminal title/colors, or trigger terminal-specific
features; on some setups escape sequences can affect other terminal state.

**Fix [P]:**
- Create a single `sanitize_terminal_text` helper used by both the animated
  player renderer and any raw `Print`/stderr output: strip/replace `C0`
  (`U+0000..001F`), `DEL`, `C1` (`U+0080..009F`), and optionally Unicode
  `Cf` bidi/format chars; preserve newlines only where explicitly intended.
  Never pass raw title/error strings to `Print`/`write!` outside ratatui's
  controlled buffer.
- Add a regression test that feeds `"\x1b]52;c;AAAA\x07"` and other escape
  sequences through `now_playing_lines` / a sanitizer and asserts output has
  no ESC/BEL bytes.
- Check all other raw terminal writes: `while_buffering`, `run_now_playing`,
  splash/anim if using raw strings, and `eprintln!` on startup/errors.

### 3.2 mpv logs leak URLs/tokens/titles; wrong prune directory [V]

`player::log_path()` creates `~/.cache/vidi/mpv-<pid>-<nanos>.log`; `attempt_watch`
and `attempt_watch_direct` pass `--log-file=<path>` to mpv (`src/events/actions.rs:12-31, 85-123`),
then read/remove the log after playback. On normal exit it is removed, but:

- Local test: mpv log file was created with mode **0644** under umask 022
  (`/tmp/opencode/security/mpv-log-test.log`), and its first lines included
  `Command line options: ... '<full URL including token>' ...` and the title.
- The real cache on this machine contains a **39,402,941-byte stale
  `mpv-*.log` (mode 0644)** with 24,806 `googlevideo` references and full
  signed URLs from a past session.
- `main.rs` spawns the cleanup task with:
  ```rust
  let dir = config::youtube_preview_cache_dir();
  preview::prune_thumbnail_cache(&dir);
  player::prune_stale_mpv_files(&dir);
  ```
  (`src/main.rs:105-112`). `prune_stale_mpv_files` is passed the preview
  images directory, not `config::youtube_cache_dir()`, so mpv logs/sockets in
  the cache directory are never pruned. Stale logs accumulate indefinitely
  (disk-space DoS) and retain playback history/signed media URLs. Current
  cache directory itself is 0755; parent `~/.cache` is 0700 on this machine,
  but files remain readable by any process/user that can traverse the parent
  and are copied into backups/sync.
- `--chapters` files use `log.with_extension("chapters")` and are removed
  after playback in `attempt_watch_direct`; on crash they remain and are not
  pruned (prune only matches `.log`/`.sock`). They contain SponsorBlock
  chapter titles.
- mpv logs also contain the user's watched title, which is privacy-sensitive
  even without signed URLs.

**Fixes [P]:**
- Fix cleanup call to pass `config::youtube_cache_dir()` (and consider pruning
  both cache and preview dirs if legacy files exist).
- Pre-create log/temp files with 0600 (or run mpv with a private temp/cache
  subdir mode 0700); ensure `~/.cache/vidi` and `~/.config/vidi` are 0700.
- Avoid putting full URLs/tokens in logs where possible: mpv logs its command
  line, so consider `--msg-level`/`--log-file` redaction impossible on mpv
  side; instead keep log in a 0600 temp file and delete on all exits/signals,
  and/or avoid long-lived stale files via startup sweep.
- Add `.chapters` to stale-file pruning and cleanup on error/cancel paths.
- Add tests for prune path and mode.

### 3.3 mpv IPC socket and commands [V]

- `socket_path()` uses pid + `subsec_nanos()` in `~/.cache/vidi`
  (`src/progress.rs:82-88`); `--input-ipc-server=` is added in
  `ensure_mpv_ipc_arg` or explicitly in actions. Local test launched mpv with
  `--input-ipc-server=/tmp/...sock` under umask 022: socket mode was **0600**,
  owned by user (good). Directory is 0755/0700 parent depending on env.
- Local test sent JSON `{"command":["run","/usr/bin/sh","-c","echo ..."]}` to
  the socket and confirmed mpv executed the shell command (`ipc-run-marker`
  created). This is expected mpv IPC power: anyone able to connect can control
  mpv and run commands. 0600 plus home/cache permissions are the protection.
- `socket_path` uses time nanos; repeated calls in same nanosecond/pid could
  collide; existing test asserts uniqueness (`src/progress.rs:284-287`) but is
  theoretically flaky. `progress::spawn_ipc_session` removes the socket path
  when connection fails/ends (`src/progress.rs:158-161, 226`), including a
  path it may not have created if collision/race occurs; use `tempfile`/
  `O_EXCL` or unique random name and only unlink if we created it.
- `ensure_mpv_ipc_arg` only recognizes `--input-ipc-server=<path>` (not
  `--input-ipc-server <path>` form); if user mpv config/args contains separated
  form, vidi may add a second socket. Low risk.
- IPC parsing uses `serde_json`, ignores unknown events/request ids, and only
  sends fixed commands (`run_now_playing`/`playback_command`); titles cannot
  inject IPC commands because titles are never sent as commands. `mpris-title`
  is in mpv CLI option, not IPC; still metachar concerns below.

### 3.4 mpv argument/title/chapter concerns [V]

- `--force-media-title={title}` and
  `--script-opts-append=mpris-title={title}` (`src/player.rs:861-886`) are
  single argv values, so no shell injection. `mpv_watch_args` places the URL
  before options; see F2.3 for leading-dash URL option injection. Add `--`
  before the URL and validate URL scheme/host.
- Titles containing `,` can affect `--script-opts-append` parsing
  (`mpris-title=foo,bar=baz`); not code execution but can corrupt script
  options. Escape/encode or avoid script-opts append for untrusted titles.
- `mpv_direct_watch_args` for passthrough passes `stream.video_url` directly
  after options with no validation; same SSRF/option concerns.
- SponsorBlock chapters (`src/sponsorblock.rs:140-155`): `title=` writes
  description/category into `;FFMETADATA1` chapter file. `parse_segments`
  replaces `\r`/`\n` only in `description`, not `category`, and neither
  escapes `FFMETADATA1` special characters (`\`, `=`, `;`, `#`). A hostile
  SponsorBlock response (or a category containing newline via `description`
  empty path) can inject extra metadata/chapter lines; `title` length is
  unbounded. Fix: escape/backslash, collapse newlines in all fields, limit
  length, validate category allowlist; write file with 0600.
- `watch_startup_log` reads mpv log lines up to 16 KiB and string-matches
  `][cplayer]`/`][e][stream]`; URLs/titles are not executed, and parsing is
  bounded. Error summary is displayed via ratatui (filtered) or raw animated
  screen (see F3.1 for title; error summary uses `run_now_playing`? verify
  error summary is statusbar via ratatui, safe). Still truncate/control-strip
  any string put in raw terminal paths.

---

## 4. Config, persistence, privacy (`src/config.rs`, `src/youtube.rs`, `src/progress.rs`, `src/main.rs`, `src/update.rs`)

### 4.1 Verified permissions and formats [V]

On this machine:

```
755 ~/.config/vidi
644 ~/.config/vidi/{vidi.conf,twitch.conf,recent.json,subscriptions,twitch_subs,saved_videos.json,...}
755 ~/.cache/vidi (parent ~/.cache is 700)
644 ~/.cache/vidi/{search_history.txt,watch_progress.json,feed_cache.json,subs_live_cache.json,channel_names.json,channel_avatars.json,browse_ids.json,...}
```

All writes use `std::fs::write`/`OpenOptions::append`/`create_dir_all`
without explicit modes or atomic temp+rename. `progress::save_progress`,
`youtube::save_recent/saved/custom_playlists/search_history/subscriptions`,
`innertube` caches, `preview` caches, `peertube`/`kick` caches all exhibit
read-modify-write races between multiple Vidi instances and can leave
truncated/partial JSON on crash (loaded as default/empty).

- No cookies, session tokens, or OAuth secrets are persisted; InnerTube
  session/cookies are in memory only (`src/innertube.rs`). `yt-dlp` is not
  given browser cookies.
- `recent.json`, `saved_videos.json`, `watch_progress.json`, `search_history.txt`,
  subscriptions, and mpv logs reveal viewing/search history and are all 0644.
  On a single-user home with 0700 parent this is mostly local privacy, but it
  is inappropriate for backups/containers/shared homes and should be 0600/0700.
- `write_default_youtube_config` embeds `EDITOR` env value unescaped into
  `EDITOR: {}\n` (`src/config.rs:584-633`); an `EDITOR` containing newline can
  inject extra config lines on first creation (self-inflicted env, low risk),
  and `twitch.conf`/`kick.conf` write quoted values without escaping quotes.
  Similar `save_peertube_instance` writes user-provided instance text.
- `load_config` silently falls back to defaults if config read fails
  (`unwrap_or_default`); malformed JSON/YAML-like config lines are ignored
  (no code execution). Config values (`PLAYER`, `YTDLP_CLIENT`,
  `SPONSORBLOCK`, `DOWNLOAD_DIRECTORY`) are user-controlled; they feed argv
  values, not shell strings. `YTDLP_CLIENT` value is embedded in
  `--extractor-args youtube:player_client=<value>` as one argv; safe from
  shell but a user can choose options/values; keep as trusted config.
- `open_url_in_browser` / `xdg-open` receives `url` from metadata without
  scheme validation; `update::install_command` uses
  `sh -c "curl ... | PREFIX='<exe_dir>' sh"` (`src/update.rs:52-62`) with
  unescaped `dir.display()`; a path containing `'` or shell metacharacters
  breaks out of the single-quoted string (local install path spoof). The
  update script is fetched over HTTPS without signature/checksum verification
  (supply-chain assumption; document or verify hash/signature if distribution
  model allows).
- `check_updates` default true contacts GitHub API once per 24h (`src/update.rs`),
  sending a custom `vidi/<version>` UA; minor privacy/network egress. No
  update-check URL from user input.

**Fixes [P]:**
- Create config/cache directories with 0700 and sensitive files with 0600
  (e.g., `OpenOptionsExt::mode(0o600)` or chmod after creation, careful with
  umask); ensure temp files use `tempfile::NamedTempFile` in same dir,
  `fsync`, atomic rename.
- Add advisory file locking or single-instance detection for shared state;
  at minimum write atomically and tolerate corrupt/partial files gracefully.
- Escape config values when serializing; `shell_escape` or pass argv directly
  for update instead of interpolating into `sh -c` (e.g. spawn `curl` and
  `sh` pipeline in Rust, or shell-quote with a tested function; still validate
  exe dir).
- Validate URLs before `xdg-open`; restrict to http/https and use `--`.
- Consider opt-in update checks or clearly document GitHub contact.

---

## 5. Other untrusted input / network surfaces

### 5.1 Previews: unconditional fetch, SSRF, unbounded body, cache path traversal [V]

`preview::trigger_preview_for_selected` is called on list open/selection
changes (`src/events/list.rs`, `src/events/mod.rs`) and **does not check
`app.config.youtube.enable_preview`**. Grep confirms `enable_preview` is only
read/written in config and never consulted elsewhere; the preview panel is
always rendered (`src/ui/list.rs:16-56`). So even with the default
`ENABLE_PREVIEW: false`, selecting an item triggers network fetches.

- `download_image(url, dest)` calls
  `crate::innertube::http_client().get(url).send()` with an attacker-supplied
  URL (`src/preview.rs:352-382`). There is no scheme/host allowlist, no block
  on loopback/private ranges, default reqwest redirects (up to 10), no
  `Content-Length` cap, and `resp.bytes().await` reads the entire body into
  memory. Timeout is the shared client's 20 s total (good-ish), but a slow
  body can allocate unbounded bytes within 20 s.
- `thumbnail_candidates` returns the original URL unchanged unless it starts
  with `https://i.ytimg.com/vi/`; PeerTube/Kick/Twitch/YouTube metadata can
  supply `http://127.0.0.1:...`, `http://169.254.169.254/...`, or arbitrary
  external URLs. PeerTube search/origin metadata is particularly untrusted:
  `video_from_json` accepts `thumbnailPath`/`previewPath`, and `absolute()`
  accepts any path starting with `"http"` (`src/peertube.rs:94-116,176-180`).
- `cache_path(dir, key)` is `dir.join(format!("{key}.png"))` with **no
  sanitization** (`src/preview.rs:198-200`). For `ItemData::Video`, the cache
  key is `video.id` (`trigger_preview`, `selected_video_id`,
  `render_preview_panel`). `Video.id` is not validated from InnerTube/yt-dlp/
  PeerTube metadata (`video_from_renderer` takes `videoId` as-is;
  `json_to_video` takes `id` as-is; PeerTube takes `uuid`/`shortUUID` as-is).
  A malicious id such as `../../.config/autostart/foo` makes `cache_path`
  resolve outside `preview_images` and `tokio::fs::write(dest, payload)`
  writes attacker-controlled image bytes to an arbitrary `.png` path under the
  user's cache/config/home (limited extension, but arbitrary write/overwrite
  and cache-poisoning). Slash/`..` in ids also breaks `preview_cache` map
  keys and kitty image path lookup.

**Fixes [P]:**
- Gate all preview work on `enable_preview` (or make current behavior
  explicit and document it); default should not fetch thumbnails.
- Validate thumbnail URLs: only http/https; for known platforms allowlist
  hosts (`i.ytimg.com`, Twitch/Kick CDN, configured PeerTube instance host);
  reject loopback/private/link-local unless explicitly allowed for local dev;
  disable or validate redirects; cap body size (stream with limit, e.g.
  8 MiB) and set explicit timeout.
- Sanitize/hash cache keys: use `sanitize_component`/hash (`sha256` or
  `DefaultHasher` hex) for all ids; never join raw metadata into paths;
  validate `Video.id` (YouTube `is_video_id`, PeerTube UUID regex) at parse
  time.
- Create preview cache dir 0700; write atomic temp+rename; use default image
  limits or stricter dimensions/alloc limits before decode; use
  `ImageReader::limits` and reject oversized dimensions.

### 5.2 PeerTube / Kick / Twitch network clients [V]

- `peertube::api_get`, `kick::get_json`, `twitch::gql` use
  `reqwest::Client::new()` per request or function (`src/peertube.rs:28-38`,
  `src/kick.rs:10-28`, `src/twitch.rs:9-15`). With the global dependency
  config `default-features = false, features = ["json","rustls-tls"]`,
  these use rustls but **no explicit connect/request timeout**, **default
  redirect following**, and system proxy env behavior. A slow/malicious
  instance/API can hang metadata tasks (UI shows loading indefinitely);
  redirects can cross hosts. `api_get` error messages include full request URL
  with query/search terms (displayed in UI error/status; not persisted except
  maybe shell scrollback).
- `peertube` constructs URLs by string formatting `https://{host}/...` from
  `instance_host`/`channel_host` without validating host characters or
  userinfo; `normalize_instance` accepts `http://localhost:9000` intentionally
  for dev. A configured local instance is trusted, but remote PeerTube
  metadata's `url`/thumbnail/avatar fields are not constrained to the
  instance (see above).
- Kick `fetch_streams` appends `&subcategory={slug}` without URL encoding
  (`src/kick.rs:72-77`); slug comes from API category data; could alter query
  params, not command injection.
- Twitch chat (`src/chat.rs`) connects to fixed `irc.chat.twitch.tv:6667`
  plaintext IRC and writes `JOIN #{channel}` with channel from metadata; if
  channel contains CR/LF from malicious metadata, it could inject IRC lines
  (twitch login comes from API but validate/canonicalize). IRC tags/display
  text rendered by ratatui (control chars filtered there), but raw chat text
  is untrusted; apply terminal sanitizer for consistency. `chrono_now` spawns
  `date` safely.

**Fixes [P]:**
- Share one hardened HTTP client factory with connect timeout (e.g. 10 s),
  total timeout (20-30 s), redirect policy, rustls only, maybe proxy config.
- Validate/parse URLs with `url::Url`; forbid non-http(s), userinfo, and
  control chars; apply body-size limits for JSON responses.
- URL-encode Kick query params; sanitize Twitch login before IRC JOIN.

### 5.3 `image` / dependency features [V]

- `Cargo.toml`: `reqwest` has `default-features=false` + `rustls-tls` (good:
  no native OpenSSL, no default gzip/brotli? check features implicitly; JSON
  and rustls only). `tokio` uses `features=["full"]` (larger surface than
  needed, expected for TUI/process/network; could trim later). `image` has
  `default-features=false` and jpeg/png/webp decoders only; default
  `image::Limits` has `max_alloc=512 MiB` (verified in registry source) and
  **no max_image_width/height**. `download_image` calls `image::load_from_memory`
  without custom limits; a small compressed image declaring large dimensions
  can allocate up to 512 MiB per fetch, multiple concurrent preview fetches
  can pressure 7.6 GiB laptop / other devices.
- `reqwest` default redirect policy is not overridden in any client; TLS
  certificate validation uses system/webpki roots via rustls; no `danger_accept_invalid_certs` anywhere (good). No proxy/auth config in Vidi; env proxies may be honored by reqwest default? [? verify reqwest version behavior].
- `base64` used for kitty/iTerm image emission (trusted local cache bytes only
  after image decode/write); no overflow risk beyond file size.
- `serde_json` recursion/size: JSON responses read unbounded via reqwest
  `.json()`/`.text()` (no response size cap); a hostile PeerTube/Kick server
  can return huge JSON, causing memory DoS. Add body caps (e.g. 5-20 MiB) or
  streaming parser limits.
- `update::newer_release` has 10 s timeout (good); shares default redirects;
  parses GitHub JSON.

---

## 6. Prioritized roadmap

### P0 (fix first, small/high impact)

1. Sanitize all raw terminal output in `now_playing_lines`/`while_buffering`
   (`player.rs`) and add regression tests (F3.1).
2. Fix `main.rs` cleanup target to prune `youtube_cache_dir()`; make log/temp
   files 0600 and clean stale logs/chapters; reduce/avoid token/URL logging
   (F3.2).
3. Validate URLs before `mpv`/`yt-dlp`/`xdg-open`; add `--` before positional
   URLs; reject leading `-` and non-http(s); validate PeerTube `url`/thumbnail
   fields (F2.3).
4. Gate preview fetching on `enable_preview`, validate thumbnail URLs, cap
   response body, sanitize/hash preview cache keys (F5.1).
5. Harden StreamProxy: OS-RNG token, Host/Origin rejection, upstream
   URL/redirect validation, write/idle timeouts, overflow-safe range math,
   cancellation on drop (F1.1–F1.6).

### P1

6. Direct download temp+atomic rename, `O_NOFOLLOW`/refuse symlink overwrite,
   collision handling, sanitizer bidi/length, 0600 temp files; remove only
   temp on failure (F2.1–F2.2).
7. Fix update install shell interpolation (avoid `sh -c`/shell-escape path) and
   document/verify script distribution (F4.1).
8. Persistence: 0700/0600 perms, atomic writes, locking/corruption handling
   (F4.1).
9. Sanitize SponsorBlock chapter titles/escape `FFMETADATA1`; validate import
   URLs/names/newlines (F3.4, §4).
10. Shared HTTP client with timeouts, redirect policy, body-size caps; configure
    image decode limits (F5.2–F5.3).

### P2

11. mpv IPC unique socket naming/race hardening; separated `--input-ipc-server`
    handling; consider private temp dir and cleanup on panic/signal.
12. Tighten request parser (400 on malformed, reject non-loopback Host/Origin),
    add connection eviction policy and metrics/logging without secrets.
13. Replace substring `is_youtube_url` with parsed-host allowlist; validate
    Twitch login/Kick query encoding.
14. Dependency feature review (`tokio` features, reqwest proxy/redirect
    options) and fuzz tests for parsers (`parse_range`, `parse_content_range`,
    `extract_ytcfg`, `parse_playlist_json`, importers).

---

## 7. Local verification artifacts and method notes

All tests were local/synthetic; no YouTube network requests were made and no
real credentials or signed URLs are reproduced in this document.

Artifacts under `/tmp/opencode/security/` (temporary; no network; scripts may be
recreated/cleaned after runs):

- `tiny.mp4` — generated 0.15 s test media with local ffmpeg.
- `sanitize_test.rs` / `sanitize_test` — standalone copy of
  `sanitize_component` logic used to verify control/bidi/length behavior.
- mpv log test (run with a local mock HTTP server; log/socket removed after
  test) — verified log mode 0644 and that `Command line options` contains the
  full URL token/title.
- mpv IPC test (socket removed after test) — local mpv IPC mode 0600;
  `run` command executed a benign marker file.
- Symlink ffmpeg test (inline Python; temp files removed) — verified
  `ffmpeg -y` overwrites target through an output symlink.

Existing cache observations:
- `~/.cache/vidi/mpv-30989-1797277482704229967.log`: 39,402,941 bytes, mode
  0644, stale due to `main.rs` prune-directory bug; contained `googlevideo`
  URLs and full command line (URLs not copied here).
- Config/cache file modes recorded in §4.1.

Verification checklist for implementing fixes:
- Re-run `cargo test` plus new unit/integration tests listed per section.
- Re-run synthetic `/tmp/opencode/security` mocks after fixes; verify no raw
  ESC in terminal output, no hidden log files, 0600 perms, URL validation
  rejects `-`/`file:`/private-IP cases, preview cache keys cannot escape dir.
- Confirm all changes remain machine-agnostic (do not add laptop-specific
  policy to shared defaults; config/allowlist should be explicit and tested).
- Keep docs 05/09 corrections in mind (proxy now has connection cap/exact path;
  this doc should be linked from README/security notes if desired).
