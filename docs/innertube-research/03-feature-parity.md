# Feature parity for direct YouTube playback

Research date: 2026-12-20  
Codebase: Vidi `v0.6.11-experimental` (`e937a4b`, release v0.6.11)  
Scope: research only; no source changes. Raw probe responses were kept under
`/tmp/opencode/parity/` and are not part of the repository.

This document separates:

- **Verified** — read from the current Vidi source, local yt-dlp source at
  `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/`, the local
  Grayjay plugin at `/tmp/opencode/grayjay-youtube/YoutubeScript.js`, or from
  the small live HTTP probes described below.
- **Proposal / uncertainty** — implementation suggestions or things not
  proven by a live probe.

## 0. Executive summary

Current direct playback covers only **single-video Watch**:

```
video_action_execute("Watch")
  -> watch_video()
     -> innertube::resolve_direct_stream(video_id, quality)
     -> stream_proxy::StreamProxy::start(stream)
     -> player::mpv_direct_watch_args(proxy/video, proxy/audio, title)
     -> player::launch_player_status_watched(...)
  -> on resolution/start failure only: yt-dlp/mpv fallback
```

Everything else still goes through yt-dlp or streamlink:

- **Play All** launches `mpv` with a playlist URL and the yt-dlp hook.
- **Queue -> Play Queue** launches `mpv` with `mpv_queue_args` (URLs, still
  yt-dlp per item).
- **Download / Download (Audio Only)** are pure yt-dlp argument builders.
- **Twitch/Kick live** use streamlink; Twitch live archives and Kick VODs use
  yt-dlp/`resolve_stream_url`.
- **SponsorBlock on direct playback is completely absent** (the direct path
  never passes `mpv_sponsorblock_args`, and yt-dlp raw options would not apply
  without the yt-dlp hook).
- **Live YouTube** direct resolution is not designed for it and falls back to
  yt-dlp after failures.
- URL parsing has gaps for **clips**, **music browse URLs**, **channel live
  URLs**, and **playlist-only deep links**; channel **Playlists** tabs still
  fall back to yt-dlp.
- Two existing InnerTube pagination issues affect playlist/channel expansion:
  1. `find_continuation()` does not understand the newer
     `continuationItemViewModel` wrapper.
  2. The hardcoded WEB client version is stale relative to the homepage ytcfg
     (live probe: a playlist continuation returned only `responseContext` and
     `trackingParams` with the hardcoded version).

Highest-value fixes are: restore SponsorBlock on direct playback, make
Play All/queue use a Rust-managed sequence of direct-playback items with
per-item fallback/progress, then extend direct downloads (ffmpeg muxing) and
live HLS support.

---

## 1. Current direct-playback code map (verified)

### 1.1 `src/innertube.rs`

- `resolve_direct_stream(video_id, quality)` — lines ~510-546.
  - Fetches a `PlayerSession` from the YouTube homepage (`fetch_player_session`,
    lines ~231-279): `INNERTUBE_API_KEY`, `VISITOR_DATA`, `STS`, cookies.
  - Session cache is one global entry with a 300 s TTL (`SESSION_CACHE`,
    lines ~200-229).
  - Tries profiles in order:
    - `VISIONOS_PROFILE`: `clientName: "VISIONOS"`,
      `clientVersion: "1.02"`, `x-youtube-client-name: "101"`.
    - `IOS_PRODUCER_PROFILE`: `clientName: "IOS_PRODUCER"`,
      `clientVersion: "0.147.945"`, `x-youtube-client-name: "92"`.
  - `fetch_player_data()` (lines ~459-508) POSTs to
    `https://www.youtube.com/youtubei/v1/player?key=<key>&prettyPrint=false&id=<video_id>`
    with `videoId`, `cpn`, `contentCheckOk`, `racyCheckOk`, client context,
    `user.lockedSafetyMode: false`, and
    `playbackContext.contentPlaybackContext` containing
    `html5Preference: "HTML5_PREF_WANTS"`, `signatureTimestamp`, and
    `referer: "https://www.youtube.com/watch?v=<video_id>"`.
  - Retry loop: up to 3 session attempts × 2 profiles. After the first
    attempt, `refresh = true`, so a bot-check failure can trigger up to
    3 homepage GETs and 6 player POSTs.
- `parse_direct_stream(data, quality, user_agent)` — lines ~309-427.
  - Requires `playabilityStatus.status == "OK"`.
  - Reads only `streamingData.adaptiveFormats` and `streamingData.formats`.
  - Skips formats with `drmFamilies` non-empty and formats without a direct
    `url` (i.e. ignores `signatureCipher`/`cipher`).
  - Picks video by tuple `(height, fps, bitrate)` under an optional height
    cap parsed from the leading digits of `quality` (`best`/empty = no cap).
  - Picks audio only from `adaptiveFormats`, preferring
    `audioTrack.audioIsDefault == true`, then bitrate.
  - Requires **both** a video format and an adaptive audio format
    (`best_audio.context("YouTube returned no playable audio format")?`),
    so muxed-only and manifest-only streams fail.
  - Returns `DirectStream { video_url, audio_url, video_content_type,
    audio_content_type, video_length, audio_length, user_agent }`.
- Existing InnerTube browser helpers:
  - `post(endpoint, body)` — lines ~548-563; always POSTs
    `https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false` with
    the fixed WEB `client_context()` (`clientName: "WEB"`,
    `clientVersion: "2.20250520.01.00"` from source line 7). The live
    homepage ytcfg returned a newer client version (`2.202612...` prefix),
    so this constant is stale.
  - `classify_url` — lines ~1257-1286: recognizes `ChannelTab` for
    `/videos`, `/shorts`, `/streams`; any URL containing `list=` as
    `Playlist`; `results?search_query=` as `SearchResults`; otherwise
    `Unsupported`.
  - `playlist_videos(playlist_id, limit)` — lines ~1102-1117: `browse` with
    `browseId: "VL<id>"` (or existing `VL` id), paginates up to 5 pages,
    sets `playlist_url = https://www.youtube.com/playlist?list=<id>`.
  - `paginate(endpoint, first_body, limit)` — lines ~952-973: caps at 5
    continuation pages; uses `find_continuation(&resp)`.
  - `find_continuation` — lines ~584-592: recursively collects every
    `continuationCommand` value and takes the **first** object's `.token`.
    In a live playlist browse response the first `continuationCommand` is the
    outer wrapper under `continuationItemViewModel.continuationCommand` and
    has no `token`; the token is one level deeper at
    `...continuationCommand.innertubeCommand.continuationCommand.token`.
    Therefore new playlist/search layouts can stop after page 1.
  - `channel_tab_videos` — lines ~1204-1226; tab params:
    - Videos: `EgZ2aWRlb3PyBgQKAjoA`
    - Shorts: `EgZzaG9ydHPyBgUKA5oBAA==`
    - Streams: `EgdzdHJlYW1z8gYECgJ6AA==`
  - `resolve_browse_id` / `channel_meta` — lines ~1140-1247;
    `navigation/resolve_url` with `url`; cache at
    `~/.cache/vidi/browse_ids.json`.
  - `videos_from_response` — lines ~913-950: parses `videoRenderer`,
    `gridVideoRenderer`, `playlistVideoRenderer`, `shortsLockupViewModel`,
    `lockupViewModel` (only `CONTENT_TYPE_VIDEO` / `SHORTS`).

### 1.2 `src/stream_proxy.rs`

- `StreamProxy::start(stream)` binds `127.0.0.1:0` and exposes `/video` and
  optionally `/audio`; aborts its listener on Drop.
- Both sources must have a finite byte length. If `DirectStream` supplies no
  length, `probe_source()` sends a `Range: bytes=0-0` request and requires
  `Content-Range`/`Content-Length`.
- Upstream requests use only the client `User-Agent` and `Range`; no Referer
  or Cookie forwarding.
- Chunking: first 256 KiB, then 1 MiB chunks with 4 prefetched requests;
  up to 4 retries per chunk (100 ms sleep).
- `parse_range` supports `bytes=a-b`, `bytes=a-`, `bytes=-n`.
- No live/manifest, no re-resolution on expired/403 upstream, no range
  forwarding beyond proxy's own chunk logic.

### 1.3 `src/events/actions.rs`

- `attempt_watch` (lines ~20-51) — yt-dlp path. Builds
  `player::mpv_watch_args`, appends `mpv_sponsorblock_args`, `--log-file`,
  resume `--start`, progress IPC + `progress::track`, launches watched
  player.
- `attempt_watch_direct` (lines ~53-82) — direct path. Starts proxy, builds
  `player::mpv_direct_watch_args`, appends `--log-file`, resume `--start`,
  progress IPC + `progress::track`, launches watched player. **No
  SponsorBlock args.**
