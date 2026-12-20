# 05 — Stream proxy and mpv integration (v0.6.11-experimental)

Research + documentation only. No source files, git state, or commits were changed.
Temp harnesses/benchmarks live under `/tmp/opencode/proxy/`.

This document describes the direct-YouTube path introduced in `9f92bc9`
(`Play YouTube directly without yt-dlp`): InnerTube resolution → local Range
proxy (`src/stream_proxy.rs`) → `mpv` (`--audio-file`, external audio).

Sections separate **verified** observations (source read, local experiments) from
**recommendations**.

---

## 1. Architecture overview

### Current flow (YouTube "Watch")

```
events/actions.rs :: watch_video
  ├─ resolve_direct_stream(video_id, quality)     [innertube.rs]
  │    wrapped in player::while_buffering(...)
  ├─ mark_tui_suspended()
  └─ attempt_watch_direct (up to 2 attempts)
       ├─ StreamProxy::start(stream)              [stream_proxy.rs]
       │    └─ bind 127.0.0.1:0, serve /video and /audio
       ├─ mpv_direct_watch_args(proxy urls, title) [player.rs]
       │    + --log-file, --start, optional --input-ipc-server
       ├─ progress::track(socket, video_id) spawned [progress.rs]
       ├─ launch_player_status_watched(...)        [player.rs]
       │    ├─ ensure_mpv_ipc_arg (uses existing socket if present)
       │    ├─ spawn mpv (process_group(0), stdio null)
       │    ├─ watch_startup_log(log) in background
       │    ├─ spawn_ipc_session(socket) for animation
       │    └─ run_now_playing: inline TUI animation + key→IPC bridge
       ├─ drop(proxy)
       └─ read/delete mpv log; return (exit status, log)
  ├─ retry once if should_retry_playback(log) (re-resolves stream)
  ├─ if direct never ran: yt-dlp + mpv path (2× primary + fallback client)
  └─ playback_error_summary(log) → app status bar
```

Key touchpoints:

| Area | File / lines |
|---|---|
| Proxy constants / struct / drop | `src/stream_proxy.rs:11-25` |
| Proxy startup, probe, listener | `src/stream_proxy.rs:45-178` |
| HTTP request parsing / routing | `src/stream_proxy.rs:180-227` |
| Range parsing | `src/stream_proxy.rs:497-525` |
| Chunk streaming + prefetch | `src/stream_proxy.rs:271-318`, `321-416`, `418-495` |
| Direct stream struct + parser | `src/innertube.rs:39-48`, `309-427` |
| Direct resolver / clients | `src/innertube.rs:50-80`, `510-546` |
| Direct watch attempt + retry loop | `src/events/actions.rs:53-148` |
| mpv args (direct + yt-dlp) | `src/player.rs:849-873` |
| Buffering screen | `src/player.rs:351-407` |
| Player spawn + IPC + animation | `src/player.rs:452-616` |
| Startup log watcher | `src/player.rs:624-723` |
| Error summary / retry classifier | `src/player.rs:725-748`, `958-990` |
| Progress IPC + resume storage | `src/progress.rs:44-131`, `134-262` |
| TUI clear on return | `src/main.rs:250-254` |

### Verified facts about what direct path skips

- `resolve_direct_stream` uses fixed profiles `VISIONOS` then `IOS_PRODUCER`
  (`innertube.rs:57-69`, `526`). It ignores `YTDLP_CLIENT` from `vidi.conf`.
- `parse_direct_stream` keeps only **best** video and **best** audio URL,
  content types and lengths. It discards itags, codecs (only checks `video/` /
  `audio/` mime prefix), captions, multiple audio tracks and any DRM/cipher
  info. `audio_url` is typed `Option<String>` but the parser always requires an
  adaptive audio format (`innertube.rs:376-427`). A muxed-only video would fail
  with "no playable audio format".
- Direct playback passes **no SponsorBlock arguments** (`attempt_watch_direct`
  only adds log/start/IPC) and **no `--ytdl-format` / codec preference**.
- `mpv_direct_watch_args` hardcodes executable `"mpv"`; the configured
  `PLAYER` (`vidi.conf` / `config.rs:6`, `29-30`) is ignored once a direct stream
  resolves. `check_dependencies` still checks the configured player.
- `mpv_direct_watch_args` also passes `--force-media-title=<title>` and
  `--script-opts-append=mpris-title=<title>`. Title is one argv element so
  spaces/`=` are safe; note script-opts is comma-separated, so a comma in the
  title may split that option (existing test `mpv_args_title_with_comma`
  currently expects the raw comma; flagged as unverified edge).

---

## 2. Current stream proxy design

### 2.1 Startup and source probing

- `StreamProxy::start` (`stream_proxy.rs:120-165`) creates a reqwest client:
  `.http1_only()`, `.pool_max_idle_per_host(0)`, 10 s connect timeout,
  **30 s total request timeout**.
- `source_for` uses lengths already present in the InnerTube response
  (`DirectStream.video_length` / `audio_length`) and only calls `probe_source`
  when a length is `None` (`97-117`). Probe sends `Range: bytes=0-0` with the
  profile UA, accepts any 2xx, takes type before `;`, and parses total from
  `Content-Range` or falls back to `Content-Length`. (If a server omitted
  `Content-Range` on a real 206, `Content-Length` would be 1 — an edge bug.)
- Video and audio are probed sequentially if both lack lengths.
- Listener binds `127.0.0.1:0`; URLs are `http://<addr>/video` and `/audio`.
  `StreamProxy` stores only `video_url`, `audio_url` and the serve task's
  `AbortHandle`; `Drop` aborts only that serve task (`21-25`).

### 2.2 Request handling (`handle_connection`, `180-319`)

