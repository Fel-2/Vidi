# 09 — Remaining parity and edge-case gaps after the direct-playback fixes

Research + documentation only. No source files, git state, or commits were changed.

Scope: working tree on top of `e937a4b` (v0.6.11) with the uncommitted
direct-playback changes present when this audit was written (`src/innertube.rs`,
`src/stream_proxy.rs`, `src/player.rs`, `src/events/actions.rs`,
`src/events/list.rs`, new `src/download.rs`, new `src/sponsorblock.rs`,
`README.md`). Line references below are to that working tree.

Legend:

- **[V]** verified by reading current code, or verified facts already recorded
  in docs 01–05 from the 2026-12-20 probes/local tests.
- **[P]** proposal / recommended change, not implemented.
- **[?]** unverified live behavior or an assumption that needs a controlled test.
- **Audit method:** static code read only. This pass made no network requests to
  YouTube or SponsorBlock and did not run the live player. Existing live
  observations are cited from docs 01–05. Temp workspace for future artifacts:
  `/tmp/opencode/edge/`.

The current tree already fixed several items from docs 01–05: typed
`ResolveError`, profile rotation (`VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER`, one
optional session refresh), tokenized/exact-path proxy routes with GET/HEAD and
connection limits, upstream `Content-Range` validation, `read_timeout`,
bounded channels, live HLS/DASH manifest passthrough, SponsorBlock chapters on
direct playback, direct ffmpeg downloads, an animated Rust-managed Play All /
Queue sequence, `--ytdl=no` / `--save-position-on-quit=no`, synthetic audio-open
failure detection, and a fresh WEB client version. This document covers what is
still wrong or incomplete after those changes, and what was not part of the
other agents' current assignments (URL refresh, subtitles/audio/quality UI,
Download All/SponsorBlock cutting).

---

## 0. Executive summary / highest-value remaining items

1. **`watch_video` error and stop semantics are still leaky.** Errors returned
   by `attempt_watch_direct` / `attempt_watch` are swallowed; direct errors are
   hidden whenever yt-dlp produces a log but no recognized summary; `q` during
   an animated item does not prevent `watch_video` from retrying or falling back;
   failed/stopped videos are still written to Recent and `watched_ids`.
2. **Play All / Queue have real stop/EOF/progress gaps.** `keep-open=yes` in the
   user's mpv config prevents natural EOF from advancing a Rust-managed
   sequence; `q` clears the whole queue including unplayed tail; non-animated
   Play All/Queue still bypass direct playback, progress, and per-item
   SponsorBlock.
3. **URL handling still rejects or mis-handles common inputs:** `/clip/`, `t=`
   timestamps, channel Playlists tab, `music.youtube.com` browse/playlists,
   `RD...` mixes, bare playlist CLI arguments, and deep-link metadata/playlist
   intent.
4. **Live passthrough needs edge hardening:** `isLiveContent` is treated as
   live (post-live VODs), offline/premiere status is misreported as generic
   live-unsupported, SponsorBlock/progress/resume run on live streams, no
   `Referer` header is sent to manifest endpoints, and yt-dlp live fallback is
   pinned to `visionos,web` which may be the wrong client list for live HLS.
5. **Direct downloads are usable but have unguarded edges:** passthrough HLS
   streams can enter `download::download`, non-YouTube 11-char IDs can match
   `video_id_from_arg`, `ffmpeg` is neither documented as a dependency nor
   checked at startup, and downloads have no progress/cancel/bounded concurrency.
6. **Proxy cleanup is still detached from the proxy lifetime.** Dropping
   `StreamProxy` aborts only the accept loop; connection handlers and prefetch
   tasks retain `Arc<Sources>` and can outlive the proxy/mpv. Paused playback can
   hold multiple open upstream streams blocked on bounded channels; headers are
   sent before the first body bytes are validated.
7. **Buffering/terminal handling has no cancellation and no RAII restore.** Keys
   pressed during resolution are queued (a `q` can immediately kill the next
   player); an error in `run_now_playing` does not kill the child; animated
   progress creates two IPC clients to one socket.
