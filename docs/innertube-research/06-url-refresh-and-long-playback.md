# 06 — Mid-stream URL refresh and long-playback lifecycle

Research + documentation only. No source files, git state, or commits were changed
by this task. No network probes to YouTube or googlevideo were made while writing
this document; all `[V]` facts below are from reading the current working tree
and the earlier saved research artifacts. Anything fetched from YouTube/InnerTube
is treated as untrusted data: parsed as JSON bytes, never executed, never pasted
into a shell, and signed media URLs must never be logged.

Notation: **[V]** verified in current source/docs, **[P]** proposal (not yet
implemented). Earlier `05-proxy-and-mpv.md` has some pre-current line numbers and
behavior notes (for example, 403 used to be retried like a transient error and
routing was prefix-based). This document describes the **current working-tree
code**, which already has token paths, exact routing, method validation,
`--ytdl=no`, direct→yt-dlp fallback, and `read_timeout` handling.

---

## 0. Executive summary

Direct playback works until a signed media URL stops working. Today the proxy is
immutable: `DirectStream` discards the identity of the selected formats and the
proxy has no resolver callback, so a 403/410/expired URL can only fail the
connection and let mpv/yt-dlp stumble through retries. The necessary boundary is
small:

1. Keep enough format identity on `DirectStream` (video id, quality, client
   profile, per-track `itag`, full `mimeType`, `contentLength`, `lastModified`,
   audio-track metadata, and URL expiry).
2. Put a typed, single-flight **refresh coordinator** in the shared proxy state
   that calls a **pinned** resolver, checks that the refreshed encoding is
   byte-compatible, atomically swaps URLs/generation for the whole stream, and
   retries only the failed byte range once.
3. If the format/length changed (or refresh is permanently unavailable), stop
   trying to splice bytes: ask the playback controller to restart mpv at the
   current `time-pos` with the fresh stream, preserving progress explicitly.
4. Bound all of it: one resolve per failed generation (plus at most one
   forced-session re-resolve), one refresh per expiry window, no refresh storm
   from concurrent video/audio chunks, no immediate refresh on 429, no retry
   after a refreshed URL fails again, and a hard per-playback refresh budget.

The highest risks are format-identity edge cases (`contentLength` missing on
muxed formats), YouTube bot-check amplification if refresh loops, and preserving
mpv position while `keep-open=yes`/external audio complicate process exit.
These are manageable with pinned resolution, strict matching, and an explicit
controller event rather than relying on mpv noticing a truncated stream.

---

## 1. Verified current state

### 1.1 `DirectStream` (current `src/innertube.rs`)

```rust
pub(crate) struct DirectStream {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub video_content_type: String,
    pub audio_content_type: Option<String>,
    pub video_length: Option<u64>,
    pub audio_length: Option<u64>,
    pub user_agent: String,
    pub passthrough: bool, // live HLS/DASH manifest passed straight to mpv
}
```

Verified gaps:

- No `video_id`, `quality`, client/profile identity, `itag`, full codec
  `mimeType`, `lastModified`, `xtags`/`audioTrack` id, or URL expiry timestamp.
  None of the information needed to ask YouTube for the **same encoding again**
  survives resolution.
- `parse_direct_stream` chooses the single best video by `(height, fps,
  bitrate)` and best audio by its rank tuple, skips `drmFamilies` and formats
  without `url`, and can fall back to a muxed video with `audio_url = None`.
  It reads `contentLength` when present but does not keep the raw format.
- `resolve_direct_stream(video_id, quality)` takes only id and quality; it tries
  `VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER` in order. It retries a fresh session
  once when any profile returned `StaleSession`/`Transient`, so a worst-case
  resolve can issue up to 3 player calls + 1 homepage fetch + 3 more player calls.
- `fetch_player_data` maps HTTP 429 → `RateLimited`, HTTP 401/403 →
  `StaleSession`, other non-success → `ClientRejected`, network/JSON errors →
  `Transient`. `ResolveErrorKind` is internal and only `Display` text reaches
  `watch_video`; there is no `FormatChanged` outcome yet.
- Live streams: `response_is_live` checks `isLive`, `isLiveContent`,
  `liveBroadcastDetails.isLiveNow`, or `liveStreamability`; `manifest_direct_stream`
  returns `hlsManifestUrl` (or `dashManifestUrl`) as `video_url` with
  `passthrough: true`, `audio_url: None`, both lengths `None`, and no proxy is
  used. This path is intentionally outside the proxy refresh design (see §7.4).
- Session cache (`SESSION_CACHE`, TTL 300 s) is a `std::sync::Mutex<Option<...>>`.
  The lock is released before `fetch_player_session().await`, so concurrent
  stale callers each issue their own homepage request. There is no generation /
  single-flight cache fill and no jitter.

### 1.2 Stream proxy (current `src/stream_proxy.rs`)

- Constants: `CHUNK_SIZE = 1 MiB`, `FIRST_CHUNK_SIZE = 256 KiB`, `PREFETCH = 4`,
  `MAX_CONNECTIONS = 32`, `CHANNEL_CAPACITY = 64`.
- `StreamProxy` exposes `video_url: String`, `audio_url: Option<String>` and an
  `AbortHandle` for the accept loop only. Dropping it aborts the listener task;
  already spawned connection handlers and detached chunk-prefetch tasks are not
  tracked/cancelled directly.
- `Source` is immutable:
  `{ url: String, user_agent: String, total: u64, content_type: String }`.
  `Sources` is `Arc<Sources>` with `video`, `audio`, paths, reqwest client, and
  an `Arc<Semaphore>` shared across both tracks. There is no lock/swap
  mechanism, no generation counter, and no resolver/refresh callback.
- `StreamProxy::start(stream)` builds `Source`s from `DirectStream`. If a
  length is `Some`, `source_for` trusts it without probing; if `None`, it sends
  `Range: bytes=0-0` via `probe_source` and parses `Content-Range`/length.
  Video and audio probes are sequential.
- Local URLs are `http://127.0.0.1:<port>/<random-24-char-token>/video` and
  `/audio`; routing is exact path match, GET/HEAD only (405 otherwise), 404 for
  unknown paths. `Range` parsing/416 behavior is covered in `05`.
- Each connection: reads headers (5 s per-read timeout, 16 KiB cap), chooses a
  `Source` reference once, sends response headers (`Content-Length` = requested
  full span, `Connection: close`), streams the first ≤256 KiB with retry on
  read/EOF errors, then prefetches up to 4 × 1 MiB chunk tasks through bounded
  `mpsc` channels (capacity 64 messages; each reqwest network chunk is a
  message) and writes them in order.
- Upstream client: `.http1_only()`, `.pool_max_idle_per_host(0)`,
  10 s connect timeout, 30 s **per-read** timeout. (Reqwest 0.12.28 docs/source:
  `read_timeout` resets after each successful read; it is not a total request
  deadline. The earlier `05` wording "30 s total request timeout" is inaccurate
  for current reqwest.)
- `open_upstream` does up to 3 attempts (`0..3`), sleeping 100/200 ms, and
  treats 408/425/429/5xx as retryable via `retryable_status`. 401/403/410 are
  not retried there: `validate_upstream_response` rejects them and
  `open_upstream` breaks immediately. `validate_upstream_response` requires 206
  with matching `Content-Range` start/end/total (or 200 only if `start == 0`);
  it does not validate `Content-Type`.
- Failure behavior today: if the first upstream open fails, the handler sends
  HTTP 502 to mpv before sending media headers. If a prefetched/flushed chunk
  fails after headers were sent, the channel sends `Err(String)`, the consumer
  returns `Ok(())`, and the client socket is simply closed mid-body. The typed
  reason (`403`, `410`, length mismatch, network) is lost.