- Reads up to 16 KiB looking for `\r\n\r\n`; no timeout while reading headers.
- Extracts first token method, second path, first `Range` header.
- Routing is `path.starts_with("/video")` / `starts_with("/audio")`
  (`214-227`). **Verified bug:** `/video/audio` and `/videoXYZ` both serve the
  video; `/video/audio` was tested and returned video bytes. Query ignored.
- Method is only checked for `HEAD` after headers/status/path handling; `POST`,
  `PUT`, etc. with a valid path get a normal video response (`POST /video`
  verified 206). Not parsed: HTTP version, request body draining.
- Missing Range → 200 with full length; Range present → 206 with
  `Content-Range`; invalid Range → 416 with `Content-Range: bytes */total`.
  Always `Accept-Ranges: bytes`, `Connection: close`; no `Date`, no CORS,
  no auth.
- `parse_range` (`497-525`) supports `bytes=a-b`, `bytes=a-`, `bytes=-n`
  (suffix; translated to explicit range), clamps end to `total-1`, rejects
  `start >= total`, zero suffix, reverse ranges, non-`bytes=` units
  (case-sensitive `bytes=`), extra junk via parse failure. Multiple ranges:
  first one only. `suffix` and small ranges work correctly through the proxy.

Verified proxy response behavior against the live googlevideo source and
synthetic upstream:

| Request | Verified result |
|---|---|
| `HEAD /video` | 200, `Content-Length: 433081` (total) |
| `GET Range: bytes=0-0` | 206, length 1, `Content-Range: bytes 0-0/433081` |
| `GET Range: bytes=-100` | 206, length 100, `Content-Range: bytes 432981-433080/433081` |
| `GET Range: bytes=0-9,20-29` | 206, only first range (`0-9`) |
| `GET Range: bytes=500000-` | 416, `Content-Range: bytes */433081` |
| `Range: Bytes=0-9` | 416 (case-sensitive unit) |
| `GET /video/audio`, `/videoXYZ` | serves video (routing bug) |
| `POST /video` | serves video with 206 (method not validated) |
| Header without final CRLF | server waits indefinitely (no header timeout) |

### 2.3 Chunking / prefetch / concurrency model

Constants (`stream_proxy.rs:11-13`):
`FIRST_CHUNK_SIZE = 256 KiB`, `CHUNK_SIZE = 1 MiB`, `PREFETCH = 4`.

Per HTTP connection:

1. Proxy sends response headers with full `Content-Length` immediately.
2. The first range (`start .. start+256 KiB`, clipped) is streamed
   synchronously by `stream_chunk_to_socket` directly to the client socket
   (`271-277`).
3. Only **after the first chunk has completely finished** does it spawn up to
   4 `spawn_chunk_stream` tasks for 1 MiB aligned chunks (`278-290`).
   Each task uses its own reqwest request (`Connection: close`, fresh TLS).
4. It pops chunks in order; for each chunk it writes queued `Vec<u8>` pieces
   to the socket, checking total `received >= needed`; on an error message it
   returns `Ok(())`, closing the socket mid-body (`291-317`).
5. When a chunk is consumed, it refills one prefetched chunk (`312-316`).

Verified synthetic request counts: 2 MiB/8 MiB files with defaults produce
3 and 9 upstream requests respectively (`ceil((size - 256KiB)/1MiB) + 1`).
Video and audio are independent proxy connections, each with their own
4-deep prefetch: concurrently downloading both tracks showed `max_active = 7`
simultaneous upstream requests in the synthetic harness (theoretical max 8
prefetch + active stream).

Each prefetch task sends **every reqwest network chunk** as its own `Vec<u8>`
through an **unbounded** `mpsc` channel (`336-416`), not a bounded channel or
coalesced buffer. If the client stops reading, up to `PREFETCH × CHUNK_SIZE`
bytes per active connection are buffered (≈4 MiB per track at defaults; grows
with any chunk-size/prefetch tuning). Detached chunk tasks are not owned or
aborted by the connection (`tokio::spawn` at `330`); they exit when their next
`tx.send` finds the receiver dropped, or after their request times out.

### 2.4 Retries and error paths

`stream_chunk_to_channel` (`336-416`) and `stream_chunk_to_socket` (`418-495`)
share the same retry loop:

- Non-success HTTP status (including 200? no: `is_success()` accepts **any**
  2xx, including 200 where 206 was requested) is retried up to 4 attempts total
  with a flat 100 ms sleep. Status is **not** classified (403/410 expiry treated
  like transient 5xx).
- Network/request errors retried 4 times, 100 ms flat.
- Mid-body read error: counts as retry only on fourth failure; retries resume
  from current `pos` with a new `Range: bytes=pos-end` request.
- Clean early EOF: if `pos == before` counts as retry; if it advanced, the outer
  loop simply issues another request from new `pos` (verified with synthetic
  clean truncation). It never verifies `Content-Range` or expected byte count
  against returned data beyond capping writes to `end`.
- Final error behavior: first chunk path returns `Err` and handler just returns
  `Ok(())` (connection dropped, headers already sent). Prefetched chunk sends
  `Err(String)` to channel, consumer returns `Ok(())` dropping connection.
  **No HTTP error status can reach mpv** once 206 headers were already sent.
- **Verified bug — upstream ignoring Range:** if a server answers a Range
  request with `200 OK` and the whole body from byte 0, the proxy writes bytes
  from offset 0 while declaring `Content-Range: bytes N-...`. Synthetic test:
  client asked `bytes=100-199`, received bytes `0-99` of the file with a
  `Content-Range: bytes 100-199/...` header. Silent corruption.
- **Verified retry amplification:** synthetic upstream always returning 403:
  one proxy request generated 4 upstream requests (100 ms spacing) then a
  truncated 206 body. When driven by mpv, libcurl retried the partial file 5
  times (`Transferred a partial file, retrying (#1..#5) from 0`) so mpv caused
  **24 upstream requests** in ~2 s (observed via server stats). With
  `--ytdl=no` mpv exited in 2.24 s; without it, mpv's `ytdl_hook` fallback ran
  `yt-dlp -J ... http://127.0.0.1:PORT/video` (Generic extractor) before
  eventually failing with `Failed to recognize file format.` / `Exiting...
  (Errors when loading file)`, total ~3.93 s.