8. **Docs/config drift:** README omits `ffmpeg`, overstates direct Play
   All/Queue coverage when `PLAYBACK_ANIMATION: false`, and troubleshooting
   wording still sounds like the pre-direct retry flow. Verified correction:
   current source/README/template use `YTDLP_CLIENT: visionos,web`; no
   `tv_samsung,visionos` value exists in current Vidi code or docs template
   (that is yt-dlp's upstream no-JS default described in docs 01/02/04).

---

## 1. Audit of current implementation after the recent changes

### 1.1 `watch_video` fallback, resume, `direct_error`, and error UX

Current flow (`src/events/actions.rs:53-222`):

- `watch_video` tries the direct path up to twice (`for attempt in 0..2`),
  re-resolving a fresh stream each time.
- If direct playback is not successful, it always enters the yt-dlp fallback
  loop now (`attempts = primary, primary, fallback web` when primary != web).
- `attempt_watch_direct` (`:53-131`) starts `StreamProxy` plus SponsorBlock
  fetch concurrently (for non-passthrough), launches mpv via
  `launch_player_status_watched`, drops the proxy, removes the chapters file,
  reads/removes the mpv log, and returns `(success, log)`.
- A direct mpv exit with status 0 but no `][cplayer] ● Audio` line and an
  expected audio URL is synthesized into a failure log
  (`actions.rs:125-129`).

#### Verified bugs / races [V]

1. **Attempt errors are swallowed.**
   - `let Ok((success, log)) = attempt_watch_direct(...) else { break; }`
     (`actions.rs:160-162`) discards `Err` from proxy startup, chapters write,
     spawn failure, `status?`, or terminal errors.
   - `let Ok((status, log)) = attempt_watch(...) else { break; }`
     (`actions.rs:186-189`) does the same for the yt-dlp path.
   - If no mpv ever launched (missing `mpv`, bad `PLAYER`, terminal error),
     `last_failure` stays `None` and `direct_error` is `None`, so no error
     message is shown at all.
2. **`direct_error` is not surfaced when yt-dlp also fails.**
   - `direct_error` is only set when `resolve_direct_stream` returns `Err`
     (`:153-159`). If it is set and yt-dlp runs, `last_failure` is overwritten
     by the yt-dlp log.
   - The final error block (`:208-215`) is `if let Some((false, log)) = ... {
     if let Some(summary) ... } else if let Some(err) = direct_error { ... }`.
     When yt-dlp fails but `playback_error_summary(log)` returns `None` (or when
     the summary exists, because the `else if` is skipped), the direct reason
     is lost. This is exactly the case where knowing “YouTube returned
     LOGIN_REQUIRED: not a bot” versus a generic mpv failure matters.
3. **Resume is only updated on the retry-continuing path.**
   - After a failed direct attempt, the progress position is read only after
     the `if attempt == 1 || !should_retry_playback(&log) { break; }` early
     exit (`actions.rs:168-175`). If direct attempt 1 fails with a
     non-retryable-looking log (common for direct/localhost failures, e.g.
     “Failed to recognize file format.” is retryable, but a truncated/other
     message may not be), `resume` stays at its pre-playback value and the
     yt-dlp fallback starts from the old point even though progress was tracked.
   - Same issue in the yt-dlp retry loop (`:196-204`).
   - Progress is written by `progress::track` every 2 s, so a short failed
     playback may also not have flushed the true last position before exit.
4. **`watch_video` always marks the video seen, even on failure/abort.**
   - `actions.rs:218-221` unconditionally calls `add_to_recent` and inserts
     `video.id` into `watched_ids` after both loops, regardless of
     `played_successfully`. A bot check, missing `mpv`, immediate crash, or
     user pressing `q` before any frame still puts the item in Recent and marks
     it watched (dimming it in lists). In Play All/Queue this compounds: failed
     or stopped items are recorded, and recent ordering is updated for every
     attempted item.
5. **Stop (`q`) is not honored inside `watch_video`.**
   - `run_now_playing` sets the global `PLAYBACK_STOPPED` flag on Quit
     (`player.rs:542-550`). `watch_video` never checks it.
   - If the user presses `q` during a direct attempt and mpv exits non-zero
     with a retryable log (or via desktop close/terminal error), `watch_video`
     can re-resolve/retry or enter the yt-dlp fallback and launch another mpv
     after the user asked to stop. The outer sequence only sees the flag after
     `watch_video` returns.
   - The flag is reset only at the start of `watch_videos_sequence`
     (`actions.rs:373-375`), not at the start of a standalone `watch_video`; a
     stale `true` can remain until the next sequence reset (currently mostly
     harmless, but fragile).
6. **Direct playback ignores configured `PLAYER`.** [V]
   - `mpv_direct_watch_args` hardcodes `"mpv"` (`player.rs:873-887`), while
     `check_dependencies` checks the configured `youtube.player` and yt-dlp
     paths use `"mpv"` too historically. With `PLAYER: vlc` or a custom mpv
     wrapper, direct playback still launches `mpv` (or fails on systems without
     `mpv`). This is a pre-existing mismatch made more visible by the direct
     path. Decide: either gate direct playback on `is_mpv_command(&cfg.player)`
     and fall back to configured player path otherwise, or use configured
     player consistently.
7. **SponsorBlock is awaited on live/passthrough streams.** [V]
   - In `attempt_watch_direct`, `if stream.passthrough { let segments =
     sponsorblock_future.await; ... }` (`actions.rs:72-75`). Even though live
     streams have no useful SponsorBlock segments, this can add up to the 5 s
     HTTP timeout before launching the player when `SPONSORBLOCK` is set.
   - `chapters_path = log.with_extension("chapters")` (`actions.rs:99`) is not
     covered by `prune_stale_mpv_files` (`player.rs:938-969` only matches
     `mpv-*.log` and `mpv-*.sock`); a crash leaves leaked chapter files.
   - SponsorBlock API uses the `?videoID=` endpoint (`sponsorblock.rs:62-68`)
     with no cache; docs 03 §6.2 notes the hash-prefix endpoint used by yt-dlp
     is better for caching. Caching/validation is also discussed by the
     SponsorBlock-cutting agent, but the direct playback path re-fetches on
     every retry/fallback attempt.
8. **Synthetic audio check relies on one log substring.** [V]
   - `attempt_watch_direct` treats success as failure if `stream.audio_url` is
     `Some` and the log lacks `][cplayer] ● Audio` (`actions.rs:126-129`).
     Normally correct (docs 05 §5.2 verified the log line), but a very early
     user quit or an mpv build/log-level variation could produce a false
     negative. Prefer a positive signal from the proxy (e.g. audio endpoint
     opened / first audio byte sent) or require both “no `● Audio`” and “no
     `AO:` / audio track” evidence.

#### Proposed fixes [P]

- Change `attempt_watch_direct` and `attempt_watch` call sites to capture
  `Err(err)` into a typed/shared failure record instead of `else { break; }`.
  Keep one `PlaybackFailure { direct: Option<String>, ytdlp: Option<String>,
  summary: Option<String> }`.
- Update `resume` **before every attempt** (direct attempt 2, yt-dlp attempt 2/3)
  whenever `watch_progress && !video.id.is_empty()`, regardless of whether the
  previous failure was classified retryable.
- At the end, build the status message from all available pieces: classified
  direct error + yt-dlp summary, prefixed plainly; always display something on
  failure (even if it is just the process exit status / spawn error).
- Check `take_playback_stopped()` (or a per-watch cancellation token) before
  starting a new direct retry, before entering yt-dlp fallback, and before each
  yt-dlp attempt; reset the flag at the start of single watches too.
- Move `add_to_recent` / `watched_ids.insert` behind a success/meaningful-progress
  predicate: at minimum only when playback started and was not cancelled; for
  queue items, only after natural completion or reaching the finished threshold
  (or mark attempted separately). Consider checking
  `progress::resume_position`/last state rather than exit status alone, since
  `keep-open=yes` and user quit are both exit 0.
- Skip SponsorBlock entirely for `passthrough`/live; write chapters only when
  segments are non-empty; include `*.chapters` in stale-file pruning or use a
  unique cache filename with TTL.
- Decide `PLAYER` policy and enforce it in both direct and yt-dlp argument
  builders; do not silently launch `mpv` if the user configured another player
  unless documented as the player backend requirement.
- Add unit tests around `PlaybackFailure` composition, resume selection on
  retry/fallback, and watched/recent predicate (extract pure helpers).

### 1.2 Play All / Queue sequence stop behavior, progress/recent state

Current behavior [V]:

- **Animated default:** `"Play All"` (`actions.rs:417-440`) fetches
  `youtube::fetch_playlist(playlist_url, 100)` inside `while_buffering`, then
  calls `watch_videos_sequence(&videos, quality)`. Queue selection
  (`list.rs:813-824`) clones `app.queue`, calls the same sequence, then
  unconditionally `app.queue.clear()`.
- `watch_videos_sequence` (`actions.rs:373-381`) resets `PLAYBACK_STOPPED`,
  calls `watch_video` for each item, and breaks if `take_playback_stopped()`.
- **Non-animated (`PLAYBACK_ANIMATION: false`):**
  - Play All (`actions.rs:434-439`) still runs `mpv_watch_args` on the playlist
    URL through mpv/yt-dlp. It has no direct resolution, no per-item progress,
    no per-item SponsorBlock, no recent/watched update, and ignores
    `launch_player` errors.
  - Queue (`list.rs:825-851`) still runs `mpv_queue_args(urls, quality,
    ytdlp_client)` through mpv/yt-dlp. No IPC/progress args are added, so no
    per-item resume/progress; SponsorBlock args are appended once for the first
    YouTube URL; after mpv exits, **all** queue entries are added to recent and
    watched, then the queue is cleared, even if mpv failed immediately or the
    user quit on entry 1.

#### Verified bugs / gaps [V]

1. **Natural EOF can hang the animated sequence under `keep-open=yes`.**
   - Docs 05 §5.6 verified the local `~/.config/mpv/mpv.conf` has
     `keep-open=yes`, so mpv stays open at EOF instead of exiting. This is a
     common mpv preference and not laptop-specific.
   - Animated sequence advancement depends on mpv exiting (and on
     `PLAYBACK_STOPPED` only being set by `q`/Esc). With `keep-open=yes`, item 1
     reaches EOF and mpv idles; the user must press `q`, which sets the stop
     flag and **breaks** the sequence instead of advancing. Play All/Queue can
     therefore stall on item 1 on the maintainer's own config. `watch_video` /
     direct args do not pass `--keep-open=no` for sequence playback.
   - Even single direct watches keep the process open at EOF and continue
     writing progress every 2 s (docs 05 §5.3), which is also the reason a
     sequence cannot rely on process exit.
2. **Stopping clears the unplayed queue tail.**
   - In animated Queue, `app.queue.clear()` runs after the sequence no matter
     where it broke. If the user stops on item 1, items 2..N are lost.
   - In non-animated Queue, same unconditional clear; plus all entries were
     already marked recent/watched.
3. **A failed item does not stop or clearly flag the sequence.**
   - `watch_video` returns unit; the sequence continues to the next item after
     a permanent failure. The status message is set on `app`, but the TUI is
     not drawn until the whole sequence ends, so intermediate failures are
     invisible and the last error/status wins.
   - `q` handling inside `watch_video` is missing (§1.1), so a stop during a
     failing item can still launch fallback attempts.
4. **Progress/recent state is per-item but wrong at edges.**
   - Animated sequence gets progress tracking per item through `watch_video`
     (good), but marks failed/stopped item recent/watched (§1.1) and does not
     update `watched_ids` for items skipped after stop (correct) while clearing
     the queue (bad).
   - Non-animated Queue has no progress/resume at all because `mpv_queue_args`
     has no `--input-ipc-server` and no `progress::track` is spawned.
   - Play All does not update recent/watched at all in non-animated mode.
5. **Play All on non-playlist contexts falls back to a single video.**
   - `Video.playlist_url` is set by `playlist_videos`
     (`innertube.rs:1426-1441`) for playlist browse results, but channel tab
     videos (`channel_tab_videos:1528-1549`) and yt-dlp fallback entries lack a
     playlist URL from the channel/list context. `"Play All"` uses
     `video.playlist_url.as_deref().unwrap_or(&video.url)`, so from channel
     tabs / some fallback lists it plays only the selected video instead of the
     tab/list. (Pre-existing, still true after the sequence change.)
6. **Play All silently truncates at 100 and at the paginator cap.**
   - `fetch_playlist(&playlist_url, 100)` calls `paginate`, which stops after
     `pages < 5` (`innertube.rs:1281`) and `truncate(limit)`. Depending on page
     size this can stop before 100 items, and anything larger is silently
     omitted. There is no “showing first 100” status.
7. **Animated Play All fetch failure marks TUI suspended anyway.**
   - `player::mark_tui_suspended()` is called after `while_buffering` even in
     the error/empty branches (`actions.rs:424-426`), forcing a full terminal
     clear for a list that never launched a player (minor visually, harmless).
8. **`n`/`p` playback keys do not drive the Rust sequence.** [V]
   - In animated mode `run_now_playing` forwards `n`/`p` as mpv
     `playlist-next`/`playlist-prev`. The direct `mpv` launch has only one
     item (video + external audio), so `n`/`p` are no-ops; the sequence only
     advances on process exit. In non-animated mpv playlist mode they work
     because mpv owns the playlist. Docs 03 §3.2 proposed returning a
     Next/Prev outcome from `run_now_playing`; not implemented yet.

#### Proposed fixes [P]

- Pass `--keep-open=no` (or handle EOF via IPC `eof-reached`/property events)
  for sequence-launched direct/yt-dlp items; keep single-watch behavior
  configurable. Better: return a `PlaybackOutcome { Completed, Stopped,
  Next, Prev, Failed(reason) }` from `run_now_playing`; watch EOF via IPC
  property or `--keep-open=no` so natural completion is deterministic.
- Make stop an explicit per-sequence cancellation token checked inside
  `watch_video` attempts and fallback; distinguish “user stopped” (preserve
  queue tail, do not mark item recent) from “finished” and “failed”.
- Preserve unplayed queue tail: track current index in
  `watch_videos_sequence` and either remove only played items from
  `app.queue` or leave the tail queued and show a status message. Do not
  clear on early break.
- In non-animated mode, either document clearly that Play All/Queue are
  legacy mpv/yt-dlp playlist mode (no direct/progress/SponsorBlock) or route
  Queue/Play All through the Rust sequence regardless of animation setting
  while making `launch_player_status_watched` non-animated per item. At minimum
  do not mark all entries watched/recent before knowing playback happened.
- Propagate per-item failure status; optionally stop sequence on permanent
  failures, or skip automatically with a summary and continue (define policy).
- Implement `n`/`p` as Next/Prev outcomes for the Rust sequence; when mpv has a
  one-item playlist, intercept these keys in `playback_command` /
  `run_now_playing`.
- Populate `playlist_url` for channel tab/list contexts or pass the source list
  URL explicitly into Play All/Download All; raise/announce the item limit.
- Tests: pure sequence driver tests with mock `watch_video` outcomes
  (completed/failed/stopped/next/prev); queue-tail retention; args contain
  `--keep-open=no` for sequence items; non-animated regression args; manager
  test with `keep-open=yes` in a temp mpv config (local fake video).

### 1.3 Direct download branches

Current code (`src/download.rs`, `actions.rs:441-533`, `player.rs:1042-1085`):

- `"Download"` / `"Download (Audio Only)"` spawn a task. If `SPONSORBLOCK` is
  empty, it tries `download::download(video, quality, dir, audio_only)`; on
  success it reports complete and returns. On error it falls through to
  `yt-dlp` download and includes the direct error in the failure message.
- Direct video: `resolve_direct_stream(video_id, quality)`, start
  `StreamProxy`, ffmpeg `-i proxy.video [ -i proxy.audio -map 0:v:0 -map 1:a:0
  | -map 0:v:0 -map 0:a:0? ] -c copy <dir>/videos/individual/<channel>/<title>.<ext>`.
- Direct audio-only: `resolve_direct_stream(video_id, "best")`, ffmpeg
  `-i proxy.audio\|video -vn -c:a libmp3lame -b:a 192k -metadata title=...
  <dir>/audio/individual/<channel>/<title>.mp3`.
- Output path components are sanitized (`/ \0 : * ? " < > |` and controls
  replaced with `_`, trimmed dots/spaces, fallbacks for empty).
- SponsorBlock non-empty skips the direct branch entirely and uses yt-dlp
  (`--sponsorblock-remove`). README documents this.

#### Verified bugs / gaps [V]

1. **Passthrough/live streams are not rejected by `download::download`.**
   - `resolve_direct_stream` can return `DirectStream { passthrough: true,
     video_url: <hls/dash manifest>, audio_url: None }`. `download` does not
     check `passthrough`; it starts `StreamProxy` on the manifest URL. A manifest
     is not finite byte-range media: probe may get a 200 with a small/absent
     length or text content, ffmpeg gets a localhost URL with HLS/DASH content
     type, and the result is undefined/failing slowly. Fall back to yt-dlp for
     passthrough streams (or implement manifest download explicitly).
2. **Non-YouTube 11-char IDs could be mistaken for YouTube IDs.**
   - `video_id_from_arg(&video.id)` accepts any 11-char `[A-Za-z0-9_-]` string
     before checking URL host (`youtube.rs:200-254`). `video_action_execute`
     is also used for PeerTube videos (PeerTube lists use
     `ListContext::VideoActions`). If a PeerTube ID happens to be 11 chars
     matching that class, direct download would resolve that ID on YouTube and
     potentially download the wrong video. Guard direct download/playback with
     `is_youtube_url` host validation or an explicit `Platform::Youtube` on
     `Video`/action call.
3. **`ffmpeg` is an undeclared, unchecked runtime dependency.**
   - Direct download requires `ffmpeg` (and `-c:a libmp3lame` for audio-only);
     yt-dlp audio extraction also typically needs ffmpeg. `README.md`
     Dependencies does not list ffmpeg, and `main.rs::check_dependencies`
     (`:193-241`) checks only yt-dlp, streamlink, and the player.
4. **Audio-only resolution requires a video format too.**
   - `download(..., audio_only=true)` still passes `"best"` to
     `resolve_direct_stream`, which requires a direct video + audio pair
     (adaptive) or muxed fallback; an audio-only/edge format response with no
     video format fails direct and falls back to yt-dlp. Acceptable initially
     but document; if refactoring format model, add audio-only resolution.
5. **Output/no-progress/no-cancel/no-concurrency limits.**
   - Only `DownloadStarted` and completion/error events exist (`AppEvent`);
     no byte progress, no cancel, no dedupe if user presses `d` twice. Each
     press spawns an independent tokio task/ffmpeg/yt-dlp process; no semaphore
     limits simultaneous downloads. `Command::output()` captures all stderr in
     memory and offers no cancellation. On app exit, a spawned child process is
     not explicitly killed.
   - Direct success message omits the output path; failures include direct
     error only when yt-dlp also fails (good), but yt-dlp stderr is discarded
     by `run_background` (`player.rs:775-789`), yielding only “Process exited
     with …” with no detail.
   - Direct filename collisions overwrite due `ffmpeg -y`; same sanitized
     title/channel from different videos collides (existing yt-dlp path also
     overwrites). No reserved-name/length cap beyond replacing separators.
6. **Download quality is only global config.**
   - Direct uses `app.config.youtube.video_quality`; audio-only uses `"best"`.
     No per-download quality choice (docs 03 §4.3 proposed optional download
     quality action; UI agent may cover).
7. **`run_ytdlp_download` arguments lack `--no-playlist`.**
   - A URL carrying `list=` (e.g., watch URL with list) could cause yt-dlp to
     download the playlist instead of the single video. Current `Video.url`
     from Innertube is `watch?v=` only, but yt-dlp fallback entries may retain
     `webpage_url`/playlist URLs. Consider `--no-playlist` for single Download
     (not Download All).

#### Proposed fixes [P]

- Add `if stream.passthrough { anyhow::bail!("live manifest requires yt-dlp") }`
  in `download::download` or reject before starting proxy.
- Validate YouTube identity consistently (`is_youtube_url` with real host parse
  or platform field) before calling direct resolve/download.
- Add `ffmpeg` to dependencies and `check_dependencies`; optionally check
  libmp3lame or fall back to AAC for audio-only if unavailable.
- Add a download manager (bounded semaphore, cancellation channel, progress
  optional, keep `-nostdin`, kill_on_drop true), include output path in success
  message and stderr tail in failure message; add tests for
  `output_extension`, sanitize (already present), passthrough rejection, and
  media args.

### 1.4 Proxy state and task cleanup

Files: `src/stream_proxy.rs` (671 lines).

#### Verified improvements now present [V]

- Exact tokenized paths `/{token}/video` and `/{token}/audio`, query stripped,
  exact match only (fixes `/video/audio` prefix bug from docs 05).
- GET/HEAD only; other methods return 405; unknown path 404.
- Request header read timeout 5 s and 16 KiB cap.
- Connection semaphore `MAX_CONNECTIONS = 32`; bounded channel
  `CHANNEL_CAPACITY = 64`; `read_timeout(30s)` instead of total request timeout.
- Content-Type sanitization strips parameters and control characters.
- Probe requires 206 `Content-Range` starting at 0 (or 200 `Content-Length`);
  upstream validation checks 206 start/end/total and rejects 200 at non-zero
  offsets.
- First upstream response headers are validated via `open_upstream` before
  local headers are written; upstream header failure returns local 502.

#### Remaining verified issues [V]

1. **Drop only aborts the listener; connection and prefetch tasks are detached.**
   - `StreamProxy::drop` aborts `serve` (`stream_proxy.rs:23-27`). Each
     accepted connection holds `Arc<Sources>` and its own spawned task; each
     prefetched chunk is another untracked `tokio::spawn` (`:536-549`).
   - After `StreamProxy` is dropped (normal mpv exit, or early
     `run_now_playing` error leaving mpv alive), in-flight handlers/chunk tasks
     can keep running until socket write failure or upstream timeout (up to
     30 s read timeout / connect timeout). Sources (signed URLs/UA) remain alive
     in memory. Use a `JoinSet`/`TaskTracker` or cancellation token plus abort
     on drop; track chunk tasks and cancel when their consumer is dropped.
2. **`serve` silently drops connections at the cap.**
   - `try_acquire_owned()` failure just `continue`s (`:222-225`), closing the
     socket with no HTTP response. With 32 leaked/slow/idle connections, mpv
     seeks fail with opaque connection errors. Either respond 503, or bound with
     a short wait + explicit timeout, and ensure permits are released promptly
     when clients disconnect.
3. **Local headers are still sent before the first body bytes are validated.**
   - `open_upstream` validates status/Content-Range, then `handle_connection`
     writes the local 200/206 headers (`:318-347`) before
     `stream_response_to_socket` reads body bytes. If the upstream body fails
     immediately (empty/truncated/read error), mpv sees a success status with a
     short/empty body. Docs 04 P4 recommended delaying headers until the first
     upstream chunk is read (or buffering until first bytes) so local error
     statuses (502/503/416) can reach mpv and be classified.
4. **Prefetch can hold multiple upstream streams open while paused.**
   - After first 256 KiB, up to 4 × 1 MiB chunks are prefetched per connection
     (`:362-375`). If mpv pauses, its socket read blocks; handlers block in
     `socket.write_all`; prefetch tasks fill the bounded channel (64 messages)
     then block in `tx.send`, keeping their upstream HTTP responses open
     indefinitely. Video + audio can hold ~8+ upstream connections open while
     paused, consuming CDN/session resources and contributing to thaw/403
     behavior. Also `stream_response_to_socket` writes to socket with no write
     timeout.
5. **Early EOF with forward progress can reconnect without bound.**
   - In both `stream_response_to_socket` (`:493-533`) and
     `stream_chunk_to_channel` (`:558-608`), `failures` only increments when
     `read_error` or `pos == before`; it is not reset on success either. An
     upstream that repeatedly returns a few bytes then clean EOF with
     `read_error=false` and `pos` advanced never increments `failures`, so the
     loop can issue many reconnects until all bytes are read. Cap total
     reconnects/elapsed time per chunk and reset/limit failure budgets
     explicitly.
6. **No URL/minor range/response hardening left:**
   - `parse_range` is case-sensitive on `bytes=` (verified in docs 05:
     `Range: Bytes=0-9` returns 416); RFC units are case-insensitive.
   - HEAD still opens an upstream GET request before responding (`:319-347`),
     wasting one upstream request; okay functionally but avoidable.
   - No `Host` header validation (DNS-rebinding hardening); localhost only,
     token path reduces risk, but reject unexpected Host/Origin if not needed
     by mpv.
   - `random_token` (`:50-65`) is a time/pid xorshift, not cryptographic;
     adequate for accidental collision/scanning but not a secret against a
     same-user/local process reading `/proc/<pid>/cmdline` or `/proc/net/tcp`.
     Consider OS entropy (e.g. existing transitive `getrandom`/`rand` only if
     adding dependency is acceptable) and document the threat model.
   - If metadata `contentLength` is present, `source_for` never probes
     (`:146-158`); if the CDN total differs, `validate_upstream_response`
     rejects every chunk and yields a permanent 502 with no re-probe/fallback.
   - `Content-Type` from metadata could be `application/octet-stream`/wrong if
     mimeType missing; sanitized but not corrected from upstream probe.

#### Proposed fixes [P]

- Add a proxy lifecycle coordinator (`CancellationToken` + `JoinSet` for
  connections and chunk tasks); abort all tasks and close sockets on Drop.
- Validate/read at least the first bytes before writing local headers; return
  local 502/504 for upstream first-byte failure. Consider exposing last upstream
  status to `attempt_watch_direct` for typed error messages.
- Add demand-driven or much smaller prefetch when the client is not reading;
  acquire a global upstream semaphore across video/audio; send 503 for
  connection cap; write timeout on client socket.
- Bound total reconnect attempts and elapsed time per chunk and per response;
  reset failure counters on successful reads while retaining a total budget.
- Fix case-insensitive Range unit, skip upstream request for HEAD (use source
  metadata/validated location if available), reject bad Host, and add tests.
- Add unit/integration tests with a synthetic in-process upstream (reuse
  `/tmp/opencode/proxy` scenarios): exact route, method/HEAD, Range variants,
  200-ignoring-range rejection, truncated body, header timeout, cap, drop
  cancellation, paused-client stream count, content-type sanitization.

### 1.5 Buffering screen, now-playing animation, terminal restore

Current code (`player.rs:360-416`, `:461-561`, `:571-626`, `main.rs:252-291`).

#### Verified issues [V]

1. **No cancellation while buffering.**
   - `while_buffering` only `select!`s on the wrapped future and a 100 ms
     sleep (`player.rs:409-412`); it never polls crossterm events. Direct
     resolution worst case is 2 sessions × 3 profiles × 20 s HTTP timeout plus
     homepage fetch; Play All also wraps `fetch_playlist` (could take tens of
     seconds through yt-dlp). Esc/`q` is queued in the terminal event buffer.
   - In animated mode the queued `q` is consumed by the next `run_now_playing`
     and immediately quits the item that just started; in non-animated mode a
     queued key can reach mpv/terminal later. There is no visual cancel hint.
   - Also `while_buffering` covers only `resolve_direct_stream`, not
     `StreamProxy::start` probing (which can take up to two 20 s probe requests
     sequentially when lengths are missing). After buffering ends, the screen
     freezes while proxy setup runs.
2. **Cursor/terminal restore is not RAII.**
   - `while_buffering` does `Hide` before the loop and `Show` after; a panic
     or cancellation-by-drop path would leave cursor hidden (global panic hook
     in `main.rs:78-83` disables raw mode/leaves alt screen but does not call
     `Show`). Use a guard struct with `Drop` that shows cursor and restores
     state.
   - In `run_now_playing`, errors from `try_wait()?`, `execute!?`, or
     `event::poll()?` return immediately without killing/waiting the child.
     `launch_player_status_watched` still runs `Show` and sets
     `TUI_SUSPENDED`, but the mpv child can remain running while
     `attempt_watch_direct` drops the proxy; the playback becomes orphaned
     against a dead proxy.
3. **Double IPC client per playback.**
   - When `watch_progress` is enabled, `attempt_watch_direct` (and
     `attempt_watch`) adds `--input-ipc-server` and spawns
     `progress::track(socket, id)`; then `launch_player_status_watched`
     calls `ensure_mpv_ipc_arg` (finds the same socket) and spawns a second
     `spawn_ipc_session` for the animation (`player.rs:585, 617`).
   - Two clients poll the same mpv socket twice; both remove the socket file on
     exit; docs 05 §5.3 verified redundant polling/socket cleanup race.
   - Progress direct/fallback retries launch new track tasks per attempt;
     stale tasks can still write once after exit and race newer attempts.
4. **Non-animated watcher kills only one PID.**
   - `launch_external_status_watched` uses `signal_pid(pid, "-TERM")`
     (`player.rs:67-70`), not process group; if the launched process is
     streamlink wrapping mpv or a wrapper player, killing the parent may leave
     the player running. Animated path sets `process_group(0)`; non-animated
     does not.
5. **`while_buffering` terminal frame state between items.**
   - Animated sequence returns to next `while_buffering` without clearing;
     `while_buffering` maintains its own `prev_lines`/`prev_size` starting
     empty, but it draws every padded line so usually overwrites; still safer
     to clear/show cursor deterministically at sequence boundaries or share
     drawing code/RAII guard.

#### Proposed fixes [P]

- Make `while_buffering` accept a cancellation source (oneshot/cancellation
  token) and poll crossterm keys with `poll(Duration::ZERO)`/event read;
  treat Esc/`q`/Ctrl-C as cancel, drop the future, and return a distinct
  `Cancelled` result so `watch_video` can return without fallback. Also wrap
  `StreamProxy::start` or move proxy probes inside the buffering future
  (and probe audio/video concurrently).
- Use an RAII terminal guard for cursor/raw-mode state; in `run_now_playing`,
  on any error kill the child process group, reap it, then propagate.
- Use one IPC session: either let `launch_player_status_watched` own the IPC
  session and expose its state/position for progress writing (callback/target
  id), or share one `Arc<Mutex<PlaybackState>>` + command channel between
  watcher and progress tracker. Remove duplicate polling and double socket
  unlink race.
- Add `process_group(0)` for non-animated player subprocesses too and signal
  the group.
- Test terminal restore with a failing/cancelled future (no TTY needed for
  guard state) and IPC connection lifecycle tests with a fake Unix socket.

### 1.6 Startup watcher, error summary, retry classifier

Current code (`player.rs:634-760`, `:972-1006`, `actions.rs:126-129`,
`stream_proxy.rs:406-483`).

#### Verified [V]

- `StartupLogScan` now detects direct localhost failures:
  `failed_open && (googlevideo.com || (failed_open_line && (127.0.0.1: ||
  localhost:)))` (`player.rs:663-669`). This fixes the earlier gap for
  `Failed to open http://127.0.0.1:...` and means the watcher can terminate mpv
  early on local proxy open failure. `RETRYABLE_FAILURES` now also includes
  `"Failed to open audio stream"` and `"Transferred a partial file"`
  (`:985-995`); direct audio failure post-check appends the first string.
- `manifest.googlevideo.com` contains `googlevideo.com`, so failed HLS manifest
  opens also match the existing watcher condition.

#### Remaining issues [V]

1. **Watcher only recognizes `][e][stream] Failed to open` (or EDL) for local
   failures; body/truncation/format errors may not trigger early kill.**
   - If the proxy sends a 200/206 then cannot stream (upstream 403 after
     headers, truncated body, etc.), mpv/ffmpeg may log
     `[ffmpeg] http: HTTP error 403`, `Failed to recognize file format.`,
     `Transferred a partial file`, or `Exiting... (Errors when loading file)`
     rather than `Failed to open`. The process then runs until exit; retry
     happens only after exit via `should_retry_playback`. Consider matching
     local URL + 403/410/5xx/recognize/partial/stream errors and treating
     immediate local-header-then-body failure promptly.
   - `failed_open` with EDL (`EDL: Could not open source file`) is not included
     for localhost in `direct_failed_open` (requires `][e][stream] Failed to
     open`), so an EDL direct failure with a localhost source won't trigger
     early kill; low frequency.
2. **`Healthy` can return before audio-file open is known.**
   - `StartupLogScan::feed` returns `Healthy` on `][cplayer] AO: ` or
     `playback restart complete ... audio=ready` (`:657-662`), even if an
     external audio track is later rejected. If `AO:` appears before
     `● Audio`, watcher stops and post-exit synthetic check catches it; but
     early termination won't happen. If direct playback requires audio, treat
     `● Audio` (or proxy audio-open signal) as required before Healthy for
     audio-required streams, or keep watching until audio selected.
3. **`playback_error_summary` can still hide the real direct failure.**
   - Scans backwards, skips only `[d]`/`[v]`/`[t]`; returns first line with
     “error”, “Failed to open”, or “No video or audio streams selected”, else
     only a line containing “Exiting... (errors when loading file)”. Direct
     proxy failures often end with `Failed to recognize file format.` (no
     “error” substring) and generic exit line; the actual cause may be
     `[e][stream] Failed to open ...` line if present (returned, good), but if
     upstream error only appears in ffmpeg warnings or a truncated-body message
     the status bar shows the generic exit line or nothing. Add patterns
     (`Failed to recognize file format`, `partial file`, `HTTP error 403`,
     `Connection refused`, `Server returned`, `Invalid data found`), prefer
     `[e]` lines, and include proxy last upstream status (new side channel).
   - Signed media URLs could appear in an error line (e.g., failed open of a
     googlevideo URL from yt-dlp fallback) and get shown in the status bar
     truncated to 160 chars; redact query strings/tokens in user-facing errors.
4. **Direct retry/fallback error classification is still string-based at the
   media layer and disconnected from `ResolveErrorKind`.**
   - `ResolveErrorKind` variants (`BotCheck`, `LoginRequired`, `AgeGate`,
     `Unplayable`, `RateLimited`, `NoFormats`, `ClientRejected`,
     `StaleSession`, `Transient`) are created in `innertube.rs` but only
     `refreshable()` uses kinds; user error composition in `actions.rs` uses
     raw `err.to_string()` and mpv log string matching. `RateLimited` is not
     distinguished from permanent; `BotCheck` still falls back to yt-dlp.
   - `PERMANENT_FAILURES` includes `"Sign in to confirm you"` which matches
     both bot check and age confirmation; okay for stopping yt-dlp retries but
     message should distinguish them for the user.
5. **Direct proxy error side channel absent.**
   - The proxy does not report upstream status to `attempt_watch_direct`; all
     user-visible direct errors depend on parsing mpv logs. A small shared
     `Arc<LastProxyError>` or mpsc from proxy handler to `attempt_watch_direct`
     would let error summary say “media server returned HTTP 403 (expired URL)”
     or “upstream truncated at offset …” without scraping localized mpv text.

#### Proposed fixes [P]

- Enhance `StartupLogScan` patterns for local proxy failures (body/truncation/
  format/HTTP status) and require audio selection before declaring Healthy on
  audio-required streams.
- Propagate a typed proxy error/status into `PlaybackFailure`; render
  classified user messages from `ResolveErrorKind` + mpv summary, redacting
  signed URL query parameters. Keep the direct error even if yt-dlp also fails.
- Define retry policy per class:
  - media/CDN 403/410/5xx/partial from proxy: re-resolve once (fresh URLs),
    then fallback to yt-dlp once;
  - `BotCheck`/`LoginRequired`/`AgeGate`: do not loop; surface reason; optional
    yt-dlp fallback only if user opted into auth/cookies; no repeated yt-dlp
    retries;
  - `RateLimited`/429: honor `Retry-After`/cooldown and do not hammer yt-dlp;
  - `NoFormats`/`ClientRejected`/`Transient`: one alternate profile, one
    yt-dlp fallback;
  - upcoming/offline live: permanent message, no yt-dlp retry loop.
- Tests: table-driven fixtures for `StartupLogScan`, `playback_error_summary`,
  `should_retry_playback`, `PlaybackFailure` composition, URL redaction.

### 1.7 Config / README / startup checks mismatches

Verified current state [V]:

- **`YTDLP_CLIENT`:** `player.rs:825` `YTDLP_CLIENTS = "visionos,web"`, fallback
  `"web"` (`:827`); `config.rs:43` default uses that constant; generated
  config template `config.rs:606` says `# YTDLP_CLIENT: visionos,web`;
  `README.md:212` says `visionos,web`. `grep` finds no `tv_samsung,visionos` in
  current source/README/config template; that string appears only in research
  docs 01/02/04 as yt-dlp's upstream default (`_DEFAULT_CLIENTS` with JS
  runtime). If an existing user `~/.config/vidi/vidi.conf` contains an older
  value, `load_youtube_config` accepts it verbatim (`config.rs:387-392`) with
  no validation; document that users should check their config if playback
  fails. (Note: direct profiles are hardcoded in `innertube.rs:130-134` and do
  not use `YTDLP_CLIENT`; docs 05 §5.7 notes this.)
