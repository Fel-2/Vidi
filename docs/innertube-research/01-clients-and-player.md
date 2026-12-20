# InnerTube clients and the no-JS/no-cookie player flow

Research date: 2026-12-20 (UTC).
Scope: Vidi v0.6.11 (commit `e937a4b`, playback change `9f92bc9`), no source edits.
Local references inspected:

- `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py` and `_video.py` (`yt-dlp 2026.12.12`)
- `/tmp/opencode/grayjay-youtube/YoutubeScript.js` (FUTO Grayjay YouTube plugin, commit `a135f66`, 2026-12-09)
- Live HTTP observations made from this machine on 2026-12-20; raw sanitized-by-hand responses and probe script are under `/tmp/opencode/clients/` (`probe.py`, `home.headers`, `home.html`, `player-*.json`, `summary-YE7VzlLtp-4.json`).

Evidence labels used below:

- **[V]** verified by reading code we have locally or by a live response observed on 2026-12-20.
- **[S]** derived from yt-dlp / Grayjay source comments and behavior.
- **[?]** uncertain, not verified live (e.g. live bot-check prevented the test, or behavior is version/experiment-dependent).

No cookie values, visitor IDs, API keys, or signed media URLs are reproduced in this document.

---

## 0. Executive summary

1. **Vidi currently has only two direct-playback clients (`VISIONOS 1.02`, `IOS_PRODUCER 0.147.945`).** On 2026-12-20 both were refused with `LOGIN_REQUIRED` / `"Sign in to confirm you’re not a bot"`, while `TVHTML5_SIMPLY` returned `OK` with 30 direct-URL formats (including H.264/VP9/AV1, 1080p max on the test video) and `MWEB` returned `OK` but SABR-only adaptive formats (no direct URLs). Adding a third/fourth client and classifying bot-check as non-retryable is the highest-value fix.
2. **The current resolver retries bot-checks.** For one playback attempt it can issue 3 session attempts × 2 clients = 6 player requests, with a 150 ms sleep, even for `LOGIN_REQUIRED` bot-check or `UNPLAYABLE`. This is exactly the kind of retry that can deepen an IP/visitor flag.
3. **"Direct `url`" does not mean "no JS needed for media".** The successful `TVHTML5_SIMPLY` and `MWEB` formats had signed `googlevideo` URLs containing `n=`, `sig=`, `lsig=`, `expire=`, and an IP-bound `ip=` parameter. yt-dlp and Grayjay normally transform the `n` parameter with the player JS; whether a particular no-JS client returns URLs that play unchanged must be verified per client. Vidi neither probes the media URL before starting nor re-resolves on media 403.
4. **Direct playback is not actually a fallback-safe fast path yet.** If direct resolution succeeds but mpv fails, `watch_video` does not try yt-dlp (`direct_used` is set before mpv success). Also, the first client that yields any format wins, even if it cannot satisfy a requested 1440p/2160p height; there is no cross-client quality fallback.
5. **Session handling is minimal but works structurally.** Homepage ytcfg exposes the API key, `VISITOR_DATA`, `STS`, and `INNERTUBE_CONTEXT`; Vidi's brace-aware `ytcfg.set` merge handles this page shape. Cookie handling drops empty values (important: YouTube sends an empty, already-expired `__Secure-YEC=`) but ignores `Expires`/`Max-Age`, domain/path, `Partitioned`, and never merges refreshed `Set-Cookie` values from player responses.
6. **Recommended direction:** a small client registry (profile metadata + pinned versions, overridable by config), conservative sequential client rotation (e.g. `VISIONOS` → `IOS_PRODUCER` → `TVHTML5_SIMPLY`/`TV_SAMSUNG` → `ANDROID_VR`/`IOS` as token-risk, with `WEB`/`MWEB`/embed only as diagnostics), strict error classification, bounded request budget, fresh session on session/STS errors only, and media-level verification + one re-resolve on 403. Keep yt-dlp as final fallback and use it when direct *playback* fails, not only when direct *resolution* fails.

---

## 1. Current Vidi implementation (what exists at v0.6.11)

### 1.1 General InnerTube metadata path (`src/innertube.rs`)

- `http_client()`: reqwest HTTP/1 only, 20 s timeout, 32 idle connections per host, UA `Mozilla/5.0 (X11; Linux x86_64) ... Chrome/124.0.0.0 Safari/537.36`. **[V]**
- `client_context()`: Web `clientName: "WEB"`, `clientVersion: "2.20250520.01.00"`, `hl: "en"`, `gl: "US"`. **[V]** This is stale relative to the homepage observed on 2026-12-20 (`2.20261217.11.00`), approximately 18 months old.
- `post()` calls `https://www.youtube.com/youtubei/v1/<endpoint>?prettyPrint=false`, injects `context`, no API key, no visitor data, no cookies. Used for search/browse/playlist/channel/live metadata, not for `/player`. **[V]**

### 1.2 The direct playback path (`src/innertube.rs`)

Constants:

| Item | Value in Vidi | Reference value(s) |
|---|---|---|
| `CLIENT_VERSION` (WEB metadata) | `2.20250520.01.00` | home ytcfg: `2.20261217.11.00`; yt-dlp `web`: `2.20260708.00.00` |
| `DIRECT_WEB_UA` (homepage fetch) | Chrome 131 Linux | home ytcfg UA Chrome 131 Linux; yt-dlp web has no explicit UA override |
| `VISIONOS_PROFILE` | `VISIONOS`, version `1.02`, client number `101` | yt-dlp `visionos`: same version/number; Grayjay: `1.04` with app UA |
| `IOS_PRODUCER_PROFILE` | `IOS_PRODUCER`, version `0.147.945`, client number `92` | yt-dlp `ios_producer`: same; Grayjay: same version/number |
| Session TTL | 300 s | Grayjay does not use a fixed TTL; yt-dlp fetches config per client/profile where needed |
| Retry shape | 3 attempts × 2 profiles, 150 ms between attempts; session refreshed on attempts 1 and 2 | — |

Homepage session fetch (`fetch_player_session`):

- `GET https://www.youtube.com/` with `DIRECT_WEB_UA`, `Accept-Language: en-US`, `Cookie: PREF=hl=en&gl=US`.
- Extracts `INNERTUBE_API_KEY`, `VISITOR_DATA` (fallback `INNERTUBE_CONTEXT.client.visitorData`), `STS` from `ytcfg.set(...)` blocks; returns collected `Set-Cookie` pairs as a single `Cookie` string. **[V]**
- `extract_ytcfg` merges every `ytcfg.set({...})` block with a brace matcher aware of strings/escapes; skips non-object forms such as `ytcfg.set("initialInnerWidth", ...)`. This is robust for the current page shape. **[V]**
- `collect_cookies` splits each `Set-Cookie` on `;`, takes the first `name=value`, and **keeps only non-empty names and non-empty values**. It does **not** inspect `Expires`, `Max-Age`, `Domain`, `Path`, `Secure`, `HttpOnly`, `SameSite`, or `Partitioned`. **[V]**
- The session is cached in one global `Mutex<Option<CachedSession>>` for 300 s. There is no jitter, no concurrent-fetch single-flight, and no per-client session/cookie state. **[V]**

Direct player request (`fetch_player_data`):

- `POST https://www.youtube.com/youtubei/v1/player?key=<api_key>&prettyPrint=false&id=<video_id>` with JSON:
  - `videoId`, random 16-char `cpn`, `contentCheckOk: true`, `racyCheckOk: true`
  - `context.client`: profile fields, `visitorData`, `hl: "en"`, `gl: "US"`; `context.user.lockedSafetyMode: false`
  - `playbackContext.contentPlaybackContext`: `html5Preference: "HTML5_PREF_WANTS"`, `signatureTimestamp: session.sts`, `referer: https://www.youtube.com/watch?v=<id>`