Verified synthetic edge results:

| Scenario | Observed |
|---|---|
| Upstream `200` ignoring Range | Silent offset-0 corruption (above) |
| Upstream clean close after 50KB of expected 256KB | 4 upstream requests, 200,000 bytes from upstream, client got 196,608 then connection broke (`IncompleteRead`) |
| Upstream always 403 | 4 upstream requests; client received 206 headers + empty body, then broken connection |
| Client disconnect mid-transfer | handler write fails → returns; prefetch tasks see channel closed on next chunk send and stop (upstream server active decremented). Detached tasks can linger up to connect timeout if still connecting. |

### 2.5 Cancellation / lifecycle / security

- `StreamProxy::drop` aborts the **listener task only**. Connection handler
  tasks and their `spawn_chunk_stream` tasks are detached; existing connections
  are not cancelled and survive proxy drop until socket writes fail or streams
  finish. With normal playback `mpv` has already exited before drop.
- On client disconnect/seek close, write errors terminate the handler and
  prefetch tasks stop on the next chunk send. No explicit `JoinSet`/task abort
  or connection counter exists.
- No connection limit, no request-rate limit, no idle/read timeout after
  headers, no body write timeout. A slow reader can hold a handler task and
  upstream stream open indefinitely; a local client opening many sockets can
  spawn unbounded tasks and upstream connections.
- No authentication on the localhost proxy. Random ephemeral port is the only
  secret; any local process can discover it via `/proc/net/tcp` or probing and
  consume the stream/bandwidth; a webpage can issue no-cors GETs to localhost
  (response unreadable cross-origin, but traffic still flows). Since URLs are
  fixed signed sources this is not a general SSRF, but it is an open local
  bandwidth/traffic endpoint. Path routing bug makes `/video/...` paths also
  accessible.
- `Content-Type` is taken from InnerTube metadata (controlled upstream) and
  written directly into a response header; should reject CR/LF. No response
  header injection from client input is possible (client only supplies Range).
- The `serve` accept loop exits permanently on any accept error
  (`168-178`), but since `abort` handles drop this is minor.

---

## 3. Benchmarks

All measurements were local and small-scale to avoid hammering YouTube.
Artifacts: `/tmp/opencode/proxy/{harness,upstream.py,bench_chunks.py,edge_tests.py,drive.py}`.
The harness is a copy of `src/stream_proxy.rs` with constants exposed via
environment (`CHUNK`, `FIRST_CHUNK`, `PREFETCH`) and defaults unchanged.
Synthetic upstream is a threaded Python HTTP server serving deterministic bytes
with Range support, configurable per-request RTT sleep before headers and
per-connection transmit pacing in 32 KiB writes.

Limitations: no real TLS handshake (RTT models connection setup), Python
server/GIL overhead, no YouTube-specific throttling/burst algorithm. Use for
relative architecture comparisons, not absolute predictions.

### 3.1 Chunk size / prefetch / first chunk (synthetic)

Settings common: 8 MiB stream, 1 MiB/s per upstream connection, 80 ms RTT,
Range `bytes=0-`, default otherwise. One run each (default repeated twice,
variation <1%).

| Config | Total time | Effective MiB/s | Upstream reqs | Max active |
|---|---|---|---|---|
| `CHUNK=256K` | 2.73 s | 2.93 | 32 | 4 |
| `CHUNK=512K` | 2.51 s | 3.18 | 17 | 4 |
| `CHUNK=1024K` (default) | 2.43 s | 3.29 | 9 | 4 |
| `CHUNK=2048K` | 2.39 s | 3.35 | 5 | 4 |
| `CHUNK=4096K` | 4.38 s | 1.83 | 3 | 2 |
| `PREFETCH=1` (1M chunks) | 8.47 s | 0.94 | 9 | 1 |
| `PREFETCH=2` | 4.51 s | 1.77 | 9 | 2 |
| `PREFETCH=4` (default) | 2.43 s | 3.30 | 9 | 4 |
| `PREFETCH=8` | 2.39 s | 3.34 | 9 | 7 |
| `FIRST_CHUNK=64K` | 2.23 s | 3.59 | 9 | 4 |
| `FIRST_CHUNK=256K` | 2.41 s | 3.31 | 9 | 4 |
| `FIRST_CHUNK=1024K` | 3.16 s | 2.53 | 8 | 4 |

Observations:

- With a per-connection cap, throughput scales close to linearly with prefetch
  depth (1→4): 0.94 → 3.30 MiB/s. Depth 8 adds nothing for 8 MiB/1M chunks
  because there are only 8 chunks; it does open more simultaneous connections
  (max 7), which is relevant for YouTube per-connection throttling and local
  connection pressure.
- Smaller chunks (256K) lose on per-request RTT/handshake overhead (32 vs 9
  requests); very large chunks (4M) suffer head-of-line blocking because the
  consumer waits for a full 4M chunk before the queue refills, only 2 active
  connections, throughput collapses.
- The first chunk is streamed synchronously before prefetch starts. Reducing it
  to 64K improved total model time by 0.18 s (and earlier pipeline start);
  increasing to 1M hurt by 0.75 s. TTFB to the client was unaffected (~115 ms
  ≈ RTT) because first-chunk bytes are streamed as they arrive; the cost is
  the delay before parallel prefetch begins.
- Concurrent video + audio (8 MiB each, defaults): video 2.42 s, audio 3.47 s,
  wall 3.47 s, 18 upstream requests total, max active 7. Each track gets its
  own 4-deep prefetch with no global cap; audio (typically tiny bitrate) still
  opens the same number of connections and competes with video. Total wall
  time increased from 2.42 s single to 3.47 s for two tracks in this Python
  model (partly server CPU/GIL; qualitatively shows no prioritization).

