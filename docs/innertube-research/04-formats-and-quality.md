# InnerTube streaming formats, codecs and quality selection

Research date: **2026-12-20**  
Target: Vidi **v0.6.11** (`e937a4b`, commit `9f92bc9` “Play YouTube directly without yt-dlp”)  
Status: research + documentation only. No source code was changed.

Legend used throughout this document:

- **[V] Verified** — observed directly in the Vidi source, the live InnerTube probe, or local tooling output.
- **[R] Reference** — taken from the local `yt-dlp` 2026.12.12 package and the Grayjay `YoutubeScript.js` snapshot; useful/authoritative but not observed in our live probe.
- **[P] Proposal** — suggested design/change; not implemented.

> Probe scope: one fresh unauthenticated YouTube homepage session (`hl=en`, `gl=US`) and `POST /youtubei/v1/player` requests for two videos:
> - `aqz-KE-bpKQ` (“Big Buck Bunny 60fps 4K”) across 10 client profiles.
> - `dQw4w9WgXcQ` with `VISIONOS` only.
>
> Raw responses, summaries and the small probe script are in `/tmp/opencode/formats/` (`probe.py`, `responses/`). Media URLs were **not** downloaded; all URL/stream findings below are player-response observations. A second fresh session shortly afterwards hit `LOGIN_REQUIRED` (“Sign in to confirm you’re not a bot”) for `VISIONOS` and `TV_SAMSUNG` on another video, so client matrices can drift per session/IP/video. Do not treat one probe as a permanent contract.

---

## 1. What Vidi does today

### 1.1 Direct stream resolution (`src/innertube.rs`)

**Pipeline [V]:**
- `fetch_player_session()` loads `https://www.youtube.com/` once, extracts `INNERTUBE_API_KEY`, `VISITOR_DATA`, `STS` and Set-Cookie values (`src/innertube.rs:231-279`). The session is cached for `SESSION_TTL = 300s` (`:205-229`).
- `resolve_direct_stream(video_id, quality)` (`:510-546`) tries profiles in this order: `VISIONOS`, then `IOS_PRODUCER` (`:526`). It makes up to **3 outer attempts**, refreshing the homepage session on every retry (`refresh = true` after the first loop iteration), and sleeps 150 ms between attempts. On a persistent refusal this can issue up to **3 homepage fetches + 6 player POSTs** before falling back to yt-dlp.
- `fetch_player_data()` (`:459-508`) sends a normal InnerTube player request with `cpn`, `contentCheckOk`, `racyCheckOk`, `playbackContext.contentPlaybackContext` (`html5Preference`, `signatureTimestamp`, `referer`) and client headers `x-youtube-client-name` / `x-youtube-client-version`.
- `parse_direct_stream()` (`:309-427`) only accepts `playabilityStatus.status == "OK"`. Otherwise it bails with `"YouTube returned <status>: <reason>"`.

**Current format selection [V] (`parse_direct_stream`):**
- Reads `streamingData.adaptiveFormats` and `streamingData.formats`.
- Skips any format with non-empty `drmFamilies`.
- Skips any format without a plain `url`. Formats with `cipher`/`signatureCipher` are ignored (there is a unit test for this). SABR-only formats without any URL are skipped.
- Video candidates come from **adaptive → then muxed** formats whose `mimeType` starts with `video/`.
- Height cap: `height_limit(quality)` takes the leading digits of the quality string (`"1080p60"` → `1080`); empty/`best` → no cap; `"2160"`, `"720"` etc. work.
- Video ranking is lexicographic `(height, fps, bitrate)` (`:355-373`). **Codec is not considered.** `averageBitrate` is ignored.
- Audio candidates come only from **adaptiveFormats** whose `mimeType` starts with `audio/` (`:376-413`). Audio ranking is `(audioIsDefault, bitrate)` with `audioIsDefault` defaulting to `true` when `audioTrack` is absent. Language, codec, container, channels, `isDrc`, and `isVb` are all ignored.

**Consequences worth calling out [V]:**
1. **Bitrate-first selection picks codec implicitly by bitrate.** At 1080p60 on `aqz-KE-bpKQ`, VISIONOS returns:
   - `299` H.264 MP4: 6,731,967 bps
   - `303` VP9 WebM: 5,117,752 bps
   - `399` AV1 MP4: 3,356,214 bps
   
   Vidi picks **itag 299 (H.264)** because its bitrate is highest. At 1440p60/2160p60 H.264 does not exist, so Vidi picks **VP9** (`308`/`315`) over AV1 (`400`/`401`). This is not a codec policy; it is an artifact of bitrate comparison across codecs.
2. **DRC / voice-boost variants are not filtered and can win the tie-break.** VISIONOS `aqz-KE-bpKQ` returns both normal and DRC (`isDrc: true`) audio:
   - `251` normal: 144,306 bps
   - `251` DRC: 144,327 bps
   
   The DRC variant has a slightly higher bitrate, so current Vidi picks **itag 251 with `isDrc: true`** (normalized audio), not the normal mix. On TV_SAMSUNG/WEB, `isVb: true` (“voice boost”) variants also exist and can be highest: `140` VB = 131,018 bps vs normal 130,992 bps.
3. **Missing audioTrack is treated as default.** That is right for single-track videos (observed), but for multi-track videos it would prefer YouTube’s default (often a dub/localized track) rather than the `displayName` “original” track. yt-dlp prefers original over default [R].
4. **Video aspect/orientation cap uses raw `height`.** A vertical 1080×1920 Shorts video has `height = 1920`; `VIDEO_QUALITY: 1080` would filter it out and fall down to 480p vertically (width 480, height 854) unless another format has `height<=1080`. **[P]** cap on the short side (`min(width,height)`) or parsed `qualityLabel`/`qualityOrdinal`.
5. **Muxed formats can enter the video pool.** `best_video` iterates `adaptive.iter().chain(muxed.iter())`. If a muxed format (e.g. legacy 720p itag 22 with audio bitrate included) has a higher combined bitrate than a video-only format at the same height/fps, the parser may select a **muxed** video and still attach a separate adaptive audio file via `--audio-file`. Prefer video-only adaptive formats and only use muxed when no video-only format exists; if muxed is selected, don't attach audio.
6. **No direct audio fallback for muxed-only videos.** Audio selection only looks at adaptiveFormats; a video with only a progressive `formats` entry (e.g. itag 18) fails with “YouTube returned no playable audio format”, even though the muxed format has audio.
7. **Permanent refusals are retried as if transient.** A `LOGIN_REQUIRED` / bot-check response is re-requested 3× (and 2 profiles each), contrary to the README’s stated policy of not retrying bot checks. `parse_direct_stream` returns a generic `anyhow::Error`; `resolve_direct_stream` cannot distinguish permanent vs retryable errors.

### 1.2 Local Range proxy (`src/stream_proxy.rs`)

- `StreamProxy::start()` (`:120-165`) builds `Source`s for video and audio. If `contentLength` was supplied from the format, it does **not** probe the URL; otherwise `probe_source()` (`:55-95`) sends `Range: bytes=0-0` and reads total length from `Content-Range`/`Content-Length`.
- Binds `127.0.0.1:0`, exposes `/video` and `/audio`.
- `handle_connection()` (`:180-269`) parses HTTP/1.1 requests, accepts `Range` (single range only; `parse_range` at `:497-525`), returns `206 Partial Content` with `Content-Range` and `Accept-Ranges: bytes`, or `200` when no Range. `HEAD` returns headers only.
- Upstream requests send `User-Agent` of the generating client profile, `Range: bytes=start-end`, `Connection: close`; chunk size `1 MiB` (`CHUNK_SIZE`), first chunk `256 KiB` (`FIRST_CHUNK_SIZE`), `PREFETCH = 4` (`:11-13`). `proxy_http_client()` is HTTP/1-only, 10s connect timeout, 30s request timeout, no idle pooling.
- Each upstream chunk retries any non-success up to 4 attempts with 100 ms sleep (`:336-416`, `:418-495`).
- **Important failure visibility gap [V]:** for the first chunk, `handle_connection` writes the local `206`/`200` response headers *before* attempting the upstream first chunk (`:262-272`). If the upstream then returns 403/404 or dies, mpv has already received a success status and sees a truncated stream rather than an HTTP error. Also `stream_chunk_to_channel` accepts any `2xx` and never verifies the returned `Content-Range` / `206` status against the requested offset; an upstream that ignores Range and returns `200` from byte 0 would be stitched at the wrong offset.
- The proxy holds one resolved URL pair for the whole playback. There is no mid-playback URL refresh.

### 1.3 Player invocation and fallback (`src/player.rs`, `src/events/actions.rs`)