- `watch_video` (lines ~84-148):
  - Tries direct if
    `youtube::video_id_from_arg(&video.id)` or
    `youtube::video_id_from_arg(&video.url)` succeeds.
  - Direct loop `for attempt in 0..2`: resolves stream again each attempt,
    runs player, retries only if `should_retry_playback(&log)`.
  - `direct_used` is set to `true` as soon as `attempt_watch_direct` returns
    `Ok` (even if mpv exits non-zero). Consequently, if direct playback
    starts and then fails twice, it **does not** fall back to yt-dlp. It only
    falls back when resolution fails or `attempt_watch_direct` itself returns
    `Err`.
  - Yt-dlp fallback: primary client twice, then `YTDLP_CLIENTS_FALLBACK`
    (`web`) if different.
  - Error is taken from the last log's `playback_error_summary`.
  - Updates recent/watched after playback.
- `video_action_execute` (lines ~299-469):
  - `"Watch"` -> `watch_video`.
  - `"Watch (Select Quality)"` -> `QualitySelectScreen` with
    `app::quality_options()` (`best`, `2160`, `1440`, `1080`, `720`, `480`,
    `360`, `240`).
  - `"Play All"` (lines ~316-322) -> `player::mpv_watch_args(playlist_url,
    title, quality, clients)` where `playlist_url = video.playlist_url` or
    `video.url`; still yt-dlp.
  - `"Download"` / `"Download (Audio Only)"` -> spawned
    `ytdlp_download_args` / `ytdlp_download_audio_args` +
    `ytdlp_sponsorblock_args` (`--sponsorblock-remove`).
  - `"Download All"` / `"Download All (Audio Only)"` -> same with
    `video.playlist_url` or `video.url`.
  - `"Add to Queue"` pushes `Video` to `app.queue`.
- `handle_video_actions`/quality select: quality selected only affects
  playback, not downloads.

### 1.4 `src/events/list.rs`

- Queue construction: `Tab` toggles queue membership (lines ~238-255);
  Queue screen (`build_queue_screen`, lines ~381-396) has Play Queue,
  Clear Queue, and video items.
- `ListContext::Queue` Play (lines ~813-846):
  - `mpv_queue_args(&urls, quality, clients)` where `urls` are all
    `video.url` values.
  - Appends one `mpv_sponsorblock_args` for the first YouTube URL.
  - Launches `player::launch_player(args, first_title, animated)`; adds all
    queue entries to recent and marks all watched after mpv exits.
  - **No per-item progress tracking** (no `progress::track` in this path);
    `ensure_mpv_ipc_arg` still gives now-playing IPC controls.
- `ListContext::CustomPlaylistActions`: `fetch_playlist(pl.playlist_url,
  limit)` (Innertube fast path if classified; yt-dlp fallback).
- Channel tab handling in actions/list both support Videos/Shorts/Streams;
  Playlists tab builds URL ending `/playlists` and calls `fetch_playlist`.
  `ChannelTab::from_url` does not recognize `/playlists`, so that path falls
  to yt-dlp.

### 1.5 `src/player.rs`

- `mpv_watch_args` (lines ~849-859): `mpv`, URL, title/mpris title,
  `--ytdl-format=<ytdl_format>`, YouTube client raw-option,
  `--msg-level=ffmpeg=error`.
- `ytdl_format` (lines ~781-791): `bestvideo[protocol!*=m3u8]+bestaudio/...`
  with height cap.
- `mpv_direct_watch_args` (lines ~861-873): `mpv`, optional title/mpris,
  `--audio-file=<audio_url>` if present, quiet ffmpeg, video URL. No
  `--ytdl-format`, no SponsorBlock, no subtitles.
- `mpv_queue_args` (lines ~903-914): `mpv --ytdl-format=... <urls...>`;
  client args appended if any URL matches `is_youtube_url`.
- `mpv_sponsorblock_args` (lines ~997-1006):
  `--ytdl-raw-options-append=sponsorblock-mark=<categories>` only for
  YouTube URLs. Note this relies on mpv's `ytdl_hook` running yt-dlp; it does
  nothing for direct proxy URLs.
- `ytdlp_download_args` (lines ~1026-1044):
  `yt-dlp <url> --output <download_dir>/videos/individual/%(channel)s/%(title)s.%(ext)s`
  + `--extractor-args youtube:player_client=<clients>` for YouTube.
- `ytdlp_download_audio_args` (lines ~1046-1069):
  `yt-dlp <url> -x -f bestaudio --audio-format mp3 --output
  <download_dir>/audio/individual/%(channel)s/%(title)s.%(ext)s`
  + same client pin.
- `ytdlp_sponsorblock_args` (lines ~1008-1014):
  `--sponsorblock-remove <categories>` for YouTube URLs.
- `playback_command` (lines ~111-135): maps keys to mpv IPC; `n`/`p` send
  `["playlist-next"]` / `["playlist-prev"]`; `q`/Esc/Ctrl-C quit.
- `run_now_playing` / `launch_player_status_watched`: owns the playback loop,
  displays now-playing, handles keys and IPC commands. `watch_startup_log`
  scans mpv log for retryable googlevideo/audio-EOF failures.
- `ensure_mpv_ipc_arg` auto-adds `--input-ipc-server=<cache>/mpv-<pid>-<nanos>.sock`.

### 1.6 `src/progress.rs` and `src/config.rs`

- Progress keyed by `video.id` in `~/.cache/vidi/watch_progress.json`;
  `finished_fraction = 0.90`, min resume 30 s, max 500 entries.
- `progress::track(socket, video_id)` polls IPC state every 2 s and calls
  `update_entry`.
- Config `YoutubeConfig` fields include `player`, `video_quality`,
  `download_directory`, `watch_progress`, `sponsorblock` (String, empty =
  disabled), `ytdlp_client`, `show_shorts`, `playback_animation`.
- `load_youtube_config` reads `SPONSORBLOCK` as raw string except literal
  `false` -> empty.
- `write_default_youtube_config` documents SponsorBlock as
  "categories to skip (mpv) / remove (downloads)".

### 1.7 `src/youtube.rs` / `src/main.rs` URL handling

- `video_id_from_arg` (youtube.rs ~200-248):
  - Bare 11-char `[A-Za-z0-9_-]{11}`.
  - `http(s)://youtu.be/<11>`.
  - Hosts: exact `youtube.com`, `youtu.be`, any `*.youtube.com`
    (so `m.youtube.com`, `music.youtube.com` work), `*.youtube-nocookie.com`.
  - Paths: `/watch` + query param `v=`; `/shorts/`, `/live/`, `/embed/`,
    `/v/`.
  - Rejects channel URLs, `/clip/`, `/playlists`, `/browse/...`, playlist-only
    URLs without a video id, and non-YouTube hosts.
- `main.rs` deep-link CLI accepts exactly one positional arg; only if
  `video_id_from_arg` succeeds. It always constructs a synthetic `Video`
  with `title = id`, url `https://www.youtube.com/watch?v=<id>`, and calls
  `events::play_video_directly` -> `video_action_execute("Watch")`.
- `classify_url` (innertube.rs) is separate from CLI parsing and handles
  channel tabs, any `list=` parameter, and search results URLs.
- `is_youtube_url` (player.rs ~992-995) is a naive lowercase `contains`
  check for `youtube.com`/`youtu.be` (note: matches e.g.
  `notyoutube.com`; existing behavior).

---

## 2. Playlists and Play All

### 2.1 Verified current behavior

- Play All passes a playlist URL to mpv and relies on mpv's yt-dlp hook. It
  does not enumerate entries in Rust and does not use `DirectStream` at all,
  so no direct streams, no direct SponsorBlock logic, no per-entry fallback.
- `playlist_videos(id, limit)` already calls `browse` with
  `browseId: "VL<id>"` and sets `Video.playlist_url` for every entry.
- However:
  - New `browse` playlist responses in the live probe used
    `lockupViewModel` entries (not `playlistVideoRenderer`), and Vidi's
    `video_from_lockup` only handles `LOCKUP_CONTENT_TYPE_VIDEO` /
    `LOCKUP_CONTENT_TYPE_SHORTS` (it returns `None` for playlist lockups).
  - Playlist continuation in the probe was under
    `contents.twoColumnBrowseResultsRenderer.tabs[].tabRenderer.content.sectionListRenderer.contents[].itemSectionRenderer.contents[].continuationItemViewModel.continuationCommand.innertubeCommand.continuationCommand.token`.
    Vidi's `find_continuation` grabbed the outer `continuationCommand`
    object (no token) and returned `None`.
  - The probe also showed the stale fixed WEB `clientVersion`; a
    continuation request sent with Vidi's hardcoded WEB context returned only
    `responseContext` and `trackingParams` (no content). This could be due to
    the client version and/or missing visitor/session context. It is a
    concrete risk to verify before relying on pagination.
  - `paginate()` hard-caps at 5 pages, suitable for a 30-item default view
    but not for "Play All" of a large playlist (hundreds/thousands entries).
  - Channel tab `/playlists` is not recognized by `ChannelTab::from_url` and
    has no playlist-card parser, so it falls back to yt-dlp.
  - `playlist_videos` returns videos and tags `playlist_url`, but channel-tab
    videos returned by `channel_tab_videos` do not get `playlist_url` set.
  - Mix playlists (`list=RD...`): `classify_url` treats them as regular
    `Playlist` and `playlist_videos` browses `VL<id>`. yt-dlp source notes
    mixes are extracted from the watch `next` inline playlist instead of the
    playlist tab, and treats `MLCT`/`RLTD...` as known-unviewable playlist
    pages.