### 3.2 One real googlevideo sample

Resolved once via the same InnerTube VISIONOS request flow (Python replica in
`resolve.py`) for a short 19 s video:

- `video`: itag 133, mime `video/mp4; codecs="avc1.4D400C"`, length 433,081 B.
- `audio`: itag 140, mime `audio/mp4; codecs="mp4a.40.2"`, length 309,288 B.
- Signed URL query contained `expire` with ~21,157 s remaining (~5 h 52 m);
  serve response `Cache-Control: private, max-age=21120`.
- Range requests returned `206` with correct `Content-Range`/`Content-Length`,
  `Accept-Ranges: bytes`, `Server: gvs 1.0`.
- For this URL, omitting the User-Agent or sending `curl/8` still returned 206
  on a `bytes=0-0` probe. UA was not enforced here; keep sending the profile
  UA anyway because signing/client policies may differ by URL.
- Googlevideo itself returned `416` for suffix `Range: bytes=-1024`; the proxy
  translates suffix ranges to explicit ranges so proxy clients are fine.
- End-to-end proxy fetch of video (433 kB): ~0.20–0.23 s (~1.9 MiB/s) vs direct
  ranged fetch ~0.16–0.18 s (~2.6 MiB/s) in that short noisy sample; proxy
  added roughly 40 ms (two upstream requests: 256K + remaining 171K, handshake
  serialized after first chunk). Too small/noisy for throughput conclusions.
- One full non-Range GET of the 433 kB file took ~11 s on this link/sample
  (vs ~0.2 s for ranged requests), reinforcing that Range requests are the
  right path for googlevideo; not enough data to attribute the cause.
- A second video ID resolved with direct InnerTube returned
  `LOGIN_REQUIRED: Sign in to confirm you're not a bot` for the VISIONOS
  profile at that moment, so direct resolution can still hit bot checks and
  must fall back (the app falls back to yt-dlp when resolution fails).

**Tuning implication (recommendation, not yet code):** defaults are near a
reasonable sweet spot for the modeled throttled case, but `FIRST_CHUNK=128K`
and spawning prefetch tasks *before* streaming the first chunk would cut the
pipeline bubble without increasing steady-state requests much. Chunk 1–2 MiB
with prefetch 4–6 is better than 256K/4M; guard memory and add a cap on
concurrent upstream requests across video+audio. Measure on real YouTube with
larger files before changing constants.

---

## 4. URL expiry and refresh

### Verified behavior

- `DirectStream` holds one signed URL per track, profile UA, content type and
  optional length; it does not retain the video id, quality, or itag. The proxy
  holds `Arc<Sources>` with immutable `Source { url, user_agent, total,
  content_type }` (`stream_proxy.rs:27-39`).
- `StreamProxy::start` is called after `resolve_direct_stream`; it has no way
  to re-resolve on its own (no video id/quality passed in).
- `resolve_direct_stream` (`innertube.rs:510-546`) tries up to 3 fresh session
  rounds, each with `VISIONOS` then `IOS_PRODUCER`, sleeping 150 ms between
  rounds; permanent playability errors are not distinguished (all error types
  retried). Session cache TTL is 300 s.
- On a googlevideo 403/410 mid-stream, the proxy's chunk loop retries the same
  expired URL 4× with 100 ms wait per chunk request; with prefetch, multiple
  chunks can each do this concurrently; then it closes the client connection
  mid-body. MPV/libcurl additionally retries partial transfers 5× (see §2.4).
- In `watch_video`, direct playback has at most 2 `attempt_watch_direct` tries.
  Each attempt calls `resolve_direct_stream` first, so a retry gets fresh URLs,
  but `resume` is the value captured before the first attempt (`actions.rs:85-
  89`, `97-108`), not the latest position. A mid-stream failure (pause past
  expiry, video longer than ~6 h) restarts from the old resume point or 0.
  After both direct attempts fail, there is **no yt-dlp fallback** because
  `direct_used` is true (`118` skips fallback).
- Paused mpv stops reading the socket. The first-chunk path uses a single
  reqwest response with a 30 s **total** timeout; if the socket write blocks
  >30 s during that first 256 KiB (e.g. paused right after start), the request
  times out and closes the connection. Later chunks are prefetched into
  unbounded channels, so a long pause mostly blocks the write loop rather than
  the already-started prefetch requests; once a new chunk needs fetching, the
  same 30 s total timeout applies per chunk (a slow connection <~280 kbit/s
  for a 1 MiB chunk also times out).
- mpv itself does not know about expiry; it only sees localhost.

### Recommendations

1. **Classify permanent upstream statuses**: 401/403/410 should not do 4×100 ms
   retries per chunk. Treat 403/410 as "signed URL expired/invalid" once per
   source (single-flight refresh), not a transient network retry.
2. **Pass identity to proxy**: store `video_id`, quality, selected itag/codec
   and lengths in `StreamProxy` when starting. On refresh call
   `resolve_direct_stream` again (ideally with the same itag pinned so byte
   offsets are identical; add itag to `DirectStream`/`Source`). Verify refreshed
   `total`/itag/mime match; if they match, swap URLs in an `ArcSwap`/RwLock
   `Source` shared by in-flight and future chunk tasks; only retry the failed
   range once with the new URL. If length/format changed, fail cleanly and let
   mpv restart.
3. **Proactive refresh** before `expire` (parse query param, refresh ~2–5 min
   early) and on first 403/410. Keep per-source refresh generation counter to
   avoid concurrent refresh storms.