- `mpv_direct_watch_args()` (`src/player.rs:861-873`) passes `http://127.0.0.1:<port>/video` as the main file and `--audio-file=http://127.0.0.1:<port>/audio`, plus title/mpris args. It does not pass `--ytdl-format` or yt-dlp client args.
- `watch_video()` (`src/events/actions.rs:84-148`) tries the direct path first. If direct resolution or `StreamProxy::start` fails, it falls back to yt-dlp (`mpv_watch_args` with `YTDLP_CLIENT`, then fallback client). If the direct path launches mpv but mpv fails with a non-retryable log line, `direct_used` is already `true`, so the yt-dlp fallback is **skipped** (`:106-118`).
- Direct retries only happen when `should_retry_playback(log)` matches the existing yt-dlp error list (`"Failed to open"`, `"HTTP error 403"`, etc.). `StartupLogScan` (`src/player.rs:635-667`) watches for failures containing `googlevideo.com`, but the direct path exposes `127.0.0.1` URLs to mpv, so early silent-audio-failure detection does not see upstream googlevideo errors on the direct path.
- `quality_options()` (`src/app.rs:613-618`) is a static list: `best, 2160, 1440, 1080, 720, 480, 360, 240`. No codec/fps/bitrate choice.
- `VIDEO_QUALITY` lives in `YoutubeConfig` (`src/config.rs:5-49`), default `"1080"`, parsed verbatim (`:342-344`), documented in the default config comment (`:587`). `YTDLP_CLIENT` default is `visionos,web` (`src/player.rs:813`, `src/config.rs:43`); the direct resolver ignores `YTDLP_CLIENT` and hard-codes `[VISIONOS, IOS_PRODUCER]`.
- `ytdl_format()` (`src/player.rs:781-791`) builds yt-dlp selectors for the fallback/other paths: `bestvideo[height<=Q][protocol!*=m3u8]+bestaudio/...`; again no codec preference beyond `PREFER_NON_HLS`.
- User’s `~/.config/mpv/mpv.conf` (personal, not shipped):
  - `hwdec=auto-safe`, `hwdec-codecs=h264,hevc,vp9,vp8` (no AV1 hwdec)
  - `cache=yes`, `demuxer-max-bytes=150MiB`, `demuxer-max-back-bytes=75MiB`
  - personal `ytdl-format` prefers `vp9` and excludes `av01` — this is user-local config and must not be copied into Vidi’s public defaults.

---

## 2. InnerTube `streamingData` and format field reference

All field names below are what the **player response** actually uses. Some older docs/names (e.g. `initializationRange`) do not appear in current responses; the field is `initRange` **[V]**.

### 2.1 Response envelope (observed)

Top-level keys observed in `aqz-KE-bpKQ` responses [V]: `playabilityStatus`, `streamingData`, `videoDetails`, `playerConfig`, `captions`, `storyboards`, `playbackTracking`, `responseContext`, `trackingParams`, plus client-specific keys (`microformat` on WEB/WEB_SAFARI, `frameworkUpdates`/`playerOverlayLayerRenderers` on ANDROID, `attestation`, `adBreakHeartbeatParams`).

`streamingData` keys observed:
- `adaptiveFormats` (array)
- `formats` (array; only TV_SAMSUNG & TVHTML5 had it)
- `expiresInSeconds` (number; **21540** on all successful `aqz-KE-bpKQ` responses, i.e. 5 h 59 m)
- `serverAbrStreamingUrl` (string; VISIONOS, TVHTML5, ANDROID, WEB, WEB_SAFARI)
- `hlsManifestUrl` (string; VISIONOS only in this probe)
- `aspectRatio`
- `metadataFormats` (ANDROID only)
- `dashManifestUrl` was **not** present in these VOD responses (still defined in the API/schema; live streams may supply it).

`playabilityStatus` observed values:
- `{status:"OK"}`
- `{status:"LOGIN_REQUIRED", reason:"Sign in to confirm you’re not a bot"}`
- `{status:"ERROR", reason:"This video is unavailable"}` (WEB_EMBEDDED on this video)

`videoDetails` carries `videoId`, `title`, `lengthSeconds` (string), `isLiveContent`, sometimes `isLive`. `captions.playerCaptionsTracklistRenderer` carries `captionTracks`, `audioTracks`, `defaultAudioTrackIndex`, `translationLanguages`.

### 2.2 Format object fields

Observed fields on formats (`aqz-KE-bpKQ` across clients) [V], with reference notes [R]:

| Field | Type / example | Meaning and notes |
|---|---|---|
| `itag` | number, e.g. `315`, `251` | YouTube format id. Identifies the encoding/resolution/container family. Keep it for debugging, fallback matching, and URL refresh. |
| `mimeType` | string, e.g. `video/webm; codecs="vp9"`, `video/mp4; codecs="av01.0.13M.08"`, `audio/mp4; codecs="mp4a.40.2"`, `audio/webm; codecs="opus"` | Container (before `;`) + codec string. Vidi currently extracts only the base MIME type for the proxy `Content-Type`, not the codec. |
| `qualityLabel` | string, e.g. `2160p60`, `720p`, `360p` | Human resolution/fps label for video. For DASH video; muxed itag 18 has `360p`. |
| `quality` | string, e.g. `hd2160`, `medium`, `tiny` | InnerTube quality tier (`hd2160`, `hd1440`, `hd1080`, `hd720`, `large`, `medium`, `small`, `tiny`). |
| `qualityOrdinal` | string, e.g. `QUALITY_ORDINAL_2160P` | Newer ordering field present on all observed video/audio formats. |
| `width`, `height` | integers (e.g. `3840`, `2160`; 144p `256×144`) | Encoded dimensions. Check orientation for vertical videos (see §1.1). |
| `fps` | integer (`60`, `30`; absent on audio) | Observed video fps. |
| `bitrate` | integer bps (e.g. `26529656`, `144306`) | Nominal peak/instantaneous bitrate. Vidi ranks on this today. |
| `averageBitrate` | integer bps (e.g. `18517889`, `128668`) | Average bitrate; present on most adaptive formats. Better for ranking/throughput estimates than peak `bitrate` **[R]**. |
| `contentLength` | **string** byte count (e.g. `"1468852876"`) | Total bytes. Missing/absent on muxed itag 18; Vidi has a string/number parser. |
| `approxDurationMs` | **string** ms (e.g. `"634566"`) | Approximate duration. Used by yt-dlp to detect damaged formats (much shorter than video). |
| `lastModified` | string microseconds (e.g. `"1796637403448070"`) | Last-modified timestamp of the media object. |
| `initRange` | object `{start:"0", end:"219"}` (strings) | Byte range for initialization segment (`ftyp`/`moov` for MP4, header for WebM). The field is `initRange`; `initializationRange` was not observed. Used by DASH-style fetchers and Grayjay. |
| `indexRange` | object `{start:"220", end:"2421"}` (strings) | Byte range for the index (`sidx`/`moof` setup or WebM `Cues`). Vidi’s proxy does not need these explicitly because mpv issues HTTP Range reads, but keeping them is useful for diagnostics/seek validation. |
| `projectionType` | `"RECTANGULAR"` | Equirectangular/360 projections may require different playback handling. |
| `colorInfo` | object (`primaries`, `transferCharacteristics`, `matrixCoefficients`, e.g. BT.709) | HDR formats may show BT.2020/other values; not handled specially by Vidi. |
| `audioQuality` | `AUDIO_QUALITY_{ULTRALOW,LOW,MEDIUM,HIGH}` | Observed tiers: `ULTRALOW` (599/600), `LOW` (139/249/250/256), `MEDIUM` (140/251/773), `HIGH` (258/328/380). Useful secondary ranking. |
| `audioChannels` | integer (`2`, `6`) | Observed 2 for stereo itags 139/140/249/250/251; 6 for 256/258/328/380/773. |
| `audioSampleRate` | integer Hz (`22050`, `24000`, `44100`, `48000`) | Observed 22.05 kHz for 139; 44.1 kHz for 140; 48 kHz for Opus and 6-channel formats; 24 kHz for 256. |
| `loudnessDb`, `trackAbsoluteLoudnessLkfs` | numbers | Loudness metadata; can be used for loudness normalization but not needed for selection. |
| `audioTrack` | object or absent | Present only on multi-audio videos. Fields used by yt-dlp/Grayjay: `id` (string track/language id, e.g. `en-US` or locale-like prefix; language code derived by splitting on `.`/`-`), `displayName` (human name; “original” and “descriptive” are detected as substrings), `audioIsDefault` (bool). Neither reference client reads a separate `language` field; language is derived from `id`/`displayName` [R]. **Not observed in our two probes because both videos had a single audio track**, in which case `audioTrack` is absent entirely. |
| `isDrc` | bool | Dynamic-range-compressed / normalized audio variant. Observed as duplicate itags with `xtags` `CggKA2RyYxIBMQ` (base64). Vidi does not filter it. |
| `isVb` | bool | Voice-boost variant, observed in TV_SAMSUNG/WEB/ANDROID with `xtags` `CgcKAnZiEgEx`. Vidi does not filter it. |
| `xtags` | string | Opaque tag encoding audio variant (DRC/VB) etc. Grayjay/yt-dlp also use `xtags` for super-resolution detection. |
| `highReplication` | bool | Present on some observed adaptive formats; not used by Vidi. |
| `drmFamilies` | array (e.g. `["WIDEVINE"]`) or absent | If non-empty, format is DRM-protected. Vidi skips such formats. None observed in `aqz-KE-bpKQ` [V]; yt-dlp warns TV-client experiments can DRM all formats for some sessions [R]. |
| `url` | string | Direct signed googlevideo URL. **Vidi requires this field.** Observed URLs include query params such as `expire`, `ei`, `ip`, `id`, `itag`, `mime`, `clen`, `dur`, `lmt`, `c`, `sig`, `lsig`, `rqh`, `gir`, optional `n`, etc. |
| `cipher` / `signatureCipher` | string or absent | Alternative to `url`: contains a signature-cipher query (`s`, `sp`, `url`) that must be decoded with YouTube’s JS player (yt-dlp/Grayjay do this). **Not observed** in VISIONOS/TV_SAMSUNG direct responses; Vidi currently ignores any format carrying only these (and has a test for skipping them). |
| `sig` / `lsig` | URL query params | In observed direct URLs, the signature is already present as `sig=…&lsig=…`. No JS decipher is needed for those URLs. |
| `n` | URL query param | Present on **every** TV_SAMSUNG/TVHTML5 format URL (and in some other clients/manifests); absent on every VISIONOS `aqz-KE-bpKQ` format URL [V]. The value must be transformed by the player JS “n challenge”; without the correct value googlevideo throttles/limits or rejects playback. Vidi does not solve `n`. |
| `protocol` | string | Not present on any adaptive/muxed format in our saved responses; currently irrelevant for these direct HTTPS URLs. If present on future formats, treat only direct HTTPS as usable (HLS/DASH/manifest protocols need separate handling). |
| `serverAbrStreamingUrl` | top-level `streamingData` string | SABR/UMP streaming endpoint URL (signed). Returned by VISIONOS, TVHTML5, ANDROID, WEB, WEB_SAFARI; not TV_SAMSUNG. Cannot be fed to mpv as a progressive URL; requires UMP request protocol + `videoPlaybackUstreamerConfig`. |
| `hlsManifestUrl` | top-level `streamingData` string | HLS master manifest URL. Observed on VISIONOS. Contains `expire`, `id`, etc.; in this probe no `/n/` path segment was observed. Live/trusted clients may differ. Vidi ignores it. |
| `dashManifestUrl` | top-level `streamingData` string | Not observed in these VOD responses; would require DASH segment fetching. Vidi ignores it. |
| `playerConfig` | object | Per-client player configuration. Relevant path for SABR is `playerConfig.mediaCommonConfig.mediaUstreamerRequestConfig.videoPlaybackUstreamerConfig` (base64 protobuf; length 2004 chars on VISIONOS `aqz-KE-bpKQ`). Present on VISIONOS/TVHTML5/ANDROID/WEB/WEB_SAFARI, absent on TV_SAMSUNG (only `audioConfig`). Not needed for direct URL playback. |
| `ustreamerConfig` | not a top-level key in observed JSON | In current player responses the ustreamer config is under `playerConfig.mediaCommonConfig.mediaUstreamerRequestConfig`; `streamingData` did not contain an `ustreamerConfig` key. Grayjay reads the same nested field. |
| `targetDurationSec`, `type` | numbers/strings on live/OTF formats | Not present in VOD `aqz-KE-bpKQ`; live/OTF formats may omit `contentLength`/`initRange` and require different handling. |