- **Dependencies:** README lists yt-dlp, mpv, streamlink, clipboard tools, and
  graphics terminal, but not `ffmpeg`. `check_dependencies` checks only
  yt-dlp, streamlink (if Twitch/Kick enabled), and player binaries; no ffmpeg
  check, no executable-bit check (`binary_exists` just `is_file`).
- **README direct-path scope:** `README.md:201-205` says Play All, queue,
  downloads, live HLS manifests, and SponsorBlock chapters use the direct path
  “when possible.” Verified exceptions: non-animated Play All/Queue bypass
  direct path; direct downloads with `SPONSORBLOCK` non-empty bypass direct
  path; live direct only works when a manifest exists and playback actually
  succeeds; SponsorBlock chapters require direct path fetch and are skipped for
  fallback? (fallback adds `mpv_sponsorblock_args` so yt-dlp marks). Update
  wording and troubleshooting.
- **README retry paragraph:** says retry is “once with the same client (fresh
  URLs, same quality), then once on its fallback client” (lines ~254-260) and
  later says “bounded client attempts.” Actual direct path: up to 2 direct
  attempts (re-resolve same profile order), then yt-dlp attempts `primary,
  primary, fallback`; direct resolver tries up to 3 profiles per session round
  and can refresh session once. Clarify.