### 2.2 Verified InnerTube endpoints, params, and fields

All requests are `POST` with JSON body containing `context`.

#### Playlist browse

`POST https://www.youtube.com/youtubei/v1/browse?key=<INNERTUBE_API_KEY>&prettyPrint=false`

Initial playlist body:

```json
{
  "context": {
    "client": {
      "clientName": "WEB",
      "clientVersion": "<from ytcfg; use fresh value>",
      "hl": "en",
      "gl": "US"
    }
  },
  "browseId": "VL<playlistId>"
}
```

`browseId` must start with `VL` (Vidi's `playlist_videos` already does this).
Response navigation (verified from yt-dlp and local probe):

- Playlist title/metadata:
  - `header.pageHeaderRenderer` (new layout),
  - `metadata.playlistMetadataRenderer.title` / `.description`,
  - or legacy `header.playlistHeaderRenderer` /
    `sidebar.playlistSidebarRenderer.items[].playlistSidebarPrimaryInfoRenderer`.
- Entries:
  - Legacy: `contents.twoColumnBrowseResultsRenderer.tabs[].tabRenderer.content.sectionListRenderer.contents[].itemSectionRenderer.contents[].playlistVideoRenderer` (also `playlistVideoListRenderer.contents[]`).
    Fields: `videoId`, `title`, `lengthText`, `index`, `setVideoId`,
    `navigationEndpoint.watchEndpoint`, `thumbnail`, `shortBylineText`,
    `isPlayable`.
  - Newer: the same paths contain `lockupViewModel`:
    - `contentId` = video id
    - `contentType` = `LOCKUP_CONTENT_TYPE_VIDEO` (or `..._SHORTS`, and for
      playlists tab `..._PLAYLIST` / `..._PODCAST` / `..._SHOW` /
      `..._COURSE`)
    - `metadata.lockupMetadataViewModel.title.content`
    - duration badge at
      `contentImage.thumbnailViewModel.overlays[].thumbnailBottomOverlayViewModel.badges[].thumbnailBadgeViewModel.text`
    - channel at
      `metadata.lockupMetadataViewModel.metadata.contentMetadataViewModel.metadataRows[].metadataParts[].text.commandRuns[0].onTap.innertubeCommand.browseEndpoint`
    - thumbnail at `contentImage.thumbnailViewModel.image.sources`.
- Continuation token:
  - `continuationItemRenderer.continuationEndpoint.continuationCommand.token`
  - or newer
    `continuationItemViewModel.continuationCommand.innertubeCommand.continuationCommand.token`.
- Continuation request:

```json
{
  "context": { "client": { ... } },
  "continuation": "<token>"
}
```

  with the same `browse` endpoint and same headers/auth as the initial
  request. Expected response content:
  - `onResponseReceivedActions[].appendContinuationItemsAction.continuationItems[]`
  - `onResponseReceivedEndpoints[].appendContinuationItemsAction.continuationItems[]`
  - or `continuationContents.playlistVideoListContinuation.contents[]` /
    `continuationContents.gridContinuation.items[]`.
  yt-dlp also reads continuations from `continuationItemRenderer` /
  `continuationItemViewModel` inside the returned items and handles dedupe by
  continuation token. It also refreshes playlists with unavailable videos by
  requesting `browse` with `browseId: "VL<id>"` and `params: "wgYCCAA="`
  (optional enhancement).

#### Inline playlist / watch-next (mixes and watch playlists)

`POST https://www.youtube.com/youtubei/v1/next?key=<key>&prettyPrint=false`

- Initial watch response: `twoColumnWatchNextResults.playlist.playlist`
  contains:
  - `playlistId`, `title`, `contents[].playlistPanelVideoRenderer`
    (`videoId`, `title`, `lengthText`, `navigationEndpoint.watchEndpoint`
    `{ videoId, playlistId, index, params }`), and
    `playlistPanelVideoRenderer` continues with `nextEndpoint` / watch
    fields.
- To page an inline playlist, yt-dlp sends `next` with:

```json
{
  "context": { "client": { ... } },
  "playlistId": "<playlistId>",
  "videoId": "<last or next videoId>",
  "index": "<index>",
  "params": "<watchEndpoint.params or 'OAE%3D'>"
}
```

  and reads
  `contents.twoColumnWatchNextResults.playlist.playlist.contents[].playlistPanelVideoRenderer`.

#### Channel tabs

`browse` with `browseId: "<UC...>"` and `params`:

- Videos: `EgZ2aWRlb3PyBgQKAjoA`
- Shorts: `EgZzaG9ydHPyBgUKA5oBAA==`
- Streams: `EgdzdHJlYW1z8gYECgJ6AA==`
- Playlists: `EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA`
  (Grayjay source; same params in base64 form, Grayjay uses URL-encoded
  `%3D%3D` in its constant map).
- Channel root with no params returns
  `metadata.channelMetadataRenderer.{title, avatar.thumbnails}` and tabs
  whose `tabRenderer.endpoint.browseEndpoint.params` can be discovered when
  the static params are stale (Grayjay `browseChannelTab` fallback behavior).
- URL resolution:
  `POST /youtubei/v1/navigation/resolve_url` with `{"url": "<channel url>"}`
  -> `endpoint.browseEndpoint.browseId` (`UC...`), with optional
  `canonicalBaseUrl`; Vidi caches this in `browse_ids.json`.
- Channel playlists tab returns `lockupViewModel` with
  `contentType: LOCKUP_CONTENT_TYPE_PLAYLIST` and `contentId` =
  playlist id. Vidi currently drops these because
  `video_from_lockup` only accepts video/shorts lockups.

#### Search

`POST /youtubei/v1/search` with `{"query": "...", "params": "<base64>"}`;
same `continuation` body for next pages. Response uses
`videoRenderer`/`lockupViewModel`/`channelRenderer` and continuation items;
Vidi's `decode_sp` only replaces `%253D`/`%3D` with `=`.

### 2.3 Proposals / uncertainty

**P0 — Fix continuation extraction and pagination.**

- Replace `find_continuation` with a recursive search for an object that
  actually contains `continuationCommand.token`, or support both
  `continuationCommand.token` and
  `continuationItemViewModel.continuationCommand.innertubeCommand.continuationCommand.token`.
- Fetch the WEB client version dynamically from homepage ytcfg
  (`INNERTUBE_CLIENT_VERSION`) instead of the stale constant; send
  `X-Goog-Visitor-Id` and cookies on `/browse` and `/search` too, and verify
  continuation responses contain `contents`/`onResponseReceivedActions`.
- Add a playlist paging API that returns entries + next token so "load more"
  and "Play All" don't stop at 5 pages. Keep limits conservative for list
  display, allow larger explicit enumeration for Play All/Download All.
- Parse playlist cards (`LOCKUP_CONTENT_TYPE_PLAYLIST` etc.) separately from
  video cards so channel Playlists tab works without yt-dlp; clicking a
  playlist fetches `browse` `VL<contentId>` or shows its entries.

**P0 — Direct Play All.**

- Enumerate playlist entries (reuse `fetch_playlist` but with a dedicated
  `PlaylistEntry { video_id, title, channel, duration }` parser; do not force
  full metadata).
- Add a Rust-managed playback sequence (same machinery recommended for
  queue) that:
  1. resolves streams for the first item (and prefetches next 1-2),
  2. starts mpv with direct proxy URLs,
  3. on exit advances to next item; on `n`/`p` advances/rewinds,
  4. falls back to yt-dlp per item if direct resolution or playback fails,
  5. preserves SponsorBlock, resume progress, and per-item recent/watched.
- Keep yt-dlp fallback for unsupported playlist types (mixes, private/
  unavailable entries) and for user-configurable `YTDLP_CLIENT` behavior.
- Alternative (lower code change, higher risk): keep mpv playlist mode but
  generate a local M3U/EDL with pre-resolved proxy URLs. This is awkward
  because `--audio-file` is a per-mpv-invocation option and stream URLs
  expire; a Rust loop is simpler and gives right `n`/`p`/fallback semantics.
- Mix playlists: detect `list=RD...` / known unviewable prefixes and use
  `next` with `playlistId`/`videoId`/`index`/`params` instead of `browse VL`;
  fall back to yt-dlp if `next` cannot provide a stable list.

**Rate limiting / batching proposal:** resolving a playlist requires one
`player` POST per video (plus retry on failure). Use a small concurrency
bound (2-3 workers) for stream resolution, avoid resolving more than a few
items ahead, reuse `PlayerSession`, and add a tiny backoff on HTTP 429/5xx.
The API key/visitor session is shared; do not create a homepage session per
video. No official InnerTube quota headers were observed; treat this as
politeness/risk control, not a guaranteed limit.

---

## 3. Queue support

### 3.1 Verified current behavior

- `app.queue: Vec<Video>` holds full `Video` structs (id, url, title,
  channel, etc.).
- Adding/removing via `Tab` in lists and `"Add to Queue"` action.
- Play Queue builds `mpv_queue_args` with all `video.url` strings and one
  global `--ytdl-format` + YouTube client raw-option; mpv/yt-dlp resolves
  each entry when it reaches it.
- No per-item progress tracking (`progress::track` not called for queue),
  no direct resolution, no per-item yt-dlp fallback/error handling; if one
  entry fails, mpv behavior/exit is the only handling. `n`/`p` are sent to
  mpv as `playlist-next`/`playlist-prev` and work because mpv owns the
  playlist.
- After mpv exits, all queue entries are marked recent/watched, even if
  playback stopped early or failed.

### 3.2 Proposal — Rust-managed queue playback loop

**Recommended architecture (medium effort, high impact):**

1. Introduce a queue player abstraction in `events/actions.rs` (or new
   `playback_queue.rs`):
   - Input: ordered `Vec<Video>`, start index, quality, config snapshot.
   - Resolve current item via direct resolver (cached), start its
     `StreamProxy`, launch mpv through a modified `launch_player_status_watched`.
   - Prefetch next 1-2 items' `DirectStream` in the background with bounded
     concurrency; do not start proxies for all items up front.
   - On normal exit, advance; on `PlaybackCommand::Next/Prev` (change
     `playback_command` / `run_now_playing` to return an outcome rather than
     only `ExitStatus`), advance/rewind; on failure try yt-dlp for that item
     (bounded attempts like `watch_video`) then either skip to next (status
     error) or stop.
2. Insert SponsorBlock segments per item (fetch concurrently, apply IPC skip
   or chapters — see section 6).
3. Progress tracking: call `progress::track(socket, item.id)` for each
   started item, and use `resume_position(item.id)` per item. Do not mark
   all items watched; only mark an item watched/recent after it completes or
   reaches the progress threshold (`progress::update_entry` already removes
   completed entries at 90%).
4. For mixed-platform queues (YouTube + Peertube/Twitch VOD URLs), route each
   entry: YouTube IDs -> direct/yt-dlp; non-YouTube -> existing yt-dlp path
   or streamlink/VOD path. `mpv_queue_args` currently only special-cases
   YouTube client args globally; the loop should branch per item.
5. Keep a compatibility path: if user config explicitly forces queue via
   mpv playlist (or live items are present), preserve current behavior as
   fallback.

**Stream URL cache / expiry:**

- `DirectStream` is obtained from `streamingData` signed URLs. Live VOD
  probe returned `streamingData.expiresInSeconds: 21540` (~6 h), and the
  adaptive formats carry `contentLength`/`bitrate`/`mimeType`/`height`.
- Proposal: in-memory (and optionally disk) cache keyed by
  `(video_id, quality_normalized, client_profile)`, storing `DirectStream`
  plus `expires_at = min(now + expiresInSeconds - safety_margin, now + max_ttl)`.
  Suggested max TTL 10-30 min for playback prefetch; never cache past
  `expiresInSeconds`. Clear entry on proxy 403/404 and re-resolve once.
- Do not cache live manifests with long TTL; resolve just in time.
- Cache `DirectStream` (video/audio URLs + content type/length/UA), not an
  open `StreamProxy`; proxy binds ephemeral port per item and must be dropped
  when switching.
- Current `SESSION_CACHE` is a single 300 s session; keep sharing it across
  queue items to avoid repeated homepage fetches, and protect it with a
  mutex/async lock only around the fetch, not across player calls.

**Failure handling:**

- Define direct failure classes:
  - resolver failure (HTTP/JSON/playability/missing formats),
  - proxy/source refusal (403/404/connection/range failure),
  - mpv playback failure (log scan).
- For each item: direct retry once with fresh stream/session, then yt-dlp
  fallback (primary twice, `web` once as today), then skip/stop with a
  visible error. Permanent playability reasons (`LOGIN_REQUIRED` bot check,
    `UNPLAYABLE`, `ERROR`, members/geo/permanent messages) should not be
    retried 6 times; stop direct retries and let yt-dlp attempt once or
    surface the reason.
- For `n`/`p`: intercept in `playback_command`/`run_now_playing` and return
  `Next`/`Prev` control to the queue loop instead of sending `playlist-next`
  to mpv (since mpv has only one item loaded). Alternatively, if staying
  with mpv's playlist, guarantee every entry is a single playable file and
  use a local proxy playlist; direct URLs need separate video+audio streams,
  so Rust loop is safer.

---

## 4. Downloads

### 4.1 Verified current behavior

- `player::ytdlp_download_args(url, download_dir, clients)`:
  ```
  yt-dlp <url> --output <download_dir>/videos/individual/%(channel)s/%(title)s.%(ext)s
    [--extractor-args youtube:player_client=<clients>]
  ```
  No explicit format selector, so yt-dlp default format selection/muxing
  (ffmpeg) applies. `download_dir` defaults `~/Videos/vidi`.
- `player::ytdlp_download_audio_args`:
  ```
  yt-dlp <url> -x -f bestaudio --audio-format mp3
    --output <download_dir>/audio/individual/%(channel)s/%(title)s.%(ext)s
    [--extractor-args youtube:player_client=<clients>]
  ```
- SponsorBlock for downloads: `--sponsorblock-remove <categories>` appended
  by `ytdlp_sponsorblock_args` (YouTube only); applies to both video and
  audio downloads and Download All.
- `video_action_execute` spawns `run_background` per download and emits
  `DownloadStarted`/`StatusMessage`/`Error` events; no byte/percent progress,
  no cancellation UI, no quality selector for downloads.
- Download All uses `video.playlist_url` if present else `video.url`; for
  Innertube channel-tab entries `playlist_url` is often `None`, so it may
  download only the selected video.
- ffmpeg is available on this machine (`/usr/bin/ffmpeg`, n9.1) and mpv is
  v0.42.

### 4.2 Direct-stream format facts

From the live VOD probe (`dQw4w9WgXcQ`, VISIONOS profile):

- `streamingData` keys: `adaptiveFormats`, `aspectRatio`,
  `expiresInSeconds` (`21540`), `hlsManifestUrl`,
  `serverAbrStreamingUrl`; `formats` was empty.
- `adaptiveFormats` had 27 entries: video-only (`mimeType: video/webm` and
  likely `video/mp4`) and audio-only (`audio/mp4`, `audio/webm` depending on
  video/client).
- Each entry had `itag`, `mimeType` (with codecs), `bitrate`,
  `averageBitrate`, `width`, `height`, `fps`, `quality`, `qualityLabel`,
  `contentLength` (string), `approxDurationMs`, `indexRange`, `initRange`,
  `url`, `lastModified`.
- Audio entry sample: `itag: 139`,
  `mimeType: audio/mp4; codecs="mp4a.40.5"`, `bitrate: 50152`,
  `contentLength: "1300631"`; audio tracks list had 5 entries.
- `streamingData.formats` muxed streams may be absent for this client; direct
  downloads must handle separate video+audio.
- Direct URLs are signed Googlevideo URLs and require the matching client
  User-Agent; current `StreamProxy` already uses `DirectStream.user_agent`.
- `serverAbrStreamingUrl` / `hlsManifestUrl` are present on VOD too; Vidi
  ignores them for VOD because adaptive formats are available.

### 4.3 Proposals

**P0/P1 — Direct download pipeline (medium effort, high impact):**

1. Add a module (e.g. `src/download.rs`) that, for a YouTube `Video`:
   - calls `resolve_direct_stream(video_id, download_quality)` (currently
     uses height cap; add explicit download quality config/UI),
   - downloads video and/or audio URLs with reqwest or delegates to ffmpeg;
   - prefers `ffmpeg -user_agent "<ua>" -i <video_url> -user_agent "<ua>"
     -i <audio_url> -map 0:v:0 -map 1:a:0 -c copy <title>.<ext>` for
     muxing. Choose container safely: `mkv` copies any codecs (VP9/AV1/Opus
     or H264/AAC); `mp4` only when codecs are compatible. Add
     `-c copy` so no re-encode; for audio-only download `-vn -c:a copy` and
     optionally transcode to mp3 with `-c:a libmp3lame -q:a 2` to match
     current `--audio-format mp3` behavior.
   - For HTTP headers, either pass proxy URLs (`StreamProxy` only exposes
     finite ranges; add a `StreamProxy` mode for download or use ffmpeg
     `-user_agent` + `-headers "Referer: https://www.youtube.com/"`). Direct
     Googlevideo requests commonly work with UA alone; test Referer if 403s.
   - Reuse `DirectStream` video/audio content types/lengths to report
     progress; verify upstream status and retry once by re-resolving on
     expired/403 URLs.
2. Filename/layout parity: mirror existing directories
   `<download_dir>/videos/individual/<channel>/<title>.<ext>` and
   `<download_dir>/audio/individual/<channel>/<title>.<ext>`. The player
   response `videoDetails` provides `title`, `author`, `channelId`,
   `lengthSeconds`, `thumbnail.thumbnails`, `shortDescription`; sanitize path
   separators and platform-illegal chars, and avoid empty/duplicate names.
   (Current yt-dlp template uses `%(channel)s` and `%(title)s`; title/author
   should come from the same player response to avoid an extra API call, or
   from `Video` metadata already in the list.)
3. Audio-only: choose highest-bitrate/default audio from adaptive formats
   (respect `audioIsDefault`; optionally prefer m4a/AAC for compatibility or
   opus/webm for quality). Save as `.m4a`/`.webm` or transcode to `.mp3` with
   ffmpeg. SponsorBlock removal must happen before final mux/transcode if
   configured.
4. Quality selection for downloads: add a `Download (Select Quality)` action
   reusing `quality_options`, or a `DOWNLOAD_QUALITY` config key (and
   `DOWNLOAD_AUDIO_FORMAT`/bitrate if desired). Current `resolve_direct_stream`
   accepts `best` or leading-number height strings; document that arbitrary
   yt-dlp selectors are not supported by direct path.
5. Batch / Download All: enumerate playlist via browse/next (section 2),
   then run downloads with bounded concurrency (e.g. 2-3 at a time), emit
   per-item status events, skip failed entries with summary, and fall back to
   yt-dlp per item when direct resolution/formats fail. Keep `Download
   All` playlist metadata for filename channel/title.
6. SponsorBlock downloads:
   - Current yt-dlp option `--sponsorblock-remove` cuts segments with
     yt-dlp/ffmpeg postprocessing. For direct downloads, fetch segments
     (section 6), then either:
     - **Phase 1 (low effort):** if `SPONSORBLOCK` is non-empty, use the
       existing yt-dlp download path for that download, preserving current
       behavior; direct download only when SponsorBlock is disabled.
     - **Phase 2 (medium effort):** remove segments with ffmpeg. For each
       skip segment, either use ffmpeg filter complex (`select`/`aselect`
       with `between(t,start,end)` exclusion and PTS reset) for video+audio,
       or split/cut with `-ss/-to` and concat demuxer for keyframe-aligned
       cuts; verify A/V sync and container. Exclude non-skippable categories
       (`poi_highlight`, `chapter`) from removal. This is more complex than
       playback chapters; keep yt-dlp fallback until tested.
   - Do not attempt SponsorBlock for live streams; handle duration mismatch
     as yt-dlp does (ignore whole-video `(0,0)`, clamp end, filter
     `videoDuration` mismatch).
7. Error UX: direct download errors should include HTTP status/playability
   reason and fall back to yt-dlp; avoid silent partial files (write to
   `.part` then rename).

---

## 5. Live streams

### 5.1 Verified current behavior

- YouTube live entries from `live_now()` (browse `browseId:
  "UC4R8DWoMoI7CAwX8_LjQHig"`) and `channel_live()` (channel Streams tab)
  become normal `Video` structs with url `watch?v=<id>`; selecting Watch goes
  through `watch_video` direct attempt first.
- `parse_direct_stream` requires both a video and an adaptive audio format
  with direct `url`; it has no live detection and no manifest support.
- Current direct client profiles are `VISIONOS` and `IOS_PRODUCER`; in a
  live probe on a currently-live video ID (`koP-9lxF7LM` at probe time),
  both profiles returned `playabilityStatus.status: "LOGIN_REQUIRED"` with
  reason `"Sign in to confirm you’re not a bot"` and no `streamingData`.
  Therefore this probe cannot prove whether live formats would otherwise be
  available with these profiles; it proves live can fail into yt-dlp fallback
  and that current retry loop would repeat the bot-check request.
- A VOD probe returned `hlsManifestUrl` (`manifest.googlevideo.com`),
  `dashManifestUrl` absent for that VOD, and `serverAbrStreamingUrl` present,
  alongside adaptive formats.
- Twitch/Kick paths:
  - Twitch live `watch_live_stream`: if `twitch::fetch_current_vod` finds
    archive, uses `mpv_watch_args` on `https://www.twitch.tv/videos/<id>`
    (yt-dlp path, progress key `twitchvod_<id>`); otherwise
    `streamlink_args(url, quality, player)` (streamlink -> mpv, no IPC
    controls; `PLAYBACK_ANIMATION` shows non-IPC footer).
  - Kick live: always `streamlink_args`.
  - Kick VOD `watch_kick_vod`: `player::resolve_stream_url` runs
    `yt-dlp --no-warnings --no-playlist -f <selector> -g <url>` then passes
    the resolved URL to `mpv_watch_args` (still uses mpv ytdl-format args
    but URL is direct).
  - No YouTube live chat integration exists (chat is Twitch-only).

### 5.2 InnerTube live fields (verified from local references)

From yt-dlp `_video.py` and Grayjay `YoutubeScript.js`:

- Live state:
  - `videoDetails.isLive` (boolean) and `videoDetails.isLiveContent`
  - `microformat.playerMicroformatRenderer.liveBroadcastDetails.isLiveNow`
  - `playabilityStatus.status`: live may be `OK`, `LIVE_STREAM_OFFLINE`;
    `playabilityStatus.liveStreamability.liveStreamabilityRenderer.offlineSlate.liveStreamOfflineSlateRenderer.scheduledStartTime`
    for upcoming/offline.
- Streaming manifests and live formats:
  - `streamingData.hlsManifestUrl`
  - `streamingData.dashManifestUrl`
  - `streamingData.serverAbrStreamingUrl` (Grayjay ABR/UMP; requires custom
    DASH/segment generation, not just a URL).
  - live adaptive formats have `targetDurationSec`; yt-dlp skips normal HTTPS
    adaptive formats with `targetDurationSec` unless `--live-from-start` or
    post-live processing is active (`skip_bad_formats` path).
  - Grayjay's live fallback tries, in order when `videoDetails.isLive` is
    true: primary `hlsManifestUrl`/`dashManifestUrl`, then alternate clients
    (Android VR, TV Samsung, VisionOS, iOS Producer, iOS) looking for
    `streamingData.hlsManifestUrl`; for unauthenticated live yt-dlp appends
    `android` (authenticated `mweb`) to try to get muxed m3u8 formats.
  - Grayjay handles `streamingData.serverAbrStreamingUrl` via UMP/ABR
    descriptor generation, not a plain video/audio pair.
- yt-dlp uses `_extract_m3u8_formats_and_subtitles(..., live=...)` for
  `hlsManifestUrl` and `_extract_mpd_formats_and_subtitles` for
  `dashManifestUrl`; it also handles `n` challenge rewriting in manifest URLs
  and PO token query/path additions when required.
- Current Vidi `parse_direct_stream` does not parse manifests, `targetDurationSec`,
  `serverAbrStreamingUrl`, or live metadata.

### 5.3 Proposal

**P0/P1 — Explicit live detection and HLS path (medium effort, medium/high impact):**

- Add a playback descriptor enum instead of forcing everything through
  separate v/a URLs:
  ```rust
  enum PlayableStream {
      Separate { video: Source, audio: Option<Source> },
      Manifest { url: String, format: Hls | Dash, user_agent: String },
  }
  ```
  (or add `manifest_url: Option<String>` to `DirectStream`).
- Detect live/upcoming before requiring audio+video:
  - `videoDetails.isLive == true` or `liveBroadcastDetails.isLiveNow == true`
    -> live path;
  - `playabilityStatus.status == LIVE_STREAM_OFFLINE` -> return a clear
    "not live yet / scheduled" error (and avoid yt-dlp retries if
    `liveStreamability` scheduled time is in the future);
  - If `streamingData.hlsManifestUrl` exists and normal adaptive pair is
    missing (or live is true), use HLS manifest.
- For HLS/DASH manifest:
  - mpv/ffmpeg can open HLS directly (`mpv <hlsUrl>` with `--user-agent` /
    `--http-header-fields=Referer:https://www.youtube.com/`), bypassing
    `StreamProxy` (which expects finite `contentLength` and Range).
  - Validate whether `hlsManifestUrl` from current clients needs an `n`
    challenge solve or PO token in this environment; first try raw manifest
    URL, on 403/parse failure retry with alternate live client profile and
    then yt-dlp fallback. Do not claim full live parity until this is tested
    against a currently-live stream with a non-bot-blocked session.
- Keep live fallback to yt-dlp pinned clients when:
  - only `serverAbrStreamingUrl` is available (SABR/UMP not implemented),
  - bot check / login required / members-only,
  - manifest URL fails.
  Avoid retrying permanent `LOGIN_REQUIRED` 6 times; stop direct attempts
  after one clean failure and let yt-dlp handle policy.
- Queue/Play All: do not prefetch live items with finite-TTL cache; resolve
  just-in-time and skip SponsorBlock; progress tracking should show `LIVE`
  (now-playing already prints `LIVE` when `duration` is absent/zero).
- Twitch/Kick: leave streamlink paths as-is for live streams; if desired
  later, add `streamlink --player-args`/IPC integration, but do not conflate
  with YouTube direct playback. Kick VOD currently uses `yt-dlp -g`; that is
  already direct-ish and remains separate.

---

## 6. SponsorBlock for direct playback

### 6.1 Verified current behavior

- `YoutubeConfig.sponsorblock: String` loaded from `SPONSORBLOCK` in
  `vidi.conf`; empty disables; any non-empty string is passed verbatim.
- Playback via yt-dlp mpv paths (`attempt_watch`, Play All, queue):
  `--ytdl-raw-options-append=sponsorblock-mark=<categories>`.
  This asks yt-dlp to add SponsorBlock segments as mpv chapters; mpv does
  **not** automatically skip those chapters by default (README says "mark
  segments as mpv chapters"). User seeking/next chapter is manual.
- Downloads via yt-dlp: `--sponsorblock-remove=<categories>` cuts segments
  from downloaded video/audio (yt-dlp postprocessor; non-skippable categories
  excluded by yt-dlp).
- Direct path `attempt_watch_direct` has no SponsorBlock code and no yt-dlp
  hook, so **configured SponsorBlock is silently ignored** for normal direct
  playback.
- Queue appends SponsorBlock args once for the first YouTube URL; Play All
  passes playlist URL to yt-dlp.

### 6.2 Verified SponsorBlock API details

From yt-dlp `postprocessor/sponsorblock.py` (default API base
`https://sponsor.ajay.app`) and Grayjay plugin:

- Categories (`SponsorBlockPP.CATEGORIES`):
  - skippable: `sponsor`, `intro`, `outro`, `selfpromo`, `preview`,
    `filler`, `interaction`, `music_offtopic`, `hook`
  - non-skippable: `poi_highlight` (POI, treated as 1 s chapter for marking),
    `chapter`
- yt-dlp request format:
  ```
  GET https://sponsor.ajay.app/api/skipSegments/<sha256(video_id)[:4]>
      ?service=YouTube
      &categories=<JSON array of category strings>
      &actionTypes=<JSON array: ["skip","poi","chapter"]>
  ```
  - `video_id` hashed as ASCII SHA-256 hex; first 4 hex chars used.
  - `service` is `"YouTube"` (exact string from `EXTRACTORS` map).
  - `categories` and `actionTypes` are JSON-encoded query values.
  - Response is an array of video entries; find entry where
    `videoID == video_id`, then use `segments` array.
  - Segment fields used by yt-dlp: `segment: [start, end]` (seconds),
    `category`, `actionType`, `description` (for `chapter` title),
    `videoDuration`. Grayjay also checks `votes >= 1` (optional quality
    filter) and uses only `actionType == "skip"`; yt-dlp filters and
    duration-validates:
    - drop `(0, 0)` segments (whole-video special case),
    - if start <= 1 s, treat start as 0,
    - POI category end += 1 s,
    - if duration known and within 1 s of end, clamp end to duration,
    - ignore segments whose `videoDuration` differs by >= 1 s unless
      difference < 5 s and < 5% of segment length,
    - `chapter` title = `description`; other title = category display name.
- Grayjay uses alternate endpoint:
  `GET https://sponsor.ajay.app/api/skipSegments?videoID=<id>&categories=["sponsor",...]`
  and reads `category`, `actionType`, `segment`, `votes`. This endpoint
  exists but hash-prefix form is what yt-dlp uses and is better for caching.
- Live HTTP probe: hash-prefix request for `dQw4w9WgXcQ` returned HTTP 200
  with 139 prefix entries (no matching video); confirms endpoint shape/status
  but that video had no segments. Do not assume segments are always present.
- Caching proposal: cache per-video segments in
  `~/.cache/vidi/sponsorblock/<video_id>.json` (or single JSON map) with TTL
  e.g. 24 h, bounded entries; cache empty results too (short TTL) to avoid
  repeated requests during queued playback. Treat network/404 errors as
  "no segments", never block or fail playback. Fetch with a short timeout
  (e.g. 3-5 s) concurrently with `resolve_direct_stream`/proxy startup.
- `poi_highlight` and `chapter` must not be removed/skipped as ranges; they
  are chapter markers only. For `actionType == "poi"`/`chapter`, mark only;
  skip only `actionType == "skip"`. Current config lets user pass arbitrary
  strings; normalize/validate comma-separated categories (trim, lowercase,
  reject unknown/empty unless `all`? yt-dlp supports `all`/`-category`;
  decide whether to match that syntax).

### 6.3 Proposal — applying segments to direct playback

Two complementary mechanisms (mpv v0.42 verified via `--list-options`):

1. **Chapters (matches current yt-dlp mpv behavior):**
   - Write an ffmetadata chapters file, e.g.:
     ```
     ;FFMETADATA1
     [CHAPTER]
     TIMEBASE=1/1000
     START=123000
     END=456000
     title=Sponsor
     ```
     and pass `--chapters-file=<path>` to mpv (mpv supports
     `--chapters-file`; temp file cleaned after playback). This shows
     chapters in mpv and preserves the "mark segments as chapters" semantic.
   - For direct playback, generate this from fetched segments after applying
     the same duration filtering; include all configured mark categories.
2. **Auto-skip (optional, config e.g. `SPONSORBLOCK_MODE=skip` or always if
   user expects skip):**
   - Vidi already owns mpv IPC and polls `time-pos` every ~400 ms in
     `progress::spawn_ipc_session`; `run_now_playing` receives `PlaybackState`
     snapshots on every tick.
   - Pass the computed skip segments (start/end) to `run_now_playing`/playback
     session. When `position` enters an unskipped `(start, end)` segment,
     send `{"command":["seek", end, "absolute"]}` via the existing IPC
     command channel, mark it skipped to avoid loops, and reset when user
     seeks backwards outside (or keep skip-once state per playback). Ensure
     `--start` resume position and SponsorBlock seek do not conflict; perform
     skip only after `duration`/position are valid, ignore segments near
     `(0,0)`, and do not skip when paused unless desired.
   - Alternative: ship/install a tiny mpv Lua script that reads segments from
     `--script-opts` and observes `time-pos`; however Vidi's Rust loop already
     has IPC and avoids adding external script files/dependencies. A script
     is still a fallback if auto-skip must work when `PLAYBACK_ANIMATION=false`
     (in that mode Vidi hands mpv the terminal and currently does not poll
     IPC state for display; verify whether `spawn_ipc_session` is still
     active — `launch_player_status_watched` only starts IPC when `socket`
     from `ensure_mpv_ipc_arg` and `run_now_playing` path; non-animated path
     uses `launch_external_status_watched` and does not run IPC loop). For
     non-animated mode, chapters still work via file, auto-skip would need
     the Lua script.
   - Config/UX: preserve `SPONSORBLOCK` semantics; add optional
     `SPONSORBLOCK_MODE` (`mark` default to preserve current behavior,
     `skip` for auto-skip) only if desired. At minimum, direct path should
     mark chapters whenever configured.
3. Direct download applies the same segment fetch/filter, with removal or
   fallback to yt-dlp as described in section 4.

---

## 7. Other parity gaps

### 7.1 Subtitles

**Verified:** Vidi has no subtitle handling code or config keys; neither
`mpv_watch_args` nor `mpv_direct_watch_args` passes `--sub-file` or subtitle
options. yt-dlp/mpv fallback may load subtitles only if mpv/yt-dlp defaults
do so; direct playback definitely gets none.

**Verified player response fields:** VOD probe had
`captions.playerCaptionsTracklistRenderer.captionTracks` with 6 tracks; each
track had:

- `baseUrl` (signed `https://www.youtube.com/api/timedtext?...` URL with
  `expire`, `signature`, `key=yt8`, etc.)
- `languageCode` (e.g. `"en"`)
- `kind` (e.g. `"asr"` for auto captions; manual captions may omit)
- `name.runs[].text` (and `trackName`)
- `vssId`
- `isTranslatable`
- list also has `audioTracks` and translation languages in some responses.
yt-dlp notes some clients (including `visionos` in its warning text) can
require a PO token for subtitles even when formats work; treat subtitle
failure as non-fatal.

**Proposal:**

- Add `SUBTITLES` config (off / auto / language list) and fetch selected
  caption tracks (prefer manual over `kind=asr`), converting timedtext to
  WebVTT/SRT (request `&fmt=vtt` or parse json3/srt) and pass
  `--sub-file=<temp path>` to mpv; clean temp files after playback. Or pass
  the signed `baseUrl` with `&fmt=vtt` directly as `--sub-file` if mpv can
  fetch it (test); direct Rust fetch gives control over UA/cookies and
  caching. Cache short-lived VTT/SRT with URL expiry awareness.
- Also pass `--sub-auto=no`/`--sub-auto=fuzzy` semantics explicitly if
  desired; current behavior is mpv defaults.

### 7.2 Settings / quality selection UI

**Verified:** `quality_options()` is used only by
`Watch (Select Quality)`; downloads have no quality selector; no settings
screen exists; all configuration is `~/.config/vidi/vidi.conf`. Direct
resolver quality supports leading-number height caps and `best` only;
Play All/queue uses `app.config.youtube.video_quality` globally.

**Proposal:** add a reusable quality/options screen for downloads and queue,
and optionally config keys (`DOWNLOAD_QUALITY`, `SPONSORBLOCK_MODE`,
`SUBTITLES`, `AUDIO_LANGUAGE`). Keep `quality_options` numeric strings and
map `best` -> no cap. Avoid claiming yt-dlp selector syntax works on direct
paths.

### 7.3 Multi-audio tracks

**Verified:**

- `parse_direct_stream` picks a single audio format with
  `(audioIsDefault, bitrate)` from `adaptiveFormats[].audioTrack.audioIsDefault`.
- It discards `audioTrack.id`, `audioTrack.displayName`,
  `audioTrack.audioIsDefault` metadata and any language/name info; no UI
  exists to choose an audio track (neither direct nor yt-dlp paths expose
  one).
- VOD probe had no `audioTrack` field on its audio adaptive formats (single
  audio track); yt-dlp reads `audioTrack` fields including `id` (language
  code before `.`), `displayName`, `audioIsDefault`, and does language
  preference sorting. `captions.playerCaptionsTracklistRenderer.audioTracks`
  can list tracks even when format audioTrack is absent.
- `mpv_direct_watch_args` uses one `--audio-file=<url>`; mpv 0.42 has
  `--audio-files` list/append options (CLI/config), but Vidi only supplies
  one external audio URL.

**Proposal:** extend `DirectStream` to carry `audio_tracks: Vec<AudioTrack>`
with `id`, `display_name`, `language`, `is_default`, `url`, `content_type`,
`length`, `bitrate`; choose default unless user picks another (config or
selection screen). Proxy can serve `/audio` for selected track or multiple
routes `/audio/<n>`; pass selected audio only to mpv (avoid multiple
external audio files unless intentionally testing mpv behavior). For DASH/
manifest streams, track selection can later be delegated to mpv/ffmpeg
manifest demuxer; mark as uncertain until tested. Also expose audio track
labels in `QualitySelectScreen` or a new `AudioTrackSelectScreen`.

### 7.4 Error UX and retry policy

**Verified issues:**

- `resolve_direct_stream` loops up to 3 sessions × 2 profiles, including
  permanent `LOGIN_REQUIRED` bot-check responses; this conflicts with the
  README's "do not retry bot check / hammer" guidance for yt-dlp. One live
  probe returned `LOGIN_REQUIRED` for both profiles.
- `watch_video` silently tries direct then yt-dlp; generic
  `while_buffering` screen shows `Buffering…` with no direct/fallback
  status. If direct resolution fails and yt-dlp succeeds, no user-visible
  notice (acceptable), but debugging is hard.
- If direct playback starts and fails twice (`direct_used == true`), no
  yt-dlp fallback occurs even if failure is retryable (e.g. media CDN 403
  after retries). `attempt_watch_direct` returning `Err` only covers
  proxy/start failure, not mpv non-zero exit.
- Direct resolver errors are discarded if yt-dlp eventually fails too
  (`last_failure` overwritten by yt-dlp log); `playback_error_summary` only
  parses mpv log lines. E.g. direct "YouTube returned LOGIN_REQUIRED: ..."
  never appears in final error if mpv fallback produces a generic failure.
- `failure_is_permanent`/`should_retry_playback` match yt-dlp/mpv log text;
  add direct-specific classification for `playabilityStatus.status`/
  `reason`, HTTP errors, and `signatureCipher`/SABR-only "no playable
  format" conditions.
- When `PLAYBACK_ANIMATION=false`, playback uses
  `launch_external_status_watched` (no now-playing loop/IPC key handling);
  SponsorBlock auto-skip via Rust IPC would need a different path or Lua
  script. Chapters via `--chapters-file` still work.

**Proposal:**

- Add typed `DirectResolveError` / `PlaybackAttemptError`; classify:
  - permanent: `LOGIN_REQUIRED` bot check, `UNPLAYABLE`, `ERROR`,
    `AGE_CHECK_REQUIRED`, geo/membership/private/unavailable, upcoming
    livestream;
  - transient: HTTP 5xx/429/network, missing formats (may retry once with
    other profile/session);
  - proxy/media: 403/404/range failure (re-resolve once; if still fails,
    fall back yt-dlp).
- Reduce direct retry to 1 session refresh × profiles only for transient
  errors; never retry bot check; preserve `while_buffering` but show
  "Resolving YouTube stream… / Trying fallback…" if desired.
- Allow yt-dlp fallback after failed direct playback (not only when
  `!direct_used`), bounded; when all fail, include direct error reason plus
  mpv log summary in the status bar.
- Track attempts per item in queue/Play All so a single failure skips or
  surfaces without aborting whole queue accidentally.

### 7.5 Stream proxy robustness (direct-specific)

**Verified:** `StreamProxy` only serves finite-length sources, prefetches
fixed chunks, retries 4× with 100 ms sleep, forwards only `User-Agent` and
`Range`. It has no ability to re-resolve expired/403 URLs or serve a manifest
playlist. When direct URLs expire during a long paused queue, resume will fail
unless URL refreshed/re-resolved.

**Proposal:** on upstream 403/404/410 or repeated chunk failure, signal the
parent to re-resolve the video's stream and restart/rebind proxy endpoints; or
pre-resolve just before playback. Add proper HTTP `HEAD`/range handling
already present; extend for byte-range suffix and optional `Referer` header;
consider proxy endpoint that streams manifests/segments for HLS if live
direct is implemented (or bypass proxy for signed HLS).

### 7.6 URL / algorithm gaps summary table

| Input | Current handling | Gap / proposal |
|---|---|---|
| bare 11-char ID, `youtu.be/ID`, `watch?v=`, `m.youtube.com/watch?v=` | accepted by `video_id_from_arg`; plays direct | `t=` start time ignored; maybe parse & pass `--start` |
| `music.youtube.com/watch?v=ID` | accepted via `*.youtube.com` host + `/watch`; direct resolver works for ID (probe used regular youtube.com, but ID-based player API is same; verify music-specific client not needed) | `music.youtube.com/playlist?list=`, `music.youtube.com/browse/...` not fully supported; likely need `WEB_REMIX` context for music browse/playlists |
| `/shorts/ID` | accepted by `video_id_from_arg`; direct player works as VOD | lists mark `is_short`; `SHOW_SHORTS=false` hides; no special vertical UI needed; verify Shorts that return no adaptive pair fallback |
| `/live/ID` | accepted as video ID; direct resolves like VOD/current live attempt; likely falls back to yt-dlp for active live | add live/manifest path (section 5); `/channel/UC.../live` not accepted by CLI |
| `/embed/ID`, `/v/ID`, `youtube-nocookie.com/embed/ID` | accepted | fine |
| `/clip/<clipId>` | **rejected** by `video_id_from_arg`; classify_url Unsupported | yt-dlp resolves clip by fetching page `currentVideoEndpoint.watchEndpoint.videoId` + `section_start`/`section_end` from `ytInitialData` (clip attribution renderer); implement clip resolver and pass `--start`/`--end`; metadata from base video |
| playlist URL `/playlist?list=...`, `watch?...&list=...`, `music.youtube.com/playlist?list=...` | `classify_url` -> `Playlist`; `playlist_videos` uses `VL<id>` browse; fallback yt-dlp | fix continuation/lockup parsing; mixes `RD...` use `next` inline playlist; CLI rejects playlist-only arg; Download All/Play All metadata |
| channel `/@handle`, `/channel/UC...`, `/c/...`, `/user/...` | `resolve_browse_id` uses `navigation/resolve_url` with cache; channel meta browse | channel `/playlists` tab unsupported fast path; `/live` and `/search` tabs not handled; add params/parsers |
| channel `/videos`, `/shorts`, `/streams` | `ChannelTab::from_url` + `fetch_playlist` fast path | pagination/continuation fix; lockup parser handles new layout partially; `Streams` entries are live/late; channel playlists tab missing |
| search URL `/results?query...&sp=...` | `classify_url` -> SearchResults; `search_videos` | `decode_sp` only `%253D`/`%3D`; pagination continuation nested path; CLI doesn't accept search URL |
| `youtube.com/clip/...`, `youtube.com/watch?v=...&list=...` deep link | CLI only video ID; list ignored | extend CLI to parse/queue playlist or clip |
| `is_youtube_url()` | `contains("youtube.com")`/`youtu.be` | naive host check; use proper URL host parse to avoid matching unrelated domains |

---

## 8. Ranked implementation proposals

Effort/impact are estimates for this codebase; ordering prioritizes
user-visible parity and low-risk wins.

| Rank | Proposal | Effort | Impact | Primary touchpoints |
|---|---|---|---|---|
| 1 | **Restore SponsorBlock on direct playback**: fetch SponsorBlock API concurrently, apply chapters (`--chapters-file`) and optionally auto-skip via IPC; cache segments; validate config categories | Low-Medium | High (configured feature currently silently missing) | new `sponsorblock.rs`, `innertube.rs`/`actions.rs` direct flow, `player.rs` mpv direct args, `progress.rs`/`run_now_playing` for skip, `config.rs` |
| 2 | **Fix direct failure policy/UX**: classify permanent `playabilityStatus` errors, stop 6× bot-check retries, fall back to yt-dlp after failed direct playback, surface direct error + mpv summary; add live/upcoming error message | Low | High | `innertube.rs::resolve_direct_stream`/`parse_direct_stream`, `events/actions.rs::watch_video` |
| 3 | **Rust-managed Play All + Queue playback**: queue entries, per-item direct resolve/fallback, stream cache with expiry, prefetch next 1-2, per-item progress/resume/recent, `n`/`p` control via IPC/player outcome, mix/platform routing | Medium | High | `events/actions.rs`, `events/list.rs`, `player.rs` (`playback_command`, `run_now_playing`), `progress.rs`, `innertube.rs` cache |
| 4 | **Fix playlist/channel pagination + parsers**: continuation nested token, fresh WEB client version, headers, lockup playlist cards, `/playlists` tab, mix `next` inline playlist | Low-Medium | High (unblocks lists, Play All, Download All) | `innertube.rs` (`find_continuation`, `paginate`, `playlist_videos`, `video_from_lockup`, `classify_url`, `ChannelTab`) |
| 5 | **Direct downloads with ffmpeg muxing**: video/audio direct, container selection, audio-only mp3/stream copy, filename parity, bounded batch, progress/errors, quality option; SponsorBlock phase 1 fallback to yt-dlp | Medium | High | new `download.rs`, `player.rs` download arg builders, `events/actions.rs`/`list.rs`, `config.rs`/UI |
| 6 | **Live YouTube support**: detect `isLive`/`liveBroadcastDetails`/`LIVE_STREAM_OFFLINE`; pass `hlsManifestUrl`/`dashManifestUrl` to mpv with headers bypassing finite-range proxy; alternate live profiles; fallback yt-dlp; no SponsorBlock/prefetch for live | Medium | Medium-High (live Now/Streams currently always yt-dlp/direct fail) | `innertube.rs::parse_direct_stream`/`DirectStream`, `stream_proxy.rs` or new playback descriptor, `player.rs`, `events/actions.rs` |
| 7 | **URL/deep-link gaps**: `/clip/` resolver + section start/end; CLI playlist/clip handling; music browse/playlist context; time `t=` start; proper host check | Low-Medium | Medium | `youtube.rs::video_id_from_arg`, `main.rs`, `innertube.rs::classify_url`/`resolve_*` |
| 8 | **Subtitles**: fetch selected captionTrack `baseUrl` (VTT/SRT), pass `--sub-file`, config/language UI, ASR/manual preference, failure non-fatal | Medium | Medium | `innertube.rs` player response parse, `player.rs` args, temp/cache handling, `config.rs` |
| 9 | **Multi-audio track selection**: retain audio track metadata/labels, selection UI/config, proxy/selected audio; preserve default heuristic | Medium | Medium | `innertube.rs::DirectStream`/`parse_direct_stream`, `stream_proxy.rs`, UI/actions |
| 10 | **Settings/quality UI for downloads & playback**: download quality/format, SponsorBlock mode, subtitles/audio options in TUI/config | Low-Medium | Low-Medium | `app.rs` screens, `ui/`, `config.rs`, `actions.rs` |
| 11 | **Proxy robustness**: re-resolve on upstream 403/expiry, optional Referer/cookie forwarding, manifest support if needed | Low-Medium | Medium (long pause/queue reliability) | `stream_proxy.rs`, `innertube.rs`, playback loop |
| 12 | **SABR/UMP (`serverAbrStreamingUrl`) fallback**: only if YouTube moves clients to SABR-only; complex DASH/UMP generation like Grayjay | High | Low now / future risk | new player/ABR module; currently fallback to yt-dlp is reasonable |

### Suggested minimal first PR sequence

1. Quick wins: continuation token fix + fresh WEB client version; SponsorBlock
   direct chapters/cache; direct error classification/fallback-after-failure.
2. Parity enabler: Rust-managed queue/Play All loop with `DirectStream` cache,
   per-item yt-dlp fallback and progress; use it for Play All and Queue.
3. Downloads: direct ffmpeg mux path with yt-dlp fallback and quality
   selection; keep SponsorBlock downloads on yt-dlp until ffmpeg segment
   cutting is tested.
4. Live: explicit live detection + HLS manifest path through mpv (no finite
   proxy), then evaluate whether alternate clients/PO token handling is
   needed for live streams.

---

## 9. Probe log (verified, no secrets reproduced)

Minimal live requests made during this research (raw JSON stored only in
`/tmp/opencode/parity/`):

1. `GET https://www.youtube.com/` with Chrome UA, `Accept-Language: en-US`,
   `Cookie: PREF=hl=en&gl=US` — extracted public ytcfg fields (API key,
   visitor data, STS, set-cookie names) without printing secret values.
2. `POST /youtubei/v1/browse` with `browseId: VLPLzH6n4zXuckpfMu_4Ff8E7Z1behQks5ba`
   — returned `header.pageHeaderRenderer`, `metadata.playlistMetadataRenderer`,
   11 `lockupViewModel` entries with `contentType: LOCKUP_CONTENT_TYPE_VIDEO`,
   and a nested continuation token under `continuationItemViewModel`.
3. `POST /youtubei/v1/browse` with the extracted continuation token and Vidi's
   old WEB client version — HTTP 200 but only `responseContext` +
   `trackingParams`, no content (flagged as risk; retest with fresh client
   version/visitor headers).
4. `POST /youtubei/v1/browse` with `browseId: UC4R8DWoMoI7CAwX8_LjQHig` (live
   destination) — returned 71 `videoRenderer` entries; extracted a live ID.
5. `POST /youtubei/v1/player` with VISIONOS and IOS_PRODUCER profiles for the
   live ID — both returned `playabilityStatus.status: LOGIN_REQUIRED`,
   reason "Sign in to confirm you're not a bot", no streaming data.
6. `POST /youtubei/v1/player` with VISIONOS for `dQw4w9WgXcQ` — returned
   `playabilityStatus.status: OK`; `streamingData` keys
   `adaptiveFormats`, `aspectRatio`, `expiresInSeconds: 21540`,
   `hlsManifestUrl`, `serverAbrStreamingUrl`; `formats: []`;
   `adaptiveFormats: 27` with video-only and audio-only entries;
   `captions.playerCaptionsTracklistRenderer.captionTracks: 6` with signed
   `baseUrl`, `languageCode`, `kind`, `name`, `vssId`, `isTranslatable`.
7. `GET https://sponsor.ajay.app/api/skipSegments/<hash4>?service=YouTube&categories=...&actionTypes=...`
   for `dQw4w9WgXcQ` — HTTP 200 array (139 prefix entries), no entry for that
   video; API shape confirmed.

All endpoint/field names from yt-dlp and Grayjay above are from the local
copies inspected:
- `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/{_video,_tab,_base,_clip}.py`
- `/usr/lib/python3.14/site-packages/yt_dlp/postprocessor/sponsorblock.py`
- `/tmp/opencode/grayjay-youtube/YoutubeScript.js`