4. **Do not lose playback position on direct retry**: before `attempt_watch_direct`
   retry, query the latest `PlaybackState`/progress entry and pass that as
   `--start` (or send mpv `seek`/restart via IPC); do not reuse the initial
   resume. Also fall back to yt-dlp if direct attempts are exhausted (or at
   least if resolve succeeds but playback fails with a non-permanent error).
5. Use `--ytdl=no` for direct mpv launches to avoid `ytdl_hook` calling yt-dlp's
   Generic extractor on localhost failure (verified; removes ~1.7 s and extra
   traffic). Also consider limiting libcurl's partial-file retry storm.
6. `while_buffering` covers only resolution, not proxy startup/probing (which
   can perform up to two 20 s probe requests sequentially if lengths are
   missing). Move proxy startup inside the buffering future or make probes
   concurrent, and allow key cancellation.

---

## 5. mpv integration

### 5.1 Arguments actually passed

`mpv_direct_watch_args(video_url, audio_url, title)` (`player.rs:861-873`):

```
mpv
[--force-media-title=<title>]
[--script-opts-append=mpris-title=<title>]
[--audio-file=<audio_url>]
--msg-level=ffmpeg=error
<video_url>
```

Then `attempt_watch_direct` adds:

```
--log-file=<cache>/vidi/mpv-<pid>-<nanos>.log  (in youtube cache dir)
[--start=<resume as u64>]
[--input-ipc-server=<socket>] (if watch_progress enabled)
```

Because mpv reads the user's `~/.config/mpv/mpv.conf` in addition to CLI
arguments, the effective config includes everything in §5.6.

### 5.2 `--audio-file` behavior (verified with local files and through proxy)

- mpv loads the HTTP URL as an external audio track: log shows
  `● Audio --aid=1 'audio' (aac ...)[external]`. Video and audio demuxers are
  separate; both receive seeks.
- `--start=5 --end=8` through the proxy worked: both tracks loaded, hr-seek to
  5.0, `playback restart complete @ 5.000000, audio=playing,
  video=playing`, exited normally at end.
- EOF behavior is **max of the two streams**:
  - 2 s audio + 5 s video: audio EOF at ~1.75 s, video continues to ~5.03 s,
    mpv exits 0 at end of video.
  - 8 s audio + 5 s video: video reaches EOF ~5 s (repeated `video EOF` debug
    lines), audio keeps playing to ~7.97 s, mpv exits 0 at end of audio.
- **Critical verified failure mode:** if the audio URL fails to open (403 /
  connection error), mpv logs `Failed to open http://.../audio`, does **not**
  select an audio track, plays video silently to EOF and exits with status 0.
  The log has `playback restart complete @..., audio=eof, video=playing` but
  no `● Audio` line and no `AO:` line in our test. `watch_video` sees
  `status.success() == true`, so it neither retries nor shows an error.
- `--audio-file` track has no language/title metadata (label is `'audio'` /
  URL basename); adding multiple tracks is possible at mpv level but proxy only
  exposes one `/audio`.

### 5.3 IPC, progress and resume

- `ensure_mpv_ipc_arg` (`player.rs:142-155`) finds or appends
  `--input-ipc-server=`. When `watch_progress` is on, `actions.rs` already adds
  the socket and spawns `progress::track(socket, video_id)`; then
  `launch_player_status_watched` calls `ensure_mpv_ipc_arg` (returns existing
  socket) and spawns **a second** `spawn_ipc_session` for animation. Both
  sessions connect to the same socket and poll properties (~400 ms loop +
  400 ms sleep floor); mpv supports multiple IPC clients (observed no failure
  in normal usage), but there is redundant polling and socket cleanup race —
  both remove the socket path on exit.
- `progress::track` writes `watch_progress.json` every 2 s while `position` is
  Some, removing the entry once `position/duration >= 0.90`. Resume is
  discarded if <30 s or >=90%; `--start` truncates to whole seconds.
- On a fast exit/failure, the IPC session retries connect every 500 ms for
  30 tries (15 s) before setting `finished`; `track` sleeps 2 s per loop and
  only breaks after `finished`. This can leave background tasks briefly after
  playback ends. Because user config has `keep-open=yes`, at natural EOF MPV
  stays open instead of exiting; progress writes then run every 2 s while the
  position is at the end (entry is removed each time, still rewriting the JSON
  map each time).
- Direct retry uses the stale initial `resume` value (see §4).

### 5.4 Buffering screen / now-playing animation

- `while_buffering` (`player.rs:351-407`) wraps only
  `resolve_direct_stream`. It renders `now_playing_lines` with synthetic state
  `connected: true, position: None` → "Buffering…", hides cursor, redraws
  changed lines every 100 ms, clears/marks `prev_size` on resize, shows cursor
  on return.
- It does **not** read/cancel on keystrokes: a key pressed during resolution
  is queued and then consumed by `run_now_playing` (e.g. `q` immediately quits
  after mpv starts) or by main menu later. Resolution worst case is long
  (multiple 20 s HTTP timeouts × profiles × attempts). No progress/error detail
  is shown during buffering.
- `run_now_playing` (`452-551`) is an inline animation loop (not leaving the
  alternate screen) using the same drawing logic; it polls crossterm events
  synchronously with 100 ms timeout inside async code, forwards playback keys
  via IPC channel, and escalates quit: IPC `quit` → after 2 s SIGTERM to
  process group → after 4 s SIGKILL. `process_group(0)` is set for animated
  players (`581-585`). Unanimated path (`launch_external_status_watched`)
  leaves alternate screen/raw mode, spawns with inherited stdio, and uses a
  single PID SIGTERM (not group) on startup watcher failure; streamlink child
  mpv could survive if only streamlink is signalled.