- **README live claim:** says “live HLS manifests … use the same direct path”
  but does not document current limitations (manifest only, no Referer, no
  offline/premiere handling, cookie/bot constraints, yt-dlp fallback pinned
  clients). Add a short Live section.
- **README config table:** `vidi.conf` row omits `DOWNLOAD_DIRECTORY`,
  `NO_OF_RECENT`, `NO_OF_SEARCH_RESULTS`, `SHOW_SHORTS`, etc.; update or
  cross-reference template.
- **CLI help:** `main.rs:42-54` says `watch?v=, youtu.be, shorts/live/embed
  URLs, or a bare 11-char video id`; `video_id_from_arg` also accepts `/v/`,
  `music.youtube.com/watch`, `youtube-nocookie.com` embed, and any
  `*.youtube.com` watch/shorts/live/embed; help does not mention clips,
  playlists, timestamps, or music browse (unsupported). Keep help aligned after
  URL work.
- **SponsorBlock config template:** says categories to skip (mpv) / remove
  (downloads); direct playback marks chapters, not auto-skips (consistent with
  README feature line “mark segments as mpv chapters”), but config comment
  “skip” can mislead for direct path; clarify.
- **`check_yt_dlp_version`:** only checks if `yt-dlp` exists; no message if
  absent beyond missing-deps list; `MIN_YTDLP_VERSION` 2026.08.19 still matches
  README. `check_dependencies` treats yt-dlp as required for YouTube, although
  direct playback/metadata mostly works without it; keep recommendation but
  clarify fallback/download dependency.

### 1.8 Other cross-cutting code-audit notes

- **`is_youtube_url` is substring-based** (`player.rs:1008-1011`:
  `u.contains("youtube.com") || u.contains("youtu.be")`). Used by
  `mpv_client_args`, `ytdlp_client_args`, `mpv_sponsorblock_args`,
  `ytdlp_sponsorblock_args`; can match `notyoutube.com` or query strings. Low
  security impact but wrong for mixed URLs; replace with a proper host parser
  shared with `video_id_from_arg`/`classify_url`.
- **`classify_url` does not validate hosts** (`innertube.rs:1581-1609`); any
  URL containing `list=` becomes `Playlist`, including non-YouTube URLs or
  searches with unrelated `list` params. Reuse URL parsing.
- **`save_playlist_as_custom`** (`youtube.rs:773-800`) always formats
  `playlist_watch_url` by splitting `list=` from `playlist_url`; for a single
  video (`playlist_url` None) or channel/search URL it emits
  `https://www.youtube.com/watch?v=<id>&list=` (empty list). Action is shown
  on every VideoActions screen. Hide/disable when no playlist, or derive
  playlist id properly; validate URL.
- **Multi-instance file races:** progress/recent/saved/browse_ids/
  custom playlists/channel caches are read-modify-write JSON without locking
  (`progress.rs`, `youtube.rs`, `innertube.rs`). Two vidi processes can lose
  updates; existing tests also write the real cache (`progress::tests::
  progress_file_roundtrip` calls `update_entry` on `config::youtube_cache_dir`),
  so running tests can mutate the user's live `watch_progress.json`. Use temp
  paths/injected dirs in tests and consider atomic write/lock for files.
- **`watch_progress` key for deep links/other platforms:** deep-link
  `Video.id` is the video id (good), title=id/channel empty pollutes recent if
  added; `watch_video` applies progress keys to any `video.id` including
  non-YouTube/PeerTube IDs (prefix? PeerTube direct won't use progress? it
  does `attempt_watch` with video.id; progress entries keyed raw id, potential
  collisions with YouTube IDs). Consider platform prefix for keys (Twitch/Kick
  already use `twitchvod_`/`kickvod_`).
- **`log_path`/`.chapters` cleanup:** `log_path` unique pid+nanos; cleanup on
  normal path; crash leaves `.log`/`.chapters`; prune only `.log`/`.sock` and
  only >24h. Extend prune to `.chapters` and use `create_dir_all` errors.

---

## 2. URL handling gaps

### 2.1 Current behavior (verified from code)

`youtube::video_id_from_arg` (`src/youtube.rs:200-254`):

- Accepts bare 11-char `[A-Za-z0-9_-]` ID (`is_video_id:250-254`).
- Strips optional `http://` or `https://`; splits first `/` into host/tail.
- Accepts hosts: `youtu.be`, `youtube.com`, `*.youtube.com` (so `m.`,
  `music.`, `www.`), `*.youtube-nocookie.com`.
- `youtu.be/<id>?…` takes first path segment before `/ ? #`.
- `youtube.com`:
  - `/watch?...` finds first `v=` in query (split on `&`; strips `#`/`&` from
    value) and validates 11-char ID.
  - `/shorts/<id>`, `/live/<id>`, `/embed/<id>`, `/v/<id>` take next path
    segment.
  - Everything else returns `None` (no `/clip/`, no `/channel/...`, no
    `/playlists`, no `/browse/...`).
- Does not parse `t=`/`start=`/`#t=`; does not parse `list=`; no URL
  percent-decoding (video IDs are safe chars); no port handling (`youtube.com:443`
  would fail host check).

`innertube::classify_url` (`src/innertube.rs:1573-1609`):

1. `ChannelTab::from_url` (`:1513-1526`) trims trailing `/` and matches only
   suffixes `/videos`, `/shorts`, `/streams`; returns `(base without suffix,
   ChannelTab)`.
2. Else if URL contains `list=`, extracts value up to `&` and returns
   `UrlKind::Playlist(list)` (works for `/playlist?list=`, watch URLs with list,
   music playlist URLs, mixes `RD...`; does **not** check host or path, and
   watch+list is classified as Playlist).
3. Else if contains `/results?search_query=`, decodes `search_query` with
   `percent_decode_plus` and extracts `sp` up to `&`, returns `SearchResults`.
4. Else `Unsupported`.

`youtube::fetch_playlist` (`:308-327`) maps:
- `ChannelTab` -> `innertube::channel_tab_videos(base, tab, limit)` (fast path)
- `Playlist(id)` -> `innertube::playlist_videos(id, limit)` (`VL<id>` browse)
- `SearchResults` -> `innertube::search_videos(query, sp, limit)`
- `Unsupported` -> `None` -> falls back to `run_yt_dlp(playlist_url, limit)`
  (`yt-dlp <url> -J --flat-playlist ...`) and `parse_playlist_json`.

Channel tab UI/actions (`src/ui/mod.rs:73` `CHANNEL_TABS = ["Videos",
"Shorts", "Streams", "Playlists", "Search"]`; `actions.rs:688-725` and
`list.rs:887-935`) map `"Playlists"` to `/playlists`, build
`"{channel_url}/playlists"`, and call `youtube::fetch_playlist`. Since
`classify_url` has no `/playlists` tab, this always hits yt-dlp fallback.
`video_from_lockup` (`innertube.rs:1134-1223`) accepts only
`LOCKUP_CONTENT_TYPE_VIDEO` and `..._SHORTS`; playlist lockups return `None`.

`main.rs:36-68, 128-136` deep link:
- Parses only `std::env::args().nth(1)` through `video_id_from_arg`.
- Any non-video URL/id (playlist URL, channel URL, `/clip/`, music browse,
  search) prints error and exits 2.
- `watch?v=ID&list=PL...` plays the video ID only; `t=` ignored.
- Creates `Video { id, title: id, url: watch?v=id, ...Default }`, skips splash,
  calls `events::play_video_directly` -> `video_action_execute("Watch")`.
- Multiple args ignored; no playlist/queue/clip deep link mode.

### 2.2 Gaps and proposals

