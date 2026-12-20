# 08 — Direct downloads, Download All, and SponsorBlock for direct downloads

Research + documentation only. No source files, git state, or commits were changed.
Date: 2026-12-20 UTC (same research session as docs 01–05).  
Codebase: Vidi `v0.6.11` (`e937a4b`) plus the existing uncommitted working-tree
changes (`src/download.rs`, `src/sponsorblock.rs`, direct-playback changes in
`src/innertube.rs`, `src/stream_proxy.rs`, `src/events/*`, `src/player.rs`).

Legend used below:

- **[V]** — verified by reading the current working tree, local installed tools,
  or the local synthetic ffmpeg experiments described in §9. No live YouTube
  requests were made while producing this document (`docs/01-05` already contain
  the live probes; do not repeat them).
- **[R]** — reference from the installed `yt-dlp 2026.12.12` source
  (`/usr/lib/python3.14/site-packages/yt_dlp/`) or docs 01–05.
- **[P]** — proposal; not implemented and not a guarantee of YouTube API
  behavior.

Temp experiment artifacts live only under
`/tmp/opencode/downloads/sponsor-cut-test/` (synthetic lavfi media, not
committed). Do not commit or reproduce signed media URLs/session material.

---

## 0. Executive summary

### What is implemented today [V]

- **Single video / audio-only downloads** go direct when `SPONSORBLOCK` is
  empty (`src/events/actions.rs:441-533`, `src/download.rs:66-149`):
  `resolve_direct_stream` → `StreamProxy::start` → `ffmpeg` (video `-c copy`
  mux, audio transcode to mp3 192k). On any direct failure the action falls
  back to yt-dlp.
- **SponsorBlock on direct playback** is implemented as chapter marking
  (`src/events/actions.rs:53-125`, `src/sponsorblock.rs:53-155`): segments are
  fetched concurrently with proxy startup/session resolution, written as
  `;FFMETADATA1` chapters and passed via `--chapters-file`; the temp file is
  removed after mpv exits. There is no auto-skip and no download cutting.
- **Direct downloads with `SPONSORBLOCK` set are skipped**; the action takes
  the old yt-dlp path (`actions.rs:452-466`, `:500-514`), which passes
  `--sponsorblock-remove`.
- **`Download All` and `Download All (Audio Only)` are entirely yt-dlp**
  (`actions.rs:534-588`). They use `video.playlist_url` or fall back to
  `video.url`, run `player::run_background` with stdout/stderr nulled, and emit
  only start/complete/error messages. There is no Rust playlist enumeration,
  per-item progress, cancellation, batch fallback, or dedupe.
- `Download All` on a video opened from a **channel tab** downloads only that
  one video because `channel_tab_videos` never sets `playlist_url`
  (`src/innertube.rs:1528-1549`; `src/events/actions.rs:535-538`).
- **No ffmpeg dependency check** in `check_dependencies` (`src/main.rs:193+`),
  no progress reporting in `AppEvent` (`src/app.rs:11-81`), no download job
  tracking/cancellation, no `.part` temp files, and yt-dlp errors are just
  `"Process exited with …"` because `stderr` is discarded (`src/player.rs:775-788`).
- The current `StreamProxy` is one ephemeral local HTTP server per download,
  dropped after ffmpeg exits. `download()` does not reject `passthrough`
  (HLS/DASH manifest) streams before handing them to ffmpeg.

### Highest-leverage remaining gaps (ranked)

| Priority | Gap | Effort | Impact | Primary touchpoints |
|---|---|---|---|---|
| P0 | Capture ffmpeg/yt-dlp stderr, stream progress, write temp `.part` files + atomic rename, kill children on cancel/exit | Low–Medium | High reliability/UX | `download.rs`, `player.rs`, `app.rs`, `events/mod.rs` |
| P0 | `Download All` direct batch: enumerate playlist/tab, dedupe, skip unavailable, bounded concurrency, per-item fallback + summary | Medium | High | `innertube.rs`, `youtube.rs`, `download.rs`, `events/actions.rs`, `events/list.rs`, `app.rs` |
| P0 | Propagate source URL/context from list screens to Video Actions so channel-tab Download All works; fallback yt-dlp for unsupported sources | Low–Medium | High (currently silently downloads one video) | `app.rs`, `events/list.rs`, `events/actions.rs` |
| P0 | SponsorBlock model: strict `actionType`/category separation, duration validation, caching; direct cutting for audio-only; explicit fallback rules for video | Medium | High | `sponsorblock.rs`, `download.rs`, `events/actions.rs` |
| P1 | Download quality / audio format / bitrate / container options (config + optional picker); mirror options in yt-dlp args | Medium | Medium–High | `config.rs`, `app.rs`, `player.rs`, `download.rs`, `ui/` |
| P1 | Retry once on 403/expired URLs (re-resolve), classify errors, incremental progress parsing, skip-existing and filename collision handling | Medium | Medium–High | `download.rs`, `stream_proxy.rs`, `innertube.rs` |
| P1 | `StreamProxy` refresh support and early upstream-status propagation (per docs 04/05 P0/P1) | Medium | High for long downloads/queue | `stream_proxy.rs`, `innertube.rs` |
| P2 | Direct video re-encode cutting mode, chapters-embedded downloads, partial Range resume | Medium–High | Medium (CPU/battery cost, edge cases) | `download.rs`, `sponsorblock.rs` |
| P2 | Format picker using the proposed `DirectStream` format model from doc 04 | Medium–High | Medium | `innertube.rs`, `app.rs`, `ui/` |

---

## 1. Verified current state [V]

### 1.1 Single-direct download implementation

`src/download.rs:66-149`:

```rust
pub(crate) async fn download(
    video: &Video,
    quality: &str,
    download_dir: &Path,
    audio_only: bool,
) -> Result<PathBuf>
```

Flow and observations:

1. Extracts a YouTube ID from `video.id` then `video.url` using
   `youtube::video_id_from_arg`; non-YouTube input returns `"not a YouTube
   video"`.
2. Audio-only forces `quality = "best"` (`download.rs:75`); video uses the
   caller's `quality` (from `YoutubeConfig::video_quality`, default `"1080"`).
3. `resolve_direct_stream(video_id, selected_quality)` returns `DirectStream`
   with video URL/content-type/length, optional audio URL/content-type/length,
   UA, and `passthrough` (`innertube.rs:41-51`).
4. `StreamProxy::start(&stream)` (`download.rs:79`) always starts a local
   proxy; ffmpeg is handed `http://127.0.0.1:<port>/<token>/video` and `/audio`
   rather than the signed Googlevideo URLs.
5. Filename components are built with `sanitize_component`
   (`download.rs:6-27`): characters `/ \ NUL : * ? " < > |` and control
   characters become `_`; result is trimmed and leading/trailing `.` removed;
   empty becomes `"Unknown Channel"` or the video ID. There is **no length cap**
   and **no collision handling**. Title/channel come from the `Video` struct,
   not from the player response (`videoDetails`).
6. Output layout:
   - video: `<download_dir>/videos/individual/<channel>/<title>.<ext>`
   - audio: `<download_dir>/audio/individual/<channel>/<title>.mp3`
7. Video extension logic (`output_extension`, `download.rs:29-47`):
   - no audio: `webm` if content type contains webm, `mp4` if mp4, else `mkv`;
   - audio present: `mp4` only if both are mp4, `webm` only if both are webm,
     else `mkv`.
8. Audio ffmpeg command (`download.rs:88-105`):

   ```
   ffmpeg -nostdin -y -hide_banner -loglevel error \
     -i <proxy_audio_or_video> -vn -c:a libmp3lame -b:a 192k \
     -metadata title=<video.title> <path>
   ```

   `proxy.audio_url.unwrap_or(proxy.video_url)` means muxed-only streams use
   their single input; it also would feed a passthrough HLS manifest URL into
   ffmpeg (fails, see gaps).
9. Video ffmpeg command (`download.rs:123-139`):

   ```
   ffmpeg -nostdin -y -hide_banner -loglevel error -i <proxy_video> \
     [-i <proxy_audio> -map 0:v:0 -map 1:a:0 | -map 0:v:0 -map 0:a:0?] \
     -c copy <path>
   ```

   No `-metadata`, no `-progress`, no `-nostats`, `-y` overwrites the final
   path directly.
10. On non-zero ffmpeg status the file is removed and errors are summarized to
    the last 3 non-empty stderr lines via `stderr_tail` (`download.rs:49-64`).
    On a spawn error (`failed to run ffmpeg`) the file is not removed and the
    raw OS error is returned. There is no timeout, no kill-on-cancel, and no
    atomic temp file.
11. `proxy` is dropped after the block (`download.rs:147`), which aborts the
    proxy's accept/serve task (`StreamProxy` `Drop`, `stream_proxy.rs:20-25`).
    On early `?` returns before `drop(proxy)` the local guard still drops it,
    but an ffmpeg child already spawned is not killed if the async task is
    dropped.
12. Unit tests cover only `sanitize_component` and `output_extension`
    (`download.rs:151-169`).

Action dispatch (`src/events/actions.rs:441-533`):

- `"Download"` and `"Download (Audio Only)"` clone the video/config, spawn a
  task, send `AppEvent::DownloadStarted(msg)`, then:
  - if `sponsorblock.trim().is_empty()`, call `download::download`; on success
    send `StatusMessage("Download complete: <title>")` (or audio variant) and
    return; on error store `direct_error`;
  - otherwise (or after direct failure) call `run_ytdlp_download`, which builds
    `player::ytdlp_download_args` / `_audio_args`, appends
    `--sponsorblock-remove <cats>` only for YouTube URLs
    (`player.rs:1024-1030`), and runs `player::run_background`.
- `run_background` (`player.rs:775-788`) uses `Command::status()` with
  `stdout`/`stderr` nulled; a failed process yields only
  `"Process exited with <status>"` (no yt-dlp error reason).
- `AppEvent::DownloadStarted` and `StatusMessage` both only set the status-bar
  text (`src/events/mod.rs:194-200`; `src/app.rs:389-399`); `Error` clears
  `app.loading` and sets an error message. There is no job object, progress
  percentage, speed, queue, or cancel key. Multiple downloads run as
  uncoordinated spawned tasks and only the last message survives in the status
  bar.

### 1.2 `Download All` / `Download All (Audio Only)` today [V]

`actions.rs:534-588`:

- Source URL is `video.playlist_url.clone().unwrap_or_else(|| video.url.clone())`.
- Both actions spawn one yt-dlp process:
  - video: `ytdlp_download_args(&playlist_url, &dl_dir, &clients)`;
  - audio: `ytdlp_download_audio_args(&playlist_url, &dl_dir, &clients)`;
  - both append `ytdlp_sponsorblock_args(&sb, &playlist_url)`.
- They emit `DownloadStarted("Downloading all…")` (or audio), run
  `run_background`, then `StatusMessage("Download all complete.")` or
  `Error("Download all failed: Process exited with …")`.
- No playlist enumeration in Rust, no item count, no progress, no cancel, no
  dedupe/skip-existing control, no per-item error handling, no `--ignore-errors`
  or `--playlist-end` flag in the generated args.

Why `playlist_url` is often absent:

- `innertube::playlist_videos` sets `Video.playlist_url` on every entry
  (`innertube.rs:1426-1441`), and `youtube::parse_playlist_json` reads
  `playlist_url` from yt-dlp JSON (`youtube.rs:47-186`).
- `innertube::channel_tab_videos` (`innertube.rs:1528-1549`) sets only
  `channel_url` and leaves `playlist_url` as `None`. Search results, subscription
  feeds, and many mix/next responses likewise have no `playlist_url`.
- `youtube::fetch_playlist` (`youtube.rs:308-327`) returns only `Vec<Video>`:
  it tries InnerTube fast paths for:
  - `UrlKind::ChannelTab` (`/videos`, `/shorts`, `/streams`),
  - `UrlKind::Playlist` (`list=` present; `playlist_videos` with `VL<id>`),
  - `UrlKind::SearchResults` (`results?search_query=`),
  and otherwise calls `run_yt_dlp(url, limit)`. Channel `/playlists` is not
  recognized by `ChannelTab::from_url` (`innertube.rs:1498-1526`).
- `innertube::classify_url` (`innertube.rs:1581-1609`) classifies any URL with
  `list=` as `Playlist`, including mixes (`list=RD…`). Docs 03 §2.1/§2.2 note
  mixes and some playlists need `next` inline-playlist handling or yt-dlp.