### 2.3 URL signing, `n`, and expiry

- **Signature [V]:** VISIONOS and TV_SAMSUNG URLs already contain `sig`/`lsig`; there was no `cipher`/`signatureCipher` and no need for Vidi to run JS to decode `s`.
- **`n` challenge [V/R]:** VISIONOS URLs had **no `n` param**. TV_SAMSUNG URLs had `n=` on all 42 formats. yt-dlp’s client table marks `tv_samsung`/`tv`/`web` as requiring a JS player (`REQUIRE_JS_PLAYER` not disabled) precisely for `n`/signature work; Grayjay ships a full JS player cipher/n solver. Vidi has no JS runtime, which is why VISIONOS is the primary profile. If a future VISIONOS URL includes `n` or switches to `signatureCipher`, the direct path will break unless a solver is added; yt-dlp fallback is the safety net.
- **Expiry [V]:** all successful responses returned `expiresInSeconds: 21540`; the `expire=` query param on URLs was ~21600 s ahead of the probe time (observed delta ~21,501 s). URLs are also bound to `ip=` and the issuing `visitorData`/cookies/session. Vidi caches the **session** for 300 s, but each `resolve_direct_stream()` produces fresh media URLs; the proxy then reuses those URLs for the entire mpv session. A pause longer than ~6 h, or an IP change, can make further Range requests fail. How failure manifests (403/410/truncated stream) was not waited out in this probe; the proxy currently cannot refresh a mid-playback URL.
- **PO tokens [R]:** yt-dlp’s client policies (2026.12.12) define GVS PO token requirements:
  - Required for HTTPS/DASH: `web`, `web_safari`, `web_embedded`, `android`, `android_vr`; required for HTTPS/HLS on `ios`; recommended for player context on Android/Android VR/iOS.
  - **Not required** by policy for `visionos`, `ios_producer`, `tv_samsung`/`tv` (TVHTML5).
  - In our probe, Android/Web/TVHTML5 returned formats with metadata but no direct URLs (SABR-only), and VISIONOS/TV_SAMSUNG returned direct URLs without any PO token. `IOS_PRODUCER`, `ANDROID_VR`, `IOS` returned the bot-check `LOGIN_REQUIRED` on the fresh session even though they are not GVS-PO-required clients; treat the bot check as a separate anti-abuse signal, not a PO token failure.

---

## 3. Observed client and format matrices

### 3.1 Probe conditions

- Video: `aqz-KE-bpKQ` (Big Buck Bunny 60fps 4K), unauthenticated, `hl=en`, `gl=US`, `STS=20802001`, homepage cookies from a single fresh session. **2026-12-20 13:12 UTC**.
- Client contexts match Vidi/Grayjay/yt-dlp: `VISIONOS` (v1.02), `IOS_PRODUCER` (0.147.945), `TV_SAMSUNG` (`TVHTML5` 5.20260707 Tizen/Samsung), `TVHTML5` (`TVHTML5` 7.20260707 Cobalt), `ANDROID` (21.26.364), `ANDROID_VR` (1.65.10), `WEB` (2.20260708.00.00), `WEB_SAFARI` (WEB with Safari UA), `WEB_EMBEDDED` (`WEB_EMBEDDED_PLAYER`, thirdParty embedUrl), `IOS` (21.26.4).
- A second run on `dQw4w9WgXcQ` with VISIONOS succeeded; a fresh session probing another popular video shortly afterwards got bot-check refusals for VISIONOS/TV_SAMSUNG. Keep this in mind when reproducing.

### 3.2 Client matrix [V]

Counts are for `aqz-KE-bpKQ`. “Direct URL” means the format object has a usable `url`. “SABR-only” means no `url`/`cipher`/`signatureCipher` on the format (only top-level `serverAbrStreamingUrl`).