- Headers: `Content-Type: application/json`, profile UA, `Accept-Language: en-US,en;q=0.9`, `x-youtube-client-name`, `x-youtube-client-version`, `X-Goog-Visitor-Id`, `Origin: https://www.youtube.com`, and `Cookie` if non-empty. It does **not** send `X-Goog-Api-Format-Version`. **[V]**
- Client contexts differ only in VISIONOS vs iOS device fields; otherwise both use the same `deviceMake: "Apple"` shape. For VISIONOS, the context UA is the Safari UA string (`Mozilla/5.0 (Macintosh; ... Safari/605.1.15`); Grayjay instead uses the app UA `com.google.visionos.youtube/1.04 (...)` and version `1.04`. **[V]** (Both forms were bot-checked in our test; see §5.)

Stream parsing (`parse_direct_stream`):

- Requires `playabilityStatus.status == "OK"`, otherwise reports `status: reason` and discards `errorScreen`/`subreason` detail. **[V]**
- Iterates `streamingData.adaptiveFormats` then `streamingData.formats` for video; only considers formats with a direct `url`, skips formats with non-empty `drmFamilies`. Video sorted by `(height, fps, bitrate)` subject to optional height limit. **[V]**
- Audio comes **only** from `adaptiveFormats`; selects by `(audioIsDefault (default true), bitrate)`. If there is no adaptive audio format (e.g. muxed-only response), parsing fails, even if a muxed format has audio. **[V]**
- Ignores `signatureCipher`/`cipher` entries, `streamingData.serverAbrStreamingUrl` (SABR), `hlsManifestUrl`, `dashManifestUrl`, live/OTF indicators, `videoDetails.videoId` mismatch, and unsolved `n`/`sig` transformations. **[V]**
- `playabilityStatus` values other than `OK` are all treated the same; the bot-check reason is included in the error string, which is useful for logs, but there is no error category. **[V]**

Playback orchestration (`src/events/actions.rs`, `src/player.rs`):

- `watch_video`: if a video id exists, calls `resolve_direct_stream` (inside `while_buffering`). If resolution succeeds, starts `StreamProxy`, launches mpv with local `video_url` and optional `--audio-file=<audio_url>`, then marks `direct_used = true` before checking mpv's exit status. If direct resolution fails (`Err`), falls back to yt-dlp attempts (`primary`, `primary`, fallback `web`). If direct playback fails, yt-dlp is **not** tried. **[V]**
- `resolve_direct_stream`: loops `attempt in 0..3`, calls `cached_player_session(refresh)`, sets `refresh = true` immediately, then tries `VISIONOS` and `IOS_PRODUCER` in order; returns on the first parse success. Thus a single call performs up to 6 `/player` requests and up to 3 homepage session fetches if session fetch fails. No error differentiation. **[V]**
- `StreamProxy`: binds `127.0.0.1:0`, probes missing content lengths with `Range: bytes=0-0` using the selected profile's UA, serves `/video` and `/audio` with HTTP Range support; upstream chunks 1 MiB (first 256 KiB), prefetch 4, `Connection: close`, 4 attempts at 100 ms for each chunk with the **same URL**. It sends only `User-Agent` and `Range`; no cookies, no `Referer`/`Origin`, and it cannot re-resolve a new signed URL when a 403 arrives. **[V]**
- `quality_options()` offers `best, 2160, 1440, 1080, 720, 480, 360, 240`; the direct path selects `best <= limit`, but returns success even if no format reaches the requested height, and never asks another client for a taller format. **[V]**

### 1.3 Issues visible from reading the code

| Area | Current behavior | Consequence / evidence |
|---|---|---|
| Client coverage | Only `VISIONOS` + `IOS_PRODUCER` | Both were bot-checked in live test; no `TVHTML5_SIMPLY` / `TV_SAMSUNG` / `ANDROID_VR` / `IOS` fallback. |
| Retries | 3×2 attempts even on bot-check/unavailable | Up to 6 API calls for one permanently refused video, 150 ms apart; can worsen rate limiting. |
| Error classification | Only status string compared to `OK`; no reason categories | Cannot skip retry on bot-check, skip refresh on permanent errors, or choose fallback client by cause. |
| Session | 5 min global TTL, no cookie expiry/domain handling, no response cookie merge | Stale/expired cookies or network changes can keep failing until TTL; homepage `PREF` is not carried into player request cookies unless re-supplied. |
| STS | One homepage STS used for all clients | TV clients require a specific STS suffix/player JS in yt-dlp (`FORCE_STS_SUFFIX: '001'`); mismatch may cause SABR/signature errors. [?] |
| Formats | Direct `url` only; adaptive audio only; first client wins; no quality target check | SABR-only `MWEB` fails; muxed-only videos fail; 1440p/2160p requests may silently get 1080p from a limited client. |
| Media execution | No pre-playback range verification; 403 retries same URL; no re-resolve | Grayjay verifies audio tail with Range before choosing a source, and re-fetches sources on 403. Vidi's README notes ~15% transient CDN 403s for yt-dlp; the direct path's chunk retries do not obtain fresh URLs. |
| Fallback | yt-dlp used only if direct resolution fails | If direct resolves but mpv fails (bad/403 URL, format unsupported), playback fails without trying yt-dlp. |

---

## 2. Homepage ytcfg, session, cookies, and visitor state

### 2.1 Observed homepage response (2026-12-20 UTC)

Command shape (no secrets stored in this document):

```sh
curl -sS -D home.headers -o home.html \
  -A 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36' \
  -H 'Accept-Language: en-US' -H 'Cookie: PREF=hl=en&gl=US' \
  'https://www.youtube.com/'
```

- HTTP 200, ~921 KB HTML, ~2.0 s. **[V]**
- `Set-Cookie` headers (values omitted): **[V]**

| Cookie name | Observed attributes (abridged) | Vidi keeps it? |
|---|---|---|
| `__Secure-YNID` | expires 2027-06-18, `Secure; HttpOnly; SameSite=none; Partitioned` | yes |
| `GPS` | expires 2026-12-20, `Secure; HttpOnly` | yes |
| `YSC` | no expiry (session), `Secure; HttpOnly; SameSite=none; Partitioned` | yes |
| `__Secure-ROLLOUT_TOKEN` | expires 2027-06-18, `Secure; HttpOnly; SameSite=none; Partitioned` | yes |
| `__Secure-YEC` | **empty value**, Expires 2024-03-25 (already expired), `Secure; HttpOnly; SameSite=lax` | **no** (empty value filter) |
| `VISITOR_INFO1_LIVE` | expires 2027-06-18, `Secure; HttpOnly; SameSite=none; Partitioned` | yes |
| `VISITOR_PRIVACY_METADATA` | expires 2027-06-18, `Secure; HttpOnly; SameSite=none; Partitioned` | yes |

Why cookie filtering matters:

- YouTube deliberately returns an **empty, expired** `__Secure-YEC=`. A naive parser that emits all `Set-Cookie` pairs produces `__Secure-YEC=` or sends an expired cookie back; Vidi's empty-value guard avoids that specific trap. **[V]**
- Vidi still sends an expired cookie if a future response has a non-empty value with a past `Expires` or negative `Max-Age`, and it ignores `Domain`/`Path` (all homepage cookies here are `.youtube.com`, so current impact is low). A real jar should drop expired entries, skip empty values, dedupe by name (last write wins), and cap count/size to avoid malformed/oversized `Cookie` headers. **[V]/[S]**
- The initial `PREF=hl=en&gl=US` request cookie is not added back to the returned cookie string. The homepage response did not reissue `PREF`, so Vidi's subsequent `/player` request has no `PREF` cookie, while yt-dlp explicitly sets `PREF` (`hl`, `tz=UTC`) and Grayjay sends `Cookie: PREF=hl=en&gl=US` explicitly on requests. Context `hl`/`gl` plus `Accept-Language` likely cover it, but sending a consistent `PREF` is cheaper than finding out it matters on a specific locale/consent state. **[V]/[S]**
- Never copy an authenticated browser cookie jar into this flow by default: Vidi's design is anonymous (no login), and auth cookies change which client works, which headers need `SAPISIDHASH` (`Authorization`), and introduce account-scoped state. A memory-only anonymous cookie jar is appropriate. **[S]**