- Playlist list contexts (`events/list.rs:678-692`, `:885-933`) load at most
  `no_of_search_results` (default 30) entries for UI display; `Play All` loads
  up to 100 (`actions.rs:424`). `Download All` does not reuse any of this
  enumeration.
- `VideoActionsScreen` (`app.rs:203-207`) carries only `video` and `selected`
  when opened from a list (`events/list.rs:538-545`, `:857-863`, `:885-891`), so
  the source tab/list context is lost when opening actions.

### 1.3 SponsorBlock module today [V]

`src/sponsorblock.rs`:

- `ALL_CATEGORIES` (`:4-14`) lists the 9 skippable categories: `sponsor`,
  `selfpromo`, `interaction`, `intro`, `outro`, `preview`, `music_offtopic`,
  `filler`, `hook`. Non-skippable `poi_highlight` and `chapter` are intentionally
  absent.
- `categories(config)` (`:23-51`) trims, lowercases, splits on commas, expands
  `"all"` to the 9 skippable categories, supports `-category` removal, dedupes,
  and treats empty/`"false"` as disabled. Unknown tokens are passed through.
- `fetch_segments(video_id, config)` (`:53-81`):
  - GET `https://sponsor.ajay.app/api/skipSegments?videoID=<id>&categories=<json>&actionTypes=["skip","poi","chapter"]`
    using `innertube::http_client()` (20 s client timeout) wrapped in a 5 s
    timeout; any non-2xx/timeout/JSON failure yields an empty `Vec`.
  - No caching, no retry, no hash-prefix endpoint, no user-agent/API version
    concerns handled here.
- `parse_segments` (`:83-138`):
  - accepts `actionType` in `skip|poi|chapter`;
  - requires `segment` array of length 2 with finite non-negative start and
    positive end;
  - maps `start <= 1.0` to `0.0`; for `actionType == "poi"` adds 1.0 to end;
  - rejects `end <= start`; sorts by start; title is API `description` (CR/LF
    replaced by spaces) or category with `_` → space;
  - **does not** read `videoDuration`, does not validate against real video
    duration, does not clamp end to duration, does not merge overlapping
    segments, does not separate `poi_highlight`/`chapter` from skip cuts,
    does not filter action types against the `SPONSORBLOCK` config, and does
    not preserve `category`/`actionType` fields in `Segment`.
- `chapters_metadata` (`:140-155`) writes `;FFMETADATA1` blocks with
  `TIMEBASE=1/1000`, millisecond `START`/`END`, and raw `title`. It converts
  nothing for semicolons/hashes/equals/backslashes in titles (FFmetadata
  escaping should be considered for arbitrary descriptions).
- Existing tests (`:157-190`) cover category parsing, basic segment parsing,
  POI +1, chapters output, and dropping `[0,0]`.
- Playback integration (`actions.rs:65-101`): `attempt_watch_direct` starts
  `fetch_segments` concurrently with `StreamProxy::start`; non-empty segments
  are written to `log.with_extension("chapters")`, passed with
  `--chapters-file`, and deleted after mpv exits. `PROXY` is `None` for
  `stream.passthrough` live manifests; chapters still work in that branch.
- Download integration: **none**. `download.rs` never imports `sponsorblock`;
  `actions.rs` avoids direct downloads whenever `SPONSORBLOCK` is non-empty.
- Local yt-dlp reference (`postprocessor/sponsorblock.py` [R]):
  - builds `categories` and `actionTypes: ["skip","poi","chapter"]`;
  - uses hash-prefix URL:
    `GET /api/skipSegments/<sha256(video_id).hex()[:4]>?service=YouTube&categories=...&actionTypes=...`,
    then finds `videoID == video_id` in the returned array;
  - duration filter: ignore `(0,0)`; `start <= 1` becomes 0; POI categories
    add 1 s; if duration known and `duration - end <= 1`, set `end = duration`;
    drop if `videoDuration` present and
    `abs(duration - videoDuration) >= 1` unless
    `diff < 5 and diff / (end-start) < 0.05`;
  - title is `description` for `chapter`, display name otherwise;
  - `NON_SKIPPABLE_CATEGORIES = {poi_highlight, chapter}` are never removed
    by `--sponsorblock-remove` (removal excludes them explicitly in
    `modify_chapters.py`; `--sponsorblock-remove` CLI validation rejects them).
  - yt-dlp cutting (`modify_chapters.py`) builds concat-demuxer segments with
    `inpoint`/`outpoint` and `-c copy`, with an optional
    `--force-keyframes-at-cuts` path; see §3.3 local caveat.

### 1.4 Filename/output/ffmpeg environment facts [V]

- `ffmpeg` on this machine is **n9.1** (`/usr/bin/ffmpeg`); available encoders
  include `libx264`, `libx265`, `libvpx-vp9`, `libsvtav1`, `libaom-av1`,
  `aac`, `libmp3lame`, `libopus`, `libvorbis`. Filters `trim`, `atrim`, `concat`,
  `select`, `aselect`, `setpts`, `asetpts`, `volume` are present.
- `yt-dlp` is **2026.12.12**.
- `check_dependencies` in `src/main.rs:193+` checks `yt-dlp`, `streamlink` (only
  when Twitch/Kick enabled), and the configured players (`PLAYER` and
  twitch/kick player). It does **not** check `ffmpeg`, despite direct downloads
  (and yt-dlp merge/audio extraction/SponsorBlock postprocessing) depending on
  it.
- `run_ytdlp_download` (`actions.rs:383-398`) does not capture stderr; errors
  lose the useful yt-dlp message. `ytdlp_download_args` (`player.rs:1042-1060`)
  passes no `-f` selector; `ytdlp_download_audio_args` (`player.rs:1062-1080`)
  hardcodes `-x -f bestaudio --audio-format mp3` and no `--audio-quality`
  (yt-dlp default is VBR quality 5 unless specified; direct path hardcodes
  192 kbps `libmp3lame`, so the two paths are not bitrate-equivalent).

---

## 2. `Download All` and `Download All (Audio Only)` direct path

### 2.1 Source model and playlist enumeration [P]

Introduce an explicit source description instead of relying on
`video.playlist_url` alone:

```rust
// app.rs or download.rs
#[derive(Debug, Clone)]
pub(crate) enum PlaylistSource {
    /// A YouTube playlist URL/id (list=...; including mixes if handled).
    Playlist { url: String, id: String },
    /// A channel tab URL and tab kind (/videos, /shorts, /streams).
    ChannelTab { channel_url: String, tab: innertube::ChannelTab, tab_url: String },
    /// Single-video fallback (the current behavior when no playlist is known).
    Single { url: String },
}

pub(crate) struct PlaylistEnumeration {
    pub entries: Vec<Video>,
    pub skipped_unavailable: usize,
    pub truncated: bool,
    pub source_note: String, // e.g. "mix: fell back to yt-dlp" / "capped at 500"
}
```

How to obtain the source for `Download All`:

1. Add an optional `source: Option<PlaylistSource>` (or simpler
   `source_url: Option<String>` plus tab) to `VideoActionsScreen` and populate
   it when opening the screen from a list:
   - playlist/list results: `video.playlist_url` is already set →
     `PlaylistSource::Playlist`;
   - channel tab views (`ListContext::ChannelTab(channel_url)`): construct the
     concrete tab URL. The list title currently stores `"Videos"`, `"Shorts"`,
     or `"Streams"` (`events/list.rs:885-923`); better store the actual
     `tab_url` in `ListScreen`/`ListContext` or add a `ChannelTab` variant with
     `tab_url` instead of inferring from title;
   - custom playlists: `CustomPlaylist.playlist_url` is available at click time
     (`events/list.rs:678-692`) and playlist entries get `playlist_url` from
     `fetch_playlist`; no extra plumbing normally needed;
   - search/feed/recent/saved/queue/individual rows: `Single` (current
     behavior: downloads the selected video). Show a status note
     `"Downloading 1 item (no playlist context)"` rather than silently pretending
     it is a playlist.
2. `Download All` and `Download All (Audio Only)` call a new orchestration
   function with this source and audio flag; for `PlaylistSource::Single` they
   simply run a one-item batch (same path, same progress/skip/cancel semantics).

Enumeration details / fixes:

- **Limit and pagination:** replace the hard-coded 5-page cap in
  `innertube::paginate` (`innertube.rs:1276-1297`) with a limit-aware helper and
  a seen-continuation-token set (protect against repeated tokens/loops). A
  playlist page is typically up to 100 entries; for batch downloads allow a
  configurable cap (suggest `DOWNLOAD_PLAYLIST_LIMIT` default **500**, hard cap
  **2000**) and report `truncated: true` when the cap is hit. The UI list
  callers can keep their smaller default while download enumeration passes the
  larger limit and `max_pages = ceil(limit / 50) + 1` conservatively, or better
  count parsed entries and page until `entries.len() >= limit` or no token.
- **Don't page backwards / hammer:** fetch continuation pages sequentially with
  a small politeness delay (e.g. 100–250 ms plus jitter) and reuse the cached
  `PlayerSession`/visitor context. This is a few `/browse` requests for a
  playlist, not one `/player` per entry (that happens later, one per item as
  it downloads). Docs 03 §2.3/§2.2 recommendations still apply: `post()`
  currently sends only a static WEB client context and no visitor/cookies
  (`innertube.rs:839-854`); update `post`/session reuse as part of doc 03's
  pagination fix before depending on long continuations. If continuation fails
  mid-way, return the partial list plus a warning; optionally fall back to
  yt-dlp for the whole source only if zero entries or the source type is
  unsupported.
- **Unavailable / private entries:**
  - `video_from_renderer` (`innertube.rs:1060-1100`) accepts `videoId` and
    title without checking `isPlayable`; `videos_from_response`
    (`innertube.rs:1237-1274`) silently drops entries missing a video ID and
    dedupes by ID.
  - For download enumeration add a parser that inspects `isPlayable == false`
    and common unplayable placeholders (`[Private video]`, `[Deleted video]`,
    `[Unavailable video]`, missing/empty id) and returns them as skipped
    entries rather than attempting resolution; verify the exact live renderer
    shape before depending on marker strings (treat unknown shapes as
    "skip if no usable id", never fail the whole batch).
  - Newer `lockupViewModel` entries are parsed by `video_from_lockup`
    (`innertube.rs:1134-1223`) only for `LOCKUP_CONTENT_TYPE_VIDEO`/`SHORTS`;
    playlist lockups should still parse as entries (docs 03 §2.2). For channel
    `/playlists` tab cards (`LOCKUP_CONTENT_TYPE_PLAYLIST`) no entry parser
    exists; fall back to yt-dlp for that source.
  - `isPlayable: false` entries may still have a videoId; count and report
    `"Skipped N unavailable entries"` in the batch summary. Private/deleted
    entries must not abort the batch.
- **Mixes (`RD...`):**
  - `classify_url` currently treats any `list=` URL as `Playlist`; docs 03
    §2.2/§2.3 state mixes are exposed via the watch `next` inline
    `playlistPanelVideoRenderer` list and `VL<RD...>` browse is not reliable.
  - Phase 1: detect `list` starting with `RD` in `enumerate_playlist_source`
    and fall back to a bounded yt-dlp playlist command (with
    `--playlist-end <limit>`); do not run `VL<RD...>` as a direct source.
  - Phase 2 (optional): implement `next` inline playlist enumeration (using the
    current video ID to obtain the initial `next` response plus
    `playlistId`/`videoId`/`index`/`params` as documented in doc 03 §2.2) and
    cap it because mixes can be very long/dynamic (radio mixes may keep
    extending as videos play). Direct batch should snapshot a bounded prefix.
- **Channel tabs:**
  - `/videos`, `/shorts`, `/streams` are supported by `channel_tab_videos`
    (`innertube.rs:1498-1549`) and should download all listed entries up to
    the cap via the same direct batch path.
  - `/playlists` tab is unsupported; a channel with only playlist cards falls
    back to yt-dlp or reports unsupported direct source.
  - Channel tab `Video.channel` is filled only sometimes; downloads should
    prefer metadata from the direct player response (see §2.3) rather than
    letting all entries land in `Unknown Channel`.
- **Dedupe:**
  - Deduplicate inside the paginator using a seen ID set across all pages
    (current `paginate` builds `existing` from the accumulated `videos` each
    loop, so it does dedupe, but keep it explicit and also track seen
    continuation tokens).
  - Deduplicate again in the download orchestrator by validated video ID
    (`video_id_from_arg`), preserving first occurrence order. Same video in a
    playlist twice is unusually possible; download once and report duplicate
    count. Never dedupe solely by sanitized filename (different videos can
    sanitize to the same title).