- After playback returns, `TUI_SUSPENDED` is set; main loop clears terminal and
  kitty image state (`main.rs:250-254`). In animated mode cursor is shown with
  `Show` but alternate screen is never left, so this clear is what erases the
  now-playing frame. If `run_now_playing` returns an error via `?` (e.g.
  terminal poll/write error, `try_wait` error), the mpv child is not killed and
  proxy would be dropped when `attempt_watch_direct` returns — mpv could be
  left running against a dead proxy. Spawn failures are swallowed by
  `let Ok(...) = attempt_watch_direct` in `watch_video`, so a missing mpv
  binary produces no error status message.
- `now_playing_lines` status logic: `"Buffering…"` only if
  `connected && position.is_none()`; before IPC connects it shows
  "NOW PLAYING" even though not playing yet (minor visual flicker); spinner
  animates using wall time; paused freezes equalizer (`anim_ms` not advanced in
  `run_now_playing`, yes in while_buffering always advances).

### 5.5 Startup watcher and error parsing

- `StartupLogScan` / `watch_startup_log` (`player.rs:624-723`) polls the mpv
  log file for up to 20 s. `Healthy` on `][cplayer] AO: ` or restart complete
  with `audio=ready`. `RetryableFailure` on:
  - `][e][stream] Failed to open ` **and** line contains `googlevideo.com`;
  - after a `● Audio` line has been seen, restart complete with `audio=eof`
    and `video=playing|ready`.
- Direct-proxy playback breaks both paths: failures mention
  `http://127.0.0.1:<port>/audio` or `/video`, not `googlevideo.com`, so the
  watcher never triggers early termination/retry. Audio-file open failure
  never emits `● Audio` (and no `AO:`), so the `audio=eof` rule is disabled by
  `audio_track_selected == false`. Verified with a failing audio URL: mpv
  played silently and exited 0; the watcher would not catch it.
- The watcher reads log lines and skips lines >16 KiB (to ignore yt-dlp JSON);
  clean.
- `playback_error_summary` (`725-748`) scans backwards, ignores debug/verbose
  lines, returns first line containing "error"/"Failed to open"/"No video or
  audio streams selected", else falls back to "Exiting... (errors when loading
  file)". For a direct-proxy failure log the last meaningful lines were
  `Failed to recognize file format.` (does not match any needle) and
  `Exiting... (Errors when loading file)` (fallback), so the UI shows the
  generic exit line rather than the real cause. ytdl_hook's huge JSON line is
  skipped by `][d][` / line check.
- `should_retry_playback` (`985-990`) matched `Failed to recognize file
  format` (retryable) in the proxy-403 test; it does **not** match "partial
  file"/"curl" but mpv's final "Failed to recognize file format." usually
  present. Permanent list still works from old yt-dlp logs, but direct proxy
  never emits `googlevideo.com` or yt-dlp error strings, so direct permanent
  failures (e.g. expired signed URL after all retries) rely on generic mpv
  lines.

### 5.6 User mpv config interactions (`~/.config/mpv/mpv.conf`, scripts)

Verified contents of this machine's config:

- `vo=gpu-next`, `gpu-api=opengl`, `hwdec=auto-safe`,
  `hwdec-codecs=h264,hevc,vp9,vp8`: direct format selection ignores codec
  preferences and hardware capabilities. It ranks only `(height, fps, bitrate)`;
  it may pick AV1 when available/competitive (the user config's `ytdl-format`
  explicitly avoids `av01` and prefers VP9), or high-fps/high-bitrate streams.
  On a machine without AV1 hardware decode this can cause CPU-heavy software
  decode. Direct proxy does not pass `--hwdec`/codec overrides or honor mpv's
  `ytdl-format`.
- `cache=yes`, `demuxer-max-bytes=150MiB`, `demuxer-max-back-bytes=75MiB`:
  mpv may buffer large amounts ahead per demuxer; with video + external audio
  this adds memory pressure (proxy adds up to ~4 MiB prefetch per connection).
  Direct playback could pass smaller demuxer budgets or let mpv lazily fetch;
  currently no override.
- `keep-open=yes`: verified mpv stays open at EOF (process did not exit within
  4 s timeout; only quit when timeout killed it). Vidi's "playback finished"
  UX therefore depends on user pressing q; progress tracking continues while
  open at end.
- `save-position-on-quit=yes`: verified a hash-named watch-later entry is
  created for the localhost URL (test with `--watch-later-directory`). Because
  every `StreamProxy::start` uses a new random port, later sessions get a new
  URL hash and never match the old entry; entries accumulate in
  `~/.config/mpv/watch_later`. A rare port reuse could make mpv auto-resume a
  different video from stale watch_later data (same `/video` path + same port).
  Override `--save-position-on-quit=no` for direct sessions or include a unique
  per-session token/video-id in the URL path.
- `script-opts=ytdl_hook-try_ytdl_first=no`: ytdl_hook still loads and runs its
  `on_load` hook; on load failure it **did** invoke yt-dlp Generic extractor on
  the localhost proxy URL in our test despite `try_ytdl_first=no` (that option
  only affects YouTube URLs / first try). Pass `--ytdl=no` for direct playback.
- Installed scripts:
  - `sponsorblock.lua` derives the YouTube ID from `mpv.path` patterns or
    `http-header-fields` Referer (`/watch?...v=`, youtu.be, youtube.com/v/...).
    The local proxy URL matches none → script is a no-op. Vidi also does not
    add its `--ytdl-raw-options-append=sponsorblock-mark=...` args on the
    direct path, so SponsorBlock is completely unavailable in direct playback.
  - `youtube-quality.lua` operates on `ytdl-format`/youtube-dl; irrelevant for
    local proxy URLs and may spawn youtube-dl if invoked by the user.
  - `thumbfast.lua` has `network=no` in `script-opts/thumbfast.conf`, so no
    thumbnails on HTTP playback by default either way.
  - `uosc` is loaded as a user script; it operates on mpv UI, not URLs.
- `--force-media-title` overrides the displayed/watch_later title with the
  vidi title; good. `--script-opts-append=mpris-title=...` is harmless if mpris
  script absent; comma-in-title caveat noted above.