### 2.2 ytcfg fields observed

Parsed from `home.html` with the same merge logic as Vidi: **[V]**

- One large `ytcfg.set({...})` block with **85 keys**; several non-object calls (`ytcfg.set("initialInnerWidth", ...)`) are correctly ignored.
- `INNERTUBE_API_KEY`: present; 39-character public web key (`AIza...`; value deliberately not repeated here). Also present in `LINK_API_KEY` etc. The key alone is not an auth secret, but keep it out of logs/telemetry and docs.
- `VISITOR_DATA`: present; ~458 chars, percent-encoded (`%3D` visible at the end); also present at `INNERTUBE_CONTEXT.client.visitorData`. `EOM_VISITOR_DATA` was absent. Grayjay decodes `%3D` for its BotGuard path; yt-dlp sends the raw string in `X-Goog-Visitor-Id` and `context.client.visitorData`. Both patterns are used upstream. **[V]/[S]**
- `STS`: integer `20802001` (also exposed as `signatureTimestamp` in the player JS config). `find_number_after` fallback is therefore rarely needed, but harmless.
- `INNERTUBE_CLIENT_NAME`: `"WEB"`; `INNERTUBE_CLIENT_VERSION`: `"2.20261217.11.00"`; `INNERTUBE_CONTEXT.client.clientVersion` matches. `INNERTUBE_CONTEXT_CLIENT_VERSION` etc. also exist.
- `INNERTUBE_CONTEXT`: client has `hl`, `gl`, `remoteHost` (IP; do not log), `userAgent`, `clientName`, `clientVersion`, `osName`, `browserName`/`browserVersion`, `visitorData`, `userInterfaceTheme`, `configInfo`/`appInstallData`, etc. Vidi only needs `API_KEY`, `VISITOR_DATA`, `STS`, and optionally `clientVersion`, `LOGGED_IN`, `DATASYNC_ID`.
- `PLAYER_JS_URL` / `jsUrl`: `/s/player/32ecd6ef/player_es6_tcl.vflset/en_US/base.js` (player id `32ecd6ef`). This is the JS player that defines signature/`n` transforms for formats. Vidi does not fetch or use it.
- `LOGGED_IN: false`, `DATASYNC_ID` present but not needed for anonymous playback.

### 2.3 STS/signatureTimestamp

- `STS` is requested back in `playbackContext.contentPlaybackContext.signatureTimestamp`; it tells YouTube which JS player version/signature-timestamp the client is claiming. **[S]**
- yt-dlp reads `STS` from client ytcfg if present, otherwise downloads the player JS and extracts `signatureTimestamp|sts`; it caches by player URL. yt-dlp's TV clients force an STS suffix variant (`FORCE_STS_SUFFIX = '001'`, i.e. an 8-digit STS) and construct a matching player URL; some comments warn to re-evaluate on context changes. **[S]**
- Grayjay extracts `signatureTimestamp` from the player JS (`STS_REGEX`) after fetching the player code, and requires it (`ensureSts`). It also fetches client-specific config per login mode. **[S]**
- Vidi uses the homepage `STS` for every client. For the no-JS clients (`VISIONOS`, `IOS_PRODUCER`, `ANDROID`, `ANDROID_VR`, `IOS`), yt-dlp sets `REQUIRE_JS_PLAYER = False`; they still may accept `signatureTimestamp`, but it is not the primary auth for formats. For TV clients (`tv`, `tv_samsung`, `tv_simply`), yt-dlp sets `REQUIRE_JS_PLAYER = True` and a forced STS suffix. Sending a homepage STS from a WEB player to a TV client is a potential mismatch; verify per client or omit/derive STS per family. **[S]/[?]**
- Staleness: after a YouTube player rollout, old STS/visitor/session values can fail or force SABR-only. Recommended policy: cache STS with session for ~5 min, refresh on signature/empty/SABR errors or on a 403 from media, and support a config override. **[?]**

### 2.4 Session lifecycle recommendations

- Keep a single anonymous session struct `{api_key, visitor_data, sts, cookies, fetched_at, client_version}`; update `api_key`/`client_version` from each homepage fetch.
- Session TTL: 5 minutes is reasonable for low-volume TUI use; add ±30–60 s jitter and do not refresh just because the first client failed with `LOGIN_REQUIRED` / `UNPLAYABLE`. Refresh on: expired TTL, HTTP 401/403 from API with "session"/invalid key symptoms, explicit `LOGIN_REQUIRED` that is *not* the bot-check phrase (or after all clients report stale/signature errors), missing formats after previously working (SABR/stale experiment), and media 403 after a fresh client rotation.
- Single-flight concurrent session fetch: if two playback resolutions race, both currently fetch homepage. Use a `tokio::sync::Mutex`/`OnceCell` with generation counter or per-session mutex.
- Cookie jar: parse each `Set-Cookie` into `{name, value, expires_at, domain, path}`; ignore empty value, expired, and non-matching domain/path; keep only cookies for `youtube.com`/`.youtube.com`; preserve existing cookies when updated (do not replace the whole jar with only the homepage response); merge `Set-Cookie` from `/player` responses if any arrive; bound total header length (~4 KiB) and cookie count. Keep in memory only; never write to disk/logs.
- Client versions: do not hardcode a single WEB version in `client_context()` while homepage says another. Either take `INNERTUBE_CLIENT_VERSION` from the fetched homepage ytcfg, or update constants with the reference sources and add a config override. Native client versions (VISIONOS/IOS_PRODUCER/etc.) are protocol constants and should be pinned to known-good versions with a config override, plus a periodic check against yt-dlp/Grayjay defaults.

---

## 3. Player request and response structure

### 3.1 Request

Endpoint used by all three implementations:

```text
POST https://www.youtube.com/youtubei/v1/player?key=<INNERTUBE_API_KEY>&prettyPrint=false
```

Variants:

- Vidi adds `&id=<video_id>` (body also has `videoId`). **[V]**
- Grayjay adds `&t=<random 12 chars>` and `&id=<video_id>` in most helpers. **[S]**
- yt-dlp sends `prettyPrint=false` and optional `key`; body has `videoId`, `contentCheckOk`, `racyCheckOk`, `playbackContext`, `context`. **[S]**

Body fields (canonical, yt-dlp style):

```json
{
  "videoId": "<11-char id>",
  "cpn": "<16 random chars>",
  "contentCheckOk": true,
  "racyCheckOk": true,
  "context": {
    "client": {
      "clientName": "VISIONOS",
      "clientVersion": "1.02",
      "deviceMake": "Apple",
      "deviceModel": "RealityDevice17,1",
      "userAgent": "<profile UA or omitted for some profiles>",
      "osName": "visionOS",
      "osVersion": "26.5.23O471",
      "hl": "en",
      "gl": "US",
      "visitorData": "<session visitor data>"
    },
    "user": { "lockedSafetyMode": false }
  },
  "playbackContext": {
    "contentPlaybackContext": {
      "html5Preference": "HTML5_PREF_WANTS",
      "signatureTimestamp": 20802001,
      "referer": "https://www.youtube.com/watch?v=<id>"
    }
  }
}
```