### 2.2 Bounded batch download orchestration [P]

Do not download the whole playlist by letting yt-dlp do it when direct is
available, and do not resolve all entries up front (signed URLs expire and
batch resolution is expensive). Instead:

1. Fetch entries (one or a few `/browse` continuations) while showing a loading
   state (`player::while_buffering` or `app.loading`, as existing playlist
   views do). Return `PlaylistEnumeration`.
2. Build a batch job: `Vec<Video>` entries in order; dedupe; optionally filter
   existing outputs (if `!overwrite` and final path exists with size > 0 →
   skip with `DownloadOutcome::AlreadyExists`); compute reserved filenames for
   collision handling.
3. Emit `DownloadStarted { job_id, title, total_items: Some(entries.len()) }`.
4. Run a bounded worker pool — suggested default **2 concurrent items**
   (`DOWNLOAD_CONCURRENCY`, clamp 1..=4; audio-only may use 2 as well because
   `/player` resolution and SponsorBlock requests dominate, not just bytes).
   Each worker:
   - checks cancellation before resolving;
   - resolves the direct stream **just in time** for the item (sharing the
     cached `PlayerSession`; do not batch-resolve all URLs up front);
   - starts its own `StreamProxy` (ephemeral port), runs ffmpeg to a temp file,
     renames on success, drops proxy;
   - on classifiable failure applies the per-item fallback in §2.5;
   - reports per-item progress and final item outcome to the job channel.
5. On cancel: stop scheduling new items, signal currently running workers to
   kill their ffmpeg/yt-dlp child, wait for cleanup, emit summary with
   `cancelled: true`.
6. On completion emit `DownloadFinished { job_id, summary }` with counts and
   failed item list (cap detail list, e.g. first 5); final status bar message
   `"Downloaded 8, skipped 1 existing, 1 unavailable, failed 1 — <first error>"`.

Rate limiting / concurrency:

- **Player API:** each direct item requires one `/player` POST. Direct
  `resolve_direct_stream` already tries up to 3 profiles and can refresh the
  session; under batch this can multiply. Limit `/player` concurrency to 2 (same
  as download concurrency or a separate semaphore of 2), keep `resolve` calls
  sequential per worker, and use the error taxonomy from doc 01/02:
  - permanent unavailable/private/age/geo/bot-check: do **not** retry across
    profiles 3×; stop that item and skip or fallback per policy;
  - transient network/5xx: bounded retry with backoff+jitter (e.g. 200–500 ms,
    max 2 attempts) and one session refresh;
  - `RateLimited`/429 or repeated `BotCheck`s: trip a short process-wide
    cooldown/circuit breaker; stop launching new `/player` requests for the
    batch (surface `"YouTube is rate-limiting; stopped after N items"`), rather
    than hammering the remaining 50 entries. Docs 02 §7.3 has concrete
    backoff/cooldown guidance.
- **Media CDN:** concurrency 2 × 2 tracks × proxy `PREFETCH=4` can open several
  simultaneous googlevideo range requests per item. Start with concurrency 2
  and consider a small stagger between worker starts (e.g. 100–250 ms). If
  repeated 403 bursts occur, reduce to 1 or tune prefetch; doc 05 notes 403
  bursts are transient. Do not use concurrency 8+ on a 15 W laptop or against
  anonymous API sessions.
- **SponsorBlock API (if enabled):** one small GET per item; throttle/dedupe
  with cache; do not parallel-fetch more than download concurrency; respect
  cache and don't fail the batch on SponsorBlock errors.
- **yt-dlp fallback batch:** if the source cannot be enumerated direct (mix,
  unsupported channel playlists, or SponsorBlock video mode = yt-dlp), keep a
  single yt-dlp playlist process for that source rather than spawning one per
  entry. Pass `--playlist-end <limit>` and `--ignore-errors` (verify yt-dlp
  semantics; `-i` is available) so one unavailable entry doesn't abort all;
  parse its progress for the batch status. If enumeration succeeded, prefer
  per-item yt-dlp fallback only for failed items, because it keeps progress
  and error isolation tied to the batch job.

### 2.3 Filenames, sanitization, directories and metadata [P]

- Deterministic layout matches yt-dlp templates in
  `player::ytdlp_download_args` / `_audio_args` (`player.rs:1042-1080`):
  - video: `<download_dir>/videos/individual/<channel>/<title>.<ext>`;
  - audio: `<download_dir>/audio/individual/<channel>/<title>.<ext>`.
  Keep this layout so existing libraries and yt-dlp fallback do not create a
  parallel tree. Optionally a later config could change templates, but do not
  change defaults here.
- Use metadata from the direct player response where available:
  - extend `DirectStream` with `title: Option<String>`, `author: Option<String>`,
    `duration_secs: Option<f64>` parsed from
    `/videoDetails/{title,author,lengthSeconds}` (available in the same
    `/player` response already fetched) [R/V schema in docs 03/04];
  - use `DirectStream.author` then `Video.channel`; `DirectStream.title` then
    `Video.title`; fallback video ID for title. This prevents playlist/channel
    entries with empty `channel` or placeholder titles from writing into
    `Unknown Channel` and also gives accurate names for `filename` parity.
  - Sanitization upgrade:
    - current `sanitize_component` behavior stays as the base character
      filter;
    - cap filename component to a safe UTF-8 byte length (e.g. 180 bytes,
      respecting char boundaries; Linux NAME_MAX is 255 bytes, and append
      `.<ext>`/collision suffix; truncate before extension). For channel,
      cap e.g. 100 bytes; if empty after trim, fallback (`"Unknown Channel"` /
      video ID);
    - strip/replace ASCII control chars already handled; also normalize CR/LF
      (already control) and avoid `.`/`..`;
    - optional reserved-name handling for portability (`CON`, `NUL`, trailing
      dots/spaces) is low risk on Linux but good if files are synced to
      FAT/NTFS; keep simple.
    - **Collision handling:** two different items with identical sanitized
      channel/title would silently overwrite with `-y`. Reserve final paths for
      the batch; on collision append `" [<video_id>]"` before extension (or
      always use `%(title)s [%(id)s]` only when collision). Existing file at
      final path: default skip (for batch and single download? choose:
      batch skips with `AlreadyExists`; single `-y` currently overwrites — make
      this configurable `DOWNLOAD_OVERWRITE: false` default or preserve current
      single overwrite and document). At minimum never let two concurrent
      workers write the same final path; compute paths before spawning workers.
- Output extensions:
  - video: keep `output_extension` auto logic as the default (`mp4` only
    mp4+mp4, `webm` only webm+webm, `mkv` otherwise; muxed follows source). See
    §4.4 for codec/container interactions and explicit `DOWNLOAD_CONTAINER`.
  - audio: depend on `AUDIO_FORMAT` (§4.3): `mp3` → `.mp3`, `m4a`/`aac` →
    `.m4a`, `opus` → `.opus` (or `.webm` if selected source/copy option), copy
    → source container extension (`.m4a` for audio/mp4, `.webm` for
    audio/webm). Do not hardcode `.mp3` once format is configurable.
- Metadata tags: pass `-metadata title=<original title>` and optionally
  `-metadata artist=<channel>` for both audio and video; ffmpeg receives argv
  directly (no shell injection). Current audio path passes only `title`.
- Existing-file skip/overwrite check must account for `.part` temp files never
  being counted as complete downloads.

### 2.4 ffmpeg invocation, mux/transcode options [P]

Current commands are in §1.1. Proposed shared builder returns argv and output
metadata so it is unit-testable without running ffmpeg:

```rust
pub(crate) fn build_video_download_args(
    video_url: &str,
    audio_url: Option<&str>,
    out_path: &Path,
    temp_path: &Path,
    output_format: VideoOutputFormat, // Mp4/Mkv/Webm/...
    title: &str,
    channel: &str,
) -> Vec<String>;

pub(crate) fn build_audio_download_args(
    audio_url: &str,
    out_path: &Path,
    temp_path: &Path,
    format: AudioOutputFormat,
    bitrate: &str,
    title: &str,
    channel: &str,
    source_content_type: Option<&str>,
) -> Vec<String>;
```

Common flags: `-nostdin -y -hide_banner -loglevel error -nostats -progress pipe:1`
(progress parsing in §5.1); output to a temp path in the same directory with
the correct extension and optional explicit `-f` (important if temp name has a
`.part` suffix; simplest is a hidden temp `.vidi-<rand>.<ext>` so ffmpeg infers
format, then atomic rename; see §5.2).

Video args:

- adaptive separate video+audio:
  `-i <proxy_video> -i <proxy_audio> -map 0:v:0 -map 1:a:0 -c copy`
  (keep `-c copy`, no re-encode by default; container selection guarantees
  compatible container or `mkv`). If `AUDIO_FORMAT`/container preference asks
  for a container incompatible with copy (e.g. mp4 + opus), either transcode
  audio (§4.3) or fall back to mkv with a warning.
- muxed-only: `-i <proxy_video> -map 0:v:0 -map 0:a:0? -c copy`.
- optional `-movflags +faststart` only for mp4 when it does not risk failure;
  it requires a second pass/metadata rewrite, ffmpeg handles it on regular
  output files. Keep it optional/configurable; not required for correctness.
- `-sn -dn` optional if streams are present and unwanted; current inputs are
  DASH video/audio only so not necessary.
- Add `-metadata title=...` / `-metadata artist=...` on output.

Audio args:

- Preserve current default `AUDIO_FORMAT: mp3`: `-vn -c:a libmp3lame -b:a <bitrate>`
  (`192k` default). Add `-id3v2_version 3` optionally for compatibility.
- Copy/remux fast paths (verified locally with ffmpeg n9.1):
  - `AUDIO_FORMAT: aac`/`m4a`: if source audio mime is `audio/mp4` (AAC), use
    `-vn -c:a copy` into `.m4a`; if source is `audio/webm`/Opus, transcode with
    `-vn -c:a aac -b:a <bitrate>` into `.m4a`. Local check: `src.mp4` AAC
    copied to `.m4a` (`mov,mp4,m4a`), re-encoded AAC at `-b:a 192k` measured
    ~193 kbps.
  - `AUDIO_FORMAT: opus`: if source audio mime is `audio/webm` (Opus), can
    `-vn -c:a copy` into `.opus` (Ogg Opus); local check `mix.webm` Opus copy
    to `.opus` produced Ogg/Opus. Otherwise transcode with
    `-vn -c:a libopus -b:a <bitrate>`.
  - `AUDIO_FORMAT: copy`/`source`: copy source audio into its native container
    (`.m4a` for audio/mp4, `.webm` for audio/webm); never transcode; if user
    combines with SponsorBlock cutting, cutting requires re-encode (fall back
    or transcode per policy).
- Explicit format mapping and yt-dlp fallback parity are in §4.3.

### 2.5 yt-dlp fallback strategy [P]

Decide fallback at two levels to avoid multiplying work:

1. **Whole-batch fallback** (single yt-dlp process on the source URL):
   - source is an unsupported direct type (mix, channel `/playlists`, unknown
     URL);
   - playlist enumeration fails completely or returns zero playable entries;
   - `SPONSORBLOCK` requested and SponsorBlock download mode is `ytdlp`
     (default initially for video; see §3.5);
   - ffmpeg is unavailable (yt-dlp may still work for muxed formats, though
     its audio/SponsorBlock postprocessing also needs ffmpeg; surface the
     dependency error).
   Pass `--output` with existing template, client args, SponsorBlock args,
   `--playlist-end <limit>`, `--ignore-errors`, `--newline --progress` (and
   `--paths temp:<job temp dir>` if isolating partials), capture stderr tail
   and parse progress. If the source is `Single`, use single-item args as
   today.
2. **Per-item fallback** (direct enumeration succeeded, direct single item
   failed):
   - permanent item errors (unplayable/private/geo/membership/age): skip item,
     record failure, do not call yt-dlp for it (unless auth/cookies support is
     later added; docs 02 §5);
   - `NoFormats` / formatting/stream errors / ffmpeg non-zero / proxy 403 after
     one re-resolve: one yt-dlp single-video attempt (`video.url`) with the
     same output template and options, bounded 1 attempt (existing single
     download behavior already falls back unconditionally on direct error;
     keep that for single, but in batch guard against bot-check/rate-limit
     amplification);
   - `BotCheck`/`RateLimited` from direct resolver: do not spin; either skip
     item with reason or attempt at most one yt-dlp fallback for that item if
     the batch hasn't tripped a cooldown; after 2 consecutive bot-checks/429
     stop scheduling remaining items and emit partial summary (see docs 02
     §7.3; respect cooldown).
