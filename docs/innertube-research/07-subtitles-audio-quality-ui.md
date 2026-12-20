# 07 — Subtitles, multi-audio tracks, codec preference and quality/format UI

Research date: 2026-12-20  
Working tree: `/home/fel/Git/media/ytt` (`v0.6.11` plus the uncommitted direct-playback work)  
Scope: research + documentation only. No source files were modified.  
Artifacts from the local verification runs are under `/tmp/opencode/media-ui/`.

Legend used below:

- **[V]** — verified against the current source, saved player responses, local
  `mpv`/`ffmpeg` experiments, or the small live requests described here.
- **[R]** — read from local reference code (installed `yt-dlp` extractor source
  or earlier docs in this directory), not re-probed live in this pass.
- **[P]** — proposed implementation/design, not yet verified in Vidi.

## 0. Executive summary

The direct YouTube path now covers playback, DRC/VB deprioritisation, original
audio preference, live manifest passthrough, SponsorBlock chapters, direct
downloads, Play All and queue. The remaining user-visible gaps in this area are:

1. **Subtitles** — completely absent from the direct path. The player response
   already provides signed timedtext URLs for manual and ASR caption tracks, and
   `fmt=vtt` returns WebVTT directly without JavaScript. A single GET per
   playback plus a local temp file and `--sub-file` is sufficient. The main
   hazards are timedtext rate limiting (HTTP 429 observed after four quick
   requests), signed-URL expiry, manual-vs-ASR preference, and not making a
   subtitle failure fail playback.
2. **Multi-audio tracks** — the parser reads only the chosen audio format and
   discards `audioTrack.id`, `displayName`, `audioIsDefault`, and all other
   track/format candidates. Multi-track responses (not present in the saved
   fixtures) need a retained track model, config/UI selection, and an explicit
   decision about proxy endpoints. The recommended first implementation selects
   one audio track/format and keeps the existing single `/audio` proxy endpoint;
   all candidates stay in memory for the picker and for switching/restarting.
3. **Codec/format preference and quality UI** — `VIDEO_CODEC`, `AUDIO_CODEC`,
   `PREFER_FPS`, `ALLOW_DRC`, `ALLOW_VOICE_BOOST`, `AUDIO_TRACK` and
   `SUBTITLES` are not in config. `QualitySelectScreen` is a fixed height list
   and re-resolves when a row is chosen. A resolution-backed format picker
   should reuse one player response, show actual `(height, fps, codec, bitrate,
   container, audio track)` rows, and preserve the current highest-quality/
   highest-bitrate selection whenever codec preference is `auto`.

No part of the design requires a JavaScript runtime or cookies for anonymous
public videos. Public defaults must remain device-agnostic (no AV1 ban, no
laptop hardware assumptions); users can override codec order in their own
`vidi.conf`.

---

## 1. Current state in the working tree [V]

Line references are to the current working tree and may shift after edits.

### 1.1 `src/innertube.rs`

- `DirectStream` (`:41-50`) contains only the selected video URL, optional
  single audio URL, content types, lengths, user agent and `passthrough`.
  There are no subtitle tracks, audio-track metadata, format list, or expiry.
- `VideoCandidate` (`:137-145`) stores `url`, `content_type`, `length`, `height`,
  `fps`, `bitrate` only. `consider_video` (`:438-469`) requires a direct URL,
  uses `nominal_height` (`min(width,height)` after the vertical fix) and ranks
  lexicographically by `(height, fps, bitrate)`. Codec, container,
  `averageBitrate`, itag and muxed status are not modelled.
- `AudioCandidate` (`:147-153`) stores only URL/content type/length and a rank
  tuple `(track_rank, clean_rank, stereo_rank, bitrate)`. `audio_candidate`
  (`:471-516`) reads `audioTrack.displayName` and `audioTrack.audioIsDefault`
  for ranking, treats a missing `audioTrack` as default, and ignores
  `audioTrack.id`. `isDrc`/`isVb` are **deprioritised** (`clean_rank`), not
  hard-excluded: if only DRC/VB variants exist, one is still selected. Stereo
  formats (`audioChannels <= 2`) are preferred over surround. Only one winning
  audio format is kept.
- `parse_direct_stream` (`:518-602`) parses `adaptiveFormats` and `formats`,
  picks one adaptive video and one adaptive audio, and falls back to a muxed
  `formats` entry only when either adaptive half is missing. It never reads
  `/captions`. `format_content_type` only keeps the base MIME type before `;`,
  so codecs are discarded.
- `manifest_direct_stream` (`:712-735`) returns a passthrough `DirectStream` for
  live HLS/DASH manifests with `audio_url = None` and no tracks/captions.
- `resolve_direct_stream` (`:755-850`) tries `VISIONOS`, `ANDROID_VR`,
  `IOS_PRODUCER`; live responses return the manifest stream; normal VOD calls
  `parse_direct_stream` then falls back to a manifest if no formats.
- Existing tests cover best-video/best-audio selection, original/default audio
  ranking, muxed fallback, vertical caps, DRC/VB preference, and a no-URL skip.
  There are no caption, multi-track or codec-selection tests.

### 1.2 `src/player.rs`

- `mpv_direct_watch_args(video_url, audio_url, title)` (`:873-887`) produces:
  `mpv`, optional `--force-media-title` + `--script-opts-append=mpris-title`,
  optional single `--audio-file=<audio>`, `--ytdl=no`,
  `--save-position-on-quit=no`, `--msg-level=ffmpeg=error`, then the video URL.
  There are no subtitle arguments.
- `ytdl_format(quality)` (`:793-803`) is the only format policy on the fallback
  path: height cap + `[protocol!*=m3u8]`, no codec/audio preference.
- `StartupLogScan` (`:645-678`) detects audio-open failures and audio EOF. Its
  `direct_failed_open` branch treats any `Failed to open` for `127.0.0.1:` or
  `localhost:` as a retryable media failure. A subtitle served through the local
  proxy that failed to open would therefore be misclassified as a media failure
  unless the URL/path is filtered (see §2.8).
- `playback_error_summary`, `failure_is_permanent`, `should_retry_playback` are
  string-matched against mpv logs; they are not subtitle-aware.

### 1.3 `src/events/actions.rs`

- `attempt_watch_direct` (`:53-131`) starts the proxy, awaits SponsorBlock,
  builds direct mpv args, writes a temp `.chapters` file when needed, launches
  mpv, drops the proxy, deletes the chapters file and the mpv log, and checks
  `● Audio` in the log only when `stream.audio_url.is_some()`.
- `watch_video` (`:133-222`) resolves with a `quality` string, tries direct up to
  twice when `should_retry_playback` is true, then tries yt-dlp clients. It does
  not pass codec/track/subtitle preferences.
- `handle_quality_select` (`:342-371`) takes the static option string and calls
  `watch_video`, which resolves again.
- `video_action_execute` (`:400-620`) handles Watch, Watch (Select Quality),
  Play All, Download/Audio Only/All, queue etc. Direct download is skipped when
  `SPONSORBLOCK` is non-empty (fallback uses yt-dlp).

### 1.4 `src/config.rs`, `src/app.rs`, `src/ui/`

- `YoutubeConfig` (`config.rs:5-49`) has `player`, `video_quality`,
  `sponsorblock`, `ytdlp_client`, `watch_progress`, etc., and no
  subtitle/audio/codec keys. `load_youtube_config` (`:331-406`) uses
  `parse_kv` (`KEY: value` on its own line). `write_default_youtube_config`
  (`:576-635`) writes commented examples for optional keys.
- `QualitySelectScreen` (`app.rs:209-213`) is `{ video, options: Vec<String>,
  selected }`. `quality_options()` (`app.rs:613-618`) returns the fixed list
  `best, 2160, 1440, 1080, 720, 480, 360, 240`.
- `render_quality_select` (`ui/actions.rs:108-140`) renders `Best available` or
  `"{opt}p"` and does not scroll/elide; the screen dispatch is in
  `ui/mod.rs:340` and key handling in `events/mod.rs:460`.

### 1.5 `src/download.rs` and `src/stream_proxy.rs`

- `download` (`download.rs:66-155`) calls
  `resolve_direct_stream(video_id, quality)` (`best` when audio-only), starts a
  single `StreamProxy`, and uses ffmpeg:
  - video+audio: `-map 0:v:0 -map 1:a:0 -c copy`;
  - muxed: `-map 0:v:0 -map 0:a:0? -c copy`;
  - audio-only: picks `proxy.audio_url`, transcodes to MP3 192k.
- `output_extension` (`download.rs:29-47`) returns `mp4` only when both MIME
  types contain `mp4`, `webm` when both contain `webm`, otherwise `mkv`.
- `StreamProxy` (`stream_proxy.rs:17-28, 37-48, 162-216`) exposes exactly two
  paths, `/{token}/video` and `/{token}/audio`; `Sources` stores one optional
  `audio: Option<Source>`. It probes/validates finite length and Range headers.
  There is no per-track path or lazy source list.