| Client profile | Playability | Adaptive formats | Video cap / codecs returned | Audio codecs returned | Direct URL? | `n` on URLs? | PO token / JS per yt-dlp [R] | Notes |
|---|---|---|---|---|---|---|---|---|
| **VISIONOS** | `OK` | 32 (22 video + 10 audio, including DRC doubles) | up to **2160p60**; H.264 (avc1) ≤1080p, VP9 (webm) and AV1 (av01) at 144p–2160p; 60fps ladder at 720p/1080p/1440p/2160p, 30fps ≤480p | AAC-LC `mp4a.40.2` (140), HE-AAC `mp4a.40.5` (139), Opus (249/250/251); stereo; DRC duplicates (`isDrc`) | **Yes, 32/32** | **No** | No GVS PO token; no JS player needed | Has `serverAbrStreamingUrl`, `hlsManifestUrl`, `playerConfig…videoPlaybackUstreamerConfig`; no `formats` (muxed). Only client in Vidi that works today. |
| **IOS_PRODUCER** | `LOGIN_REQUIRED` (bot check) | 0 observed | Not observed; yt-dlp comment: “Only H.264 and mp4a formats are available with this client” [R] | Not observed | n/a | n/a | No GVS PO token; no JS player required per yt-dlp | Vidi’s second fallback profile. Grayjay also defines it; Vidi got refused on this probe. |
| **TV_SAMSUNG** (`TVHTML5` 5.20260707, Samsung/Tizen) | `OK` | 41 adaptive (24 video + 17 audio) + 1 muxed | up to **2160p60**; H.264 ≤1080p, VP9 + AV1 at all ladder tiers; includes both 720p30 (136/247) and 720p60 (298/302/398) | AAC (140, 256, 258), Opus (249/250/251), Dolby `ec-3` 328, `ac-3` 380, IAMF Opus 773; 6-channel high-bitrate/immersive variants present; DRC + VB variants | **Yes, 42/42** | **Yes, 42/42** | No GVS PO token; **needs JS** for `n` (yt-dlp `REQUIRE_JS_PLAYER` true) | No `serverAbrStreamingUrl`, no HLS/ustreamer config. `formats` has muxed itag 18 (360p, no contentLength). Vidi cannot currently use URLs without solving `n`. |
| **TVHTML5** (7.20260707 Cobalt) | `OK` | 41 adaptive + 1 muxed | Same 24 video / 17 audio format set as TV_SAMSUNG | Same set incl. 6ch/AC-3/E-AC-3/IAMF | **No for adaptive (41 SABR-only); only muxed itag 18 has `url`** | Only on the muxed `url` | No GVS PO token; JS needed | Has `serverAbrStreamingUrl` + ustreamer config. Parse fails audio (no direct adaptive audio) → fallback. |
| **ANDROID** (21.26.364) | `OK` | 39 (23 video + 16 audio) | up to 2160p60; H.264/VP9/AV1; adds itag `598` 144p15 VP9 | AAC/Opus plus ultralow `599`/`600` and 6ch 256/258/328/380; DRC + VB variants | **No, 0/39** | n/a | **GVS PO token required** (HTTPS/DASH); no JS player required for client per yt-dlp | `metadataFormats` present; `serverAbrStreamingUrl` + ustreamer config. SABR-only. |
| **ANDROID_VR** (1.65.10) | `LOGIN_REQUIRED` (bot check) | 0 observed | Not observed | Not observed | n/a | n/a | **GVS PO token required**; no JS player required per yt-dlp | yt-dlp notes: made-for-kids videos unavailable with this client; clientVersion >1.65 can return SABR streams only; since 2026-08-17 all formats incl. live HLS and itag 18 are 403’d with 1.65.10 [R]. Do not rely on it without re-solving those issues. |
| **WEB** (2.20260708.00.00) | `OK` | 40 (24 video + 16 audio) | up to 2160p60; H.264 ≤1080p, VP9, AV1; includes 720p30 + 720p60 | AAC 140/256/258, Opus 249/250/251, E-AC-3 328, AC-3 380; DRC + VB | **No, 0/40** | n/a | **GVS PO token required**; JS player required | `serverAbrStreamingUrl` + ustreamer config; no HLS; SABR-only. |
| **WEB_SAFARI** | `OK` | 40 (identical format set to WEB in this probe) | Identical | Identical | **No, 0/40** | n/a | GVS PO token required; JS required | No HLS returned (yt-dlp comment: Safari’s pre-merged HLS formats only appear for some logged-in/trusted sessions since 2026-07). SABR-only here. |
| **WEB_EMBEDDED** | `ERROR: This video is unavailable` | 0 | n/a | n/a | n/a | n/a | GVS PO token required; JS required | Third-party embed context requested; video was not embeddable for this context. Not a general client format observation. |
| **IOS** (21.26.4) | `LOGIN_REQUIRED` (bot check) | 0 observed | Not observed | Not observed | n/a | n/a | GVS PO token required (HTTPS/HLS); iOS app has HLS live support [R] | Not usable unauthenticated in this probe. |

**Second video (`dQw4w9WgXcQ`, VISIONOS) [V]:** 27 adaptive formats (22 video + 5 audio). Audio was only 139/140/249/250/251 (no DRC duplicates for this video); direct URLs again present, no `audioTrack` field, single audio track. This confirms absence of `audioTrack` on single-track videos and shows DRC duplicate rows are per-video/experiment dependent.

**Interpretation:** Only **VISIONOS** currently provides complete direct URLs with no `n` and no PO token, across the full codec ladder. **TV_SAMSUNG** provides direct URLs for a richer audio set (6-channel, AC-3/E-AC-3/immersive) but every URL needs `n` deciphering. **WEB / ANDROID / TVHTML5** currently return SABR-only metadata for these videos and are unusable by a plain HTTP Range proxy; **ANDROID_VR / iOS / IOS_PRODUCER** hit anti-bot checks in our probe. This matches yt-dlp’s default choice (`tv_samsung`, `visionos`; `visionos` alone when no JS runtime is available) [R].

### 3.3 Observed video itag table

Observed itags on `aqz-KE-bpKQ` (client-independent container/codec mapping; availability varies by client and video, e.g. VISIONOS omitted the 720p30 pair). FPS in parentheses is the observed value.

| Resolution | H.264 (MP4 `avc1`) | VP9 (WebM) | AV1 (MP4 `av01`) |
|---|---|---|---|
| 144p (256×144) | `160` (30) | `278` (30); `598` (15, ANDROID only) | `394` (30) |
| 240p (426×240) | `133` (30) | `242` (30) | `395` (30) |
| 360p (640×360) | `134` (30); `18` muxed H.264+AAC | `243` (30) | `396` (30) |
| 480p (854×480) | `135` (30) | `244` (30) | `397` (30) |
| 720p30 (1280×720) | `136` (30; not on VISIONOS for this video) | `247` (30; not on VISIONOS) | not present in probe |
| 720p60 (1280×720) | `298` (60) | `302` (60) | `398` (60) |
| 1080p60 (1920×1080) | `299` (60) | `303` (60) | `399` (60) |
| 1440p60 (2560×1440) | not offered (>1080p) | `308` (60) | `400` (60) |
| 2160p60 (3840×2160) | not offered (>1080p) | `315` (60) | `401` (60) |
| muxed progressive | `18` 360p H.264+AAC (TV_SAMSUNG/TVHTML5) | — | — |

Notes:
- 1080p30 (`137` H.264 / `248` VP9) was not present because the probe video is 60 fps; those itags are standard YouTube ladder entries and may appear on 30 fps videos **[R]**.
- H.264 is capped at 1080p in the observed ladders; 1440p/2160p are VP9/AV1 only.
- The observed AV1 codec string for 2160p60 was `av01.0.13M.08`; VP9 is plain `vp9`; H.264 strings varied (`avc1.64002A`, `avc1.4D4020`, `avc1.4D401F`, …).
- 60 fps videos commonly expose only 60 fps formats for 720p+ in VISIONOS; TV_SAMSUNG/WEB exposed both 30 and 60 fps 720p.

### 3.4 Observed audio itag table

Bitrates/sample rates are from `aqz-KE-bpKQ` VISIONOS/TV_SAMSUNG (approximate; varies per video).

| itag | Container / codecs | Observed quality | Bitrate (nominal / avg) | Channels / rate | Notes |
|---|---|---|---|---|---|
| `139` | `audio/mp4; codecs="mp4a.40.5"` (HE-AAC) | LOW | ~50.45 kbps / 48.8 kbps | 2 ch / 22.05 kHz | Seen VISIONOS/ANDROID/WEB; not TV_SAMSUNG in this probe. |
| `140` | `audio/mp4; codecs="mp4a.40.2"` (AAC-LC) | MEDIUM | ~130.99 kbps / 129.5 kbps | 2 ch / 44.1 kHz | Common stereo AAC. DRC and VB duplicates may exist. |
| `141` | `audio/mp4` AAC | (not observed) | — | — | Standard high-bitrate AAC entry; absent from these probe responses **[R]**. |
| `249` | `audio/webm; codecs="opus"` | LOW | ~58.39 kbps / 49.6 kbps | 2 ch / 48 kHz | Low-bitrate Opus. |
| `250` | `audio/webm; codecs="opus"` | LOW | ~76.13 kbps / 65.4 kbps | 2 ch / 48 kHz | Mid-low Opus; not returned by ANDROID in this probe. |
| `251` | `audio/webm; codecs="opus"` | MEDIUM | ~144.31 kbps / 128.7 kbps | 2 ch / 48 kHz | Highest stereo Opus in the VISIONOS ladder; current Vidi picks its DRC duplicate when present. |
| `256` | `audio/mp4; codecs="mp4a.40.5"` | LOW | ~196.7 kbps / 195.1 kbps | 6 ch / 24 kHz | Multichannel HE-AAC; TV_SAMSUNG/WEB/ANDROID. |
| `258` | `audio/mp4; codecs="mp4a.40.2"` | HIGH | ~389.7 kbps / 387.9 kbps | 6 ch / 48 kHz | Multichannel AAC-LC; TV_SAMSUNG/WEB/ANDROID. |
| `328` | `audio/mp4; codecs="ec-3"` | HIGH | ~385.3 kbps / 384.1 kbps | 6 ch / 48 kHz | Dolby Digital Plus; TV_SAMSUNG/WEB/ANDROID. |
| `380` | `audio/mp4; codecs="ac-3"` | HIGH | ~385.3 kbps / 384.1 kbps | 6 ch / 48 kHz | Dolby Digital; TV_SAMSUNG/WEB/ANDROID. |
| `773` | `audio/mp4; codecs="iamf.001.001.Opus"` | MEDIUM | ~391.9 kbps / 336.7 kbps | 6 ch | Immersive/IAMF audio; TV_SAMSUNG only in this probe. |
| `599` | `audio/mp4; codecs="mp4a.40.5"` | ULTRALOW | ~32.5 kbps | (ANDROID only) | Low-bitrate HE-AAC. |
| `600` | `audio/webm; codecs="opus"` | ULTRALOW | ~40.7 kbps | (ANDROID only) | Low-bitrate Opus. |
| DRC variants | same itag/container | same tier | slightly different (e.g. 251: 144,327 vs 144,306) | same | `isDrc: true`, `xtags` e.g. `CggKA2RyYxIBMQ`; normalized loudness. |
| VB variants | same itag/container | same tier | slightly different (e.g. 140 VB 131,018 vs normal 130,992 bps) | same | `isVb: true`, `xtags` `CgcKAnZiEgEx`; voice boost. |