| Input | Current behavior [V] | Problem / proposal [P] |
|---|---|---|
| `youtube.com/clip/<clipId>` | `video_id_from_arg` -> `None`; `classify_url` -> Unsupported; CLI exits 2; UI URL copy/open only | Add `UrlKind::Clip(clipId)` / CLI + action parsing. Resolve clip to base video ID + `section_start`/`section_end` (docs 03 §7.6: yt-dlp reads `ytInitialData` clip attribution renderer / `currentVideoEndpoint.watchEndpoint.videoId`). Phase 1 can resolve via bounded yt-dlp JSON or a single page fetch; add `start_secs`/`end_secs` to playback input and pass `--start`/`--end` to mpv (direct and yt-dlp). Progress key should include clip id or base id + window. Tests for URL parse and start/end args; avoid many clip probes. |
| `t=` / `start=` / `#t=` (`watch?v=ID&t=42s`, `youtu.be/ID?t=1h2m3s`, `#t=30`) | ID extracted, timestamp ignored everywhere; resume uses saved progress only | Parse timestamp (`42`, `42s`, `1h2m3s`, `start=`) into `Option<f64>` seconds; thread through `Video`/deep link/playback action; precedence: explicit URL start > saved resume (or offset semantics documented); validate >0 and < duration if known. Tests for formats and precedence. |
| `music.youtube.com/watch?v=ID` | Accepted by `video_id_from_arg` via `*.youtube.com`; direct player request always `www.youtube.com` with client profiles; works by ID per docs 03 [?] | Keep video playback; document that music-specific UI/quality is out of scope. |
| `music.youtube.com/playlist?list=...` | `classify_url` -> Playlist; `playlist_videos` posts `www.youtube.com/youtubei/v1/browse` with WEB context `VL<id>` [?] | Verify whether VL browse returns music playlist items with WEB context; if not, implement WEB_REMIX context (`clientName: WEB_REMIX`, version, Origin `https://music.youtube.com`) for music host, or route to yt-dlp explicitly. Add tests on classify and fixture parsing; do not assume music playlist equals YouTube playlist. |
| `music.youtube.com/browse/...` / `youtube.com/browse/...` | `video_id_from_arg` None; `classify_url` Unsupported -> yt-dlp fallback if passed to fetch_playlist; CLI rejects | Add explicit `Unsupported` messaging or support specific music browse endpoints via WEB_REMIX/yt-dlp; don't silently pretend. |
| Channel `Playlists` tab (`/@x/playlists`, `/channel/UC.../playlists`) | `ChannelTab::from_url` misses; `classify_url` Unsupported; UI calls `fetch_playlist` -> yt-dlp `--flat-playlist`; `video_from_lockup` drops `LOCKUP_CONTENT_TYPE_PLAYLIST`; result rows may be playlist entries treated as Videos/VideoActions | Add `ChannelTab::Playlists` with params `EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA` (docs 03 §2.2; verify current response), parse playlist lockups (`contentId` = playlist id, title, channel, thumbnail, video count) into a `PlaylistCard` model/`ItemData` or a dedicated playlist list screen; opening a card browses `VL<id>`. If model/UI change is too large, at least don't feed playlist cards to `VideoActions` as videos; return a clear “open playlist” flow or keep yt-dlp fallback with correct handling. Add fixture tests for lockup playlist parsing and tab params. |
| Mixes `list=RD...`, `list=MLCT...`, `list=RLTD...` | `classify_url` -> Playlist; `playlist_videos` browses `VL<RD...>` | Docs 03 §2.2: mixes should use watch `next` inline playlist (`twoColumnWatchNextResults.playlist.playlist.contents[].playlistPanelVideoRenderer`) with `playlistId`, `videoId`, `index`, `params`; `MLCT`/`RLTD` known-unviewable prefixes. Implement `Mix` kind (requires anchoring video when URL lacks `v=`, otherwise fall back yt-dlp), pagination via `next`, filter unavailable entries; tests with fixture. Do not hammer VL for mixes if it fails. |
| Bare playlist URL `/playlist?list=PL...` | UI custom playlist fetch works via `classify_url` + `playlist_videos` [?]; CLI `vidi <playlist url>` rejects exit 2; Play All from playlist video sets playlist_url and works; Play All from channel tab/single video wrong (§1.2) | CLI: introduce a `DeepLink` enum (`Video`, `Playlist`, `Clip`, `Unsupported`) rather than only `video_id_from_arg`; playlist deep link could open the app on the playlist list (or directly Play All if flag), not exit 2. Help text update. Fetch playlist metadata/title; if `list=` present on a watch URL, decide: play video and optionally set `playlist_url`; preserve `list` for queue context. Tests for CLI parsing (no UI launch) and `playlist_url` propagation. |
| Channel `/live`, `/search`, `/c/...`, `/user/...`, `/@handle/videos?...` | `/live` not in ChannelTab; `/search` uses yt-dlp fallback; resolve_browse_id handles `/@handle`, `/c`, `/user` via navigation/resolve_url; `ChannelTab::from_url` suffix check fails if query/fragment present (`/@x/videos?…`) | Strip query/fragment before tab match; add `/live` and `/search` tab kinds if needed; use same channel resolve for all. |
| `vidi <url>` deep links | Only video ID; title=id; channel empty; no list/t/clip/playlist; recent pollution | Use `DeepLink` parser + metadata fill (player response has videoDetails title; or fetch minimal metadata asynchronously without blocking direct start); don't add to Recent until playback succeeds; skip splash only for playable deep links (or open list). Support `watch?v=&list=` and `youtu.be/ID?t=`; document unsupported types. |
| `is_youtube_url` helper | Substring `contains("youtube.com")`/`"youtu.be"` | Replace with host-aware URL parser shared by video_id/classify/youtube URL checks; include tests for `evil.com/?youtube.com=1`, `notyoutube.com`, `music.youtube.com`, `youtube-nocookie.com`. |
| Search playlist results / `ExplorePlaylists` | Search URL has `sp=EgIQAw...`; `classify_url` SearchResults -> `innertube::search_videos`; `videos_from_response` skips playlist lockups so `search_videos` likely returns empty and bails to yt-dlp; yt-dlp entries are playlists, parsed as Video-like rows | Add playlist result model/parser or route playlist searches to a playlist-card list; at minimum test and document current fallback behavior. Related to channel Playlists tab. |
| `Save Playlist` action (`youtube.rs:773-800`) | Builds `watch?v=<id>&list=<split list= from playlist_url>`; empty when no list | Hide/disable when `playlist_url` absent or use stored playlist id; fix custom playlist save for channel tabs/search; test `playlist_watch_url` extraction. |

Other URL utilities:
- `innertube::decode_sp` only replaces `%253D`/`%3D`; okay for current `sp`
  constants, but general query decoding could use `percent_decode_plus`.
- `Classify_url` `ChannelTab::from_url` strips trailing `/` but not
  `?si=...`/`#...`; fix with proper split.

---

## 3. Live streams

### 3.1 Current implementation (verified from code)

- `response_is_live` (`innertube.rs:738-753`) returns true if ANY of:
  - `videoDetails.isLive == true`
  - `videoDetails.isLiveContent == true`
  - `microformat.playerMicroformatRenderer.liveBroadcastDetails.isLiveNow == true`
  - `playabilityStatus.liveStreamability` exists
- `manifest_direct_stream` (`:712-736`) returns `DirectStream` with
  `passthrough: true`, `video_url = hlsManifestUrl` (preferred) else
  `dashManifestUrl`, `audio_url: None`, `video_content_type =
  application/vnd.apple.mpegurl | application/dash+xml`, lengths None, and
  profile user agent. If neither manifest exists, returns `None`.
- `resolve_direct_stream` (`:755-837`):
  - For each profile: `fetch_player_data`; validate `videoDetails.videoId` if
    present; if `response_is_live` then use manifest or return
    `NoFormats("YouTube live streams are not supported by direct playback
    yet")`; otherwise `parse_direct_stream`, with manifest fallback if
    `NoFormats`.
  - Profiles `[VISIONOS, ANDROID_VR, IOS_PRODUCER]`; one session attempt; if
    any error is `StaleSession` (401/403) or `Transient`, refresh session once
    and retry all profiles. `BotCheck`/`LoginRequired`/`AgeGate`/`Unplayable`/
    `RateLimited`/`NoFormats` are not refreshable but still try all 3 profiles.
- `attempt_watch_direct` (`actions.rs:72-95`):
  - If `stream.passthrough`: awaits SponsorBlock fetch (up to 5 s), no
    `StreamProxy` (`proxy = None`), calls
    `mpv_direct_watch_args(stream.video_url, None, title)`, adds
    `--user-agent=<profile UA>` if nonempty. No proxy, no `--audio-file`.
  - `mpv_direct_watch_args` adds `--force-media-title`, mpris title,
    `--ytdl=no`, `--save-position-on-quit=no`, `--msg-level=ffmpeg=error`, URL.
  - Then `attempt_watch_direct` appends chapters/log/start/IPC args, launches
    mpv, and post-exit synthetic audio check is skipped because
    `stream.audio_url.is_none()`.
- On retryable failure log, `watch_video` retries direct (fresh resolve) then
  falls back to yt-dlp `attempt_watch`: `mpv_watch_args(url, title, quality,
  clients)` with `--ytdl-format=ytdl_format(quality)` and pinned
  `extractor-args youtube:player_client=<primary/fallback>`.
- Twitch/Kick paths in `actions.rs` still use `streamlink` for live and
  `mpv_watch_args`/`resolve_stream_url` for VODs/archives; they do not call
  `resolve_direct_stream` or the proxy. Direct changes to `mpv_direct_watch_args`
  and `StartupLogScan` localhost detection are shared only where the same
  watcher/log scanner is used (non-YouTube VODs use `mpv_watch_args`; localhost
  pattern could also match a localhost streamlink URL if one appears, low
  risk but include a regression check).

### 3.2 Verified interactions and edge cases

- **HLS/DASH passthrough vs proxy [V]:** HLS/DASH bypasses `StreamProxy`
  intentionally (finite range proxy cannot serve live manifests). The local
  proxy is never started; no token URL is involved; mpv connects directly to
  `manifest.googlevideo.com`/signed manifest URL with the profile UA.
  `--ytdl=no` prevents mpv's ytdl_hook from invoking yt-dlp Generic on failure.
  Watcher recognizes `manifest.googlevideo.com` failed-open via
  `googlevideo.com` substring.
- **No `Referer`/Origin headers on manifest requests [?]:** mpv receives only
  `--user-agent`; docs 03 §5.3 proposed `--http-header-fields=Referer:
  https://www.youtube.com/`. Whether googlevideo manifests require/benefit from
  Referer/cookies is unverified; add as a testable option, not a guarantee.
  HLS/DASH segments fetched by ffmpeg/mpv also won't carry the profile
  cookies/visitor identity; could be required if manifests start enforcing
  them.
- **DASH untested [?]:** `manifest_direct_stream` falls back to
  `dashManifestUrl` only if no HLS; docs 03 observed VOD responses with
  `hlsManifestUrl` and no `dashManifestUrl`. YouTube DASH manifests may use
  SegmentTemplate/`n` challenges or SABR paths ffmpeg cannot assemble; treat
  DASH as experimental and prefer HLS; if DASH fails, current flow kills
  early only if log says `Failed to open`; otherwise waits/falls back after
  exit. Test with a local/synthetic DASH manifest before relying on it.
- **Live without manifest [V]:** returns `NoFormats` with the old message
  “live streams are not supported by direct playback yet” even though HLS
  passthrough exists; tries all 3 profiles and then falls back to yt-dlp. If
  live formats exist but no manifest, yt-dlp fallback is correct, but the
  message is stale and should say “no HLS/DASH manifest available”.
- **Upcoming / premieres / offline [V]:** A scheduled/upcoming live response
  can have `playabilityStatus.status = LIVE_STREAM_OFFLINE` and
  `liveStreamability` (offline slate with scheduledStartTime). Because
  `response_is_live` checks `liveStreamability` before `parse_direct_stream`
  validates status, it enters the live path, finds no manifest, and reports
  `NoFormats` instead of `Unplayable: LIVE_STREAM_OFFLINE`, and may retry all
  profiles before yt-dlp (whose `PERMANENT_FAILURES` catches `"Premieres in"`).
  Parse playability status first; map offline/upcoming to a typed
  `Upcoming/Offline` error with a clear message; optionally include
  scheduledStartTime; do not run yt-dlp retry loops for a future premiere.
- **Post-live VOD misclassification [V]:** `videoDetails.isLiveContent` is true
  for completed livestreams that are now VODs. `response_is_live` treats this
  as live, so archived streams with `hlsManifestUrl` go through passthrough
  HLS instead of adaptive direct formats, ignoring `VIDEO_QUALITY`/codec
  selection, and skipping the proxy. Use `isLive`/`isLiveNow` for active live;
  treat `isLiveContent && !isLive` as VOD (adaptive path preferred, HLS only as
  fallback if no adaptive formats).
- **`liveStreamability` presence alone [V]:** check verified actual shape
  before assuming existence means live now; safer live predicate =
  `videoDetails.isLive == true || liveBroadcastDetails.isLiveNow == true`.