- On a 403/410 every active/prefetched chunk independently makes its own
  request and fails; there is no coordination, no URL refresh, and each chunk
  task can also receive 429/5xx retries.

### 1.3 Playback / mpv / progress / downloads

- `watch_video` (`src/events/actions.rs`) resolves in `while_buffering`, then
  loops at most 2 direct attempts through `attempt_watch_direct`; if direct did
  not succeed it runs yt-dlp attempts (primary, primary, fallback client) and
  updates `resume` from `progress::resume_position` between failures. A
  successful direct attempt skips the yt-dlp fallback. Proxy startup errors are
  swallowed by `let Ok(...) = attempt_watch_direct(...) else { break; }`.
- `attempt_watch_direct` starts `StreamProxy` (unless `stream.passthrough`),
  builds `mpv_direct_watch_args`, adds optional SponsorBlock chapters file
  (`--chapters-file`), `--log-file`, optional `--start=<resume as u64>`, and
  optional IPC (`--input-ipc-server=<socket>`) when `watch_progress` is on and
  video id is non-empty; spawns `progress::track`; launches mpv; reads the log;
  then drops the proxy.
- `mpv_direct_watch_args` already passes `--ytdl=no`,
  `--save-position-on-quit=no`, `--force-media-title`, and `--audio-file` for
  separate audio. `--start` truncates position to whole seconds. Direct args
  hardcode `mpv` (configured non-mpv `PLAYER` is not honored by the direct path).
- `progress.rs`: `track(socket, video_id)` has its own IPC connection, polls
  `time-pos`, `duration`, `pause`, `volume` roughly every 400 ms (with 400 ms
  sleeps), writes `watch_progress.json` every 2 s, removes entries at ≥90%,
  suppresses resume under 30 s. `launch_player_status_watched` opens a second
  IPC session on the same socket for the now-playing animation (`ensure_mpv_ipc_arg`
  reuses any existing `--input-ipc-server=` arg). Neither session exposes its
  latest state to callers.
- `launch_player_status_watched` runs the inline animation/key loop only when
  animated; the unanimated path calls `launch_external_status_watched`, which
  does not create an IPC argument on its own. On return it only gives an
  `ExitStatus`; there is no channel for "proxy needs playback restarted".
- The startup log watcher (`StartupLogScan`) recognizes proxy/127.0.0.1 open
  failures and audio early-EOF only after an `● Audio` line; it does not watch
  for mid-stream failures.
- Downloads (`src/download.rs`) resolve once, call `StreamProxy::start(&stream)`,
  and run ffmpeg against the proxy URLs. They inherit no refresh ability today.
  Audio-only uses the audio proxy URL (or video for muxed); video muxes video +
  audio with `-c copy`.
- Play All / animated Queue playback uses `watch_videos_sequence`, which calls
  `watch_video` sequentially per item; each item gets a fresh resolution and a
  fresh proxy/mpv lifecycle. Unanimated Queue still builds one `mpv_queue_args`
  launch through yt-dlp. This isolation means refresh state does not need to
  cross items, but restart handling must not leak into the next item.
- Live HLS/DASH passthrough gives mpv the manifest URL directly with the
  profile UA (`attempt_watch_direct` when `passthrough` is true; no proxy).

---

## 2. Failure modes and requirements

| Scenario | What happens now `[V]` | Required behavior `[P]` |
|---|---|---|
| Signed media URL reaches `expire` (~21600 s observed in earlier probe; `streamingData.expiresInSeconds` 21540) | Next chunk/seek returns 403/410; chunk fails, socket closes, mpv may report partial file / retry / exit | Proactively refresh before expiry; on 403/410 refresh once and retry same range with same-offset guarantee |
| IP change / session invalidated | Existing URL and possibly cached session rejected; resolver may return same stale session | Refresh with pinned profile; if new URL fails, allow one forced session refresh; otherwise stop and fallback |
| Pause longer than URL lifetime, then resume/seek | mpv opens new/new range request against stale proxy URL; fails | New connection triggers expiry check / refresh; seek range revalidated; no bytes from old expired URL |
| Refreshed response picks a different itag/encoding/length | Not currently possible (no refresh) | Compare itag/mime/codecs/length/lastModified/audio identity; only swap when byte layout is guaranteed same; otherwise restart player at position |
| 429 rate limit | `open_upstream` retries same URL 3× per chunk, concurrently per prefetch | Honor `Retry-After`, bounded jittered backoff, **do not** call resolver immediately; fail cleanly if persistent |
| Concurrent video+audio chunk 403s | Independent failures/retries | Single-flight refresh shared by both tracks; waiters reuse outcome |
| Refresh failure/loop | Could hammer player endpoint | Hard per-playback budget, per-generation retry cap, no loop after refreshed URL fails again |
| Mid-stream format change | mpv sees truncated 200/206 body; with `keep-open=yes` may sit at EOF; position may be lost | Emit explicit `RestartRequired` to controller, stop mpv via IPC, read latest position, relaunch at position with fresh stream |
| Proxy dropped (mpv exit, user quits, queue next) | Listener aborts; spawned connection/chunk tasks may keep requesting until channel/timeout | Cancel all proxy tasks/refresh flight on drop; stop socket readers cleanly |
| Download URL expires | ffmpeg fails mid-output | Same transparent refresh for same-layout; on format change fail download (no restart inside ffmpeg); caller can retry from scratch |

Non-negotiable invariants for transparent refresh:

1. A local proxy connection that already declared a `Content-Length` and
   `Content-Range` based on `total` must never receive bytes from a different
   total/layout. If total or encoding differs, terminate that connection; do not
   mix.
2. Every retried range must be validated by `Content-Range` start/end/total
   against the new source before writing to the client.
3. One refresh attempt per expired generation; concurrent callers coalesce.
4. No signed URL in logs, error messages shown in UI, or test snapshots.

---

## 3. Proposed data model

### 3.1 Extend `DirectStream` with pinned format metadata `[P]`

Keep the existing field names where practical to reduce churn, and add a
`TrackMeta` per track plus identity/client/expiry:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectClient {
    VisionOs,
    AndroidVr,
    IosProducer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrackMeta {
    pub itag: Option<u64>,
    pub mime_type: String,          // raw mimeType incl. codecs, e.g. video/mp4; codecs="avc1..."
    pub content_type: String,       // sanitized base type for proxy header
    pub length: Option<u64>,        // contentLength (string or number)
    pub last_modified: Option<u64>, // raw lastModified microseconds when present
    pub audio_track: Option<String>,// audioTrack.id / displayName (audio only)
    pub xtags: Option<String>,      // DRC/VB/other variant discriminator
}

#[derive(Debug, Clone)]
pub(crate) struct DirectStream {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub video_meta: TrackMeta,
    pub audio_meta: Option<TrackMeta>,
    pub user_agent: String,
    pub passthrough: bool,
    pub video_id: String,
    pub quality: String,
    pub client: DirectClient,
    pub expires_at: Option<std::time::SystemTime>,
}
```

Migration touchpoints:

- `parse_direct_stream(data, quality, user_agent)` needs the selected
  `DirectClient` (or `client` param) to populate `client`; update the existing
  unit-test call sites. `manifest_direct_stream` sets `client`, `video_id`,
  `expires_at` too; manifest formats have empty/unknown metadata and are never
  passed to the proxy in watch (but `download` calls the proxy even for
  passthrough today, so guard downloads or skip refresh for `passthrough`).
- `format_length` already parses string/number; add `format_itag`,
  `format_last_modified`, `format_xtags`, `format_audio_track`.
- Keep `content_type` sanitized exactly as today; keep full `mime_type` for
  matching.
- `expires_at`: parse `expire=` query parameter from the selected media URL
  (Unix seconds; do not decode/print full URL), and cap by
  `streamingData.expiresInSeconds` relative to fetch wall-clock time when
  present. Use `SystemTime`, not `Instant`, so suspend/resume wall-clock expiry
  is respected:

```rust
fn parse_url_expire(url: &str) -> Option<std::time::SystemTime> {
    let query = url.split_once('?')?.1;
    let raw = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("expire="))?;
    let secs: u64 = raw.parse().ok()?;
    (secs > 0).then(|| {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    })
}
```

If both URL expiry and relative lifetime are absent, set `expires_at = None`;
still refresh reactively on 403/410 and on resume checks.

### 3.2 Proxy source/shared state `[P]`

```rust
#[derive(Clone)]
struct TrackSource {
    url: String,
    user_agent: String,
    total: u64,
    content_type: String,
    meta: TrackMeta,
    generation: u64,
}