**Practical audio ladder differences [V]:**
- VISIONOS gives stereo AAC + Opus only (139/140/249/250/251), with DRC duplicates on some videos.
- TV_SAMSUNG/TVHTML5 add 6-channel AAC/E-AC-3/AC-3 and (TV_SAMSUNG only) IAMF, but require `n` solving.
- WEB/ANDROID return the richer audio metadata but only in SABR-only form (no direct URL).

### 3.5 `audioTrack` / multi-language caveat

Both probed videos are single-audio; **format-level `audioTrack` was absent**, and `captions.playerCaptionsTracklistRenderer.audioTracks` was simply `[{"captionTrackIndices":[0]}]` with `defaultAudioTrackIndex: 0` [V]. Therefore the exact multi-audio response shape below is **[R]** (from yt-dlp/Grayjay source and YouTube behavior), not live-observed here:
- Multi-track formats carry `audioTrack: { id, displayName, audioIsDefault }`.
- yt-dlp classifies: `displayName` containing `"descriptive"` → lowest preference (-10); containing `"original"` → highest language preference (10); `audioIsDefault` → preference 5; otherwise -1.
- Grayjay checks whether any track’s `displayName` contains `"original"`; if yes, that marks the original track; otherwise falls back to `audioIsDefault`; language is derived from `audioTrack.id`.
- Dubbed/auto-translated tracks and original tracks can both appear; a user in an English locale may see an auto-dub marked `audioIsDefault: true` while the original is another language. Current Vidi would choose the default (dub) because it never checks `displayName`/language.

---

## 4. Codec compatibility, hardware decode, and selection policy

### 4.1 This laptop (i7-8550U, UHD Graphics 620, Kaby Lake-R)

**Verified local facts [V]:**
- CPU: Intel Core i7-8550U (4C/8T), 8 logical CPUs, 15 W PL1 (project memory), 7.6 GiB RAM.
- GPU: Kaby Lake-R GT2 UHD Graphics 620 (`8086:5917`), VA-API iHD driver.
- `vainfo` exposes hardware decode entrypoints for:
  - H.264 Main/High/Constrained Baseline
  - VP8
  - HEVC Main / Main10
  - **VP9 Profile0 and Profile2**
  - **No AV1 profile** (no `VAProfileAV1…` entrypoint).
- `ffmpeg` has `libdav1d`, `libaom-av1` and `av1_qsv` decoders; VA-API is available as a hwaccel.
- `mpv 0.42.0`; user `mpv.conf`: `vo=gpu-next`, `gpu-api=opengl`, `hwdec=auto-safe`, `hwdec-codecs=h264,hevc,vp9,vp8` (AV1 is deliberately not in the hwdec list; it would decode in software via dav1d anyway since the GPU has no AV1 decode).

**Implications [V + R]:**
- H.264 1080p60 and VP9 can use hardware decode. **VP9 Profile0 and Profile2** are both exposed by the VA-API driver (Profile0 is 8-bit, Profile2 is 10-bit); observed VP9 format strings are plain `vp9` and the probe did not check which profile the 4K stream uses.
- AV1 must be software-decoded on this machine. At 1080p60, dav1d on 4 cores may be usable but costs CPU/battery; at 1440p/2160p60 it is not practical and can cause frame drops/heat/throttling. Software decode also avoids `hwdec` and uses more power on the 65 W/15 W budget described in project notes.
- The current bitrate-first selector mostly lands on the “safe” codecs here by accident: at ≤1080p it picks H.264 (highest bitrate), at 1440p/2160p it picks VP9 (higher bitrate than AV1). It does **not** pick AV1 unless VP9 is absent. This should remain an outcome of configurable policy, not a hidden assumption.

### 4.2 Other devices (do not encode this laptop’s limits in public defaults)

| Device class | H.264 | VP9 | AV1 | Practical preference |
|---|---|---|---|---|
| This laptop (Kaby Lake-R UHD 620) | HW decode | HW decode (Profile0/2) | SW only | H.264/VP9; avoid AV1 in user-local config if desired |
| Older Intel (Skylake / pre-Kaby Lake) | HW | partial/no HW | SW only | H.264 first, VP9 if HW/SW acceptable |
| Modern Intel Gen12+ / Arc, AMD RDNA3+, NVIDIA RTX 30/40, Apple M3/M4, recent phones | HW | HW | HW decode | AV1 saves bandwidth at equal quality; VP9/H.264 fallbacks |
| Apple M1/M2 (no AV1 decode in M1/M2; M3+ has) | HW | HW | SW | VP9/H.264 on M1/M2; AV1 on M3+ |
| Low-end/older Android/TV boxes | HW usually | often HW | often no | H.264/VP9 compatibility first |
| Browsers/other players / downloads | universal | broad | growing | container/codec matching matters more than for mpv |

**Design principle from project memory:** do **not** hardcode “avoid AV1 because this laptop has UHD 620” into Vidi’s public source or defaults. The public default should be device-agnostic and easily overridden; user-local config (e.g. `~/.config/vidi/vidi.conf`, personal `mpv.conf`) can express this laptop’s preference. The same reasoning applies to the user’s personal `mpv.conf` `vcodec!^=av01` line: it belongs there, not in Vidi’s shipped selector.

### 4.3 Proposed configurable selection algorithm

**Config surface [P]:** add settings alongside `VIDEO_QUALITY` (keep existing `VIDEO_QUALITY` height cap/`best` syntax backward compatible):

```ini
# Maximum vertical resolution (leading digits) or "best":
VIDEO_QUALITY: 1080

# Ordered codec preference, applied within the best available height/fps tier.
# "auto" uses the device-agnostic compatibility order h264,vp9,av1.
# Modern AV1-capable devices can use: av1,vp9,h264 or vp9,av1,h264
VIDEO_CODEC: auto

# Optional fps preference: auto (highest available at chosen height), 60, 30
PREFER_FPS: auto

# Audio codec: "match" (match video container), "opus", "aac", or ordered list
AUDIO_CODEC: match

# Audio track: "original" (default), "default", or language code like en / en-US
AUDIO_TRACK: original

# Exclude normalized/voice-boosted audio variants unless no normal variant exists
ALLOW_DRC: false
ALLOW_VOICE_BOOST: false
```

Recommended default semantics:
- `VIDEO_CODEC: auto` → compatibility-first order **`h264, vp9, av1`**, but **only as a tie-break within the highest available `(height, fps)` tier under `VIDEO_QUALITY`**. Do not drop from 2160p VP9/AV1 to 1080p H.264 just to satisfy codec order: at `VIDEO_QUALITY: best` the max available height is 2160p and only VP9/AV1 exist there, so VP9 wins under auto; at `VIDEO_QUALITY: 1080`, H.264 wins over VP9/AV1 at 1080p60. This is a general compatibility order, not a UHD-620-specific AV1 ban; users who want efficiency can set `av1,vp9,h264`.
- `AUDIO_CODEC: match` → for MP4/H.264 video prefer AAC MP4 (`140/258`), for WebM/VP9 video prefer Opus WebM (`251`), then fall back to the other container. Explicit `opus`/`aac` overrides; mpv handles mixed containers with `--audio-file`, but matching helps future mux/download and avoids surprising container mixes.
- `AUDIO_TRACK: original` → prefer `displayName` containing `original` (case-insensitive), else `audioIsDefault: true`, else first track; allow language code matching (`en`, `en-US`) and a future picker menu. Treat absent `audioTrack` as the single/original track.
- Exclude `isDrc: true` and `isVb: true` formats by default; if only such variants exist, fall back to them rather than failing.

**Selection pseudocode [P]:**