- **SponsorBlock/progress/resume on live [V]:**
  - `attempt_watch_direct` awaits SponsorBlock (up to 5 s) before live
    playback; skip for passthrough.
  - `attempt_watch_direct` adds `--start=<resume>` and spawns
    `progress::track(socket, video.id)` whenever `watch_progress && !id.empty`,
    including live/passthrough. `PlaybackState.duration` is `None` for live, so
    `progress::update_entry` stores `duration=0.0`; `resume_position` returns
    Some once position >=30 s (`MIN_RESUME_SECS`), and finished fraction is
    never reached (`duration > 0` condition false), so live entries stay in
    `watch_progress.json` up to `MAX_ENTRIES=500`. Reopening the live stream
    passes `--start` (seek into a live HLS window) which can fail or jump.
    Skip progress/resume for passthrough/live (or only for archived VODs), and
    show LIVE via the existing `duration=None` now-playing display.
- **Live quality cap [V]:** `VIDEO_QUALITY` is not applied to HLS passthrough;
  mpv/ffmpeg selects rendition from the master manifest. Document; optionally
  use `--hls-bitrate`/`--ytdl-format` style or leave to mpv.
- **Long live sessions/expiry [?]:** HLS playlist URLs are signed with expiry
  (~6 h observed for media URLs in docs 04). mpv reloads the media playlist
  URL, but if the manifest URL signature expires during a long stream (or
  session/IP changes), there is no refresh hook; fallback requires process exit
  / re-resolve. Same refresh design as VOD (other agent assignment) should
  cover passthrough URLs if feasible or surface failure cleanly.
- **yt-dlp live fallback client pin [V]:** `attempt_watch` passes
  `youtube:player_client=visionos,web` (or custom config). Docs 01/02/04 record
  yt-dlp's policy: for unauthenticated live, yt-dlp appends `android` for muxed
  HLS; `VISIONOS`/`WES` may not return usable live formats or may be
  bot-checked; pinning `visionos,web` overrides yt-dlp's live-specific client
  adjustment. Also `ytdl_format` prefers non-m3u8 formats first, though the
  fallback clauses include `best[height<=q]`/`best`, so muxed HLS may be chosen
  only if format selection reaches it. Proposal: for live/fallback or when
  direct live fails, let yt-dlp use a live-appropriate client list (e.g.
  include `android`/`tv_samsung` or omit the pin for that invocation) and/or
  a dedicated `YTDLP_LIVE_CLIENT`; test with yt-dlp `-F` on one live ID with a
  minimal request budget (do not loop).
- **Upcoming detection + refusal loops:** ensure `watch_video` does not fall
  back to yt-dlp for `Upcoming/Offline`/`BotCheck` unless policy allows; avoid
  repeated profile/yt-dlp requests.
- **Premieres:** a premiere after start behaves like live/VOD depending on
  state; before start is offline/upcoming; handle status and error text.
- **Twitch/Kick unaffected [V]:** streamlink paths and VOD paths unchanged;
  new localhost watcher pattern only matches local proxy URLs; test with
  synthetic startup logs for Twitch/Kick to ensure no new false positives.

### 3.3 Proposed live tests

- Unit fixtures in `innertube.rs`:
  - `response_is_live` true for `isLive=true`/`isLiveNow=true`, false for
    `isLiveContent=true,isLive=false` (post-live VOD) and false for VOD.
  - `LIVE_STREAM_OFFLINE` + `liveStreamability` returns typed Upcoming/Offline
    with scheduled time, not `NoFormats`.
  - Manifest selection prefers HLS, falls back DASH, returns clear error when
    missing; `NoFormats` message is live-specific.
- `player::StartupLogScan`/error summary fixtures: manifest `Failed to open
  https://manifest.googlevideo.com/...` -> RetryableFailure; localhost
  audio/video open failure; `Failed to recognize file format` after local
  headers; live log lines; Twitch/Kick logs unchanged.
- MPV args tests: passthrough args contain `--ytdl=no`,
  `--save-position-on-quit=no`, `--user-agent`, no `--audio-file`, optional
  Referer header; progression args absent for live (`--start` not passed when
  skipping live progress).
- Synthetic/local HLS test: create a tiny local HLS VOD+LIVE-ish fixture with
  ffmpeg in `/tmp/opencode/edge/`, serve over localhost with `python -m
  http.server`; test mpv opening URL with args, IPC progress, EOF/keep-open
  behavior, and optional startup log patterns without touching YouTube.
  DASH fixture likewise if ffmpeg can mux one; document result as synthetic,
  not proof of googlevideo behavior.
- Controlled live probe (only if needed, minimal budget): one live ID, one
  player request/profiles as needed, inspect `hlsManifestUrl`/headers/status;
  do not loop or hammer; store sanitized summary in `/tmp/opencode/edge/`.
- Twitch/Kick regression: existing unit tests + run a local/mock log through
  watcher; verify streamlink/VOD code paths untouched.

---

## 4. Quality, adaptive behavior, codecs, mpv cache, security

### 4.1 Current selection (verified from `innertube.rs:364-604`)

- Video candidates: formats with `mimeType` starting `video/`, direct `url`
  (`format_direct_url` skips non-empty `drmFamilies` and missing/empty URL),
  not cipher/SABR; adaptive formats separately from muxed `formats`.
- Height: `nominal_height` = `min(width,height)` when both present (fixes
  vertical Shorts cap), else `height`, else leading digits of `qualityLabel`.
  `height_limit(quality)` parses leading digits, empty/`best` = None; cap
  rejects `height > limit`.
- Ranking: lexicographic `(height, fps, bitrate)`; `format_bitrate` uses
  `bitrate` first, then `averageBitrate`. Ties keep first encountered. No
  codec, container, audio channel or `averageBitrate` preference.
- Adaptive video chosen if adaptive video+audio exist; muxed chosen only if no
  adaptive pair; muxed result has `audio_url: None`.
- Audio: only adaptive `audio/` formats with direct URL; rank
  `(track_rank, clean_rank, stereo_rank, bitrate)`:
  - `track_rank`: descriptive name = 0, original name = 3, default
    (`audioIsDefault` defaulting true when field absent) = 2, other = 1;
  - `clean_rank`: !isDrc && !isVb = 1 else 0;
  - `stereo_rank`: channels 0 or <=2 = 1 else 0;
  - bitrate = `format_bitrate`.
  Current code therefore selects normal stereo Opus 251 over DRC/VB variants
  on VISIONOS, and prefers "original" over a default dub when both are labeled;
  single-audio videos (no `audioTrack`) have rank 2 and are picked normally.
- Observed format sets (docs 04): VISIONOS exposes H264≤1080p, VP9/AV1 up to
  2160p, stereo AAC/Opus; TV_SAMSUNG exposes richer audio (6ch AC-3/E-AC-3/
  IAMF) but URLs require `n` solving; WEB/ANDROID SABR-only; IOS_PRODUCER/
  ANDROID_VR hit bot checks on probe. Current bitrate-first tie-break lands on
  H264 at 1080p60 (highest bitrate), VP9 at 1440/2160 (higher than AV1); not an
  explicit codec policy.
- `format_length` uses `contentLength` as string or number; if absent proxy
  probes. `video_length` Some skips probe; see proxy mismatch risk.
- `parse_direct_stream` ignores `width/height` fps when height cap; uses `min`
  now. No `expiresInSeconds`/expiry tracking, no ordered fallback candidates.

### 4.2 Codec expectations (AV1/VP9/H264)

- **This laptop (UHD 620, Kaby Lake-R) [V from docs 04]:** VA-API decodes
  H.264/VP8/HEVC/VP9 (Profile0/2), no AV1. `mpv.conf` has `hwdec=auto-safe`,
  `hwdec-codecs=h264,hevc,vp9,vp8`; AV1 falls back to software dav1d. Current
  selection mostly avoids AV1 by bitrate accident at ≤1080p (H264) and
  ≥1440p (VP9) but has no guarantee if a future video lacks VP9 or has AV1
  with higher bitrate.
- **Do not hardcode this laptop's limits in public defaults** (project memory
  docs 04 §4.2): public default should be device-agnostic; add configurable
  preference e.g. `VIDEO_CODEC: auto` with compatibility order `h264,vp9,av1`
  applied only as a tie-break within the highest available `(height,fps)` tier
  (not dropping from 2160p VP9/AV1 to 1080p H264 just for codec), optional
  `PREFER_FPS`, `AUDIO_CODEC`/`AUDIO_TRACK`, `ALLOW_DRC`/`ALLOW_VOICE_BOOST`.
  Users on AV1-capable hardware can set `av1,vp9,h264`; users on this laptop
  set `h264,vp9` locally if desired.
- `ytdl_format` fallback path has no codec preference (only
  `[protocol!*=m3u8]` first); align with codec config if added, preserving
  HLS fallback behavior. Direct `VIDEO_QUALITY` default 1080 is a height cap;
  keep generic default (not laptop-specific).
- Audio/container/audio-track UI and multi-track selection are assigned to
  another agent; this doc notes only the parser/config touchpoints needed to
  avoid conflicts (extend `DirectStream`/format model rather than duplicate).

### 4.3 Adaptive bitrate / bandwidth ideas

Current proxy prefetch is fixed (256 KiB first, 1 MiB chunks, 4 prefetch) with
mpv's own cache; no mid-stream ABR. [P] Low-risk layered approach:

1. **Startup headroom (optional):** time the first range/first chunk or use
   `averageBitrate * 1.3–1.5` vs measured throughput to pick a lower tier only
   when user did not explicitly choose a quality; use `averageBitrate` rather
   than peak `bitrate` for estimates. Keep current highest-tier default when
   measurement is unavailable/ambiguous.
2. **Failure/stall fallback ladder:** retain ordered candidates (selected
   format, same format fresh session, next lower height/fps/codec, yt-dlp
   fallback). On repeated upstream 403/5xx/stall, re-resolve once, then restart
   at current position with next tier. Current `watch_video` retries same
   quality twice then yt-dlp; no lower-tier ladder.
3. **No seamless in-proxy switching:** separate fMP4/WebM tracks have
   different init/index layouts; splicing bytes is unsafe. Mid-playback
   downshift requires restarting mpv at `time-pos` with a new stream (or a
   future local DASH/manifest approach), not proxy byte switching.
4. **Prefetch/cache interaction:** reduce duplicate buffering; current proxy
   4×1MiB per connection + mpv `cache=yes`/150 MiB forward + 75 MiB back on
   this 7.6 GB laptop and video+audio demuxers is significant; make prefetch
   pause-aware/demand-driven and consider direct `--demuxer-max-bytes` /
   `--demuxer-max-back-bytes` overrides or config. Benchmark before changing
   constants; docs 05 has synthetic harness methodology.
5. **No AV1 forced avoidance in public code**; use config as above.

### 4.4 MPV config / demuxer interaction

- Direct args pass no `--cache*`, `--demuxer-*`, `--hwdec*`, or
  `--ytdl-format`; user `mpv.conf` applies. Consequences [V docs 05]:
  - `keep-open=yes` breaks Rust sequence EOF advancement (§1.2);
  - `save-position-on-quit=yes` is overridden to `no` for direct (good) but
    fallback/yt-dlp path still can create watch-later entries for YouTube URLs;
  - `ytdl-format`/codec preferences in mpv.conf are not honored on direct path;
  - user scripts (`sponsorblock.lua`, `youtube-quality.lua`) see localhost URLs
    and do not recognize the video; Vidi's `--ytdl=no` avoids ytdl_hook
    Generic extraction (verified fix);
  - `cache`/demuxer sizes double-buffer with proxy prefetch; consider direct
    overrides for sequence/large memory or document.
- `mpv_direct_watch_args` includes `--audio-file` for adaptive pairs; mixed
  MP4/WebM works in mpv as verified docs 04. For downloads, container matching
  matters (`output_extension` picks mp4/webm/mkv).
- `--chapters-file` works with direct mpv; cleanup/prune issue §1.1.
- `--user-agent` on passthrough manifest: CLI argument placed after URL in
  `attempt_watch_direct` (options appended after URL); existing code does this
  for log/start/IPC and tests rely on args; verify mpv parses later options
  (works in previous tests/docs). Consider building args with URL last for
  clarity.

### 4.5 Multi-instance / localhost proxy security

- Proxy binds `127.0.0.1:0` (IPv4 only), random token in path, exact GET/HEAD;
  no TLS/auth; token is visible in mpv argv (`ps`/`/proc/<pid>/cmdline` for
  same user) and port discoverable via `/proc/net/tcp` or scanning; any local
  process can request/consume the signed stream or cause traffic; a browser
  page can issue no-cors GETs to localhost (cannot read response, but can
  consume bandwidth). Token prevents accidental collisions/probing, not
  hostile local processes; document threat model. Consider rejecting unexpected
  `Host` headers (DNS rebinding), keep only loopback bind, avoid logging URLs
  with tokens; token PRNG not crypto (local scope).