#[derive(Clone)]
struct SourceSnapshot {
    generation: u64,
    video: Arc<TrackSource>,
    audio: Option<Arc<TrackSource>>,
}

#[derive(Clone)]
struct SourcePair {
    video: DirectTrack,
    audio: Option<DirectTrack>,
    expires_at: Option<SystemTime>,
    video_id: String,
    quality: String,
    client: DirectClient,
}

struct Shared {
    client: reqwest::Client,
    snapshot: std::sync::RwLock<Arc<SourceSnapshot>>, // read/clone briefly; never hold across await
    refresh: RefreshCoordinator,
    video_path: String,
    audio_path: String,
    connections: Arc<Semaphore>,
    shutdown: tokio::sync::watch::Sender<bool>,
    events: tokio::sync::mpsc::UnboundedSender<ProxyEvent>,
}
```

`std::sync::RwLock` is sufficient because every access clones an `Arc` and
releases the guard before `.await`; alternatively use
`tokio::sync::watch::Sender<Arc<SourceSnapshot>>` so chunk tasks call
`rx.borrow().clone()` without a lock. The snapshot holds both tracks so a
single refresh commits video and audio URLs atomically (generation +1). A
track that was absent stays absent; a previously present audio track cannot
silently disappear on refresh.

`TrackSource` can also be derived in `StreamProxy::start`:

- If `meta.length` is `Some`, trust it as before.
- If `None`, probe with `Range: bytes=0-0`; keep returned `total`, and verify
  `content_type` matches sanitized meta type (or at least non-empty).
- Copy `meta` (including `itag`/`mime_type`/`last_modified`/`xtags`/`audio_track`).
- Initial snapshot generation = 0.

For testability, inject the resolver rather than hardcoding innertube inside the
proxy:

```rust
#[derive(Debug, Clone)]
pub(crate) struct RefreshRequest {
    pub video_id: String,
    pub quality: String,
    pub client: DirectClient,
    pub pin: StreamPin,
    pub force_session_refresh: bool,
}

pub(crate) trait StreamRefresher: Send + Sync {
    fn refresh<'a>(
        &'a self,
        req: RefreshRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<DirectStream, ResolveError>> + Send + 'a>,
    >;
}

pub(crate) struct InnertubeRefresher; // production impl calls resolve_direct_stream_pinned

impl StreamProxy {
    pub(crate) async fn start(stream: &DirectStream) -> Result<Self> {
        Self::start_with_resolver(stream, Arc::new(InnertubeRefresher)).await
    }

    pub(crate) async fn start_with_resolver(
        stream: &DirectStream,
        resolver: Arc<dyn StreamRefresher>,
    ) -> Result<Self> { /* ... */ }
}
```

Tests can implement `StreamRefresher` with an in-memory queue/call counter.
Non-YouTube callers never hit the refresh path because they do not use
`DirectStream`/`StreamProxy` (Twitch/Kick/PeerTube use external players).

---

## 4. Safe format matching and swap policy

### 4.1 Matching rules `[P]`

A refreshed track is **byte-compatible** with the old track only when all
available identity fields agree. Required checks:

1. **itag**: if old and new `itag` are both `Some`, they must be equal. If old
   had `Some` and new lacks it → mismatch (do not guess).
2. **mimeType**: compare full raw `mimeType` (trimmed, lowercase container/codec
   tokens only if normalization is explicitly implemented; safest is exact
   trimmed string) so codec/container cannot change. Base `content_type` must
   also match after sanitization.
3. **length**: old `total` is the effective byte length (from `contentLength` or
   probe). New effective total must equal it:
   - `Some(n)` → compare n == old.total.
   - `None` → probe new URL with `Range: bytes=0-0` once during refresh and
     compare; do not swap based on an unverified missing length.
4. **lastModified**: if both old and new are `Some`, require equality. If one is
   missing, still allow only if itag+mime+length match (old responses sometimes
   omit fields; document this leniency or make strictness configurable).
5. **audio identity**: for an audio track require same `audio_track` id/display
   key and `xtags` when present (prevents swapping original audio for DRC/VB or
   another language variant with coincidentally equal length).
6. **presence**: old audio `Some` must map to new audio `Some`; old muxed
   (`audio None`) must remain muxed-style (`audio None`) and match the muxed
   format's itag/mime, not accidentally switch to adaptive video-only.
7. **Content-Range check on retry**: after swap, the retried request must return
   206 with start exactly the failed offset, end not past requested end, total
   equal to `TrackSource.total` (existing `validate_upstream_response` does this;
   also reject 200 for range requests, or only allow 200 when start=0 and full
   span exactly matches).

If any check fails, do **not** swap partially. Return a typed outcome:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MismatchReason {
    ItagChanged { old: Option<u64>, new: Option<u64> },
    MimeChanged { old: String, new: String },
    LengthChanged { old: u64, new: u64 },
    LastModifiedChanged { old: u64, new: u64 },
    AudioIdentityChanged,
    AudioPresenceChanged,
    ProbeFailed(String),
}

#[derive(Debug, Clone)]
pub(crate) enum RefreshOutcome {
    Swapped { generation: u64 },
    AlreadySwapped { generation: u64 },
    FormatChanged {
        track: TrackKind,
        reason: MismatchReason,
        fresh_stream: Option<std::sync::Arc<DirectStream>>,
    },
    Unavailable { kind: ResolveErrorKind, message: String },
    BudgetExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshReason {
    Proactive,
    FirstChunk,
    Expired { status: reqwest::StatusCode },
    ForceSession,
}
```

Why strict: the proxy is stateless per HTTP Range request, so if itag/mime/
length are identical, byte offsets 0..total refer to the same encoded bytes and
replacing a URL mid-stream is safe. If they differ in any way, previously
served bytes and future bytes could be different segments/codecs; mpv's demuxer
state and audio/video timeline would be corrupted. Restarting mpv from the
current `time-pos` is the only safe fallback.

### 4.2 Same layout vs changed format

- **Same layout**: commit new snapshot (both tracks if both refreshed) under
  snapshot write lock; bump `generation`; emit `ProxyEvent::Refreshed`. Existing
  connections keep streaming; each chunk request reads the current snapshot on
  its next upstream open. A failed range is retried once from the same byte
  offset using the new URL. Other in-flight prefetch requests that hit 403
  wait on the same single-flight outcome and retry their own ranges once.