### 1.6 Verified mpv/ffmpeg and environment facts

- `mpv v0.42.0`, `ffmpeg n9.1` on this machine.
- User `~/.config/mpv/mpv.conf` has subtitle styling, `keep-open=yes`,
  `save-position-on-quit=yes`, `ytdl_hook-try_ytdl_first=no` and a personal
  `ytdl-format`; Vidi's explicit CLI options (`--ytdl=no`,
  `--save-position-on-quit=no`, etc.) override the config for direct playback.
  The personal `hwdec-codecs` list excludes AV1; that is machine-local and must
  not leak into public defaults.
- `mpv --list-options` shows `--sub-file` is an alias for `--sub-files-append`
  (CLI/config only), `--audio-file` is an alias for `--audio-files-append`,
  and `--sub-auto` defaults to `exact`. `--sid`, `--slang`, `--alang`, `--aid`
  exist. There is no `--track-name` option to label an external audio track.

---

## 2. Subtitles

### 2.1 Player response fields [V]

Saved fixture:
`/tmp/opencode/parity/player_vod_dQw4w9WgXcQ_VISIONOS.json`
(VOD `dQw4w9WgXcQ`, VISIONOS profile). It contains:

```text
captions.playerCaptionsTracklistRenderer:
  captionTracks: [6 entries]
  audioTracks: [{
    captionTrackIndices: [0, 2, 3, 4, 5, 1],
    defaultCaptionTrackIndex: 0,
    hasDefaultTrack: true,
    captionsInitialState: "CAPTIONS_INITIAL_STATE_OFF_RECOMMENDED"
  }]
  defaultAudioTrackIndex: 0
  translationLanguages: [...]        # large list of {languageCode, languageName.runs}
```

Each `captionTracks[]` entry observed:

| Field | Observed type / example | Notes |
|---|---|---|
| `baseUrl` | `https://www.youtube.com/api/timedtext?v=...&ei=...&caps=asr&...&expire=1797797572&signature=...&key=yt8&lang=en` | Signed URL. The only field needed to fetch subtitles. |
| `languageCode` | `"en"`, `"de-DE"`, `"pt-BR"`, `"es-419"` | BCP-47-like code; use for matching/UI. |
| `kind` | absent for manual tracks; `"asr"` for auto-generated tracks | `kind == "asr"` is the reliable manual/ASR discriminator. |
| `name` | `{"runs":[{"text":"English (auto-generated)"}]}` | Display label; parse with existing `text_of` (also handles `simpleText` if ever present). |
| `vssId` | `".en"` (manual), `"a.en"` (ASR), `".de-DE"` | Stable track id within a response; useful for cache keys/debug. |
| `isTranslatable` | `true` | Indicates the track supports translation; does not mean a translated track is pre-fetched. |
| `trackName` | `""` (observed empty string) | Optional field; treat as optional/empty. |

The six observed tracks were: manual English, ASR English, manual German
(Germany), manual Japanese, manual Portuguese (Brazil), manual Spanish (Latin
America). The ASR track had `kind: "asr"`, `vssId: "a.en"`, and
`baseUrl` with `kind=asr&lang=en`. Manual tracks had empty/absent `kind`.
There is no `language` field on caption tracks beyond `languageCode`.

Live fixture responses under `/tmp/opencode/parity/player_live_*` were
`LOGIN_REQUIRED` bot-check payloads and had no `captions` key; live caption
handling therefore remains unverified and should degrade to "no subtitles"
rather than fail the stream.

### 2.2 timedtext fetch formats and live observations [V]

Using the saved signed `baseUrl` for manual English (`vssId: ".en"`) and ASR
English (`vssId: "a.en"`), append `&fmt=<format>`. Requests used a Chrome
User-Agent and `Accept-Language: en-US,en;q=0.9`, **no cookies**, sequential
with ~0.4 s gaps. Results:

| Request | HTTP | Content-Type | Bytes | Body observations |
|---|---:|---|---:|---|
| manual en `fmt=vtt` | 200 | `text/vtt; charset=UTF-8` | 4263 | Starts `WEBVTT\nKind: captions\nLanguage: en\n\n`, normal VTT cues. |
| asr en `fmt=vtt` | 200 | `text/vtt; charset=UTF-8` | 14807 | Starts `WEBVTT\nKind: captions\nLanguage: en\n\n`; rolling cues with `align:start position:0%` and inline `<00:00:19.039><c> ...</c>` timing tags. Valid WebVTT; mpv/libass can render it. |
| manual en `fmt=srt` | 200 | `text/plain; charset=UTF-8` | 4401 | SRT with comma millisecond timestamps (`1\n00:00:01,360 --> 00:00:03,040`). |
| manual en `fmt=json3` | 200 | `application/json; charset=UTF-8` | 8325 | Keys observed: `wireMagic`, `pens`, `wsWinStyles`, `wpWinPositions`, `events`; events use `tStartMs`, `dDurationMs`, `segs[].utf8`. |
| manual en `fmt=vtt&tlang=es` | **429** | — | — | Rate-limited after the four preceding requests in the same burst. No `Retry-After` was captured. No further YouTube probes were made. |

Conclusions:

- `fmt=vtt` is the right primary format for Vidi: no parsing/conversion, no JS,
  mpv accepts it, and both manual and ASR output are valid WebVTT. `fmt=srt` is
  a viable fallback if VTT is ever empty/unavailable; `json3` is only needed if
  Vidi wants structured cue inspection.
- **Do not prefetch every caption track or fetch several languages in
  parallel.** Four rapid requests were enough to trigger 429 from timedtext.
  Fetch only the selected track, cache the result, and treat failures as
  non-fatal. If a limited retry is done, respect a backoff and cap it.
- `tlang` translation was not verified because of the 429. Local `yt-dlp`
  source [R] notes `# Setting tlang=lang returns damaged subtitles` and only
  passes `tlang` when the target differs from the original language. Keep
  auto-translation out of the first implementation.

### 2.3 UA, cookies, POT and JS caveats [V]/[R]/[P]

- **[V]** The saved response's signed timedtext URL returned 200 with only a
  browser User-Agent and `Accept-Language`; no cookies were sent. The URL is
  signed (`signature`, `key=yt8`, `expire`, `ei`, `spv`/`caps`/`opi`/`xowf` etc.)
  and in the fixture contains `ip=0.0.0.0&ipbits=0`.
- **[P]** Fetch subtitles with the same profile User-Agent as the player
  response that produced them (`DirectStream.user_agent`, e.g. VISIONOS UA)
  rather than a hardcoded WEB UA, and forward the session's `Cookie` header if
  the player session has one. The Chrome probe proves UA is not necessarily
  strict for anonymous timedtext, but matching the issuing profile is safer.