- User-Agent: mpv never talks to googlevideo directly, so mpv's own UA does not
  matter. The proxy forwards the InnerTube profile UA. In our real sample,
  missing/wrong UA still got 206; keep profile UA for client consistency and
  future URLs.

### 5.7 Direct playback vs yt-dlp path gaps

- No SponsorBlock chapters/mark args.
- No quality codec preference; height cap only; no itag/container/fps
  selection UI; `quality_options()` values are height names.
- No multi-audio/subtitle/captions; no playlist/queue (queue/Play All still use
  yt-dlp path via `mpv_queue_args`/`mpv_watch_args`).
- No live HLS/DASH; `parse_direct_stream` requires `format.url` and `mime`
  starting `video/`/`audio/`, ignoring `hlsManifestUrl`/`dashManifestUrl` and
  formats with `signatureCipher` (no URL). Falls back to yt-dlp only if
  resolve fails; if resolve succeeds for some formats but selected ones fail,
  direct path never falls back.
- `YTDLP_CLIENT` config ignored for direct resolve; profiles hardcoded.
- Progress/retry position issue and silent-audio failure described above.

---

## 6. Feature opportunities (ranked by leverage)

1. **Robust direct playback contract**: audio-required handshake (fail/retry if
   audio track not selected), expiry refresh with source swap, exact path +
   token security, response status/range validation, current-position retry,
   direct→yt-dlp fallback. This makes direct mode production-reliable.
2. **Subtitles and multiple audio tracks**: InnerTube player response includes
   caption tracks (`captions.playerCaptionsTracklistRenderer.captionTracks`
   with baseUrl/languageCode) and audio formats with `audioTrack`
   (`id`, `displayName`, `audioIsDefault`). Expose `/subs/<lang>.vtt` (fetch
   timedtext with headers, or hand mpv the URL) and `/audio/<index>` sources;
   pass `--sub-file=`, `--audio-file=` per track, `--track-name`/`--alang` so
   users can switch. This is the biggest user-visible capability gap versus
   yt-dlp/mpv.
3. **SponsorBlock + chapters**: either keep chapter marking by parsing
   SponsorBlock API/chapter data into `--chapters-file` (no ytdl_hook needed),
   or set a Referer header (`--http-header-fields=Referer:
   https://www.youtube.com/watch?v=<id>`) and a `--script-opts` override so
   `sponsorblock.lua` recognizes the video; fetch segments in-vidi and skip via
   mpv IPC to avoid depending on user script/network. Also parse description
   timestamps/macroMarkers for chapters.
4. **Queue/playlist support**: design proxy around a registry of streams keyed
   by opaque ID (e.g. `/s/<token>/video`, `/s/<token>/audio`), resolve next
   item lazily, and hand mpv a playlist/EDL with `--audio-file` per item or
   restart mpv on item change. Current single `StreamProxy` per `watch_video`
   doesn't cover `Play All`/queue which still invoke yt-dlp per item.
5. **Live HLS/DASH and manifests**: handle `hlsManifestUrl`/`dashManifestUrl`
   (mpv/ffmpeg can consume DASH/HLS directly with proper headers; or proxy
   manifests/segments), and formats using `signatureCipher`/`url` absence.
   For live, direct resolver should report structured "live unsupported" so
   fallback happens deliberately.
6. **Adaptive bandwidth**: use proxy-observed throughput, mpv `cache`/`time-pos`
   and audio/video bitrate to choose prefetch depth/chunk size; prioritize
   audio track (it only needs a fraction of bytes; cap its prefetch by
   bitrate/byte budget); coalesce global upstream concurrency limit (e.g.
   semaphore) across both tracks; optionally reuse HTTP/2 connections and
   issue overlapping range requests on one connection (must test googlevideo
   H2 behavior per-connection throttling/burst).
7. **Faster startup/cache**: spawn prefetch before/while streaming first chunk;
   test `FIRST_CHUNK` 64–128 KiB, `CHUNK` 1–2 MiB; optional small on-disk/ram
   window? mpv already caches 150 MiB; avoid caching video to disk if not
   desired. Could fetch initialization segment (`moov`) quickly with a small
   range then let mpv parse; mpv currently opens with initial range, so modest
   first-chunk tuning is enough.
8. **mpv launch flags for direct mode**: `--ytdl=no` (verified saves delay and
   traffic on failure), `--save-position-on-quit=no`, optionally
   `--demuxer-max-bytes`/`--demuxer-back-bytes` budget, unique URL token path
   to avoid watch_later collisions; keep `--force-media-title`.
9. **Error UX/diagnostics**: have proxy report typed errors (status, URL
   expiry, length mismatch) back to `watch_video` so the status bar shows
   "stream URL expired / audio failed" instead of generic mpv exit; improve
   `playback_error_summary` patterns (`Failed to recognize`, `partial file`,
   `Failed to open http://127...`, audio missing); show in buffering screen
   resolution stage/attempt count and allow cancel.
10. **EDL/alternative approaches**: EDL can concatenate segments/skip ranges
    without proxying if signed URLs accept arbitrary ranges; but `--audio-file`
    already handles two-track muxing, and DASH manifest from InnerTube would
    give multi-audio/subtitle in one file if mpv's ffmpeg DASH demuxer can open
    it with headers. Proxy remains useful because it centralizes expired URL
    refresh and shields mpv from CDN connection limits.

---

## 7. Prioritized actionable proposals

### P0 — correctness/reliability bugs

1. **Restrict proxy HTTP surface** (`stream_proxy.rs:200-227`, `370-390`):
   exact path match (`url::Url`/split query; `/video`, `/audio`, maybe
   `/s/<token>/...`), allow only `GET`/`HEAD` (501/405 otherwise), include a
   random per-session token in URL path, validate `Content-Type` has no CR/LF,
   add a semaphore/connection limit, header-read timeout and per-write idle
   timeout. Add unit tests for routing (`/video/audio` must 404), methods,
   invalid/oversized/multi-range/empty-length.