Notes:

- `cpn` is a random client playback nonce, 16 chars. It is not a PO token.
- `contentCheckOk`/`racyCheckOk` bypass controversial-content checks in some clients; yt-dlp passes both as `true`. Grayjay sometimes has typo `racyCheckOn` in legacy helpers; use `racyCheckOk`. **[S]**
- `playbackContext` is required/expected for TV and embedded profiles; Grayjay always sends `html5Preference: "HTML5_PREF_WANTS"` and `signatureTimestamp` for TV Samsung and embedded, while its VisionOS/iOS Producer/Android VR helpers omitted `playbackContext` entirely (they still include `contentCheckOk`, `racyCheckOk`). yt-dlp always includes `playbackContext` (with `signatureTimestamp` when available). **[S]**
- Embedded profiles (`WEB_EMBEDDED_PLAYER`, `TVHTML5_SIMPLY_EMBEDDED_PLAYER`) add:
  - `context.thirdParty.embedUrl`: yt-dlp uses `https://www.reddit.com/` for `web_embedded` and mutates embedded ytcfg with it; Grayjay uses `https://www.youtube.com/watch?v=<id>` for `TVHTML5_SIMPLY_EMBEDDED_PLAYER`. **[S]**
  - `context.client.clientScreen: "EMBED"` and `platform: "TV"` for the TV embedded variant.
  - yt-dlp's `web_embedded` can add `playbackContext.contentPlaybackContext.encryptedHostFlags` from `WEB_PLAYER_CONTEXT_CONFIGS.WEB_PLAYER_CONTEXT_CONFIG_ID_EMBEDDED_PLAYER.encryptedHostFlags` in the embed page; optional but recommended if using embed as fallback. **[S]**
- `context.client.visitorData`: included by Vidi and Grayjay; yt-dlp sends it in `X-Goog-Visitor-Id` and `context.client.visitorData` (from webpage/ytcfg). **[S]**
- `serviceIntegrityDimensions.poToken`: required for PO-token flows; Vidi has no PO token generator and should select clients/formats whose policies do not require one or fall back to yt-dlp. **[S]**
- Some clients support `params` on `/player`; none of these base profiles need it for normal VOD playback (`PLAYER_PARAMS` is unset in yt-dlp for all clients here). **[S]**
- Optional `playbackContext.adPlaybackContext.pyv = true` is supported by `web_music`/`mweb` in yt-dlp; not needed for plain VOD and not a bypass. **[S]**

### 3.2 Request headers by profile

Canonical yt-dlp headers (`generate_api_headers`): `X-YouTube-Client-Name`, `X-YouTube-Client-Version`, `Origin: https://www.youtube.com` (or `https://music.youtube.com` for web_music), `X-Goog-Visitor-Id`, `User-Agent` (from ytcfg if present), plus `Content-Type: application/json`. For logged-in cookies only it also adds `Authorization`, `X-Origin`, `X-Goog-AuthUser`, `X-Goog-PageId`. Vidi is anonymous, so no auth headers. **[S]**

Grayjay's native client helpers typically send only `Content-Type: application/json`, `User-Agent`, `Accept-Language`, and `X-Goog-Api-Format-Version: 2` (no `x-youtube-client-name/version`, no `Origin`), except `requestTvSamsungStreamingData` which adds `x-youtube-client-name`, `x-youtube-client-version`, `Origin`, `X-Goog-Visitor-Id`; `requestIOSProducerStreamingData` sends client name/version, API format version 2, and visitor ID; `requestVisionOSStreamingData` sends UA + API format version 2 (no client-name/version headers); `requestIOSStreamingData` sends UA + API format version 2. **[S]**

Vidi currently sends the yt-dlp-style header set (client name/version, Origin, visitor id) for every profile and never `X-Goog-Api-Format-Version: 2`. **[V]** This is likely tolerated, but for native app profiles matching Grayjay/yt-dlp's per-profile header set is safer. Use the table in §4 to store exact header sets per profile.

### 3.3 Response structure

Observed top-level keys on successful responses (2026-12-20; both `TVHTML5_SIMPLY` and `MWEB`): **[V]**

- `playabilityStatus`
- `streamingData`
- `videoDetails`
- `responseContext`
- `playbackTracking`
- `playerConfig`
- `captions` (for VOD)
- `storyboards`
- `trackingParams`
- `adBreakHeartbeatParams`
- `attestation` (present on TVHTML5_SIMPLY)
- `microformat` (present on MWEB; often present on web/iOS)

Server error responses (e.g. our embedded probe) had only `{"error": {"code": 403, "message": "The caller does not have permission", "errors": [...]}}`. **[V]**

`streamingData` keys observed / documented: **[V]/[S]**

| Key | Meaning |
|---|---|
| `formats` | Muxed progressive formats (video+audio), e.g. itag 18 |
| `adaptiveFormats` | Video-only and audio-only DASH formats with direct `url`/cipher or SABR metadata |
| `expiresInSeconds` | Lifetime hint for URLs; observed `21540` (~5.98 h) on 2026-12-20 |
| `hlsManifestUrl` | HLS manifest (live, Safari/embedded); may contain `n` challenge in path |
| `dashManifestUrl` | DASH manifest (sometimes with encrypted signature/n challenge) |
| `serverAbrStreamingUrl` | SABR/UMP endpoint; formats may have no direct URL at all |

Observed format object keys on `TVHTML5_SIMPLY` (representative): `itag`, `mimeType`, `bitrate`, `averageBitrate`, `width`, `height`, `fps`, `quality`, `qualityLabel`, `qualityOrdinal`, `contentLength`, `approxDurationMs`, `lastModified`, `projectionType`, `colorInfo`, `initRange`, `indexRange`, `url`, `xtags` for some audio tracks. `MWEB` formats had `url` absent on adaptive entries (SABR-only) while muxed itag 18 still had a direct URL. Some profiles add `audioTrack` (`id`, `displayName`, `audioIsDefault`, `audioChannels`), `isDrc`, `drmFamilies`, `targetDurationSec`, `type: "FORMAT_STREAM_TYPE_OTF"`. **[V]/[S]**

Direct media URLs observed in successful responses had query keys including: `itag`, `mime`, `dur`, `expire`, `ip`, `id`, `sig`, `lsig`, `c=TVHTML5_SIMPLY` (or `c=MWEB`), `n`, `mn`, `lsig`, `lsparams`, `sparams`, `source`, `aitags`, `clen`, `keepalive`, `xtags`, etc. **[V]** Consequences:

- URLs are **IP-bound** (`ip` parameter) and expire (observed ~6 h; `expiresInSeconds`). Do not cache them long-term; a network change or expiry requires re-resolution.
- `url` can still include an unsolved **`n`** parameter and `sig`/`lsig`. Direct `url` means "not `signatureCipher`"; it does **not** guarantee yt-dlp/Grayjay can use it without player-JS `n` transformation. Our successful `TVHTML5_SIMPLY` response had `n=` on every direct URL. Whether the media server accepts the raw `n` for a given client is client/experiment-dependent. **[V]/[S]/[?]**
- `expire` is absolute Unix time; Vidi should not assume a URL from a cached session stays valid indefinitely.

### 3.4 `playabilityStatus` values and classification