- **[R]** Installed `yt-dlp` source policy:
  - `SubsPoTokenPolicy(required=False)` is the default in `_base.py` (`:67-93`),
    so by policy subtitles are not required to have a PO token for standard
    anonymous clients, unlike some web/Android GVS media streams.
  - Premium users currently require a token for subtitles (`_base.py:92`).
  - `_video.py` (`~4440`) detects experiments `exp=xpe`/`xpv`, and when a token
    is needed attaches `pot=<token>&potc=1&c=<INNERTUBE_CLIENT_NAME>` to the
    timedtext URL. It warns/skips subtitle extraction when a client requires a
    PO token and none was obtained.
  - yt-dlp's `_SUBTITLE_FORMATS` includes `json3, srv1, srv2, srv3, ttml, srt,
    vtt`; its own default order prefers `json3` for parsing.
- **[P]** Vidi has no BotGuard/JS/PO-token provider. If timedtext returns 403,
  400 with PO-token/attestation text, empty body, or 429, record a short reason
  and continue playback without subtitles. Do not retry across profiles or
  refresh the session just for subtitles. If a player profile ever returns
  exp-gated captions (`exp=xpe`/`xpv` in `baseUrl`), skip them unless a token
  provider is added later.

### 2.4 Signed URL expiry and caching [V]/[P]

- **[V]** The fixture's caption URL `expire` query parameter was `1797797572`;
  at probe time `expire - now` was ~22510 seconds (~6 h 15 m). The same player
  response had `streamingData.expiresInSeconds = 21540` (~5 h 59 m). URLs are
  also signature/IP/session bound.
- **[P]** Parse `expire` from the `baseUrl` query (seconds since Unix epoch) and
  store it on each `CaptionTrack` or cache entry. Cache key:
  `(video_id, vss_id, language_code, kind, fmt="vtt")` (include `video_id`
  passed from the caller; the URL itself also has `v=...`).
- **[P]** Cache successfully fetched WebVTT bodies in memory for the process,
  with:
  - expiry = `min(url_expire - 60s, fetched_at + 1h)` (use the earlier of the
    signed expiry with safety margin and a conservative local TTL);
  - max entries ~16 and max body size ~5 MiB, evict oldest;
  - do not cache HTTP errors/429/empty bodies; if caching negative 429 results,
    keep them very short (e.g. 30–60 s) only to avoid duplicate requests in one
    playback.
- On a stale cached entry or 403/410 from timedtext, if a fresh player response
  is still available in the same watch (or was just fetched), one refetch of
  the player response can refresh `baseUrl`; do not loop. If the URL has no
  `expire` param, use the conservative local TTL and rely on status handling.
- Do not persist subtitle bodies to disk cache in the first pass; temporary
  playback files are per-playback and removed (see §2.7). If a disk cache is
  ever added, it must store only derived WebVTT and honor expiry, and be
  pruned like other cache files.

### 2.5 Selection and preference: manual vs ASR [P]

Recommended config grammar (`SUBTITLES` in `vidi.conf`):

```text
SUBTITLES: off                  # default; no timedtext request, no --sub-file
SUBTITLES: auto                 # detect locale; fallback to en, then first track
SUBTITLES: en,en-US,es          # ordered language preferences
SUBTITLES: en:manual            # manual captions only for en (optional suffix)
SUBTITLES: en:asr               # automatic captions only for en (optional suffix)
```

Minimal core (if suffixes are omitted initially): `off`, `auto`, or
comma-separated language codes with manual preferred over ASR. The suffixes are
a small parser addition and let users explicitly choose ASR. Parse values
case-insensitively, trim whitespace, ignore empty tokens, accept `false` as an
alias for `off` (matching `SPONSORBLOCK`'s existing `false` behavior).

Selection algorithm:

1. If `off`/empty or `captionTracks` is absent/empty → `None`. Never issue a
   timedtext request.
2. Parse all tracks into `CaptionTrack`; drop entries with empty `baseUrl` or
   empty `languageCode` (keep `kind="asr"` flag).
3. Determine desired language tokens:
   - `auto`: locale chain from `LC_ALL` then `LC_MESSAGES` then `LANG`: strip
     encoding after `.` and modifier after `@`, replace `_` with `-`; ignore
     `C`/`POSIX`; add primary language fallback (e.g. `en-US` → also `en`),
     then `en`. If no locale gives anything, use `en`.
   - explicit list: use tokens in order.
4. For each desired token, consider tracks matching:
   - normalize both codes (`_`→`-`, lowercase);
   - exact match scores highest; if requested has no region, primary-language
     match (e.g. `es` matches `es-419`; `en` matches `en-GB`) scores next;
     if requested has a region (e.g. `en-US`), prefer exact then same primary
     as a lower-priority fallback only if no exact;
   - within the same language, rank manual (`kind != asr`) before ASR, unless
     the token is `:asr` (ASR only) or `:manual` (skip ASR).
   - If multiple manual tracks remain, prefer the response order / the
     `defaultCaptionTrackIndex` from `playerCaptionsTracklistRenderer.audioTracks[0]`
     if present, then first.
5. If a token finds no match, try the next token. For explicit lists, if none
   match, return `None` (don't surprise the user with an unrelated language);
   optionally report "No matching subtitle language" non-fatally. For `auto`,
   fallback to first manual track, else first track, else `None`.
6. Do not auto-add translated tracks (`tlang`) in the first pass. If desired
   later: only when no direct track matched, `isTranslatable == true`, the
   requested language exists in `translationLanguages`, and append `tlang` with
   the same no-POT restrictions; mark as experimental because `tlang` was not
   verified here and yt-dlp has a warning about same-language `tlang`.

Concrete helpers:

```rust
#[derive(Debug, Clone)]
pub(crate) struct CaptionTrack {
    pub base_url: String,
    pub language_code: String,
    pub name: String,
    pub vss_id: String,
    pub kind: Option<String>, // Some("asr") = auto-generated
    pub is_translatable: bool,
    pub track_name: Option<String>,
    pub expires_at_unix: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubtitlePreference {
    Off,
    Auto,
    Languages(Vec<SubtitleLang>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubtitleLang {
    pub language: String,
    pub kind: SubtitleKindPreference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubtitleKindPreference {
    ManualOrAsr,
    ManualOnly,
    AsrOnly,
}

pub(crate) fn parse_subtitle_preference(raw: &str) -> SubtitlePreference;
pub(crate) fn parse_caption_tracks(data: &serde_json::Value) -> Vec<CaptionTrack>;
pub(crate) fn select_caption_track(
    tracks: &[CaptionTrack],
    pref: &SubtitlePreference,
) -> Option<CaptionTrack>;
```

### 2.6 Fetch implementation [P]

Add a small focused module (e.g. `src/subtitles.rs`) or keep functions in
`innertube.rs` near caption parsing; a separate module avoids growing the
already large `innertube.rs` and keeps temp-file logic together.

Recommended signatures:

```rust
pub(crate) enum SubtitleError {
    Http(u16),
    RateLimited,
    EmptyBody,
    TooLarge,
    Network(String),
}

pub(crate) async fn fetch_subtitle_vtt(
    track: &CaptionTrack,
    user_agent: &str,
    cookie_header: Option<&str>,
) -> Result<String, SubtitleError>;

pub(crate) fn write_temp_subtitle(
    track: &CaptionTrack,
    vtt: &str,
) -> std::io::Result<std::path::PathBuf>;

pub(crate) fn cleanup_temp_subtitle(path: &std::path::Path);
```

Fetch details:

- Build URL by appending `fmt=vtt` to `track.base_url` safely: parse with
  `reqwest::Url` (or a query-aware helper) and use `query_pairs_mut()` so an
  existing query string is preserved and any `fmt` parameter is replaced, not
  duplicated. Existing `baseUrl` already ends with `...&lang=en`, so naive
  `format!("{base_url}&fmt=vtt")` works for the fixture but is fragile if a URL
  already contains `fmt`; a query-aware builder is preferable.
- GET with timeout ~10 s (use separate timeout or wrap in `tokio::time::timeout`),
  User-Agent = the profile UA, optional `Cookie`, `Accept-Language: en-US,en;q=0.9`
  or the app's language. Do not send `Range`.
- Require `2xx`; map 429 → `RateLimited`; 403/410 → `Http`; body limited to
  e.g. 5 MiB and non-empty; verify body begins with `WEBVTT` (allow BOM/
  whitespace) or trim and reject HTML/error pages. Do not parse `json3` or
  depend on JSON structure for the first implementation; if VTT body is empty,
  optionally try `fmt=srt` once (only if the user explicitly wants fallback;
  be mindful of 429) or simply treat as no subtitles.
- Never let a subtitle error propagate out of `attempt_watch_direct` as a
  playback failure. Log/record a short warning and continue with no
  `--sub-file`.

### 2.7 Temp file lifecycle [P]

- Directory: `config::youtube_cache_dir().join("subs")` (alongside existing
  `mpv-*.log` files managed by `prune_stale_mpv_files`; extend that pruning to
  subtitle files as noted below) or a per-process temp dir under
  `std::env::temp_dir()`. Using the cache dir keeps cleanup consistent with the
  existing pruning task; using OS temp dir follows temp-file conventions. Either
  is acceptable if cleanup is robust.
- Filename: unique per launch and safe: e.g.
  `vidi-sub-<pid>-<nanos>-<language>.vtt` (sanitize language code to
  `[A-Za-z0-9_-]`; never use a leading `-`, and pass an absolute path).
  Avoid names that could be picked up by mpv's `sub-auto` sidecar search; that
  is checked by `--sub-auto=no` (below).
- Lifecycle in `attempt_watch_direct`:
  1. Resolve `CaptionTrack` before starting mpv (after player response is
     available), fetch VTT (non-fatal).
  2. Write the temp file before launching mpv; keep the `PathBuf`.
  3. Add `--sub-file=<absolute path>` to the mpv args.
  4. After `launch_player_status_watched` returns (success, error or user
     quit), remove the temp file and any dedicated temp directory. Do this
     before early returns where practical (spawn a cleanup guard or ensure the
     cleanup executes after `status` is captured).
  5. Extend the startup/periodic cache prune (`prune_stale_mpv_files` or a
     companion function) to remove leftover `vidi-sub-*` / `subs/*` entries
     older than 24 h, matching the existing 24 h stale-file window.
- If no subtitle is selected/fetched, do not create any file or pass
  `--sub-file`.

### 2.8 mpv subtitle arguments and verified behavior [V]

Recommended direct args (only when a subtitle file exists):

```text
--sub-file=/abs/path/vidi-sub-<...>-en.vtt
--sub-auto=no
--sid=1
```

`--sid=1` is optional when exactly one file is attached; it is useful to make
the selected external track explicit. If multiple files are ever passed, verify
the `--sid` numbering and pass the chosen index; do not rely on `--slang`.

Verified with local files under `/tmp/opencode/media-ui/` (`mpv --no-config
--vo=null --ao=null --msg-level=ffmpeg=error --log-file=...`):

- `--sub-file=en.vtt` loads: `● Subs --sid=1 'en.vtt' (webvtt) [external]`,
  exit 0.
- `--sub-file=en.srt` loads: `● Subs --sid=1 'en.srt' (subrip) [external]`,
  exit 0.
- `--sub-auto=no` still loads an explicit `--sub-file`; it only disables
  automatic sidecar discovery. This is safe and prevents mpv from picking up
  unrelated files from the temp/cache directory (and overrides a user
  `sub-auto` config because CLI options win).
- A missing subtitle file logs
  `[e][stream] Failed to open /tmp/.../does-not-exist.vtt.` but video/audio
  still play and mpv exits 0. This is why subtitle failure must stay non-fatal
  in Vidi as well.
- Two `--sub-file` arguments load as `sid=1` and `sid=2` in argument order.
  With `--slang=es`, mpv still selected `sid=1`: the log showed
  `● Subs --sid=1 'en.vtt' (webvtt) [external]` and
  `○ Subs --sid=2 'es.vtt' (webvtt) [external]` — external files carried only
  filename labels, not parsed language metadata. `--sid=2` explicitly selected
  `es.vtt` (`● Subs --sid=2 ...`). Therefore:
  - fetch/attach only the selected track (preferred), or
  - pass an explicit `--sid=<n>` if attaching multiple files.
- Remote subtitle URL test (`--sub-file=http://127.0.0.1:18777/en.vtt?fmt=vtt`)
  loaded as `'en.vtt?fmt=vtt' (webvtt) [external]`; mpv requested:
  `GET /en.vtt?fmt=vtt UA=libmpv Range=bytes=0- Cookie=None`. So mpv can fetch
  a URL directly, but it uses its own default UA (`libmpv`), sends no cookies,
  sends a Range request, and has no Vidi-side caching/429/expiry/error policy.
  Prefer Vidi fetching to a temp file; if direct URL passing is ever used as a
  fallback, at minimum pass `--user-agent=<profile UA>` and handle failures
  non-fatally.
- `StartupLogScan` interaction: `player.rs:645-678` treats
  `Failed to open 127.0.0.1:` / `localhost:` as a retryable direct media
  failure. If subtitles were served via a local proxy endpoint and failed,
  this would wrongly trigger a playback retry. Using a local temp file avoids
  that; if a `/subs/...` endpoint is ever added, exclude subtitle paths/`.vtt`
  from `direct_failed_open` and add a unit test for it.
- User `mpv.conf` has subtitle styling (`sub-font`, `sub-color`, etc.) and
  `keep-open=yes`. Those styling options remain effective; Vidi's explicit
  `--sub-file`, `--sub-auto=no`, `--sid` override on the command line. Direct
  args already include `--ytdl=no` and `--save-position-on-quit=no`.

### 2.9 Config keys, defaults and documentation [P]

Add to `YoutubeConfig`:

```rust
pub subtitles: String, // default "off"
```

or use a typed field if preferred; existing config uses raw `String` fields, so
storing `"off"` and parsing at use time is consistent. `load_youtube_config`
reads `parse_kv(&content, "SUBTITLES")` and trims; empty/`false`/`off` disable.
`write_default_youtube_config` should include a commented or commented-example
block:

```text
# Subtitles for direct YouTube playback:
# off (default), auto (system language, then English), or comma-separated
# language preferences like en,en-US,es. Optional :manual / :asr suffix:
# SUBTITLES: off
```

Also document in `README.md`'s configuration table and `Playback and downloads`
section that subtitles are fetched only when enabled, are manual-preferred, use
WebVTT over timedtext, and failures are non-fatal (no retry storm; 429/timeout
just plays without subtitles). Keep `SUBTITLES: off` as the public default to
avoid extra timedtext requests and preserve existing behavior for all users.

### 2.10 UI, reporting, failure handling [P]

- Pick the caption track from the same player response used for media (no
  extra player request). Include `captions: Vec<CaptionTrack>` on the resolved
  media/`DirectStream` so a future picker can list available tracks without
  re-fetching.
- Fetch at most one track per playback; show a short non-fatal status/info
  message if requested subtitles could not be fetched, e.g.
  `Subtitles unavailable: HTTP 429 (rate limited)` or
  `Subtitles unavailable: network error`. Do **not** use `app.set_error` for
  this and do not alter `last_failure`/playback success; `playback_error_summary`
  should never surface a subtitle error as the reason playback failed.
  If `PLAYBACK_ANIMATION=false`, the player's log may contain mpv's own
  non-fatal `Failed to open ...vtt`; `playback_error_summary` should ignore
  `.vtt`/subtitle lines when choosing the final error summary.
- On successful fetch, optionally expose in the now-playing footer/status:
  `CC: English [manual]` / `CC: English [auto]`; keep it out of the title so
  `--force-media-title` and MPRIS title remain unchanged. If adding UI is too
  much for the first PR, at least include the selected track label in debug/
  status logs and the future format picker.
- `attempt_watch_direct` currently reports failure when a selected audio stream
  did not open by appending `Failed to open audio stream`. Do not add a similar
  requirement for subtitles; absence of a subtitle track is valid.
- Add unit tests for:
  - parsing the saved-shape `captionTracks` (manual/ASR fields, `name.runs`,
    missing `kind`, missing `isTranslatable`);
  - `select_caption_track`: manual preferred over ASR for same language;
    `:manual`/`:asr`; language region fallback (`es` → `es-419`); explicit
    unmatched list → `None`; `auto` locale handling (`en_US.UTF-8`, `C`,
    missing env); empty/off;
  - URL builder appends/replaces `fmt=vtt` without dropping `signature`,
    `expire`, `lang`, `kind`;
  - expiry parser from `expire=...` and TTL clamping;
  - temp filename sanitization and cleanup helper;
  - `mpv_direct_watch_args` includes `--sub-file=...`, `--sub-auto=no`, no sub
    args when no subtitle; existing args unchanged otherwise;
  - failure non-fatality: fetching error returns `None`/warning without
    affecting `attempt_watch_direct` success path (or pure helper test).

---

## 3. Multi-audio tracks

### 3.1 Current behavior and verified fixture facts [V]/[R]

- **[V]** Current `parse_direct_stream`/`audio_candidate` select a single audio
  row and keep only `url`, `content_type`, `length`, and a rank tuple. The
  track's `audioTrack.id`, `displayName`, `audioIsDefault`, and all alternate
  audio URLs (other codecs, bitrates, DRC/VB duplicates, other languages) are
  discarded. If `audioTrack` is absent, all audio formats are treated as one
  default track.
- **[V]** Both saved single-audio fixtures have no `audioTrack` field on any
  adaptive format; `captions.playerCaptionsTracklistRenderer.audioTracks` is
  `[{"captionTrackIndices":[...], "defaultCaptionTrackIndex":0, ...}]`; no
  multi-audio player fixture was found under `/tmp/opencode/parity/` or
  `/tmp/opencode/clients/`. The multi-audio response shape below is therefore
  **[R]**, based on installed yt-dlp source and prior research (`04-formats-and-quality.md`),
  not live-verified in this pass.
- **[R]** yt-dlp's `get_language_code_and_preference` in
  `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_video.py`
  (`:3424-3433`) reads:
  - `audioTrack.displayName`: if lowercase contains `"descriptive"` →
    language preference `-10`; if contains `"original"` → preference `10`
    (and records original language); else if `audioIsDefault` → preference `5`;
    otherwise `-1`.
  - `audioTrack.id`: language code is `id.split('.')[0]` (e.g. `en-US.4` →
    `en-US`); there is no separate language field.
  - yt-dlp also uses `audioTrack` `displayName` + `(default)` for format notes
    (`:3608`).
- The `captions.playerCaptionsTracklistRenderer.audioTracks` list maps caption
  track indices to audio tracks (via `captionTrackIndices`), which can help
  associate subtitle languages with audio tracks when formats lack metadata,
  but it does not replace format-level `audioTrack` URLs.

### 3.2 Proposed data model [P]

Parse every usable audio row into a format record, then group by track identity:

```rust
#[derive(Debug, Clone)]
pub(crate) struct AudioTrack {
    pub id: String,              // raw audioTrack.id, or "" when absent
    pub language: Option<String>,// derived: id.split('.').next(), normalized for matching
    pub display_name: String,    // raw displayName, or "Original" / "Default" synthetic
    pub is_default: bool,        // audioTrack.audioIsDefault; true for synthetic single track
    pub is_original: bool,       // displayName contains "original" (case-insensitive)
    pub is_descriptive: bool,    // displayName contains "descriptive"
    pub formats: Vec<AudioFormat>, // every direct URL candidate for this track
}

#[derive(Debug, Clone)]
pub(crate) struct AudioFormat {
    pub itag: Option<u64>,
    pub url: String,
    pub content_type: String,    // base MIME for proxy, e.g. audio/webm
    pub container: String,       // "mp4", "webm", "other"
    pub codecs: String,          // raw codecs= string, if any
    pub codec: AudioCodec,       // Opus, Aac, Ac3, Eac3, Iamf, Other(String)
    pub bitrate: u64,            // nominal bitrate (falls back to average)
    pub average_bitrate: Option<u64>,
    pub length: Option<u64>,
    pub channels: u32,           // 0 if absent
    pub sample_rate: u32,        // 0 if absent
    pub audio_quality: Option<String>,
    pub is_drc: bool,
    pub is_vb: bool,
}
```

Grouping rules:

- For formats with `audioTrack`: group by the full track identity
  `(id, display_name, audio_is_default, is_original, is_descriptive)` (or at
  least the raw `id` + `displayName` + default flag). Preserve response order
  of tracks and formats.
- For formats without `audioTrack` (all observed single-audio videos): create
  one synthetic track with `id = ""`, `language = None`, `display_name =
  "Original"` (or `"Default"`), `is_default = true`, `is_original = true`,
  `is_descriptive = false`; all formats belong to it. This keeps existing
  single-track behavior and config matching simple.
- Retain **every** direct-URL candidate per track/codec (including multiple
  bitrates, DRC/VB duplicates, 6-channel/AC-3/E-AC-3/IAMF if a client returns
  them) in `AudioTrack.formats`, not just the winner. Keep `itag`, `isDrc`,
  `isVb`, channels/rate/quality for the picker/diagnostics. Skip formats with
  DRM or without a direct `url` as today.
- `codec` is derived from the `codecs="..."` part of `mimeType`:
  - `opus` → `Opus`;
  - `mp4a...` (e.g. `mp4a.40.2`, `mp4a.40.5`) → `Aac`;
  - `ec-3` → `Eac3`; `ac-3` → `Ac3`; `iamf...` → `Iamf`;
  - unknown strings preserved as `Other`.
  Container comes from the MIME base (`audio/mp4` → `mp4`, `audio/webm` →
  `webm`).

Extend `DirectStream` while keeping existing proxy fields compatible:

```rust
pub(crate) struct DirectStream {
    pub video_url: String,
    pub audio_url: Option<String>,        // selected track/format only
    pub video_content_type: String,
    pub audio_content_type: Option<String>,
    pub video_length: Option<u64>,
    pub audio_length: Option<u64>,
    pub user_agent: String,
    pub passthrough: bool,
    // new metadata:
    pub audio_tracks: Vec<AudioTrack>,    // all candidates, selected one marked/known
    pub selected_audio_track: Option<usize>,
    pub selected_audio_format: Option<usize>,
    pub captions: Vec<CaptionTrack>,
    pub expires_in_seconds: Option<u64>,
}
```

If the team prefers not to grow `DirectStream`, introduce a separate
`ResolvedMedia`/`PlayerMedia` struct returned by a new resolver and have
`DirectStream` be the selected playback plan derived from it. The important
point is that format/track metadata must not be thrown away before the UI can
show it or the user can choose another candidate.

### 3.3 Selection policy and config `AUDIO_TRACK` [P]

Config:

```text
AUDIO_TRACK: original      # default
AUDIO_TRACK: default       # YouTube audioIsDefault track
AUDIO_TRACK: en            # language code, case-insensitive
AUDIO_TRACK: en-US         # exact region; primary fallback if no exact
```

Parser and selection:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AudioTrackPreference {
    Original,
    Default,
    Language(String),
}

pub(crate) fn parse_audio_track_preference(raw: &str) -> AudioTrackPreference;
pub(crate) fn select_audio_track<'a>(
    tracks: &'a [AudioTrack],
    pref: &AudioTrackPreference,
) -> Option<&'a AudioTrack>;
```

Selection order:

1. Exclude `is_descriptive` tracks first; only fall back to descriptive if no
   non-descriptive track exists.
2. `Original`: first track with `display_name` containing `"original"`
   (case-insensitive); else first track with `audioIsDefault == true`; else
   first non-descriptive; else any.
3. `Default`: first non-descriptive track with `audioIsDefault == true`; else
   original; else first non-descriptive; else any.
4. `Language(code)`: normalize both `code` and each track's derived `language`
   (and raw `id` prefix). Exact region match first; then primary-language match
   when the requested code has no region (e.g. `en` matches `en-US`); prefer
   original/default/response order among equal matches. If none matches, fall
   back to the `Original` rule and return a `track_fallback: bool`/reason for
   non-fatal UI reporting.
5. Synthetic single track matches every preference. A track with empty/absent
   `id` still matches `Original`/`Default`; for a language request, do not
   match it unless there is only one track (then it is the only audio; treat as
   fallback original for playback).

Within the selected track, choose one format:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AudioCodecPreference {
    Auto,                 // default: highest quality/bitrate, no codec/container constraint
    MatchContainer,       // prefer container matching the selected video
    Ordered(Vec<AudioCodec>),
}

pub(crate) fn select_audio_format<'a>(
    track: &'a AudioTrack,
    video_container: &str,
    allow_drc: bool,
    allow_voice_boost: bool,
    pref: &AudioCodecPreference,
) -> Option<&'a AudioFormat>;
```

Order of operations:

1. **DRC/VB filtering**: if `allow_drc == false`, remove `is_drc` formats;
   if `allow_voice_boost == false`, remove `is_vb` formats. If that leaves the
   track empty, allow DRC/VB as a last-resort fallback (and surface a warning
   in diagnostics) so a video with only a DRC/VB variant still plays. Today's
   code already deprioritises these via `clean_rank`, but explicit flags make
   the behavior predictable and exclude them even when their bitrate is
   slightly higher.
2. **Codec/container preference**:
   - `Auto`: no preference; rank by `(stereo_rank, format_bitrate)` where
     `stereo_rank` prefers `channels == 0 || channels <= 2` (existing behavior)
     and `format_bitrate` uses nominal `bitrate`, falling back to
     `averageBitrate` (preserve current selection semantics; keep
     `averageBitrate` for display/throughput). This preserves the current
     highest-bitrate choice, e.g. Opus 251 over AAC 140 at 1080p.
   - `MatchContainer`: prefer audio container matching the video container
     (`mp4` → AAC/mp4, `webm` → Opus/webm), then stereo, then bitrate; fall
     back to `Auto` order if no matching container exists. Note: prior doc 04
     proposed `AUDIO_CODEC: match` as default; making `auto` the default here
     preserves existing highest-quality/bitrate behavior per the explicit
     requirement, while `match` remains available for container-clean
     playback/downloads.
   - `Ordered(list)`: pick the first codec family present in the track in list
     order, then within it prefer stereo and highest bitrate; if none of the
     listed codecs exist, fall back to `Auto`. Support aliases: `opus`,
     `aac`, `ac3`, `eac3`, `iamf`.
3. Deterministic tie-break if bitrate and flags are equal: prefer container
   matching video, then lower itag / response order (document choice so tests
   are stable).

`ALLOW_DRC` / `ALLOW_VOICE_BOOST` are booleans defaulting to `false`. Existing
tests should still pass with the new filter because the existing test fixture
has a normal audio row that wins; add tests for "only DRC available falls back"
and "DRC higher bitrate is excluded when a clean row exists".

### 3.4 Proxy endpoints and multiple audio URLs [P]/[V]

Two implementation options:

**Option A — select one audio track/format (recommended first).**
`DirectStream.audio_url` remains the single selected proxy source; `StreamProxy`
and `Sources` need no protocol changes. All tracks/formats stay in
`DirectStream.audio_tracks`/`ResolvedMedia` for the picker and future switches.
When the user picks a different track/format:
- if URLs are still fresh (same player response), build a new `StreamProxy`
  from the chosen `AudioFormat` (and start address / video URL of the chosen
  video format) without another YouTube player request;
- if URLs are expired, re-resolve the player response;
- relaunch mpv or use mpv IPC to load the new file, preserving position via
  `--start`/progress resume or current IPC `time-pos`.
This matches the existing mpv `--audio-file` flow and keeps `attempt_watch_direct`'s
audio-open failure check meaningful.

**Option B — multiple audio URLs in one mpv session (optional/later).**
Add routes such as `/{token}/audio/{track_index}/{format_index}` (or a
slug/opaque id) to `StreamProxy`; store `audio: Vec<Source>` / lazy source
entries in `Sources`; map a path to the matching source. Pass one
`--audio-file=<proxy>/audio/...` per track (repeated `--audio-file` is
verified to work in mpv) and `--aid` to select the desired external track.
Verified mpv behavior:
- repeated `--audio-file` loads all externals; embedded video `aid=1`,
  first external is `aid=2`, next is `aid=3`;
- with two externals, default selection is the first external (`aid=2`);
  `--aid=3` selects the second; `--aid=2` selects the first;
- external labels are the file/URL basename (`'audio.webm'`), not a language
  tag from container metadata; a proxy URL ending in a readable slug could
  improve the label, but mpv does not have a `--track-name` flag;
- mpv opens/probes all listed external files at startup, which would cause
  extra googlevideo range probes/requests and complicate the "which audio
  failed" log check. Prefer Option A unless in-player track switching is a
  hard requirement.
If Option B is implemented, expose only selected lazy sources where possible,
cap prefetch/connection permits, and track selected `aid` in startup detection
(do not just check for any `● Audio` line).

### 3.5 Codecs, containers and downloads [V]/[P]

- **[V]** mpv plays mixed containers via `--audio-file` (e.g. H.264/MP4 video
  with external Opus/WebM audio in our local test; both streams loaded and
  played). Seeking works through the proxy because both endpoints honor Range.
- **[V]** Current `download.rs::output_extension` returns `mp4` only for
  mp4+mp4, `webm` only for webm+webm, otherwise `mkv`. Local ffmpeg n9.1 tests:
  - H.264 MP4 video + Opus WebM audio `-c copy` → `.mkv` succeeded;
  - the same pair `-c copy` → `.mp4` also succeeded on ffmpeg n9.1, but this is
    newer ffmpeg behavior and older ffmpeg/muxers reject Opus in MP4; keeping
    `mkv` as the safe fallback is still reasonable;
  - H.264 MP4 + AAC M4A `-c copy` → `.mp4` succeeded;
  - mkv + SRT subtitle copy succeeded; mp4 + `mov_text` subtitle conversion
    succeeded; mp4 + `webvtt` copy failed with
    `Could not find tag for codec webvtt`.
  Therefore with `AUDIO_CODEC: match` the direct download naturally lands on
  `.mp4` (AAC) or `.webm` (Opus), while mixed/explicit selections stay `.mkv`.
- **[P]** `download::download` should take the same resolved selection/prefs
  (`SelectionPrefs` or `&YoutubeConfig` derived prefs) instead of only
  `quality`:
  - audio-only: resolve with `AUDIO_TRACK`/`AUDIO_CODEC` and select audio
    track; current code passes quality `"best"` and picks `proxy.audio_url`;
    with Option A this works automatically once `resolve_direct_stream` builds
    the plan from prefs. It still transcodes to MP3 192k; note in docs that
    codec preference affects source selection, not output format.
  - video: selected audio track means only one `-map 1:a:0`; if the selected
    video is muxed (`audio_url.is_none()`), keep the existing `0:a:0?` path.
    `output_extension` stays content-type based; consider using selected
    format container metadata for clearer names.
  - direct downloads are skipped when `SPONSORBLOCK` is non-empty; the yt-dlp
    fallback currently has no `-f`/audio-track flags. Document that
    `AUDIO_TRACK`/`VIDEO_CODEC` apply to direct paths until yt-dlp args are
    extended, and keep direct download selection consistent as a follow-up.
  - If subtitles are later embedded in downloads: use `-c:s srt` for MKV and
    convert WebVTT to `mov_text` for MP4 (verified above); do not copy WebVTT
    into MP4. Initial proposal is playback-only subtitles; if downloads get
    subtitles, sidecar `.vtt` or explicit conversion is safer.

### 3.6 UI display for audio tracks [P]

- Track label format: `"English (US) · original · default · Opus 144 kbps
  (webm)"`, include DRC/VB badges and channel count if non-stereo (`6ch`).
  Prefer `displayName` if non-empty, then derived language, then `id`, then
  `Original`.
- If only one audio track exists (the common case, and all saved fixtures),
  do not clutter the picker; show a single line `Audio: English · Opus 144 kbps
  (webm)` as context, or hide audio controls. If multiple tracks exist, show an
  audio track selector (config or picker); see §4.5.
- Report fallback if `AUDIO_TRACK: fr` is not available and Vidi fell back to
  original, non-fatally; mark requested vs selected in the picker.

---

## 4. Codec/format preference and quality/format UI

### 4.1 Current selection behavior [V]

- `parse_direct_stream(data, quality, user_agent)` only interprets `quality` as
  a leading-number height cap (`height_limit`); `best`/empty = no cap.
- Video selection is `(height, fps, bitrate)` using `format_bitrate` (nominal
  `bitrate` if present else `averageBitrate`), with adaptive video preferred
  over muxed. Codec/container is ignored; `mimeType` codecs are discarded.
- Audio selection is `(track_rank, clean_rank, stereo_rank, bitrate)` as
  described in §1.1; see §3.2-3.3 for its replacement.
- `QualitySelectScreen` is a fixed height list; selecting a row calls
  `watch_video` which resolves again. `quality_options()` is used only by
  `Watch (Select Quality)`; `Download` uses `app.config.youtube.video_quality`,
  so there is currently no download quality/format picker.
- `mpv_watch_args` / `resolve_stream_url` / `mpv_queue_args` use `ytdl_format`,
  which only applies the height cap and `protocol!*=m3u8`.

### 4.2 Proposed config keys and defaults [P]

Add raw `String`/`bool` fields to `YoutubeConfig` (or typed parsed values; raw
strings fit existing load style and keep unknown values non-fatal):

```text
VIDEO_CODEC: auto          # default; no codec preference, preserve highest quality/bitrate
# or ordered list: h264,vp9,av1 / av1,vp9,h264 / h264,vp9
AUDIO_CODEC: auto          # default; highest bitrate; "match" = prefer video container;
# or ordered list: opus,aac / aac,opus
PREFER_FPS: auto           # default; no fps cap; 60 or 30 caps preferred fps
AUDIO_TRACK: original      # original (default) | default | language code e.g. en / en-US
ALLOW_DRC: false
ALLOW_VOICE_BOOST: false
SUBTITLES: off             # off | auto | comma-separated languages (see §2.5)
```

Defaults rationale:

- `VIDEO_CODEC: auto` and `AUDIO_CODEC: auto` preserve the current
  highest-quality/highest-bitrate selection and satisfy the requirement that
  automatic mode not silently trade quality for a device-specific codec list.
- `AUDIO_CODEC: match` is available for users who want container cleanliness
  (and aligns with prior doc 04's stronger container-matching suggestion), but
  it is not the default because it can choose lower-bitrate AAC over higher
  Opus on some videos.
- `PREFER_FPS: auto` keeps current highest fps at the selected height.
- DRC/VB flags default false; existing single-track behavior remains playable
  when only a DRC/VB variant exists.
- No public default mentions UHD 620/AV1 decode limitations or assumes a 1080p
  display. `VIDEO_QUALITY: 1080` is the already-existing default and can stay;
  users who want `best` or a codec order set it in their own `vidi.conf`.
  Document commented user-local examples in `write_default_youtube_config` and
  `README.md`, e.g. `# VIDEO_CODEC: h264,vp9` for devices without AV1 decode,
  `# VIDEO_CODEC: av1,vp9,h264` for modern devices; do not hardcode either.

Parsing:

```rust
pub(crate) fn parse_video_codec_preference(raw: &str) -> VideoCodecPreference;
pub(crate) fn parse_audio_codec_preference(raw: &str) -> AudioCodecPreference;
pub(crate) fn parse_prefer_fps(raw: &str) -> FpsPreference;
pub(crate) fn parse_audio_track_preference(raw: &str) -> AudioTrackPreference;
pub(crate) fn parse_subtitle_preference(raw: &str) -> SubtitlePreference;

pub(crate) struct SelectionPrefs {
    pub quality: Option<u64>,          // from existing VIDEO_QUALITY
    pub video_codec: VideoCodecPreference,
    pub audio_codec: AudioCodecPreference,
    pub prefer_fps: FpsPreference,
    pub audio_track: AudioTrackPreference,
    pub allow_drc: bool,
    pub allow_voice_boost: bool,
    pub subtitles: SubtitlePreference,
}
impl SelectionPrefs {
    pub fn from_config(cfg: &crate::config::YoutubeConfig) -> Self;
}
```

- Accept `auto`, `best` aliases where sensible; trim whitespace, lowercase
  codec/language tokens, ignore empty list items, duplicate codec entries.
- Unknown values fall back to the default (`auto`, `original`, `off`) with no
  panic; optionally log/ignore. Existing `parse_kv` only reads `KEY: value`
  lines and ignores comments, so follow that convention.
- `write_default_youtube_config` should add the keys (active or commented in
  the same style as `SPONSORBLOCK`/`YTDLP_CLIENT`) and comments explaining
  `auto` preserves highest bitrate and codec lists are ordered preferences.
- `README.md` config table and playback section should document each key,
  defaults, accepted values, that codecs are normalized (`h264` also accepts
  `avc1`/`avc`; `vp9`/`vp09`; `av1`/`av01`), and that direct and yt-dlp
  fallback paths differ in exact selector capability.

### 4.3 Video selection algorithm [P]

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VideoCodecPreference {
    Auto,
    Ordered(Vec<VideoCodec>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    H264,
    Vp9,
    Av1,
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FpsPreference {
    Auto,
    Max(u32), // e.g. 30 or 60; prefer <= max, fallback to available if none
}

fn select_video_format<'a>(
    video_formats: &'a [VideoFormat],
    limit: Option<u64>,
    pref: &VideoCodecPreference,
    fps_pref: FpsPreference,
) -> Option<&'a VideoFormat>;
```

Rules:

1. Parse all video formats (`adaptiveFormats` with `video/*` and direct URL,
   plus `formats` muxed as fallback) into `VideoFormat` with `itag`, `url`,
   `content_type`, `container`, `codecs`, `codec`, `width`, `height`,
   `nominal_height = min(width,height)` (or height/label fallback as current),
   `fps`, `bitrate`, `average_bitrate`, `muxed`, `is_drc`/`is_vb` if present.
2. Apply `VIDEO_QUALITY` cap to `nominal_height` exactly as today (`best`/empty
   = none).
3. Determine the maximum available height tier among allowed formats; for
   `PREFER_FPS: Auto`, at that height take max fps; for `Max(f)`, within that
   height prefer the highest fps `<= f`, and only if none exists take the
   available fps (document this is a cap-with-fallback, not a hard rejection).
4. Choose codec/bitrate:
   - `VideoCodecPreference::Auto`: maximize `bitrate` (fallback
     `averageBitrate`) at the chosen height/fps tier; no codec ranking. This
     intentionally preserves the current direct selection on the existing
     fixtures (e.g. H.264 at 1080p when its bitrate is highest, VP9 over AV1 at
     1440/2160 when VP9 bitrate is higher). Do not use `averageBitrate` as the
     primary key here if it changes existing auto results; keep it for
     display/diagnostics unless tests explicitly approve the change.
   - `Ordered(codes)`: within the chosen height/fps tier, find the first codec
     in `codes` that exists; among formats of that codec choose highest bitrate
     (then container/tie-break). If none of the listed codecs exists at that
     tier, treat unlisted codecs as lowest preference in the same tier (do not
     drop to a lower resolution merely to satisfy codec order, matching doc 04's
     proposed rule). Alternative strict "codec over height" behavior can be a
     future explicit syntax if requested; do not silently choose it.
5. Only use a muxed `formats` entry when no adaptive video or no adaptive audio
   pair is available, as current code does. A muxed selection has no
   `audio_url`; `mpv_direct_watch_args` omits `--audio-file`, and downloads use
   `0:a:0?`.
6. Tie-break deterministically (e.g. higher `averageBitrate`, then lower itag,
   then response order) rather than relying on JSON map order. If preserving
   exact existing fixtures matters, add a test asserting selected URLs unchanged
   for `auto`.

### 4.4 yt-dlp fallback mapping [P]

- Keep `ytdl_format(quality)` working for old callers/tests, add
  `ytdl_format_prefs(quality, &SelectionPrefs) -> String` (or change signatures
  and update all call sites/tests).
- `VIDEO_CODEC: Auto` and `AUDIO_CODEC: Auto` should produce the existing
  selector unchanged (height cap + `[protocol!*=m3u8]`, `bestaudio`) so fallback
  behavior does not regress.
- Explicit codec lists become best-effort yt-dlp selector clauses, e.g. for
  `h264,vp9,av1` at 1080:
  `bestvideo[height<=1080][vcodec^=avc1][protocol!*=m3u8]+bestaudio/...`
  with alternatives `/ bestvideo[height<=1080][vcodec^=vp9]...` etc., and
  `[vcodec^=av01]` for AV1; `[acodec^=opus]` / `[acodec^=mp4a]` for audio.
  Note yt-dlp selector fallback naturally differs from direct "codec only
  within top height tier" semantics; document this as best-effort. Tests should
  assert generated selectors contain/omit clauses without hitting the network.
- `AUDIO_TRACK`/`SUBTITLES` on the yt-dlp fallback: mpv/yt-dlp path has no
  direct equivalent wired today; either leave as limits documented in README
  or add later (`--ytdl-raw-options` / subtitle args) with explicit tests. The
  direct path is the reference implementation for track/preference semantics.
- `resolve_stream_url`, `mpv_watch_args`, `mpv_queue_args`, and
  `attempt_watch` (`actions.rs`) currently pass only quality/clients; thread
  prefs through them or at least apply codec preference in `ytdl_format_prefs`.

### 4.5 Format picker vs simple quality list [P]

Recommended: **resolution-backed picker**, reusing one player response.

Data model:

```rust
#[derive(Debug, Clone)]
pub(crate) struct ResolvedMedia {
    pub video_formats: Vec<VideoFormat>, // all direct-URL video candidates
    pub audio_tracks: Vec<AudioTrack>,   // all tracks + formats
    pub captions: Vec<CaptionTrack>,
    pub user_agent: String,
    pub expires_in_seconds: Option<u64>,
    pub fetched_at: std::time::Instant,
    pub live_manifest: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum MediaChoice {
    AutoConfig, // let SelectionPrefs decide (default/config behavior)
    Video {
        video_itag: Option<u64>,
        video_url: String, // or lookup index into ResolvedMedia to avoid cloning URLs
        video_label: String,
        audio_track: Option<usize>,
        audio_itag: Option<u64>,
        audio_label: String,
        subtitle: Option<usize>,
    },
}

pub(crate) struct MediaPickerOption {
    pub label: String, // e.g. "1080p60 · H.264 · 5.6 Mbps · MP4"
    pub detail: String,// e.g. "Video 299 · Audio: English original · Opus 144 kbps"
    pub choice: MediaChoice,
}
```

- `ResolvedMedia::select(&SelectionPrefs) -> Result<DirectPlan, ResolveError>` /
  `plan_for_choice(&ResolvedMedia, &MediaChoice)` starts the proxy without a
  second player request. Fetch the player response **once** when opening the
  picker; cache it inside the screen/app for the duration of the screen (short
  expiry check before launch; if expired, tell the user and resolve again).
- Picker rows built from actual `video_formats` (sorted height desc, fps desc,
  codec order/by bitrate; include muxed entries marked `muxed`) plus a first
  `Auto (config)` row. Each row shows height/`qualityLabel`, fps, codec,
  bitrate (kbps/Mbps), container, itag (small/debug), and audio context. If
  multiple audio tracks exist, provide a second section or `Tab`/left-right
  selector for audio tracks; default is the config-selected track, and each
  row's detail shows the currently selected audio track/format. If only one
  audio track, show its summary in the header/footer.
- Existing static `quality_options()` can remain as a fallback menu or be
  replaced by `Auto` + resolved formats; keep `best`/numeric height strings
  accepted by `resolve_direct_stream` for config/Play All/queue/back-compat.
  Do not remove `VIDEO_QUALITY` height-cap behavior.
- Key handling (`handle_quality_select`, `events/mod.rs:460`) should change from
  passing `qs.options[qs.selected].clone()` to `MediaChoice`; selecting a
  format starts playback/download with the cached `ResolvedMedia`/
  `DirectPlan`. Add scrolling/offset for >10 rows using `ListState` or manual
  offset because the current renderer at `ui/actions.rs:108` draws all items
  without scrolling.
- Downloads: either apply the same picker via a new action (e.g.
  `Download (Select Format)`) or keep current `Download` on
  `VIDEO_QUALITY`/config and note the picker is playback-focused. Recommended
  minimal: add a download mode to the same picker screen, pass selected
  `MediaChoice`/prefs into `download::download`, and make direct download
  honor `AUDIO_TRACK`/codec prefs. Play All/queue stay config-driven
  (`SelectionPrefs` per item) with a fresh resolve per item.

UI/reporting tests:

- pure function `build_picker_options(&ResolvedMedia, &SelectionPrefs)`
  tested with a synthetic fixture for labels/order/no duplicate crashes/empty
  captions/one-vs-multi audio;
- selecting `AutoConfig` reproduces the config-based plan;
- selecting a specific video/audio row builds a `DirectPlan` whose URLs/itags
  match the row and does not issue another HTTP request (test with a pure
  function or mock resolver counter, not live YouTube).

---

## 5. Cross-cutting and failure behavior

### 5.1 Play All, queue, downloads, Play All sequence [P]/[V]

- Play All and queue in animated mode call `watch_videos_sequence` ->
  `watch_video` per item; `SelectionPrefs` from config should be constructed once
  and passed to each item. Do not reuse a previous item's URLs/`ResolvedMedia`.
  If a single item's subtitle fetch fails, continue to the next item; do not
  abort the sequence.
- Play All in non-animated mode still launches mpv with a playlist URL and
  yt-dlp (`mpv_watch_args`/`mpv_queue_args`); codec preference maps only to
  yt-dlp selector in that path, no direct multi-audio/subtitle support unless
  that path is converted to direct sequence.
- Downloads direct path uses `SelectionPrefs`; `Download All` is yt-dlp-only
  today and remains so (document limitation).
- Direct live passthrough (`stream.passthrough == true`): `audio_url` is None
  and no tracks/captions from format parsing; `attempt_watch_direct` should
  skip subtitle fetch and audio track selection gracefully (no extra requests,
  no `--sub-file`, no `--audio-file`), still pass the `--user-agent` for the
  manifest. If a live player response ever includes captions, it can be
  handled later; manifest subtitle tracks remain out of scope.

### 5.2 Failure non-fatality summary

| Failure | Expected behavior |
|---|---|
| No captions in player response | Play silently; no timedtext request. If `SUBTITLES` is explicit and non-off, optionally show one non-fatal info message. |
| timedtext 429 | No retry storm; skip subtitles; optional info status; playback continues. |
| timedtext 403/410/expired | One refresh only if already resolving; otherwise skip; playback continues. |
| PO-token-gated captions (`exp=xpe/xpv` or requires pot) | Skip subtitle track; playback continues. |
| Subtitle temp file missing/unreadable | mpv logs error, exits 0, video/audio play (verified); Vidi ignores subtitle open errors in startup scan/summary. |
| Requested `AUDIO_TRACK` language absent | Fall back to original/default track, mark fallback non-fatally; playback continues. |
| Requested `VIDEO_CODEC` absent | Follow §4.3 (prefer listed codec within top tier, unlisted fallback); never fail playback solely for preference miss. |
| All audio formats DRC/VB with flags false | Allow as last resort rather than failing playback; surface note in picker/log. |
| Audio stream failure | Keep existing hard failure/retry logic (`● Audio` check/StartupLogScan); do not relax it for multi-audio. |
| Subtitle failure via local HTTP proxy (if ever used) | Exclude subtitle paths from `StartupLogScan` retryable media failure; prefer temp file. |

### 5.3 Request budget and anti-bot hygiene

- Opening the format picker costs at most one `/player` request; starting
  playback from a picker choice reuses the cached `ResolvedMedia` (no second
  player POST). Normal Watch/queue costs one resolve (with existing retry
  policy). Subtitles cost at most one timedtext GET per playback, plus at most
  one refresh on 403/410 if a fresh response is available; no parallel
  language downloads. Respect observed 429 by not retrying timedtext across
  profiles and not hammering it.
- Preserve existing rules from docs 01–04: do not retry permanent bot checks;
  don't add JS/POT requirement; do not make extra homepage/session fetches just
  for subtitles or pickers.

---

## 6. Concrete touchpoints and implementation order

| Area | Files / symbols | Work |
|---|---|---|
| Config | `src/config.rs` `YoutubeConfig` (`:5-49`), `load_youtube_config` (`:331-406`), `write_default_youtube_config` (`:576-635`), tests | Add `video_codec`, `audio_codec`, `prefer_fps`, `audio_track`, `allow_drc`, `allow_voice_boost`, `subtitles`; parse/defaults/docs/tests. |
| Parser / model | `src/innertube.rs` `DirectStream` (`:41`), `VideoCandidate` (`:137`), `AudioCandidate` (`:147`), `consider_video` (`:438`), `audio_candidate` (`:471`), `parse_direct_stream` (`:518`), `resolve_direct_stream` (`:755`) | Add `VideoFormat`, `AudioTrack`/`AudioFormat`, `CaptionTrack`, `SelectionPrefs`, pref parsers, parsers for all formats/captions, selectors, keep all candidates; add `ResolvedMedia`/picker helper; unit tests with fixtures (no network). Preserve `parse_direct_stream` behavior for `auto`/existing defaults or update tests explicitly. |
| Subtitles module | new `src/subtitles.rs` (or `src/innertube.rs` helper section) | `select_caption_track`, `timedtext` URL/fetch, VTT validation, expiry, cache, temp write/cleanup, error enum; tests. |
| mpv args | `src/player.rs` `mpv_direct_watch_args` (`:873`), `ytdl_format` (`:793`), `StartupLogScan` (`:645`), `playback_error_summary`/retry predicates | Add optional subtitle args (`--sub-file`, `--sub-auto=no`, maybe `--sid=1`); codec-aware yt-dlp selector; ignore subtitle open errors in scan/summary if needed; tests. |
| Watch/actions | `src/events/actions.rs` `attempt_watch_direct` (`:53-131`), `watch_video` (`:133`), `handle_quality_select` (`:342`), `video_action_execute` (`:400+`) | Build `SelectionPrefs`; fetch/write/clean subtitle around launch; pass prefs to resolve/download; resolve once for picker and cache `ResolvedMedia`; handle `MediaChoice`; non-fatal warnings; Play All/queue prefs. |
| Screens/UI | `src/app.rs` `QualitySelectScreen` (`:209`), `quality_options` (`:613`); `src/ui/actions.rs` `render_quality_select` (`:108`); `src/ui/mod.rs:340`; `src/events/mod.rs:460` | Replace/augment static options with resolved format/audio choices; scrolling; labels; optional track picker; download picker mode; tests for option builder. |
| Proxy/download | `src/stream_proxy.rs` `StreamProxy`/`Sources` (`:17-48, 162`); `src/download.rs` `download` (`:66`), `output_extension` (`:29`) | Keep single `/audio` for Option A; optionally add per-track routes/lazy sources for Option B. Pass prefs/selection into download; keep content-type extension logic and optional subtitle embedding notes. |
| Docs/readme | `README.md`, `docs/innertube-research/` | Config table + playback section (subtitles/audio/codec/quality picker; defaults and user-local codec examples); no laptop-specific defaults. |

Suggested PR-sized sequence:

1. **Config + prefs + parser model** (no behavior change in `auto`):
   `SelectionPrefs`, parse all video/audio/caption metadata, retain tracks,
   DRC/VB flags, `AUDIO_TRACK`, codec selection, tests with existing fixtures
   asserting unchanged auto selection.
2. **Subtitles direct playback**: parse captions, config grammar, one-track
   fetch + temp file + mpv args + cleanup + nonfatal tests.
3. **Audio track selection + downloads**: `AudioTrack` selection/config, direct
   download prefs, container tests; proxy unchanged unless Option B is chosen.
4. **Format picker UI**: resolve once, `ResolvedMedia`/`MediaChoice`, scrollable
   rows showing actual formats and audio context; yt-dlp selector mapping and
   docs.

---

## 7. Open questions / verification checklist before coding further

1. **Multi-audio live shape**: no multi-audio player response was present in
   saved artifacts. Before relying on exact `audioTrack` fields, obtain one
   real multi-audio/dubbed video response (prefer using an existing session and
   save to `/tmp/opencode/media-ui/`; do not probe repeatedly). Confirm:
   whether `audioTrack.id` always has a `.` suffix, whether `languageCode` can
   appear elsewhere, whether `audioTracks[].captionTrackIndices` aligns, and
   whether original/default flags match `displayName`.
2. **Translated timedtext**: `tlang` was not verified (429 on the only attempt).
   Keep auto-translation disabled by default; if implemented, test separately
   later with a single request and treat failure as non-fatal.
3. **Empty timedtext 200**: not observed; verify whether missing/unsupported
   tracks return empty body/HTTP error before deciding if `fmt=srt` fallback is
   worthwhile.
4. **Expired subtitle URL behavior**: `expire` observed ~6 h; 403/410 on expiry
   not waited out. Verify refresh path with a controlled stale/cached URL.
5. **mpv subtitle selection with multiple files**: `--slang` did not select
   external `--sub-file` tracks without language metadata; either attach only
   one selected track (recommended) or verify explicit `--sid` numbering if
   multi-file support is added. Check whether any user `mpv.conf` `sid=no` /
   `sub-auto` overrides need extra CLI args (CLI wins in tested mpv 0.42).
6. **ffmpeg Opus-in-MP4**: n9.1 copied H.264+Opus into MP4, but compatibility
   with older ffmpeg builds is not universal; retain `mkv` for mixed or document
   minimum ffmpeg behavior.
7. **yt-dlp fallback parity**: yt-dlp selector mapping for explicit video
   codec/track/subtitles is best-effort and not equivalent to direct tiering;
   decide whether to extend yt-dlp args in the same PR or document limitations.

---

## Appendix — local verification artifacts (temp only)

`/tmp/opencode/media-ui/` (not part of the repository; safe to delete):

- `manual_vtt.out`, `asr_vtt.out`, `manual_srt.out`, `manual_json3.out` — the
  four successful timedtext responses (4263 / 14807 / 4401 / 8325 bytes).
- `video.mp4`, `audio.webm`, `audio2.webm`, `audio.m4a`, `en.vtt`, `es.vtt`,
  `en.srt` — synthetic media/subtitle files for mpv/ffmpeg tests.
- `sub_vtt.log`, `sub_srt.log`, `sub_missing.log`, `sub_multi.log`,
  `sub_sid2.log`, `sub_only_es.log`, `remote_sub.log`, `sub_requests.log` —
  mpv subtitle loading/language/URL tests.
- `audio_two.log`, `audio_select.log`, `audio_aid3.log` — repeated
  `--audio-file` / `--aid` behavior.
- `mix_mp4v_opus.mkv`, `mix_mp4v_opus.mp4`, `mix_mp4v_aac.mp4`,
  `sub_mkv.mkv`, `sub_mp4.mp4` — ffmpeg container/subtitle mux tests.
- Saved player fixture used read-only:
  `/tmp/opencode/parity/player_vod_dQw4w9WgXcQ_VISIONOS.json` (captionTracks,
  audioTracks, expire fields).
- Local yt-dlp source inspected read-only:
  `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_video.py`,
  `_base.py` (audioTrack language/ranking, SUBS PO-token policy, subtitle
  translation comments).

No repository source or git state was modified in this pass.