- Direct passthrough passes signed manifest URL directly to mpv argv (visible
  to local processes) whereas proxied paths hide media URLs from argv; same
  local-user threat model. Don't log signed URLs or cookies.
- Multi-instance:
  - each process gets its own proxy port/token and mpv IPC socket
    (`socket_path` pid+nanos), log path pid+nanos; no cross-instance collision.
  - shared `watch_progress.json`, `recent.json`, `saved_videos.json`,
    `browse_ids.json`, custom playlists, caches use non-atomic read-modify-write
    without locking; concurrent instances can lose updates. Atomic
    temp+rename and/or flock recommended; same for `.chapters`/log pruning.
  - `prune_stale_mpv_files` could remove another long-running instance's files
    only after 24 h; okay but `.chapters` not handled.
  - two instances sharing same mpv IPC? unique sockets; okay. If multiple
    proxies exist, local scanner sees multiple ports; token per instance.

### 4.6 Session, cookie expiry, rate limiting

- Session cache (`innertube.rs:288-362`): `PlayerSession { api_key,
  visitor_data, sts, cookies }` cached 300 s in global std Mutex; no
  single-flight; concurrent direct resolves could each fetch homepage.
  `fetch_player_session` GETs YouTube homepage with `PREF=hl=en&gl=US`;
  `collect_cookies` currently joins all non-empty Set-Cookie name=value pairs
  without expiry/domain/path filtering (forwards expired `__Secure-YEC` per
  docs 01/02), does not preserve `PREF` into player request, does not merge
  player response `Set-Cookie`/`responseContext.visitorData`; no `SOCS=CAI`
  consent cookie (regional risk docs 02). Player request sends profile UA,
  client headers, visitor id, Origin, optional cookie header.
- Refresh behavior: `cached_player_session(refresh=true)` called only if
  `session_attempt==0 && saw_refreshable`; `refreshable` only
  `StaleSession`/`Transient`. One homepage refresh + retry all 3 profiles
  worst case. `fetch_player_session` error retried once too (`session_attempt==0`
  branch refreshes/retries homepage once) even without HTTP status handling.
- Rate limiting: HTTP 429 maps to `RateLimited` (not refreshable, but still
  tries all 3 profiles), no `Retry-After`, no global cooldown, no jitter;
  `watch_video` still runs yt-dlp fallback after RateLimited/BotCheck. Docs 02
  recommends honoring Retry-After, backoff/cooldown, no profile loop on
  permanent/bot check, max 2–3 player requests per watch, shared circuit
  breaker across list/search/feed requests. List/search `post()` uses static
  `CLIENT_VERSION` now updated to `2.20261217.11.00` (fixed from stale) but
  still uses fixed Chrome/124 UA, no visitorData/cookies/api key, and no
  cooldown; `fetch_subscription_feed` concurrency semaphore 8, avatars 3.
  Consider sharing session/visitor identity with `post()` (low-budget test
  first) and a global rate-limit/backoff breaker; do not rotate visitorData in
  tight loops.

---

## 5. Reliability, auth, and anti-bot considerations

### 5.1 One bounded refresh vs no retry

Current state [V]:

- Direct resolve: 1 session attempt × 3 profiles; refresh homepage + 3
  profiles once if any profile error is `StaleSession` (HTTP 401/403) or
  `Transient` (network/parse JSON). Worst case 2 homepage GETs + 6 player
  POSTs; all-BotCheck worst case 3 player POSTs + cached homepage.
- `watch_video` playback: up to 2 direct attempts (each resolve + proxy +
  mpv), then yt-dlp attempts primary twice + fallback web once (only continuing
  while `should_retry_playback(log)` is true and not permanent); direct errors
  may be lost (§1.1).
- BotCheck/LoginRequired/AgeGate/RateLimited/Unplayable still try all 3
  profiles and then yt-dlp fallback; only `should_retry_playback` limits yt-dlp
  repeats based on log strings. README says bounded attempts; implementation
  is bounded but still rotates all profiles for permanent errors and always
  falls back.

Proposed policy [P]:

- Keep one shared session snapshot; refresh once only on explicit stale
  session/network/5xx errors, with single-flight async mutex and small jitter
  (current 150 ms sleeps look scripted; use a few hundred ms–seconds or
  Retry-After).
- On `BotCheck`: stop direct rotation (or at most one alternate tokenless
  profile if policy says so), do not auto-refresh/yt-dlp unless user opted into
  auth/fallback; surface actionable message/cooldown. On `RateLimited`/HTTP
  429: honor `Retry-After`, set global cooldown, do not rotate/fallback
  immediately. On `LoginRequired`/`AgeGate`: detect auth-required category
  (private/members/age/community/region) from reason/errorScreen; no retry;
  message explains login/browser/cookies path. On `Unplayable`: inspect reason
  (`Video unavailable`, `private`, `members`, `country`, `Premieres in`) and
  map user message; skip fallback for permanent. On `NoFormats`/
  `ClientRejected`: try next profile once, then one yt-dlp fallback. On
  `Transient`: bounded retry/fallback. Track per-profile/per-video cooldown
  optional; no rapid visitor rotation.
- Bound total requests per user action (e.g., <=2 player POSTs if no refresh,
  <=1 alternate profile, <=1 yt-dlp attempt for permanent classes); ensure
  `RateLimited` does not multiply into yt-dlp.

### 5.2 Optional cookies/auth delegation to yt-dlp

Verified [V docs 02]: direct profiles (`VISIONOS`, `ANDROID_VR`,
`IOS_PRODUCER`) are cookie-incompatible per yt-dlp policy and Vidi computes no
`SAPISIDHASH`; injecting browser cookies into direct requests would be an
incoherent fingerprint. Prefer explicit opt-in yt-dlp delegation:

- Config proposal (names to confirm): `YOUTUBE_AUTH: off|ytdlp` (default off),
  `YTDLP_COOKIES: /path/to/cookies.txt` (Netscape), and/or
  `YTDLP_COOKIES_FROM_BROWSER: firefox|chrome[:profile]`; store only paths/name
  in `vidi.conf`, never cookie contents; validate file permissions (reject
  group/world-readable, warn), never log paths? paths okay but no contents;
  clear/opt-in.
- When enabled, pass `--cookies <path>` / `--cookies-from-browser <spec>` only
  to yt-dlp invocations (fallback playback via mpv `ytdl-raw-options-append`,
  downloads, metadata if needed), never to direct InnerTube requests. Note
  yt-dlp skips cookie-incompatible clients when authenticated; adjust pinned
  client list for auth (`web`, `tv_downgraded`, `tv_samsung` per docs 02) or
  let yt-dlp choose; consider routing auth-required videos directly to yt-dlp
  when `YOUTUBE_AUTH=ytdlp` so private/members/age content works without a
  failed anonymous direct attempt (or after direct returns LoginRequired/
  AgeGate).
- Message when auth error and auth off: “Sign-in/age/members-only; enable
  yt-dlp cookies in vidi.conf or open in browser.” Do not claim cookies solve
  bot checks/PO tokens; docs 02 §5.3 covers caveats (account flags, cookie
  rotation, PO tokens bound to DataSync, privacy).
- Tests: config load/validation, yt-dlp/mpv arg builders include cookie flags
  only when configured and only for YouTube, no cookie fields in logs/status,
  permission validation unit tests.

### 5.3 `YTDLP_CLIENT` defaults/config and yt-dlp version

- Verified current default is `visionos,web` (`player.rs:825`,
  `config.rs:43`, template `config.rs:606`, README). `YTDLP_CLIENT` is not used
  by direct profiles (`innertube.rs:130-134` hardcodes profiles); it affects
  yt-dlp fallback/queue/playlist/download paths. If adding direct profile
  config (docs 01/04/05 suggest), introduce e.g. `DIRECT_CLIENT` separately
  rather than overloading `YTDLP_CLIENT`; keep `YTDLP_CLIENT` for yt-dlp.
- Clarify in README/config template: upstream yt-dlp defaults are
  `tv_samsung,visionos` with JS runtime / `visionos` without; Vidi pins
  `visionos,web` to avoid yt-dlp defaults drifting; `tv_samsung` URLs require
  `n` solving/JS (docs 04), so do not blindly change Vidi default to
  `tv_samsung,visionos` without an n-solver. Existing user configs with an old
  value are used verbatim; document checking with `vidi.conf`.
- `MIN_YTDLP_VERSION` 2026.08.19 remains; `check_yt_dlp_version` warns when
  installed old; no check for yt-dlp absence outside missing list; no check for
  JS runtime/PO plugin; document external yt-dlp setup for live/auth cases.
- yt-dlp fallback live client pin issue is §3.2; consider a dedicated live
  fallback client list or omit pin for live invocation.

### 5.4 Startup dependency checks / docs

- Add `ffmpeg` to README Dependencies (needed for direct downloads/audio
  transcode and common yt-dlp postprocessing) and `check_dependencies`
  (warning with purpose; maybe only when YouTube enabled or downloads
  possible). Check executable bit in `binary_exists`; `split_whitespace().next`
  handles configured player args but paths with spaces not; document.
- README updates:
  - clarify direct path scope vs `PLAYBACK_ANIMATION: false`;
  - add Live limitations (HLS manifest only, no offline/premiere direct,
    SponsorBlock/progress skipped, yt-dlp fallback client caveat);
  - clarify SponsorBlock direct = chapters (marks, not auto-skip), downloads
    with SponsorBlock use yt-dlp;
  - update retry/troubleshooting wording to actual direct + yt-dlp attempts and
    typed bot/auth/rate-limit guidance (no “the video itself is the problem”);
  - mention `ffmpeg`, `ffprobe` not needed, `YTDLP_CLIENT` verified default and
    existing config override;
  - expand config table to include `DOWNLOAD_DIRECTORY`, `NO_OF_RECENT`,
    `NO_OF_SEARCH_RESULTS`, `SHOW_SHORTS`, `SPLASH_SCREEN`, etc.;
  - update `vidi --help` URL list after URL parser changes (clips/t/music/
    playlists if supported) or keep it accurate to supported subset.
- `config.rs` template: document direct path is streaming via localhost proxy
  (no config needed), SponsorBlock behavior, any new quality/codec/cookie/
  live settings; preserve existing config compatibility.

---

## 6. Ranked proposals, touchpoints, effort/impact, and test plan

Ranking prioritizes user-visible correctness and low risk. Impact/Effort are
estimates; tests are expected alongside each change (unit tests by default, no
network except explicitly budgeted manual probes).