3. Error composition: preserve direct error and fallback error like current
   single download (`"yt-dlp: <tail> (direct: <error>)"`); for batch keep
   per-item strings in job state and show concise final summary.
4. `run_ytdlp` error UX: replace `run_background` for downloads with a captured
   runner returning stderr tail + exit status and streaming progress; keep
   `run_background` for fire-and-forget callers (e.g. VOD downloads) or update
   them too.

---

## 3. SponsorBlock for direct downloads

### 3.1 Verified gaps [V]

- `actions.rs` only enters `download::download` when `SPONSORBLOCK` trims to
  empty; otherwise downloads are 100% yt-dlp (`--sponsorblock-remove`).
- `download.rs` never fetches segments or cuts; `sponsorblock.rs` only produces
  chapters metadata for playback.
- Parser lacks duration validation/clamping, category/action separation, merge,
  cache; API request uses `?videoID=` instead of yt-dlp's hash-prefix endpoint.
- Playback chapters are always fetched with actionTypes skip/poi/chapter and
  rendered as chapters; no direct skip is implemented. The new direct download
  cutting/filtering must not break that behavior.

### 3.2 Segment model and filtering rules [P]

Keep shared parsing for playback chapters and download cutting, but distinguish
actions clearly:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SegmentAction { Skip, Poi, Chapter }

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Segment {
    pub start: f64,
    pub end: f64,
    pub title: String,
    pub category: String,
    pub action_type: SegmentAction,
    pub video_duration: Option<f64>, // API `videoDuration`, if present
}
```

Rules (match yt-dlp's duration filter [R] and docs 03 §6.2):

1. Parse `actionType` string; ignore unknown action types. Preserve
   `category`, `description`, and `videoDuration` (`as_f64`; API may omit or
   return null).
2. Reject non-finite/negative start or `end <= 0`; drop `(0, 0)` (the SponsorBlock
   "entire video" marker).
3. `start <= 1.0` → `start = 0.0`.
4. For POI (`actionType == "poi"` or category `poi_highlight`), `end += 1.0`
   only for chapter/marker display; **never** include POI/chapter in removal
   cuts.
5. If real video `duration` is known and `duration - end <= 1.0`, clamp
   `end = duration`; also clamp any `end > duration` to `duration` for safe
   ffmpeg trimming; reject if `end <= start` after clamping. For `(0,0)` already
   dropped.
6. If `videoDuration` is present and real duration is known:
   `diff = abs(real_duration - video_duration)`; accept when
   `diff < 1.0 || (diff < 5.0 && diff / (end - start) < 0.05)`; otherwise drop
   with a debug/status note. If real duration is unknown, keep immediately (but
   iff a cut is later applied, clamp/validate against player response duration;
   see §6/§7 for extending `DirectStream` with `duration_secs`).
7. For cutting, select only segments with `action_type == Skip` whose
   `category` is in the configured **skippable** category set. Non-skippable
   `poi_highlight`/`chapter` are never cut, even if present in API response or
   configured string. Merge overlapping/adjacent cuts (sort by start; merge when
   `next.start <= current.end + 0.01` or exact `<=`), discard tiny cuts `< ~0.05 s`
   if desired; clamp to `[0, duration]`.
8. Build keep intervals:
   ```rust
   pub(crate) fn keep_ranges_from_cuts(cuts: &[(f64, f64)], duration: f64) -> Vec<(f64, f64)>
   ```
   Start at 0; each cut creates `[cursor, cut.start]` if `cut.start > cursor`;
   advance `cursor = max(cursor, cut.end)`; final `[cursor, duration]` if
   `duration > cursor`. Drop intervals shorter than e.g. 0.02 s. If no cuts →
   normal download (no filter needed). If keep intervals empty or cuts cover the
   entire video → do not cut; warn `"SponsorBlock would remove the entire
   video; keeping original"` (matches yt-dlp warning behavior) or fall back to
   yt-dlp if configured mode requires suppression; never produce an empty/corrupt
   output.