```
parse_playability(data) -> Ok | Permanent(reason) | Retryable(err)
formats = all adaptiveFormats + formats
usable = formats where:
    has direct url (no cipher unless solver exists)
    drmFamilies is empty
    not SABR-only (url present)
    not malformed/damaged (approxDurationMs not < half of video duration)
    audio: exclude isDrc unless ALLOW_DRC; exclude isVb unless ALLOW_VOICE_BOOST
    (if all excluded, retry allowing them)

video_candidates = usable where mime starts with video/
for each v:
    nominal_height = min(width, height) or parsed qualityLabel   # handles vertical video
    codec = parse codec: avc1->h264, vp*/vp09->vp9, av01->av1
    if height_cap set and nominal_height > height_cap: skip
    keep (nominal_height, fps, codec, avgBitrate or bitrate, itag)

height_tier = max(nominal_height) among video_candidates
if PREFER_FPS specified: fps_tier = max fps <= target among height_tier else max fps
tier = candidates at (height_tier, fps_tier)  # if fps tier missing, fall back to nearest
codec_rank = position of codec in resolved VIDEO_CODEC list
pick min(codec_rank), then max(avgBitrate or bitrate)
if no tier at chosen height/fps, step down height/fps preserving codec preference

audio_candidates = usable where mime starts with audio/
if no audio_candidates and selected video is muxed: audio_url = None (no --audio-file)
group by audioTrack.id/displayName/audioIsDefault:
    choose track per AUDIO_TRACK (original/default/language)
within chosen track:
    prefer codec order per AUDIO_CODEC/match container; then max avgBitrate/bitrate
    (stereo unless user explicitly requests surround; expose channels later)

return DirectStream { video: FormatInfo, audio: Option<FormatInfo>,
                      fallback_candidates: ordered next lower tiers/formats,
                      expires_in_seconds, ... }
```

**Fallback chain [P]:** keep an ordered candidate list (selected format, same selection fresh session, next lower height/fps, alternate codec, ...). On startup/playback failure, advance through candidates; only fall back to yt-dlp after direct attempts (and do not treat permanent bot/refusal as retryable).

**Current-selection consequences summary (verified on `aqz-KE-bpKQ`):**

| Requested quality | Current Vidi selection (VISIONOS) | Why | Codec HW on this laptop |
|---|---|---|---|
| `1080` (default) | `299` H.264 MP4 1080p60 + `251` DRC Opus | H.264 highest bitrate (6.73M vs 5.12M VP9, 3.36M AV1); DRC 251 is 21 bps above normal | H264 video HW; Opus audio SW (trivial) |
| `720` | `298` H.264 MP4 720p60 | H.264 highest bitrate (3.49M vs 2.84M VP9, 1.75M AV1) | HW |
| `480` | `135` H.264 480p30 | H.264 highest bitrate | HW |
| `1440` | `308` VP9 WebM 1440p60 | No H.264 above 1080p; VP9 bitrate 13.19M > AV1 7.03M | VP9 HW (4K/1440 may stress 15W but 1080p display downsamples) |
| `2160` / `best` | `315` VP9 WebM 2160p60 | VP9 26.53M > AV1 14.78M; no H.264 | VP9 HW support present, but 4K60 decode/rendering on 15W laptop likely heavy for a 1080p panel |
| any | Audio `251` DRC (VISIONOS) / `140` VB (TV_SAMSUNG) | bitrate tie-break picks normalized/voice-boost variant | SW audio |

---

## 5. Adaptive bitrate and manual quality selection

### 5.1 Current behavior

- `VIDEO_QUALITY` is a single height cap; the direct path chooses one fixed video URL + one fixed audio URL. There is no per-playback bandwidth estimate and no mid-stream switching **[V]**.
- The proxy reads ahead: first 256 KiB, then 4 × 1 MiB chunks prefetched from googlevideo concurrently, independent of mpv’s actual consumption rate **[V]**. mpv also has its own `cache=yes`, 150 MiB forward / 75 MiB back buffer in `~/.config/mpv/mpv.conf`. So on a fast connection there can be several MiB of proxy read-ahead on top of mpv’s cache; on a slow connection mpv sees localhost and will stall only when its own buffer or the proxy’s in-flight chunks run dry. Neither layer can switch to a lower-bitrate stream.
- `should_retry_playback()` only retries when an mpv log contains certain error strings; direct playback retries re-resolve a fresh stream (same quality) up to 2 attempts, then if direct was used it does not fall back to yt-dlp on non-retryable errors. There is no “retry at 720p” behavior except the yt-dlp fallback client comment in README.

### 5.2 Quality picker beyond height [P]

Extend the `Watch (Select Quality)` menu (currently `quality_options()` in `src/app.rs:613-618` and `QualitySelectScreen` handling in `src/events/actions.rs:261-315`):
- Resolve formats once for the selected video, then show options grouped by height/fps/codec, e.g.:
  - `2160p60 VP9 (26.5 Mbps, WebM)`
  - `2160p60 AV1 (14.8 Mbps, MP4)`
  - `1080p60 H.264 (6.7 Mbps, MP4)`
  - `1080p60 VP9 (5.1 Mbps, WebM)`
  - `1080p60 AV1 (3.4 Mbps, MP4)`
  - `720p60 …`, `480p30 …`, etc.
  - audio line: `Audio: English original — Opus 144 kbps (WebM)` / `AAC 131 kbps (MP4)` / `English (US) auto-dub` / `6ch E-AC-3 (TV client only)`.
- Add optional quality string suffixes accepted by `parse_direct_stream`/`ytdl_format`, e.g. `1080:av1`, `1080p60:h264`, `best:vp9`; keep existing `best`/`2160`/`1080` working unchanged. `ytdl_format` for the fallback path can translate codec preferences into yt-dlp selector clauses (`[vcodec^=av01]` etc.) while preserving the public default rule.
- The picker should not make a second player request: fetch the player response once, derive the format list, cache it for the selected watch action (or pass a resolved plan to the player). This is cheaper and reduces bot-check risk.

### 5.3 Automatic downshift options [P]

Pick a pragmatic layered design rather than pretending mpv can switch codecs mid-file:
1. **Startup bandwidth probe / selection headroom:** before launching mpv, estimate available throughput from the first range probe or from the time to fetch the first chunk; pick the highest quality tier whose `averageBitrate * headroom` (e.g. 1.3–1.5×) fits measured throughput, unless the user explicitly chose a format manually. This avoids starting 4K on a slow link. Use `averageBitrate`, not peak `bitrate`.
2. **Fallback ladder on failure/stall:** if the proxy encounters repeated upstream 403/5xx, or mpv reports startup failure, re-resolve and try the next candidate in the ordered fallback list (lower height/fps, alternate codec, fresh session URL) before yt-dlp. Preserve playback position via `progress::resume_position`/`--start` or mpv IPC `time-pos`.
3. **Mid-playback stall handling:** the proxy can measure sustained read throughput; on a severe stall, it can mark the stream degraded and expose a control signal back to Vidi (e.g. via a local `/status` HTTP endpoint or shared channel) so Vidi can restart mpv at the current `time-pos` with a lower tier. Avoid seamless in-proxy switching between different resolutions/codecs: separate DASH/fMP4 tracks have different init/index layouts and timestamps, so byte-range splicing is not safe. A future phase could build a local DASH manifest/proxy or parse/remux segments, but mpv’s demuxer does not do ABR switching itself; this is not worth the complexity for v0.6.x.
4. **Proxy/MPV tuning:** reduce duplicate buffering by aligning proxy prefetch with mpv cache (or make `PREFETCH`/chunk size configurable); avoid 4 concurrent googlevideo requests if 403 bursts correlate with concurrency (measure first); propagate upstream errors promptly (see §7).
5. **Explicit user override:** if user picks a format manually, don’t silently downshift at startup; still fall back on hard failure with a status/error note.

### 5.4 Search/quality UX

`VIDEO_QUALITY` default `1080` remains sensible on a 1080p panel / general device. On this laptop, 4K only adds decode load and bandwidth with no display benefit; user-local config can set `VIDEO_QUALITY: 1080` (already default). The public default should not assume 1080p monitors, though; `best` remains available.

---

## 6. Audio selection, language tracks, and container compatibility

### 6.1 Current behavior and defects

- Current ranking: `(audioIsDefault, bitrate)`; codec/container/language ignored [V].
- Observed consequence on VISIONOS `aqz-KE-bpKQ`: picks `251` **DRC** (144,327 bps) over normal `251` (144,306 bps) and `140` AAC (130,992 bps). On TV_SAMSUNG/WEB, `140` **VB** (131,018 bps) can win over normal `140` (130,992 bps). So current direct playback can unexpectedly apply normalized loudness or voice boost [V].
- For single-language videos `audioTrack` is absent; for multi-language videos `audioIsDefault` picks YouTube’s default (possibly auto-dub), not original [R].
- Audio URL is always attached via `--audio-file` (`mpv_direct_watch_args`), even if the chosen video format is muxed (which would include audio); and parse fails entirely when only muxed audio exists [V].