- **Format changed**: never splice. Mark `Shared` terminal/failed, close every
  active client connection (they will see body truncation), emit
  `ProxyEvent::RestartRequired { reason, fresh_stream: Some(stream) }` to the
  controller, and refuse further client requests (503/410 or immediate close)
  until dropped. The controller stops mpv, reads current position, starts a new
  `StreamProxy` from the fresh `DirectStream` (or re-resolves), and launches mpv
  with `--start=<position>`.
- **Unavailable/permanent** (bot check, auth, permanent unplayable, refresh
  budget exhausted): close connections/emit `ProxyEvent::Failed`/`RestartRequired`
  with no fresh stream if budget allows a fresh resolution; controller decides
  whether to do one full re-resolve then fall back to yt-dlp. Do not loop direct
  resolve on a `BotCheck`/`RateLimited` result.

### 4.3 Managing in-flight old-generation byte streams

- A response that is already open and succeeding can continue reading old URL
  bytes: for a verified same-layout refresh those bytes are identical. If it
  errors mid-read, the retry/continue path must fetch `shared.snapshot()` fresh
  before opening the next upstream request.
- A chunk task must capture `(source, start, end)` per request, and on
  retryable/expired error call `fetch_range(shared, track, start, end)` again
  rather than reuse its captured `Source`.
- If the generation advanced due to **format change**, `Shared` is marked
  terminal; every request helper checks terminal state before/after network
  and returns a fatal error so no task can write mismatched bytes.

---

## 5. When to refresh and budgets

### 5.1 Triggers `[P]`

1. **Initial/first-chunk validation**: before sending local 200/206 headers,
   `open_upstream` validates status/Range. If 401/403/410 on opening the first
   chunk or probe, trigger one refresh (`FirstChunk`). If the refreshed URL also
   rejects, do not loop; stage-2 forced-session refresh at most once if budget
   allows.
2. **Mid-stream 403/410/401**: any chunk/prefetch open or continue read getting
   401/403/410 triggers refresh for the current generation (`MidStream`).
   Concurrent callers coalesce.
3. **Proactive expiry**: before each new upstream range request, compare
   `SystemTime::now()` with `source.expires_at - REFRESH_MARGIN` (suggest
   `300 s`, 5 minutes; latest `expires_at` across video/audio snapshot). If due,
   trigger `Proactive` refresh single-flight. If refresh cannot complete within
   a bounded wait (e.g. 8–15 s) and URL is not yet actually expired, proceed with
   old URL; if expired, fail with a clear event. Also check on every new client
   connection/seek so a paused mpv that resumes after >6 h refreshes before
   issuing a doomed Range request.
4. **Seek after long pause**: mpv opens a new local connection with a Range
   header; handler snapshots current source. If expired/refreshed, same
   validation applies. If format changed, controller restarts mpv at the seek
   position (the position mpv reports after `seek` may already be the new
   position; controller should read it before killing if a restart is needed).
5. **Session stale**: resolver refresh path pinned to the original client uses
   cached session first (`cached_player_session(false)`). If `fetch_player_data`
   returns `StaleSession` or the refreshed URL immediately fails 401/403, allow
   one refresh attempt with `force_session_refresh = true`
   (`cached_player_session(true)` single-flight) and retry the pinned resolution
   once. This handles TTL/session/IP rotation without opening profile rotation.
6. **429**: do **not** refresh immediately. Treat as rate-limit at the chunk
   request level: honor `Retry-After` if present, otherwise jittered exponential
   backoff, limited attempts (e.g. 3 total, 250/750 ms + jitter, cap 5 s). If
   persistent, return `Unavailable{kind: RateLimited}`/event; controller shows
   rate-limit message and prefers waiting/fallback over hammering. A media URL
   near expiry may proactively refresh separately, but 429 itself must not spawn
   resolver calls per chunk.
7. **5xx/network/read timeout**: same-URL bounded retry with jitter (3 attempts,
   backoff 200/500 ms + jitter; respect `Retry-After` on 503/429). No resolver
   call unless near expiry/403/410.

### 5.2 Budgets and anti-bot-check amplification `[P]`

Suggested defaults (constants first; optional config later):

- `REFRESH_MARGIN = 5 min`; `REFRESH_MIN_SPACING = 30 s` between refresh
  attempts for the same playback (prevents 403 retry storms; proactive at 5 min
  before expiry is far beyond spacing).
- `MAX_REFRESH_PER_PLAYBACK = 4` successful/attempted refresh flights (covers
  >18–24 h playback at ~6 h URL lifetime; normal session uses 0–1).
- Per failed generation: at most `1` cached-session resolve + `1` forced-session
  resolve, each using the **pinned client only**. No trying all three profiles
  on a refresh. If pinned profile returns `BotCheck`/`LoginRequired`/`AgeGate`/
  `RateLimited`, stop direct refresh and emit failure/restart fallback.
- `MAX_REFRESHES_PER_FAILURE = 2` (the two stages above); after a refreshed URL
  gets 403/410 again, do not refresh again within the same failure chain.
- Resolve error `RateLimited`: put a short process-wide direct-resolve cooldown
  (e.g. 5–10 min in memory, shared atomic/mutex) so subsequent items in Play
  All/queue don't immediately hit YouTube player API again; let yt-dlp fallback
  handle or show error. Do not persist across process restarts.
- Session cache single-flight means all concurrent refreshes/initial resolves
  share one homepage fetch; cache TTL 300 s can keep ±30 s jitter to spread
  multiple Vidi processes.
- `MAX_CONCURRENT_CONNECTIONS` already 32; add a global upstream fetch
  semaphore if chunk retries grow; refresh itself is serialized by coordinator.

### 5.3 Resolver pinned API `[P]`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StreamPin {
    pub client: DirectClient,
    pub video_itag: Option<u64>,
    pub video_mime: String,
    pub video_length: Option<u64>,
    pub audio_itag: Option<u64>,
    pub audio_mime: Option<String>,
    pub audio_length: Option<u64>,
    pub audio_track: Option<String>,
    pub audio_xtags: Option<String>,
    pub muxed: bool,
}

impl DirectStream {
    pub(crate) fn pin(&self) -> StreamPin { /* copy fields */ }
}

pub(crate) async fn resolve_direct_stream_pinned(
    video_id: &str,
    quality: &str,
    pin: &StreamPin,
    force_session_refresh: bool,
) -> Result<DirectStream, ResolveError>;
```

Implementation outline:

1. `session = cached_player_session(force_session_refresh).await?` (single-flight).
2. `data = fetch_player_data(&session, video_id, pin.client.profile()).await?`;
   map `StaleSession`/`Transient` to caller; do not try other profiles.
3. Require `playabilityStatus.status == "OK"` and video id matches.
4. Find the exact format in `adaptiveFormats` (or `formats` when `pin.muxed`)
   whose itag matches (and mime/audio identity when itag absent). If not found
   or a live response appears, return
   `ResolveError::new(ResolveErrorKind::FormatChanged, "...")`.
5. Populate `DirectStream` from that exact format, including new URL and expiry;
   do not rerun best-format selection. This prevents quality/codec drift.
6. If session was stale and `force_session_refresh == false`, return the
   `StaleSession` error; proxy coordinator/controller can stage forced-session
   retry once. Do not combine this with profile rotation.

Also update `parse_direct_stream` to fill full metadata for the initial
selection (and add `ResolveErrorKind::FormatChanged` to the enum; it is not
`refreshable`).

---

## 6. Single-flight coordinator and proxy integration

### 6.1 Refresh coordinator sketch `[P]`

Use a `watch` channel per in-flight refresh so followers wait without holding a
lock and the HTTP connection that triggered refresh may disappear without
aborting the shared refresh. Spawn the resolver task so it survives a dropped
caller and is bounded/cancelled by proxy lifetime.

```rust
struct RefreshInner {
    generation: u64,
    flight: Option<
        tokio::sync::watch::Receiver<Option<Arc<Result<RefreshOutcome, String>>>>,
    >,
    last_attempt: Option<std::time::Instant>,
    attempts: u32,
    video_attempts: u32,
    session_forced_used: bool,
}