9. Chapters metadata for playback should still include `poi`/`chapter` markers
   and skip categories as chapters; escape FFmetadata values (`\`, `=`, `;`,
   `#`, newlines) in `chapters_metadata`. For download cut mode, chapter list is
   not embedded (original chapter offsets would be invalid after cutting); if
   chapters mode is selected instead, offsets remain original.
10. Duration source: add `duration_secs` to `DirectStream` from
    `/player` `videoDetails.lengthSeconds` (string in API; parse float). Fallback
    to parsing `Video.duration_string` (`mm:ss`/`hh:mm:ss`; handle `LIVE` as
    unknown/unsupported) only if needed. Unknown duration: for cutting, prefer
    fallback to yt-dlp or ignore duration-dependent validation and leave final
    keep interval open-ended (`trim=start=last`); document which; for initial
    implementation require known duration for cut mode and fall back otherwise.

### 3.3 FFmpeg cutting approaches — local verification [V/R]

Test fixture: `/tmp/opencode/downloads/sponsor-cut-test/src.mp4` generated with
lavfi `testsrc2` 320×240@30fps + `sine` 48 kHz, 12.0 s, H.264/AAC, GOP 120
(keyframes at 0, 4, 8 s). SponsorBlock cut target: remove `[2.0, 5.0]` → kept
intervals `[0, 2]` + `[5, 12]` = **9.0 s**, 270 video frames at 30 fps. Observed
results:

| Approach | Command sketch | Observed output | Result |
|---|---|---|---|
| **Filter complex trim/atrim + concat, re-encode** | `-filter_complex "[0:v]trim=start=0:end=2,setpts=PTS-STARTPTS[v0];[0:a]atrim=start=0:end=2,asetpts=PTS-STARTPTS[a0];[0:v]trim=start=5:end=12,setpts=PTS-STARTPTS[v1];[0:a]atrim=start=5:end=12,asetpts=PTS-STARTPTS[a1];[v0][a0][v1][a1]concat=n=2:v=1:a=1[v][a]" -map "[v]" -map "[a]" -c:v libx264 -preset ultrafast -crf 23 -c:a aac -b:a 128k` | `filter.mp4`: 9.000000 s, 270 video frames, 9.000000 s audio, no decode errors; 0.47 s wall on this machine for 12 s tiny clip | **Accurate, A/V durations match**; cost is full video+audio re-encode |
| `select`/`aselect` drop expression + setpts | `select='not(between(t,2,5))',setpts=N/FRAME_RATE/TB` / `aselect...`, `asetpts=N/SR/TB`, re-encode | `select.mp4`: 8.966667 s, 269 frames; audio 8.992 s | Works approximately but boundary frames/timestamps drift ~1 frame; filter trim/concat clearer |
| Concat demuxer `inpoint/outpoint` + `-c copy` (yt-dlp style) | ffconcat with same file twice, `inpoint 0/outpoint 2`, `inpoint 5`, `-f concat -safe 0 -c copy` | `concat_copy.mp4`: reported 9.000000 s but `nb_read_frames=300`, decoder emitted `Application provided invalid, non monotonically increasing dts to muxer` repeated; re-encoding the broken concat produced 9.033 s / 271 frames | **Not reliable** at non-keyframe cuts with stream copy; timestamp/keyframe handling can corrupt/duplicate timing |
| Two `-ss/-t -c copy` segments + concat demuxer | `-ss 0 -to 2 -c copy seg1.mp4`, `-ss 5 -to 12 -c copy seg2.mp4`, concat demuxer `-c copy` | `seg1` 2.005 s (only keyframe 0), `seg2` starts relative PTS 3.0 s (keyframe at 8 s source) and duration 7.0 s; `concat_ss_copy.mp4` 9.005 s, 300 frames, same non-monotonic DTS warning | **Not frame-accurate / timestamp-unsafe** without keyframe forcing or re-encode |
| Audio-only filter `atrim/asetpts` + concat to MP3 | `-filter_complex "[0:a]atrim=start=0:end=2,asetpts=PTS-STARTPTS[a0];[0:a]atrim=start=5:end=12,asetpts=PTS-STARTPTS[a1];[a0][a1]concat=n=2:v=0:a=1[a]" -map "[a]" -c:a libmp3lame -b:a 192k` | `cut.mp3`: 9.000000 s, no decode errors; 0.17 s wall | **Works and is cheap**; audio mp3 already re-encodes by default |
| Audio remux/copy checks | `ffmpeg -i mix.webm -vn -c:a copy copy.opus`; `ffmpeg -i src.mp4 -vn -c:a copy copy.m4a` | Ogg/Opus `.opus`; `mov,mp4,m4a` AAC `.m4a` | Container/extension facts for §4.3 |
| Video/audio copy mux mixed containers | `-i video.mp4 -i mix.webm -map 0:v:0 -map 1:a:0 -c copy mixed.mkv` | `matroska,webm` h264+opus 1.008 s | Confirms mixed-container → `.mkv` strategy |

Implications / proposed cutting policy:

- **Audio-only downloads:** enable direct SponsorBlock cutting immediately
  using `atrim/asetpts` + `concat` and re-encode to the requested target
  (`libmp3lame`, `aac`, `libopus`). Since default audio output is already
  transcoded to mp3, there is no additional generation loss vs. the non-SB
  path; CPU cost is small. If the target was stream-copy (`m4a`/`opus`/`copy`)
  and cuts exist, either transcode to the target codec (acceptable, note in
  status) or fall back to yt-dlp; recommend transcode for `aac`/`opus` targets
  when cuts exist, fallback for `copy`.
- **Video downloads:**
  - Default **do not re-encode**; fall back to yt-dlp when `SPONSORBLOCK`
    is configured for video (preserves current behavior) unless the user
    explicitly opts in to direct video cutting.
  - Opt-in mode (`SPONSORBLOCK_DOWNLOAD_MODE=cut` or config
    `SPONSORBLOCK_CUT_VIDEO=true`): use filter_complex trim/atrim+concat with
    re-encode. Choose encoder sensibly: `libx264` for broad compatibility, or
    preserve source codec if encoders available (`libvpx-vp9`, `libsvtav1`);
    warn/estimate cost; cap resolution/opt-in per config. On 15 W laptops this
    is expensive for long/4K videos; fallback to yt-dlp is reasonable if
    encode fails or duration unknown/passthrough/live.
  - Alternative cheap option: `SPONSORBLOCK_DOWNLOAD_MODE=chapters` embeds
    SponsorBlock chapters into the copied output without cutting
    (`ffmpeg -i input -i chapters.ffmeta -map 0 -map_metadata 1 -c copy out`);
    matches playback "mark as chapters" semantics; verify with
    `ffprobe -show_chapters`.
- **Unsupported cutting cases → fallback yt-dlp:**
  passthrough/live HLS/DASH, unknown duration, muxed/segment format not
  demuxable by ffmpeg filters, ffmpeg missing encoder/filter, ffmpeg non-zero
  mid-cut, output container can't hold encoded codecs, cuts cover entire
  video, or user selected stream-copy audio with cuts. Do not silently return
  an uncut file when removal was requested without telling the user; emit a
  status note or use yt-dlp fallback.
- **A/V sync notes:** filter_complex starts both video and audio segment
  timelines at zero via `setpts=PTS-STARTPTS`/`asetpts=PTS-STARTPTS`; same
  source stream per segment means sample rate/layout/resolution/pix_fmt match
  across concat inputs. For DASH H.264/AAC or VP9/Opus, audio frame boundaries
  at cut timestamps are sample-accurate within one audio frame; keep
  `concat` mapping as `[v0][a0][v1][a1]...concat=n=N:v=1:a=1`. Do not use
  `-shortest` unless durations mismatch due to rounding; verify output stream
  durations in tests. Do not apply chapters metadata after cutting. Test files
  in `/tmp/opencode/downloads/sponsor-cut-test/` are disposable.
- **Segment-based alternative:** pre-extract kept intervals with `-ss`/`-t`
  into temporary files and concat with `-c copy` only if cuts land on
  keyframes or stream copy is acceptable; otherwise decode/re-encode. The
  single-input filter_complex approach avoids multiple remote opens/temp
  segments and gives the best sync/duration guarantees, at the cost of
  reading/decoding the full input (including through the local proxy; consider
  whether ffmpeg `trim` stops reading early — ffmpeg still demuxes through the
  end to find later kept intervals, so network bytes cover the whole file;
  for long videos with one early cut, chunked range/segment extraction plus
  re-encode could save bandwidth later, but complexity is higher).

### 3.4 SponsorBlock fetch/caching/categories [P]

- **Categories & actionTypes:**
  - For playback chapters, continue requesting `["skip","poi","chapter"]` and
    configured categories (include marker categories if wanted; note API
    filters `categories` server-side, so `chapter` actionType only returns if
    `chapter` is in categories; currently `ALL_CATEGORIES` excludes
    `poi_highlight`/`chapter`, which is worth verifying against the API
    behavior in docs 03).
  - For downloads, fetch at least the configured skippable categories; if
    sharing cache, fetch `["skip","poi","chapter"]` with the union and filter
    locally. Never pass `chapter`/`poi_highlight` to yt-dlp
    `--sponsorblock-remove` (yt-dlp rejects non-skippable category values in
    CLI validation [R]); filter `ytdlp_sponsorblock_args` to skippable
    categories before building args.
  - Validate user config tokens: lowercase/trim, drop unknown or non-skippable
    from removal list, allow `all`/`-cat` syntax already implemented;
    `SPONSORBLOCK: false` maps to disabled by `load_youtube_config`
    (`config.rs:380-386`).
- **Endpoint:** switch to `GET /api/skipSegments/<sha256(video_id)[:4]>?service=YouTube&categories=<json>&actionTypes=<json>`
  (yt-dlp reference) for cacheability/shared prefixes; requires adding `sha2`
  dependency or a small SHA-256 implementation (not currently in Cargo.toml).
  Keeping `?videoID=` is acceptable for a first cache-only iteration, but note
  server cache prefixes are designed for hash-prefix requests. On response,
  locate entry where `videoID == video_id`, then `segments` (current code
  assumes direct array of segments because of `videoID` query endpoint; the
  hash-prefix endpoint returns an array of video objects [R]).
- **Cache:** store JSON under `~/.cache/vidi/sponsorblock/<video_id>.json` via
  `config::youtube_cache_dir().join("sponsorblock")`:
  ```json
  {"fetched_at": 1790000000, "categories": ["sponsor"], "segments": [{"start":..,"end":..,"title":"..","category":"..","action_type":"skip","video_duration":120.0}]}
  ```
  TTL ~24 h for hits and misses (misses with shorter TTL, e.g. 1–6 h, to avoid
  repeated queries for videos with no segments); include category list in key
  or refetch when config changes; bound file count (e.g. max 500, prune oldest
  by mtime/`fetched_at`); atomic write via temp+rename; tolerate corrupt files.
  On network/API failure, use stale cache if present and otherwise return empty
  segments; never fail or block a download solely on SponsorBlock API failure.
  For offline use prefer stale cache to empty (with a note in status).
- **Testability:** inject base URL/cache dir/client or parse fixture responses;
  no live SponsorBlock requests in unit tests. Keep fetch timeout bounded (5 s
  already) and optional; batch can fetch in parallel with download
  concurrency.

### 3.5 SponsorBlock download modes / fallback matrix [P]

Add an explicit config key, e.g. `SPONSORBLOCK_DOWNLOAD_MODE` (default `auto`):

| Value | Audio-only download | Video download |
|---|---|---|
| `auto` | direct + audio cutting | if `SPONSORBLOCK` non-empty, yt-dlp (current video behavior); direct copy when `SPONSORBLOCK` empty |
| `cut` | direct filter_complex cutting | direct filter_complex re-encode cut; fallback yt-dlp on unsupported |
| `chapters` | chapters embedding (or yt-dlp) | embed chapters metadata on copy; no cut |
| `ytdlp` | yt-dlp (current behavior) | yt-dlp (current behavior) |
| `off` | ignore SponsorBlock | ignore SponsorBlock |

Keep `SPONSORBLOCK` empty meaning disabled and direct copy path. If only
implementing one increment: **audio direct cutting + keep video on yt-dlp**
(or direct with `chapters` opt-in) is the lowest-risk improvement. In all cut
modes, pass duration-filtered skip ranges; if cutting fails, fall from direct
cut to yt-dlp once, not repeatedly.

---

## 4. Download quality, codec, audio format and container options

### 4.1 Current verification [V]

- `YoutubeConfig.video_quality` (`config.rs:7`, default `"1080"`, loaded from
  `VIDEO_QUALITY` `config.rs:342-344`) is the **only** download quality setting.
- `Download (Audio Only)` ignores it and passes `"best"` (`download.rs:75`).
- `download::download` uses `resolve_direct_stream`'s height cap semantics:
  leading digits only; `best`/empty = no cap; codec/fps/bitrate ranking in
  `parse_direct_stream` (`innertube.rs:364-604`) currently chooses video by
  `(nominal_height, fps, bitrate)` and audio by
  `(track_rank, clean_rank, stereo_rank, bitrate)`.
- Audio output is fixed to **mp3 192 kbps** (`libmp3lame`) via ffmpeg; yt-dlp
  fallback audio uses `--audio-format mp3` without `--audio-quality` (default
  VBR 5) → parity mismatch.
- Video output uses stream copy and auto container from MIME types; no
  container override; no `-metadata` on video; no per-download quality picker
  (`QualitySelectScreen` is only used by `Watch (Select Quality)`,
  `actions.rs:410-416`).
- `ytdlp_download_args` has no explicit `-f` selector; it relies on yt-dlp
  defaults, while doc 04 P2 proposes codec preferences for playback/resolver.
- Codec preference proposals (doc 04 §4.3, §8 P1/P2): `VIDEO_CODEC`
  (`auto` → within-tier codec order `h264,vp9,av1`), `PREFER_FPS`,
  `AUDIO_CODEC` (`match`/`opus`/`aac`), `AUDIO_TRACK`, `ALLOW_DRC`,
  `ALLOW_VOICE_BOOST`; do not hardcode this laptop's lack of AV1 decode into
  shipped defaults. Those should apply to the shared resolver so direct
  playback and direct downloads pick the same formats.

### 4.2 Proposed config keys and per-download selection [P]

Add to `YoutubeConfig` (`src/config.rs:5-49`), defaults in `Default`
(`:26-49`), parsing in `load_youtube_config` (`:331-406`), and commented
defaults in `write_default_youtube_config` (`:576-635`):

```ini
# Download max height (leading digits) or "best"; defaults to VIDEO_QUALITY if unset:
DOWNLOAD_QUALITY:

# Audio output format for audio-only downloads and audio-only Playlist:
# mp3 | m4a (AAC) | opus | copy | source
AUDIO_FORMAT: mp3
# Bitrate used when transcoding audio (e.g. 192k, 256k); ignored for copy paths:
AUDIO_BITRATE: 192k

# Video container preference for new direct downloads: auto | mp4 | mkv | webm
DOWNLOAD_CONTAINER: auto

# Batch download behavior:
DOWNLOAD_CONCURRENCY: 2
DOWNLOAD_PLAYLIST_LIMIT: 500
# Skip items whose final output file already exists (single download default remains overwrite unless set):
DOWNLOAD_SKIP_EXISTING: true

# SponsorBlock handling for downloads: auto | cut | chapters | ytdlp | off
SPONSORBLOCK_DOWNLOAD_MODE: auto
```

Validation: parse bitrate with a strict pattern (digits + optional `k`/`K`,
reject empty/garbage → default), clamp concurrency 1..=4, playlist limit e.g.
1..=2000, ignore unknown enum values with warning/error in config load; keep
existing config keys untouched.

Per-download UI option:

- Reuse `QualitySelectScreen` (`app.rs:209-213`, `actions.rs:342-370`) by
  adding a `purpose: QualitySelectPurpose { Watch, DownloadVideo }` to the
  screen; add action `"Download (Select Quality)"` (or make the existing
  `Download` action open a small format/quality choice screen if preferred).
  On Enter call the same download starter with the selected quality instead of
  `watch_video`. Keep the existing default `Download` using
  `DOWNLOAD_QUALITY`/`VIDEO_QUALITY` for one-key workflow.
- Audio-only quality is largely moot for sources (YouTube audio tiers fixed);
  `AUDIO_FORMAT`/`AUDIO_BITRATE` apply to output transcoding. If video quality
  selection for audio-only `m4a`/`opus` copy matters, extend resolver to prefer
  matching source audio container per doc 04 `AUDIO_CODEC: match`.
- CLI deep links/actions remain untouched.

### 4.3 Audio format matrix (verified locally with ffmpeg n9.1) [V/P]

| `AUDIO_FORMAT` | Output ext | Direct strategy | yt-dlp fallback mirror |
|---|---|---|---|
| `mp3` (default) | `.mp3` | `-vn -c:a libmp3lame -b:a <bitrate>` (current) | `--audio-format mp3 --audio-quality <bitrate>` |
| `m4a` / `aac` | `.m4a` | If audio mime `audio/mp4` → `-vn -c:a copy`; else `-vn -c:a aac -b:a <bitrate>` | `--audio-format m4a` (or `aac`; yt-dlp maps aac→m4a with `-f adts` internally [R]) + `--audio-quality <bitrate>` |
| `opus` | `.opus` | If audio mime `audio/webm` (Opus) → `-vn -c:a copy` to Ogg/Opus (verified); else `-vn -c:a libopus -b:a <bitrate>` | `--audio-format opus --audio-quality <bitrate>` |
| `copy` / `source` | `.m4a` (audio/mp4) or `.webm` (audio/webm) | `-vn -c:a copy` into native container; no transcode | `-f bestaudio --remux-video` or `-x` with matching codec; verify allowed yt-dlp mapping |
| unavailable encoder | fallback | Error/fallback yt-dlp or clear message; check encoder only when needed (`libmp3lame`, `aac`, `libopus`) | same error surfaced |

Notes:

- yt-dlp `--audio-format` supported extensions are its `ACODECS` keys:
  `mp3, aac, m4a, opus, vorbis, flac, alac, wav` [R]. Use `m4a` rather than
  `aac` if you want normal `.m4a` container; yt-dlp's `aac` rule writes ADTS
  with `-f adts` internally but still targets `.m4a` [R] — verify actual
  extension in integration check before finalizing option names.
- `--audio-quality` accepts a 0–10 VBR value or a specific bitrate like `192K`
  [R]; pass the configured bitrate so direct/fallback converge.
- For SponsorBlock cutting, stream-copy audio formats need transcode (since
  filters require decoding); see §3.3/§3.5.
- `AUDIO_FORMAT` controls output container/codec; `AUDIO_CODEC` from doc 04
  controls which source audio format the resolver selects. Prefer matching
  pair: if `AUDIO_FORMAT: opus` and source offers both Opus and AAC, resolver
  ranking can prefer Opus (or `AUDIO_CODEC: match` container); if source only
  has AAC, transcode. This is the bridge between the two proposals.

### 4.4 Video container/codec interaction with doc 04 preferences [P]

- Extend `DirectStream` (or future format model from doc 04 P1) with selected
  `video_itag`/`audio_itag`, `video_codec`/`audio_codec`, `video_container`/
  `audio_container`, `duration_secs`, `expires_in`. Keep existing public fields
  for current callers/tests, adding `Option` fields with defaults in parser
  tests.
- `parse_direct_stream` video ranking currently `(nominal_height, fps, bitrate)`
  and audio ranking handles original/default/descriptive/stereo/DRC and bitrate
  (`innertube.rs:438-516`). Add codec tie-break from `VIDEO_CODEC` within the
  same height/fps tier only (never drop to lower resolution solely to satisfy
  codec order); audio `AUDIO_CODEC: match` prefers container matching chosen
  video when transcoding/copying. Do not embed hardware-specific AV1 bans in
  public defaults; document user-local overrides (`VIDEO_CODEC: h264,vp9` on
  old/non-AV1 machines; `av1,vp9,h264` on modern devices) as doc 04 proposes.
- Container selection matrix for download output:

  | Selected video | Selected audio | Auto extension | Copy safe? |
  |---|---|---|---|
  | mp4 (H.264/AV1/HEVC) | mp4 (AAC) | `mp4` | yes |
  | webm (VP8/VP9/AV1) | webm (Opus/Vorbis) | `webm` | yes |
  | mp4 | webm (Opus) | `mkv` (current) | yes; mkv copy verified |
  | webm | mp4 | `mkv` | yes |
  | muxed mp4/webm | — | source mime (`mp4`/`webm`/`mkv`) | yes |

  `DOWNLOAD_CONTAINER` override:
  - `auto` uses the table.
  - `mkv` is always safe for copy of any codecs.
  - `mp4`/`webm` only if codecs are compatible; if not, either fail with clear
    message or transcode audio/video (expensive) — recommend warn+use `mkv` in
    auto, error in explicit override (or fallback to yt-dlp with
    `--merge-output-format`).
- Codec preference must also be mirrored in yt-dlp fallback args when possible:
  doc 04 P2 notes updating `ytdl_format`/download selectors; e.g. add
  `-f` to `ytdlp_download_args` built from height + codec preference (and
  `--merge-output-format`/container) instead of relying on yt-dlp defaults.
- Download direct resolution should pass `DOWNLOAD_QUALITY` (fallback
  `VIDEO_QUALITY`) and codec config to the same resolver; playback and download
  quality policies then agree. No UI changes to existing `VIDEO_QUALITY` docs;
  add new commented keys.

---

## 5. Progress, cancellation, lifecycle, resilience and dependencies

### 5.1 Progress reporting in TUI / `AppEvent` [P]

Add structured events while keeping existing simple events for Twitch/Kick:

```rust
#[derive(Debug, Clone)]
pub enum DownloadItemOutcome {
    Completed { path: PathBuf },
    AlreadyExists { path: PathBuf },
    SkippedUnavailable { reason: String },
    Failed { error: String },
    Cancelled,
}

#[derive(Debug)]
pub enum AppEvent {
    // existing...
    DownloadStarted { job_id: u64, title: String, items: usize },
    DownloadProgress {
        job_id: u64,
        item_index: usize,
        item_count: usize,
        video_id: String,
        title: String,
        stage: DownloadStage, // Resolving | Downloading | Cutting | Fallback
        processed: Option<f64>, // out_time seconds or percent source
        total: Option<f64>,
        bytes: Option<u64>,
        speed_bps: Option<f64>,
    },
    DownloadItemFinished {
        job_id: u64,
        item_index: usize,
        video_id: String,
        title: String,
        outcome: DownloadItemOutcome,
    },
    DownloadFinished { job_id: u64, summary: DownloadSummary },
}
```

- App state: add `downloads: DownloadManager` (or `HashMap<u64, DownloadJob>`)
  on `App` (`app.rs:300+`), with `cancel: tokio::sync::watch::Sender<bool>` or
  `Arc<AtomicBool>` per job and task `JoinHandle`. `App::new` initializes it;
  `events/mod.rs` handles new variants; UI status bar (`ui/mod.rs:551+`) can
  show `"⬇ 3/12 <title> 42% 2.1 MB/s"`; optional downloads screen in
  `Screen`/menu for list/failed details and cancel keys (`x` cancel selected,
  `X` cancel all; document in help).
- Throttle `DownloadProgress` to ~2–4 Hz per active item (or coalesce in App
  by job/item) so redraw/channel do not churn.
- ffmpeg progress: pass `-nostats -progress pipe:1`; capture stdout lines and
  parse `key=value` (`out_time_us`/`out_time_ms`, `total_size`, `speed`,
  `progress=end`). Local verification with n9.1 showed lines:
  `frame=90`, `fps=0.00`, `bit_rate=...`, `total_size=347414`,
  `out_time_us=3033333`, `out_time_ms=3033333`, `out_time=00:00:03.033333`,
  `dup_frames=0`, `drop_frames=0`, `speed=1.33e+03x`, `progress=end`.
  `out_time_us`/`out_time_ms` are microseconds (divide by 1e6); use
  `total_size` bytes and `speed` with `x` suffix; percent = `out_time /
  total_duration` from `DirectStream.duration_secs` (video) or selected audio
  stream duration; bytes total from `video_length+audio_length` when known is
  approximate for mux. For unknown total, show indeterminate (`processed`
  seconds/size only).
- yt-dlp progress: spawn with `--newline --progress` (or
  `--progress-template`), parse `[download] xx.x%`/`ETA`/`speed` or JSON
  template `download:%(progress._percent_str)s`; capture stderr tail
  (bounded ring buffer ~8 KiB) to report actual errors instead of
  `"Process exited with …"`. Existing `run_background` is silent; add
  `run_with_progress` returning `(ExitStatus, String tail)` or a streaming
  callback/parallel reader. Ensure stdout/stderr are drained concurrently to
  avoid pipe deadlock.
- Batch summary: `DownloadSummary { job_id, total, completed, skipped_existing,
  skipped_unavailable, failed: Vec<FailedItem>, cancelled }`; emit a concise
  final status message and keep per-item errors retrievable (e.g. in job
  state). Don't spam one status message per item only; `DownloadItemFinished`
  can update a single line or append to a downloads screen.

### 5.2 Cancellation, partial files, cleanup [P]

Current gaps:

- `download()` writes directly to final path with `-y`; on kill/power loss a
  partial file remains and looks complete; `-y` also destroys a previous good
  file on failure.
- If the tokio task is aborted/dropped (app exit/cancel), `Command::output`
  child ffmpeg is not killed by default; orphan can outlive Vidi and consume
  CPU/network until proxy closes.
- yt-dlp fallback likewise discards progress and leaves `.part` files.

Proposal:

1. **Temp file + atomic rename:** write to a hidden temp file in the same
   directory with the correct extension, e.g. `.vidi-<job>-<rand>.<ext>` (or
   `<final>.part.<ext>`), with optional explicit `-f` if extension is
   ambiguous. Keep final path untouched until ffmpeg exits 0 and file is
   non-empty/valid; then `tokio::fs::rename(tmp, final).await` (same
   filesystem, atomic). On error/cancel/drop remove temp. Use a sync `Drop`
   guard for cleanup on async cancellation (`struct TempGuard { path, armed }`);
   disarm after rename. Also sweep stale `.vidi-*.part*`/`*.part` older than
   24 h on startup or job start (pattern documented; don't delete unrelated
   files).
2. **Kill children reliably:** spawn ffmpeg/yt-dlp with
   `.kill_on_drop(true)`, `stdin(Stdio::null())`, piped stdout/stderr; run the
   whole child + readers in a task or hold the child with cancellation
   `tokio::select!`; on cancel call `child.start_kill()`/`kill().await` and
   await the task so the child is reaped before removing temp. On Unix, use
   process group if future helper spawns shells; direct ffmpeg doesn't spawn
   children. Prefer a single `run_child_cancellable(...)` helper shared by
   direct ffmpeg and yt-dlp.
3. **Cancellation tokens:** `watch::channel(false)` or `Arc<AtomicBool>` per
   batch job; each worker checks before resolve, during resolve (select on
   cancel around `resolve_direct_stream`/proxy start), and while ffmpeg/yt-dlp
   runs; cancel stops scheduling new items and aborts active workers. Add
   `App::cancel_download(job_id)` / `cancel_all_downloads` wired to keys/quit.
4. **App exit:** in `run_app` cleanup path (before leaving alternate screen),
   send cancel to all jobs and await join handles with a short timeout (e.g.
   2 s), then force abort/kill; ensure `Drop` cleanup removes temp files.
5. **Skip existing / overwrite:** use `.part` names so existence check only
   considers final completed files; default batch skip existing; single
   download could preserve overwrite (`-y` into temp then rename over final)
   or honor `DOWNLOAD_SKIP_EXISTING`; document behavior.
6. **Concurrent duplicate downloads:** reject duplicate active job for same
   `(video_id, audio_only, format, path)` or let second skip/attach; at minimum
   path reservation prevents two workers writing same temp/final.

### 5.3 `StreamProxy` lifecycle for downloads [P/V]

- Current per-download `StreamProxy` binds `127.0.0.1:0`, proxies `/video` and
  `/audio`, spawns serve task, aborts on `Drop` (`stream_proxy.rs:120-178`).
  Download uses it for UA injection, Range support, and retry/prefetch; keep
  that architecture so ffmpeg never sees signed URLs directly and the proxy
  can centralize retries/refresh.
- Lifecycle ordering on download completion/cancel:
  1. ffmpeg/yt-dlp exits or is killed and awaited;
  2. drop `StreamProxy` (aborts listener task);
  3. remove temp on failure/cancel or rename temp on success.
  Do not drop proxy while child is still running unless intentionally aborting
  the download.
- **Reject passthrough/live streams for direct download:** `resolve_direct_stream`
  can return `DirectStream { passthrough: true, content_type:
  application/vnd.apple.mpegurl|application/dash+xml }` for live manifests
  (`innertube.rs:712-737`; `actions.rs:70-99` handles that for mpv). Current
  `download()` does not check it: `StreamProxy::start` would probe/serve a
  manifest URL as a finite file and ffmpeg would fail. Add an early check in
  `download()`: if `stream.passthrough` or content type is HLS/DASH, return a
  typed `UnsupportedStream` error (immediately fall back to yt-dlp for live
  streams) instead of starting the proxy.
- Proxy behavior notes for downloads from docs 04/05: local headers are
  written before first upstream chunk validation (403 becomes a truncated
  stream rather than a clean HTTP error); `MAX_CONNECTIONS=32`, prefetch 4×1
  MiB per connection; each download uses its own proxy port. With batch
  concurrency 2, total upstream load can grow quickly (2 items × 2 tracks ×
  prefetch 4). Consider a download-specific proxy mode or smaller prefetch if
  403 bursts occur; do not attempt global cross-proxy concurrency multithreading
  in the first iteration.
- Future: one proxy registry serving multiple items/URLs with refresh callback
  can simplify batch reuse, but per-item proxy is simpler and current
  `StreamProxy` API already supports it.

### 5.4 Resume/retry on 403 and URL expiry [P]

Verified facts (docs 04/05 + current code):

- Media URLs are signed Googlevideo URLs bound to client session/IP with
  `expiresInSeconds` ~21540 s (~5h59m observed); `DirectStream` currently drops
  `expiresInSeconds`, itag, and any expiry timestamp.
- `StreamProxy` chunk retries are 4× with 100 ms sleeps per chunk, no
  re-resolve callback; on 403/410 each prefetch task can retry independently,
  then connection closes mid-body. Local ffmpeg sees a truncated stream/error.
- README/docs 04 note ~15% launch-time 403 bursts are transient; retry once
  can succeed. Long downloads on slow connections/queued pauses can outlive URL
  expiry.
- Current direct download does not retry itself; action falls back to yt-dlp
  once on any direct failure (if SponsorBlock empty).

Proposal:

1. **Extend `DirectStream`:** store `video_itag: Option<u64>`,
   `audio_itag: Option<u64>`, `expires_in: Option<u64>`, `duration_secs:
   Option<f64>`, perhaps `title`/`author`; parse from response. This enables
   same-format refresh and metadata/progress/SponsorBlock validation.
2. **Download error classification:** classify direct failures:
   - permanent/unavailable (playability status, private, geo, members, age):
     no retry, skip/fallback per §2.5;
   - signed URL expired / CDN 403/410/416 / truncated stream / connection
     reset / 5xx: retryable up to **1** direct attempt per item (maybe 2 if
     transient network with backoff);
   - local ffmpeg non-zero with stderr showing `Server returned 403`/
     `Input/output error`/`Invalid data`/`moov atom not found` etc.:
     treat as transient if retry budget remains; otherwise fallback yt-dlp;
   - SponsorBlock API/cut errors: handled per §3 (don't trigger URL retry).
3. **Retry action:** delete partial temp file, drop proxy, re-resolve
   `resolve_direct_stream(video_id, quality)` once (this refreshes session and
   URLs; the resolver's own retry loop must be corrected per doc 01/02 to stop
   on bot-check), restart ffmpeg from scratch. On slow downloads/expiry,
   restarting from zero is simplest and matches current model; if resuming is
   required later:
   - *Option A (best long-term):* `StreamProxy` supports a refresh callback:
     on 401/403/410, call `resolve_direct_stream` for the same video/quality
     in single-flight, verify refreshed `total`/content type/itag match, swap
     `Source.url`/UA under lock, retry failed range once; ffmpeg sees seamless
     local stream and continues without restarting. Requires extending
     `StreamProxy::start` signature to accept refresh context
     (`StreamProxyContext { video_id, quality, selected_itags }`) and adding
     `Arc<RwLock<Source>>`/generation counter; docs 04/05 have detailed design.
   - *Option B:* for direct downloads specifically, download video and audio
     tracks separately with reqwest Range/resume into temp files, then mux with
     ffmpeg (`-c copy`), keeping HTTP validators (`ETag`/`Last-Modified`) and
     byte offsets; allows true resume across expiry (re-resolve same itag and
     continue Range at offset if `total` matches), but adds substantial code
     (content-length validation, retry/backoff, progress, cleanup) and doesn't
     use ffmpeg's remote demuxer. Keep as future option; yt-dlp fallback
     already resumes its own `.part` files by default (`--continue` default
     behavior in yt-dlp; verify flags), so fallback can continue where direct
     restarted.
4. **Proactive expiry:** if `expires_in` known, avoid resolving URLs until
   worker starts; estimate whether item could exceed expiry; no need for
   proactive refresh for typical downloads (<6 h), but after pause/cancel,
   re-resolve rather than reusing old stream. Batch workers resolve
   just-in-time already handles this.
5. **Retry budget/circuit breaker:** count player requests per batch; stop on
   repeated `BotCheck`/`RateLimited`; honor backoff with jitter; never infinite
   retry; log/status reason. On direct retry failure, one yt-dlp fallback per
   item (bounded; see §2.5).
6. **ffmpeg fallback `--retries`/fragment retries:** yt-dlp handles its own
   download retries; current `run_background` doesn't pass options; adding
   `--retries 3`/`--fragment-retries 3` maybe useful but don't double-hammer;
   prefer defaults/limited extra attempts and surface errors.

### 5.5 ffmpeg dependency handling/check [P]

- Add `ffmpeg` to `check_dependencies` (`main.rs:193+`) when YouTube platform is
  enabled:
  `("ffmpeg", "direct downloads, audio extraction and SponsorBlock cutting")`.
  Decide whether missing ffmpeg should only warn (current behavior warns and
  sleeps 2 s) or abort; warn is consistent with existing checks. Existing
  yt-dlp media downloads often need ffmpeg too, so this improves diagnostics.
- Add lazy runtime check in `download.rs`:
  ```rust
  pub(crate) fn ffmpeg_probe() -> Result<FfmpegCapabilities>
  ```
  cache in `OnceLock` (check binary via PATH lookup + `ffmpeg -hide_banner
  -version`; optionally `-encoders` for `libmp3lame`/`libopus`/`aac`/
  `libx264`; do not run on every download). On missing binary return friendly:
  `"ffmpeg was not found on PATH; install ffmpeg or disable direct downloads"`
  and do not destroy temp/final. For chosen audio format check needed encoder
  if transcoding; if missing, try copy path where applicable or return
  `UnsupportedEncoder` -> yt-dlp fallback/error message. `ffprobe` is only
  needed for tests/verification (not runtime); don't require it in
  `check_dependencies`.
- Also check `ffmpeg` before SponsorBlock cutting/re-encode; if missing,
  fallback yt-dlp (which likely also needs ffmpeg) and surface message once.
- Document dependency in README / default config comments later; no source
  edits in this doc.

---

## 6. Concrete Rust design / signatures / touchpoints

### 6.1 Proposed module layout

- **`src/download.rs`** — expand from single function to option types,
  filename/container/arg builders, local process runner, temp guard, direct
  download and batch orchestrator; keep pure helpers testable.
- **`src/sponsorblock.rs`** — add action/category fields, validation/filtering/
  keep-range/filter-complex helpers, cache; keep playback chapters compatible.
- **`src/innertube.rs`** — add metadata fields to `DirectStream`; extend
  playlist enumeration (`paginate` limit/seen tokens, skipped-unavailable
  parsing, session reuse); possibly add `next` mix support later.
- **`src/youtube.rs`** — `fetch_playlist_entries` returning entries/skipped/
  truncated with yt-dlp JSON fallback; source classification for Download All.
- **`src/events/actions.rs`** — single download action now starts a job with
  options + progress/cancel; Download All uses batch/download orchestration;
  source propagation from screen.
- **`src/events/list.rs`** — pass source URL/context when opening
  `VideoActionsScreen` (playlist/tab); ensure channel tab info is available.
- **`src/app.rs` / `src/events/mod.rs` / `src/ui/*`** — job manager state,
  new `AppEvent` variants, status bar progress, optional downloads screen,
  cancel keys, help text; `QualitySelectScreen` purpose for download quality.
- **`src/config.rs`** — new `YoutubeConfig` fields/parsing/default comments.
- **`src/player.rs`** — `ytdlp_download_args`/`_audio_args` options (quality,
  format/bitrate, container/codec, `--playlist-end`), cancellable/progress
  process runner with stderr capture; filter skippable categories in
  `ytdlp_sponsorblock_args`.
- **`src/stream_proxy.rs`** — later: refresh context/source swap and early
  status propagation per docs 04/05; first iteration keep per-item proxy, add
  `passthrough` rejection in caller.
- **`src/main.rs`** — `check_dependencies` ffmpeg check; shutdown cancellation
  if needed in `run_app`.

### 6.2 Core data types / signatures [P]

```rust
// src/download.rs

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioOutputFormat { Mp3, M4a, Opus, Copy }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoContainer { Auto, Mp4, Mkv, Webm }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SponsorBlockDownloadMode { Auto, Cut, Chapters, Ytdlp, Off }

#[derive(Debug, Clone)]
pub(crate) struct DownloadOptions {
    pub quality: String,                 // resolved from DOWNLOAD_QUALITY/VIDEO_QUALITY
    pub audio_only: bool,
    pub audio_format: AudioOutputFormat,
    pub audio_bitrate: String,           // validated, e.g. "192k"
    pub container: VideoContainer,
    pub sponsorblock_mode: SponsorBlockDownloadMode,
    pub overwrite: bool,
    pub concurrency: usize,
    pub playlist_limit: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct DownloadContext {
    pub job_id: u64,
    pub tx: tokio::sync::mpsc::UnboundedSender<crate::app::AppEvent>,
    pub cancel: tokio::sync::watch::Receiver<bool>,
}

#[derive(Debug, Default)]
pub(crate) struct DownloadSummary {
    pub total: usize,
    pub completed: usize,
    pub skipped_existing: usize,
    pub skipped_unavailable: usize,
    pub failed: Vec<(String, String)>, // (title, error)
    pub cancelled: bool,
}

pub(crate) enum SingleDownloadError {
    NotYoutube,
    UnsupportedStream(&'static str), // live/manifest, SponsorBlock unsupported, ...
    Cancelled,
    Ffmpeg(String),
    Io(std::io::Error),
    SponsorBlock(String),
}

pub(crate) async fn download_video(
    video: &Video,
    options: &DownloadOptions,
    download_dir: &std::path::Path,
    ctx: &DownloadContext,
) -> Result<DownloadedFile, SingleDownloadError>;

pub(crate) async fn download_batch(
    entries: Vec<Video>,
    options: &DownloadOptions,
    download_dir: &std::path::Path,
    ctx: DownloadContext,
    skipped_unavailable: usize,
) -> DownloadSummary;

// Pure/testable helpers:
pub(crate) fn sanitize_component(value: &str, fallback: &str) -> String;
pub(crate) fn audio_extension(format: AudioOutputFormat, source_mime: Option<&str>) -> &'static str;
pub(crate) fn video_extension(video_mime: &str, audio_mime: Option<&str>, pref: VideoContainer) -> &'static str;
pub(crate) fn build_ffmpeg_video_args(...) -> Vec<String>;
pub(crate) fn build_ffmpeg_audio_args(...) -> Vec<String>;
pub(crate) fn build_ffmpeg_cut_args(...) -> Vec<String>;
pub(crate) fn parse_ffmpeg_progress_line(line: &str, out: &mut ProgressState);
```

```rust
// src/sponsorblock.rs

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SegmentAction { Skip, Poi, Chapter }

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Segment {
    pub start: f64,
    pub end: f64,
    pub title: String,
    pub category: String,
    pub action_type: SegmentAction,
    pub video_duration: Option<f64>,
}

pub(crate) fn categories(value: &str) -> Vec<String>;
pub(crate) fn skippable_categories(value: &str) -> Vec<String>;
pub(crate) fn parse_segments(data: &Value) -> Vec<Segment>;
pub(crate) fn filter_by_duration(
    segments: &[Segment],
    duration: Option<f64>,
) -> (Vec<Segment>, usize /* dropped */);
pub(crate) fn skip_cut_ranges(
    segments: &[Segment],
    config_categories: &[String],
    duration: Option<f64>,
) -> Vec<(f64, f64)>;
pub(crate) fn merge_ranges(ranges: &[(f64, f64)]) -> Vec<(f64, f64)>;
pub(crate) fn keep_ranges_from_cuts(cuts: &[(f64, f64)], duration: f64) -> Vec<(f64, f64)>;
pub(crate) fn sponsorblock_cut_filter_complex(
    keep: &[(f64, f64)],
    video_input: usize,
    audio_input: usize,
    separate_audio: bool,
) -> String;
pub(crate) fn chapters_metadata(segments: &[Segment]) -> String;
pub(crate) async fn fetch_segments_cached(
    video_id: &str,
    config: &str,
    cache_dir: &std::path::Path,
    duration: Option<f64>,
) -> Vec<Segment>;
```

```rust
// src/innertube.rs additions
pub(crate) struct DirectStream {
    // existing fields...
    pub video_itag: Option<u64>,
    pub audio_itag: Option<u64>,
    pub duration_secs: Option<f64>,
    pub expires_in: Option<u64>,
    pub title: Option<String>,
    pub author: Option<String>,
}

pub(crate) struct PlaylistEnumeration {
    pub entries: Vec<Video>,
    pub skipped_unavailable: usize,
    pub truncated: bool,
}
// youtube.rs:
pub async fn fetch_playlist_enumeration(
    source: &PlaylistSource,
    limit: usize,
) -> Result<PlaylistEnumeration>;
```

```rust
// src/player.rs additions
pub fn ytdlp_download_args(
    url: &str,
    download_dir: &Path,
    clients: &str,
    quality: Option<&str>,
    container: Option<&str>,
    playlist_end: Option<usize>,
) -> Vec<String>;
pub fn ytdlp_download_audio_args(
    url: &str,
    download_dir: &Path,
    clients: &str,
    format: &str,
    bitrate: &str,
    playlist_end: Option<usize>,
) -> Vec<String>;
pub async fn run_child_with_progress(
    args: &[String],
    cancel: &tokio::sync::watch::Receiver<bool>,
    on_progress: impl FnMut(ProgressEvent) + Send + 'static,
) -> Result<ChildOutcome>;
```

(Existing call sites/unit tests in `player.rs:1406-1430` must be updated for
new parameter defaults or keep wrappers with old signatures.)

### 6.3 Touchpoint map

| Area | File / current function |
|---|---|
| Single direct download | `src/download.rs:66` (`download`), `:6` sanitize, `:29` extension |
| Actions dispatch | `src/events/actions.rs:441-588` (`Download`, `Download (Audio Only)`, `Download All`, `Download All (Audio Only)`) |
| yt-dlp runner | `src/player.rs:775` (`run_background`), `:1042`/`:1062` download args, `:1024` sponsorblock args |
| Playlist list/source | `src/events/list.rs:678` custom playlists, `:885` channel tab, `src/app.rs:203` VideoActionsScreen |
| Enumeration | `src/innertube.rs:1276` paginate, `:1426` playlist_videos, `:1528` channel_tab_videos, `:887` find_continuation, `:1237` videos_from_response |
| Source classification | `src/innertube.rs:1581` `classify_url`; `src/youtube.rs:308` `fetch_playlist`, `:10` `run_yt_dlp`, `:47` `parse_playlist_json` |
| Direct stream fields | `src/innertube.rs:41` `DirectStream`, `:518` `parse_direct_stream`, `:755` `resolve_direct_stream` |
| SponsorBlock | `src/sponsorblock.rs:53` fetch, `:83` parse, `:140` chapters; `src/events/actions.rs:53-125` playback integration |
| App events/UI | `src/app.rs:11-81` AppEvent, `:300` App, `src/events/mod.rs:189-201`, `src/ui/mod.rs:551` status bar, `src/ui/actions.rs:13` actions display |
| Config | `src/config.rs:5-49`, `:331-406`, `:576-635`; `src/app.rs:613` quality options |
| Dependencies | `src/main.rs:155` binary_exists, `:193` check_dependencies; `src/stream_proxy.rs:120` start, `:20` Drop |
| Progress/retry helpers | `src/player.rs:737` playback_error_summary, `:997-1006` failure classifiers; `src/stream_proxy.rs` retry loops |

---

## 7. Tests and verification plans

### 7.1 Unit tests (no network, no ffmpeg required)

`src/download.rs`:

- sanitize: existing cases plus long title truncation at UTF-8 boundary,
  channel fallback, title only dots/spaces, control chars, collision suffix
  helper (`unique_output_path` appends `[id]` before extension and never
  exceeds byte cap).
- `audio_extension`/`video_extension` matrix: mp4+mp4, webm+webm, mixed,
  muxed, unknown, explicit container override; format→extension mapping.
- `build_ffmpeg_*_args`: assert argv contains expected `-map`, `-c copy`,
  `-c:a` mapping, `-metadata title=...`, `-progress pipe:1`,
  `-nostdin -y`, temp output; ensure paths with spaces/unicode are single argv
  elements; no shell interpolation.
- `parse_ffmpeg_progress_line`: parse `out_time_us`, `total_size`, `speed`,
  `progress=end`; ignore malformed lines; saturate percent.
- batch helpers: dedupe by video id preserves order, skip unavailable count,
  summary counts completed/skipped/failed, `DownloadSummary` serialization/
  formatting.

`src/sponsorblock.rs`:

- parse action types `skip/poi/chapter`, category/description/title,
  missing `videoDuration`; reject non-finite/negative; drop `(0,0)`; start<=1
  normalize; POI +1; preserve new fields.
- duration filter cases from yt-dlp: diff <1 pass; diff <5 and <5% of duration
  pass; diff >=5 or ratio >=5% drop; end within 1s of duration clamps; end
  beyond duration clamps.
- skip ranges exclude `poi_highlight`, `chapter`, and non-`skip` actions even if
  category in config; merge overlapping/adjacent cuts; empty/all-video cuts;
  keep ranges expected for `[0,2]`, `[5,12]`, duration 12; no-cut path returns
  empty cuts.
- `filter_complex` string for single muxed input vs separate inputs: correct
  input labels `[0:v]`/`[1:a]`, `atrim`, `setpts`, `asetpts`, `concat=n=...`;
  escaping/FFmetadata title with `;`/`=`/newline.
- cache: temp dir round-trip, TTL expiry, category mismatch refetch, corrupt
  JSON ignored, stale fallback on simulated error; no real HTTP.

`src/innertube.rs`/`src/youtube.rs`:

- fixture JSON parsing: `playlistVideoRenderer` and `lockupViewModel` entries;
  continuation both `continuationItemRenderer` and new
  `continuationItemViewModel...innertubeCommand`; repeated continuation token
  stops loop; pagination limit/truncation; unavailable/private markers skipped
  with count; dedupe across pages; `VL` prefix handling; mix detection is
  classified as fallback (not `VL<RD...>` direct); `DirectStream` metadata/
  itag/duration/expiry parse from fixture player response.

`src/player.rs`:

- updated download args: `--audio-format` selected in `{mp3,m4a,aac,opus}`,
  `--audio-quality` bitrate, `--playlist-end` only batch, `--ignore-errors`
  batch, selector/container options; sponsorblock arg filters out
  `chapter`/`poi_highlight`; `ytdl_format` codec preference tests from doc 04.
- progress parser for yt-dlp lines and stderr tail helper.
- config parsing tests: new keys defaults/override/invalid values.

### 7.2 Local ffmpeg integration tests (no YouTube network)

Use synthetic lavfi media under a per-test temp directory (e.g.
`std::env::temp_dir().join(format!("vidi-dl-test-{}", std::process::id()))`):
skip tests if `ffmpeg`/`ffprobe` not in PATH; clean up in guard. Tests:

1. **Generate source** (`testsrc2` + `sine`, 6–12 s, H.264/AAC mp4, optional
   webm VP9/Opus) using ffmpeg; no network.
2. **Direct mux args** using local file URLs instead of proxy URLs: validate
   `build_ffmpeg_video_args` output for mp4+mp4 → mp4, webm+webm → webm,
   mixed → mkv; ffprobe confirms expected codecs and duration; metadata title/
   artist present. Local mixed mux test (`mixed.mkv`, h264+opus) verified
   working on ffmpeg n9.1.
3. **Audio format tests:** transcode mp3 192k; AAC copy/transcode `.m4a`;
   Opus copy/transcode `.opus`; verify extension and codec using ffprobe JSON.
4. **SponsorBlock cut tests:** use keep intervals `[0,2]` + `[5,12]` on a 12 s
   fixture; run filter_complex builder + re-encode; assert output duration
   ~9.0 s ±0.05 s, video frame count expected (270 at 30 fps) ±1, audio/video
   stream durations within tolerance, no ffmpeg decode warnings (`ffmpeg -v
   error -i out -f null -` exit 0 / empty stderr), optional beep markers to
   verify audio content at timestamps. Audio-only cut to mp3 verify ~9 s.
   Include a regression test documenting why concat-demuxer `-c copy` is not
   used at non-keyframes (or test expected failure separately, marked only as
   documentation/ignored if platform ffmpeg differs).
5. **Chapters metadata test:** embed ffmetadata chapters and assert
   `ffprobe -show_chapters` titles/timestamps; verify escaping.
6. **Cancellation/cleanup test:** spawn a long synthetic encode through the
   cancellable runner; send cancel; assert child process gone, temp removed,
   final absent; orphan check via `wait`/`try_wait`. Also simulate ffmpeg failure
   (invalid input) and assert temp removed, existing final preserved, stderr
   tail captured.
7. **Skip/collision tests:** pre-create final path → batch reports
   AlreadyExists and does not invoke ffmpeg/overwrite; two items same
   sanitized title produce unique `[id]` paths.

Local experiment evidence already produced (reproducible commands; see §3.3
table): temp artifacts under `/tmp/opencode/downloads/sponsor-cut-test/`
(`src.mp4`, `filter.mp4`, `select.mp4`, `concat_copy.mp4`, `cut.mp3`,
`mixed.mkv`, etc.). Keep tests deterministic and short (<5 s each) so `cargo
test` stays fast; make ffmpeg-present tests skip gracefully if absent.

### 7.3 Manual verification checklist (keep live requests minimal)

- Use a temporary `DOWNLOAD_DIRECTORY` under `/tmp/opencode/downloads/manual/`
  to avoid touching real media; do not run batches of unrelated videos.
- Single video direct download with `SPONSORBLOCK` empty: confirm output path,
  ffprobe streams/duration, metadata, temp file gone, progress events, cancel
  key kills ffmpeg and removes temp, no recent/watched change.
- Single audio download each `AUDIO_FORMAT` (`mp3`, `m4a`, `opus`) with a short
  video; verify container/codec and bitrate.
- SponsorBlock audio cut: pick one video with segments; compare expected cuts
  from a single SponsorBlock API response; verify duration reduction,
  A/V sync/content; verify playback chapters still work when configured.
- Video with `SPONSORBLOCK_DOWNLOAD_MODE=ytdlp` falls back once; with `cut`
  opt-in verify re-encode and fallback behavior on unsupported/live.
- Playlist Download All: use a tiny public playlist (or the local fixture
  parser tests); confirm enumerate count/truncation warning, dedupe, skip
  existing/existing output, unavailable entry skip, per-item progress, final
  summary, cancel mid-batch; confirm `ListContext::ChannelTab` Download All
  enumerates channel tab rather than one video; verify mix falls back to yt-dlp
  bounded by `--playlist-end`.
- URL expiry/403 retry: hard to force without waiting; unit-test error
  classification with captured ffmpeg/yt-dlp stderr fixtures and simulate
  re-resolve in a test double; optionally test one expired URL from a cached
  resolve snapshot only if it is already expired (do not generate traffic).
- Missing ffmpeg: run with PATH excluding ffmpeg; verify friendly message and
  no orphan temp/final.
- Never put network-heavy tests in CI/default `cargo test`; keep live probes
  manual and single-shot.

---

## 8. Prioritized roadmap / effort–impact

| Rank | Proposal | Effort | Impact | Dependencies |
|---|---|---|---|---|
| 1 | Progress/error capture, temp rename, kill-on-cancel, `ffmpeg` dependency check, skip-existing/collision baseline | Low–Medium | High (all downloads visibly reliable; fixes generic errors/partial files) | `download.rs`, `player.rs`, `main.rs`, `app.rs` |
| 2 | `Download All` source propagation + playlist enumeration (limit/pagination, skip unavailable, dedupe) + bounded direct batch + yt-dlp fallback | Medium | High (core requested gap; fixes channel-tab bug and silent yt-dlp loops) | `app.rs`, `events/list.rs`, `innertube.rs`, `youtube.rs`, `download.rs` |
| 3 | SponsorBlock strict filtering/duration/cache; direct audio cutting; preserve yt-dlp video fallback; config modes | Medium | High (audio-only SB direct downloads; correct cut boundaries) | `sponsorblock.rs`, `download.rs`, `events/actions.rs` |
| 4 | Config options `DOWNLOAD_QUALITY`, `AUDIO_FORMAT`, `AUDIO_BITRATE`, `DOWNLOAD_CONTAINER`, concurrency/limit; mirror in yt-dlp args; Download quality picker | Medium | Medium–High | `config.rs`, `player.rs`, `app.rs`, `ui/actions.rs` |
| 5 | URL expiry/403 retry once with re-resolve; typed error classification; incremental skip/status; progress parsing for yt-dlp | Medium | Medium–High | `download.rs`, `innertube.rs`, `player.rs`; rely on docs 01/02 resolver fixes |
| 6 | `StreamProxy` refresh callback + early upstream status propagation (docs 04/05 P0/P1) and download-specific prefetch tuning | Medium | High for long downloads/queue; needed for seamless resume | `stream_proxy.rs`, `innertube.rs` |
| 7 | Direct video re-encode cutting (`cut` mode) / chapters embedded mode; filename/title/metadata from player response | Medium–High | Medium on powerful machines; low priority on 15W laptop due to CPU; useful with opt-in | `download.rs`, `sponsorblock.rs`, `innertube.rs` |
| 8 | Partial HTTP Range resume of direct tracks, per-format picker, full codec model from doc 04 | High | Medium (nice-to-have; yt-dlp fallback covers resume) | docs 04 P1 format model, larger engine |

Suggested minimal first PR sequence (incremental, low risk):

1. **Runner/temp/cancel/progress plumbing + ffmpeg check** (works for existing
   direct single download and Download All yt-dlp).
2. **`Download All` source + direct batch** with enumeration fallback to
   yt-dlp; fix channel tab context.
3. **SponsorBlock model + audio cutting/cache**; video remains yt-dlp; expose
   config mode.
4. **Download options (quality/audio/container) + yt-dlp arg parity.**
5. **Retry/expiry + proxy refresh**, then optional video cut/chapters.

---

## 9. Verification artifacts and references

Local (not committed, disposable) artifacts under
`/tmp/opencode/downloads/sponsor-cut-test/`:

- `src.mp4` — 12 s lavfi `testsrc2` + `sine`, 320×240@30, H.264/AAC, GOP 120.
- `filter.mp4` — filter_complex trim/atrim+concat re-encode, 9.0 s / 270
  frames, no errors.
- `select.mp4` — select/aselect expression variant, 8.967 s / 269 frames.
- `concat_copy.mp4`, `concat_ss_copy.mp4` — concat demuxer stream-copy
  experiments with `inpoint/outpoint` and `-ss/-t`; both showed duplicate/
  non-monotonic DTS warnings and 300 frames vs expected 270.
- `cut.mp3` — audio-only atrim+concat MP3 cut, 9.0 s.
- `mixed.mkv`, `copy.m4a`, `copy.opus`, `aac.m4a` — container/remux checks.
- `prog.mp4` — `-progress pipe:1 -nostats` output sample.

Source/docs references:

- Current working tree: `src/download.rs`, `src/sponsorblock.rs`,
  `src/events/actions.rs`, `src/events/list.rs`, `src/player.rs`,
  `src/config.rs`, `src/youtube.rs`, `src/innertube.rs`,
  `src/stream_proxy.rs`, `src/app.rs`, `src/events/mod.rs`, `src/ui/`,
  `src/main.rs`.
- Previous research docs in this series: `docs/innertube-research/01-clients-and-player.md`,
  `02-botcheck-and-auth.md`, `03-feature-parity.md`,
  `04-formats-and-quality.md`, `05-proxy-and-mpv.md` (sections §2 playlists,
  §4 downloads, §6 SponsorBlock, §7.2 quality/UI, §4.3 codec policy, §5 URL
  expiry, §6–7 proxy/mpv proposals).
- Local yt-dlp 2026.12.12:
  `/usr/lib/python3.14/site-packages/yt_dlp/postprocessor/sponsorblock.py`,
  `.../postprocessor/modify_chapters.py`,
  `.../postprocessor/ffmpeg.py` (`ACODECS`, `ModifyChaptersPP`,
  `FFmpegExtractAudioPP`), `.../options.py` (`--sponsorblock-*`,
  `--audio-format`, `--audio-quality`, `--paths`).
- Local ffmpeg n9.1 (`/usr/bin/ffmpeg`), encode/filter capabilities queried
  locally (see §1.4).

No live YouTube or SponsorBlock network requests were issued during this
research; docs 01–05 already contain the live network observations and should
be consulted before changing session/client behavior.