| Status / symptom | Where seen in references | Meaning / recommended handling |
|---|---|---|
| `OK` | All normal responses | Parse formats; still check `videoDetails.videoId == requested id` (yt-dlp `_invalid_player_response`) and warn if no streaming data. |
| `LOGIN_REQUIRED` with reason `"Sign in to confirm you’re not a bot"` | Observed on 11/14 profiles 2026-12-20 | Bot check / IP or visitor challenge. **Do not retry blind**, do not loop clients aggressively; stop direct path and use yt-dlp fallback or surface error. A session/client rotation once may help but same-IP repeated hits risk deeper flag. |
| `LOGIN_REQUIRED` with reason `"Please sign in"` + `errorScreen.playerInterstitialRenderer` | yt-dlp `_is_gated_community` | Community-gated content; yt-dlp tries `web_embedded` when JS runtime available; without login often unplayable. Not a transient error. |
| `AGE_CHECK_REQUIRED` / `AGE_VERIFICATION_REQUIRED` / reason contains `confirm your age`, `age-restricted`, `inappropriate` or `desktopLegacyAgeGateReason` | yt-dlp `_is_agegated` | Age gate. `web_embedded` can sometimes bypass age gate for embeddable videos (yt-dlp notes unauthenticated users get only `web_embedded` formats if age-gated); otherwise permanent without login. Grayjay uses `TVHTML5_SIMPLY_EMBEDDED_PLAYER` for age-restricted when allowed. |
| `UNPLAYABLE` | yt-dlp `_is_unplayable`, Grayjay | Private/removed/geo/membership/made-for-kids (some clients like `visionos`/`android_vr` cannot play made-for-kids; yt-dlp appends `ios_producer` fallback for those). Extract `reason`/`errorScreen` text; permanent for that client, rotate only if reason indicates client-specific restriction. |
| `ERROR` | yt-dlp `_is_error_response` (e.g. `"This video is unavailable"`) | Treat similar to `UNPLAYABLE`; inspect `errorScreen`/`reason`; usually permanent for that request. |
| `LIVE_STREAM_OFFLINE` | yt-dlp status allow-list | Scheduled/offline broadcast; not a VOD stream. |
| `CONTENT_CHECK_REQUIRED` | Grayjay treats like `LOGIN_REQUIRED` | Controversial content check; yt-dlp sends `contentCheckOk`/`racyCheckOk`; if still returned, may need login/embed fallback. |
| `ERROR` / HTTP 403 with JSON `"The caller does not have permission"` | Observed on `TVHTML5_SIMPLY_EMBEDDED_PLAYER` probe | Client/profile/headers/embed context rejected; classify as client rejection, not a video error. |
| Reason contains `"This content isn't available, try again later"` | yt-dlp maps this to rate limiting (up to an hour) | Back off; do not hammer; consider yt-dlp fallback later or tell user. |
| `errorScreen.playerLegacyDesktopYpcTrailerRenderer.trailerVideoId` | yt-dlp follows trailer id | Edge-case metadata; can ignore for Vidi direct path. |
| `errorScreen.playerCaptchaViewModel` | yt-dlp note | Captcha challenge; stop. |

Response metadata fields worth reading for diagnostics: `reason`, `subreason`, `errorScreen.playerErrorMessageRenderer.{reason,subreason}`, `errorScreen.playerInterstitialRenderer.content.interstitialViewModel`, `playabilityStatus.playableInEmbed`, `streamingData.hlsManifestUrl`, `streamingData.serverAbrStreamingUrl`, `microformat.playerMicroformatRenderer.liveBroadcastDetails`, `videoDetails.isLiveContent`/`isLive`. **[S]/[V]**

---

## 4. Client profiles