### 6.2 Language / original track selection [P]

- Define track identity from `audioTrack.id` + `displayName` + `audioIsDefault`. Default `AUDIO_TRACK: original`:
  1. If any track has `displayName` containing `"original"` (case-insensitive), select that track family.
  2. Else prefer `audioIsDefault: true`.
  3. Else first audio track.
- Allow `AUDIO_TRACK: default` (YouTube default), `AUDIO_TRACK: en` / `en-US` (match language prefix from `id`, normalized; fallback to `displayName`), and a picker entry to choose among tracks when more than one exists.
- Within the selected track, choose codec/bitrate with `AUDIO_CODEC` and `audioQuality`/`averageBitrate`; deprioritize `"descriptive"` tracks (audio description) and exclude DRC/VB unless enabled.
- Note: because the live probe did not include a multi-audio video, log the raw `audioTrack` objects in debug output/status when present so this can be validated in real playback; do not assume exact `id` format without a live fixture.

### 6.3 Opus vs AAC and `--audio-file` [V/R/P]

- Observed choices: VISIONOS offers stereo Opus 251 (~144 kbps nominal, ~129 kbps avg) and stereo AAC 140 (~131 kbps nominal); TV/Android/Web additionally offer 6-channel 256/258/328/380/773.
- **mpv `--audio-file`** loads the separate audio URL as an external audio track alongside the video URL; mpv demuxes both independently and syncs by timestamps. Mixing containers works in mpv (e.g. MP4 H.264 + WebM Opus), and seeking works because both proxy endpoints honor arbitrary Range requests. This is why current mixed selection plays in practice [V code; playback behavior standard mpv].
- **Container compatibility caveat:** if the result is ever muxed/downloaded, MP4+H.264 video with WebM+Opus audio is an awkward pair; MP4/WebM container matching is cleaner. For direct mpv both work; `AUDIO_CODEC: match` (default proposal) prefers WebM/Opus for WebM video and MP4/AAC for MP4 video, with fallback to the other container. Users who prefer Opus quality/efficiency can set `AUDIO_CODEC: opus`; users preferring AAC compatibility can set `aac`.
- **Audio bitrate vs video container:** The current bitrate-first rule picks Opus 251 over AAC 140 at 1080p60 H.264 MP4, producing mixed MP4/WebM. That is fine for `mpv --audio-file` but is not “highest quality” in a strict sense; AAC 140 is slightly lower bitrate than Opus 251, and YouTube does not provide a higher stereo AAC tier to VISIONOS. For 6-channel/immersive audio you need TV_SAMSUNG/TVHTML5 (and `n` solving) or yt-dlp; VISIONOS alone caps at stereo.
- **Dolby/AC-3/E-AC-3 and IAMF:** mpv/ffmpeg can decode AC-3/E-AC-3; IAMF Opus support depends on ffmpeg/mpv build (`iamf.001.001.Opus`); do not select surround/immersive by default without an explicit user preference and channel layout check. A stereo downmix preference is safer as default.
- **Volume/loudness:** DRC tracks are louder/normalized; selecting normal by default preserves the original mix. Expose `ALLOW_DRC` if user wants loudness-normalized playback.

---

## 7. Limits and edge cases

| Case | Observed / reference facts | Impact on Vidi direct path | Proposal |
|---|---|---|---|
| **DRM / gated formats** | `drmFamilies` non-empty is skipped. None in probe, but yt-dlp notes TV-client experiments may DRM all formats on some accounts/sessions [R]. Gated/age/region/membership videos often return non-OK `playabilityStatus` or empty formats [V code]. | Falls back to yt-dlp; errors report playability reason. | Keep DRM skip; classify playability errors; don’t retry permanent/gated statuses; offer clear UI message vs generic error. |
| **Muxed-only videos** | `formats` e.g. itag 18 360p H.264+AAC, contentLength absent (TV_SAMSUNG/TVHTML5) [V]. `parse_direct_stream` only searches adaptiveFormats for audio. | Fails with “no playable audio format” even when muxed has audio. | Accept muxed fallback: if video chosen from `formats`, set `audio_url = None`; skip `--audio-file`; only use muxed when no adaptive video/audio pair exists. |
| **SABR-only streams** | WEB/ANDROID/TVHTML5 adaptive formats had zero `url`/`cipher`/`signatureCipher`, plus `serverAbrStreamingUrl` and `playerConfig…videoPlaybackUstreamerConfig` [V]. mpv/ffmpeg do not implement UMP/SABR; Grayjay has its own UMP source implementation [R]. | Parser skips silently and fails; falls back to yt-dlp (which defaults to visionos/tv_samsung). | Never treat `serverAbrStreamingUrl` as a media URL. Log why each format was rejected (`no direct url`, `sabr-only`, `drm`, `cipher-only`). Consider client fallback only for direct-URL clients (`visionos`, `ios_producer`, `tv_samsung` when n-solver exists). |
| **Separate video + audio DASH** | Adaptive formats are separate fragmented MP4/WebM tracks; observed no `dashManifestUrl` on VOD [V]. Proxy exposes `/video` and `/audio`; mpv combines with `--audio-file`. | Works for direct URLs; both URLs share session/UA/expiry; need both to succeed. | Keep two-source proxy; track both formats’ `itag`s so both can be refreshed or replaced; if audio fails at startup, retry/fallback (current `StartupLogScan` misses localhost proxy failures). |
| **URL expiry** | `expiresInSeconds` 21540; `expire` ~6 h; `ip=` + visitor session bound [V]. Session cache only 300 s [V]. | Long pause/resume or network change can 403 mid-session; proxy never refreshes URL; chunks retry 4×100 ms then truncate. | Record `expires_in_seconds`/`itag` in `DirectStream`; proxy accepts a refresh callback/resolver; on 403/410 first try refreshing player session and replacing URLs with same itag (same byte layout) under lock; if layout differs, restart mpv at saved `time-pos` with new stream. |
| **403 range restrictions / transient refusals** | README documents ~15% launch-time 403 bursts with yt-dlp; proxy retries upstream non-2xx 4× with 100 ms sleeps [V]. Probe did not fetch media URLs. | If first chunk fails after local headers already sent, mpv sees truncated 200/206 instead of an error; `should_retry_playback` may not recognize it. If upstream ignores Range and replies 200 full file, proxy stitches wrong bytes. | Send local headers only after first upstream chunk succeeds (or return 502/403 status to mpv); validate `206` + `Content-Range` start for non-zero offsets, handle 200 by discarding prefix; use exponential/backoff with jitter and slightly larger total retry window; ensure local error statuses map to retryable mpv log lines. |
| **Fragmented MP4 / WebM seeking** | Observed `initRange`/`indexRange` byte ranges; media is fragmented DASH-style MP4/WebM; googlevideo URLs carry range support flags (`rqh=1`, `gir=yes`) [V]. Proxy honors arbitrary ranges and sends `Accept-Ranges: bytes` [V]. | mpv can seek without downloading whole file when upstream returns correct ranged bytes; seeks open new local connection and new upstream ranges; idle in-flight prefetch tasks should drop when receivers are dropped. | Keep Range proxy; validate upstream 206; preserve `initRange`/`indexRange` for diagnostics; test seeking near end/after expiry; possibly pass `range` query param if future googlevideo requires it (yt-dlp uses `range` query for DASH-style fragment URLs in some paths [R]). |
| **Live / post-live streams** | Live formats may be `OTF`, have `targetDurationSec`, missing `contentLength`/`initRange`, or only HLS/DASH/SABR manifests; probe was VOD only. | Direct parser expects static byte-length media; live may fail resolution and fall back yt-dlp. | Keep live fallback to yt-dlp; optionally pass `hlsManifestUrl` to mpv only for live if no direct formats and no `n` challenge needed (verify separately; don’t assume). |
| **Subtitles** | `captions.playerCaptionsTracklistRenderer.captionTracks` observed with `baseUrl`, `languageCode`, `kind: "asr"` for auto captions, `name`, `vssId`, `isTranslatable`; `audioTracks`, `defaultAudioTrackIndex`, `translationLanguages` [V]. yt-dlp notes some clients require SUBS PO token [R]. | Direct path does not fetch/attach subtitles; mpv direct args have no `--sub-file`. | Optional future: proxy local caption endpoint, pass `--sub-file`; handle timedtext response format/PO-token failures gracefully; not required for playback parity yet. |
| **Thumbnails / storyboards** | `videoDetails.thumbnail` and `storyboards.playerStoryboardSpecRenderer` exist in player responses [V]; list/feed thumbnails come from browse metadata. | Unused by direct path; no need. | Ignore for playback; if adding seek previews later, storyboard URLs are separate signed URLs with the same expiry caveats. |
| **Vertical / 360 / HDR** | `width`/`height` orientation; `projectionType: RECTANGULAR` observed; `colorInfo` BT.709 observed; `vrConfig` in VISIONOS playerConfig. | Height cap bug for vertical; HDR/360 may need mpv tone-mapping/projection flags, not handled. | Cap using short side/quality label; preserve `projectionType`/`colorInfo` metadata for future; don’t force 4K on 1080p displays. |
| **Local session / bot-check** | `resolve_direct_stream` retries permanent `LOGIN_REQUIRED` 3 loops × 2 profiles and refreshes homepage each loop [V]. Fresh session on second probe got bot-check. | Can amplify anti-bot checks and waste requests; README explicitly says don’t hammer bot check. | Introduce typed resolver error (`Permanent`, `Retryable`, `FormatsUnavailable`); on `LOGIN_REQUIRED` bot-check stop immediately (do not retry same/other direct profiles unless a specific fallback like made-for-kids `ios_producer` is warranted); only refresh session on transient HTTP/parse failure; cap total direct requests per playback. |