struct RefreshCoordinator {
    state: tokio::sync::Mutex<RefreshInner>,
    snapshot: std::sync::Arc<std::sync::RwLock<std::sync::Arc<SourceSnapshot>>>,
    resolver: std::sync::Arc<dyn StreamRefresher>,
    events: tokio::sync::mpsc::UnboundedSender<ProxyEvent>,
    cancel: tokio::sync::watch::Receiver<bool>,
    pin: StreamPin,
    identity: StreamIdentity, // video_id, quality, client, expires_at
}

impl RefreshCoordinator {
    async fn refresh_for(
        &self,
        seen_generation: u64,
        reason: RefreshReason,
    ) -> RefreshOutcome {
        loop {
            let mut st = self.state.lock().await;
            let current_gen = self.snapshot.read().unwrap().generation;
            if current_gen != seen_generation {
                return RefreshOutcome::AlreadySwapped { generation: current_gen };
            }
            if let Some(flight) = st.flight.clone() {
                drop(st);
                let outcome = wait_watch(flight).await; // timeout + map channel error
                if let Some(outcome) = outcome { return outcome; }
                continue;
            }
            if !budget_allows(&st, reason) {
                return RefreshOutcome::BudgetExhausted;
            }
            if let Some(delay) = spacing_wait(&st) {
                drop(st);
                tokio::time::sleep(delay).await;
                continue;
            }
            st.attempts += 1;
            st.last_attempt = Some(std::time::Instant::now());
            st.session_forced_used = reason == RefreshReason::ForceSession;
            let (tx, rx) = tokio::sync::watch::channel(None);
            st.flight = Some(rx);
            drop(st);

            let coordinator = self.clone(); // use Arc<RefreshCoordinator> in real code
            tokio::spawn(async move {
                let result = coordinator.execute_refresh(reason).await;
                coordinator.finish_flight(result, tx).await;
            });
            // loop re-enters and joins the flight as a waiter
        }
    }
}
```

`execute_refresh` (leader only):

1. Build `RefreshRequest` from pin, `force_session_refresh` flag.
2. Call `resolver.refresh(req).await` with an outer timeout (e.g. 15 s; the
   InnerTube client already has 20 s timeout but bound refresh).
3. On `Ok(stream)`: call `match_refreshed_stream(shared, old_snapshot, stream)`
   which:
   - compares video/audio identity via §4.1; if new length missing, probes once
     with `Range: bytes=0-0`;
   - on all match: clone/update `TrackSource`s with new URLs, generation +1,
     write snapshot lock, return `Swapped{generation}`;
   - on mismatch: mark shared terminal, return
     `FormatChanged{track, reason, fresh_stream: Some(stream)}` (keep fresh
     stream for controller to avoid extra resolve);
   - on probe/network mismatch: return `Unavailable`/`FormatChanged` as apt.
4. On `Err(ResolveError)`: map kinds to `Unavailable`; never log full URL.
5. `finish_flight`: lock state, clear `flight`, send outcome to watch, emit
   `ProxyEvent::Refreshed` or `RestartRequired/Failed`.
6. Followers wake from `watch::Receiver::changed()`; if timeout, return
   `Unavailable{Transient}` or keep waiting bounded by request timeout.

A simpler first implementation can use `tokio::sync::broadcast` one-shot event
or store `Arc<Mutex<Option<Outcome>>>` + `Notify`; the important properties are
(a) snapshot generation check before starting, (b) only leader calls resolver,
(c) followers re-check generation/outcome after wake, (d) failed flight clears so
budget/cooldown prevents immediate retry loop.

### 6.2 Fetch helper with refresh-once semantics `[P]`

```rust
enum FetchError {
    Expired { status: reqwest::StatusCode },
    RateLimited { retry_after: Option<Duration> },
    Transient(String),
    RangeViolation(String),
    Mismatch(MismatchReason),
    Cancelled,
}