Values below are from yt-dlp `2026.12.12` unless noted. `X-YouTube-Client-Name` is the numeric `INNERTUBE_CONTEXT_CLIENT_NAME`; `clientVersion` is also sent as `X-YouTube-Client-Version`. `Origin` is `https://www.youtube.com` unless noted. All anonymous; none support cookies unless marked `SUPPORTS_COOKIES` (yt-dlp skips non-cookie clients when authenticated, irrelevant for Vidi's anonymous path).

### 4.1 Context / headers / UA

| Key | clientName | clientVersion | Num | Context device fields | UA (also `context.client.userAgent`) | Additional headers used by references |
|---|---|---:|---:|---|---|---|
| `visionos` | `VISIONOS` | `1.02` | 101 | `deviceMake: Apple`, `deviceModel: RealityDevice17,1`, `osName: visionOS`, `osVersion: 26.5.23O471` | `Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15` | yt-dlp: standard API headers (client name/version, Origin, visitor id, UA). Grayjay variant uses app UA `com.google.visionos.youtube/1.04 (RealityDevice17,1; U; CPU visionOS 26_6_0 like Mac OS X; US) gzip`, version `1.04`, API format version 2; no client-name/version headers. |
| `ios_producer` | `IOS_PRODUCER` | `0.147.945` | 92 | `deviceMake: Apple`, `deviceModel: iPhone16,2`, `osName: iPhone`, `osVersion: 18.3.2.22D82` | `com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)` | yt-dlp standard; Grayjay sends UA, client name/version (`92`/`0.147.945`), `X-Goog-Api-Format-Version: 2`, `Accept-Language`, `X-Goog-Visitor-Id`; no Origin. |
| `tv_simply` | `TVHTML5_SIMPLY` | `1.0` | 75 | none beyond hl/gl | not specified in yt-dlp context (client default UA applies) | yt-dlp standard API headers; `FORCE_STS_SUFFIX: '001'`; `REQUIRE_JS_PLAYER: true`; `SUPPORTS_COOKIES: false`. Observed live OK on 2026-12-20 with Vidi-probe UA (Chrome 131) + `Origin` + client headers. |
| `tv` | `TVHTML5` | `7.20260707.07.00` | 7 | none; Cobalt UA | `Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)` | standards; `FORCE_STS_SUFFIX: '001'`; `SUPPORTS_COOKIES: true`; yt-dlp strips `configInfo.appInstallData` for anonymous TV to work around DRM issue #12563. |
| `tv_downgraded` | `TVHTML5` | `5.20260707` | 7 | none | `Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version` | yt-dlp default authed/premium client too; `DISCARD_FETCHED_CONFIG: true`; `FORCE_STS_SUFFIX: '001'`. |
| `tv_samsung` | `TVHTML5` | `5.20260707` | 7 | `deviceMake: Samsung`, `deviceModel: UKS9800`, `osName: Tizen`, `osVersion: 2.4.0` | `Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1` | standard + Grayjay sends client name/version, Origin, visitor id, API format not needed; no FORCE_STS_SUFFIX in yt-dlp for this key (inconsistent with `tv`/`tv_simply`, note). |
| `android` | `ANDROID` | `21.26.364` | 3 | `androidSdkVersion: 30`, `osName: Android`, `osVersion: 11` | `com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip` | Grayjay sends UA, API format version 2, Accept-Language; version differs in Grayjay (`21.03.36`, sdk 35, Android 15). `REQUIRE_JS_PLAYER: false`; PO policies require/recommend tokens. |
| `android_vr` | `ANDROID_VR` | `1.65.10` | 28 | `deviceMake: Oculus`, `deviceModel: Quest 3`, `androidSdkVersion: 32`, `osName: Android`, `osVersion: 12L` | `com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip` | Grayjay same version, UA `...; en_US; Quest 3 Build/... gzip`, API format 2; `REQUIRE_JS_PLAYER: false`; yt-dlp note: made-for-kids unavailable; clientVersion >1.65 may return SABR only; since 2026-08-17 version 1.65.10 had all formats 403'd in their tests; selective POT enforcement observed. |
| `ios` | `IOS` | `21.26.4` | 5 | `deviceMake: Apple`, `deviceModel: iPhone16,2`, `osName: iPhone`, `osVersion: 18.3.2.22D82` | `com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)` | Grayjay older (`19.14.3`, iPhone15,4, iOS 17.4.1); API format 2; `REQUIRE_JS_PLAYER: false`; HLS live support; PO required for HTTPS/HLS without player token. |
| `mweb` | `MWEB` | `2.20260708.05.00` | 2 | none beyond hl/gl | `Mozilla/5.0 (iPad; CPU OS 16_7_10 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1,gzip(gfe)` | `SUPPORTS_COOKIES: true`; supports ad playback context; `REQUIRE_JS_PLAYER: true`; observed live OK on 2026-12-20 but SABR-only adaptive formats (only muxed itag 18 direct). |
| `web` | `WEB` | `2.20260708.00.00` | 1 | none | not specified in context (default client UA; Vidi uses Chrome 131; observed homepage was Chrome 131) | standard API headers; `SUPPORTS_COOKIES: true`; `REQUIRE_JS_PLAYER: true`; PO required for HTTPS/DASH without player token; yt-dlp default webpage client; home ytcfg version on 2026-12-20 was `2.20261217.11.00` (newer than yt-dlp constant). |
| `web_safari` | `WEB` | `2.20260708.00.00` | 1 | `userAgent` Safari Mac | `Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)` | Same as web; yt-dlp note: Safari UA returns pre-merged 144p–1080p HLS formats for some sessions; since 2026-07 HLS only returned with some logged-in/trusted sessions. |
| `web_embedded` | `WEB_EMBEDDED_PLAYER` | `2.20260708.00.00` | 56 | `userAgent` Safari Mac; context `thirdParty.embedUrl` added | same Safari UA | yt-dlp `_fix_embedded_ytcfg` sets `thirdParty.embedUrl = https://www.reddit.com/`; optionally `contentPlaybackContext.encryptedHostFlags` from embed page. `SUPPORTS_COOKIES: true`; `REQUIRE_JS_PLAYER: true`. Our probe (reddit embedUrl, no embed page fetch) got `ERROR: This video is unavailable`. |
| `web_creator` | `WEB_CREATOR` | `1.20260708.06.00` | 62 | none | default web UA | `REQUIRE_AUTH: true` in yt-dlp; not usable anonymously; skip. |
| `web_music` | `WEB_REMIX` | `1.20260707.12.00` | 67 | host `music.youtube.com` | default | used for music.youtube.com; not needed for regular watch URLs; PO required HTTPS/DASH. |
| `TVHTML5_SIMPLY_EMBEDDED_PLAYER` (Grayjay only; absent from yt-dlp client registry) | `TVHTML5_SIMPLY_EMBEDDED_PLAYER` | `2.0` | 85 (common value; Grayjay does not send client-name header for this helper) | `clientScreen: EMBED`, `platform: TV`, `hl`, `gl`; `thirdParty.embedUrl = https://www.youtube.com/watch?v=<id>`; `playbackContext.contentPlaybackContext.signatureTimestamp` | `Mozilla/5.0 (CrKey armv7l 1.5.16041) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/31.0.1650.0 Safari/537.36` | Grayjay sends `Content-Type`, UA, `X-Goog-Api-Format-Version: 2`, `Accept-Language`; no client-name/version/Origin/visitor headers in that helper. Used for age/controversial/community-gated fallback. Our probe with client name 85 + Origin/visitor got HTTP 403 `PERMISSION_DENIED` — header/context shape matters or current endpoint rejects it. |

### 4.2 Direct URL / token / JS behavior

`PO policy` columns show yt-dlp's GVS policy (HTTPS/DASH/HLS) and player token policy as of 2026.12.12. "no" means no PO token requirement in yt-dlp's model (though server experiments can still change behavior).

| Key | Returns direct `url` formats? | Cipher/signature? | SABR-only risk / HLS/direct notes | PO token policy | JS player required for extraction |
|---|---|---|---|---|---|
| `visionos` | Expected yes (observed bot-check only, no formats) | No JS signature expected; may still have `n` in direct URL [?] | Made-for-kids unavailable; yt-dlp default no-JS client (`_DEFAULT_JSLESS_CLIENTS`), priority -10 | none/no/no | No |
| `ios_producer` | Expected yes (observed bot-check only) | No expected; `n` possible [?] | yt-dlp comment: only H.264 and mp4a formats (no VP9/AV1); used as made-for-kids fallback; likely max 1080p? [?] | none/no/no | No |
| `tv_simply` | **Yes, observed 30/30 direct** (1 muxed + 29 adaptive), 0 cipher, 0 no-url | None (all `url`), but URLs contained `n=` and `sig=`/`lsig=` | yt-dlp sets `REQUIRE_JS_PLAYER: true`, `FORCE_STS_SUFFIX: '001'`; PO required for HTTPS/DASH in yt-dlp model yet our anonymous probe returned direct URLs with no `pot` | req/req/rec | Yes in yt-dlp |
| `tv` | Direct likely (bot-check observed) | `REQUIRE_JS_PLAYER: true`; may need STS suffix 001 | TV may get DRM experiment on some accounts/sessions (yt-dlp issue #12563); yt-dlp strips appInstallData anonymously | no/no/no | Yes |
| `tv_downgraded` | Direct likely | same | yt-dlp default authed/premium fallback | no/no/no | Yes |
| `tv_samsung` | Direct likely (bot-check observed) | same; Grayjay uses STS | Grayjay fallback client; Samsung TV HLS for live | no/no/no | Yes |
| `android` | Direct likely | No JS sig; may need PO | PO required for HTTPS/DASH (player token can waive); used by yt-dlp for live muxed m3u8 when unauthenticated | req/req/rec, player rec | No |
| `android_vr` | Direct likely when not gated | No JS sig; may need PO | yt-dlp warning: since 2026-08-17 all formats 403'd with 1.65.10 in tests; periodic POT enforcement; made-for-kids unavailable; Grayjay uses as live/Video fallback | req/req/rec, player rec | No |
| `ios` | Direct likely when not gated | No JS sig; may need PO | HLS live supported; PO required for HTTPS and HLS live after 30s | req (HTTPS/HLS)/req (DASH) | No |
| `mweb` | **Only muxed itag 18 direct observed; 28 adaptive no-url (SABR)** | No cipher | SABR-only `serverAbrStreamingUrl`; yt-dlp `REQUIRE_JS_PLAYER: true`; supports cookies/ad context | req/req/rec | Yes |
| `web` | Typically SABR or cipher; bot-check observed | yes, signatureCipher/cipher common | yt-dlp: YouTube forcing SABR for web/web_safari in some cases; PO required HTTPS/DASH | req/req/rec | Yes |
| `web_safari` | Same as web | yes | HLS pre-merged formats only for some sessions since 2026-07 | req/req/rec | Yes |
| `web_embedded` | Same as web; can bypass some age/community gates | yes | Our probe got `ERROR: This video is unavailable`; needs embed page config/`thirdParty.embedUrl` and possibly `encryptedHostFlags` | req/req/rec | Yes |
| `web_creator` | Requires sign-in | — | Not anonymous | req/req/rec; REQUIRE_AUTH | Yes |
| `web_music` | Requires music host | — | Not needed for www watch URLs | req/req/rec | Yes |
| `TVHTML5_SIMPLY_EMBEDDED_PLAYER` | Grayjay fallback for age/restricted; likely direct when accepted | uses STS | Our probe 403 `PERMISSION_DENIED`; exact request shape differs from Grayjay | not in yt-dlp registry | Grayjay uses STS/cipher machinery |

Additional notes from yt-dlp's dynamic client fallback logic **[S]**:

- Default clients with JS runtime: `('tv_samsung', 'visionos')`; without JS runtime: `('visionos',)`; authenticated: `('tv_downgraded', 'web')`; premium: same.
- After a response:
  - If live and unauthenticated, yt-dlp appends `android` for muxed HLS; if authenticated + JS runtime, `mweb`.
  - If `visionos`/`android_vr` response is `UNPLAYABLE`/`ERROR` and webpage contains `"made for kids"`, append `ios_producer` (and `web_embedded` if JS runtime).
  - If gated community (`LOGIN_REQUIRED` + `"Please sign in"`), append `web_embedded` if JS runtime.
  - If age-gated, append `web_embedded` (variant) and warn; for authenticated age-verified missing, try `web_creator`.
- Grayjay requests in parallel: primary WEB player data, initial data, and secondary `VISIONOS`, `TV_SAMSUNG`, `IOS_PRODUCER` (conditional on settings and no `simplify`/`forceUmp`); it then verifies candidate audio by HEAD / range near end of file (`contentLength - 150` to `contentLength - 50`) and picks the first verified source. It also supports `TVHTML5_SIMPLY_EMBEDDED_PLAYER` for age/controversial fallback and `IOS` HLS fallback for live. **[S]**

---

## 5. Live observations (2026-12-20, this machine)

All requests used one fresh homepage session (visitor/cookies obtained as described in §2), the same video id `YE7VzlLtp-4` ("Big Buck Bunny", public), one POST per profile, 0.35 s apart, then stopped because most profiles were bot-checked. Script: `/tmp/opencode/clients/probe.py`; per-profile sanitized JSON saved in `/tmp/opencode/clients/player-*.json`, summary in `/tmp/opencode/clients/summary-YE7VzlLtp-4.json`. No cookie/visitor values are copied here.

| Profile | HTTP | `playabilityStatus` | formats/adaptive | direct URLs | cipher/unplayable-url | notes |
|---|---:|---|---:|---:|---:|---|
| VISIONOS (Vidi 1.02) | 200 | `LOGIN_REQUIRED` "Sign in to confirm you’re not a bot" | 0/0 | 0 | 0/0 | Vidi's primary client failed |
| VISIONOS_GRAYJAY (1.04 app UA) | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | version/UA change did not help |
| IOS_PRODUCER | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | Vidi's second client failed |
| ANDROID | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| ANDROID_VR | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| IOS | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| TVHTML5 (Cobalt) | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| TV_SAMSUNG | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| **TVHTML5_SIMPLY** | **200** | **`OK`** | **1/29** | **30** | 0/0 | usable; `serverAbrStreamingUrl` present; heights 144–1080 (H.264/VP9/AV1); all direct URLs had `n`, `sig`, `lsig`, `expire`, `ip`; `expiresInSeconds: 21540` |
| TVHTML5_SIMPLY_EMBEDDED_PLAYER | 403 | — (error JSON) | 0/0 | 0 | 0/0 | `PERMISSION_DENIED`: "The caller does not have permission" |
| WEB | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| WEB_SAFARI | 200 | `LOGIN_REQUIRED` same | 0/0 | 0 | 0/0 | |
| WEB_EMBEDDED_PLAYER | 200 | `ERROR` "This video is unavailable" | 0/0 | 0 | 0/0 | no embed page config fetched |
| **MWEB** | **200** | **`OK`** | **1/28** | **1** | 0/28 | adaptive formats are SABR-only (no url/cipher); only muxed itag 18 direct (360p) |

Interpretation and limits:

- **Verified:** The exact session + header setup used by Vidi failed on its two clients, and on 9 other common profiles, with a bot check. `TVHTML5_SIMPLY` and `MWEB` still returned OK. This strongly supports adding client rotation and not treating `LOGIN_REQUIRED` as retryable.
- **Uncertain:** Because we tested many clients quickly from one fresh visitor/IP, we cannot separate "this IP is bot-gated generally" from "this visitor/fresh session is gated" or "request burst caused gating". We did not retry after bot-check. Do not model `TVHTML5_SIMPLY` as always available based on one run; treat it as one rotation candidate and measure health over time.
- **Not verified:** actual media playback of the returned URLs (we stopped after bot-check, and did not fetch googlevideo). The presence of `n=` means media acceptance must be tested per client.
- **Not verified:** 1440p/2160p availability for a 4K source; test video only exposed up to 1080p. yt-dlp's client comments indicate `ios_producer` is H.264/AAC oriented and `visionos`/`android_vr` have made-for-kids restrictions.

---

## 6. Recommendations for Vidi

### 6.1 Client registry and ordering

Replace the two `ClientProfile` constants with a table-driven registry (static structs plus config override `DIRECT_CLIENTS` or similar). Each entry should carry:

- `client_name`, `client_version`, `client_number`, `ua`, full `context.client` JSON fields, optional `third_party.embed_url` template, whether to send client-name/version/Origin headers, whether to send `X-Goog-Api-Format-Version: 2`, whether to send `playbackContext`/STS, and a client-family tag (`ios`, `android`, `tv`, `web`).
- `requires_js`/`po_risk` metadata for diagnostics and prioritization.
- A pinned version and a `last_verified` date; allow runtime override from config without code changes (YouTube rotates native client versions periodically; yt-dlp/Grayjay changed values in 2026).

Suggested anonymous rotation order (starting point, not a guarantee):

1. `VISIONOS` (1.02, Safari UA as yt-dlp, consider trying Grayjay app UA/1.04 as alternate variant only if needed).
2. `IOS_PRODUCER` (0.147.945, H.264/AAC, made-for-kids fallback).
3. `TVHTML5_SIMPLY` (1.0, number 75; needs STS and in yt-dlp JS player; observed OK on 2026-12-20; no cookies).
4. `TV_SAMSUNG` / `TVHTML5` (5.20260707 / 7.x; STS suffix considerations; TV may have DRM experiment on some sessions).
5. `ANDROID_VR` / `IOS` only as lower-priority fallbacks (token/403 risk documented by yt-dlp; `IOS` for HLS live if/when Vidi supports HLS).
6. `MWEB` / `WEB_EMBEDDED_PLAYER` as diagnostics or embed/age fallback only; `MWEB` is SABR-only for adaptive formats and `WEB` likely returns cipher/SABR, so they should only be used if Vidi can handle them or with yt-dlp fallback.
7. `TVHTML5_SIMPLY_EMBEDDED_PLAYER` as an age/community-gated fallback (Grayjay shape: UA, API format version 2, `thirdParty.embedUrl` watch URL, `clientScreen: EMBED`, `platform: TV`, STS; no client-name/version headers in Grayjay's helper). Validate against a real age-gated video before relying on it.

Avoid hardcoding local machine quirks (e.g. hardware AV1 decode limits) in published client defaults; expose codec preference in config if desired.

### 6.2 Request budget, error classification, retry/backoff

Define an error enum from both transport and response:

- `BotCheck` (`LOGIN_REQUIRED` reason contains `not a bot`)
- `LoginRequiredOther` (e.g. `Please sign in` community gate)
- `AgeGate` (`AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED`/reason keywords)
- `Unplayable` (`UNPLAYABLE`, `ERROR`, geo/membership/made-for-kids text)
- `RateLimited` (HTTP 429 or reason `try again later`)
- `ClientRejected` (HTTP 4xx JSON error, e.g. `PERMISSION_DENIED`, or `videoDetails.videoId` mismatch)
- `NoPlayableFormats` (SABR-only/cipher-only/no audio/no video)
- `StaleSession` (HTTP 401/403 with invalid key/session/STS hints, or signature/format failure after previously working)
- `TransientNetwork` (timeout, DNS, TLS, 5xx)

Rules:

- Do **not** retry `BotCheck`, `LoginRequiredOther`, `AgeGate`, `Unplayable`, `RateLimited` in a tight loop. For `BotCheck`, try at most one alternate client/session at most once (or none) and then fall back to yt-dlp or present the reason. Stop direct attempts; do not issue 6 requests.
- Limit one resolve call to the configured client list, stopping at the first usable candidate; only refresh session once if classification is `StaleSession`/signature. Keep a total per-video budget (e.g. ≤ 4 `/player` calls in the fast path, plus homepage refresh only when needed).
- Retry `TransientNetwork` with small exponential backoff + jitter (e.g. 200 ms, 500 ms, cap 1 try or 2), not a flat 150 ms.
- `ClientRejected`/`NoPlayableFormats` should move immediately to the next client without sleeping; optionally mark that client unhealthy for a short cool-down (e.g. 60–300 s) per process to avoid repeatedly hitting a dead profile.
- If all clients fail, fall back to yt-dlp (existing attempts). Additionally, if direct resolution succeeds but mpv exits with failure (especially 403/media open failure), allow yt-dlp fallback or re-resolve once with a different client. Track why direct failed for diagnostics/status bar.

### 6.3 Quality selection and format parsing

- Parse all formats into a normalized structure: itag, mime/container/codecs, width/height/fps/bitrate/contentLength, audio track metadata, DRM, live/OTF, init/index ranges, `url`/`signatureCipher`/`cipher`, `n`/`sig` query params. Skip DRM and unsupported ciphers; detect SABR-only explicitly (`serverAbrStreamingUrl` present and zero usable URLs) and report a distinct reason so rotation continues to another client.
- Support muxed-only fallback: if no adaptive audio exists, allow a muxed format as video+audio (mpv can play it without `--audio-file`) or use it as audio source when only one stream is available. Do not require both adaptive tracks to exist.
- Honor the requested quality strictly when possible: if requested `2160`/`1440` and the first client's best format is lower, do not immediately return it; either query the next client(s) for a higher format and pick the best across candidates, or report the actual capped height and only stop early when the requested height is met (or quality is `best`). This fixes the "no fallback beyond 1080p" limitation regardless of which client caps at 1080p.
- Prefer `formats`/`adaptiveFormats` from a client in an order that avoids low-quality muxed itag 18 when adaptive streams exist; select audio by explicit default/original track and language; skip damaged/duplicate `xtags` audio if possible; consider codec preference config (H.264/VP9/AV1) rather than relying solely on bitrate. Do not force AV1 on hardware that cannot decode it in shared defaults; leave optional.
- Validate `videoDetails.videoId == requested id` (reject mismatched responses).
- For live content, detect `videoDetails.isLiveContent`/`liveBroadcastDetails.isLiveNow` and either use HLS via yt-dlp or fail with a clear "live not supported by direct path" message; don't try to pick a random adaptive URL that only contains the last segment.

### 6.4 Media verification and proxy resilience

- Before committing to a direct source, perform a lightweight ranged probe on the chosen audio and video URLs (e.g. `Range: bytes=0-0` or Grayjay-style tail range) using the exact media headers/UA. Treat 200/206 with expected content type as valid; 403/404 means try next client/re-resolve. This catches CDN rejections and unsupported/expired URLs before mpv starts. Note Vidi already probes only when contentLength is missing; always probing the selected candidates costs two small requests and prevents bad mpv launches.
- Have `StreamProxy` hold a resolver context (video id, quality, selected client, session) so that an upstream 403/404/410 can:
  1. re-resolve fresh URLs (one bounded attempt, respecting bot-check budget), and
  2. continue serving the same local HTTP range from the new upstream URL at the same byte offset, without restarting mpv.
  Current chunk retries repeat the same dead URL 4 times at 100 ms and then close the socket. Also forward required media headers (`User-Agent`; `Referer`/`Origin` for `c=WEB` and `c=TVHTML5_SIMPLY_EMBEDDED_PLAYER` as Grayjay does with its URL `c` param; test `TVHTML5_SIMPLY` headers if it fails).
- Cache signed URLs only within a session for the current video/quality, respecting `expiresInSeconds`/`expire` and IP changes; never persist them. A user re-watching/resuming minutes later should re-resolve if near expiry.
- The proxy's `range` parsing and chunking are solid; consider handling HEAD-only requests identically (already done after header write) and never sending cookies to `googlevideo` (not needed; auth cookies could leak/change behavior).

### 6.5 Homepage/session implementation fixes

- Implement a minimal in-memory cookie jar: parse name/value/attributes, drop empty values (keep doing this), drop expired (`Expires`/`Max-Age`), store domain/path, replace on same name, merge `Set-Cookie` from homepage and `/player` responses, cap size/count; send only cookies matching `youtube.com`; preserve `PREF=hl=en&gl=US` unless explicitly overridden.
- Fetch homepage once per TTL with single-flight locking; store `api_key`, `visitor_data`, `sts`, `cookies`, `client_version`, `fetched_at`. Refresh on TTL with jitter and on classified stale/session errors only. Do not refresh on bot-check/permanent errors.
- Keep `api_key`/`visitor_data`/`sts` out of logs; redact cookies in debug output and error messages. The public API key and visitor data are still identifying/session material; never print full cookies/URLs (signed media URLs contain IP/expiry/signature).
- Consider supporting multiple visitor sessions only if health tracking shows a fresh visitor helps after a `LOGIN_REQUIRED` gate; never automate blind IP rotation or aggressive account-less scraping. Respect rate limits and stop on bot-check as observed.
- Update `client_context()`/`WEB` client version from homepage ytcfg or a maintained constant; avoid a version from 2025 in the metadata calls and separate 2026 homepage fetch. Make USER_AGENT and UA in `context.client` consistent with the profile.

### 6.6 Optional PO token / JS strategy (out of scope for pure no-JS, but decision guide)

- Vidi's current no-JS/no-cookie goal works best with the anonymous clients that yt-dlp marks `REQUIRE_JS_PLAYER: false` (`visionos`, `ios_producer`, `android`, `android_vr`, `ios`) and `tv_simply`/TV clients when their direct URLs are accepted without n-transform. Do not try to add `WEB`/`WEB_SAFARI`/`WEB_EMBEDDED`/`MWEB` as primary unless you either accept yt-dlp fallback or add a PO-token/JS solver; otherwise they mostly produce cipher/SABR/403 noise.
- If adding yt-dlp fallback remains the safety net, keep its `YTDLP_CLIENT` configurable (already done) and ensure direct-playback failures trigger it. Update README to describe the direct path and its limitations once behavior settles (current README still only discusses the yt-dlp pinned-client flow).

---

## 7. Open questions / verification checklist before changing code

1. Verify actual media playback (range fetch) for `TVHTML5_SIMPLY` direct URLs without `n` transformation; if raw URLs 403, either accept only clients whose URLs work raw (test `VISIONOS`/`IOS_PRODUCER` on a non-gated IP/visitor) or keep yt-dlp for this client.
2. Verify 1440p/2160p formats from a known 4K video across candidate clients on a non-bot-gated session, to confirm which profiles return >1080p and whether `visionos`/`ios_producer` are height-capped.
3. Verify whether sending `X-Goog-Api-Format-Version: 2` and omitting `Origin`/client-name headers (Grayjay shape) improves acceptance for native iOS/VisionOS/Android profiles compared with Vidi's current header set; run one profile per fresh session, not a burst.
4. Verify `TVHTML5_SIMPLY_EMBEDDED_PLAYER` request shape on an age-gated/embeddable video; confirm client number/headers and whether `thirdParty.embedUrl` should be the watch URL (Grayjay) or another origin.
5. Confirm per-client STS/player-JS requirement for TV clients; decide whether Vidi wants to keep TV clients (which yt-dlp treats as JS-player-required) or stays with no-JS clients + yt-dlp fallback.
6. Add unit tests for cookie expiry/empty filtering, error classification, SABR-only detection, muxed fallback, quality-not-met rotation, and proxy re-resolution callback.
