# 16 — Player response and `streamingData` parsing: an ironclad audit for Vidi's direct resolver

Research date: **2026-12-20**  
Scope: Vidi current working tree (`src/innertube.rs`, `src/download.rs`, `src/sponsorblock.rs`, `src/stream_proxy.rs`, `src/events/actions.rs`).  
Status: **research + documentation only**. No source file, git state, commit or branch was changed. No live YouTube request was made; all inspection used the local installed `yt-dlp 2026.12.12` Python package under `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/`, previously saved sanitized player-response fixtures under `/tmp/opencode/formats/responses/` and `/tmp/opencode/clients/`, and docs 01–14. Synthetic test fixtures created for this document live under `/tmp/opencode/it-formats/fixtures/`.

Legend used throughout:

- **[V]** — verified directly in the current Vidi source, local installed tooling, or saved local fixtures.
- **[R]** — reference behavior from installed `yt-dlp 2026.12.12`, Grayjay notes in docs 01/02, or prior research docs 01–14.
- **[P]** — proposal / implementation-ready design; not implemented.
- **[?]** — not verifiable from local artifacts; needs a carefully budgeted future live observation or test.

> **Scope warning:** The working tree moved after some earlier docs were written. In particular, docs 09 §3.1 describes a four-predicate `response_is_live` (`isLive`, `isLiveContent`, `isLiveNow`, `liveStreamability`), while the current tree at `src/innertube.rs:750-758` has **only two** predicates (`videoDetails.isLive` and `microformat...isLiveNow`). Likewise docs 07 described an older `DirectStream` shape; current `DirectStream` at `src/innertube.rs:40-50` has no audio-track/caption/expiry/duration metadata. All current-state claims below were re-read from the current files.

---

## 0. Executive summary

### 0.1 What the current parser does [V]

1. `fetch_player_session()` (`innertube.rs:320-371`) loads `https://www.youtube.com/` once and caches `api_key`, `visitor_data`, `sts`, `cookies` for `SESSION_TTL = 300s`. `resolve_direct_stream()` (`:760-842`) tries three hard-coded profiles in order: `VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER` (`:109-134`).
2. `fetch_player_data()` (`:657-722`) POSTs `/youtubei/v1/player?...&prettyPrint=false&id=<id>`, checks `videoDetails.videoId` only if the field is a string (`:792-801`), and maps HTTP status as `429 => RateLimited`, `401|403 => StaleSession`, **everything else non-2xx => `ClientRejected`** (`:701-712`), including 5xx. Response JSON is read by `resp.json()` with **no body-size limit** (`:713-721`) and any JSON/body error becomes `Transient`.
3. `resolve_direct_stream()` handles a live-looking response before checking `playabilityStatus` (`:803-811`); if there is no usable HLS/DASH manifest it returns `NoFormats` (“live streams are not supported…”). Otherwise it calls `parse_direct_stream()` (`:527-613`), and on `NoFormats` falls back to `manifest_direct_stream()` (`:724-748`).
4. `parse_direct_stream()` checks only `playabilityStatus.status == "OK"` (`:532-552`). Any non-OK status maps to:
   - `LOGIN_REQUIRED` + lowercased `playabilityStatus.reason` contains `"not a bot"` → `BotCheck`
   - `LOGIN_REQUIRED` otherwise → `LoginRequired`
   - `AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED` → `AgeGate`
   - everything else → `Unplayable`
5. Formats come from `streamingData.adaptiveFormats` and `streamingData.formats` clones (`:553-562`). A format is usable only if:
   - `mimeType` starts with the case-sensitive literal `"video/"` or `"audio/"`,
   - `drmFamilies` is absent or an empty **array**,
   - a non-empty string `url` is present (`format_direct_url`, `:409-422`).
   `signatureCipher`/`cipher`, `protocol`, `type`, `targetDurationSec`, `licenseInfos`, `serverAbrStreamingUrl` are not modelled.
6. Video ranking is lexicographic `(nominal_height, fps, bitrate)` (`:447-478`), where `nominal_height = min(width,height)` if both positive else `height` else leading digits of `qualityLabel` (`:424-445`). `bitrate` is `bitrate` first, then `averageBitrate` (`:401-407`). The requested quality is only a leading-digit height cap (`:373-380`); empty/`"best"` means no cap.
7. Audio candidates come only from `adaptiveFormats`, ranking `(track_rank, clean_rank, stereo_rank, bitrate)` (`:480-525`):
   - `audioTrack.displayName` containing `"descriptive"` → track rank 0;
   - containing `"original"` → 3;
   - `audioIsDefault` true → 2 (but missing `audioIsDefault` defaults to **true**, even when `audioTrack` exists);
   - otherwise 1;
   - `!isDrc && !isVb` → clean_rank 1 else 0;
   - `audioChannels == 0 || <= 2` → stereo_rank 1 else 0;
   - bitrate tie-break.
   `audioTrack.id`, language, `audioQuality`, `audioSampleRate`, `audioChannels` value (only <=2 test), `highReplication`, container/codecs are ignored.
8. Adaptive pair wins if both adaptive video and adaptive audio exist. Otherwise any muxed `formats` video wins (`:585-608`), with `audio_url = None`. If adaptive video exists but adaptive audio does not, the current muxed fallback **drops the better adaptive video** and plays the 360p muxed format instead.
9. `DirectStream` carries only selected URLs, base content types, optional lengths, user agent and `passthrough` (`:41-50`). `download()` rejects `passthrough` with `"direct download does not support live or manifest streams"` (`download.rs:131-133`), builds ffmpeg inputs from proxy URLs, maps container extension via base content types (`download.rs:43-61`), and never sees format/track/codec/duration metadata. `sponsorblock.rs` has no video duration and does no duration validation/clamping.

### 0.2 Highest-impact defects and missing coverage [V]

| # | Defect / gap | Evidence | Consequence |
|---:|---|---|---|
| 1 | No JSON body-size cap; `.json()` unbounded | `innertube.rs:713-721` | Huge/malicious or upstream error response can allocate unbounded memory; parse error mislabeled `Transient` |
| 2 | HTTP 5xx/408 mapped to `ClientRejected`; 403 always `StaleSession` | `:701-712` | Transient server failures don't retry; `PERMISSION_DENIED` 403 triggers a pointless session refresh + all-profile retry loop |
| 3 | Tight all-profile retry loop; refresh retries all profiles | `:772-835` | Bot check/unavailable can cost up to 6 `/player` calls; `last_error` is overwritten by last profile (loses primary error) |
| 4 | `response_is_live` ignores `isUpcoming`, `isPostLiveDvr`, `LIVE_STREAM_OFFLINE`, `liveStreamability`; `LIVE_STREAM_OFFLINE` gets generic classification | `:750-758`, `:803-818` | Upcoming/premiere/offline collides with live/NoFormats; no scheduled-time/upcoming UX; live with no manifest returns misleading “live streams not supported yet” |
| 5 | Playability reason only read from top-level `reason`; no `errorScreen` extraction | `:532-551` | Errors whose text is in `playerErrorMessageRenderer`/`playerInterstitialRenderer` show “unknown reason”; age/geo/private/membership/community/removal not classified |
| 6 | `drmFamilies` checked only as non-empty array | `:410-417` | Malformed truthy `drmFamilies` (`"WIDEVINE"`, object) is treated as non-DRM; `licenseInfos` ignored |
| 7 | `signatureCipher`/`cipher` ignored without classification | `:409-422` | Cipher-only responses look identical to SABR-only/empty; no diagnostics for fallback decision |
| 8 | Adaptive video with no adaptive audio discards the better adaptive video and falls back to muxed | `:585-608` | Muxed 360p selected even when 1080p adaptive video exists; muxed bitrate includes audio but is never compared with adaptive video properly |
| 9 | No codec/container/language/sample-rate/quality-tier handling; ranking uses raw `bitrate` not `averageBitrate` preference | `:382-525` | Picks H.264/VP9 by bitrate accident, ignores `audioTrack.id`, picks default dub over original, ignores unknown codec ordering; no configurable hardware-safe policy |
| 10 | `audioIsDefault` defaults true even when `audioTrack` is present | `:494-497` | Missing field in multi-track response is treated as default; wrong track preference; absent `audioTrack` and present-but-missing-flag not distinguished |
| 11 | No duration, damaged-format, OTF/live-adaptive filtering, or `expiresInSeconds` capture | whole parser | Damaged formats can win; `targetDurationSec`/OTF live fragments may be selected for VOD; no URL expiry metadata for refresh/cache |
| 12 | `manifest_direct_stream` accepts any non-empty string, skips URL validation, HLS invalid blocks DASH fallback | `:724-748` | `javascript:`/whitespace/HTTP/private URLs pass into mpv; a malformed HLS manifest prevents trying a valid DASH manifest |
| 13 | `DirectStream` has no duration/track/codec/expiry/candidate list; `Debug` prints full URLs | `:40-50` | SponsorBlock/download cannot validate duration; no picker/fallback ladder; accidental `{:?}` logs signed URLs/IP/expiry |
| 14 | `format_content_type`/MIME checks case-sensitive; MIME codecs discarded | `:382-392`, `:452`, `:481` | `VIDEO/MP4` or future case variance ignored; codec policy impossible |
| 15 | No validation/sanitization of reason/status text; no limits on huge strings/counts | `:537-551`, arrays cloned `:553-562` | Hostile/large reason/status rendered in UI/logs; memory amplification from cloned full arrays |
| 16 | `videoDetails.videoId` mismatch check skipped if field absent/non-string | `:792-801` | Wrong-video response with missing/odd `videoId` can be accepted; a mismatched response is only `ClientRejected` per profile |

### 0.3 Ironclad parser invariants [P]

A hardened parser should guarantee:

1. **Bounded work**: response bytes, number of formats/captions/tracks, URL/string lengths, and numeric ranges are capped before any allocation or lowercasing.
2. **No panic on any JSON**: all access through checked helpers; no unchecked indexing/slicing; no `unwrap` on wire data; numeric conversions reject negative/overflow/non-finite rather than casting/wrapping.
3. **Partial resilience**: malformed optional sections or individual format rows are skipped with diagnostic counters; a valid `playabilityStatus: OK` response with one weird format should still play another format.
4. **Lossless classification**: every response ends in either a `DirectStream` or a typed `ResolveError` whose kind, retry policy, and sanitized user message are deterministic from documented signals.
5. **No secrets in errors/logs**: never include `url`, `signatureCipher`, `cipher`, `baseUrl`, cookies, `api_key`, `visitor_data`, raw response bodies, or query strings in `Display`/`Debug`/logs. Only stable error codes, counters, status/reason text sanitized and truncated.
6. **Quality preservation**: never reduce height/fps, switch to muxed, pick DRC/VB, or pick a default dub/descriptive track merely to satisfy codec/container/audio preferences; keep ordered candidates for fallback/retry/picker; strict cap behavior is explicit and configurable.
7. **No machine-specific defaults**: codec/hardware-decode preferences are config only; public defaults stay device-agnostic (`docs 04 §4.2`).

---

## 1. Current code map and exact behavior [V]

### 1.1 `src/innertube.rs` — direct resolver surface

| Symbol | Current lines | Current behavior / notes |
|---|---:|---|
| `DirectStream` | 40–50 | `video_url: String`, `audio_url: Option<String>`, `video_content_type: String`, `audio_content_type: Option<String>`, `video_length: Option<u64>`, `audio_length: Option<u64>`, `user_agent: String`, `passthrough: bool`. Derived `Debug` (leaks URLs if formatted). |
| `ResolveErrorKind` | 52–63 | `BotCheck, LoginRequired, AgeGate, Unplayable, RateLimited, NoFormats, ClientRejected, StaleSession, Transient`. Copy+Eq; no Geo/Private/Members/Upcoming/PostLive/DRM/SABR/InvalidResponse/ContentCheck/Captcha. |
| `ResolveError` | 65–91 | `kind`, `message`; `refreshable()` true only `StaleSession | Transient`. No `Retry-After`, cooldown, fallback policy, source chain. |
| `ClientProfile` / `DIRECT_PROFILES` | 95–134 | `VISIONOS` (version 1.02, number 101, Safari UA), `ANDROID_VR` (1.65.10, 28, Quest UA), `IOS_PRODUCER` (0.147.945, 92, app UA). `resolve_direct_stream` order is this array. |
| `VideoCandidate` / `AudioCandidate` | 136–152 | Minimal; video `(height, fps, bitrate)`, audio `rank: (u8,u8,u8,u64)`. |
| `direct_http_client` | 154–164 | Connect 10s, read 15s, total 20s. No redirect policy or size limit. |
| `height_limit` | 373–380 | Trim; empty/`best` (case-insensitive) → `None`; else leading ASCII digits parsed as `u64`; no digits or overflow → `None` (unintentionally unlimited). `"0"` → `Some(0)` and rejects all formats. |
| `format_content_type` | 382–392 | `mimeType` before first `;`, trimmed; default `application/octet-stream`. Does not lowercase; no validation. |
| `format_length` | 394–399 | `contentLength` as `u64` or string parsed `u64`; no trim, rejects negatives/floats; `Some(0)` possible. |
| `format_bitrate` | 401–407 | `bitrate` as u64, else `averageBitrate`; if `bitrate` present as `0` it wins over `averageBitrate`; no non-integer/string variants. |
| `format_direct_url` | 409–422 | Returns `None` if `drmFamilies` is non-empty array; else `url` non-empty string. Empty/whitespace URL accepted if non-empty; `signatureCipher`/`cipher` ignored; no scheme/host check. |
| `nominal_height` | 424–445 | `width > 0 && height > 0` → `min(width,height)`; else `height` if >0; else leading digits of `qualityLabel`. No `qualityOrdinal`/`quality` fallback; no dimension sanity cap. |
| `consider_video` | 447–478 | Requires `mimeType` string starting exactly `video/`; direct URL; `height <= limit` if limit; updates best if `(height,fps,bitrate)` strictly greater. Ties keep first. No adaptive-vs-muxed separation in comparator (separate calls). |
| `audio_candidate` | 480–525 | Requires `mimeType` starts exactly `audio/`; direct URL. Track rank: descriptive 0, original 3, `audioIsDefault` true 2 (missing defaults true), other 1. `clean_rank = !isDrc && !isVb`; `stereo_rank = channels==0||<=2`; bitrate from `format_bitrate`. Ignores `id`, language, quality, sample rate, codecs. |
| `parse_direct_stream` | 527–613 | Non-OK status handling as §0.1; clones full arrays; adaptive video/audio selected; adaptive pair returns; else muxed video returns; else `NoFormats`. Does not parse `licenseInfos`, `expiresInSeconds`, `drmFamilies` truthy non-array, manifests. |
| `fetch_player_data` | 657–722 | Request body with cpn/contentCheck/racyCheck/playbackContext/STS/referer; headers client name/version, UA, Accept-Language, Origin, visitor id, cookies scalar header (newline-free from collect_cookies but multiple Set-Cookie joined `; `). HTTP mapping in §0.1; body unbounded; JSON errors mapped `Transient`. |
| `manifest_direct_stream` | 724–748 | Picks non-empty `hlsManifestUrl` (content type `application/vnd.apple.mpegurl`) else non-empty `dashManifestUrl` (`application/dash+xml`); sets `passthrough=true`, no lengths/expiry/validation. |
| `response_is_live` | 750–758 | True iff `videoDetails.isLive == true` OR `microformat.playerMicroformatRenderer.liveBroadcastDetails.isLiveNow == true`. `isLiveContent`, `isUpcoming`, `isPostLiveDvr`, `liveStreamability` ignored. |
| `resolve_direct_stream` | 760–842 | Empty id → ClientRejected. Outer loop session attempt 0/1: homepage failure refreshes once after 150 ms. Each attempt tries all 3 profiles sequentially. Per profile: fetch, videoId mismatch check if present string, live branch, parse, manifest fallback on NoFormats. Any error stores `last_error` (overwrites prior) and sets `saw_refreshable`; after all profiles, if attempt 0 and any refreshable, refresh session + 150 ms + retry all profiles. No backoff/jitter; BotCheck/Age/etc. still hit all 3 profiles once. |
| Existing tests | 1653–2163 | Includes parse selection, bot reason, DRC/VB preference, muxed fallback, vertical cap, thumbnails/renderers/continuations; direct tests at 1673–1724 and 1990–2026. |

### 1.2 Downstream consumers [V]

- `src/stream_proxy.rs`: `StreamProxy::start` reads `video_url/audio_url/video_content_type/audio_content_type/video_length/audio_length/user_agent` (`:264-330`). `source_for` validates URL via `validate_upstream_url` (`:122-137`: scheme http/https, no userinfo, no literal private/loopback host) then either trusts `Some(total>0)` or probes Range for total/content type. `DirectStream` is also debug-formattable; no expiry/refresh fields. `format_length` returning `Some(0)` still probes because `total > 0` guard, but semantically should be `None`.
- `src/download.rs`: `download()` extracts ID, calls `resolve_direct_stream(video_id, if audio_only {"best"} else quality)`, rejects `stream.passthrough` after resolution (`:131-133`), starts proxy, derives extension via `output_extension` (`:43-61`: lowercase base types; mp4 only if both mp4; webm if both webm; else mkv; muxed one type decides). Audio-only uses `proxy.audio_url.unwrap_or(video_url)` with ffmpeg `-vn -c:a libmp3lame -b:a 192k`; video uses `-c copy` with map `0:v:0/1:a:0` or `0:v:0/0:a:0?`. No SponsorBlock call.
- `src/sponsorblock.rs`: `fetch_segments` GET `/api/skipSegments?videoID=...&categories=...&actionTypes=["skip","poi","chapter"]`; `parse_segments` (`:83-138`) requires finite start/end, start>=0,end>0, maps start `<=1` to 0, POI adds 1s, rejects end<=start; no duration/`videoDuration` validation, no merge, no action/category split beyond skipping unknown action. `chapters_metadata` (`:140-155`) writes FFmetadata with unescaped title; `actions.rs` fetches SponsorBlock even for `passthrough` streams (`docs 09 §3.2`).
- `src/events/actions.rs`: `watch_video` tries direct up to twice on retryable logs, then yt-dlp; direct errors are stringified and only last error surfaced.

### 1.3 Local fixture facts used to validate the design [V]

Local saved responses (`/tmp/opencode/formats/responses/*.json`, `/tmp/opencode/clients/player-*.json`, `/tmp/opencode/success_resp.json`) show:

- VOD `playabilityStatus` shapes include only `{status:"OK", playableInEmbed:true}` (sometimes `miniplayer`, `audioOnlyPlayability`, `homeGroupPlayability`, `paygatedQualitiesMetadata`, `contextParams`).
- Bot-check `LOGIN_REQUIRED` payloads have top-level `reason` `"Sign in to confirm you’re not a bot"` (U+2019 curly apostrophe) and optional `errorScreen.playerErrorMessageRenderer` with `reason`/`subreason` `runs` arrays; TVHTML5 had `playerErrorCommandRenderer` + `authRequiredCommand`; `WEB`/`WEB_SAFARI` had `playerInterstitialRenderer.content.interstitialViewModel.{title,description}` with title `"Sign in to confirm you’re not a bot"` / description `"This helps protect our community"`; `ANDROID_VR`/`IOS_PRODUCER`/TV_SAMSUNG had only `{status, reason}`; `WEB_EMBEDDED` returned `ERROR` + `playerInterstitialRenderer` `"This video is unavailable"` / `"Error code: 152 - 18"`.
- `videoDetails` fields observed on VOD: `videoId`, `title` (absent on TVHTML5/TV_SAMSUNG in probe!), `lengthSeconds` **string** (`"635"`), `channelId`, `author` (absent on some), `shortDescription`, `keywords`, `viewCount` string, `isOwnerViewing`, `isCrawlable`, `allowRatings`, `isPrivate`, `isUnpluggedCorpus`, `isLiveContent` bool, `isTvfilmVideo`, `thumbnail`. `isLive`, `isUpcoming`, `isPostLiveDvr`, `isFamilySafe` were **not present** on observed VODs (so absence must mean unknown, not false).
- `microformat.playerMicroformatRenderer` present on WEB/WEB_SAFARI/MWEB, absent/empty on TVHTML5_SIMPLY; observed keys `availableCountries`, `canonicalUrl`, `category`, `description`, `embed`, `externalChannelId`, `externalVideoId`, `hasYpcMetadata`, `isFamilySafe`, `isShortsEligible`, `isUnlisted`, `lengthSeconds`, `likeCount`, `ownerChannelName`, `ownerProfileUrl`, `publishDate`, `thumbnail`, `title`, `uploadDate`, `viewCount`. `liveBroadcastDetails` absent on all saved successful VOD fixtures.
- `captions.playerCaptionsTracklistRenderer`: `captionTracks` entries observed with `baseUrl`, `name` (`runs` or `simpleText`), `vssId` (`.en`, `a.en` for ASR), `languageCode`, `kind: "asr"` for auto, `isTranslatable`, `trackName`; `audioTracks` observed `[{"captionTrackIndices":[0,2,1],"defaultCaptionTrackIndex":0,"hasDefaultTrack":true,"captionsInitialState":"..."}]`; `defaultAudioTrackIndex: 0`; `translationLanguages` large list of `{languageCode, languageName:{runs:[{text}]}}`. No multi-audio video fixture was available locally, so `format.audioTrack` shape remains **[R]** from yt-dlp, not live-observed.
- `storyboards.playerStoryboardSpecRenderer.spec` observed only in synthetic/historical shapes; yt-dlp parser `_extract_storyboard` (`_video.py:3949-3987`) splits pipe/`#`/`$L/$N/$M`, expects 8 `#` fields (`width,height,frame_count,cols,rows,?,N,sigh`), malformed entries are skipped with warning; not needed for playback.
- Format rows observed on VOD (321 rows across saved fixtures) have these JSON types:
  - `itag` int, `mimeType` str, `bitrate` int, `averageBitrate` int, `width`/`height` int, `fps` int, `quality`/`qualityLabel`/`qualityOrdinal` str, `contentLength` **str**, `approxDurationMs` **str**, `lastModified` **str**, `projectionType` str, `colorInfo` object, `initRange`/`indexRange` objects with string start/end, `url` str (only 133/321 rows; SABR-only clients omit), `highReplication` bool, `xtags` str, `isDrc`/`isVb` bool, `audioQuality` str, `audioSampleRate` **str** (`"44100"`, `"48000"`, `"22050"`), `audioChannels` int, `loudnessDb` float, `trackAbsoluteLoudnessLkfs` float, `appliedDrcTargetCenterForBackgroundDb` float, `appliedVocalsGainFactor` float, `vocalsBackgroundLoudnessDifferenceDb` float. No `protocol`, `type`, `targetDurationSec`, `stereoLayout`, `spatialAudioType`, `drmFamilies`, `licenseInfos`, `audioTrack`, `signatureCipher`/`cipher`, `playerAds`/`adPlacements` were observed in the saved VOD fixtures — their parsing rules below are **[R]**/**[?]**, not live-confirmed here.
  - `streamingData` scalars observed: `expiresInSeconds` **string** `"21540"`, `hlsManifestUrl` string (VISIONOS), `dashManifestUrl` absent in VOD probes, `serverAbrStreamingUrl` string (VISIONOS/TVHTML5/ANDROID/WEB/WEB_SAFARI), `aspectRatio` number, `metadataFormats` array of empty objects (`[{}]`) on ANDROID. Top-level `playerConfig`/`adBreakHeartbeatParams` etc. are present but not needed for direct playback.
- `formats` muxed itag 18 observed with `url`, video+audio codecs, width/height 640×360, fps 30, `audioQuality`, `audioSampleRate` string, `audioChannels` 2, no `contentLength` in TVHTML5_SIMPLY/TV_SAMSUNG/MWEB, `approxDurationMs` string. `adaptiveFormats` audio included DRC duplicates (`isDrc:true`, e.g. 251 normal 144306 vs DRC 144327 bps; 140 normal 130992 vs VB 131018 bps).
- `resolve_direct_stream` has been observed to hit `LOGIN_REQUIRED` across most profiles (`VISIONOS`/`IOS_PRODUCER`/TV/etc.) while `VISIONOS`/`TVHTML5_SIMPLY` succeeded on another video/session (docs 01/02/04); policy volatility is the norm.

---

## 2. Playability, error-screen, and multi-client failure model

### 2.1 Complete `playabilityStatus` field reference

All paths are under `playabilityStatus` unless noted. Types shown as observed [V] or yt-dlp reference [R].

| Field / path | Type / observed example | Meaning & parsing rule |
|---|---|---|
| `status` | string, e.g. `"OK"`, `"LOGIN_REQUIRED"`, `"AGE_CHECK_REQUIRED"`, `"AGE_VERIFICATION_REQUIRED"`, `"UNPLAYABLE"`, `"ERROR"`, `"LIVE_STREAM_OFFLINE"`, `"CONTENT_CHECK_REQUIRED"` | Required. Trim/normalize only for comparison; preserve a length-capped safe copy for diagnostics. Reject non-string/missing → `InvalidResponse` or `Unplayable` with safe message. Treat unknown values with reason-based classification, never panic. |
| `reason` | string; observed `"Sign in to confirm you’re not a bot"`, `"This video is unavailable"`; some responses omit and put text only in `errorScreen` | Primary user-visible reason. Accept string or `text_of` object (`simpleText`/`runs`) for schema drift. Sanitize + cap 512 chars. |
| `subreason` | string or Text object [R] | Secondary explanation; combine for classification/messages (yt-dlp reads it from `playerErrorMessageRenderer`). |
| `errorScreen.playerErrorMessageRenderer.reason` | Text object `{runs:[{text}]}` (observed LOGIN_REQUIRED; sometimes `simpleText`) | Fallback reason if top-level `reason` absent; yt-dlp `_get_text(pemr,'reason')`. |
| `errorScreen.playerErrorMessageRenderer.subreason` | Text object with `runs` (observed `"This helps protect our community."` + `"Learn more"` link) | Additional classification/message text. Do not include URLs from `navigationEndpoint`; only extract text. |
| `errorScreen.playerErrorMessageRenderer.thumbnail` | object | Ignore safely. |
| `errorScreen.playerInterstitialRenderer.content.interstitialViewModel.title.content` | string `"Sign in to confirm you’re not a bot"` / `"This video is unavailable"` [V] | Fallback title text; yt-dlp uses title as reason. |
| `...interstitialViewModel.description.content` | string `"This helps protect our community"` / `"Error code: 152 - 18"` [V] | Fallback subreason; useful for bot/community/error code detection. |
| `...primaryButton` / `secondaryButton` | objects with `command`/`urlEndpoint` | Ignore (never follow). |
| `errorScreen.playerCaptchaViewModel` | object [R]; yt-dlp `get_first(playability_statuses, ('errorScreen','playerCaptchaViewModel',{dict}))` | Presence means YouTube requires a captcha challenge; classify `Captcha`/BotCheck, no retry loop. |
| `errorScreen.playerErrorCommandRenderer.command.authRequiredCommand` | object observed on TVHTML5 LOGIN_REQUIRED [V] | Indicates sign-in identity action; classify LoginRequired/BotCheck based on reason; ignore command payload. |
| `errorScreen.playerLegacyDesktopYpcTrailerRenderer.trailerVideoId` | string [R] | yt-dlp follows trailer video ID; for direct playback classify `Unplayable`/optional `Trailer` with message; never redirect automatically without user request. |
| `desktopLegacyAgeGateReason` | any truthy number/string [R] | yt-dlp `_is_agegated` checks truthiness before status; classify `AgeGate`. |
| `playableInEmbed` | bool `true`/`false` [V] | Diagnostic/fallback hint; `false` means embed clients unlikely to bypass; don't let it alone reject a normal OK response. |
| `liveStreamability` | object `{liveStreamabilityRenderer:{...}}` [V?/R] | Presence on `LIVE_STREAM_OFFLINE`/scheduled state; **not** sufficient to prove currently live (docs 09 §3.2). Only use alongside status/live flags; parse scheduled time safely. |
| `homeGroupPlayability.unplayableHomeGroupTypes` | array strings observed TVHTML5_SIMPLY [V] | Diagnostic only; ignore for playback. |
| `paygatedQualitiesMetadata` | object observed TVHTML5_SIMPLY [V] | Diagnostic only; don't assume missing paid quality is unavailable. |
| `contextParams` / `audioOnlyPlayability` / `miniplayer` / `offlineability` | objects observed [V] | Ignore safely; do not traverse unbounded. |

### 2.2 `videoDetails`, `microformat`, `captions`, `storyboards` fields

#### `videoDetails`

| Field | Observed/expected type | Parsing rule & use |
|---|---|---|
| `videoId` | string; observed `"aqz-KE-bpKQ"` | If present and string and != requested ID → invalid/client mismatch; if present non-string → invalid response or ignore? **[P]** reject non-string non-null to avoid accepting wrong payload; missing accepted as today (yt-dlp `_invalid_player_response`: missing returns falsy/None accepted, mismatch returns ID). |
| `title` | string; absent on TVHTML5/TV_SAMSUNG probe | Optional; text cap; fallback to microformat `title` then “(no title)”. |
| `lengthSeconds` | string `"635"` (also number in type-drift tests) | Parse non-negative finite seconds; `0`/negative/invalid → `None`; cap to sane max (e.g. 10 years). Used for damaged-format detection, SponsorBlock chapters, progress. Fallback microformat `lengthSeconds`. |
| `isLive` | optional bool (absent on VOD fixtures; may be null/string in drift) | `Option<bool>`; `true` → active live; explicit `false` should only be used carefully with `isLiveNow` per §2.4. |
| `isLiveContent` | bool; observed `false` | True for live/has-been-live content; **not** sufficient for currently live (post-live/archived VOD). |
| `isLiveNow` | optional bool | Schema variant possibly under videoDetails or microformat; support both, prefer microformat exact path for observed shape. |
| `isUpcoming` | optional bool [R] | Scheduled/upcoming marker. |
| `isPostLiveDvr` | optional bool [R] | Post-live DVR/processing marker; yt-dlp prioritizes `post_live` first. |
| `isPrivate` | bool; observed false | If true with non-OK status, `Private`; if true with OK formats maybe warn but allow? yt-dlp treats actual private as LOGIN_REQUIRED/UNPLAYABLE; prefer status classification, preserve. |
| `channelId` | string observed | Metadata; cap; optional fallback for channel URL. |
| `author` | string observed (absent on TVHTML5) | Metadata; fallback microformat `ownerChannelName`. |
| `shortDescription` | string observed | Optional metadata, cap 16 KiB; not used for playback. |
| `keywords` | array of strings observed | Optional, cap count/length; ignore malformed items. |
| `viewCount` | string `"23710488"` observed | Parse u64 optional; cap; not used for playback. |
| `thumbnail` | object `{thumbnails:[...]}` observed | Not needed by direct resolver; ignore/cap; never fail playback on malformed thumbnail. |
| `isFamilySafe` | optional bool (not seen in raw videoDetails; seen in microformat) | Made-for-kids hint; absent = unknown, false = likely restricted/kids; don't equate false alone with unplayable without status. |
| `isUnpluggedCorpus`/`isTvfilmVideo`/`isOwnerViewing`/`isCrawlable`/`allowRatings` | bool observed | Preserve/ignore; optional diagnostics. No effect on direct selection. |

#### `microformat.playerMicroformatRenderer`

| Field | Observed/expected | Rule |
|---|---|---|
| object presence | present on WEB/WEB_SAFARI/MWEB; absent on TVHTML5_SIMPLY [V] | Always optional; fallback metadata to `videoDetails`; never require for OK. |
| `lengthSeconds` | string `"635"` | Fallback duration if `videoDetails` missing/invalid; same validation. |
| `title` | string or text object observed (`title` string? fixture shows maybe text; support both) | Metadata fallback only. |
| `isFamilySafe` | bool observed `true` | If explicitly `false`, made-for-kids/unfamily-safe hint; don't by itself make client-specific refusal permanent. |
| `isUnlisted` | bool observed false | Diagnostic; unlisted is playable. |
| `isShortsEligible` | bool observed false | Metadata; no playback effect. |
| `availableCountries` | array strings observed (~200 country codes) [V] | Parse unique uppercase 2-letter codes, cap 300 items; show in geo-restricted messages if useful; huge/odd entries ignored. |
| `liveBroadcastDetails` | object [R]/[?] | `isLiveNow` bool; `startTimestamp`/`endTimestamp` ISO-8601 strings (yt-dlp parses with `parse_iso8601`); optional `title`. Parse timestamps safely, cap length, no panic on invalid. Used with `isLive`/`isUpcoming`/status per §2.4. |
| `uploadDate`, `publishDate` | strings observed ISO lengths ~25 | Metadata only; cap. |
| `ownerChannelName`, `externalChannelId`, `category`, `description`, `canonicalUrl`, `embed`, `thumbnail`, `likeCount`, `viewCount` | optional varied | Preserve tiny subset; ignore rest safely. |

#### `captions.playerCaptionsTracklistRenderer`

| Field | Observed/expected | Rule |
|---|---|---|
| `captionTracks` | array [V] | Max 512; non-object entries skipped. Each: `baseUrl` (signed string; validate https; length cap; never log/emit in errors), `name` (Text object), `languageCode` (string), `kind` (`"asr"` or absent), `vssId` (`.en`/`a.en`), `isTranslatable` bool, `trackName` string. Missing `baseUrl`/`languageCode` → skip track; no playback failure. |
| `audioTracks` | array observed; each `{captionTrackIndices:[...], defaultCaptionTrackIndex, hasDefaultTrack, captionsInitialState}` | Map caption indices per audio track; max 64 tracks/indices; optional fallback hint for language labels when format `audioTrack` omitted. |
| `defaultAudioTrackIndex` | int observed 0 | Optional index into `audioTracks`; bounds-checked, never index blindly. |
| `translationLanguages` | array `{languageCode, languageName}` observed large | Optional metadata; cap 512; parse text safely; don't fetch translations automatically. |
| absence/malformed | absent on bot-check/error responses [V] | Captions always optional; skip, never fail stream. |

#### `storyboards.playerStoryboardSpecRenderer.spec`

yt-dlp `_extract_storyboard` (`_video.py:3949-3987`) splits on `|` and `#`, parses width/height/frame_count/cols/rows/`$N`/sigh, warns on malformed entries, and treats storyboards as non-playback formats. Vidi does not render storyboards; parse only as safe optional metadata if needed, cap spec length (e.g. 16 KiB), validate integers/counts, skip malformed entries, never fail direct resolution. `$L`/`$N`/`$M` placeholders and `sigh` must not be fetched during player parsing.

### 2.3 Reason extraction and classification algorithm [P]

#### Reason extraction priority

Collect a small `PlayabilitySignals` struct from the response:

```rust
struct PlayabilitySignals {
    status: Option<String>,          // capped raw status
    reason: Option<String>,          // top-level reason (text_of-compatible)
    error_reason: Option<String>,    // playerErrorMessageRenderer.reason
    subreason: Option<String>,       // playerErrorMessageRenderer.subreason
    interstitial_title: Option<String>,
    interstitial_description: Option<String>,
    has_captcha_view: bool,
    desktop_legacy_age_gate: bool,
    has_live_streamability: bool,
    trailer_video_id: Option<String>,
    playable_in_embed: Option<bool>,
}
```

Extraction:

1. `playabilityStatus` must be an object; if missing/wrong type → `InvalidResponse`/`Unplayable` with safe `"YouTube response has no playabilityStatus"` (do not try to parse formats blindly; some error payloads omit it).
2. `status` = `str_field(playability, "status")` if present; trim; cap 64; if contains only `[A-Za-z0-9_]` compare uppercase; otherwise keep a sanitized short label for message and treat as unknown status.
3. `reason` = first available of:
   - `text_field(playability, "reason")`,
   - `text_at("/errorScreen/playerErrorMessageRenderer/reason")`,
   - `text_at("/errorScreen/playerInterstitialRenderer/content/interstitialViewModel/title/content")`.
4. `subreason` = first available of:
   - `text_field(playability, "subreason")`,
   - `text_at("/errorScreen/playerErrorMessageRenderer/subreason")`,
   - `text_at("/errorScreen/playerInterstitialRenderer/content/interstitialViewModel/description/content")`.
   Note `text_at` should accept a plain string, `{"simpleText": "..."}`, or `{"runs":[{"text":"..."}]}` (bounded total chars).
5. `normalize_reason` for matching only: cap raw text to 512 chars first; strip control chars (map `\n\r\t` to space); replace Unicode apostrophes `\u{2019}`, `\u{2018}`, `\u{02BC}` with `'`; collapse whitespace; lowercase (ASCII-safe or full Unicode after cap). For display, keep original-ish sanitized truncated text (no URLs).
6. `errorScreen.playerCaptchaViewModel` presence (object) → `has_captcha_view=true`; `desktopLegacyAgeGateReason` present and non-null/non-false/non-zero/empty → true; `liveStreamability` object presence → true; `playerLegacyDesktopYpcTrailerRenderer.trailerVideoId` string cap 32 → trailer id (diagnostic only).

#### Classification precedence

Use exact status first, then reason phrases. **Do not** let the broad legacy substring `"Sign in to confirm you"` conflate bot check and age gate; match bot phrase `"not a bot"` explicitly and age phrases separately. Exact reason strings are raw untrusted data; only compare lowercased sanitized text.

```text
classify(signals, live_state) -> PlayabilityOutcome
  status = signals.status_upper
  text = normalize(reason + ". " + subreason)
    // e.g. "sign in to confirm you're not a bot. this helps protect our community"
  if status == "OK":
      if signals.has_live_streamability:
          // okay, live state handled separately; do not treat as failure
      return Playable
  if status == "LIVE_STREAM_OFFLINE":
      return Upcoming { reason, start_hint: extract_scheduled_start(...) }
  if status == "AGE_CHECK_REQUIRED" || status == "AGE_VERIFICATION_REQUIRED"
       || signals.desktop_legacy_age_gate:
      return AgeGate
  if status == "CONTENT_CHECK_REQUIRED":
      return ContentCheck
  if status == "LOGIN_REQUIRED":
      if contains_any(text, ["not a bot", "sign in to confirm you're not a bot", "confirm you are not a bot"]) 
          || (signals.has_captcha_view && text.contains("bot")):
          return BotCheck
      if contains_any(text, AGE_PHRASES) || signals.desktop_legacy_age_gate:
          return AgeGate
      if signals.has_captcha_view:
          return Captcha
      if contains_any(text, ["please sign in", "protect our community", "community"])
          or at_path errorScreen.playerInterstitialRenderer:
          return CommunityGate / LoginRequired
      return LoginRequired
  if status in {"UNPLAYABLE","ERROR"} or status unknown/non-empty:
      if contains_any(text, ["not a bot"]): return BotCheck
      if contains_any(text, AGE_PHRASES) || signals.desktop_legacy_age_gate: return AgeGate
      if contains_any(text, GEO_PHRASES): return GeoRestricted
      if contains_any(text, PRIVATE_PHRASES): return Private
      if contains_any(text, MEMBERS_PHRASES): return MembersOnly
      if contains_any(text, REMOVED_PHRASES): return Removed
      if contains_any(text, UPCOMING_PHRASES): return Upcoming
      if contains_any(text, RATE_LIMIT_PHRASES): return RateLimited
      if signals.has_captcha_view: return Captcha
      if contains_any(text, ["inappropriate for some users", "content check"]): return ContentCheck
      if contains_any(text, ["made for kids", "kids"]): return ClientRestricted/Unplayable
      return Unplayable { reason }
  if signals.has_captcha_view: return Captcha
  return Unplayable/InvalidResponse // missing/empty status: safe error
```

Phrase sets (case-insensitive normalized; include curly/straight apostrophe variants after normalization; keep specific to avoid false positives):

- **AGE_PHRASES**: `"confirm your age"`, `"age-restricted"`, `"age restricted"`, `"age verification"`, `"age-verify"`, `"inappropriate"`, `"under 18"`, `"18+"`? (avoid over-broad `"age"`; include `"age_check_required"`, `"age_verification_required"`).
- **GEO_PHRASES**: `"available in your country"`, `"not available in your country"`, `"available in your region"`, `"uploader has not made this video available"`, `"not available in your location"`. **Do not** match bare `"not available"` (could be removed/private).
- **PRIVATE_PHRASES**: `"private video"`, `"this video is private"`, `"video is private"`.
- **MEMBERS_PHRASES**: `"members-only"`, `"members only"`, `"join this channel"`, `"channel's members"`, `"membership"`, `"paid membership"`, `"available to this channel's members"`.
- **REMOVED_PHRASES**: `"video unavailable"`, `"video is unavailable"`, `"no longer available"`, `"has been removed"`, `"been removed"`, `"deleted"`, `"does not exist"`, `"account associated with this video has been terminated"`, `"terminated"`, `"copyright"`. (Some `"video unavailable"` could be made-for-kids/client restriction; see §2.5.)
- **UPCOMING_PHRASES**: `"premieres in"`, `"premiere"`, `"live event will begin"`, `"this live event"`, `"live stream will begin"`, `"scheduled"`, `"upcoming"`, `"will be available"`, `"starts in"`. Check before generic removed; a premiere can have `UNPLAYABLE` reason.
- **RATE_LIMIT_PHRASES**: `"content isn't available, try again later"`, `"try again later"`, `"rate-limited"`, `"rate limited"`, `"too many requests"`. Note docs 02 maps `"This content isn't available, try again later"` to up-to-an-hour cooldown; don't misclassify as generic Unplayable.
- **Bot**: `"not a bot"` or normalized `"sign in to confirm you're not a bot"`; observed reason uses U+2019; normalization handles both.
- **Community gate**: status `LOGIN_REQUIRED`, reason exactly-ish `"please sign in"`, or `playerInterstitialRenderer` description `"this helps protect our community"`; distinct from bot check (yt-dlp `_is_gated_community` checks reason == `'Please sign in'`; overlays may vary, use phrase + status).

**Important precedence:** for status `LOGIN_REQUIRED`, bot check first (specific `"not a bot"`), then age, then captcha, then community/please sign in, else LoginRequired. For `UNPLAYABLE`/`ERROR`, age/geo/private/membership/removed/upcoming/rate-limit order as listed; if reason matches multiple, more specific content restriction wins (e.g. don't classify `"available to members"` as geo because it lacks country phrase). If reason text missing, fall back on status only; message includes safe status, never empty `"YouTube returned : unknown reason"`.

### 2.4 Live / upcoming / post-live / premiere state machine [P]

Parse `LiveState` before selecting formats, but classify playability **first** so an error response is not mistaken for a live stream:

```rust
enum LiveState {
    Vod,
    ActiveLive,
    Upcoming { starts_at: Option<i64>, reason: Option<String> },
    PostLive { dvr: bool },
    WasLive,                       // archived livestream now VOD; adaptive path preferred
}
```

Rules (ordered):

1. If playability status is `LIVE_STREAM_OFFLINE` → `Upcoming` regardless of `isLive` flags (unless formats+OK? status offline should win; extract scheduled time from `liveStreamabilityRenderer.offlineSlate.liveStreamOfflineSlateRenderer.scheduledStartTime` if numeric/string unix or ISO, or reason text; cap safe parse).
2. If `videoDetails.isPostLiveDvr == true` → `PostLive { dvr: true }` (yt-dlp prioritizes `post_live` before `is_live`; for active rewind maybe `post_live` processing — do not treat as regular VOD for live processing; Vidi currently cannot handle post-live DASH manifestless windows; direct adaptive may be okay if available, but classify/message clearly).
3. If `videoDetails.isLive == true` → `ActiveLive`.
4. Else if `microformat...liveBroadcastDetails.isLiveNow == true` (or `videoDetails.isLiveNow == true`) → `ActiveLive` (if `isLive` explicitly false and `isLiveNow` true conflict: treat as ActiveLive conservatively **[?]**; yt-dlp's `get_first(isLive)` would let explicit false win; choose conservative live path to avoid parsing fragments as VOD; document decision).
5. Else if `videoDetails.isUpcoming == true` or `playabilityStatus.liveStreamability` present with upcoming/offline reason or status reason contains UPCOMING_PHRASES → `Upcoming` (if `liveBroadcastDetails.startTimestamp` in future or `isUpcoming` true). Notice a scheduled broadcast can have `status: OK`? docs 09 mentions scheduled can carry `liveStreamability`; handle both.
6. Else if `videoDetails.isLiveContent == true`:
   - if no `isLive==true`/`isLiveNow==true` → `WasLive` (archived VOD). Prefer adaptive direct formats normally; use manifest only as fallback as today (HLS VOD manifest can be fallback).
   - Exception: if `isLiveContent=true` and there is no `streamingData`/no formats and no live flags, message “livestream ended and is being processed” / `PostLive` (processing) rather than misleading “live streams not supported”.
7. Else `Vod`.

Format/manifest behavior by state:

- `ActiveLive`: only manifest passthrough is currently supported by Vidi (`hlsManifestUrl` preferred, else `dashManifestUrl`, both validated). If neither valid → `LiveUnsupported`/`NoFormats` with message `"YouTube live stream has no usable HLS/DASH manifest"` (do **not** say live is unsupported yet when manifest exists; do not select adaptive fragments as if complete VOD). `passthrough=true`; `audio_url=None`; no lengths/duration; `expires_in_seconds` parse; skip SponsorBlock/direct download.
- `Upcoming`: permanent classification with message including reason/scheduled time if present; do **not** try manifest/adaptive; bounded profile fallback not useful (same video state); no yt-dlp retry loop for future premiere.
- `PostLive`: if direct adaptive formats are usable, you may play them but mark `is_post_live=true`/incomplete warning; if only DASH/manifestless post-live processing, return `PostLive`/`NoFormats` with “livestream ended; YouTube is still processing it” message; do not treat as active live. yt-dlp warns post-live DASH/m3u8 only last ~2 hours **[R]**.
- `WasLive`: normal VOD selection; HLS/DASH only fallback when `parse_direct_stream` yields `NoFormats`; duration from `lengthSeconds`/microformat; SponsorBlock allowed (chapters use actual archive duration).
- `Vod`: normal adaptive pair / muxed fallback; manifest fallback only on `NoFormats` or if configured `PREFER_MANIFEST`.

Current code behavior to fix [V]: current `response_is_live` returns true for `isLive=true` OR `isLiveNow=true` and ignores `isUpcoming`/`isPostLiveDvr`/status `LIVE_STREAM_OFFLINE`/`liveStreamability`; `resolve_direct_stream` checks live before playability and then calls `manifest_direct_stream` or returns `NoFormats("live streams not supported")`. Thus an upcoming response with `isLiveContent=true` but no isLive/isLiveNow goes through parse and likely `Unplayable`; `LIVE_STREAM_OFFLINE` with `isLive` absent same; if `liveStreamability` present alone current code **does not** treat as live (opposite of older docs 09); post-live `isLiveContent=true` archived VOD is treated as normal VOD (which is good, provided `streamingData` is adaptive), while current docs 09's warning applies only if a future patch re-adds `isLiveContent` to `response_is_live`.

### 2.5 Made-for-kids, client-specific restrictions, and multi-client fallback signals

**Signals available in player response [V]/[R]:**

- `microformat.playerMicroformatRenderer.isFamilySafe == false` (observed bool true on normal VOD) and/or `videoDetails.isFamilySafe == false`; reason text `"made for kids"` if present; yt-dlp additionally checks webpage text `'made for kids'` (Vidi direct resolver has no webpage; only response signals unless fetched).
- `UNPLAYABLE`/`ERROR` on `VISIONOS` or `ANDROID_VR` combined with kids hint or generic unavailable reason: yt-dlp's exact client fallback logic (`_video.py:3282-3292`) appends `ios_producer` (and `web_embedded` if JS runtime) when client is `android_vr`/`visionos`, status unplayable/error, and webpage says `"made for kids"`. Comments in `_base.py` say `"Made for kids" videos aren't available with this client` for `android_vr`; docs 04/01 note iOS_PRODUCER comment only H.264/mp4a; made-for-kids fallback.
- `playabilityStatus.playableInEmbed == false`: embed workaround (web_embedded/tv_embedded) unlikely; diagnostic.
- `LOGIN_REQUIRED` + reason `"Please sign in"` (`_is_gated_community`): yt-dlp tries `web_embedded` if JS runtime; with Vidi's no-JS profiles no useful direct bypass. Mark `CommunityGate`; do not loop profiles aggressively; yt-dlp fallback optional.
- Age gate `_is_agegated`: yt-dlp appends `web_embedded` (or `web_embedded.<base_client>` variant) for embeddable videos; `web_embedded` can bypass age gate for some embeddable videos; Vidi profiles don't include embed; optional future profile `TVHTML5_SIMPLY_EMBEDDED_PLAYER` (docs 01/02 observed 403 permission denied with wrong headers; unknown).
- `AGE_VERIFICATION_REQUIRED` with authenticated: yt-dlp appends `web_creator` (requires auth + PO token); not applicable anonymous.
- `videoDetails.videoId` mismatch (`_invalid_player_response`): reject that response (`ClientRejected`/`InvalidResponse`) and don't parse formats; yt-dlp logs “Your IP is likely being blocked” if all responses invalid.
- Live active: yt-dlp unauthenticated appends `android` for muxed HLS; authenticated+JS appends `mweb`. Vidi manifest path needs a client that returns `hlsManifestUrl` (VISIONOS does on VOD; live manifests only on some clients/experiments **[?]**); if active live has no manifest, trying next profile is justified (different client may provide HLS).
- SABR-only response (`serverAbrStreamingUrl` present, zero direct URLs or only muxed): yt-dlp notes SABR forced for web/web_safari in experiments; direct formats may be absent; in `VISIONOS` probe had direct URLs; in `WEB`/`ANDROID`/`TVHTML5` SABR-only. Try next direct profile if budget allows; don't spin.
- DRM experiment on TV clients: yt-dlp issue #12563; `drmFamilies` non-empty on all formats for TV clients on some sessions; another profile may be non-DRM; if all DRM return `Drm`.
- `clientName`/version/profile rejection: HTTP 403 JSON `{"error":{"code":403,"message":"The caller does not have permission",...}}` observed TVHTML5_SIMPLY_EMBEDDED_PLAYER; classify `ClientRejected`, do not refresh session; try next profile.
- Missing fields under OK (e.g. no `videoDetails.videoId`, no `streamingData`): tolerate; if `streamingData` absent on all profiles, classify `NoFormats`/`InvalidResponse` with diagnostics; keep primary error.

#### Multi-profile policy table [P]

Let `next_profile` mean try the next configured direct profile in the same bounded pass; `refresh` mean refresh homepage session once; `ytdlp` mean allow fallback after direct pass (existing `watch_video` currently falls back regardless; mark policy vs current behavior). The maximum total `/player` requests per `resolve_direct_stream` should be bounded to `profiles.len()` (e.g. 3) plus at most one refresh retry of the *current/one* profile; never multiply full profile passes.

| Classification | Typical signal | Next profile? | Refresh session? | Retry same profile? | yt-dlp fallback? | Cooldown/notes |
|---|---|---:|---:|---:|---:|---|
| `BotCheck` | `LOGIN_REQUIRED` + `not a bot` (curly/straight), captcha/bot text | default **no** (optional one alternate profile behind config) | no | no | gated/opt-in (existing code may fall back; docs 02 recommends no automatic hammer) | per-(video,profile)/global cooldown ≥5–15 min; never 150 ms retry |
| `LoginRequired` / `CommunityGate` | `LOGIN_REQUIRED` other / `"Please sign in"` / interstitial community | no (optional embed profile only if configured/tested) | no | no | optional (cookies may help only with auth path) | permanent for anonymous direct; clear message |
| `AgeGate` | `AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED`/`confirm your age`/`age-restricted`/legacy flag | no | no | no | optional (`yt-dlp` with user cookies/embed) | permanent for current profile; do not conflate with bot |
| `GeoRestricted` | `available in your country`/region | no | no | no | optional (same IP; usually no) | include `availableCountries` only as info |
| `Private` | private reason/flag | no | no | no | optional with auth | permanent |
| `MembersOnly` | join channel/members-only | no | no | no | optional with auth | permanent |
| `Removed` | unavailable/removed/terminated/copyright | no | no | no | no (or one if client-specific uncertain) | permanent; distinguish made-for-kids via isFamilySafe/ClientRestricted |
| `Upcoming` | `LIVE_STREAM_OFFLINE`, `isUpcoming`, premiere/live-in/scheduled | no | no | no | no | show scheduled time; user can retry later |
| `PostLive` | `isPostLiveDvr`/processing message | maybe no; if direct adaptive usable handle as VOD | no | no | optional | message “still processing” |
| `ContentCheck` | `CONTENT_CHECK_REQUIRED`/inappropriate reason | no | no | no | optional | permanent-ish; contentCheckOk already sent |
| `Captcha` | `playerCaptchaViewModel` | no | no | no | optional browser/yt-dlp path | do not hammer; cooldown |
| `RateLimited` | HTTP 429, 402/503?, `try again later` reason, `Retry-After` | no | no | no | optional after cooldown | honor `Retry-After` clamped; 60 min cooldown for “try again later”; no tight retries |
| `ClientRejected` | HTTP 4xx JSON error/PERMISSION_DENIED, videoId mismatch, client policy refusal | **yes** (bounded, no sleep) | no | no | yes after all profiles | per-client health mark |
| `ClientRestricted` | UNPLAYABLE/ERROR + kids hint / client-specific comment (made-for-kids on VisionOS/AndroidVR) | **yes** (e.g. `IOS_PRODUCER` next) | no | no | yes after all profiles | only when signal suggests client-specific; otherwise leave CanPlay? |
| `StaleSession` | HTTP 401/403 auth/session signature, expired STS/key | retry one profile after refresh | **yes, once** | one retry after refresh | yes after refresh fails | never loop refresh |
| `Transient` | connect/read timeout, reset, DNS/TLS, 5xx/408/425, truncated body | maybe same profile retry | no | one or two with exponential backoff+jitter | yes after retries | base ~250 ms, factor 2, cap ~2 s; not 3×150 ms |
| `InvalidResponse` | 200 malformed JSON/HTML/non-JSON, missing playabilityStatus, non-object top-level | next profile once? | no (maybe if truncated network) | one max? | yes | don't include body in error |
| `Drm` | all direct candidates DRM, or no formats + `licenseInfos` | yes (another profile may differ) | no | no | yes | report DRM clear |
| `Sabr` / `NoFormats` | `serverAbrStreamingUrl` only / no usable URLs / OTF-only | yes (bounded) | no | no | yes | include counters in debug diagnostics |
| `LiveUnsupported` | active live with no valid HLS/DASH manifest | yes (other client may return manifest) | no | no | yes (yt-dlp live client list) | don't use VOD adaptive fragments |
| `InvalidQuality` | bad config string | no | no | no | no | validate config/UI input before requests |

Retry/session policy specifics [P]:

- Session refresh only on `StaleSession` or explicit session bootstrap failure; refresh at most once per resolve, and only retry the profile that needed refresh (or all profiles only if session data truly invalid — never after BotCheck/Age/Geo/etc.).
- Preserve **best/primary error**, not just last: collect `Vec<(profile, ResolveError)>` or rank severity; e.g. a VISIONOS `BotCheck` should not be hidden by IOS_PRODUCER `ClientRejected`.
- Backoff: exponential with full jitter for Transient (250 ms, 500 ms, 1 s cap; max 2 retries per resolve); RateLimited honors `Retry-After` (clamp e.g. 0..3600s) or default cooldown; no sleep 150 ms after profile errors.
- Per-process cooldown map keyed `(profile, video_id)` or profile for BotCheck/RateLimited/ClientRejected; skip cooled profiles immediately without I/O.
- Request budget: default 3 profiles × 1 request = 3; plus one session refresh retry if StaleSession; max ~4 `/player` POSTs per user watch resolution; document yt-dlp fallback as a separate process/action.

---

## 3. `streamingData` and format field reference

### 3.1 `streamingData` top-level fields

| Field | Observed/expected type | Meaning / ironclad handling |
|---|---|---|
| `formats` | array [V] | Typically muxed progressive (`video/` with audio codecs, e.g. itag 18); may be missing entirely. Must be array; non-array/absent → empty; elements non-object skipped; cap 512. |
| `adaptiveFormats` | array [V] | Typically video-only + audio-only DASH entries; may be missing (live/error). Same array rules; cap 512. |
| `expiresInSeconds` | string `"21540"` observed; number variant possible | Parse flexible u64/f64 positive; cap (e.g. 1..=7 days or sane max 1 week; observed ~6h); store `expires_in_seconds`; also derive expiry from media URL `expire` query if present for cache/refresh; never treat as absolute timestamp. |
| `hlsManifestUrl` | signed https string [V VISIONOS VOD] | Validate before use: trim, non-empty, max 8192, parse URL, require https (or configured), no credentials, reject control/newline chars, host allowlist/public check; prefer HLS for active live/fallback; signed URL never logged. |
| `dashManifestUrl` | signed https string [R; absent in saved VOD probes] | Same validation; use as fallback only after HLS validation fails/absent; DASH support in mpv/ffmpeg experimental (`docs 09 §3.2`). |
| `serverAbrStreamingUrl` | signed https string observed [V] | SABR/UMP endpoint; not a playlist/range URL for mpv; classify as SABR-only when no usable direct format; store presence bool/diagnostic only (never use as URL). If direct formats exist alongside it, ignore SABR and use direct. |
| `licenseInfos` | array of objects [R; yt-dlp checks `streaming_data...licenseInfos`; not observed locally] | DRM/widevine license info; if non-empty and no usable direct offline formats → `Drm`; do not include license URLs in errors/logs. |
| `drmFamilies` (if ever top-level) | array/string | If present truthy and non-empty, treat global DRM hint; per-format field is authoritative. |
| `aspectRatio` | number `1.7777778` [V] | Optional finite positive <=100; metadata only; not a substitute for format width/height. |
| `metadataFormats` | array `[{}]` observed ANDROID [V] | Usually empty metadata; ignore; cap entries; no URLs. |
| `adaptive` | not observed anywhere [V] | Not the field name (actual arrays are `adaptiveFormats`/`formats`); ignore unknown; schema-drift test can ensure no panic. |
| absence | live/error/SABR/DRM/DASH-only responses may omit or null [V]/[R] | Never panic; classify using playability/live/manifest/DRM/SABR before returning `NoFormats` or fallback manifest. |
| `playerConfig.mediaCommonConfig.mediaUstreamerRequestConfig.videoPlaybackUstreamerConfig` | base64 protobuf string observed [V]/[R] | Needed only for UMP/SABR client; not for direct Range playback; ignore safely with length cap; do not log. |
| `adPlacements`, `playerAds`, `adBreakHeartbeatParams`, `playbackTracking` | top-level objects/arrays [R]/[V] | Vidi direct range playback ignores ads; do not let them influence format selection; `adBreakHeartbeatParams` observed `"Q0FBJTNE"`; ignore safely. `playerAds`/`adPlacements` absence/presence is not an error; never treat ad-only JSON shape as formats. |

### 3.2 Format object fields (exhaustive)

Paths are relative to each object in `streamingData.formats[]` / `adaptiveFormats[]`. "Observed" refers to local fixtures where noted; unobserved ones are reference [R]/[?].

| Field | JSON type / observed | Semantics | Parse / validation rule |
|---|---|---|---|
| `itag` | int observed (e.g. `18`, `140`, `251`, `299`, `315`, `401`) | Format ID; duplicates identify DRC/audio-track variants | Flexible u64/string digits; negative/invalid → `None` (still allow format by URL? keep `itag: Option<u64>`; dedupe/rank using itag when available; preserve raw for diagnostics). |
| `mimeType` | string `video/mp4; codecs="avc1.64002A"`, `video/webm; codecs="vp9"`, `audio/mp4; codecs="mp4a.40.2"`, `audio/webm; codecs="opus"`, `video/mp4; codecs="avc1.42001E, mp4a.40.2"` [V] | Container + codecs | Trim; split at first `;`: base MIME lowercase/trim, validate `video/` or `audio/` prefix (case-insensitive); parse `codecs` parameter (quoted or unquoted, after `;` possibly spaces/extra params) into `codecs: Option<String>` and split comma list; missing/empty/invalid mime → skip format (`NoMime`/`UnknownMime`); never panic on weird bytes. |
| `codecs` | Not separate top-level field observed; codec list lives inside `mimeType` `codecs="..."` [V] | Codec strings (`avc1.*`, `vp9`, `vp09.*`, `av01.*`, `mp4a.*`, `opus`, `ac-3`, `ec-3`, `iamf.*`) | Extract from `mimeType`; also accept future top-level `codecs` string if present as fallback; normalize lowercase for mapping; preserve raw capped. See §5.3 mapping. |
| `quality` | string `hd2160`, `hd1080`, `medium`, `tiny`, ... [V] | YouTube quality tier | Preserve/parse optional ordinal; used only as fallback for nominal height / diagnostics. `audioQuality` separate for audio. |
| `qualityLabel` | string video `2160p60`, `1080p60`, `360p`; absent audio [V] | Human resolution/fps label | Parse leading digits (max 6 digits) for nominal height fallback; preserve capped string. |
| `qualityOrdinal` | string `QUALITY_ORDINAL_2160P`, ... [V] | Newer tier ordinal | Optional fallback; parse trailing digits before `P`; preserve; don't require. |
| `width`, `height` | int video observed; absent audio [V] | Encoded dimensions | Flexible u64; reject <=0 / >16384 as invalid; use `min(width,height)` for nominal short side/cap; fallback height then width then qualityLabel/qualityOrdinal. Handle vertical 1080×1920 via min. |
| `fps` | int video observed `60`,`30`,`25`; absent audio | Frames per second | Flexible u64; `<=1` treat unknown/0 (yt-dlp comment: fps wrongly returned as 1); cap e.g. 1000; missing 0; rank missing as 0 not error. |
| `bitrate` | int bps observed e.g. `26529656`, `144306` | Peak/nominal bitrate | Flexible u64; cap >1e12 ignore; optional. |
| `averageBitrate` | int bps observed e.g. `18517889`, `128668`; absent on some muxed [V] | Average bitrate, better ranking/ABR estimator | Flexible u64; cap; `ranking_bitrate = averageBitrate.or(bitrate).unwrap_or(0)`; preserve both; `bitrate=0` should not mask averageBitrate. |
| `contentLength` | **string** bytes `"1468852876"` observed; muxed itag 18 absent [V] | Total media bytes | Parse trimmed u64; reject <=0/huge (>1 PiB) → `None`; missing → `None` so stream proxy probes Range; never emit `Some(0)`. |
| `approxDurationMs` | **string** ms `"634566"` observed | Approximate media duration | Parse trimmed u64/f64 ms; reject <=0/negative/nonfinite/huge; store `approx_duration_ms: Option<u64>`; damaged check `secs < 0.5 * known_video_duration` only if both known and format not live/post-live; missing/zero never treated damaged. |
| `lastModified` | **string** microseconds `"1796637403448070"` observed | Media object timestamp | Parse u64 (cap <=u64 max / sanity e.g. year range) optional; diagnostics only; invalid ignored. |
| `projectionType` | string `RECTANGULAR` observed | Projection (rectangular/equirectangular/mesh) | Preserve capped; `RECTANGULAR` default; non-rectangular can be disabled/flagged by config; don't fail parse. |
| `colorInfo` | object `{primaries, transferCharacteristics, matrixCoefficients}` observed | HDR/color metadata | Optional object; capture bounded strings for diagnostics; HDR formats are valid; do not filter unless configured. |
| `initRange` | object `{start:"0", end:"219"}` string endpoints observed | Init segment byte range | Parse both as flexible u64, validate `start <= end`, nonnegative, cap; store `Option<ByteRange>`; malformed → `None`; **not** `initializationRange` (legacy docs name does not appear now [V]). Not required by proxy (mpv issues Range), diagnostics/remux only. |
| `indexRange` | object `{start:"220", end:"2421"}` observed | Index byte range | Same as initRange; validate; optional. |
| `url` | string signed https observed on direct formats; absent for SABR-only [V] | Direct progressive/DASH single track URL | If present: trim, non-empty, length cap 8192, reject control chars/CR/LF; parse URL; require https; no username/password; host not private/loopback; optionally host allowlist (`*.googlevideo.com` for formats); reject `javascript:`, `file:`, `data:`, plain http (config exception?). Keep signed URL out of errors/logs; store secret-safe wrapper. |
| `signatureCipher` | string not observed local; schema query string [R] | Encrypted signature form: URL-encoded `s`, `sp`, `url` | If `url` is absent/empty, parse query with `form_urlencoded` (not plain split on `&` blindly): extract `url` (must be valid https URL), `s`, `sp`; without JS solver, cannot use → classify `CipherOnly`; never feed embedded url unsigned; if `url` present and valid, prefer direct `url` (yt-dlp behavior); malformed cipher → `CipherOnly`/`InvalidUrl`, count. |
| `cipher` | alias of `signatureCipher` [R] | Older alias | Accept only if `signatureCipher` absent; same parsing/classification; never log content. |
| `drmFamilies` | array strings e.g. `["WIDEVINE"]`; absent usually [R, unobserved] | DRM families | Treat **any** non-null, non-empty value as DRM: array non-empty; non-array string/object/bool true → conservative DRM; empty array/null/absent/false → not DRM. Skip DRM formats; count `skipped_drm`; global `licenseInfos` also signals DRM when no usable formats. |
| `audioTrack` | object observed in docs/R, absent on single-track local fixtures [R]/[V absent] | Audio track metadata | If object: `id` string optional (cap 128; language hint = before first `.`), `displayName` string optional (cap 256; detect `"original"`/`"descriptive"` case-insensitively after cap), `audioIsDefault` optional bool (do **not** default true when object exists; tri-state), optional `language` string if schema ever adds; wrong types ignored/None; non-object treated as absent synthetic track. Group formats per track; absent `audioTrack` → synthetic single original/default track. |
| `audioQuality` | string `AUDIO_QUALITY_{ULTRALOW,LOW,MEDIUM,HIGH}` observed [V] | Audio tier | Parse token map 0..3 (unknown None); preserve; secondary ranking/diagnostics. |
| `audioSampleRate` | **string** `"44100"`, `"48000"`, `"24000"`, `"22050"` observed [V] | Sample rate Hz | Flexible u32/u64; accept digits/string; reject <=0/>384000; store Option<u32>; tie/diagnostic. |
| `audioChannels` | int `2`, `6` observed; string drift [V] | Channel count | Flexible u32; accept 0/unknown; cap 64; `<=2 || unknown` stereo rank; `>2` surround deprioritized unless config allows. |
| `isDrc` | bool observed [V] | Dynamic-range compression / normalized audio duplicate | Flexible bool (strict bool; accept `"true"/"false"`, 0/1 in lenient helper); default false; mark `is_drc`; deprioritize/avoid by default, fallback if only option; also may appear via `xtags`. |
| `isVb` | bool observed [V] | Voice-boost duplicate | Same as isDrc; separate flag/config `ALLOW_VOICE_BOOST`; default false/deprioritize. |
| `xtags` | string opaque observed [V] | Variant tags encoding DRC/VB/super-resolution etc. | Preserve capped for diagnostics; don't parse binary; known examples `CggKA2RyYxIBMQ` (DRC), `CgcKAnZiEgEx` (VB) may be logged as flags; don't use as only source of DRC/VB (use `isDrc`/`isVb`). |
| `type` | string `FORMAT_STREAM_TYPE_OTF` [R; not observed local] | Stream type; OTF requires init fragment `&sq=0`/emsg handling | Parse capped string; if equals `FORMAT_STREAM_TYPE_OTF` (case-insensitive? yt-dlp exact) mark `otf=true`; skip for VOD direct single-range playback (yt-dlp skips OTF unless DRM); live/OTF handled separately. |
| `targetDurationSec` | number/string [R; not observed local] | Live/OTF segment target duration | Flexible positive f64/u64; presence marks live/OTF-style adaptive format; skip for VOD direct selection (`docs 04` notes live OTF may omit lengths/ranges); `expiresInSeconds`/live state handle manifest path. |
| `protocol` | string absent in observed adaptive/muxed [V]; possible `https`, `http_dash_segments`, ... | Streaming protocol | If absent → direct HTTPS by URL; if present and not `https`/`http` (or equals `http_dash_segments`, `m3u8`, `mhtml`, ...) reject as `UnsupportedProtocol` for direct range playback; preserve capped. |
| `stereoLayout` | not observed local; schema optional string [R] | Audio stereo/spatial layout | Preserve capped; mark unusual/spatial; no default selection effect unless config; malformed ignored. |
| `spatialAudioType` | not observed local; string `SPATIAL_AUDIO_TYPE_*` in yt-dlp notes [R] | Spatial audio type | Preserve; deprioritize by default (stereo default), allow config; don't fail. |
| `loudnessDb`, `trackAbsoluteLoudnessLkfs`, `appliedDrcTargetCenterForBackgroundDb`, `appliedVocalsGainFactor`, `vocalsBackgroundLoudnessDifferenceDb` | float observed [V] | Loudness/DRC metadata | Parse finite f64 only; reject NaN/inf/out-of-range; preserve optional; diagnostics/audio normalization later, not primary ranking. |
| `highReplication` | bool observed [V] | Replication/encoding flag | Preserve optional; do not reject; optionally deprioritize or warn; never tie-break into lower quality. |
| `isDrc`/`isVb` missing | absent → false | Default normal | Absent means normal; only explicit true marks variant. |
| unknown fields | e.g. `isProgressive`, `fragmentBaseUrl` future | Ignore safely | Do not fail; cap/whitelist model; `#[serde]` not strict. |

**Fields not present in observed format rows [V]:** `protocol`, `type`, `targetDurationSec`, `stereoLayout`, `spatialAudioType`, `drmFamilies`, `audioTrack`, `signatureCipher`, `cipher`. Implement them from reference/schema anyway, with tests using synthetic fixtures; label them unverified live in comments/docs, not assumptions in defaults.

### 3.3 Format validity and availability model

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormatOrigin { MuxedList, Adaptive }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKind { Video, Audio, Unknown }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormatUrl {
    Direct(SecretUrl),        // validated https signed URL; custom Debug redacts
    CipherEncrypted,          // signatureCipher/cipher present, no JS solver
    Missing,
    Rejected(UrlReject),      // scheme/host/control/length failure; never stores raw URL
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormatReject {
    InvalidMime,
    UnsupportedMime,
    MissingUrl,
    CipherOnly,
    Drm,
    OtfOrLive,
    UnsupportedProtocol,
    InvalidUrl,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedFormat {
    pub origin: FormatOrigin,
    pub kind: MediaKind,
    pub has_embedded_audio: bool,
    pub itag: Option<u64>,
    pub mime_base: String,             // lowercased base, e.g. "video/mp4"
    pub container: Container,          // Mp4/WebM/Other(String)
    pub codecs_raw: Option<String>,
    pub video_codec: Option<VideoCodec>,
    pub audio_codec: Option<AudioCodec>,
    pub url: FormatUrl,
    pub reject: Option<FormatReject>,
    pub quality: Option<String>,
    pub quality_label: Option<String>,
    pub quality_ordinal: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub nominal_height: u32,           // 0 if unknown; short side
    pub fps: u32,
    pub bitrate: Option<u64>,
    pub average_bitrate: Option<u64>,
    pub content_length: Option<u64>,
    pub approx_duration_ms: Option<u64>,
    pub last_modified: Option<u64>,
    pub projection: Option<String>,
    pub color_info: Option<ColorInfo>,
    pub init_range: Option<ByteRange>,
    pub index_range: Option<ByteRange>,
    pub audio_track: Option<AudioTrackMeta>,
    pub audio_quality: Option<AudioQualityTier>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u16>,
    pub is_drc: bool,
    pub is_vb: bool,
    pub high_replication: bool,
    pub xtags: Option<String>,
    pub stream_type: Option<String>,
    pub target_duration_sec: Option<f64>,
    pub protocol: Option<String>,
    pub stereo_layout: Option<String>,
    pub spatial_audio_type: Option<String>,
    pub loudness_db: Option<f64>,
    pub damaged: bool,
}
```

`FormatReject` rules (record counters for diagnostics, return `NoFormats`/`Sabr`/`Drm` with safe summary):

1. Invalid/missing `mimeType` or unknown media top-level → `InvalidMime`/`UnsupportedMime`.
2. `drmFamilies` truthy non-empty (any shape) → `Drm`.
3. `type == FORMAT_STREAM_TYPE_OTF` or `targetDurationSec` present for a VOD response → `OtfOrLive` (unless we are deliberately handling live, which uses manifests; don't pick fragment URLs for VOD).
4. `protocol` present and not empty/`https`/`http` → `UnsupportedProtocol`.
5. URL:
   - direct non-empty `url` string valid? if invalid → `InvalidUrl` (do not silently use cipher);
   - if no/empty `url`, check `signatureCipher`/`cipher`: if present and parses to a URL and s param → `CipherOnly`;
   - else missing → `MissingUrl`.
6. `damaged` is not a reject (deprioritize; fallback if all damaged); compute with safe duration logic.

SABR/DRM diagnostics decision:

- If `skipped_drm > 0` and usable_video+audio+muxed == 0 → `Drm` (or `licenseInfos` nonempty with no formats → `Drm`).
- Else if usable == 0 and (`serverAbrStreamingUrl` valid/present OR (`adaptive` had entries with `MissingUrl` and top-level serverAbr)) → `Sabr` with message `"YouTube returned only SABR/UMP formats without direct URLs"`.
- Else if usable == 0 and cipher_count > 0 → `ClientRejected`/`NoFormats` with message noting encrypted signatures (`"formats require signature deciphering"`) — callers can fall back yt-dlp.
- Else if usable == 0 → `NoFormats` with safe counters.

### 3.4 Manifest URL parsing and fallback

```rust
struct ManifestLinks {
    hls: Option<SecretUrl>,
    dash: Option<SecretUrl>,
    reject_counts: ManifestRejects,
}
fn parse_manifest_links(data: &Value) -> ManifestLinks;
fn select_manifest(data: &Value) -> Option<DirectStream>; // validates both, HLS preferred
```

- Validate URLs one by one; a malformed HLS value must not prevent using a valid DASH value (current `manifest_direct_stream` stops at non-empty HLS string). Trim, max len 8192, require https, no credentials/control chars, host checks; store secret-safe.
- `hlsManifestUrl` valid → `passthrough=true`, content type `application/vnd.apple.mpegurl`.
- Else `dashManifestUrl` valid → `application/dash+xml`.
- Set `audio_url=None`, lengths `None`, `duration_secs` from video metadata if available, `expires_in_seconds` parsed, candidates empty.
- For VOD: manifest fallback only when adaptive/muxed parse yields no playable pair/muxed, or configured; don't choose HLS over adaptive direct just because HLS exists (current VISIONOS returns both and adaptive should win for quality/codec selection).
- For active live: manifests are the primary path; if no valid manifest return `LiveUnsupported` not generic “live streams not supported”.

---

## 4. Robustness, limits, and deserialization strategy

### 4.1 Why parse from `serde_json::Value` manually instead of strict typed `Deserialize`

[V]/[R] YouTube player responses are schema-drifting JSON where the same semantic value can be `string` or `number` (`contentLength`, `lengthSeconds`, `expiresInSeconds`, `audioSampleRate`, `approxDurationMs`), can be `null`/absent (`isLive`, `height`, `averageBitrate`, `contentLength`), can use `runs`/`simpleText` text objects, and can contain unknown/hostile shapes. A strict `#[derive(Deserialize)]` struct with a single mismatched field or `deny_unknown_fields` would fail the entire response (e.g., one SABR format with no URL or one `protocol` change would discard a valid video). `Value::pointer` also silently returns `None` on wrong intermediate types, which is safe but must be paired with explicit validation/counters.

**Recommended architecture [P]:**

1. **Wire boundary**: parse bounded bytes into `serde_json::Value` (`from_slice`) with default recursion limit; top-level must be `Object`; otherwise `InvalidResponse`.
2. **Raw accessor layer**: small checked helper functions (`field_str`, `field_flex_u64`, `field_flex_u32`, `field_bool`, `field_f64`, `text_of`, `field_object`, `field_array`) with length/number caps. No `as_u64`/`as_str` scattered assumptions; no `unwrap`.
3. **Typed domain model**: build `ParsedPlayer`/`Format` structs; each section optional; each array item parsed independently into `Result<ParsedFormat, FormatReject>`; counters accumulate; invalid item never aborts sibling formats.
4. **Legacy `parse_direct_stream(&Value, ...)`** becomes a thin wrapper around the new parse + selection, preserving current signature/tests.

Do not use `#[serde(deny_unknown_fields)]`; optionally use `#[serde(default)]` on internal/session structs only. If custom `Deserialize` visitors are used for performance, they still must accept both string/number forms and skip malformed rows without failing the whole list.

### 4.2 Hard limits and constants [P]

```rust
pub(crate) const MAX_PLAYER_RESPONSE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB; observed responses ~110 KiB
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_FORMATS_PER_LIST: usize = 512;
pub(crate) const MAX_CAPTION_TRACKS: usize = 512;
pub(crate) const MAX_AUDIO_TRACKS: usize = 64;
pub(crate) const MAX_TRANSLATION_LANGS: usize = 512;
pub(crate) const MAX_AVAILABLE_COUNTRIES: usize = 300;
pub(crate) const MAX_URL_LEN: usize = 8192;
pub(crate) const MAX_REASON_LEN: usize = 512;
pub(crate) const MAX_TITLE_LEN: usize = 4096;
pub(crate) const MAX_DESCRIPTION_LEN: usize = 16 * 1024;
pub(crate) const MAX_KEYWORD_LEN: usize = 128;
pub(crate) const MAX_DIMENSION: u32 = 16_384;      // reject absurd width/height for ranking
pub(crate) const MAX_FPS: u32 = 1000;
pub(crate) const MAX_BITRATE: u64 = 1_000_000_000_000; // 1 Tbps sanity cap; ignore above
pub(crate) const MAX_CONTENT_LENGTH: u64 = 1 << 50;    // 1 PiB sanity cap
pub(crate) const MAX_DURATION_SECS: u64 = 10 * 365 * 86400; // ~10 years; reject above as invalid
pub(crate) const MAX_EXPIRES_SECONDS: u64 = 7 * 86400; // clamp/diagnostic; observed 21540
pub(crate) const MAX_SAMPLE_RATE: u32 = 384_000;
pub(crate) const MAX_CHANNELS: u16 = 64;
```

Limits are defensive bounds, not expected values; when a value is out-of-range, ignore that field / mark format invalid rather than failing the whole response (except body size/top-level shape). Document any limit that could affect a legitimate future YouTube format and make it a named constant.

### 4.3 Tolerant scalar helpers (exact semantics) [P]

```rust
fn trim_nonempty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}
fn cap_chars(s: &str, max: usize) -> String {
    // avoid slicing in middle of UTF-8; take chars, map control chars to space except \t?
    s.chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}
fn sanitize_text(s: &str, max: usize) -> String {
    // collapse whitespace, truncate at char boundary, append '…' if truncated
}
fn flex_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().filter(|n| *n > 0?) // for lengths/dims require >0 at caller
            .or_else(|| n.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && *f <= u64::MAX as f64).map(|f| f.trunc() as u64)),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t.len() > 32 || !t.bytes().all(|b| b.is_ascii_digit()) { return None; }
            t.parse::<u64>().ok()
        }
        _ => None,
    }
}
fn flex_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_u64() { Some(0) => Some(false), Some(1) => Some(true), _ => None },
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true), "false" => Some(false), _ => None,
        },
        _ => None,
    }
}
fn flex_f64(v: &Value) -> Option<f64> {
    let f = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t.len() > 64 { return None; }
            t.parse::<f64>().ok()?
        }
        _ => return None,
    };
    f.is_finite().then_some(f)
}
```

Rules:

- **Positive-only fields**: width/height/contentLength/bitrate/approxDurationMs/duration/fps/channels? Channels 0 allowed unknown; `contentLength<=0` → None; negative → None; `u64::MAX`/overflow → None. Do not use `as` casts from f64 to integers without range check; `f64 as u64` saturates in Rust but still reject `!finite`/negative/out of limits before cast.
- **`flex_u64`** should not silently truncate fractional numbers for lengths; strings must be pure digits after trim; numbers accepted only integer `as_u64` (or finite nonnegative fractional for duration? Prefer strict integers for IDs/lengths; durations accept numeric strings/ints; document if fractional lengths rejected).
- **`f64` fields**: `loudnessDb` allows negative; reject `NaN`/`inf` from string `"NaN"`/`"inf"`; range cap (e.g. `-200..=200` for loudness; `0<rate<=MAX_SAMPLE_RATE`).
- **`text_of`**: accept plain string, `{simpleText: string}`, `{runs:[{text:string},...]}` with max runs/each text; ignore `navigationEndpoint`/URLs; never recurse unbounded; cap combined output (e.g. 1024 for reason, 4096 title).
- **`pointer` usage**: never call `.pointer("/a/b/c")` on untrusted nested path expecting object without checking parent? `Value::pointer` itself returns None if missing/non-object/array index invalid, safe; still distinguish absent vs wrong type where classification matters (`field_value` helper).
- **UTF-8 slicing**: no byte slicing using unvalidated indices; `cap_chars` uses `.chars().take(max)` or `.char_indices`; avoid `first.len()-1` style unless last byte verified ASCII.
- **No panics**: forbid `unwrap`, `expect`, `panic!`, unchecked `[0]` on response-derived vectors; `unwrap_or`, `get`, `?` only.
- **Recursion**: avoid recursive traversal of response except bounded known depths; `serde_json` default recursion limit rejects depth bomb as parse error.

### 4.4 Bounded HTTP body read and error parsing [P]

```rust
async fn read_bounded_body(
    mut resp: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, FetchError> {
    if let Some(len) = resp.content_length() {
        if len > max as u64 { return Err(FetchError::BodyTooLarge); }
    }
    let mut out = Vec::with_capacity(
        resp.content_length().unwrap_or(0).min(max as u64) as usize
    );
    while let Some(chunk) = resp.chunk().await.map_err(|e| FetchError::Transport(e.without_url()))? {
        let new_len = out.len().checked_add(chunk.len()).ok_or(FetchError::BodyTooLarge)?;
        if new_len > max { return Err(FetchError::BodyTooLarge); }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
```

`fetch_player_data` mapping [P]:

| Condition | Kind | Notes |
|---|---|---|
| connect/read/timeout/reset, `chunk()` transport error | `Transient` | `err.without_url()`; bounded message; retry policy §2.5 |
| body > `MAX_PLAYER_RESPONSE_BYTES` | `InvalidResponse` (or `Transient` if length header says huge from proxy?) | Never allocate beyond cap; safe `"YouTube player response too large"`; no size details? size limit okay. |
| HTTP 401 | `StaleSession` | refresh once |
| HTTP 403 | inspect small bounded JSON error body if present (`error.status`/`error.message`/`error.errors`): if `PERMISSION_DENIED`/`caller does not have permission`/`blocked`/`captcha` → `ClientRejected`/`BotCheck`; else `StaleSession` | Current always stale; avoid refresh loop on permission denied. Do not log body. |
| HTTP 429 | `RateLimited` | Parse `Retry-After` (HTTP date/seconds) safely; store clamped cooldown.
| HTTP 408, 425, 500..=599 | `Transient` | 5xx not ClientRejected |
| HTTP 400, 404, 410, 422, other 4xx | `ClientRejected` | includes invalid key/params; next profile maybe; no refresh unless 401/403 stale-looking |
| 2xx body parse error (invalid JSON, trailing garbage, HTML challenge page) | `InvalidResponse` | `serde_json` error line/column only; if HTML/challenge marker maybe `BotCheck`? safer `InvalidResponse` with debug classification; don't dump body |
| 2xx valid JSON non-object top-level | `InvalidResponse` | e.g. `null`, `[]`, string |
| 2xx valid object missing/!wrong `playabilityStatus` | `InvalidResponse`/`Unplayable` | classify safe error; no formats parsing |
| 2xx JSON error envelope `{"error":{...}}` with 200 | `ClientRejected`/`InvalidResponse` | detect `error` object without `playabilityStatus`, extract safe code/message; classify 403/permission; never treat as formats |

Also cap homepage HTML `.text()` in `fetch_player_session` (currently unbounded), trim/validate; but that's adjacent session parsing, note as a follow-up.

### 4.5 Error message / redaction rules [P]

- **Never include**: `url`, `signatureCipher`, `cipher`, `hlsManifestUrl`, `dashManifestUrl`, `serverAbrStreamingUrl`, caption `baseUrl`, cookies, `api_key`, `visitor_data`, `sts`? (`sts` not secret but omit), raw JSON, response headers, `error` body, or query strings in `ResolveError.message`, `Display`, `Debug`, or logs.
- **Sanitize** `reason`/`status` before display: strip control chars, collapse whitespace, cap 240/512 chars at char boundary; use safe templates like:
  - `BotCheck`: `"YouTube requested sign-in/bot verification: {reason}"` (reason sanitized)
  - `AgeGate`: `"This video is age-restricted: {reason}"`
  - `GeoRestricted`: `"This video is not available in your region: {reason}"` + optional countries count/list capped
  - `Private`: `"This video is private"`
  - `MembersOnly`: `"This video is available only to channel members"`
  - `Removed`: `"This video is unavailable: {reason}"`
  - `Upcoming`: `"This video is scheduled/upcoming: {reason}"`
  - `PostLive`: `"This livestream has ended and may still be processing"`
  - `RateLimited`: `"YouTube is rate-limiting requests. Retry after Ns / later."`
  - `Drm`: `"YouTube returned only DRM-protected formats"`
  - `Sabr`: `"YouTube returned only SABR/UMP formats without direct URLs"`
  - `NoFormats`: `"YouTube returned no usable direct video/audio formats ({counts})"` — counts only.
- **Secret wrapper**:
```rust
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretUrl(String);
impl std::fmt::Debug for SecretUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretUrl(<redacted>)")
    }
}
impl SecretUrl {
    pub(crate) fn as_str(&self) -> &str { &self.0 }
    pub(crate) fn host(&self) -> Option<&str> { /* parsed host safe */ }
}
```
`DirectStream` implement manual `Debug` that prints URL as `<redacted>`/only host or omit entirely; `stream_proxy` currently debug prints? no, but tests/debug logging future-proof. Error from URL parse should return `UrlReject` enum without original URL; `reqwest` errors always `.without_url()` before formatting (some abort/redirect errors may include URL in source; check). `fetch_player_session` errors use `.without_url()` already; keep.
- Test redaction explicitly (see §9).

### 4.6 Schema-drift strategy

- Treat top-level sections as independently optional except `playabilityStatus`.
- Ignore unknown fields; accept both snake/camel? YouTube fields exact camelCase; optionally aliases not needed; handle new enum values as unknown with raw capped diagnostic, never panic or misclassify as OK.
- Never make default behavior depend on a single untested field (e.g., don't identify DRM only by `drmFamilies` array type; don't identify live only by one field).
- Log diagnostics counters/tags at debug level (status, kind, profile, formats_seen/usable/drm/cipher/no_url/invalid/otf/damaged/muxed/adaptive, manifest presence) — no raw URLs/tokens.
- Add regression fixtures for every observed type variant; pin a `SCHEMA_NOTES` doc update when YouTube adds fields.

---

## 5. Implementation-ready Rust data model and function signatures [P]

### 5.1 Top-level response model

```rust
#[derive(Debug, Clone)]
pub(crate) struct ParsedPlayer {
    pub playability: PlayabilityInfo,
    pub video_details: Option<VideoDetails>,
    pub microformat: Option<Microformat>,
    pub live: LiveState,
    pub streaming: Option<StreamingData>,
    pub captions: Captions,
    pub storyboards: Storyboards,
    pub expires_in_seconds: Option<u64>,
    pub warnings: Vec<ParseWarning>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PlayabilityInfo {
    pub raw_status: Option<String>,     // capped/sanitized for diagnostics
    pub status_upper: Option<String>,   // validated ASCII token, uppercase
    pub reason: Option<String>,         // safe truncated display text
    pub subreason: Option<String>,
    pub outcome: PlayabilityOutcome,    // set by classify_playability
    pub playable_in_embed: Option<bool>,
    pub has_captcha_view: bool,
    pub has_live_streamability: bool,
    pub desktop_legacy_age_gate: bool,
    pub trailer_video_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) enum PlayabilityOutcome {
    #[default]
    Playable,
    BotCheck,
    LoginRequired,
    CommunityGate,
    AgeGate,
    GeoRestricted { available_countries_count: usize },
    Private,
    MembersOnly,
    Removed,
    Upcoming { starts_at: Option<i64> },
    PostLive { dvr: bool },
    ContentCheck,
    Captcha,
    RateLimited { retry_after_secs: Option<u64> },
    ClientRestricted { kids_hint: bool },
    Drm,
    Sabr,
    NoFormats { counters: FormatCounters },
    Unplayable { reason: String },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct VideoDetails {
    pub video_id: Option<String>,
    pub title: Option<String>,
    pub length_seconds: Option<u64>,
    pub author: Option<String>,
    pub channel_id: Option<String>,
    pub view_count: Option<u64>,
    pub is_live: Option<bool>,
    pub is_live_content: Option<bool>,
    pub is_live_now: Option<bool>,
    pub is_upcoming: Option<bool>,
    pub is_post_live_dvr: Option<bool>,
    pub is_private: Option<bool>,
    pub is_family_safe: Option<bool>,
    pub is_unlisted: Option<bool>,
    pub is_shorts_eligible: Option<bool>,
    pub keywords: Vec<String>,
    pub short_description: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Microformat {
    pub length_seconds: Option<u64>,
    pub title: Option<String>,
    pub is_family_safe: Option<bool>,
    pub is_unlisted: Option<bool>,
    pub is_shorts_eligible: Option<bool>,
    pub available_countries: Vec<String>, // uppercase codes, capped/deduped, preserve order
    pub live_broadcast: Option<LiveBroadcastDetails>,
    pub upload_date: Option<String>,
    pub publish_date: Option<String>,
    pub owner_channel_name: Option<String>,
    pub external_channel_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LiveBroadcastDetails {
    pub is_live_now: Option<bool>,
    pub start_timestamp: Option<String>, // ISO string capped/validated basic; parse to i64 helper
    pub end_timestamp: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiveState {
    Vod,
    ActiveLive,
    Upcoming { starts_at: Option<i64> },
    PostLive { dvr: bool },
    WasLive,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Captions {
    pub tracks: Vec<CaptionTrack>,
    pub audio_tracks: Vec<CaptionAudioTrack>,
    pub default_audio_track_index: Option<usize>,
    pub translation_languages: Vec<TranslationLanguage>,
}

#[derive(Debug, Clone)]
pub(crate) struct CaptionTrack {
    pub base_url: SecretUrl,   // validated https; redacted Debug
    pub language_code: String,
    pub name: Option<String>,
    pub kind_asr: bool,
    pub vss_id: Option<String>,
    pub is_translatable: bool,
    pub track_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CaptionAudioTrack {
    pub caption_track_indices: Vec<usize>,
    pub default_caption_track_index: Option<usize>,
    pub has_default_track: Option<bool>,
}

#[derive(Debug, Clone)]
pub(crate) struct TranslationLanguage {
    pub language_code: String,
    pub language_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Storyboards {
    pub parsed_count: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct StreamingData {
    pub formats: Vec<ParsedFormat>,          // entries from formats[] (origin MuxedList)
    pub adaptive_formats: Vec<ParsedFormat>, // entries from adaptiveFormats[] (origin Adaptive)
    pub expires_in_seconds: Option<u64>,
    pub hls_manifest_url: Option<SecretUrl>,
    pub dash_manifest_url: Option<SecretUrl>,
    pub has_server_abr: bool,
    pub has_license_infos: bool,
    pub aspect_ratio: Option<f32>,
    pub counters: FormatCounters,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FormatCounters {
    pub seen: usize,
    pub usable: usize,
    pub skipped_mime: usize,
    pub skipped_drm: usize,
    pub skipped_cipher: usize,
    pub skipped_missing_url: usize,
    pub skipped_otf_live: usize,
    pub skipped_protocol: usize,
    pub skipped_invalid_url: usize,
    pub damaged: usize,
    pub video_candidates: usize,
    pub audio_candidates: usize,
    pub muxed_candidates: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Container { Mp4, WebM, Other }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec { H264, Vp9, Av1, Hevc, Vp8, Other, Unknown }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioCodec { Aac, Opus, Ac3, Eac3, Iamf, Vorbis, Mp3, Other, Unknown }

#[derive(Debug, Clone)]
pub(crate) struct AudioTrackMeta {
    pub id: Option<String>,             // capped; e.g. "en-US.4"
    pub display_name: Option<String>,   // capped; original display string
    pub audio_is_default: Option<bool>, // tri-state; None when absent
    pub language_code: Option<String>,  // derived from id before '.' or optional explicit field
    pub is_original: bool,
    pub is_descriptive: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SelectedVideo {
    pub itag: Option<u64>,
    pub url: SecretUrl,
    pub content_type: String,
    pub container: Container,
    pub codecs: Option<String>,
    pub video_codec: VideoCodec,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub nominal_height: u32,
    pub fps: u32,
    pub average_bitrate: Option<u64>,
    pub bitrate: Option<u64>,
    pub content_length: Option<u64>,
    pub approx_duration_ms: Option<u64>,
    pub damaged: bool,
    pub projection: Option<String>,
    pub high_replication: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SelectedAudio {
    pub itag: Option<u64>,
    pub url: SecretUrl,
    pub content_type: String,
    pub container: Container,
    pub codecs: Option<String>,
    pub audio_codec: AudioCodec,
    pub average_bitrate: Option<u64>,
    pub bitrate: Option<u64>,
    pub content_length: Option<u64>,
    pub approx_duration_ms: Option<u64>,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub audio_quality: Option<String>,
    pub is_drc: bool,
    pub is_vb: bool,
    pub track: AudioTrackMeta,
}

#[derive(Debug, Clone)]
pub(crate) struct AudioTrackGroup {
    pub meta: AudioTrackMeta,
    pub formats: Vec<SelectedAudio>, // all clean/dirty/alternate-codec candidates for this track
}

#[derive(Debug, Clone)]
pub(crate) struct PlaybackCandidate {
    pub video_url: SecretUrl,
    pub audio_url: Option<SecretUrl>,
    pub passthrough: bool,
    pub nominal_height: u32,
    pub fps: u32,
    pub degraded: bool,
}

// Extend DirectStream additively, preserving existing consumer fields:
// (current `#[derive(Debug)]` must become manual redacting Debug.)
pub(crate) struct DirectStream {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub video_content_type: String,
    pub audio_content_type: Option<String>,
    pub video_length: Option<u64>,
    pub audio_length: Option<u64>,
    pub user_agent: String,
    pub passthrough: bool,
    // additive metadata:
    pub duration_secs: Option<u64>,
    pub expires_in_seconds: Option<u64>,
    pub selected_video: Option<SelectedVideo>,
    pub selected_audio: Option<SelectedAudio>,
    pub video_codecs: Option<String>,
    pub audio_codecs: Option<String>,
    pub audio_tracks: Vec<AudioTrackGroup>, // all groups for future picker/candidates
    pub fallback_candidates: Vec<PlaybackCandidate>, // ordered next streams, for retry/fallback ladder
    pub degraded: bool, // e.g., muxed fallback or dirty audio only
    pub warnings: Vec<ParseWarning>,
}
```

`AudioTrackGroup { meta: AudioTrackMeta, formats: Vec<SelectedAudio> }` retains every clean/dirty/alternate-codec candidate per track. `PlaybackCandidate` can be a lightweight clone of selected video/audio/passthrough URL + nominal height/fps/codec; don't log URLs.

### 5.2 Function signatures

```rust
pub(crate) fn parse_player_response(
    data: &Value,
    requested_video_id: &str,
) -> Result<ParsedPlayer, ResolveError>;

pub(crate) fn parse_direct_stream(
    data: &Value,
    quality: &str,
    user_agent: &str,
) -> Result<DirectStream, ResolveError>;

pub(crate) fn parse_playability(data: &Value) -> Result<(PlayabilityInfo, PlayabilityOutcome), ResolveError>;
pub(crate) fn parse_live_state(data: &Value, playability: &PlayabilityInfo, microformat: &Option<Microformat>) -> LiveState;
pub(crate) fn extract_playability_signals(data: &Value) -> PlayabilitySignals;

pub(crate) fn parse_streaming_data(data: &Value) -> StreamingData;
pub(crate) fn parse_format(raw: &Value, origin: FormatOrigin, video_duration_secs: Option<f64>) -> Option<ParsedFormat>;
pub(crate) fn parse_manifest_links(data: &Value) -> ManifestLinks;
pub(crate) fn select_manifest_stream(
    links: &ManifestLinks,
    data: &Value,
    user_agent: &str,
) -> Option<DirectStream>;

pub(crate) fn select_playback(
    parsed: &ParsedPlayer,
    quality: &str,
    user_agent: &str,
) -> Result<DirectStream, ResolveError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QualitySpec {
    pub max_height: Option<u32>,        // None = best
    pub preferred_fps: Option<u32>,     // optional future suffix/config
    pub codec_preference: CodecPreference,
}
pub(crate) fn parse_quality(quality: &str) -> Result<QualitySpec, ResolveError>;
pub(crate) fn video_candidates(...) -> Vec<&ParsedFormat>;
pub(crate) fn audio_track_groups(...) -> Vec<AudioTrackGroup>;
pub(crate) fn select_video<'a>(...) -> Result<&'a ParsedFormat, ResolveError>;
pub(crate) fn select_audio<'a>(...) -> Result<SelectedAudio, ResolveError>;
pub(crate) fn validate_media_url(raw: &str, kind: UrlKind) -> Result<SecretUrl, UrlReject>;
pub(crate) fn parse_signature_cipher(raw: &str) -> Option<EncryptedUrlParts>;
pub(crate) fn parse_mime(raw: &str) -> Option<ParsedMime>;
pub(crate) fn map_video_codec(codecs: Option<&str>) -> VideoCodec;
pub(crate) fn map_audio_codec(codecs: Option<&str>) -> AudioCodec;
pub(crate) fn parse_resolve_error(...) -> ResolveError;
```

Keep `parse_direct_stream` public(crate) signature/return `DirectStream` so existing tests/callers compile; it calls `parse_player_response` and `select_playback`, and emits the same fields plus add-on fields. `resolve_direct_stream` uses `parse_player_response` so classification/live/playability happen before any selection, then checks `parsed.playability.outcome`/`parsed.live` state.

### 5.3 Codec / container parsing

```rust
pub(crate) struct ParsedMime {
    pub kind: MediaKind,
    pub base: String,        // lowercased "video/mp4"
    pub container: Container,
    pub codecs: Option<String>, // joined trimmed codec token list, raw case preserved bounded
    pub codec_tokens: Vec<String>, // lowercase tokens, comma-split trimmed, max 8
}
```

- Base: `raw.split_once(';').map(|(b,_)| b).unwrap_or(raw).trim().to_ascii_lowercase()`; require prefix `video/` or `audio/` (case-insensitive after lowercase), else `InvalidMime`/`UnsupportedMime`. Base content type for `DirectStream` = base (no parameters) sanitized; if base length >64 or contains control/whitespace weirdness → fallback `application/octet-stream`? For known `video/`/`audio/` require contains `/`; cap.
- Codecs extraction: scan parameters after first `;` split by `;`, find token starting `codecs=` case-insensitive; take value; strip optional quotes `"..."`/`'...'`; trim; collapse spaces; split on `,`, trim/lowercase each token; max 8 tokens / 256 chars; if no codecs param, check future top-level `codecs` string; else None. Do not split on commas inside quotes incorrectly: because value is quoted, find matching closing quote; simple robust parser: if after `codecs=` next char is `"`, take until next `"`; else take until `;`.
- Container: `video/mp4`/`audio/mp4` → `Mp4`; `video/webm`/`audio/webm` → `WebM`; anything else `Other`.
- Video codec mapping (lowercase prefix):
  - starts `avc1`/`avc3`/`h264` → `H264`
  - starts `vp9` or `vp09` → `Vp9`
  - starts `av01` → `Av1`
  - starts `hev1`/`hvc1`/`hev`/`hevc` → `Hevc`
  - starts `vp8`/`vp08` → `Vp8`
  - else `Other`/`Unknown`; for muxed list pick first video codec token.
- Audio codec mapping:
  - starts `mp4a` → `Aac` (mp4a.40.2 AAC-LC, .40.5 HE-AAC)
  - equals/contains `opus` → `Opus`
  - `ac-3` → `Ac3`; `ec-3` → `Eac3`; starts `iamf` → `Iamf`; `vorbis` → `Vorbis`; `mp3`/`mp4a.6b`? map `Mp3` if `mp3`; else `Other`/`Unknown`.
- `has_embedded_audio`: format is `MuxedList` origin OR codec tokens include an audio codec for a video MIME. (Observed adaptive video rows have only vcodec; muxed itag 18 has `avc1..., mp4a...`.)
- `QualitySpec`/config codec preference mapping:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodecPreference {
    Auto,                  // resolved default ["h264", "vp9", "av1"] (hev1/vp8 fallback after known)
    Explicit(Vec<VideoCodec>), // parsed from VIDEO_CODEC e.g. "av1,vp9,h264"
}
```
`map_video_codec` returns `Unknown` for unknown codec tokens; codec rank = position in preference list, `Unknown`/`Other` last, stable by response order.

### 5.4 Audio track parsing and grouping

```rust
fn parse_audio_track(raw: Option<&Value>) -> Option<AudioTrackMeta> { ... }
```

- If `audioTrack` absent/null: return `None`; later synthesize one `AudioTrackMeta { id: None, display_name: None, audio_is_default: Some(true), language_code: None, is_original: true, is_descriptive: false }` for grouping, so absent means single original/default track (matches observed single-track fixtures and current behavior).
- If object:
  - `id`: string trimmed cap 128; no lowercase for display but derive normalized language = `id.split('.').next().unwrap_or("")`, trim, lowercase? preserve original language code; normalize matching lower.
  - `display_name`: string trimmed cap 256; detect `is_original = lower.contains("original")`, `is_descriptive = lower.contains("descriptive")`; preserve original.
  - `audio_is_default`: `flex_bool`; **None** when missing (not true). For ranking, only `Some(true)` counts as default; `None`/false treated as non-default.
  - optional `language`: string cap 16 if present (schema drift/future; else derive from id).
  - malformed object fields ignored individually; wrong `audioTrack` type treated absent synthetic.
- Group key: prefer `id` when `Some` non-empty plus `display`/flags; if no id use `(display_name lowercase, descriptive, original, default)`; preserve first-seen order. Keep all formats including DRC/VB and other codecs in `AudioTrackGroup.formats`; selection filters within group.
- Ranking tracks (for `AUDIO_TRACK` config):
  - `original` (default): `is_original && !is_descriptive` highest; then non-descriptive `audio_is_default == Some(true)`; then non-descriptive other; descriptive last. (Current code's original rank 3 > default 2 > other 1 > descriptive 0; keep that order explicitly; missing audioIsDefault is `None`, not default.)
  - `default`: default true first, then original, then other, descriptive last.
  - language code e.g. `en`, `en-US`: normalize both target and track language/display/id; match exact prefix (`track_lang == target || track_lang.starts_with(target + "-") || track_lang.starts_with(target + "_")` or case-insensitive prefix; avoid matching `en` to `eng?`; yt-dlp splits at `.`/dash; document). If no track matches, fallback original/default with warning.
  - descriptive track only chosen if no non-descriptive track exists; if no audio tracks, `NoFormats`.
- Track rank tuple: use `Option`/explicit numeric ranks; e.g. `track_priority: u8` lower is better or higher; document exact.

### 5.5 Selection algorithm pseudocode (complete)

```text
parse_quality(q):
  trim; if empty or eq_ignore_ascii_case("best") -> QualitySpec{max_height:None,...}
  parse optional suffixes (future): "1080", "1080p60", "1080:av1" etc.
  leading digits <=6 chars -> u32; require >0 && <= MAX_DIMENSION; else error InvalidQuality/NoCap
    (legacy: "0" invalid; huge/non-digit invalid config -> NoCap? Prefer explicit error for non-empty invalid)
  resolve video codec config -> CodecPreference::resolve(VIDEO_CODEC config)
  fps prefs from config/suffix Optional

parse_player_response(data, requested_id):
  root must be Object else Err(InvalidResponse)
  signals = extract_playability_signals(root)
  if !playability object -> Err(InvalidResponse/Unplayable safe)
  playability/outcome = classify(signals)
  video_details = parse_video_details(optional)
  microformat = parse_microformat(optional)
  live = parse_live_state(root, playability, microformat, video_details)
  if requested_id nonempty and video_details.video_id present:
      if not string or != requested_id -> Err(ClientRejected("video id mismatch"))
      // mismatch even if current playability non-OK? Reject response before classifying? Prefer mismatch -> ClientRejected
  if outcome == Playable and live == Upcoming -> outcome Upcoming
  if outcome != Playable:
      return Err(map_outcome(outcome, signals, video_details, microformat))
  if outcome == Playable and live == ActiveLive:
      // parsed.streaming may still be used only for expires/duration; manifests primary
  streaming = parse_streaming_data(optional)
  captions = parse_captions(optional)
  storyboards = parse_storyboards(optional)
  return ParsedPlayer

select_playback(parsed, quality, ua):
  qspec = parse_quality(quality)
  if parsed.live == ActiveLive:
      if let Some(m) = select_manifest_stream(parsed.streaming, parsed, ua) return Ok(m)
      return Err(LiveUnsupported)
  if parsed.live == Upcoming:
      return Err(Upcoming { starts_at, reason })
  if parsed.live == PostLive && no usable direct formats && manifest not usable:
      return Err(PostLive)
  // Normal VOD/was-live/post-live-with-adaptive:
  video_candidates = all formats with kind Video, reject none, url Direct, not drm/otf/protocol, (embedded audio? classify separately)
  clean/dirty classification for audio; damaged filter for video/audio:
    damaged = known_video_duration && approx_duration >0 && approx < 0.5*duration
    usable_video = video with !damaged if any; if all damaged keep all with damaged flag/warning
  video_plan = select_best_video_plan(video_candidates, qspec, parsed.duration_secs)
     // prefer adaptive video-only candidates if available and quality cap; else muxed; see below
  audio_groups = group usable audio formats by track
  audio_selected = select_best_audio(audio_groups, qspec, video_plan.container, config)
  // selection matrix:
  if video-only adaptive exists:
      if audio_selected exists -> adaptive pair (video-only, audio_selected)
      else if muxed_video exists -> muxed fallback (degraded if muxed tier < best adaptive)
      else -> if video-only exists but no audio and no muxed -> Err(NoFormats/NoAudio)
  else if muxed exists:
      muxed selected (audio_url=None)
  else if audio exists only -> Err(NoFormats "no video")
  else:
      // no direct formats: diagnose DRM/SABR/cipher/OTF/empty
      if streaming.has_license_infos || skipped_drm>0 -> Err(Drm) ??? only if no usable non-DRM
      else if streaming.has_server_abr -> Err(Sabr)
      else -> Err(NoFormats)
  // manifest fallback only if no playable direct pair/muxed:
  if direct selection failed with NoFormats/NoVideo and let Some(manifest) = select_manifest_stream(...) -> Ok(manifest)
  // Optional: if direct plan degraded muxed below request cap and strict config -> prefer manifest/yt-dlp
  build DirectStream:
     video_url/audio_url/content types/lengths/UA/passthrough=false
     duration_secs, expires_in_seconds, selected metadata, audio_tracks all groups, fallback candidates sorted
```

#### Video selection detail

```text
best_video_plan(video-only adaptive, muxed):
  active = if adaptive_video candidates exist { adaptive } else { muxed }
  // Important: do not compare muxed combined bitrate against adaptive video-only bitrate
  filter nominal_height <= cap if cap Some
  if empty and cap Some:
      // strict: no candidate within cap -> NoFormats/QualityUnavailable (do not silently exceed cap)
  tiers:
    height_max = max(nominal_height) among active candidates
      // fallback height: dims min(w,h) -> height -> width -> qualityLabel digits -> qualityOrdinal
      // reject missing height? nominal_height=0 candidates rank last; if all 0 and quality best, still pick by bitrate
    height_tier = candidates with nominal_height == height_max
    fps_max = max fps among height_tier (fps<=1 treated 0)
    fps_tier = if qspec.preferred_fps Some(p): highest fps <=p if any else fps_max; else fps_max
    tier = candidates with (height==height_max && fps==fps_tier)
    codec_pref = resolve VIDEO_CODEC (default h264,vp9,av1; unknown/other last)
    clean = nondamaged tier if any else tier
    best = min by:
       (codec_rank,                       // only tie-break inside height/fps tier
        damaged as u8,
        Reverse(average_bitrate.or(bitrate).unwrap_or(0)),
        Reverse(bitrate.unwrap_or(0)),
        container_preference (mp4 before webm? only final tie),
        response_index as stable tie)
  return best
```

- The codec order is **inside** the `(height, fps)` tier, never across tiers: with `VIDEO_CODEC:auto` default compatibility `h264,vp9,av1`:
  - `VIDEO_QUALITY:1080` on `aqz-KE-bpKQ`: 1080p60 candidates H264 299 (avg 5.8M), VP9 303 (avg 4.87M), AV1 399 (avg 3M) → H264 chosen.
  - `VIDEO_QUALITY:2160`/`best`: 2160p60 only VP9 315 (avg 18.5M) & AV1 401 (avg 8.8M) → VP9 chosen; not a drop to 1080p H264 just for compatibility.
  - User can set `VIDEO_CODEC=av1,vp9,h264` (on AV1-capable machines) or on this laptop `VIDEO_CODEC=h264,vp9` locally; never hardcode laptop assumption in defaults. If all codecs in tier unknown, preserve bitrate/damaged tie-break; don't fail.
- Vertical: `nominal_height = min(w,h)` for cap/ranking; keep raw width/height for display/orientation. Example 1080×1920 vertical has nominal 1080, selected at `VIDEO_QUALITY:1080` if otherwise best; current `nominal_height` already does this for both dims valid; add fallback validity checks.
- FPS: if `fps` missing or `<=1` treat as 0/unknown; `PREFER_FPS` optional; 60 vs 30 same height could be chosen by fps max by default (preserves smoothness); `PREFER_FPS:30` can prefer 30 if available, fallback 60 if only 60, never choose lower height for fps.
- Damaged duration: `T_dur = duration_secs` parsed from `videoDetails.lengthSeconds` else `microformat.lengthSeconds`; `fmt_dur = approxDurationMs/1000.0`; if both known finite positive and `fmt_dur < T_dur as f64 * 0.5` mark `damaged=true`. Don't mark if `T_dur==0`/missing, `fmt_dur` missing/0, or live/post-live; yt-dlp uses `format_duration < duration // 2` and only warns/deprioritizes. Sort damaged after clean; if all damaged, select best damaged with warning, don't fail unless all rejected.
- `highReplication`, `colorInfo`, `projectionType`: preserve; non-rectangular can be skipped if config `ALLOW_NON_RECTANGULAR=false` optional; default allow (mpv may play flat/360; user-selected). HDR/dv no default exclusion; configuration later.
- Hard cap `MAX_DIMENSION` validation; if width/height absurd, fallback label or skip; malicious height `18446744073709551615` must not overflow comparator (u32 saturate? validate and ignore as 0/None → label fallback; never cast without check).

#### Audio selection detail

```text
for each usable audio format:
  parse audioTrack -> Option<AudioTrackMeta> (absent -> synthetic)
  parse codecs/container/quality/channels/sample_rate
  damaged flag if approxDuration < 0.5*duration (same rule)
group by track key preserving response order
choose track group per AUDIO_TRACK config:
  original: rank non-desc original < default < other < descriptive
  default: default true < original < other < descriptive
  lang: matching language/id/display < default/original fallback; cap/warn
within selected group:
  clean_pref = clean formats if any else all (mark degraded_dirty if only DRC/VB)
  // if ALLOW_DRC / ALLOW_VOICE_BOOST true, still prefer clean unless configured "only"? default prefer clean
  codec_order = resolve AUDIO_CODEC:
     match -> [video container matching codec(s), other usable codec(s)]
       // mp4 video -> prefer Aac/Mp4, then Opus/WebM, then Ac3/Eac3/Iamf...
       // webm video -> prefer Opus/WebM, then Aac/Mp4, ...
     explicit opus/aac/... -> [preferred, match fallbacks...]
  channels: default stereo rank: channels None/0 or <=2 preferred; >2 deprioritized unless AUDIO_CHANNELS=surround/any
  choose min by:
     (codec_rank,
      channel_rank,
      damaged as u8,
      is_drc as u8 if !allow_drc,
      is_vb as u8 if !allow_vb,
      Reverse(average_bitrate.or(bitrate).unwrap_or(0)),
      Reverse(audio_quality_rank.unwrap_or(0)),
      Reverse(sample_rate.unwrap_or(0)),
      itag/stable index)
  return SelectedAudio + all group formats for UI/fallback
```

- Note default `AUDIO_CODEC: match` may deliberately choose AAC/MP4 for H.264/MP4 video even when Opus has slightly higher nominal bitrate; this is a **container/compatibility preference**, not a hidden quality drop (both stereo, ~130–144 kbps). If user wants highest bitrate regardless container, expose `AUDIO_CODEC: any/best` or ordered list. Document this in config comments; don't hardcode Opus/MP4 assumptions.
- `AUDIO_TRACK` default `original`: observed single-track formats lack `audioTrack` → synthetic original/default chosen; multi-track with an `"original"` displayName wins over `"Spanish (auto-dubbed)"` marked `audioIsDefault:true`; if original label absent, default true chosen; `audioIsDefault` missing on present object is non-default (not true); descriptive last. `audioTrack.id` language `en-US` extracted before `.` (`en-US.4` → `en-US`), matching `AUDIO_TRACK=en`/`en-US` case-insensitive/prefix-aware.
- `audioChannels`: 0 or <=2 stereo rank; 6-channel candidates retained but default not selected; if only surround exists, select it with warning; `AUDIO_CHANNELS=surround` can prefer >2. `spatialAudioType`/`stereoLayout` non-empty unusual values deprioritized unless explicitly configured.
- DRC/VB: normal formats preferred; if only DRC/VB formats exist, select best dirty with `degraded=true`/warning (`docs 07` says existing code deprioritizes not excludes; preserve that fallback). Never let DRC's +21 bps tie-break beat normal; `clean` rank assessed before bitrate. `ALLOW_DRC`/`ALLOW_VOICE_BOOST` allow them when user opts in; default false.
- `audioQuality`: map `AUDIO_QUALITY_ULTRALOW` 0, `LOW` 1, `MEDIUM` 2, `HIGH` 3; unknown None; use as secondary sanity only (e.g. all else equal). `sample_rate`/`channels` preserve for UI/picker; do not pick 24 kHz mono low tier over stereo 48k unless bitrate clean selection; channel/codec ranks handle.

#### Muxed/adaptive selection matrix

| Available usable formats | Result | Notes |
|---|---|---|
| adaptive video-only + adaptive audio | adaptive pair: video URL + audio URL | Preferred; `audio_url=Some`; no muxed audio attach. |
| adaptive video with embedded audio codecs (rare) | treat as muxed candidate; if paired with separate adaptive audio? | If video row itself has audio codecs, do not also attach separate audio (or ensure no duplicate); prefer explicit video-only adaptive pair if exists. |
| muxed `formats` only | muxed single stream: `audio_url=None` | `passthrough=false`; proxy serves one URL; download muxed map `0:a:0?`; SponsorBlock works if duration known. |
| adaptive video-only only (no audio, no muxed) | `NoFormats`/`NoAudio` | Don't return video-only silent; fallback yt-dlp/manifest if configured; maybe permit muted config? not default. |
| adaptive audio-only only | `NoFormats`/`NoVideo` | fallback manifest/yt-dlp. |
| adaptive video-only + audio absent + muxed exists | muxed fallback, `degraded=true` if muxed tier < adaptive best | Do not silently drop higher adaptive video; record diagnostic; optionally if strict quality requested and muxed below cap return `NoFormats` to trigger yt-dlp/manifest fallback; do not attach muxed as `--audio-file` experimentally. |
| adaptive audio exists but video only muxed | muxed single stream (already has audio) | Don't attach duplicate adaptive audio. |
| no usable direct formats; valid HLS/DASH manifest | VOD manifest fallback (`passthrough=true`) | Only after direct selection failure (or configured prefer manifest); live uses manifest primary. |
| no direct formats; `serverAbrStreamingUrl`/SABR-only | `Sabr` error | Try next profile; clear message; fallback yt-dlp. |
| no direct formats; all `drmFamilies` or `licenseInfos` | `Drm` error | Try next profile; message DRM; no yt-dlp if DRM persists (optional fallback still can try). |
| no direct formats; only cipher/cipherOnly | `NoFormats`/`CipherRequired` error | No JS solver; fallback yt-dlp/manifest; mention signature deciphering required in debug only (safe message). |
| only OTF/`targetDurationSec` formats for VOD | `NoFormats`/`OtfOnly` | Don't pick fragment URLs as VOD. |

**Highest-quality-preservation invariants enforced in code/tests [P]:**

1. Never cross height/fps tiers for codec/container preference; selection is `(height desc, fps desc) -> codec rank -> damaged -> avg bitrate desc`. (Exception: if `PREFER_FPS` configured, lower fps only within same height; fallback missing fps target.)
2. Never compare muxed combined bitrate to adaptive video-only bitrate; adaptive video-only preferred when both adaptive halves exist; muxed fallback only when no playable adaptive pair.
3. Prefer normal audio over DRC/VB; original track over auto-dub/default; non-descriptive over descriptive; stereo over surround by default; keep all candidates.
4. Use `averageBitrate` for ranking/estimates; retain peak `bitrate`; treat zero/missing as unknown, not as tie-break winner.
5. Deprioritize damaged formats only when duration evidence exists; never filter on missing length; keep fallback if all damaged.
6. Preserve explicit `VIDEO_QUALITY` cap; never silently exceed requested height; if no format under cap, return typed `NoFormats`/quality error (or configurable nearest-above fallback) with clear reason.
7. Keep all candidate streams/tracks in `DirectStream` for picker/fallback ladder; don't discard lower tiers/codecs at parse time (only via config filter after selection).
8. Codec/default hardware policy is config-only; default device-agnostic (`auto` → h264, vp9, av1); no AV1 ban in shipped defaults (project memory docs 04 §4.2).

---

## 6. Downstream interactions: downloads, proxy, SponsorBlock, chapters, live/DASH rejection

### 6.1 `StreamProxy` handoff [V]/[P]

- `StreamProxy::start(&stream)` uses URL/UA/content type/length fields. Parser should pass:
  - `video_url`/`audio_url`: validated https direct URLs (or manifest URL when passthrough; proxy not started for passthrough in actions; `download` rejects).
  - `video_content_type`/`audio_content_type`: **base MIME only** (`video/mp4`, `audio/webm`) normalized lowercase; strip `; codecs=...`; fallback `application/octet-stream`; no control chars. Keep codec strings separately in `SelectedVideo/SelectedAudio` fields.
  - `video_length`/`audio_length`: `contentLength` parsed u64 **>0** else `None`; never `Some(0)`. If `None`, `stream_proxy::source_for` probes Range and derives total/content-type; selection must not require lengths (fallback when lengths missing). Both missing is normal for muxed/SABR/live; adaptive direct usually has string lengths.
  - `user_agent`: profile UA; also ensure proxy sends matching UA; content type from response headers may override? current proxy uses stored content_type for local response. If contentLength present but stale/wrong, proxy trusts it and may mis-handle EOF/range; optional future: verify or always probe; parser can't detect; document risk from docs 04/07.
  - `duration_secs`: from `videoDetails.lengthSeconds` then `microformat.playerMicroformatRenderer.lengthSeconds`; parse finite positive u64/int; `0`/invalid/missing → None; live/manifest/passthrough None unless metadata says duration? For archived VOD was_live, duration present from player details. Expose `DirectStream.duration_secs` for SponsorBlock/progress/download.
  - `expires_in_seconds`: parsed from streamingData, clamped/diagnostic; URLs themselves already expire per signed URL; no direct refresh in proxy currently.
- `validate_upstream_url` in proxy allows any public http/https and blocks literal private/loopback hosts; parser should be stricter for signed YouTube media: require https (config exception if synthetic local tests? production default https), reject userinfo/control chars/whitespace, cap length, and restrict direct media host to `*.googlevideo.com` (or YouTube known media hosts) unless overridden; manifest host `manifest.googlevideo.com`/`*.googlevideo.com`; captions `www.youtube.com/api/timedtext` etc. If a future valid host changes, failure becomes a typed `InvalidUrl` diagnostic rather than silently feeding mpv/proxy; consider config `ALLOW_ANY_HTTPS_MEDIA=false` default, tests can set true/synthetic.

### 6.2 `download.rs` interactions [V]/[P]

- Current `download()` resolves stream, then `if stream.passthrough { bail!("direct download does not support live or manifest streams") }`; actions catch error and fall back to yt-dlp. Keep rejection for HLS/DASH and active live; improve message to mention `live/HLS/DASH`; call before starting proxy/ffmpeg (already after resolve, before proxy; okay). For `audio_only`, quality forced `"best"`; for video uses `quality` (`VIDEO_QUALITY` default 1080). Parser selection for audio-only `best` picks highest video+matching audio, then ffmpeg extracts audio (`-vn -c:a libmp3lame -b:a 192k`); if only muxed, audio input falls back to `proxy.video_url` (`download.rs:159-177`) and ffmpeg `-vn` extracts; works.
- Output extension `output_extension(video_content_type, audio_content_type)`:
  - muxed (`audio_content_type None`): `webm` if video MIME contains webm; `mp4` if contains mp4; else `mkv`.
  - adaptive: `mp4` only if **both** video and audio base MIME contain `mp4`; `webm` only if both contain `webm`; else `mkv` (mixed MP4 video + WebM Opus audio produces `.mkv`; ffmpeg `-c copy` muxes; supported). This is container compatibility rule; parser's `AUDIO_CODEC:match` default tends to produce matching containers (MP4 video + AAC/MP4 audio → mp4; WebM VP9 + Opus/WebM → webm), but do not rely on codec string alone; base MIME decides extension. Note `output_extension` currently substring checks `contains("mp4")`/`contains("webm")`, not exact base; parser should normalize base lowercase; consider stricter `== "video/mp4"`/`"audio/mp4"` or keep contains for `video/mp4` variants; tests cover.
  - `video_content_type`/`audio_content_type` must be nonempty valid base; `application/octet-stream` → mkv fallback.
- ffmpeg mapping:
  - adaptive pair: `-i proxy/video -i proxy/audio -map 0:v:0 -map 1:a:0 -c copy`; if parser mistakenly puts muxed URL in both video/audio duplicates audio/video; parser must set `audio_url=None` for muxed. If audio_url None: `-map 0:v:0 -map 0:a:0?` optional audio map; muxed works, video-only produces no audio track silently (acceptable if muxed presumed); parser should not return muxed without embedded audio? If `formats` entry has no audio codecs/`audioChannels`, maybe video-only `formats`; `-map 0:a:0?` no audio; fine but download video-only.
  - `download` currently uses `video.video.title/channel` for filename, not parsed player metadata; metadata doesn't affect parsing; `sanitize_component`/`sanitize_metadata`; no length field needed for ffmpeg.
- SponsorBlock on downloads: current actions only direct-download when `SPONSORBLOCK` trimmed empty (`actions.rs` per docs 08); if non-empty, falls back yt-dlp; direct `download.rs` never fetches SponsorBlock segments. If future direct download cutting/chapters:
  - Use `DirectStream.duration_secs` / `ParsedPlayer` duration for SponsorBlock `videoDuration` filter/clamp; if duration unknown, don't reject segments solely on duration; clamp `end` only when duration known and `duration - end <=1` per yt-dlp (`docs 08 §3.2`).
  - Playback SponsorBlock chapters (`sponsorblock::chapters_metadata`) currently writes raw title; escape `\`, `=`, `;`, `#`, newlines in FFmetadata values; current parser only strips CR/LF from description but not `=`/`;`/`\`; duration not used. For passthrough/live, skip `fetch_segments` (current actions fetches even when passthrough; docs 09 §3.2) and set `duration_secs=None` so progress doesn't treat live as VOD; chapters on live useless.
  - Direct parser should expose duration from response so SponsorBlock gets accurate duration instead of `Video.duration_string` (which is display text and could be `LIVE`, `1:02:03`; `download.rs` doesn't parse it). Add `duration_secs: Option<u64>` to `DirectStream`; `duration_string`/`Video` fallback helper maybe.

### 6.3 Live/DASH rejection matrix

| Stream result | `passthrough` | Direct playback (mpv) | Direct download (`download.rs`) | SponsorBlock |
|---|---:|---|---|---|
| Adaptive direct pair | false | proxy `/video` + `--audio-file` `/audio` | allowed, ffmpeg copy, ext mp4/webm/mkv | chapters allowed if duration known |
| Muxed direct | false | proxy `/video` only | allowed, ffmpeg copy, ext from video | chapters allowed if duration known |
| VOD HLS/DASH fallback | true | mpv receives manifest URL + profile UA; no proxy | rejected `"direct download does not support live or manifest streams"`; actions fallback yt-dlp | skip fetch (proposed) |
| Active live HLS/DASH | true | manifest passthrough; live UI/no resume | rejected (same) | skip |
| Upcoming/PostLive/DRM/SABR/NoFormats | error | not launched | error → yt-dlp fallback | none |

Current `actions.rs` `watch_video` retry loop (attempt direct twice, then yt-dlp) and `attempt_watch_direct` live handling: parser must return typed errors so permanent errors don't trigger pointless retry; `download` error path should preserve safe message; docs 08/09 details.

---

## 7. Concrete classification/code skeleton (implementation reference)

### 7.1 `ResolveError` and policies [P]

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolveErrorKind {
    // existing, kept for compatibility:
    BotCheck,
    LoginRequired,
    AgeGate,
    Unplayable,
    RateLimited,
    NoFormats,
    ClientRejected,
    StaleSession,
    Transient,
    // new:
    CommunityGate,
    GeoRestricted,
    Private,
    MembersOnly,
    Removed,
    Upcoming,
    PostLive,
    LiveUnsupported,
    ContentCheck,
    Captcha,
    Drm,
    Sabr,
    CipherRequired,
    InvalidResponse,
    ClientRestricted,
}

#[derive(Debug)]
pub(crate) struct ResolveError {
    pub kind: ResolveErrorKind,
    pub message: String,               // sanitized, no secrets
    pub retry_after: Option<std::time::Duration>,
    pub profile: Option<&'static str>, // safe client name only
}

impl ResolveError {
    pub(crate) fn new(kind: ResolveErrorKind, message: impl Into<String>) -> Self { ... }
    pub(crate) fn refreshable(&self) -> bool {
        matches!(self.kind, ResolveErrorKind::StaleSession | ResolveErrorKind::Transient)
    }
    pub(crate) fn should_try_next_profile(&self) -> bool {
        matches!(self.kind,
            ResolveErrorKind::ClientRejected
            | ResolveErrorKind::ClientRestricted
            | ResolveErrorKind::NoFormats
            | ResolveErrorKind::Sabr
            | ResolveErrorKind::Drm
            | ResolveErrorKind::InvalidResponse
            | ResolveErrorKind::LiveUnsupported)
        // BotCheck optional false by default; StaleSession handled by refresh path
    }
    pub(crate) fn should_fallback_ytdlp(&self, policy: FallbackPolicy) -> bool { ... }
}
```

Mapping `PlayabilityOutcome` to `ResolveErrorKind`:
- BotCheck → BotCheck
- LoginRequired → LoginRequired
- CommunityGate → CommunityGate
- AgeGate → AgeGate
- GeoRestricted → GeoRestricted
- Private → Private
- MembersOnly → MembersOnly
- Removed/Unplayable → Removed/Unplayable
- Upcoming → Upcoming
- PostLive → PostLive
- ContentCheck → ContentCheck
- Captcha → Captcha
- RateLimited → RateLimited
- Drm → Drm
- Sabr → Sabr
- NoFormats → NoFormats
- ClientRestricted → ClientRestricted
- Invalid/missing playability → InvalidResponse/Unplayable.

Messages map table §4.5; add `reason` sanitized only if nonempty; never format raw unknown status if >64 chars.

### 7.2 Parsing skeleton

```rust
pub(crate) fn parse_player_response(
    data: &Value,
    requested_video_id: &str,
) -> Result<ParsedPlayer, ResolveError> {
    let root = data.as_object().ok_or_else(|| ResolveError::new(
        ResolveErrorKind::InvalidResponse, "YouTube player response is not a JSON object"))?;
    let playability_raw = root.get("playabilityStatus")
        .ok_or_else(|| ResolveError::new(ResolveErrorKind::InvalidResponse,
            "YouTube player response has no playabilityStatus"))?;
    let signals = extract_playability_signals(playability_raw);
    let (playability, outcome) = classify_playability(&signals)?;

    let video_details = root.get("videoDetails").and_then(parse_video_details);
    if !requested_video_id.is_empty() {
        if let Some(vd) = &video_details {
            if let Some(raw_id) = vd.video_id.as_deref() {
                if raw_id != requested_video_id {
                    return Err(ResolveError::new(ResolveErrorKind::ClientRejected,
                        format!("YouTube returned player data for a different video: {raw_id}")));
                }
            }
        }
    }
    let microformat = root.get("microformat")
        .and_then(|m| m.get("playerMicroformatRenderer"))
        .and_then(parse_microformat);
    let live = parse_live_state(root, &signals, &outcome, video_details.as_ref(), microformat.as_ref());
    if outcome == PlayabilityOutcome::Playable && live == LiveState::Upcoming { ... }
    let streaming = root.get("streamingData").and_then(parse_streaming_data);
    let captions = root.get("captions").map(parse_captions).unwrap_or_default();
    let storyboards = root.get("storyboards").map(parse_storyboards).unwrap_or_default();
    ...
}
```

`parse_direct_stream` wrapper:

```rust
pub(crate) fn parse_direct_stream(
    data: &Value, quality: &str, user_agent: &str,
) -> Result<DirectStream, ResolveError> {
    let parsed = parse_player_response(data, "")?; // requested id checked in resolve_direct_stream
    select_playback(&parsed, quality, user_agent)
}
```

(If `parse_direct_stream` is called with non-OK response in existing unit test `direct_stream_reports_login_required_reason`, `parse_player_response` returns the same classified error message; keep message containing `LOGIN_REQUIRED` and `not a bot` to preserve test; see test updates.)

### 7.3 Live/manifest selection skeleton

```rust
fn resolve_live_or_manifest(parsed: &ParsedPlayer, ua: &str) -> Option<Result<DirectStream, ResolveError>> {
    match parsed.live {
        LiveState::ActiveLive => Some(select_manifest_stream(parsed, ua).ok_or_else(|| ResolveError::new(
            ResolveErrorKind::LiveUnsupported,
            "YouTube live stream has no usable HLS/DASH manifest"))),
        LiveState::Upcoming { starts_at } => Some(Err(ResolveError::new(
            ResolveErrorKind::Upcoming, format_upcoming_message(starts_at, parsed.playability.reason.as_deref())))),
        LiveState::PostLive { .. } | LiveState::WasLive | LiveState::Vod => None,
    }
}
```

In `resolve_direct_stream` flow [P]:

```text
for session_attempt in 0..=1:
  session = ensure_session(session_attempt > 0)  // refresh only when explicitly needed
  for profile in direct_profiles (budget-limited, skip cooled):
    resp = fetch_player_data_bounded(session, video_id, profile)
      -> map HTTP/body errors to ResolveError with profile
    data = parse_json_bounded -> InvalidResponse on malformed
    parsed = parse_player_response(&data, video_id) // mismatch/classification before live
    if playable:
       if active live -> manifest or LiveUnsupported
       else select_playback; on NoFormats try valid manifest fallback
       on Ok stream -> return
    on Err:
       record (profile, err) in errors
       if err.kind == StaleSession && !refreshed:
          refresh session once; retry current profile once; continue
       if err.kind == Transient && transient_retries_left:
          backoff jitter; retry current profile once/twice
       if err.should_try_next_profile(): continue next profile
       else if err.kind is BotCheck/RateLimited/permanent:
          optionally break for permanent errors (BotCheck may try configured one alternate only)
  if no stream: return primary_error or last_error (never generic if classified)
```

Current resolve loop can be minimally patched by adding bounded profile policy; but doc gives target design.

---

## 8. Config surface proposals touching selection/parsing [P]

Keep existing keys (`VIDEO_QUALITY`, `YTDLP_CLIENT`, `SPONSORBLOCK`, etc.) and add optional keys (document defaults are device-agnostic; never bake this laptop's UHD 620/AV1 limits into public defaults):

```ini
# Optional additions alongside VIDEO_QUALITY:
# Ordered video codec preference inside the chosen height/fps tier.
# auto = compatibility order: h264,vp9,av1 (hevc/vp8/other after known)
# Examples: h264,vp9 ; av1,vp9,h264 ; vp9,av1,h264
VIDEO_CODEC: auto

# Optional fps preference inside chosen height tier: auto | 30 | 60
PREFER_FPS: auto

# Audio codec/container preference: match (default; match video container first)
# | opus | aac | any | ordered list like opus,aac
AUDIO_CODEC: match

# Audio track: original (default) | default | language code e.g. en / en-US
AUDIO_TRACK: original

# Audio channel preference: stereo (default) | surround | any
AUDIO_CHANNELS: stereo

# Allow normalized/voice-boosted variants when clean ones exist (defaults false;
# dirty-only streams still fall back with a warning).
ALLOW_DRC: false
ALLOW_VOICE_BOOST: false

# Optional strict cap behavior: true = fail if no format <= VIDEO_QUALITY;
# false = allow nearest-lower only? (never silently exceed cap by default)
STRICT_QUALITY_CAP: true

# Optional future parser/transport limits (defaults in code; expose only if needed)
# PLAYER_MAX_RESPONSE_BYTES: 8388608
```

Note docs 04/07 already propose these; doc 16 adds parser validation of invalid config (`VIDEO_QUALITY` nonnumeric/zero/huge) and exact tie-break semantics. `AUDIO_CODEC=match` for MP4/H.264 selects AAC/MP4 by default (container compatibility), which differs from current bitrate-first selection of Opus 251; users preferring Opus set `AUDIO_CODEC: opus`, users wanting pure bitrate set `any`. This is a documented policy choice; selection always retains all candidates for picker/fallback.

---

## 9. Unit tests and fixtures

Synthetic fixtures created under `/tmp/opencode/it-formats/fixtures/`:

- `vod_multi_track.json`
- `playability_cases.json`
- `malformed_and_hostile.json`
- `README.md`

Existing tests in `src/innertube.rs:1653-2163` should stay green; note existing test `direct_stream_picks_best_video_within_limit_and_best_audio` expects `https://v1080` selected at 1080 with bitrate 5000 over lower bitrate and 2160 rejected; under new codec tie-break all formats are `video/mp4` no codecs → codec rank Unknown equal, same result; `direct_stream_skips_drc_and_voice_boost_audio` expects normal Opus 251 chosen over DRC/VB; new clean rank preserves; `direct_stream_supports_muxed_fallback_and_vertical_cap` expects muxed 360 selected when only formats, vertical 1080×1920 selected at 1080; preserved. `direct_stream_reports_login_required_reason` expects message contains `LOGIN_REQUIRED` and `not a bot`; keep message format compatible.

### 9.1 Test matrix (no network, no ffmpeg)

| Test name | Fixture / inline JSON | Expected result [P] |
|---|---|---|
| `playability_botcheck_curly_and_straight` | `playability_cases.json::botcheck_curly`, `botcheck_straight_and_caption` | `Err(Kind::BotCheck)`; message sanitized contains reason; lower matching both apostrophes; no raw URL |
| `playability_botcheck_ignores_age` | `LOGIN_REQUIRED` reason `"Sign in to confirm your age"` (`age_reason`) | `AgeGate`, **not** `BotCheck`; old loose `"Sign in to confirm you"` must not classify as BotCheck |
| `playability_age_statuses` | `age_status`, `age_verification_status`, `age_legacy_flag` | `AgeGate` for all; no retryable flag |
| `playability_nested_error_reason` | `community_gate_nested_reason` | `CommunityGate`/`LoginRequired`; extracted title/description without `reason` |
| `playability_geo_private_members_removed` | `geo_restricted`, `private_video`, `members_only`, `removed_video` | Respective kinds; sanitized reason; `availableCountries` parsed count; no match on bare "not available" |
| `playability_content_check_captcha_rate_limit` | `content_check_required`, `captcha_screen`, `rate_limited_reason` | `ContentCheck`, `Captcha`, `RateLimited`; `RateLimited` not generic Unplayable |
| `playability_unknown_missing_nonstring_status` | `missing_playability_status`, `non_string_status` | Typed error (`InvalidResponse`/`Unplayable`) with safe message; no panic; never OK |
| `playability_made_for_kids_restricted` | `made_for_kids_unplayable` | `ClientRestricted`/`Unplayable` with kids hint; downstream profile policy may try next profile |
| `live_state_active_is_live` | `live_active_isLive`, `live_active_isLiveNow` | `ActiveLive`; manifest selected, `passthrough=true`, `audio_url=None`, content type mpegurl |
| `live_state_active_no_manifest` | `live_active_no_manifest` | `LiveUnsupported`/`NoFormats` with live-specific message; does not select adaptive video fragment |
| `live_state_upcoming_offline_premiere` | `upcoming_offline`, `premiere_reason` | `Upcoming` with optional starts_at; no manifest; permanent classification; message not "live not supported" |
| `live_state_post_live_and_was_live` | `post_live_dvr`, `was_live_archived` | PostLive recognized; archived `isLiveContent=true, isLive=false` uses adaptive VOD path (not misclassified live) |
| `live_state_ok_is_live_content_only` | `{"videoDetails":{"isLiveContent":true}}` + adaptive | VOD/was-live adaptive selected; guard against docs 09 regression |
| `manifest_prefers_hls_and_falls_back_dash` | minimal response with both/hls invalid/dash valid | HLS chosen when valid; malformed HLS (whitespace/javascript/http) does **not** prevent valid DASH selection; no manifest → None |
| `manifest_rejects_hostile_urls` | `malformed_and_hostile.json::hostile_urls` | HLS/dash invalid rejected; formats with `javascript:`, `file:`, credentials, plain http, newline rejected as InvalidUrl; no secret in errors |
| `format_wrong_collection_types` | `malformed_and_hostile.json::wrong_collection_types`, `wrong_top_level_types`, `non_object_formats` | No panic; malformed arrays ignored; valid format still parsed (`non_object_formats`); safe `NoFormats`/`InvalidResponse` |
| `format_type_variants_accepted` | `malformed_and_hostile.json::type_variants` | String width/height/fps/bitrate/length, uppercase MIME/codecs, bool strings accepted; video selected with expected dims/codecs; audio parsed |
| `format_negative_and_overflow` | `malformed_and_hostile.json::negative_and_overflow` | No panic/overflow; negative/overflow dims/rates/lengths ignored; whitespace URL trimmed or rejected consistently; valid 360p fallback selected; comparator handles u64::MAX safely |
| `format_drm_any_shape_rejected` | `malformed_and_hostile.json::drm_non_array_shape`; `vod_multi_track.json` itag 999 | Both non-empty array and non-array truthy DRM skipped; empty array usable; counters skipped_drm=2/1; DRM-only → `Drm` |
| `format_cipher_only_vs_url` | `malformed_and_hostile.json::cipher_only_vs_url` | Direct itag 3/4 usable; signatureCipher/cipher-without-url not used; diagnostics cipher count; no cipher text leaks |
| `format_otf_live_fields_skipped` | `vod_multi_track.json` itag 997; inline targetDurationSec/type/protocol | OTF/targetDurationSec/non-http protocol rejected for VOD; doesn't win selection; counters |
| `selection_height_cap_and_best` | `vod_multi_track.json` qualities `best`, `2160`, `1080`, `720`, `1080p60`, `0`/invalid | `best` → 2160p60 VP9; `2160` → 315; `1080` → 299 H264 (codec tie-break inside 1080p60); `1080p60` → same; `720` picks best <=720 if any (none → typed strict error/no format); invalid quality error/unlimited per spec tested |
| `selection_codec_config_does_not_downshift` | `vod_multi_track.json` with `VIDEO_CODEC=av1,vp9,h264`, cap 1080 | Picks AV1 399 at 1080p60; with cap best picks 2160 AV1 401 (or VP9 if AV1 absent), never drops to 1080 H264; with `h264,vp9,av1` best 2160 VP9 |
| `selection_vertical_min_side` | vertical format 1080×1920 + 1920×1080; quality 1080 | Vertical nominal 1080 accepted, not rejected by height 1920; ranking/display retains raw dims |
| `selection_damaged_duration_deprioritized` | `malformed_and_hostile.json::damaged_short_format` | 10s format (vs 600s video) marked damaged and loses to 600s format at same tier; if only damaged, still selectable with warning; missing approxDurationMs not damaged |
| `selection_missing_quality_label_dimensions` | formats with only qualityLabel `1080p60`, only width/height strings, only qualityOrdinal, no dims/bitrate | Nominal height/ranking deterministic, no overflow, no panic; unknown dims fall last |
| `audio_original_over_default_dub` | `vod_multi_track.json` | Original `en-US.4` chosen over `Spanish (auto-dubbed)` marked `audioIsDefault:true`; track id/language derived; source format chosen clean |
| `audio_original_missing_audio_default_tristate` | inline format with `audioTrack:{id:"fr.1",displayName:"French"}` no `audioIsDefault`; another `{audioIsDefault:true}` | Missing flag treated non-default (not true); explicit default wins if no original; single no-audioTrack synthetic original chosen |
| `audio_language_track_match` | `vod_multi_track.json` `AUDIO_TRACK=es`/`es-ES`, `en-us` | Matches normalized id before dot/prefix; fallback warning if no match; descriptive excluded unless only |
| `audio_descriptive_last` | `vod_multi_track.json` itag 139 descriptive | Not selected while non-descriptive original exists |
| `audio_drc_vb_prefer_clean_fallback` | `vod_multi_track.json` 251 normal vs DRC, 140 normal vs VB; dirty-only inline | Normal 251/140 chosen despite DRC/VB +higher bitrate; dirty-only selects dirty with `degraded=true`/warning |
| `audio_codec_container_match_config` | `vod_multi_track.json` 1080 H264 MP4 | default `AUDIO_CODEC=match` picks AAC 140 MP4 over Opus 251 WebM (container match) and marks 6ch AAC not chosen by stereo default; `AUDIO_CODEC=opus` picks clean 251; `AUDIO_CODEC=any` picks highest clean bitrate |
| `audio_stereo_vs_surround_config` | `vod_multi_track.json` 6ch 258 | Default stereo picks 2ch; `AUDIO_CHANNELS=surround` may pick 6ch; channels missing/0 treated stereo; channels 6 deprioritized not rejected |
| `audio_quality_sample_rate_parse` | `vod_multi_track.json` audio rows | `audioSampleRate` string parsed u32; `audioQuality` tier captured; invalid/negative sample rate ignored; loudness finite only |
| `audio_high_rep_and_spatial_fields` | inline audio `highReplication:true`, `spatialAudioType:"SPATIAL_AUDIO_TYPE_..."`, `stereoLayout` | Parsed/preserved; spatial/odd layout deprioritized by default; no panic on unknown strings |
| `audio_track_groups_preserved` | `vod_multi_track.json` | `DirectStream.audio_tracks` contains original/default/dub/descriptive groups including DRC/VB/6ch candidates; selected_audio indexes/marks winner; fallback_candidates nonempty |
| `muxed_only_fallback` | `malformed_and_hostile.json::muxed_only` | Returns DirectStream `audio_url=None`, `passthrough=false`, content type `video/mp4`, video length 5,000,000, duration 120; no separate audio |
| `adaptive_video_without_audio_muxed_fallback` | `malformed_and_hostile.json::adaptive_video_without_adaptive_audio` | Muxed 360 selected with `degraded=true`/warning and diagnostic that adaptive 1080 had no audio; does not return silent 1080; strict-quality config may return NoFormats/AudioUnavailable to trigger fallback (test both configs) |
| `adaptive_audio_only_or_muxed_with_audio_fields` | inline audio-only; inline adaptive muxed codecs | Audio-only → NoVideo error; adaptive video containing audio codecs treated as muxed (no duplicate audio) |
| `format_missing_lengths_preserve_none` | `malformed_and_hostile.json::missing_lengths` | `video_length`/`audio_length` None (`"0"` → None); selection still succeeds; proxy will probe; download still maps container |
| `format_length_type_variants` | contentLength int/string/negative/huge/float | String/int accepted >0 and <=cap; negative/huge invalid -> None; no panic |
| `format_url_validation_and_redaction` | `hostile_urls`; response with `SECRET_SIG` URL in error path | Invalid URLs rejected without URL text; errors/debug don't contain `SECRET_SIG`, query params, cookies/visitor; `SecretUrl` Debug redacted |
| `resolve_http_error_classification` | mocked transport layer unit tests: 401, 403 permission JSON, 403 bot JSON, 429 Retry-After, 408, 500, 404 | 401→StaleSession; 403 permission→ClientRejected (no refresh); 403 bot→BotCheck; 429→RateLimited + clamped retry_after; 408/5xx→Transient (retryable); 404→ClientRejected |
| `read_bounded_json_rejects_huge_and_malformed` | synthetic oversized bytes > limit; invalid JSON; HTML; `[]`; `{"error":...}` | BodyTooLarge → InvalidResponse; malformed/HTML → InvalidResponse (not `Transient` unless transport); no body text in message; recursion/depth handled |
| `resolve_does_not_retry_botcheck_all_profiles` | mock session/profiles where profile 1 BotCheck | Only configured bounded alternate (default none/one); no refresh; error preserves primary BotCheck; total requests within budget (test with mock counter) |
| `resolve_refreshes_session_once_on_stale` | mock 401 then success after refresh | Exactly one homepage refresh; retries current profile; no full-loop multiplication; success returned |
| `resolve_preserves_primary_error` | mock profile errors BotCheck then ClientRejected then NoFormats | Final error message/kind chooses BotCheck (priority), not last profile; diagnostics include per-profile kinds (no URLs) |
| `resolve_video_id_mismatch_and_missing` | responses with wrong `videoId`, missing `videoId`, numeric `videoId` | Wrong/mismatched → ClientRejected; missing accepted for OK (current behavior); non-string present rejected as Invalid response (test desired policy) |
| `download_rejects_passthrough` | `DirectStream{passthrough:true}` | `download()` returns error before proxy/ffmpeg; message mentions live/manifest; no file created |
| `download_extension_container_matrix` | existing `picks_container_extension` + mixed/muxed/missing audio content type | mp4+mp4→mp4; webm+webm→webm; mp4+webm→mkv; muxed mp4→mp4; muxed webm→webm; `application/octet-stream` muxed→mkv |
| `sponsorblock_duration_clamp_and_escape` | `parse_segments` with `videoDuration`, unknown duration, end near duration, titles with `;=#\` newline | Duration filter/clamp per docs 08; unknown duration no clamp; POI/chapter not cut; FFmetadata escapes special chars; chapters only for playback; passthrough/live skips fetch/chapters |
| `captions_parse_bounded` | `vod_multi_track.json` captions; malformed captions entries | Caption fields parsed; ASR kind detected; bad entries skipped; huge `baseUrl` not logged; missing captions OK; translation languages capped |
| `storyboards_parse_malformed` | invalid spec entries / non-object | No panic; malformed skipped; resolver unaffected |
| `direct_stream_debug_redaction` | any stream with secret query | `format!("{stream:?}")` contains no `https://` query/secret; contains redacted markers |
| `parse_direct_stream_compat_existing_tests` | existing inline tests | All existing selection/expectations unchanged (normalize any changed default `AUDIO_CODEC:match` test expectations carefully—document intentional change) |

### 9.2 Fixture snippets embedded for minimal unit tests [P]

**Bot check (curly apostrophe) and nested reason:**

```json
{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you’re not a bot","errorScreen":{"playerErrorMessageRenderer":{"reason":{"runs":[{"text":"Sign in to confirm you’re not a bot"}]},"subreason":{"runs":[{"text":"This helps protect our community."}]}}}}}
```

Expected: `ResolveErrorKind::BotCheck`, message includes sanitized reason, no retry loop.

**Age reason vs bot check collision:**

```json
{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm your age"}}
```

Expected: `AgeGate`.

**Geo with countries:**

```json
{"playabilityStatus":{"status":"UNPLAYABLE","reason":"The uploader has not made this video available in your country"},"microformat":{"playerMicroformatRenderer":{"availableCountries":["US","CA"]}}}
```

Expected: `GeoRestricted`, available countries count 2.

**Upcoming/offline:**

```json
{"playabilityStatus":{"status":"LIVE_STREAM_OFFLINE","reason":"Premieres in 2 hours","liveStreamability":{"liveStreamabilityRenderer":{"offlineSlate":{"liveStreamOfflineSlateRenderer":{"scheduledStartTime":"1800000000"}}}}}}
```

Expected: `Upcoming { starts_at: Some(1800000000) }`; no manifest selection.

**Active live with valid manifest:**

```json
{"playabilityStatus":{"status":"OK"},"videoDetails":{"isLive":true,"isLiveContent":true},"streamingData":{"hlsManifestUrl":"https://manifest.googlevideo.com/api/manifest/hls_variant/expire/1/id/x/file/index.m3u8"}}
```

Expected: `DirectStream { passthrough:true, video_content_type:"application/vnd.apple.mpegurl", audio_url:None, .. }`.

**Adaptive selection with codec tier:**

```json
{"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[
 {"itag":299,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=299","mimeType":"video/mp4; codecs=\"avc1.64002A\"","width":1920,"height":1080,"fps":60,"bitrate":6731967,"averageBitrate":5812000},
 {"itag":303,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=303","mimeType":"video/webm; codecs=\"vp9\"","width":1920,"height":1080,"fps":60,"bitrate":5117752,"averageBitrate":4870000},
 {"itag":399,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=399","mimeType":"video/mp4; codecs=\"av01.0.08M.08\"","width":1920,"height":1080,"fps":60,"bitrate":3356214,"averageBitrate":3000000},
 {"itag":251,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=251","mimeType":"audio/webm; codecs=\"opus\"","bitrate":144306,"averageBitrate":128668},
 {"itag":251,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=251d","mimeType":"audio/webm; codecs=\"opus\"","bitrate":144327,"averageBitrate":128700,"isDrc":true}
]}}
```

Expected with defaults: video 299 H264 (compatible order inside 1080p60 tier), audio 251 normal (clean over DRC +21 bps); with `VIDEO_CODEC=av1,vp9,h264` video 399.

**Muxed fallback / no lengths:**

```json
{"playabilityStatus":{"status":"OK"},"streamingData":{"formats":[{"itag":18,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=18","mimeType":"video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"","width":640,"height":360,"fps":30,"bitrate":379141,"audioChannels":2,"audioSampleRate":"44100"}]}}
```

Expected: selected video, `audio_url=None`, `audio_content_type=None`, lengths None, `duration_secs=None`.

**Hostile/malformed:**

```json
{"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[null,7,"x",[],{"itag":251,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=251","mimeType":"audio/webm; codecs=\"opus\"","bitrate":128000}]}}
```

Expected: no panic; only valid audio parsed; no video → typed `NoFormats`/`NoVideo`; counters seen=5/usable=1.

**DRM non-array shape:**

```json
{"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[{"itag":1,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=1","mimeType":"video/mp4","height":1080,"drmFamilies":"WIDEVINE"}]}}
```

Expected: skipped_drm=1; no usable → `Drm`.

**Cipher-only vs direct URL:**

```json
{"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[
 {"itag":1,"mimeType":"video/mp4","height":1080,"signatureCipher":"s=abc&sp=sig&url=https%3A%2F%2Frr1---sn-synthetic.googlevideo.com%2Fvideoplayback%3Fitag%3D1"},
 {"itag":2,"mimeType":"video/mp4","height":1080,"url":"","cipher":"s=abc&sp=sig&url=https%3A%2F%2Frr1---sn-synthetic.googlevideo.com%2Fvideoplayback%3Fitag%3D2"},
 {"itag":3,"mimeType":"video/mp4","height":1080,"url":"https://rr1---sn-synthetic.googlevideo.com/videoplayback?itag=3"}
]}}
```

Expected: only itag 3 selected; counters skipped_cipher=2; cipher strings never in errors.

**Bounded body / HTTP error mapping tests** can be pure functions:
- `classify_http_status(status: u16, retry_after: Option<&str>, error_json: Option<&Value>) -> ResolveErrorKind`
- `parse_json_body(&[u8], max_bytes: usize) -> Result<Value, ResolveErrorKind>`
Test directly without network; real async `fetch_player_data` tests only with local mock HTTP server if desired.

---

## 10. Implementation order and verification checklist

### 10.1 Suggested PR-sized order [P]

1. **Error/model foundation**: expand `ResolveErrorKind`/`ResolveError` with policy methods and sanitized messages; add `PlayabilitySignals`, reason extraction/classification, live state machine; add unit tests from `playability_cases.json`.
2. **Bounded transport**: `read_bounded_body`, HTTP 401/403/429/5xx/4xx mapping, header `Retry-After`, JSON parse errors → `InvalidResponse`; test pure helpers/mock.
3. **Format model**: `ParsedPlayer`, `ParsedFormat`, tolerant scalar helpers, MIME/codec/container/URL/DRM/OTF/cipher parsing, counters, limits; tests from `vod_multi_track.json` and `malformed_and_hostile.json`; keep `parse_direct_stream` wrapper green.
4. **Selection policy**: `parse_quality`, video tier/codec/fps/damage selection, audio grouping/track/codec/DRC/VB/channel selection, adaptive/muxed matrix, manifest validation/fallback; config keys + docs; tests.
5. **Downstream**: extend `DirectStream` with additive fields; manual redacted `Debug`; pass duration/content types/lengths/candidates; update `download.rs` message/helpers; SponsorBlock duration validation/escaping/skip-passthrough; adjust `resolve_direct_stream` loop policy/budget/cooldowns; no source CI break.
6. **Harden/visibility**: redaction tests, fuzz/property tests on parser (arbitrary `Value` never panics), log counters only, update docs 01/02/04/07/09 notes on exact current behavior.

### 10.2 Open questions / future verification (no live probes unless explicitly budgeted) [?]

1. Exact response shape for active live / upcoming / post-live across `VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER` on a fresh non-bot-gated session: does `videoDetails.isLive` present/absent? does `liveBroadcastDetails` exist? `liveStreamability` shape? `scheduledStartTime` units? (docs 09 notes no live fixtures; observed fixtures all VOD/bot checks.)
2. Exact `audioTrack` multi-language response fields: verify `id` pattern (`xx-XX.N`), `displayName` wording for original/descriptive/auto-dub, whether `language` appears in newer schema, and whether `audioIsDefault` optionality matches reference. No multi-audio local fixture.
3. `drmFamilies`/`licenseInfos` live response shapes and whether any `VISIONOS` session returns DRM; yt-dlp issue #12563 TV experiment.
4. `signatureCipher`/`cipher` URL parameter spelling/variants (`sp`, `s`, `url`) on current clients; whether direct URLs ever lack `sig` and require player JS.
5. Whether `hlsManifestUrl` is returned for live on any no-JS/no-token profile, and whether `dashManifestUrl` works with mpv/ffmpeg on current YouTube DASH (`SegmentTemplate`/`n` path).
6. Whether `type=FORMAT_STREAM_TYPE_OTF`/`targetDurationSec` formats appear on VOD or only live/dvr; whether skipping them for VOD is safe.
7. Whether `expiresInSeconds` is always present on direct formats responses and whether `expire` URL query should be used for expiry/caching; mid-playback 403 behavior (proxy refresh design docs 04/05/13).
8. Whether `report/HTTP 403` body error codes reliably distinguish stale session (`UNAUTHENTICATED`) vs permission/client rejected (`PERMISSION_DENIED`) across profiles.
9. Exact behavior of `audioTrack` absent vs `{}` vs missing `audioIsDefault` on real multi-track videos; current proposed tri-state default is safer but should be confirmed.
10. Whether `microformat` is present for native clients (`VISIONOS`/`IOS_PRODUCER`); saved VOD TVHTML5_SIMPLY lacked it; fallback to `videoDetails` is mandatory.

If any future probe is run, obey docs 01/02 budgets: one fresh session, one video, no hammering after `LOGIN_REQUIRED`, sanitize fixtures (strip `url` query/IP/expiry/cookies/visitor), store only under `/tmp/opencode/it-formats/` or existing approved temp paths, never commit signed URLs.

---

## Appendix A — Quick file/line reference (current tree)

| File / symbol | Lines | Note |
|---|---:|---|
| `src/innertube.rs` `DirectStream` | 40–50 | selected URLs/content types/lengths/UA/passthrough; derived Debug leaks URLs |
| `ResolveErrorKind`/`ResolveError` | 52–91 | limited kinds; only StaleSession/Transient refreshable |
| profiles | 109–134 | VISIONOS, ANDROID_VR, IOS_PRODUCER order |
| `direct_http_client` | 154–164 | 10s connect/15s read/20s total |
| `height_limit` | 373–380 | leading digits / best; invalid → None |
| `format_content_type` | 382–392 | base MIME strip; case-sensitive callers |
| `format_length` | 394–399 | contentLength string/number; no cap; Some(0) |
| `format_bitrate` | 401–407 | bitrate else averageBitrate; zero masks average |
| `format_direct_url` | 409–422 | drmFamilies array non-empty skip; url only |
| `nominal_height` | 424–445 | min(w,h) else height else qualityLabel |
| `consider_video` | 447–478 | (height,fps,bitrate) rank |
| `audio_candidate` | 480–525 | track rank/clean/stereo/bitrate; missing audioIsDefault→true |
| `parse_direct_stream` | 527–613 | status/reason classify; clones arrays; adaptive/muxed selection |
| `fetch_player_data` | 657–722 | HTTP mapping; unbounded `.json()` |
| `manifest_direct_stream` | 724–748 | raw nonempty HLS else DASH; no validation |
| `response_is_live` | 750–758 | only isLive/isLiveNow |
| `resolve_direct_stream` | 760–842 | 3 profiles × up to 2 session attempts; no policy/backoff |
| tests | 1653–2163 | direct tests 1673–1724, 1990–2026 |
| `src/download.rs` `output_extension` | 43–61 | container extension matrix |
| `download` | 118–216 | passthrough rejection 131–133; ffmpeg mux/transcode |
| `src/sponsorblock.rs` | 4–190 | categories/fetch/parse/chapters; no duration validation |
| `src/stream_proxy.rs` `validate_upstream_url` | 122–137 | http/https, no creds/private literal host |
| `stream_proxy::start` / `source_for` | 264–330 / 240+ | trusts Some(length>0), probes otherwise |

## Appendix B — Local yt-dlp reference map (`2026.12.12`)

| Path | Relevant lines | Behavior referenced |
|---|---:|---|
| `_video.py` `_is_agegated` / `_is_gated_community` / `_is_unplayable` / `_is_error_response` | 2986–3014 | Age/community/unplayable/error predicates |
| `_video.py` `_invalid_player_response` | 3122–3128 | videoId mismatch handling (missing returns falsy accepted) |
| `_video.py` `_extract_player_responses` | 3129–3336 | client fallback: live→android/mweb; made-for-kids→ios_producer/web_embedded; community→web_embedded; age→web_embedded/web_creator; status debug |
| `_video.py` `_extract_formats_and_subtitles` | 3374–3920 | `get_language_code_and_preference` (audioTrack), signatureCipher parsing, `process_format_stream` (DRM, damaged, quality, bitrate, channels, language, mime/codecs), OTF/targetDurationSec skips, HLS/DASH manifest handling, POT `pot`/`n` handling |
| `_video.py` `_extract_storyboard` | 3949–3987 | storyboard spec parsing |
| `_video.py` `_list_formats` | 4019–4041 | live vs live_content vs upcoming vs post_live precedence |
| `_video.py` `_download_initial_webpage`/`_get_available_at_timestamp` | 3988–4018 | adPlacements/adSlots wait calc (Vidi ignores ads) |
| `_video.py` error reason/DRM no formats | 4207–4247 | reason/subreason/errorScreen/geo/login/captcha/rate-limit handling, `licenseInfos` |
| `_video.py` media_type/meta | 4290–4370 | live_status/media_type/playability metadata (`playable_in_embed`, isFamilySafe) |
| `_base.py` `INNERTUBE_CLIENTS` | 71–432 | client policies, comments on made-for-kids/android_vr/visionos/tv DRM, PO token policies |
| `_base.py` defaults | 454–482 | `_DEFAULT_CLIENTS`/`_DEFAULT_JSLESS_CLIENTS` etc. |
| `pot/*` | all | PO-token policy/cache context (not needed for direct no-token path; do not add unless policy changes) |

## Appendix C — Synthetic artifacts

- `/tmp/opencode/it-formats/fixtures/vod_multi_track.json`
- `/tmp/opencode/it-formats/fixtures/playability_cases.json`
- `/tmp/opencode/it-formats/fixtures/malformed_and_hostile.json`
- `/tmp/opencode/it-formats/fixtures/README.md`

All are synthetic, contain no real signed URLs/cookies/visitor data, and are intended only as temporary test-development inputs (not to be committed). No source code, git state, commit or push was touched producing this document.