2. **Validate upstream Range responses** (`stream_chunk_to_*`, `336-416`,
   `418-495`): require 206 with matching `Content-Range` start/end (allow 200
   only when `pos==0` and no Range was requested; for a Range request treat
   200 as fatal/misaligned), reject responses whose bytes diverge; fix probe
   fallback (don't interpret `Content-Length: 1` from a 206 as total).
3. **Fix direct audio failure and silent playback** (`actions.rs:53-82`,
   `player.rs:624-667`, `734-748`): make direct playback require audio track
   selection (watch log/proxy event); treat `status==0` with failed audio-file
   open as failure; extend `StartupLogScan` to recognize local proxy URLs /
   generic `Failed to open http://127.0.0.1:` and `audio=eof` without prior
   `● Audio` when an audio-file was requested; make proxy distinguish audio
   open error so vidi can retry before mpv plays silently.
4. **Stop retry amplification and handle URL expiry** (`stream_proxy.rs`
   retry loops, `innertube.rs:510-546`, `actions.rs:84-148`): classify
   401/403/410 as refresh terminal, single-flight re-resolve with video
   id/quality/itag, swap `Source` atomically, retry range once with same
   offsets after checking length/mime; don't run 4 retries per chunk on
   permanent errors; pass `--ytdl=no` to direct mpv; reduce libcurl partial
   retry behavior if controllable (`--stream-lavf-o`/`--stream-lavf-o` options
   to test); use current IPC/progress position on retry and fall back to
   yt-dlp if direct exhausted.
5. **Honor player config and SponsorBlock** (`player.rs:861-873`,
   `actions.rs:53-82`): use configured `PLAYER` (split args) or only enter
   direct path when player is mpv; pass SponsorBlock handling (either ytdlp
   args won't work on localhost—implement direct API/chapters or referer for
   mpv script); if direct fails launch non-mpv fallback; surface spawn errors
   instead of `let Ok(...) else break` swallowing them.

### P1 — performance/robustness

6. **Pipeline and buffer tuning** (`stream_proxy.rs:11-13`, `271-318`):
   spawn prefetch tasks immediately after headers rather than after first
   chunk completes; try `FIRST_CHUNK=128 KiB`, `CHUNK=1–2 MiB`, `PREFETCH=4–6`
   with a global upstream semaphore across tracks; replace unbounded channels
   and per-network-chunk `Vec` sends with bounded channel/`Bytes` or coalesced
   buffer, and `Arc<Source>` to avoid clone per chunk. Benchmark on real
   larger files with the methodology in §3.
7. **Task lifetime / cancellation / timeouts** (`stream_proxy.rs:21-25`,
   `146-178`, `318-334`; `player.rs:561-615`): track connection and prefetch
   tasks in a `JoinSet`/`TaskTracker` cancelled on client disconnect and on
   `StreamProxy` drop; abort upstream connections when proxy drops; replace
   reqwest's 30 s total timeout with connect/idle-read timeouts suitable for
   paused playback/slow links; ensure `run_now_playing` on error kills child
   process group; kill child on spawn error paths; clean listener task.
8. **mpv direct-mode flags and terminal UX** (`player.rs:861-873`,
   `351-407`, `452-551`): add `--ytdl=no`, `--save-position-on-quit=no`,
   possibly `--demuxer-max-bytes`/`--demuxer-max-back-bytes` override; unique
   URL token to avoid watch_later collisions; cancelable buffering screen
   (consume keys/Esc during resolve) and fix cursor/alt-screen restore; poll
   keys with nonblocking timeout to avoid blocking tokio worker; drain/ignore
   stale key events between buffering and playback; avoid double IPC session
   when progress tracking enabled (share one state/connection or let animation
   use progress state).
9. **Error reporting/retry classifier**: extend `playback_error_summary` and
   `RETRYABLE_FAILURES` patterns for proxy/mpv failure strings; classify
   muxed-only/no-audio, 403 expired URL, audio-file failure; show message
   before falling back; make `attempt_watch_direct` errors propagate.
10. **Robust stream parsing** (`innertube.rs:309-427`): store itag and client
    profile; prefer codecs compatible with decode/hwdec; support muxed video
    with audio (audio_url None) instead of requiring adaptive audio; expose
    resolution reasons/permanent vs transient errors; maybe try IOS_PRODUCER
    first on bot-check (or configurable `DIRECT_CLIENT`).

### P2 — features

11. Subtitles proxy endpoints + multiple audio tracks (`--sub-file`,
    `--audio-file` per track, track titles/lang); chapters parsing and
    SponsorBlock direct integration; queue/playlist stream registry; live
    HLS/DASH support or explicit fallback; adaptive prefetch based on playback
    state/throughput; HTTP/2 keep-alive exploration; optional OS-level cache/
    readahead if seeking backward latency matters.

---

## 8. Reproduction artifacts (temp only)

- `/tmp/opencode/proxy/harness/` — copy of `src/stream_proxy.rs` (constants
  env-tunable) with tiny CLI to start proxy for given URLs/lengths.
- `/tmp/opencode/proxy/upstream.py` — synthetic Range upstream (modes:
  range, ignore, truncate, status403; pacing/RTT/stats).
- `/tmp/opencode/proxy/resolve.py` — Python replica of InnerTube VISIONOS
  direct request used to get test URLs (one request; not part of repo).
- `/tmp/opencode/proxy/{bench_chunks.py,edge_tests.py,drive.py,rangesrv.py}` —
  benchmark and edge-case scripts.
- `/tmp/opencode/proxy/{*.log,stream.json}` — logs and the single signed URL
  payload used for the sample (contains IP-bound signed URLs; do not commit
  or share).

No repository files other than this document were created or modified.