async fn fetch_range(
    shared: &Shared,
    track: TrackKind,
    start: u64,
    end: u64,
    allow_refresh: &mut bool, // per request-range retry budget
) -> Result<(reqwest::Response, Arc<TrackSource>), FetchError> {
    let mut transient_attempts = 0u32;
    let mut refresh_stage = 0u8; // 0 cached session, 1 forced session
    loop {
        if shared.is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        let snap = shared.snapshot();
        let src = snap.track(track);
        if shared.should_refresh_proactively(&src) {
            match shared.refresh_for(snap.generation, RefreshReason::Proactive).await {
                RefreshOutcome::Swapped { .. } | RefreshOutcome::AlreadySwapped { .. } => continue,
                RefreshOutcome::FormatChanged { .. } => return Err(FetchError::Mismatch(/*...*/)),
                RefreshOutcome::Unavailable { .. } | RefreshOutcome::BudgetExhausted => {
                    // fall through with old URL only if not past actual expiry
                }
            }
        }
        let seeded = shared.snapshot(); // re-read after possible wait/swap
        let src = seeded.track(track);
        match open_and_validate(&shared.client, &src, start, end).await {
            Ok(resp) => return Ok((resp, src)),
            Err(FetchError::Expired { status }) if *allow_refresh && refresh_stage < 2 => {
                *allow_refresh = false; // a single range gets at most one refresh retry chain
                refresh_stage += 1;
                let reason = if refresh_stage == 1 {
                    RefreshReason::Expired { status }
                } else {
                    RefreshReason::ForceSession
                };
                match shared.refresh_for(seeded.generation, reason).await {
                    RefreshOutcome::Swapped { .. }
                    | RefreshOutcome::AlreadySwapped { .. } => continue,
                    RefreshOutcome::FormatChanged { .. } => {
                        return Err(FetchError::Mismatch(/* carry reason */));
                    }
                    RefreshOutcome::Unavailable { .. } | RefreshOutcome::BudgetExhausted => {
                        return Err(FetchError::Expired { status });
                    }
                }
            }
            Err(FetchError::Expired { status }) => {
                return Err(FetchError::Expired { status });
            }
            Err(FetchError::RateLimited { retry_after }) => {
                if transient_attempts >= 2 { return Err(FetchError::RateLimited { retry_after }); }
                transient_attempts += 1;
                sleep_backoff(transient_attempts, retry_after).await;
            }
            Err(FetchError::Transient(msg)) => {
                if transient_attempts >= 2 { return Err(FetchError::Transient(msg)); }
                transient_attempts += 1;
                sleep_jittered(transient_attempts).await;
            }
            Err(err) => return Err(err),
        }
    }
}
```

Notes on `allow_refresh`: it should be scoped to a single range request attempt
(a chunk fetch or header/first chunk); after refresh + retry gets another
403/410, `refresh_stage`/per-failure budget decides whether one forced-session
refresh is allowed; then stop. `RefreshReason::ForceSession` should count
against `MAX_REFRESHES_PER_FAILURE`. To avoid `FormatChanged` losing details
through `FetchError`, carry `MismatchReason` and have the refresh coordinator
also mark shared terminal/emit event with the fresh stream.

`open_and_validate` classification:

```rust
async fn open_and_validate(
    client: &reqwest::Client,
    src: &TrackSource,
    start: u64,
    end: u64,
) -> Result<reqwest::Response, FetchError> {
    let resp = client
        .get(&src.url)
        .header(USER_AGENT, &src.user_agent)
        .header(RANGE, format!("bytes={start}-{end}"))
        .header("Connection", "close")
        .send()
        .await
        .map_err(|e| FetchError::Transient(e.to_string()))?;
    let status = resp.status();
    match status.as_u16() {
        206 => {
            let (rs, re, total) = parse_content_range_header(&resp)
                .ok_or_else(|| FetchError::RangeViolation("bad Content-Range".into()))?;
            if rs != start || re > end || total != src.total {
                return Err(FetchError::RangeViolation(format!(
                    "range {rs}-{re}/{total} != {start}-{end}/{}", src.total
                )));
            }
            Ok(resp)
        }
        200 if start == 0 && end + 1 == src.total => Ok(resp),
        401 | 403 | 410 => Err(FetchError::Expired { status }),
        429 => Err(FetchError::RateLimited { retry_after: parse_retry_after(&resp) }),
        408 | 425 | 500..=599 => Err(FetchError::Transient(format!("HTTP {status}"))),
        other => Err(FetchError::Transient(format!("HTTP {other}"))),
    }
}
```

(For 200 at start=0, ensure response has `Content-Length == src.total` or body
span matches; safest is to reject 200 for every Range request as earlier `05`
recommended. Keep `Connection: close` due proxy client config.)

### 6.3 Integrating with handlers, prefetch, and cancellation `[P]`

- `handle_connection` no longer stores `&sources.video`/`&sources.audio` for
  the lifetime of the response. It resolves `(track, snapshot)` once to write
  local headers (total/content type), then streams using `fetch_range(shared,
  track, start, end)` for first chunk and spawns chunk tasks that also call
  `fetch_range` per range/retry. `Source` cloned into `Arc<TrackSource>` for
  validation only.
- When a chunk task gets an expired response, it triggers the coordinator and
  waits; if swap succeeds, it retries its exact range once using new snapshot.
  If format mismatch/terminal, it sends a typed fatal error through channel;
  consumer closes client socket and emits event once (dedupe event flag in
  `Shared`).
- Cancellation: create a shutdown `watch::channel(false)` in `Shared`; store a
  clone in every connection/chunk task and refresh task. `StreamProxy::drop`
  sends `true` and aborts accept loop; loops use `tokio::select!` on shutdown vs
  request/sleep/read/channel send. Track spawned tasks (e.g., `JoinSet` per
  connection or a shared task counter/JoinHandle list) so drop can abort them
  promptly. Currently detached chunk tasks only stop when the next send fails;
  fix that so dropping proxy for a new queue item/quit does not leave upstream
  requests running. Client disconnect should also cancel its prefetch tasks
  (drop receiver already causes sends to fail, but an in-flight request only
  notices on next send; add select on a connection-local cancellation token).
- Listener/task lifetime: keep `AbortHandle` for serve loop, plus shutdown
  signal for all child tasks. On stream drop, abort/await children; remove
  socket cleanup race if refactoring progress later.
- First-chunk headers: if refresh happens before headers, still send 200/206
  only after successful first upstream open. If it happens after headers,
  socket closure is expected; controller event is the authoritative failure
  signal. Do not attempt to send an HTTP error after headers.
- Response validation: keep 206 Content-Range start/end/total check. Optionally
  compare upstream `Content-Type` base to `src.content_type`; mismatch should
  be treated as format mismatch/terminal, not transient retry.

### 6.4 Single-flight session cache `[P]`

```rust
struct SessionCacheState {
    current: Option<CachedSession>,
    flight: Option<tokio::sync::watch::Receiver<Option<Arc<Result<PlayerSession, ResolveError>>>>>,
}
// tokio::sync::Mutex<SessionCacheState> held only for short inspection/claiming;
// leader spawns fetch_player_session(), commits cache + sends on watch, clears flight.
```

- `cached_player_session(force_refresh)`:
  - if `!force_refresh` and cached age < TTL (with optional ±30–60 s jitter):
    return clone;
  - if a flight exists: clone receiver, drop lock, `changed().await` with
    timeout (e.g. 20 s), return shared result clone;
  - else claim leader, create watch, spawn fetch, return same result.
- Make `ResolveError` `Clone` (contains only kind+String) so flight can share
  `Arc<Result<PlayerSession, ResolveError>>`.
- On fetch failure, do not overwrite valid cached session; return error to
  caller. For `force_refresh`, join an already-in-flight fresh fetch rather than
  starting a second, and if cache was fetched after the call started, reuse it.

This directly removes duplicate homepage GETs from concurrent initial resolves
and refreshes without changing TTL semantics.

---

## 7. mpv / progress / operations lifecycle

### 7.1 Controller event and restart flow `[P]`

Add a proxy event channel and have `attempt_watch_direct` race playback against
it:

```rust
#[derive(Debug, Clone)]
pub(crate) enum ProxyEvent {
    Refreshed { generation: u64 },
    RestartRequired {
        reason: String,
        fresh_stream: Option<Arc<DirectStream>>, // reused if format changed
    },
    Failed { message: String },
}
```

(Use `mpsc::UnboundedSender/Receiver`; `StreamProxy::events()` can return a
receiver. If the consumer is dropped, proxy still marks terminal and closes
connections.)

Direct playback preparation changes:

1. Always request a known IPC socket for direct mpv sessions (both animated and
   unanimated), not only when `watch_progress` is on, because controller needs
   IPC to read `time-pos` and send `quit`. Keep progress-file writes gated by
   `watch_progress`. Add `--input-ipc-server=<socket>` once (avoid duplicate
   args; `ensure_mpv_ipc_arg` already reuses existing path). If configured
   player is not mpv/direct unsupported, fall back before launching (or keep
   current hardcoded behavior but document).
2. Launch mpv and race:
   - `launch_player_status_watched(...)` future resolving to exit status; and
   - proxy event receiver (and maybe a 500 ms timer if needed).
3. Share one IPC client/state per mpv session between animation and progress:
   change `progress::track` to accept `Arc<Mutex<PlaybackState>>` (or return
   state) and have `launch_player_status_watched` share its session state, or
   add a small one-shot "get current time-pos" request to the IPC client. At
   minimum, expose the latest polled `PlaybackState` to the controller so
   position is available on `RestartRequired`.
4. On `RestartRequired`:
   - Read current position/duration from shared IPC state (if available; fall
     back to `progress::load_progress().get(video_id)`). If IPC not connected
     yet, position `None` → use existing `resume`/0. Clamp to non-negative; if
     `duration > 0 && pos/duration >= 0.90`, treat as finished rather than
     restarting near end.
   - Persist latest `progress::update_entry(video_id, pos, dur)` if tracking on
     (so even an abrupt fallback keeps resume; explicit in-memory position is
     authoritative for this restart).
   - Stop mpv gracefully: send IPC `{"command":["quit"]}` (write a single JSON
     line to socket; `id` optional). Wait for child/future to finish with a
     bounded timeout (e.g. 2 s), then `SIGTERM` process group / `SIGKILL` as
     existing animation/quit paths do. Ensure old `progress::track` stops before
     launching next mpv to avoid old task overwriting new progress.
   - Return/loop with `resume = Some(pos)` and the fresh `DirectStream` from the
     event if present; drop old proxy (cancels tasks) and start a new proxy,
     new log/chapters/IPC socket, `--start=<pos>` preserving decimals if
     useful (`--start=123.4`; current code truncates to `u64`, acceptable ±1 s).
   - Bound restarts: e.g. `MAX_DIRECT_RESTARTS = 4` per `watch_video` item
     (plus existing 2 log/startup retry attempts); if exhausted or resolver
     returns `BotCheck`/`RateLimited`/permanent error, fall through to yt-dlp
     fallback. On a failed event without fresh stream, optionally do one fresh
     `resolve_direct_stream` (non-pinned) before yt-dlp fallback; never loop it.
5. If `StreamProxy::start` or direct launch errors, record error/detail instead
   of `let Ok(...) else break;` silently swallowing it; still proceed to yt-dlp
   fallback.
6. `--start` and resume files:
   - Fresh `watch_video` initial resume still uses `progress::resume_position`
     (MIN 30 s, <90%). For mid-session restarts use the explicit in-memory
     position even if <30 s so a failure at 5 s doesn't reset to 0; clamp small
     <1 s to 0.
   - Direct restart always launches a fresh mpv process with fresh URLs, so
     `--ytdl=no` remains correct; no need to seek/loadfile a new external audio
     track inside the old mpv process (external `--audio-file` cannot be swapped
     safely mid-file; new process gets new `--audio-file`). If implementation
     later supports `audio-add` swap, it must still recreate demuxers and is
     not worth complexity.
   - Progress tracker should use a new socket per attempt (`progress::socket_path`
     already unique) and stop cleanly; if old tracker writes after new starts,
     guard with a generation/attempt token or join old tracker before relaunch.

### 7.2 `watch_progress` interactions

- `watch_progress = false`: do not write/read progress JSON and do not spawn
  tracking, but still create IPC socket for controller restart and preserve
  position only in memory for the current session. On next separate watch,
  starts at 0 as configured.
- `watch_progress = true`: track state via shared IPC; on restart update entry
  immediately before killing; `resume_position` suppresses <30 s and ≥90% as
  today. On natural completion (≥90%) do not restart; progress entry removed.
- `keep-open=yes` from user mpv config means mpv may not exit on stream EOF, so
  depending on process exit to detect proxy failure is unreliable. Proxy event
  must trigger IPC quit/restart even if mpv stays open. Startup watcher extends
  only to startup failures; a `StreamProxy::Failed` event should also show a
  user-facing error via `app.set_error`/fallback rather than generic mpv log
  exit line.

### 7.3 Error surface

`ResolveError` currently converts to string; keep kind available when refresh
fails to choose messages/fallback:

- `BotCheck`/`LoginRequired`/`AgeGate`/`Unplayable`: permanent for direct;
  fallback yt-dlp; show concise reason, don't retry resolver immediately.
- `RateLimited`: show rate-limit/backoff; cooldown; fallback yt-dlp (which may
  also be limited; avoid immediate repeated loops). Include `Retry-After` if
  captured, no URLs.
- `FormatChanged`: informational; restart at position with fresh stream.
- `NoFormats`/`ClientRejected`/`StaleSession`/`Transient`: bounded retry per
  budgets, then fallback. `StaleSession` from pinned resolve permits one
  forced-session refresh.

### 7.4 Live passthrough, downloads, queue/Play All, SponsorBlock

- **Live HLS/DASH passthrough**: `passthrough == true` never touches
  `StreamProxy`; refresh design does not apply directly. mpv fetches manifest
  and segments itself, including expiry; long live sessions may need mpv/ffmpeg
  reconnect behavior or a future HLS manifest proxy. Explicitly leave this as
  future work; ensure `StreamProxy` refresh path is not invoked for passthrough
  and `download()` either rejects live or handles passthrough separately
  (`StreamProxy::start` on an HLS manifest URL currently probes/serves manifest
  bytes as a finite file, which is not a proper download path).
- **Downloads**: `download()` uses `StreamProxy::start`, so same-layout refresh
  works automatically if `DirectStream` metadata is populated and resolver
  integrated. `download` ignores proxy events; format mismatch/refresh failure
  closes ffmpeg input (ffmpeg exits nonzero) and returns error. Do not attempt
  to restart ffmpeg mid-file; document that caller may retry whole download.
  For long downloads, proactive refresh helps; if ffmpeg retries HTTP Range
  itself, proxy keeps current snapshot.
- **Play All / animated Queue**: `watch_videos_sequence` calls `watch_video`
  per item; each item gets independent proxy/refresh coordinator and restart
  budget, so a failure/restart in one item does not poison the next. Ensure any
  process-wide direct cooldown (after BotCheck/RateLimited) is respected before
  next item; currently sequence has no cooldown. Unanimated Queue still yt-dlp
  path untouched; eventual queue direct migration can reuse per-item lifecycle.
- **SponsorBlock**: chapters are fetched before mpv launch by `attempt_watch_direct`;
  on mid-playback format-change restart, reuse already-fetched segments (don't
  refetch API) and recreate `--chapters-file` path (old file currently removed
  after attempt returns). On transparent same-layout refresh no chapter change.

---

## 8. Concrete implementation plan

### Phase 1 — metadata + pinned parsing (small/medium)

Files: `src/innertube.rs`, call sites `src/events/actions.rs`,
`src/download.rs`, `src/stream_proxy.rs`, tests.

- Add `DirectClient`, `TrackMeta`, new `DirectStream` fields; extract metadata
  helpers (`format_itag`, `format_last_modified`, `audio_track` id, `xtags`,
  expiry parser).
- Populate in `parse_direct_stream` / `manifest_direct_stream`; update tests and
  consumers to new fields.
- Add `ResolveErrorKind::FormatChanged`, `Clone` for `ResolveError`.
- Add `StreamPin`, `DirectStream::pin()`,
  `resolve_direct_stream_pinned(...)`; add tests for selecting exact itag and
  reporting changed format.

### Phase 2 — session single-flight + refresh coordinator (medium)

Files: `src/innertube.rs`, `src/stream_proxy.rs`.

- Replace `SESSION_CACHE` with single-flight watch/mutex cache + jitter.
- Add `StreamRefresher`, `InnertubeRefresher`, `RefreshOutcome`, matching
  functions (`match_refreshed_track`, probe-if-missing length, unit-testable
  without network).
- Refactor `Sources` to `Shared` with atomic `SourceSnapshot`, generation,
  shutdown, event sender.
- Replace `open_upstream` loop with `fetch_range` classification + refresh-once
  and transient backoff; add single-flight coordinator with budgets.
- Track connection/prefetch tasks and cancel on drop/client disconnect.
- Add mock-server unit/integration tests.

### Phase 3 — mpv restart + progress/controller (medium)

Files: `src/events/actions.rs`, `src/player.rs`, `src/progress.rs`,
`src/download.rs` (event ignore/minor).

- Always add IPC socket for direct mpv; share `PlaybackState`/IPC session
  instead of double sessions; expose latest position query.
- Add `attempt_watch_direct` outcome/loop handling `ProxyEvent::RestartRequired`,
  graceful IPC quit with timeout, fresh stream restart at position, restart
  budget, error surfacing, yt-dlp fallback.
- Stop old progress tracker before relaunch; update progress on restart.
- Tests for args/position parsing and restart decision using mock proxy/state;
  optional fake mpv harness under `/tmp/opencode/refresh/`.

Effort estimate: roughly 400–700 LOC production + 250–400 LOC tests depending
on how much cancellation/task ownership is refactored; 1–2 focused coding days
for one experienced Rust dev, plus live verification.

---

## 9. Test plan

### 9.1 Pure unit tests (no network)

- `parse_url_expire`: query `expire=1234567890`, missing param, malformed value,
  value 0, URL with other params before/after; assert no panic/full URL logging.
- `format_itag`/`format_last_modified`/length string-vs-number parsing.
- `TrackMeta` extraction from sample JSON (including missing `contentLength` on
  muxed format, `isDrc`/`isVb`/`xtags` audio selection).
- `matches_refresh` table:
  - same itag/mime/total/lastModified → `Ok(Swapped)`
  - changed itag, changed mime/codec, changed total, changed lastModified,
    audio present→absent, audio track/xtags changed, muxed→adaptive → each
    distinct `MismatchReason`.
  - new length `None` requires probe; mocked probe total equal/different.
- `resolve_direct_stream_pinned` parser tests: same response picks exact pinned
  itag even if a higher-ranked format appears; pinned itag absent returns
  `FormatChanged`; client field populated.
- Budget/spacing pure tests: refresh attempts increment, denial after max,
  min spacing, forced-session counted once per failure.
- `progress`/restart pure tests: `--start` formatting with fractional position,
  <30 s explicit restart retained, ≥90% treated as finished, no progress write
  when disabled.

### 9.2 Mock upstream/server tests (Rust, local `127.0.0.1`)

Build a small tokio HTTP/1.1 mock in `stream_proxy.rs` tests (or under
`#[cfg(test)] mod`): listener accepts connections, parses `Range: bytes=a-b`,
counts requests per generation, returns 206 with correct `Content-Range` and
bytes from an in-memory buffer, or configured status (403/410/429/200/truncated)
based on URL path/generation/request count. A `FakeRefresher` implements
`StreamRefresher` with `AtomicUsize` call count, a `Notify` gate to hold a
flight, and queued `Result<DirectStream, ResolveError>` outcomes. Keep all
artifacts/temp harnesses under `/tmp/opencode/refresh/` (not committed).