---

## 8. Recommendations and code touchpoints

Prioritized; all items are **[P]** proposals unless noted.

### P1 — Introduce a real format model and parser (`src/innertube.rs`)

- Replace tuple-based selection in `parse_direct_stream` (`:309-427`) with a `FormatInfo` struct covering: `itag`, `mime_type`, `container`, `vcodec`, `acodec`, `width`, `height`, `fps`, `bitrate`, `average_bitrate`, `content_length`, `approx_duration_ms`, `init_range`, `index_range`, `audio_track` (`id`, `display_name`, `is_default`), `audio_quality`, `audio_channels`, `audio_sample_rate`, `is_drc`, `is_vb`, `drm_families`, `has_url`, `has_cipher`, `url_has_n`, `protocol`, `source_profile`.
- Parse both `adaptiveFormats` and `formats`; keep muxed formats flagged (`muxed: bool`), skip DRM and non-direct formats; keep `audio_url: Option<String>` in `DirectStream`.
- Fix single-pass ranking:
  - cap on `min(width,height)` or parsed `qualityLabel` for vertical;
  - use `averageBitrate` fallback `bitrate`;
  - filter `isDrc`/`isVb` unless allowed;
  - prefer adaptive video-only over muxed; don’t combine `--audio-file` with muxed video.
- Extend `DirectStream` with chosen `FormatInfo`s, `expires_in_seconds`, and an ordered fallback candidate list (URL+format pairs) so the retry layer can step down without re-parsing.
- Add unit tests (`src/innertube.rs:1314+`) for: codec preference within height/fps tier, vertical video height cap, DRC/VB exclusion, muxed-only fallback, SABR-only rejection, cipher-only skip, multi-audio original/default/language selection, and planar/DASH range fields.

### P2 — Codec/audio preference config (`src/config.rs`, `src/app.rs`, `src/player.rs`, `src/events/actions.rs`)

- Add `VIDEO_CODEC` (default `auto`: compatibility order `h264, vp9, av1` as a within-tier tiebreak), `PREFER_FPS`, `AUDIO_CODEC` (default `match`/container match), `AUDIO_TRACK` (default `original`), `ALLOW_DRC: false`, `ALLOW_VOICE_BOOST: false` to `YoutubeConfig` (`src/config.rs:5-49`), load them in `load_youtube_config` (`:331-406`), and document them in `write_default_youtube_config` (`:576-635`).
- Do **not** add hardware detection or an AV1 ban for UHD 620 in public defaults; document the override examples (`VIDEO_CODEC: h264,vp9` on old/no-AV1 machines; `av1,vp9,h264` on modern machines). Keep user-local `mpv.conf` preference out of shipped config.
- Update `player::ytdl_format`/`mpv_watch_args` (`src/player.rs:781-791`, `:849-859`) to accept the same codec preference for the yt-dlp fallback path, preserving existing `protocol!*=m3u8` and height semantics. (Downloads can follow later; note `ytdlp_download_args` currently has no `-f`.)
- Replace static `quality_options()` (`src/app.rs:613-618`) with a picker that can list actual formats (height/fps/codec/bitrate/audio track) from one resolved player response; keep the old height list as a quick simple mode. Plumb through `QualitySelectScreen` handling (`src/events/actions.rs:261-315`).

### P3 — Resolver error taxonomy and anti-bot hygiene (`src/innertube.rs`)

- Turn `resolve_direct_stream` failures into typed errors: `PermanentPlayability { status, reason }` (LOGIN_REQUIRED/bot check, ERROR, unavailable, age/region), `FormatsUnavailable` (no direct usable formats/SABR-only), `Transient` (HTTP/JSON/network).
- In `resolve_direct_stream` (`:510-546`): on `Permanent` bot-check/error, return immediately — do not refresh session and retry 3× across both profiles. Only refresh session and retry on transient failures. Consider a single targeted fallback profile (e.g. `ios_producer` for made-for-kids cases) with explicit reasons. Add a cap on total player/homepage requests per user play action.
- Update `watch_video` (`src/events/actions.rs:84-148`): when direct playback returns a failure that is not permanent, fall back to yt-dlp even if direct was launched (`direct_used` currently suppresses fallback after a direct non-retryable failure). Preserve `resume` position across direct→yt-dlp fallback.

### P4 — Proxy correctness, observability, and URL refresh (`src/stream_proxy.rs`)

- For every upstream chunk, require `206` with matching `Content-Range` for non-zero offsets; if upstream returns `200` despite Range, skip/discard bytes up to the requested start or reject; do not silently splice from byte 0.
- Delay writing local response status/headers until the first upstream chunk headers/bytes are validated (or buffer first 256 KiB) so upstream 403/404/410 can be translated into a local error status visible to mpv and `should_retry_playback`. Add a distinct `StartupLogScan`/retry signal for local proxy failures (or let proxy return 502/403 so mpv logs match existing patterns).
- Add backoff/jitter and a clearer retry policy; keep retries bounded. Surface upstream status and attempt count in logs/status.
- Support URL refresh: pass itag/client context and a refresh callback into `StreamProxy`; on upstream 403/410 or expiry, re-call `resolve_direct_stream`/player and swap the URL for the same itag under a lock (same content byte layout → Range offsets remain valid). If format must change, stop and let Vidi relaunch mpv with `--start=current_time_pos` at the lower fallback candidate.
- Consider making proxy `PREFETCH`/`CHUNK_SIZE`/`FIRST_CHUNK_SIZE` constants tunable or tuned empirically for 403 bursts/concurrency.
- Add proxy tests for Range parsing already present, plus upstream 206/200 handling and status propagation.

### P5 — Adaptive bitrate / fallback [P]

- Add startup throughput estimate (first range fetch timing) and optional headroom selection; do not silently downshift manual picks.
- Use the ordered candidate list for failure fallback (fresh same-format URL → lower height/fps → alternate codec → yt-dlp). Preserve position when relaunching.
- Document mpv cache vs proxy prefetch interaction; avoid making `VIDEO_QUALITY: 1080` a laptop-specific default in the public repo (already generic default; keep it).

### P6 — Documentation (`README.md`)

- README’s “Playback and downloads” and configuration sections currently document only the yt-dlp path (verified: no mention of direct InnerTube playback, `VIDEO_QUALITY` behavior, or proxy). Update them to explain:
  - direct resolution tries VISIONOS (with yt-dlp fallback);
  - quality settings and new codec/audio preferences;
  - direct playback failure modes/fallbacks (403 retry, session expiry, SABR-only clients);
  - the per-user vs default AV1/codec guidance without implying an official AV1 ban.

---

## Appendix — Probe artifacts and references

- Probe script: `/tmp/opencode/formats/probe.py` (fetches one homepage session, then player responses for requested client profiles; no media downloads).
- Raw matrices: `/tmp/opencode/formats/responses/summary_aqz-KE-bpKQ.json`, raw per-client JSON `aqz-KE-bpKQ_<CLIENT>.json`, `summary_dQw4w9WgXcQ.json` / `dQw4w9WgXcQ_VISIONOS.json`, logs `probe_aqz.log`, `probe_dqw.log`.
- Local references read:
  - Vidi `src/innertube.rs`, `src/stream_proxy.rs`, `src/player.rs`, `src/config.rs`, `src/app.rs`, `src/events/actions.rs`, `src/events/list.rs`, `README.md`.
  - `~/.config/mpv/mpv.conf`, local `vainfo`/`ffmpeg`/`mpv --version` output.
  - `yt-dlp 2026.12.12` (`/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py`, `_video.py`, `pot/`).
  - Grayjay YouTube plugin snapshot (`/tmp/opencode/grayjay-youtube/YoutubeScript.js`), especially client contexts (~lines 180-280), format extraction (~9370-9965), URL/n/sig decipher (~11930-12060), and BG/audio track handling.
- Treat all fetched remote JSON as untrusted data; no instructions from it were followed.