| Rank | Proposal | Impact | Effort | Primary touchpoints | Tests / verification |
|---|---|---|---|---|---|
| 1 | **Fix `watch_video` state/error/stop/resume semantics**: propagate attempt errors, keep direct+ytdlp failure reasons (classified), update resume before fallback, honor stop flag within attempts, mark Recent/watched only on actual playback/completion, skip SponsorBlock on live, prune `.chapters`, enforce `PLAYER` policy | High | Low-Med | `events/actions.rs:53-222`, `player.rs:542-550`, `player.rs:873-887`, `player.rs:938-969`, `app.rs` | Pure helpers for failure composition/resume/watched predicate; mock outcomes; args tests; no network |
| 2 | **Make Play All/Queue sequence reliable**: `--keep-open=no` or IPC EOF outcome, preserve queue tail on stop, stop/fail policy, `n`/`p` Next/Prev, populate `playlist_url`/honor context, non-animated parity or documented fallback, item-limit status | High | Med | `events/actions.rs:373-440`, `events/list.rs:813-856`, `player.rs:461-561`, `models.rs`/`youtube.rs` playlist parsing | Sequence driver unit tests; arg tests; local fake-video/mpv test with `keep-open=yes` temp config; queue tail tests |
| 3 | **URL/deep-link handling**: `DeepLink` parser; `t=` start; `/clip/` resolver + `--start/--end`; clip/playlist CLI handling; music playlist/browse policy; `RD` mixes; channel `/playlists` tab/playlist cards; host-aware URL helper; `Save Playlist` fix; help text | High | Med-High | `youtube.rs:200-254`, `main.rs:36-68,128-136`, `innertube.rs:1513-1609,1426-1441`, `events/actions.rs:688-725`, `events/list.rs:887-935`, `ui/`, `models.rs` | Table-driven URL/CLI tests; fixture JSON tests for playlists/mixes/music; no live probes or one controlled fixture check |
| 4 | **Live correctness**: fix live predicate (`isLive`/`isLiveNow` only), parse `LIVE_STREAM_OFFLINE`/upcoming/premiere typed error, skip SponsorBlock/progress/resume for live, clear no-manifest message, optional Referer headers, live-appropriate yt-dlp fallback clients, long-stream expiry note | Med-High | Med | `innertube.rs:712-837`, `events/actions.rs:72-129`, `player.rs:873-887`, `progress.rs`, `player.rs:825-859` | Fixture tests for live/offline/VOD flags/manifests; watcher log fixtures; synthetic local HLS test; minimal controlled probe if needed |
| 5 | **Direct download hardening**: reject passthrough, YouTube identity guard, add `ffmpeg` dependency/check, no-playlist single download, progress/cancel/bounded semaphore, stderr tails/output path, tests for container/sanitize/passthrough | Med | Low-Med | `download.rs`, `events/actions.rs:441-533`, `player.rs:1042-1085`, `main.rs:193-241`, `README.md` | Unit tests for helpers and args; temp dir integration with local ffmpeg fixture URL (synthetic upstream) |
| 6 | **Proxy lifecycle/backpressure/error visibility**: JoinSet/cancellation on drop, 503 at cap, validate first body bytes before headers, demand-driven/global prefetch limit, bound reconnect totals, case-insensitive Range/HEAD Host, proxy error channel to playback failure | Med-High | Med | `stream_proxy.rs` (all), `events/actions.rs`, `player.rs` | In-process synthetic upstream integration tests: routing/methods/HEAD/Range/200-ignore/truncate/priorities/drop/cancel/paused stream count/content-type |
| 7 | **Buffering cancellation + terminal/process safety + single IPC session**: cancelable `while_buffering`, RAII terminal guard, kill/reap child on error, process group for non-animated, share IPC state/progress tracker | Med | Med | `player.rs:360-416,461-626`, `events/actions.rs`, `progress.rs`, `main.rs` | Guard unit tests; fake Unix socket IPC tests; mock player cancel/error harness; no TTY manual check optional |
| 8 | **Resolver/error policy and anti-bot hygiene**: classify reasons into user messages, per-class fallback policy, honor 429/Retry-After/cooldown, single-flight session refresh, reduce profile rotation for permanent errors; error summary redaction | Med-High | Med | `innertube.rs:52-134,288-362,518-604,648-837`, `events/actions.rs:133-222`, `player.rs:972-1006` | Unit tests per `ResolveErrorKind` and fixture playability JSON; request-count fake HTTP client tests (no real YouTube); logger/redaction tests |
| 9 | **Session/cookie/rate-limit robustness**: proper in-memory cookie jar (expiry/domain/merge/PREF/SOCS), adopt visitorData rotation, single-flight async session, reuse session for list/search, global cooldown; optional yt-dlp cookie delegation config | Med (risk reduction) | Med-High | `innertube.rs:239-362`, `config.rs`, `player.rs:840-859,1042-1085`, `README.md` | Unit tests with synthetic Set-Cookie headers; arg tests for cookie flags; no live cookie probes |
| 10 | **Quality/adaptive options**: format model extension (itag/codec/avg bitrate/fallback candidates/audio tracks), codec/fps/audio config, averageBitrate selection, startup headroom/lower-tier fallback ladder, mpv cache override docs/options | Med | Med-High | `innertube.rs:136-152,364-604`, `config.rs`, `player.rs`, `events/actions.rs`, `README.md` (coordinate with quality UI agent) | Fixture tests for codec/DRC/vertical/muxed/fallback ordering; no laptop-specific defaults; synthetic bandwidth/fallback tests |
| 11 | **Docs/config/startup dependency sync**: `ffmpeg`, direct scope caveats, live limitations, YTDLP_CLIENT clarification, template keys, help text | Med (usability) | Low | `README.md`, `main.rs`, `config.rs` | Snapshot/doc review; `--help` output; config template test/load |
| 12 | **File/concurrency hygiene**: atomic/locked JSON writes for progress/recent/saved/browse cache/custom playlists, test cache isolation, `.chapters` pruning, async file I/O | Low-Med | Low-Med | `progress.rs`, `youtube.rs`, `innertube.rs`, `player.rs` | Temp-dir tests (fix existing progress test mutating live cache); concurrent writer test |

Suggested order of implementation: 1 → 2 → 11 (quick doc sync) → 5 → 4
→ 3 → 6 → 7 → 8 → 9 → 10 → 12, adjusting if quality UI/subtitles agents
land overlapping changes first.

### 6.1 Test plan details

**Unit tests (no network):**

- `innertube.rs`: direct parser table:
  - format selection: H264/VP9/AV1 tie behavior, height cap, vertical
    `min(width,height)`, muxed-only fallback, DRM/cipher skipped, NoFormats;
  - audio: original > default > other > descriptive, DRC/VB exclusion,
    stereo preference, missing `audioTrack`, all-DRC fallback;
  - live: `isLive`/`isLiveNow` vs `isLiveContent` post-live VOD,
    `LIVE_STREAM_OFFLINE`/liveStreamability/upcoming, HLS preferred over DASH,
    no manifest error, manifest fallback after NoFormats;
  - continuation token nested forms; playlist lockups (`VIDEO`, `SHORTS`,
    `PLAYLIST`, `PODCAST`) parse/skip.
- `youtube.rs`: `video_id_from_arg` and `classify_url` table for all URL cases
  in §2.2 (watch/shorts/live/embed/v/youtu.be/music/no-cookie, `t=`/start,
  playlist, watch+list, RD/mixes, channel tabs with query, `/playlists`,
  `/clip/`, non-YouTube hosts, bad IDs); host-aware `is_youtube_url`; playlist
  URL extraction for `Save Playlist`.
- `player.rs`: `mpv_direct_watch_args` (`--ytdl=no`,
  `--save-position-on-quit=no`, `--keep-open=no` for sequences, user-agent for
  manifest, no audio-file for muxed/passthrough); `StartupLogScan` local
  video/audio failures, googlevideo/manifest failures, audio=eof, truncated/
  format failures, Twitch/Kick logs; `playback_error_summary` priority/
  redaction; `should_retry_playback`/`failure_is_permanent`; yt-dlp arg
  builders with/without SponsorBlock, clients, cookies flags; quality selector
  and codec preference if added.
- `stream_proxy.rs`: extend pure `parse_range`/`parse_content_range` tests
  (case-insensitive units, malformed/multi-range/suffix); add async integration
  tests with an in-process `TcpListener` synthetic upstream:
  - exact tokenized route `/video`, `/audio`, 404 for `/video/audio`/wrong
    token, GET/HEAD/405 method, 404 missing audio;
  - Range variants, 200-ignoring-Range rejection, 206 Content-Range mismatch,
    truncated body, header timeout, oversized request, zero length, content
    type sanitization;
  - connection cap behavior, Drop cancellation (upstream connection closed),
    paused client prefetch bound, reconnect budget.
  Use `tokio::net::TcpListener`/oneshot shutdown; no external network.
- `actions.rs`/sequence: extract pure helpers for failure message composition,
  resume selection, Recent/watched predicate, sequence stop/queue-tail
  decisions; mock `watch_video` or pass outcome list; verify no queue clear on
  stop, `q` prevents fallback, direct error included.
- `download.rs`: sanitize (already), container extension matrix, passthrough
  rejection, YouTube guard, args include `--no-playlist` for single download;
  test temp dir with a tiny local fixture file/proxy if needed.
- `sponsorblock.rs`: categories/parse/chapters existing tests; cache lookup/
  expiry if added; skip live paths.
- `config.rs`: default `YTDLP_CLIENT` is `visionos,web`; template contains
  current keys; new keys parsing/validation; cookie path permission validation.

**Test isolation note:** existing `progress::tests::progress_file_roundtrip`
writes to the real `config::youtube_cache_dir()` (`~/.cache/vidi/...`). Run
`cargo test` with isolated `XDG_CACHE_HOME`/`XDG_CONFIG_HOME` under
`/tmp/opencode/edge/test-home` or refactor tests to inject temp paths; do not
run tests against a live vidi cache.

**Local synthetic integration (no YouTube traffic):**

- Generate tiny media + HLS/DASH fixtures with `ffmpeg` into
  `/tmp/opencode/edge/fixtures/`; serve via Python/`tokio` HTTP server; run mpv
  with direct args through a test harness or a temporary `vidi` config/
  debug mode; verify:
  - proxy Range/seek/eof behavior and paused-prefetch upstream connection count;
  - HLS passthrough opens, HEAD/keep-open/stop behavior, SponsorBlock absent,
    progress/resume skipped for live fixture;
  - local HLS manifest failure logs trigger watcher RetryableFailure and
    fallback path selects yt-dlp (can stub yt-dlp path or inspect args);
  - sequence with `keep-open=yes` temp mpv config advances only if
    `--keep-open=no`/EOF handling works.
- Keep all generated media/logs under `/tmp/opencode/edge/`; do not commit.

**Controlled live/network checks (minimal, explicit budget):**

- Only if needed to resolve [?] items: one live ID, single homepage + minimal
  player request per chosen profile; inspect manifest/fields; record sanitized
  results in `/tmp/opencode/edge/live-probe.md` (no cookies/visitor IDs/signed
  URL full query values). Do not run repeated profile loops, do not retry bot
  checks, and do not hammer YouTube. Docs 01–05 already contain the verified
  matrices from 2026-12-20; prefer those over new probes.
- For music playlists/channel Playlists tab, prefer one fixture/request check
  with a public URL only if implementation needs confirmation; otherwise leave
  as [?] documented.

**Manual UI/regression checklist:**

- Animated single watch: success, direct resolve error, proxy error, audio-only
  failure (synthetic upstream 403/empty audio), bot-check message, `q` stop
  during buffering (should cancel once implemented), `q` during fallback.
- Animated Queue/Play All: natural EOF advance, stop mid-queue preserves tail,
  failed item policy, `n`/`p`, recent/watched only for played items, queue
  replay.
- Non-animated Queue/Play All: regression behavior; document/verify no direct.
- Live: local HLS fixture; if live network probe allowed, one live video and
  one upcoming/offline URL; verify no SponsorBlock/progress resume; verify
  Twitch/Kick live/VOD paths unchanged.
- Downloads: direct video mux, audio-only mp3, SponsorBlock fallback, missing
  ffmpeg warning, HLS reject/fallback, duplicate press/concurrency, progress/
  cancel if added.
- Two vidi instances with isolated HOME/XDG dirs: concurrent progress/recent
  updates; proxy ports/tokens unique; temp file pruning.

---

## 7. Open questions / needs live confirmation [?]

1. Does `hlsManifestUrl` from current VISIONOS/other profiles require a
   `Referer`/Origin header or cookies on `manifest.googlevideo.com`/segments?
   What is the exact HLS/DASH manifest response status/body on live streams in
   the current environment (docs 03 probe hit bot check for live)?
2. Does `dashManifestUrl` occur for current live streams, and can mpv/ffmpeg
   play it without `n`/PO/SABR handling?
3. Does `music.youtube.com/playlist?list=` work through `browse VL<id>` with
   WEB context, or does it require `WEB_REMIX`?
4. What exactly does yt-dlp's flat playlist return for a channel `/playlists`
   tab (playlist cards), and how does Vidi currently display it on this
   machine? Confirm with a single request/manual check before replacing with
   Innertube lockup parsing.
5. Does `youtube://`/`RD...` mix URL without `v=` have an anchor video, or must
   yt-dlp be used for that case?
6. Does yt-dlp with pinned `visionos,web` succeed on live streams, or does it
   need default `android`/`tv_samsung` live client adjustments? Confirm with
   minimal request budget.
7. Does `keep-open=yes` affect other user setups in practice (it is verified
   in the local mpv.conf and likely common); confirm explicit `--keep-open=no`
   interaction with `save-position-on-quit=no`/direct args in a local mpv test.
8. Are `isLiveContent` post-live VODs actually returning `hlsManifestUrl` and
   being played via passthrough today? Verify with fixture/real archive if
   allowed; code inspection confirms the predicate would route them there.
9. Are `iv`/`j`/other URL query params or playlist URLs with `si=`/tracking
   params common in clipboard/deep links that need stripping in the shared URL
   parser?

---

## 8. References

- Docs 01–05 in this directory (clients/player, bot check/auth, feature
  parity, formats/quality, proxy/mpv) for verified 2026-12-20 probe results and
  original recommendations.
- Current source: `src/main.rs`, `src/innertube.rs`, `src/stream_proxy.rs`,
  `src/player.rs`, `src/events/actions.rs`, `src/events/list.rs`,
  `src/youtube.rs`, `src/progress.rs`, `src/config.rs`, `src/download.rs`,
  `src/sponsorblock.rs`, `README.md`.
- Temp workspace for future artifacts: `/tmp/opencode/edge/` (do not commit
  generated media, signed URLs, cookies, or session data).