Required cases:

1. **Mid-stream 403 refresh same layout**: old URL serves first chunk then 403
   on next range; fake refresher returns new URL same itag/mime/total; client
   receives full requested byte range identical to buffer; new URL gets the
   retried range with correct `Range`; fake refresher called once.
2. **Concurrent video+audio refresh single-flight**: two clients (or video/
   audio range requests) both hit 403 at the same time while fake refresher is
   gated; release gate; assert resolver calls == 1, both clients complete,
   no duplicate resolve; repeat with leader's client disconnecting during
   refresh (refresh still completes for waiter).
3. **Format mismatch**: refreshed `DirectStream` differs in length (and separate
   test itag/mime/lastModified); assert no swap committed, client socket closes
   without receiving mismatched bytes, `ProxyEvent::RestartRequired` emitted
   with fresh stream, and subsequent requests do not use new URL in old proxy.
4. **Expiry/proactive refresh**: source `expires_at` in past/future within
   margin; assert old URL not requested and new URL used; inject time or
   construct expiry relative to `SystemTime::now()` without sleeps >300s by
   testing margin predicate/refresher directly.
5. **Budget/loop prevention**: refreshed URL also returns 403; assert resolver
   called at most planned stages (1 cached + optional 1 forced session), then
   connection closes; further ranges/prefetch do not trigger more resolver
   calls; assert request count bounded.
6. **429 backoff no resolver**: mock returns 429 with/without `Retry-After`
   then 206; assert resolver calls == 0, bounded request attempts and delayed
   retry; persistent 429 returns typed failure without storm.
7. **403/410 initial first chunk**: triggers refresh before headers; if success
   client sees normal 206; if failure client gets 502 (before headers) or
   closes (after headers) and controller event emitted.
8. **Content-Range violation after swap**: new URL returns wrong start/end/total
   or 200 at non-zero range; treated as fatal mismatch/range violation, never
   written to client.
9. **Proxy drop cancellation**: start connection/prefetch blocked on slow mock
   (or gated refresh), drop `StreamProxy`; assert no further upstream requests
   after cancellation and task exits (use timeout).
10. **Single-flight session cache**: abstract fetch function or test the
    coordinator state machine with a fake async provider/gate; N concurrent
    `cached_player_session(false)` on empty/stale cache issue exactly one
    homepage fetch and all callers receive same session/error; `force_refresh`
    joins existing flight and doesn't double-fetch; failure leaves old cache
    intact.

### 9.3 Integration-ish controller tests

- Fake mpv script that opens the IPC socket, logs `time-pos`, and exits on
  `quit`; verify `RestartRequired` causes IPC quit, position read, new proxy
  launch with `--start=<pos>` and fresh URLs, and no old progress tracker
  overwrite. This can live under `/tmp/opencode/refresh/` as a manual harness
  like earlier `05` tests; do not commit signed URLs. For real live validation,
  use one short public video and no retry flood; never loop 403s against
  YouTube.

---

## 10. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Strict matching rejects valid refresh (missing `contentLength`/`lastModified`, client response shape change) | Probe new URL when length missing; treat only core itag+mime+effective total as mandatory, lastModified/audio identity lenient when absent; log/return mismatch reason; fallback restart preserves position |
| Refresh triggers YouTube bot checks / rate limits | Pinned single client, max 1 player request per refresh stage, session single-flight, per-playback budget, 429 cooldown/no resolver call, no profile rotation on refresh, fallback yt-dlp instead of looping |
| Concurrent prefetch requests stampede on expiry | Generation snapshot + single-flight coordinator + waiters reuse outcome; each range retries once; pre-check generation avoids stale work |
| Format change after targeted position causes off-by-layout A/V | Never swap if identity differs; terminate all old sockets; restart new mpv process with fresh proxy at captured position; validate 206 ranges |
| mpv stays open at EOF (`keep-open=yes`) or silently plays on audio failure | Explicit proxy event to controller; IPC quit/restart with timeout; startup/audio log checks already exist; surface errors |
| Position lost/stale during restart | Shared IPC state (single IPC session), query/read latest `time-pos` before quit, explicit in-memory resume independent of 30 s resume-file threshold, update progress before kill, cap near-end restarts |
| Tasks outlive proxy / leak requests/ports | Shutdown watch token, track child tasks in `JoinSet`, cancel in-flight upstream reads/sleeps with select, abort refresh flight on drop |
| Signed URLs leak in logs/UI | Never include URL/query in error strings/events/logs; show statuses/classifications only; tests never snapshot URL |
| Downloads break on format change | Same-layout transparent swap; mismatch returns error for ffmpeg; document retry-whole-download; guard passthrough HLS download |
| Live HLS out of scope surprise | Explicit passthrough branch skips refresh; document limitation/future manifest proxy |

## 11. Open questions to verify before implementing

- Does `lastModified`/`contentLength` stay stable across fresh signed URL
  resolutions for the same itag/client over a >6 h gap (or between VISIONOS and
  fallback)? Probe manually later with a controlled mock/live test, not a loop.
- For a refreshed same-itag response, does googlevideo rebind session/visitor
  and IP automatically with the cached session, or is a homepage session refresh
  usually required after a long pause/IP change? Our staged forced-session
  retry covers both, but live verification should inform whether forced stage
  should be default on 403.
- Does mpv with `keep-open=yes` block on proxy socket close or stay open waiting
  for user? Controller event + IPC quit removes reliance on this behavior;
  verify with a short local mock stream.
- Required IPC socket/quit behavior for unanimated mpv and user-configured
  scripts (`save-position-on-quit=no` already set) — test on both animated and
  unanimated configs.
- Whether additions should surface in `vidi.conf` (e.g. refresh margin/max
  attempts) or stay internal constants initially. Recommendation: internal
  constants first, config later only if users need offline/very long playback.

---

## 12. Artifacts

No temp scripts/artifacts were created for this document; reviewed files were
only read and this document was added under `docs/innertube-research/`.
Future mock-server/fake-mpv harnesses for the test plan go under
`/tmp/opencode/refresh/` to match the existing `/tmp/opencode/proxy/` research
convention.
