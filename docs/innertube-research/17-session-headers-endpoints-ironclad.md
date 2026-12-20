# 17 — InnerTube session, headers, cookies, and endpoints (implementation-ready audit)

Research date: 2026-12-20  
Scope: research/documentation only; no Vidi source, git state, or commits changed.  
Vidi tree: `v0.6.11` plus the currently uncommitted direct-playback work (`src/innertube.rs` 2163 lines, `src/youtube.rs` 1543 lines, `src/config.rs`, `src/events/actions.rs`).  
Reference: local **yt-dlp 2026.12.12** at `/usr/lib/python3.14/site-packages/yt_dlp/` (`extractor/youtube/_base.py`, `_video.py`, `_tab.py`, `_search.py`, `_redirect.py`, `networking/_helper.py`, `networking/_requests.py`, `cookies.py`, `extractor/youtube/jsc/_builtin/ejs.py`) and local **yt_dlp_ejs 0.9.0** (`/usr/lib/python3.14/site-packages/yt_dlp_ejs/`).  
Local offline probe artifacts from earlier docs: `/tmp/opencode/auth/` (homepage headers/HTML, per-client player responses) and `/tmp/opencode/clients/` (client matrix summary). No live YouTube requests were made for this document.  
Synthetic offline fixtures/checks for this document: `/tmp/opencode/it-session/` (`home.html`, `home_headers.txt`, `player_ok.json`, `player_botcheck.json`, `player_alert_error.json`, `browse_playlist_initial.json`, `browse_continuation.json`, `offline_check.py`; `offline_check.py` passes locally).

Evidence labels:

- **[V]** verified from the current Vidi working tree, the installed yt-dlp/yt_dlp_ejs source, or the saved local fixtures.
- **[P]** proposal / design choice for Vidi.
- **[?]** not proven by local source/fixtures; needs controlled verification before relying on it.

> Note: docs 01/02/03/13 were written against slightly older snapshots of the working tree. Where they differ from this document, the current-tree facts below take precedence: current direct profiles are **VISIONOS, ANDROID_VR, IOS_PRODUCER**; `SESSION_CACHE` is a single-flight async mutex held across the homepage fetch; direct playback failure now falls through to yt-dlp unless the user stopped; `CLIENT_VERSION` is `2.20261217.11.00`; reqwest is built with `gzip`, `brotli`, `deflate`, `http2`, and `rustls-tls-native-roots`; `stream_proxy` has a custom redirect policy and rejects encoded upstream responses.

---

## 0. Executive summary

1. **Vidi's direct player request is close to yt-dlp's, but not exact, and it is not using one coherent session identity across endpoints.** `fetch_player_session()` gets ytcfg/cookies/visitorData/STS from the homepage, but `post()` (search/browse/playlist/channel/resolve/continuation) uses a separate static WEB client with no visitorData, no cookies, no API key, no `X-Goog-Visitor-Id`, no `Origin`, no `X-YouTube-Client-Name/Version`, and a Chrome/124 UA while the homepage/player use Chrome/131 or native UAs. **[V]**
2. **The homepage bootstrap is missing yt-dlp's consent/preferences and cookie mechanics.** yt-dlp seeds `PREF=hl=en&tz=UTC` (preserving existing PREF fields) and `SOCS=CAI` into a real cookie jar before its first YouTube request; Vidi sends `Cookie: PREF=hl=en&gl=US` as a one-off header on the homepage, does not persist it, sends no `SOCS`, parses only the final response's `Set-Cookie`, drops all attributes (Expires/Max-Age/Domain/Path/Secure/Partitioned), and does not merge player-response cookies or rotated `responseContext.visitorData`. **[V]**
3. **Auto redirects and missing jar coherence are a regional/consent and identity risk.** If the homepage redirects to `consent.youtube.com` (or another host), reqwest follows automatically, cross-host redirects drop the manual `Cookie` header, intermediate-hop `Set-Cookie` is lost, and the final page has no ytcfg → "did not expose an API key" (classified transient and retried). yt-dlp models `consent.youtube.com/m?continue=...` and relies on its cookie jar. **[V] yt-dlp; [?] live regional prevalence.**
4. **Vidi sends extra/different player-body fields compared with yt-dlp for its tokenless native clients.** yt-dlp for `visionos`, `android_vr`, and `ios_producer` (`REQUIRE_JS_PLAYER: False`) sends `playbackContext.contentPlaybackContext` with only `html5Preference: "HTML5_PREF_WANTS"` — **no** `signatureTimestamp`, **no** `referer`, and **no** `cpn` in `/player`; context client gets `hl`, `timeZone: "UTC"`, `utcOffsetMinutes: 0` and **no** `gl`/`visitorData` in the body (visitorData goes in `X-Goog-Visitor-Id`). Vidi sends homepage STS + `referer` + `cpn` + `gl` + body `visitorData` and omits `timeZone`/`utcOffsetMinutes`. These are likely tolerated, but exact matching is the safer baseline. **[V] yt-dlp; [S]/[?] tolerance.**
5. **Vidi's error/retry policy still amplifies bot checks and does not honor rate limits.** `/player` is tried for all three profiles; any `StaleSession` (401/403) or `Transient` triggers one forced homepage refresh + another three profiles (worst case 2 homepage GETs + 6 player POSTs). `BotCheck` still burns three player requests and then `watch_video` falls into yt-dlp attempts. HTTP 429 is classified but there is no `Retry-After`/cooldown, no jittered exponential backoff, no per-client health, and reason `"This content isn't available, try again later"` is classified `Unplayable`, not rate-limited. **[V]**
6. **The metadata `post()` path has the largest systemic gaps.** Fixing it requires one session-aware request builder used by `/player`, `/browse`, `/search`, `/navigation/resolve_url`, and continuations: same snapshot, jar headers, `Origin`, client headers, visitor id, API key (or explicit omission matching yt-dlp), proper context, and response delta capture. **[V]/[P]**
7. **Continuation handling is better than docs 03 described but still incomplete.** Current `find_continuation` understands `continuationItemViewModel → continuationCommand.innertubeCommand.continuationCommand.token`, but it does not propagate `clickTrackingParams` as `clickTracking: {"clickTrackingParams": ...}`, does not read legacy `nextContinuationData`/`reloadContinuationData`, does not handle continuation-only intermediate pages (Vidi stops if a page yields no videos), does not update `visitorData` from continuation responses, and has no seen-token loop guard. **[V]**
8. **Endpoint coverage gaps remain:** channel `/playlists` (`LOCKUP_CONTENT_TYPE_PLAYLIST`), playlist title/unavailable-video reload (`params: "wgYCCAA="`), mix playlists (`list=RD...` → `/next` inline playlist), channel live pagination, channel avatar uncropped URL (`=s0`), search `sp` decoding beyond `%3D`, and no `/next` initial-data fallback. **[V]**
9. **Alternate endpoints/strategies** (`/next`, `/player` `params`, embed/`web_embedded`, `TVHTML5_SIMPLY`, music/mweb hosts, `youtube-nocookie`, `visitor_id`, `att/get`, `get_transcript`) are catalogued in §6 with evidence labels; only `/next` inline playlist and embedded config are present in local yt-dlp source. `visitor_id`, `att/get`, and `get_transcript` are **not** present in local yt-dlp 2026.12.12 and must be treated as unverified **[?]**.
10. **Recommended implementation shape:** a session snapshot + explicit in-memory cookie jar + bounded manual redirects + one request builder + profile registry + single-flight refresh with failure/rate-limit cooldown, then update all endpoints to use it. Full Rust sketches and offline-fixture tests are in §7–§8.

---

## 1. Current Vidi implementation — verified facts

### 1.1 HTTP clients and crate features [V]

`Cargo.toml`:

```toml
reqwest = { version = "0.12", default-features = false,
  features = ["json", "rustls-tls-native-roots", "gzip", "brotli", "deflate", "http2"] }
```

- **Compression** is enabled globally by Cargo features; reqwest adds `Accept-Encoding` and transparently decodes gzip/brotli/deflate unless a request overrides `Accept-Encoding`. `stream_proxy::proxy_http_client()` explicitly sends `Accept-Encoding: identity` and rejects non-identity `Content-Encoding` on range responses. **[V]**
- **TLS/HTTP:** rustls with native root store; HTTP/2 enabled (http1-only was removed from `http_client` in the current diff); no browser TLS impersonation. **[V]**
- `http_client()` (`innertube.rs:9-20`): one shared client, `pool_max_idle_per_host(32)`, connect timeout 10 s, total timeout 20 s, fixed UA `Mozilla/5.0 (X11; Linux x86_64) ... Chrome/124.0.0.0 Safari/537.36`, default redirect policy (follow up to 10). It is also used by `preview.rs` for thumbnails/preview images; do not turn it into a cookie-bearing session client without separating those call sites. **[V]**
- `direct_http_client()` (`innertube.rs:154-164`): separate client, connect 10 s, read 15 s, total 20 s, **no per-client UA** (every request sets UA explicitly), no custom redirect policy. Also used by `fetch_player_session()` and `fetch_player_data()`. **[V]**
- `stream_proxy::proxy_http_client()`: `http1_only`, custom redirect policy (max 4 hops, `validate_upstream_url` allowlist/private-host rejection), no idle pooling, connect 10 s, read 30 s; upstream request headers are `User-Agent`, `Range`, `Accept-Encoding: identity`, `Connection: close`. Does not send cookies/referer. **[V]**
- No `reqwest` `cookies` feature and no cookie store anywhere; cookies are only assembled as a manual `Cookie` string. **[V]**

### 1.2 Session bootstrap (`fetch_player_session`, `cached_player_session`) [V]

`innertube.rs:276-370`:

- `PlayerSession { api_key: String, visitor_data: String, sts: u64, cookies: String }`.
- `SESSION_CACHE: OnceLock<tokio::sync::Mutex<Option<CachedSession>>>`, `SESSION_TTL = 300s`.
- `cached_player_session(refresh)`:
  - Fast path: if `!refresh`, lock, if `fetched.elapsed() < TTL` return clone.
  - Then locks the same mutex again and holds it across `fetch_player_session().await` (so non-refresh concurrent callers are serialized and re-check the cache: single-flight for cold/stale fetch; forced `refresh=true` callers queue and each force a fetch).
  - On error, propagates error and leaves old cache entry untouched, but does not return stale session, does not set failure backoff/cooldown.
- `fetch_player_session()`:
  - `GET https://www.youtube.com/` with `DIRECT_WEB_UA` (Chrome/131 Linux), `Accept-Language: en-US`, `Cookie: PREF=hl=en&gl=US`.
  - Checks only `status.is_success()`; follows redirects automatically; parses final response only.
  - `collect_cookies(&resp)`: iterates final `Set-Cookie` headers, splits on first `;` (not quote-aware), takes `name=value`, keeps only non-empty name/value, joins with `; `; ignores every attribute, expiry, domain, path, deletion semantics, dedupe, ordering, size cap. Observed empty expired `__Secure-YEC=` is dropped by the empty-value guard; a non-empty expired/deletion cookie would be kept and sent.
  - Reads full HTML via `resp.text().await` with no body-size cap.
  - `extract_ytcfg(&html)`: brace-aware merge of **all** `ytcfg.set({...})` object calls (skips non-object calls), keeps braces inside strings/escapes. This is robust for the observed homepage shape.
  - Extracts only:
    - `INNERTUBE_API_KEY` (object key, else naive `find_json_string`),
    - `VISITOR_DATA` (object key, else `INNERTUBE_CONTEXT.client.visitorData`, else naive `find_json_string`),
    - `STS` (u64, numeric string, else `find_number_after("\"STS\":")`).
  - Discards all other ytcfg fields (client version/name, context, LOGGED_IN, DATASYNC_ID, session ids, PLAYER_JS_URL, rolloutToken, experiment flags).
- `collect_cookies` result is frozen into the session; player response cookies/rotations are never merged.

### 1.3 Player request (`fetch_player_data`, `resolve_direct_stream`) [V]

`innertube.rs:33-134, 615-842`:

- Profiles in order: `VISIONOS` (1.02, number 101, Safari UA), `ANDROID_VR` (1.65.10, number 28, Oculus app UA), `IOS_PRODUCER` (0.147.945, number 92, YouTube Producer app UA). Contexts match yt-dlp's static native contexts for those clients, plus `visitorData`, `hl: "en"`, `gl: "US"`.
- URL: `POST https://www.youtube.com/youtubei/v1/player?key=<api_key>&prettyPrint=false&id=<video_id>`.
- Headers: `Content-Type: application/json`, profile `User-Agent`, `Accept-Language: en-US,en;q=0.9`, `x-youtube-client-name: <num>`, `x-youtube-client-version: <version>`, `X-Goog-Visitor-Id: <visitor_data>`, `Origin: https://www.youtube.com`, and `Cookie: <session.cookies>` only if non-empty. No `Accept`, no `Sec-Fetch-*`, no `X-Goog-Api-Format-Version`, no auth headers (anonymous).
- Body:

```json
{
  "videoId": "<id>",
  "cpn": "<16 alnum xorshift>",
  "contentCheckOk": true,
  "racyCheckOk": true,
  "context": {
    "client": { "...profile fields...", "visitorData": "<visitor>", "hl": "en", "gl": "US" },
    "user": { "lockedSafetyMode": false }
  },
  "playbackContext": {
    "contentPlaybackContext": {
      "html5Preference": "HTML5_PREF_WANTS",
      "signatureTimestamp": <homepage STS>,
      "referer": "https://www.youtube.com/watch?v=<id>"
    }
  }
}
```

- HTTP status handling: 429 → `RateLimited`; 401/403 → `StaleSession`; other non-2xx → `ClientRejected`; transport errors → `Transient`; JSON decode errors → `Transient`. No body inspection on error responses, no `Retry-After`, no `alerts`, no response cookie/visitor capture, no size cap.
- Success path checks `videoDetails.videoId == requested` (rejects mismatches as `ClientRejected`), detects live via `videoDetails.isLive` / `microformat.playerMicroformatRenderer.liveBroadcastDetails.isLiveNow`, uses HLS/DASH manifest in passthrough mode if live (if present), otherwise `parse_direct_stream`; if no formats, falls back to `manifest_direct_stream`.
- `parse_direct_stream`: requires `playabilityStatus.status == "OK"`; classifies only `LOGIN_REQUIRED` with reason containing `"not a bot"` as `BotCheck`; other `LOGIN_REQUIRED` → `LoginRequired`; `AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED` → `AgeGate`; everything else non-OK → `Unplayable`. It does not inspect `errorScreen`/`subreason`, `alerts`, or rate-limit wording; `CONTENT_CHECK_REQUIRED` and `LIVE_STREAM_OFFLINE` fall into `Unplayable`.
- Format parsing: prefers adaptive video+audio within height cap; skips `drmFamilies` and missing `url`/`signatureCipher`; audio ranks original/default/non-descriptive, non-DRC/non-VB, stereo/≤2ch, bitrate; supports muxed fallback. No `n`/`sig` challenge solving, no SABR/UMP, no `pot`, no OTF skip (`targetDurationSec` / `FORMAT_STREAM_TYPE_OTF` are not filtered), no `serverAbrStreamingUrl` parsing except manifest fallback.
- `resolve_direct_stream`:
  - `session_attempt` 0/1. First pass uses cached session; tries all 3 profiles; collects `saw_refreshable` (`StaleSession`/`Transient` only). If `session_attempt == 0 && saw_refreshable`, sleeps 150 ms, forces session refresh, retries all 3 profiles once.
  - On homepage failure, retries fetch once after 150 ms, then returns `Transient`.
  - Does not stop on `BotCheck`/`LoginRequired`/`Unplayable`/`RateLimited` before exhausting profiles; no per-profile cooldown/health; no global rate-limit cooldown; no `Retry-After`.

`watch_video` (`events/actions.rs:135-269`) currently attempts direct up to 2 times (re-resolve each attempt) and, unless stopped/played successfully, falls back to yt-dlp client attempts (`primary`, built-in `visionos,web`, fallback `web`), so a bot-checked direct flow becomes 3 direct player requests + 2 homepages at most + multiple yt-dlp attempts. `YTDLP_CLIENTS` remains `visionos,web` / fallback `web` (`player.rs:1080-1082`), independent of the direct 3-profile list. **[V]**

### 1.4 Metadata API request (`post`) [V]

`innertube.rs:22-31, 844-859`:

- `client_context()`: `{"client":{"clientName":"WEB","clientVersion":"2.20261217.11.00","hl":"en","gl":"US"}}`.
- `post(endpoint, body)` overwrites `body["context"]` with `client_context()` and calls
  `POST https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false`
  with reqwest `.json(&body)`.
- `http_client()` supplies UA Chrome/124; no `Accept-Language`, `Origin`, `X-Goog-Visitor-Id`, client name/version headers, cookies, API key, `X-Goog-Api-Format-Version`.
- Only checks `status.is_success()` and parses JSON; errors are flattened to `anyhow` strings; no retries/backoff/cooldown, no alert/error body parsing, no response visitorData capture.
- Adopted by all metadata/feed endpoints below. Callers generally fall back to yt-dlp on `Err`, but some paths swallow (`let Ok(...) = ...`, `.ok()`, subscription feed per-channel errors → empty list).

### 1.5 Endpoint inventory in Vidi [V]

| # | Endpoint / host | Call sites | Request body (besides `post` context) | Continuation | Parsing / gaps |
|---|---|---|---|---|---|
| 1 | `GET https://www.youtube.com/` | `fetch_player_session` | — | — | ytcfg `INNERTUBE_API_KEY`, `VISITOR_DATA`, `STS`; header `PREF` only; final-hop cookies only |
| 2 | `POST /youtubei/v1/player?key=&prettyPrint=false&id=` | `fetch_player_data` | `videoId`, `cpn`, check-ok flags, client context, user lockedSafetyMode, playbackContext STS+referer | — | direct formats/live manifests; see §1.3 |
| 3 | `POST /youtubei/v1/search` | `search_videos` (`query`, optional `params` from `decode_sp`), `search_channels` (`query`, `params: "EgIQAg=="`) | `query`, optional `params`; continuations send only `continuation` | `paginate` ≤5 pages, max `limit`; `find_continuation` | parses `videoRenderer`/`gridVideoRenderer`/`playlistVideoRenderer`/`shortsLockupViewModel`/`lockupViewModel`; `search_channels` only first page, no avatar |
| 4 | `POST /youtubei/v1/browse` | `playlist_videos` (`browseId: VL<id>`), `live_now` (`browseId: UC4R8DWoMoI7CAwX8_LjQHig`), `channel_live` (`browseId + Streams params`), `channel_tab_videos` (`browseId + tab params`), `channel_meta` (`browseId` only) | see left; continuations only `continuation` | playlist/channel tabs use `paginate`; `channel_live` and `channel_meta` do not paginate | playlist entries via renderers/lockups (video/shorts only); channel playlists lockups skipped; `channel_meta` avatar last thumbnail uncropped only |
| 5 | `POST /youtubei/v1/navigation/resolve_url` | `resolve_browse_id` | `{"url": "<channel url>"}` | — | recursively finds first `browseEndpoint` with `browseId` starting `UC`; persistent `browse_ids.json` cache, no TTL; no `watchEndpoint` handling |
| 6 | Continuations on `/search` and `/browse` | `paginate` | `{"continuation": token}` | token from `find_continuation` | no `clickTracking`, no legacy continuations, stops on empty-video page, no visitor rotation/seen-set |
| 7 | Absent | — | — | — | no `/next`, `/player` params/embed, `/youtubei/v1/visitor_id`, `/att/get`, `/get_transcript` in current code |

Other URL helpers: `classify_url` recognizes channel `/videos|/shorts|/streams`, any `list=` as Playlist, `/results?search_query=` (not `/search?q=`); `/playlists` is unsupported → yt-dlp fallback. `browse_id_from_url` only direct `/channel/UC...`; handles resolved through `resolve_url`. `video_id_from_arg` (`youtube.rs:208-269`) accepts bare 11-char IDs, `youtu.be`, youtube.com / `*.youtube.com` / `*.youtube-nocookie.com`, paths `/watch?v=`, `/shorts/`, `/live/`, `/embed/`, `/v/`; rejects `/clip/`, playlists without video id, channel URLs; host suffix check is slightly loose for `youtube-nocookie.com` (any host ending in that string, not dot-anchored). **[V]**

### 1.6 Error, budget, cache summary [V]

- Session: one global snapshot, TTL 300 s, mutex held across fetch (single-flight for cache misses/expiry; forced refreshes serialize and all fetch); no jitter, no stale grace, no failure backoff, no persisted session/cookies.
- Direct resolve worst case per `resolve_direct_stream`: 2 homepage GET + 6 player POST (if any profile returned 401/403/transport/JSON error); 1 homepage + 3 player for pure BotCheck/NoFormats/Unplayable/RateLimited. `watch_video` can call `resolve_direct_stream` twice plus yt-dlp.
- Metadata `post`: no session identity, no rate limiter, no cooldown; subscription feed spawns up to `max_concurrent` (caller usually 8) get requests; avatar resolution uses semaphore 3; preview uses shared `http_client`.
- Persistent caches: `browse_ids.json` (no TTL), `channel_names.json`, `channel_avatars.json`, feed/subs-live caches (120 s for live); no cache for channel metadata/thumbnail in `innertube` beyond those.
- Network errors and statuses are stringified in metadata paths; direct errors are typed (`ResolveErrorKind`) but incomplete (no rate-limit reason/Retry-After/alerts).

---

## 2. yt-dlp 2026.12.12 reference behavior

### 2.1 Initialization, PREFS, consent, cookies [V]

`extractor/youtube/_base.py`:

- `YoutubeBaseInfoExtractor._real_initialize()` runs, in order:
  1. `_initialize_pref()` — reads existing `PREF` cookie for `https://www.youtube.com`, parses `parse_qsl`, overlays `hl` (extractor `youtube:lang` or `'en'`) and `tz='UTC'`, sets `.youtube.com` `PREF` cookie via `urllib.parse.urlencode(pref)`. Existing PREF fields are preserved; `tz=UTC` is added.
  2. `_initialize_consent()` — if authenticated cookies exist, returns; otherwise reads `SOCS` cookie. Exact code:

     ```python
     socs = self._youtube_cookies.get('SOCS')
     if socs and not socs.value.startswith('CAA'):  # not consented
         return
     self._set_cookie('.youtube.com', 'SOCS', 'CAI', secure=True)  # accept all (required for mixes)
     ```

     Net effect: if `SOCS` is missing or its value starts with `CAA`, yt-dlp sets `SOCS=CAI` (secure, `.youtube.com`); any other existing SOCS value is left untouched. `CONSENT` is not set by yt-dlp. **[V]**
  3. `_initialize_cookie_auth()` — detects `LOGIN_INFO` + SAPISID-family cookies; anonymous Vidi path has neither and must not send auth headers.
  4. `_check_login_required()`.
- yt-dlp accepts a manually supplied `Cookie` header only by loading it into its cookiejar and removing the raw header (`YoutubeDL._load_cookies`, `http_headers.pop('Cookie')`). All requests use the cookiejar per URL.
- `_youtube_cookies` = `self._get_cookies('https://www.youtube.com')` backed by `YoutubeDLCookieJar` (subclass of `http.cookiejar.MozillaCookieJar`); `YoutubeDLCookieJar.get_cookie_header(url)` builds the header with `http.cookiejar` RFC rules (domain match, path, secure, expiry, deletion via Set-Cookie/Max-Age=0, session cookies). `requests` handler uses the same `cookiejar` (`session.cookies = cookiejar`), so `Set-Cookie` on every redirect hop and every API response is merged automatically; `YoutubeDLCookieJar` adds Netscape load/save and `get_cookie_header`. Vidi is anonymous/in-memory; it should use equivalent semantics without disk persistence.
- Consent redirect extractor `YoutubeConsentRedirectIE` (`_redirect.py:205-248`) recognizes `https://consent.youtube.com/m?...` and returns `continue` query value; it does not itself solve consent. In normal yt-dlp runs, `PREF`/`SOCS` cookies avoid the wall, and the HTTP layer follows redirects with the jar preserving cookies.
- `extract_ytcfg(video_id, webpage)` uses regex `r'ytcfg\.set\s*\(\s*({.+?})\s*\)\s*;'` and JSON parse; Vidi's merge-all brace-aware parser is strictly better for pages with multiple blocks/non-object calls, keep it and combine with regex fallback only if needed. yt-dlp `_YT_INITIAL_DATA_RE` accepts `window["ytInitialData"] =` and `<script id="yt-initial-data">`; `_YT_INITIAL_PLAYER_RESPONSE_RE` matches `ytInitialPlayerResponse =`.

**Transport defaults** (`utils/networking.py`, `networking/_requests.py`, `networking/_helper.py`):

- `std_headers`: `User-Agent` = randomized modern browser UA by default, `Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8`, `Accept-Language: en-us,en;q=0.5`, `Sec-Fetch-Mode: navigate`. The requests handler adds `Connection: keep-alive` and `Accept-Encoding: gzip, deflate, br` (encodings supported by installed libs) and decodes content encodings. Per-request headers (client-specific `User-Agent`, `Content-Type`) merge over these.
- `make_ssl_context()` in `networking/_helper.py`: `ssl.PROTOCOL_TLS_CLIENT`, `verify`, ALPN `['http/1.1']`, minimum TLS 1.2 (OpenSSL 1.1.1+ non-LibreSSL), explicit cipher list, certifi or system roots. yt-dlp's requests handler creates a session per instance/proxy, `trust_env=False`, max redirects default (requests), follows redirects; yt-dlp `get_redirect_method` normalizes 301/302/303 POST→GET (307/308 preserve method). Vidi's reqwest: rustls native roots, HTTP/2 enabled, automatic redirects default 10; no ALPN/http1-only constraint on `direct_http_client`; TLS/HTTP2 fingerprint differs from yt-dlp/Python requests and browsers. **[V] source; [?] whether fingerprint affects bot checks.**
- yt-dlp `_download_webpage_with_retries` retries `(403, 429)` statuses for webpage/config fetches with `RetryManager` (default retry sleep/backoff); `ExtractorError` on non-network stops. Vidi has no equivalent for homepage.

### 2.2 Homepage / client config fetching in yt-dlp vs Vidi [V]

yt-dlp does **not** fetch `https://www.youtube.com/` as a generic session bootstrap for native clients:

- Webpage client default `web`: `_download_initial_webpage` fetches `https://www.youtube.com/watch?v=<id>&bpctr=9999999999&has_verified=1` (plus `&pp=<PLAYER_PARAMS>` if configured), using default web ytcfg UA if any (none for `web`), cookie jar; extracts `ytcfg`, `ytInitialData` (or fallback `next` API), `ytInitialPlayerResponse`.
- Client config fetches (`_download_ytcfg`) exist only for: `mweb` → `https://m.youtube.com`; `web`/`web_safari` → `https://www.youtube.com`; `web_music` → `https://music.youtube.com`; `web_creator` → `https://studio.youtube.com`; `web_embedded` → `https://www.youtube.com/embed/<id>?html5=1`; `tv`/`tv_downgraded`/`tv_samsung` → `https://www.youtube.com/tv`. For `visionos`, `ios_producer`, `android`, `android_vr`, `ios`, `tv_simply` it returns `{}` and uses the static default context.
- Search (`_search_results` in `_tab.py`) calls `_download_ytcfg('web', display_id)` unless `skip_webpage`, so its search body/headers use the homepage web ytcfg (including full `INNERTUBE_CONTEXT` and cookies). Tabs/playlists/videos normally parse ytcfg from the target webpage; if webpage data is missing, `_extract_tab_endpoint` calls `navigation/resolve_url` then follows `browseEndpoint`/`watchEndpoint`.
- `navigation/resolve_url` query is the endpoint params (`{'url': url}`) with standard API headers/context; response `endpoint.browseEndpoint` → `browse`, `endpoint.watchEndpoint` → `next`.
- In yt-dlp all API calls go through `_call_api` (`_base.py:877-895`):
  - URL `https://{host}/youtubei/v1/{ep}`, query `prettyPrint=false` plus `key=<api_key>` **only if** extractor arg `innertube_key`/caller provided one; by default yt-dlp's player/browse/search calls do **not** send `key` or `id` query parameters.
  - Body = `{"context": context}` + endpoint query/body merged; `headers` = `generate_api_headers(...)` + `content-type: application/json`; cookies via jar; retried by `_extract_response` for non-403/429 HTTP errors and 200-alert "unknown error"; incomplete-data retries if `check_get_keys` missing.

### 2.3 ytcfg fields observed and their use [V]

From `/tmp/opencode/auth/home.html` (observed 2026-12-20) and yt-dlp extraction:

| Field | Observed shape | yt-dlp / protocol use | Current Vidi |
|---|---|---|---|
| `INNERTUBE_API_KEY` | 39-char `AIza...` | Optional `key` query (config arg); public web key, not an auth secret; keep out of logs/docs | Extracted, always sent on player query |
| `VISITOR_DATA` | ~450-char percent-encoded string (`%3D` at end) | `_extract_visitor_data` order: config arg `visitor_data`, `VISITOR_DATA`, `INNERTUBE_CONTEXT.client.visitorData`, response `responseContext.visitorData`; sent as `X-Goog-Visitor-Id`; client body includes it when context from web ytcfg | Extracted, sent in header + all native body contexts |
| `STS` | integer `20802001` (also player JS config) | `_extract_signature_timestamp`: override arg → ytcfg `STS` → player JS regex `(?:signatureTimestamp|sts)\s*:\s*([0-9]{5,8})`; used in `contentPlaybackContext.signatureTimestamp` only when `sts` computed (i.e. when `player_url` used; no-JS profiles omit) | Extracted, sent for every profile |
| `INNERTUBE_CLIENT_NAME`, `INNERTUBE_CLIENT_VERSION` | `WEB`, `2.20261217.11.00` | `generate_api_headers` uses `INNERTUBE_CONTEXT_CLIENT_NAME` and client version fallback default; context uses `INNERTUBE_CONTEXT` | Hardcoded `CLIENT_VERSION`; not extracted |
| `INNERTUBE_CONTEXT_CLIENT_NAME`, `INNERTUBE_CONTEXT_CLIENT_VERSION` | `1`, `2.20261217.11.00` | `X-YouTube-Client-Name` numeric and version | Not extracted |
| `INNERTUBE_CONTEXT` | keys `clickTracking`, `client`, `request`, `user`; client keys include `acceptHeader`, `browserName`, `browserVersion`, `clientFormFactor`, `clientName`, `clientVersion`, `configInfo`, `deviceExperimentId`, `deviceMake`, `deviceModel`, `gl`, `hl`, `originalUrl`, `osName`, `osVersion`, `platform`, `remoteHost`, `rolloutToken`, `userAgent`, `userInterfaceTheme`, `visitorData` | `_extract_context` takes context from ytcfg or default, overwrites `client.hl`, `client.timeZone='UTC'`, `client.utcOffsetMinutes=0`; full web context used for web API bodies | Not extracted (only client.visitorData fallback) |
| `LOGGED_IN` | `false` | `_generate_cookie_auth_headers` adds `X-Youtube-Bootstrap-Logged-In: true` only if true; Vidi anonymous should ignore/false | Not extracted |
| `DATASYNC_ID` | string like `V22xxxx||` (format `DELEGATED_SESSION_ID||USER_SESSION_ID` or `USER_SESSION_ID||`) | `_extract_data_sync_id`, `_parse_data_sync_id`; used for auth/delegated headers and PO token binding; no `DELEGATED_SESSION_ID`/`USER_SESSION_ID` top-level observed | Ignored |
| `SESSION_INDEX` | integer (0 observed in fixture; absent/session-specific in real) | `X-Goog-AuthUser` only when auth/delegated | Ignored |
| `PLAYER_JS_URL` | `/s/player/32ecd6ef/player_es6_tcl.vflset/en_US/base.js` | `_extract_player_url`; with JS runtime, used to solve `n`/`sig`; `STS` / variant selection | Not extracted; no JS runtime |
| `WEB_PLAYER_CONTEXT_CONFIGS` | map with `WEB_PLAYER_CONTEXT_CONFIG_ID_KEVLAR_WATCH` etc.; each has `jsUrl`, `serializedExperimentFlags` (957 flags), `innertubeApiKey`, `datasyncId`, `playerStyle`, etc. | `_extract_player_url` fallback; `fetch_po_token` reads experiment flags `html5_generate_content_po_token`, etc.; web_embedded reads `..._EMBEDDED_PLAYER.encryptedHostFlags` after fetching embed page | Not extracted |
| `rolloutToken` (in context client / responseContext) | string | Not explicitly sent by yt-dlp default native contexts; web ytcfg context carries it if from page; responseContext can rotate it. Preserve for coherent session. **[S]** | Ignored |
| `HL`, `GL`, `EOM_VISITOR_DATA` | `en`, `US`, `EOM_VISITOR_DATA` absent | `hl` enforced by `_extract_context`; gl in context only from ytcfg; `EOM_VISITOR_DATA` not used in local yt-dlp | Hardcoded en/US |

Local observed homepage also had `WEB_PLAYER_CONTEXT_CONFIGS` flags `html5_generate_content_po_token=true`, `html5_generate_session_po_token=true`, plus many SABR flags; this is why web/MWEB responses are SABR/POT-gated in docs 01/02 probes. Native tokenless profiles do not use those flags. **[V] fixture; [S] implication.**

### 2.4 Exact yt-dlp `/player` construction [V]

From `_video.py:_extract_player_response` + `_generate_player_context` + `_base.py:_call_api`/`generate_api_headers`:

**URL/query**

```text
POST https://www.youtube.com/youtubei/v1/player?prettyPrint=false
```

- No `key`, no `id`, no `t`, no `pp` by default. `key` only if extractor arg `innertube_key`; body `params` only if extractor arg `player_params` or client `PLAYER_PARAMS` (none set in current client registry). `pp` is only added to the watch webpage query when `PLAYER_PARAMS` is configured.
- Host defaults to `www.youtube.com` for all clients except `web_music` (`music.youtube.com`); `_select_api_hostname` can override globally with extractor arg `innertube_host`.

**Body**

```json
{
  "videoId": "<id>",
  "context": {
    "client": {
      "clientName": "<profile>",
      "clientVersion": "<profile>",
      "...native profile device fields...": "...",
      "hl": "en",
      "timeZone": "UTC",
      "utcOffsetMinutes": 0
    }
    // for web/web_* only, context comes from fetched webpage ytcfg and can include
    // clickTracking, request, user, client.visitorData/rolloutToken/gl/browser fields
  },
  "playbackContext": {
    "contentPlaybackContext": {
      "html5Preference": "HTML5_PREF_WANTS"
      // "signatureTimestamp": <sts> only if sts != None
      // "encryptedHostFlags": "..." only for embedded clients with embed config
    }
    // "adPlaybackContext": {"pyv": true} only if use_ad_playback_context enabled
  },
  "contentCheckOk": true,
  "racyCheckOk": true
  // "params": "..." if player_params
  // "serviceIntegrityDimensions": {"poToken": "..."} if PO token
}
```

Key exact facts:

- `_generate_player_context(sts, ...)` puts `signatureTimestamp` only when `sts is not None`; it **never** emits a `referer` field. The `referer` field in Vidi is Vidi/Grayjay-specific, not yt-dlp.
- `sts` is computed only `if player_url else None`. `REQUIRE_JS_PLAYER` is false for `visionos`, `ios_producer`, `android`, `android_vr`, `ios`; `player_url=None` and therefore yt-dlp sends **no `signatureTimestamp`** for these clients. `tv_simply` and other TV/web clients have `REQUIRE_JS_PLAYER` true, and TV clients force `FORCE_STS_SUFFIX='001'` by constructing a player JS URL variant; `sts` then comes from player JS (or ytcfg `STS` if present in fetched config).
- yt-dlp does **not** put `cpn` in `/player`; `_mark_watched` creates a 16-char CPN for `playbackTracking` `videostatsPlaybackUrl`/`videostatsWatchtimeUrl` using alphabet `abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_` (includes `-`/`_`) and comment "works even with dummy cpn".
- For native profiles, body `context.client` does **not** include `visitorData` or `gl`; visitorData is in `X-Goog-Visitor-Id`. Vidi includes both; Grayjay includes both (docs 01). Both patterns appear accepted; pick one coherent pattern, preferably yt-dlp's exact native shape or Grayjay's verified native shape if using Grayjay headers.
- For native profiles `context` has no `user` object from yt-dlp default; Vidi adds `user.lockedSafetyMode=false` (Grayjay-style, likely benign). Web ytcfg context includes user/clickTracking/request.

**Headers**

`generate_api_headers` for an anonymous request:

```text
X-YouTube-Client-Name: <numeric client number as string>
X-YouTube-Client-Version: <profile client version>
Origin: https://www.youtube.com
X-Goog-Visitor-Id: <visitor_data>
User-Agent: <profile context client.userAgent, else default random UA>
Content-Type: application/json
Cookie: <jar cookies for www.youtube.com>   (when non-empty)
Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8   (global std header)
Accept-Language: en-us,en;q=0.5             (global std header; ytcfg hl only in context)
Sec-Fetch-Mode: navigate                    (global std header)
Accept-Encoding: gzip, deflate, br          (added by requests handler)
Connection: keep-alive                      (added by requests handler)
```

- yt-dlp does **not** send `X-Goog-Api-Format-Version`, `X-Goog-PageId`, `X-Goog-AuthUser`, `Authorization`, or `X-Origin` for anonymous requests. Auth/delegated headers are added only when logged-in cookies/session ids exist (`_generate_cookie_auth_headers`).
- Grayjay sends `X-Goog-Api-Format-Version: 2` on some native client helpers (docs 01), but yt-dlp does not; not required for current tokenless profiles in yt-dlp's implementation. **[S]**
- Vidi's lowercase `x-youtube-client-name/version` is equivalent on the wire.

**Per-profile values (yt-dlp 2026.12.12 table, [V])**

| yt-dlp key | clientName / version / number | Device context fields | UA | REQUIRE_JS_PLAYER | STS behavior |
|---|---|---|---|---|---|
| `visionos` | `VISIONOS` / `1.02` / 101 | `deviceMake: Apple`, `deviceModel: RealityDevice17,1`, `osName: visionOS`, `osVersion: 26.5.23O471` | Safari Mac `Version/26.0 Safari/605.1.15` | false | no STS in `/player` |
| `android_vr` | `ANDROID_VR` / `1.65.10` / 28 | `deviceMake: Oculus`, `deviceModel: Quest 3`, `androidSdkVersion: 32`, `osName: Android`, `osVersion: 12L` | Oculus app UA | false | no STS |
| `ios_producer` | `IOS_PRODUCER` / `0.147.945` / 92 | `deviceMake: Apple`, `deviceModel: iPhone16,2`, `osName: iPhone`, `osVersion: 18.3.2.22D82` | Producer app UA | false | no STS |
| `tv_simply` | `TVHTML5_SIMPLY` / `1.0` / 75 | none | default global UA (probe used Chrome 131) | true | forced STS suffix `001`, player JS |
| `tv` / `tv_downgraded` / `tv_samsung` | `TVHTML5` / versions `7.20260707.07.00`, `5.20260707`, `5.20260707` / 7 | Samsung Tizen fields for `tv_samsung` | Cobalt / Tizen / Cobalt short UA | true | forced suffix `001` for `tv`/`tv_downgraded`/`tv_simply`; note `tv_samsung` has no FORCE_STS_SUFFIX in installed table |
| `android` / `ios` | `ANDROID` 21.26.364/3; `IOS` 21.26.4/5 | Android/iPhone fields | app UAs | false | no STS; PO policies required for some HTTPS/HLS |
| `web` / `web_safari` / `web_embedded` / `mweb` | `WEB`/`WEB_EMBEDDED_PLAYER`/`MWEB` | web context from fetched page; embedded adds `thirdParty.embedUrl` | default/Safari/iPad | true | player JS; SABR/POT risk |
| `web_music` | `WEB_REMIX` / `1.20260707.12.00` / 67 | host `music.youtube.com` | default | true | player JS |
| `web_creator` | `WEB_CREATOR` / `1.20260708.06.00` / 62 | `REQUIRE_AUTH: true` | default | true | not anonymous |

Note: Vidi's VISIONOS Android fields match; iOS Producer match; ANDROID_VR match. Vidi's `android_vr` UA matches yt-dlp. Vidi uses profile UA in both header and context client `userAgent` (matches yt-dlp).

### 2.5 Response/error processing in yt-dlp vs Vidi [V]

`_extract_response` (`_base.py:1335+`) + `_real_extract` (`_video.py:4085+`):

- On non-2xx: reads first 512 bytes; if JSON, extracts `error.message` and reports via `_report_alerts`; retries non-403/429 statuses through `RetryManager`; treats 403/429 as fatal-ish for this client/request.
- On 200: `_extract_and_report_alerts(response)` scans top-level `alerts[]` entries for `type`/`text`; `type == error` raises (except ignored warnings), retries if `'unknown error' in msg.lower()`. Vidi ignores `alerts`.
- `check_get_keys` ensures response contains expected content; retries "Incomplete data received" via `RetryManager`; Vidi does not.
- Playability errors: yt-dlp inspects `playabilityStatus.errorScreen.playerErrorMessageRenderer.reason/subreason`, `playerInterstitialRenderer.content.interstitialViewModel`, `playerCaptchaViewModel` (adds captcha note), `errorScreen.playerLegacyDesktopYpcTrailerRenderer.trailerVideoId` (follows trailer), `playableInEmbed`, `desktopLegacyAgeGateReason`, `_is_agegated` keywords, `_is_gated_community` (`LOGIN_REQUIRED` + reason exactly `"Please sign in"`), `_is_unplayable` (`UNPLAYABLE`), `_is_error_response` (`ERROR`), and `"This content isn't available, try again later"` → rate-limited warning (up to an hour). Vidi only reads `status`/`reason`.
- Response metadata: `responseContext.visitorData` is extracted from every response in tab continuations (`visitor_data = _extract_visitor_data(response) or visitor_data`) specifically to avoid infinite extraction loops; `responseContext.mainAppWebResponseContext.datasyncId`, `responseContext.rolloutToken`, `responseContext.maxAgeSeconds`, `alerts`, `trackingParams` are available. Vidi ignores all on player/metadata responses.
- JS challenges: installed `yt_dlp_ejs 0.9.0` + `jsc/_builtin/ejs.py` (providers for deno/bun/node/quickjs) solve `n` and `sig` in bulk using downloaded player JS when a client requires JS. `_extract_formats_and_subtitles` collects `n` query challenges from HTTPS format URLs and `/n/<challenge>/` manifest paths, solves via `JsChallengeDirector`, replaces `n` (and signature via `signatureCipher`/`s`), appends `pot` when available; removes/keeps formats based on PO policy. Vidi has none of this; it currently relies on native tokenless profiles where yt-dlp policy marks GVS/player PO not required and `REQUIRE_JS_PLAYER=False`. If adding `tv_simply`/web/embedded, Vidi must either implement/borrow JS challenge solving + embedded config or accept raw URLs and verify media acceptance. **[V]/[?]**

### 2.6 Endpoints yt-dlp uses that Vidi lacks [V]

- `/youtubei/v1/next`:
  - initial data fetch: `query = {videoId, contentCheckOk: true, racyCheckOk: true}`, context from webpage ytcfg, `check_get_keys='contents'`, `fatal=False`, default client webpage client (`_video.py:4041-4056`).
  - inline playlist/mix continuation (`_tab.py:825-854`): `query = {playlistId, videoId: watchEndpoint.videoId or last_id, index: watchEndpoint.index or len(videos), params: watchEndpoint.params or 'OAE%3D'}`, ep `next`, reads `contents.twoColumnWatchNextResults.playlist.playlist`; loops yielding only new entries after last_id.
  - watch-next metadata/comments/description extraction also uses `next` elsewhere in `_video.py`.
- Playlist `browse` reload with unavailable videos: `params: "wgYCCAA="`, `browseId: "VL<id>"` (`_tab.py:940-952`).
- `YoutubeTabIE` channel tabs and playlists: tab params are discovered from metadata/webpage; yt-dlp handles `ChannelTab` playlists via `lockupViewModel` content types `LOCKUP_CONTENT_TYPE_PLAYLIST`, `_PODCAST`, `_SHOW`, `_COURSE`.
- `navigation/resolve_url` response can map to `browse` or `next` (`_tab.py:1015-1035`).
- `live_chat/get_live_chat` / `get_live_chat_replay` in `downloader/youtube_live_chat.py` (not needed for Vidi's current chat; Twitch-only chat).

No `visitor_id` or `att/get` or `get_transcript` endpoint exists in these local yt-dlp sources (grep across `yt_dlp` found only `youtubei/v1/{ep}` generic and `live_chat/*`). Treat them as unverified **[?]**.

---

## 3. Mismatch and bot-check trigger analysis

### 3.1 Concrete mismatches (Vidi vs yt-dlp reference) [V]

| Area | Vidi now | yt-dlp reference | Risk / fix |
|---|---|---|---|
| Session bootstrap URL | `GET https://www.youtube.com/` | Watch page `/watch?v=<id>&bpctr=9999999999&has_verified=1` for web; client config endpoints for web/tv/mweb; native clients static | Homepage works for ytcfg, but watch page may carry initial player response and per-video experiment/context; keep homepage bootstrap but support watch/config fallback **[P]** |
| Pref/consent | One-off `Cookie: PREF=hl=en&gl=US`; no SOCS; jar not persisted | Jar seeded `PREF=hl=en&tz=UTC` (preserve fields) + `SOCS=CAI` (unless non-CAA SOCS), cookies on all requests | Consent wall/redirect, inconsistent prefs, missing identity cookies; implement jar + manual redirects + consent handling |
| Cookie jar | Final response only, naive `split(';')`, no expiry/domain/path/deletion/dedupe; no merge from player/API; empty values dropped | RFC cookie jar, every hop, expiry/deletion/domain/path, merge all responses | Region wall, expired/deleted cookies forwarded, rotated cookies lost, quoted values misparsed |
| `post()` identity | WEB only, Chrome/124, static version, no API key/visitor/cookies/headers | Web context from fetched ytcfg, version from page, visitor/cookies, API headers, Origin, content-type; API key optional | Metadata/search/browse/continuation may be treated as anonymous scripted traffic; experiment/version mismatch; empty continuations |
| Player URL | `?key=...&prettyPrint=false&id=...` | `?prettyPrint=false` (no key/id default) | Both tolerated; key in URL increases leak risk in logs; prefer `prettyPrint=false` + optional key if needed; keep id out or harmless |
| Player headers | Missing Accept, Sec-Fetch-Mode; `Accept-Language: en-US,en;q=0.9`; no PREF/SOCS jar; lowercase client headers | Standard headers + jar + profile UA + Origin + visitor; content-type | Align headers; use jar; keep per-profile UA |
| Native body | Includes `cpn`, homepage `STS`, `referer`, `gl`, `visitorData`, `user.lockedSafetyMode`; missing `timeZone`, `utcOffsetMinutes` | Native context has `hl`, `timeZone`, `utcOffsetMinutes`; no gl/visitor in body; no cpn/STS/referer; no user | Exact-shape alignment; keep extra fields only if measured beneficial; add timezone; decide visitorData placement |
| `cpn` randomness | xorshift time/pid, alphabet 62 (no `-_`) | 64-char alphabet, comment dummy ok; only used in mark-watched by yt-dlp | Use CSPRNG/`rand` or `/dev/urandom`, 64-char alphabet; don't rely on cpn for uniqueness |
| STS use | Homepage STS for all 3 profiles | Only for JS-player clients; native profiles omit; TV forces suffix `001` + player JS | Sending wrong STS may create experiment mismatch; omit for native profiles or retrieve per client config when needed **[S]/[?]** |
| Error classification | status/reason only; `RateLimited` only 429; no alerts/errorScreen/subreason; rate-limit wording → Unplayable | alerts, errorScreen, subreason, captcha, rate-limit reason, community/age keywords | Misclassifies permanent vs rate-limit vs captcha; affects retry/fallback |
| Retry/backoff | 3 profiles × 2 attempts on refreshable; 150 ms flat sleep; BotCheck still all profiles; no Retry-After/cooldown; yt-dlp fallback always after | `RetryManager` backoff for network/5xx; 403/429 not retried; no blind client loop | Can deepen bot flag/rate limit; implement budgets in §8 |
| Metadata continuation | token only, no clickTracking, stops on empty page, no seen-set/visitor update | token + clickTrackingParams, legacy next/reload, follow continuation-only, update visitorData, loop guard | Truncated playlists/feeds, loops; fix in request/continuation layer |
| Channel/playlist parsing | `/playlists` unsupported; lockup playlists skipped; playlist title not set; mix not handled; avatar last not `=s0`; channel live first page only | playlists lockup support, title extraction, reload unavailable, mix via next, avatar uncropped (`=s0`), tabs from metadata | Feature gaps/fallback to yt-dlp; implement endpoint functions |
| Region/language | hardcoded `hl=en`, `gl=US`, no config | `lang` extractor arg, `hl` in context, `PREF` `hl`/`tz=UTC`, no gl unless from context | Configurable `YOUTUBE_LANG`/`REGION`; keep coherent across PREF/context/Accept-Language |
| Compression/TLS | reqwest rustls/HTTP2, gzip/br/deflate; proxy manually identity | Python requests TLS/HTTP1.1 ALPN, gzip/br/deflate; random UA | Compression OK; TLS fingerprint differs; verify with real requests after changes; don't disable HTTP2 blindly without testing |
| Session rotation | ignores response `Set-Cookie`, `responseContext.visitorData`, `rolloutToken` | updates visitorData from responses; cookies jar merges | Stale mixed fingerprint; implement response delta merge |

### 3.2 Likely bot-check triggers and priority [V]/[S]/[?]

1. **Client × video × visitor/IP reputation**, not a single global IP ban (docs 02 live matrix). Native profiles `VISIONOS`/`IOS_PRODUCER` were bot-checked on some videos/sessions while `TVHTML5_SIMPLY`, `ANDROID_VR`, `IOS_PRODUCER` fresh session worked. Keep multiple native profiles and do not treat BotCheck as permanent video failure. **[V]**
2. **Burst/retry amplification**: Vidi issues sequential profile requests in quick succession, retries refreshable errors with 150 ms, and on failure falls into yt-dlp; scripted timing and repeated same-session requests likely worsen risk. Implement request budget, jitter/backoff, stop on BotCheck after at most one alternate profile, cooldown. **[S]/[P]**
3. **Identity incoherence**: metadata calls without visitor/cookies/UA consistency, player cookies without PREF/SOCS, missing `timeZone`/`utcOffsetMinutes`, Chrome/124 vs Chrome/131 vs native UAs, hardcoded client version vs homepage ytcfg. Fix with one snapshot and unified builder. **[S]/[P]**
4. **Diagnostic mismatch**: Vidi sends extra STS/referer/cpn/user fields on native profiles that yt-dlp does not; while probes got OK with Vidi-shaped requests for VISIONOS on some videos, exact shape alignment removes an unknown. **[S]/[P]**
5. **Missing consent cookies/region redirects** can make homepage bootstrap look like a bot/transient failure; add PREF/SOCS jar + redirect handling. **[S]/[P]**
6. **PO token/SABR gating** is separate from bot check: web/MWEB/`IOS` may return SABR-only/no direct URLs; native `VISIONOS`/`IOS_PRODUCER`/`ANDROID_VR` are chosen because yt-dlp policy defaults don't require PO tokens, but enforcement can change; detect SABR-only distinctly and rotate/fallback. **[V] docs 02 + yt-dlp policy table; [?] future enforcement.**

---

## 4. Endpoint-by-endpoint implementation specification

All requests below should use the unified session request builder (§7) with snapshot, jar, headers, visitorData, timeout/body caps, redirect policy, response delta capture, error classification, and shared rate-limit cooldown. Query/body fields shown as exact target; deviations from current Vidi are called out.

### 4.1 Session bootstrap — `GET https://www.youtube.com/`

1. Seed fresh in-memory jar (if no existing session): `PREF=hl=<lang>&tz=UTC` (preserve fields if jar has PREF), `SOCS=CAI` per yt-dlp logic, domain `.youtube.com`, path `/`, secure for SOCS/PREF as appropriate (PREF yt-dlp sets non-secure in `_set_cookie`; secure is fine for https only? To match yt-dlp use secure=False for PREF, secure=True for SOCS; either works over https). **[P]**
2. GET with headers: browser-like UA (make it consistent: derive from ytcfg Web profile/context if available; default Chrome 131 or configurable), `Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8`, `Accept-Language: <lang>,en;q=0.9`, `Sec-Fetch-Mode: navigate`, `Accept-Encoding: gzip, br, deflate` (reqwest auto), `Cookie` from jar for `www.youtube.com/`. **[P]**
3. Manual redirect loop (`Policy::none()`): follow max 5 hops, only https; collect `Set-Cookie` from every hop into jar before next request; if redirect host is `consent.youtube.com` (or path `/m?continue=`) parse `continue` query, set/ensure `SOCS=CAI`/`PREF`, and follow to the `continue` target if it is `https://www.youtube.com/...` (reject arbitrary hosts); on redirect loop/non-youtube final host, return typed `ConsentRedirect`/`UnexpectedHost` error; never send auth/cookies to non-YouTube hosts. **[P]**
4. Read body with cap (e.g. 2 MiB; observed uncompressed homepage ~915 KB), decompress via reqwest, parse merged `ytcfg.set` objects; if no API key/visitorData/STS, attempt fallback to watch page config for a known video? For generic session fetch, return clear `SessionParse` error; optionally retry once with different `hl`/consent reset only if consent-related. **[P]**
5. Extract full session fields (§2.3); keep raw `INNERTUBE_CONTEXT` minus `remoteHost`? Keep in memory only, never log/Debug; redact on error. **[P]**
6. Session TTL: proposed 15–30 min with ±10% jitter; refresh on explicit session-invalid signals (HTTP 401/403 with error body, invalid/missing key, visitor empty, after all profiles fail with StaleSession/Transient, or after deliberate cooldown). Do not refresh on BotCheck/Unplayable/Age/Login by default (optional one refresh after cooldown if policy allows; docs 02 recommends not looping). **[P]**

For metadata/search using web client, yt-dlp fetches `https://www.youtube.com/` config separately (`_download_ytcfg('web')`) and uses its `INNERTUBE_CONTEXT`; for Vidi the bootstrapped homepage ytcfg can serve that role directly, which is an improvement if its context is used consistently for web API calls. **[V]/[P]**

### 4.2 Player — `POST https://www.youtube.com/youtubei/v1/player`

Target request builder:

- URL `https://www.youtube.com/youtubei/v1/player?prettyPrint=false` (optionally `&key=<api_key>`; no `id`, no `t`, no `pp`; body `params` only if profile/config sets `player_params`). **[P]**
- Headers per profile (see §7 table):
  - `Content-Type: application/json`
  - `User-Agent: profile.user_agent`
  - `Accept: */*` or yt-dlp global HTML Accept? yt-dlp sends global HTML Accept even for JSON; matching yt-dlp means `Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8`; either is likely fine, choose exact yt-dlp for baseline **[P]**
  - `Accept-Language: <lang>,en;q=0.9` (yt-dlp global is `en-us,en;q=0.5`; use coherent configured value) **[P]**
  - `X-YouTube-Client-Name: <num>`
  - `X-YouTube-Client-Version: <version>`
  - `X-Goog-Visitor-Id: <visitor_data>`
  - `Origin: https://www.youtube.com`
  - `Cookie: <jar header>` (jar always includes PREF/SOCS + session cookies)
  - Optional `Sec-Fetch-Mode: navigate` if matching yt-dlp global headers; not required for native app profiles but harmless/verify. **[P]**
  - No `Authorization`/`X-Goog-PageId`/`X-Goog-AuthUser`/`X-Origin` for anonymous. If `LOGGED_IN=false`, never send auth headers even if DATASYNC_ID present. **[V]**
- Body:
  - `videoId`: id.
  - `contentCheckOk: true`, `racyCheckOk: true`.
  - `context`: profile context with `clientName`, `clientVersion`, native device fields, `userAgent`, `hl`, `timeZone`, `utcOffsetMinutes: 0`, plus `gl`/`visitorData` only if adopting Grayjay/native-probe shape; for exact yt-dlp native shape, omit `gl`/`visitorData` from client body and rely on header + configured `gl`? Note Vidi observed requests used both and worked on some profiles; choose one and document. Suggested: send `hl`, `timeZone: "UTC"`, `utcOffsetMinutes: 0`, `gl` from config, `visitorData` in header and client (Grayjay/Vidi shape) — but if matching yt-dlp baseline, remove `gl`/`visitorData` from body for native profiles. Provide config toggle? Better pick yt-dlp exact for native and test; docs 02 probe tested Vidi shape with gl/visitor; not both systematically. **[P]/[?]**
  - `context.user`: `{"lockedSafetyMode": false}` (yt-dlp native omits; Grayjay/probe Vidi uses; keep optional/benign; verify if bot-check changes). **[S]**
  - `playbackContext.contentPlaybackContext`: `{"html5Preference":"HTML5_PREF_WANTS"}` for native profiles; add `signatureTimestamp` only for profiles whose `sts_mode` requires it (TV/web with JS config), no `referer` field (or keep only if a targeted client needs it; current Vidi works with it on some videos, but yt-dlp never sends it). For embedded add `encryptedHostFlags` from embed ytcfg. For `web_music`/`mweb` ad context optional `adPlaybackContext: {"pyv": true}` only if needed. **[V]/[P]**
  - `cpn`: optional; yt-dlp omits; if kept, CSPRNG 16 chars alphabet `a-zA-Z0-9-_`.
  - `serviceIntegrityDimensions.poToken`: only if a PO token provider is added; absent on tokenless path. **[V]**
  - `params`: only configured client `PLAYER_PARAMS`/extractor arg; none default. **[V]**
- Response:
  - Capture `Set-Cookie` headers and `responseContext.visitorData`/`rolloutToken`/`datasyncId`/`maxAgeSeconds` into session delta before/after JSON parse; merge only if snapshot generation matches. **[P]**
  - Parse top-level `alerts`; classify error status/reason/errorScreen/subreason/captcha; parse `playabilityStatus.status` and `reason`/subreason. Classify HTTP status: 200 with playable or policy status; 401/403 with `StaleSession` unless body indicates client/policy error (`ClientRejected`); 429 with `Retry-After`; 5xx `Transient`; parse JSON error message on 4xx. **[P]**
  - Policy error classification proposals:
    - `BotCheck`: `LOGIN_REQUIRED` + reason/subreason contains `not a bot` / `confirm you’re not a bot` (normalize curly apostrophe `\u2019`).
    - `LoginRequired`: `LOGIN_REQUIRED` other; if reason `Please sign in` → community gate (try embed only if implemented); detect private/members via reason/subreason.
    - `AgeGate`: status `AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED`, `desktopLegacyAgeGateReason`, reason keywords.
    - `RateLimited`: HTTP 429, `Retry-After`, or reason/subreason contains `"This content isn't available, try again later"`, or `playabilityStatus.errorScreen.playerCaptchaViewModel`? Captcha is separate `Captcha` feeding cooldown/manual action. **[V] yt-dlp strings; [P]**
    - `Unplayable`: `UNPLAYABLE`/`ERROR`/`LIVE_STREAM_OFFLINE`/`CONTENT_CHECK_REQUIRED` with reason; distinguish `LiveOffline` if desired.
    - `NoFormats`: no usable direct formats after attempting live/manifest handling; include diagnostic (`sabr_only`, `cipher_only`, `pot_gated`, `drm`, `manifest_only`).
    - `StaleSession`: 401/403 with session invalid/empty body or missing formats after prior success; refresh once only.
    - `Transient`: transport/timeout/5xx/JSON truncated; bounded retry/backoff.
  - Preserve current stream parsing improvements; add filters: skip `type == "FORMAT_STREAM_TYPE_OTF"` when not live-from-start, handle `targetDurationSec` live adaptive, detect SABR-only (`serverAbrStreamingUrl` present and no direct URLs), skip `drmFamilies`, prefer muxed fallback correctly; raw `n=` note: if `n` present and media 403s, cannot solve without JS runtime—consider optional `yt-dlp` fallback or external EJS-like runtime later **[P]/[?]**.

### 4.3 Search — `POST /youtubei/v1/search`

- Initial body: `{"query": query}` plus `"params": decoded_sp` if non-empty; `params` for channels `"EgIQAg=="` (or yt-dlp search default `EgIQAfABAQ==` for videos only if user has no sp; note Vidi passes no params when empty and currently gets mixed results; yt-dlp `YoutubeSearchIE` uses `EgIQAfABAQ==`, `YoutubeSearchURLIE` passes URL sp or None. Consider defaulting to videos-only params for Vidi's video search or keep mixed? Vidi filters renderers; preserving current no-params behavior is compatible with current search UI; document choice). **[V]/[P]**
- `decode_sp`: percent-decode all `%XX` sequences (including `%2B`, `%2F`) then normalize `%3D`/double-encoded `%253D`; current `decode_sp` only replaces two literals and would leave other escapes broken. Search results URL parsing `percent_decode_plus` already decodes UTF-8 plus; reuse for sp with no plus→space conversion. **[P]**
- Continuation body: `{"continuation": token, "clickTracking": {"clickTrackingParams": ctp}}` if ctp present; same context/client headers/session cookies; response paths include `contents.twoColumnSearchResultsRenderer...`, `onResponseReceivedCommands[0].appendContinuationItemsAction.continuationItems`, `onResponseReceivedEndpoints`, `continuationContents`. **[V]/[P]**
- Channel search: paginate if limit > first page (currently none); parse `channelRenderer`/`gridChannelRenderer`, `channelId`, `title`, `thumbnail`/avatar thumbnails (current returns avatar None). **[P]**
- Error handling: propagate typed errors/retry/cooldown; current `fetch_search` falls back to yt-dlp on any error; keep fallback but do not hammer if rate-limited cooldown active. **[P]**

### 4.4 Browse / playlists / channel tabs / live / channel meta

**Playlist** `POST /youtubei/v1/browse`, `browseId: "VL<id>"`:

- Body: `{"browseId":"VL<id>"}`; continuation body `{"continuation": token}` + optional clickTracking; same session headers/context.
- Parse title/description from `metadata.playlistMetadataRenderer` / `header.pageHeaderRenderer` / legacy `header.playlistHeaderRenderer` / sidebar; set `playlist_title` (currently never set by `playlist_videos`, only `playlist_url`).
- Entries: legacy `playlistVideoRenderer` (also `gridVideoRenderer`), newer `lockupViewModel` with content type video/shorts; if playlist recommendations/playlist cards appear, handle separately. Follow continuation-only pages; track seen tokens; update visitorData; cap pages conservatively for list UI but allow explicit limit for Play All/Download All (current hard cap 5 pages in `paginate`). Unavailable-video reload optional `params: "wgYCCAA="` when title/metadata indicates playlist and entries incomplete. **[V] yt-dlp; [P]**
- Mixes: detect `list=RD...` / `MLCT...` / `RLTD...` in playlist id; yt-dlp treats known unviewable as inline; use watch page/`next` inline playlist flow (`playlistId`, `videoId`, `index`, `params`) or fallback yt-dlp. **[V]/[P]**

**Channel tabs** `POST /youtubei/v1/browse`:

- Resolve channel URL via `/channel/UC...` or `navigation/resolve_url` (use session/headers/cookies; parse both `browseEndpoint` and `watchEndpoint`; normalize handle/trailing slash; cache with TTL or negative/expiry; validate `UC`).
- Initial `browse` `browseId` + `params`:
  - Videos `EgZ2aWRlb3PyBgQKAjoA`
  - Shorts `EgZzaG9ydHPyBgUKA5oBAA==`
  - Streams `EgdzdHJlYW1z8gYECgJ6AA==`
  - Playlists `EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA` (from Grayjay/docs 03; verify against current response tabs if possible). **[V]/[S]**
  - Prefer discovering `tabRenderer.endpoint.browseEndpoint.params` from channel root response and fall back to constants when stale; yt-dlp/Grayjay do this. **[S]/[P]**
- Parse `tabRenderer.content`: `richGridRenderer`, `sectionListRenderer`, `itemSectionRenderer`, `gridRenderer`, `playlistVideoListRenderer`, `reelShelfRenderer`, `shelfRenderer`, `richItemRenderer`, `lockupViewModel`, `videoRenderer`, `gridVideoRenderer`, `playlistVideoRenderer`, `shortsLockupViewModel`, `reelItemRenderer`, `playlistRenderer`/playlist lockups. Support channel Playlists tab results (`PlaylistEntry` type or separate `ChannelTab::Playlists` classification) rather than dropping.
- Continue via `onResponseReceivedActions/Endpoints`/`continuationContents`; follow continuation-only; propagate visitorData; seen-set; page cap configurable.
- Live `live_now`: `browse` `UC4R8DWoMoI7CAwX8_LjQHig`, parse live filters as current; paginate up to limit with session builder.
- `channel_live`: Streams tab, `live_from_response`; currently only first page; either paginate until no continuation/limit or keep capped but document; preserve `view_count`, `is_live` badges.
- `channel_meta`: `browse` root `browseId`; parse `metadata.channelMetadataRenderer.title`, avatar `avatar.thumbnails`; prefer largest/uncropped `=s0` URL (yt-dlp `_get_uncropped(url) = url.split('=')[0] + '=s0'`, append as `avatar_uncropped`); fallback `header.pageHeaderRenderer`/`channelMetadataRenderer.vanityChannelUrl` for handle; return `(name, avatar)` and optionally channel id/handle; cache with TTL in caller.

### 4.5 `navigation/resolve_url`

- Request `POST /youtubei/v1/navigation/resolve_url` body `{"url": "<normalized url>"}` with session context/headers/cookies (currently missing). yt-dlp `_extract_tab_endpoint` uses `check_get_keys='endpoint'`; response `endpoint.browseEndpoint` or `endpoint.watchEndpoint`; for channel resolution parse first `browseEndpoint.browseId` starting `UC`, also `canonicalBaseUrl`.
- Cache: `browse_ids.json` currently permanent map keyed by URL; add TTL (e.g. 7 days) or re-resolve on failure/invalid ID; never cache failed lookups; cap entries; atomic write already used.

### 4.6 Continuations (shared)

- Return a `Continuation { token, click_tracking: Option<String> }`; support:
  - `continuationItemRenderer.continuationEndpoint.button.buttonRenderer.command` (and `continuationCommand` directly),
  - `continuationEndpoint.commandExecutorCommand.commands[]` (yt-dlp `_extract_continuation_ep_data`),
  - `continuationItemViewModel.continuationCommand.innertubeCommand` (with possible `clickTrackingParams`),
  - legacy `continuations[0].nextContinuationData` / `continuation.reloadContinuationData` (`continuation`, `clickTrackingParams`).
- Request body `{"continuation": token}` plus `{"clickTracking":{"clickTrackingParams": ctp}}` if present; context/headers/session.
- Track seen tokens in memory per pagination; stop on repeat; follow continuation-only pages (if response has continuation token but zero videos in current page, continue; only break after cap/no token/error); update session visitorData from `responseContext.visitorData` if non-empty; preserve dedupe by video id.
- Current `find_continuation` recursion is acceptable only with these additions; better scope search to known content paths/computed continuation first to avoid picking e.g. comment/shelf continuation from a browse response.

### 4.7 Other current/alternate endpoints

- **`/youtubei/v1/next`** [V source]:
  - Initial data fallback: `POST .../next?prettyPrint=false`, body `{"videoId": id, "contentCheckOk": true, "racyCheckOk": true, "context": <web context from ytcfg>}`; response `contents`/`currentVideoEndpoint`/`onResponseReceivedActions`. Useful if watch HTML absent or to avoid fetching full watch page. **[P]**
  - Inline playlist/mix: body `{"playlistId": ..., "videoId": last_id, "index": ..., "params": watchEndpoint.params or "OAE%3D", "context": ...}`; read `contents.twoColumnWatchNextResults.playlist.playlist.contents[].playlistPanelVideoRenderer`; continuation page logic from `_tab.py` yields entries after last_id; loop with `watchEndpoint` from last playlistPanelVideoRenderer. **[V]/[P]**
- **Player `params` / `pp`** [V source]: `player_params` body field (extractor arg/config) and `pp` query on initial watch webpage only when set; client registry `PLAYER_PARAMS` all None by default. No verified benefit yet; keep config hook for future client variants, don't invent values. **[V]/[?]**
- **Embed clients** [V source]: `web_embedded` requires fetching embed page `https://www.youtube.com/embed/<id>?html5=1` with embed UA/Referer, extracting ytcfg, setting `INNERTUBE_CONTEXT.thirdParty.embedUrl='https://www.reddit.com/'` (or valid non-YouTube origin) and `contentPlaybackContext.encryptedHostFlags` from `WEB_PLAYER_CONTEXT_CONFIG_ID_EMBEDDED_PLAYER.encryptedHostFlags`; context `WEB_EMBEDDED_PLAYER` version `2.20260708.00.00`, number 56, Safari UA. Docs 01/02 probes without embed config got `ERROR: This video is unavailable`. `TVHTML5_SIMPLY_EMBEDDED_PLAYER` (Grayjay only; clientName same, version 2.0, number 85, clientScreen EMBED, platform TV, thirdParty.embedUrl watch URL, CrKey UA) got HTTP 403 `PERMISSION_DENIED` with Vidi-style headers in probe. Use only as optional age/community-gated fallback with exact embed page fetch/config; verify before relying. **[V source]; [?] live acceptance.**
- **`TVHTML5_SIMPLY`** [V docs 01/02 probe + yt-dlp table]: version 1.0, number 75, default UA (probe Chrome 131), observed anonymous OK with 30 direct URLs on 2026-12-20; yt-dlp `FORCE_STS_SUFFIX='001'` and `REQUIRE_JS_PLAYER=True`; PO policy required GVS for HTTPS/DASH in table yet probe got URLs. Raw URLs contained `n=`; without JS solver may 403 or play depending; treat as optional higher-risk rotation candidate only after media verification/fallback. **[V]/[?]**
- **Hosts**: default `www.youtube.com`; `music.youtube.com` only for `web_music`/`music.youtube.com` URLs (client `WEB_REMIX`, version `1.20260707.12.00`, number 67, `SUPPORTS_AD_PLAYBACK_CONTEXT`), `m.youtube.com` for `mweb` config; `youtubei.googleapis.com`/`youtubei.youtube.com` not in local source **[?]**; don't send cookies to other hosts. `youtube-nocookie.com` embed: URL parsing accepted; yt-dlp regex recognizes host; API likely same `/youtubei/v1/player` with embed context/Referer `https://www.youtube-nocookie.com/` **[?]**.
- **`/youtubei/v1/visitor_id`** [not in local yt-dlp/yt_dlp_ejs]: likely endpoint for issued/refreshed visitor data, but exact request/response unknown; do not implement by guess. Current verified way to get/rotate visitorData is homepage ytcfg/`responseContext.visitorData`/`VISITOR_INFO1_LIVE` cookie. **[?]**
- **`/youtubei/v1/att/get`** [not in local yt-dlp/yt_dlp_ejs]: attestation/botguard endpoint; no local request shape; not needed for native tokenless profiles; do not call without verified contract. **[?]**
- **`/youtubei/v1/get_transcript`** [not in local yt-dlp]: transcript endpoint used by some clients; local yt-dlp gets captions from `playerResponse.captions.playerCaptionsTracklistRenderer.captionTracks[].baseUrl` (`https://www.youtube.com/api/timedtext?...`) and fetches/transforms them. Vidi has no subtitle/transcript feature; if added, use player response caption tracks (`baseUrl`, `languageCode`, `kind`, `name`, `vssId`, `isTranslatable`), request `fmt=vtt`/json3, apply fallback/UA/cookies; verify `get_transcript` separately. **[V]/[?]**
- **`youtubei/v1/live_chat/*`** exists in yt-dlp downloader for chat not Vidi; skip.

### 4.8 Region/language/error/rate-limit policy

- Add optional config keys (names proposed; keep existing config style):
  - `YOUTUBE_LANG: en` (default en; validate from yt-dlp supported language list or allow string; pass `hl`, PREF `hl`, Accept-Language, context `hl`).
  - `YOUTUBE_REGION: US` (default US; pass `gl`, PREF `gl`? yt-dlp doesn't put gl in PREF; use context `gl` and device/region metadata only as config).
  - Optional `DIRECT_CLIENTS` override for direct profile order (docs 01/09 already propose; keep `YTDLP_CLIENT` separate).
  - Optional `INNERTUBE_TIMEOUT_SECS`, `SESSION_TTL_SECS` if desired; defaults 10/15/20 style timeouts.
- Keep `hl`/`gl`/timezone/Accept-Language/PREF coherent across homepage, player, metadata, search. yt-dlp sets context `timeZone: "UTC"`, `utcOffsetMinutes: 0`; Vidi currently omits. **[V]/[P]**
- Error taxonomy shared by all endpoints: `Transport { retryable, status, retry_after }`, `Http { status, body_code, body_message, retry_after }`, `RateLimited { retry_after }`, `BotCheck`, `LoginRequired`, `AgeGate`, `Unplayable`, `NoFormats { reason }`, `ClientRejected`, `StaleSession`, `ConsentRedirect`, `Parse`. **[P]**
- Rate limiter/cooldown shared across session/player/metadata:
  - On HTTP 429 or `Retry-After` or rate-limit playability reason: set global cooldown until `now + max(retry_after, default e.g. 60s)` (cap e.g. 1 h for rate-limit reason per yt-dlp comment), skip direct player/metadata bursts; surface clear message/status; don't immediately fall into yt-dlp hammering (maybe allow user-initiated yt-dlp once).
  - On `BotCheck`: stop direct profile rotation after at most one alternate tokenless profile? Suggested: current rotation of three profiles is already overkill; policy options: try 1 primary profile + maybe 1 fallback on soft/format errors; on BotCheck do not refresh session, set short per-profile or global backoff (e.g. 30–120 s), return error/fallback to yt-dlp only if user configured/no cooldown; do not issue 3+3. **[P]**
  - Backoff: exponential with full jitter (e.g. base 250 ms, max 5 s for transient network; honor Retry-After; no flat 150 ms scripted sleeps). **[P]**
  - Per-profile health: remember last failure kind/time; deprioritize clients that returned BotCheck/403/POT/SABR for a cooldown (e.g. 60–300 s) so subsequent videos try healthy profiles first; reset on success. **[P]**
  - Per-video budget: direct `resolve_direct_stream` ≤ configurable profiles (default 2–3) per attempt; at most one session refresh only on StaleSession/Transient, with backoff; never refresh on BotCheck/Age/Login/Unplayable/RateLimited; metadata pagination per request bounded pages/time and shared cooldown; no unbounded `tokio::spawn` fan-out. **[P]**

---

## 5. Concrete Rust design matching `src/innertube.rs` [P]

This is a compile-oriented sketch (not applied). Keep public functions currently used by `youtube.rs`/`events/actions.rs` (`resolve_direct_stream`, `parse_direct_stream`, `search_videos`, `search_channels`, `live_now`, `channel_live`, `playlist_videos`, `resolve_browse_id`, `channel_tab_videos`, `channel_meta`, `classify_url`, thumbnail/time helpers) or add a `session` module inside `innertube.rs`/`innertube/session.rs`.

### 5.1 Types: session snapshot + cookie jar

```rust
use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
struct CookieEntry {
    name: String,
    value: String,
    domain: String,          // normalized lowercase, leading dot kept for subdomain cookies
    host_only: bool,
    path: String,
    secure: bool,
    expires_at: Option<u64>, // unix secs; None = session
}

#[derive(Clone, Debug, Default)]
struct CookieJar {
    // key: (domain, path, name); deterministic BTreeMap ordering.
    entries: BTreeMap<(String, String, String), CookieEntry>,
}

impl CookieJar {
    fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }

    fn set_from_header(&mut self, request_host: &str, header: &str, now: u64) {
        // Use a small quote-aware parser or the `cookie` crate:
        // let parsed = cookie::Cookie::parse(header.to_string())?;
        // name/value; Max-Age beats Expires; <0/expired or empty value => remove existing;
        // Domain must domain-match request_host (youtube.com / .youtube.com);
        // default path from request path; default host_only=true; Secure kept.
        // Never accept Domain for a different registrable domain.
    }

    fn header_for(&self, host: &str, path: &str, now: u64) -> String {
        let mut parts: Vec<String> = Vec::new();
        for e in self.entries.values() {
            if e.expires_at.is_some_and(|t| t <= now) { continue; }
            if e.secure && host != "youtube.com" && !host.ends_with(".youtube.com") { continue; }
            let host_ok = if e.host_only { host.eq_ignore_ascii_case(&e.domain) }
                else { let d = e.domain.trim_start_matches('.');
                       host.eq_ignore_ascii_case(d) || host.to_ascii_lowercase().ends_with(&format!(".{d}")) };
            if !host_ok || !path_matches(&e.path, path) { continue; }
            if e.name.is_empty() || e.value.is_empty() { continue; }
            parts.push(format!("{}={}", e.name, e.value));
            if parts.len() >= 32 || parts.iter().map(|p| p.len() + 2).sum::<usize>() > 3500 { break; }
        }
        parts.join("; ")
    }
}

fn path_matches(cookie_path: &str, req_path: &str) -> bool {
    if req_path == cookie_path { return true; }
    cookie_path.ends_with('/') && req_path.starts_with(cookie_path)
        || req_path.starts_with(cookie_path) && req_path.as_bytes().get(cookie_path.len()) == Some(&b'/')
}
```

Parsing notes: `cookie` crate (`cookie = "0.18"` plus its time handling) handles quoted values, `Max-Age`, `Expires` (via `cookie::time`), `Domain`, `Path`, `Secure`, `HttpOnly`, `SameSite`, `Partitioned` (ignore unknown attrs). If avoiding a new dependency, implement quote-aware split + RFC 6265 date parsing and test all `home_headers.txt` cases. Drop empty values and expired entries; deletion removes matching entry; dedupe by `(domain,path,name)`; never send cookies to non-youtube hosts; never log/serialize cookies.

```rust
#[derive(Clone)]
struct SessionSnapshot {
    generation: u64,
    fetched_at: Instant,
    api_key: String,
    visitor_data: String,
    sts: Option<u64>,
    web_client_name: String,        // "WEB"
    web_client_version: String,     // from INNERTUBE_CLIENT_VERSION
    web_context: serde_json::Value, // full INNERTUBE_CONTEXT (memory only; redact)
    logged_in: bool,
    data_sync_id: Option<String>,
    delegated_session_id: Option<String>,
    user_session_id: Option<String>,
    session_index: Option<i64>,
    player_js_url: Option<String>,
    rollout_token: Option<String>,
    hl: String,
    gl: String,
    cookies: CookieJar,
    client_health: BTreeMap<&'static str, ClientHealth>,
}

#[derive(Clone, Default)]
struct ClientHealth {
    last_failure: Option<Instant>,
    cooldown_until: Option<Instant>,
    consecutive_failures: u32,
}
```

Extraction helper:

```rust
fn parse_data_sync_id(v: &str) -> (Option<String>, Option<String>) {
    match v.split_once("||") {
        Some((a, b)) if !b.is_empty() => (Some(a.to_string()), Some(b.to_string())),
        Some((a, _)) => (None, (!a.is_empty()).then(|| a.to_string())),
        None => (None, Some(v.to_string())),
    }
}

fn extract_session_fields(cfg: &serde_json::Value, html: &str, now: u64) -> anyhow::Result<SessionFields> {
    let api_key = cfg.get("INNERTUBE_API_KEY").and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| find_json_string(html, "INNERTUBE_API_KEY"))
        .context("YouTube config did not expose INNERTUBE_API_KEY")?;
    let visitor_data = cfg.get("VISITOR_DATA").and_then(Value::as_str)
        .or_else(|| cfg.pointer("/INNERTUBE_CONTEXT/client/visitorData").and_then(Value::as_str))
        .or_else(|| find_json_string(html, "VISITOR_DATA"))
        .context("YouTube config did not expose VISITOR_DATA")?.to_string();
    let sts = cfg.get("STS").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .or_else(|| find_number_after(html, "\"STS\":")); // Option<u64> for native profiles
    let web_client_version = cfg.get("INNERTUBE_CLIENT_VERSION").and_then(Value::as_str)
        .or_else(|| cfg.pointer("/INNERTUBE_CONTEXT/client/clientVersion").and_then(Value::as_str))
        .unwrap_or(CLIENT_VERSION).to_string();
    let web_context = cfg.get("INNERTUBE_CONTEXT").cloned().unwrap_or_else(|| client_context(&web_client_version, "en", "US"));
    let data_sync_id = cfg.get("DATASYNC_ID").and_then(Value::as_str).map(str::to_string);
    let (delegated, user) = data_sync_id.as_deref().map(parse_data_sync_id).unwrap_or((None, None));
    let session_index = cfg.get("SESSION_INDEX").and_then(Value::as_i64);
    let logged_in = cfg.get("LOGGED_IN").and_then(Value::as_bool).unwrap_or(false);
    let player_js_url = cfg.get("PLAYER_JS_URL").and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| cfg.pointer("/WEB_PLAYER_CONTEXT_CONFIGS/WEB_PLAYER_CONTEXT_CONFIG_ID_KEVLAR_WATCH/jsUrl").and_then(Value::as_str).map(str::to_string));
    let rollout_token = cfg.pointer("/INNERTUBE_CONTEXT/client/rolloutToken").and_then(Value::as_str).map(str::to_string);
    // ... build SessionFields
}
```

`find_json_string` should be replaced or made escape-aware (scan for JSON string token, not `find('"')`), and `find_number_after` should tolerate whitespace and quoted key; current ytcfg merge handles normal pages. Also retain `extract_ytcfg` merge-all behavior and add regex fallback if no block found.

### 5.2 Profile registry and request builders

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StsPolicy { None, FromConfig, ForceSuffix001 }

#[derive(Clone, Copy)]
struct ClientProfile {
    key: &'static str,
    client_name: &'static str,
    client_version: &'static str,
    client_number: &'static str,
    user_agent: &'static str,
    device: DeviceFields,     // make/model/sdk/os...
    sts_policy: StsPolicy,
    require_js_player: bool,
    supports_cookies: bool,
    host: &'static str,       // "www.youtube.com"
}
```

Keep existing three profiles; optionally add `TVHTML5_SIMPLY`/TV profiles as guarded candidates (`require_js_player: true`, verify raw media) and never add `WEB_CREATOR` anonymously. Build context:

```rust
fn profile_context(profile: &ClientProfile, session: &SessionSnapshot, cfg: &RuntimeConfig) -> Value {
    let mut c = json!({
        "clientName": profile.client_name,
        "clientVersion": profile.client_version,
        "hl": cfg.lang,
        "timeZone": "UTC",
        "utcOffsetMinutes": 0,
        "gl": cfg.region,
        "visitorData": session.visitor_data,
    });
    profile.device.apply(&mut c); // deviceMake/deviceModel/osName/osVersion/androidSdkVersion/userAgent
    if profile.require_js_player && session.logged_in { /* preserved context config */ }
    c
}
```

Decide `gl`/`visitorData` native placement explicitly in a config/comment; for exact yt-dlp native baseline omit them from body and only use header `X-Goog-Visitor-Id`, but Vidi probes/Grayjay include them. Add a test asserting chosen golden body so drift is caught.

Header builder via `reqwest::header::HeaderMap`:

```rust
fn api_headers(profile: &ClientProfile, session: &SessionSnapshot, cfg: &RuntimeConfig, host: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(CONTENT_TYPE, "application/json".parse().unwrap());
    h.insert(ACCEPT, "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".parse().unwrap());
    h.insert(ACCEPT_LANGUAGE, format!("{lang},en;q=0.9", lang = cfg.lang).parse().unwrap());
    h.insert(USER_AGENT, profile.user_agent.parse().unwrap());
    h.insert("X-YouTube-Client-Name", profile.client_number.parse().unwrap());
    h.insert("X-YouTube-Client-Version", profile.client_version.parse().unwrap());
    h.insert("X-Goog-Visitor-Id", session.visitor_data.parse().unwrap());
    h.insert(ORIGIN, format!("https://{host}").parse().unwrap());
    // Optional X-Goog-Api-Format-Version: 2 per Grayjay; not yt-dlp. Do not add by default.
    if !session.logged_in {
        // never add Authorization/X-Goog-PageId/X-Goog-AuthUser/X-Origin
    }
    if let Some(cookie) = (!session.cookies.header_for(host, "/youtubei/v1/player", CookieJar::now()).is_empty())
        .then(|| session.cookies.header_for(host, "/youtubei/v1/player", CookieJar::now())) {
        h.insert(COOKIE, cookie.parse().unwrap());
    }
    h
}
```

Better: `post_api` computes path-specific cookie header per URL path (`/youtubei/v1/...`), not hardcoded `/youtubei/v1/player`.

Web context builder for metadata endpoints:

```rust
fn web_context(session: &SessionSnapshot, cfg: &RuntimeConfig) -> Value {
    // Prefer the homepage ytcfg INNERTUBE_CONTEXT (matches yt-dlp search behavior)
    // but enforce hl/timeZone/utcOffsetMinutes and ensure clientVersion is current.
    let mut ctx = session.web_context.clone();
    if let Some(client) = ctx.get_mut("client").and_then(Value::as_object_mut) {
        client.insert("clientName".into(), json!("WEB"));
        client.insert("clientVersion".into(), json!(session.web_client_version));
        client.insert("hl".into(), json!(cfg.lang));
        client.insert("gl".into(), json!(cfg.region));
        client.insert("timeZone".into(), json!("UTC"));
        client.insert("utcOffsetMinutes".into(), json!(0));
        if !client.contains_key("visitorData") {
            client.insert("visitorData".into(), json!(session.visitor_data));
        }
    }
    ctx
}
```

### 5.3 Unified HTTP client, redirects, response capture

```rust
fn session_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none()) // manual bounded loop in fetch_homepage
            .pool_max_idle_per_host(16)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(25))
            .referer(false) // do not leak signed/API URLs across redirects
            .build().expect("session http client")
    })
}
```

- Keep `http_client()` separate for previews/other non-session uses (or create `media/preview` client); keep `stream_proxy` client separate.
- `post_api_inner(reqwest::Client, &SessionSnapshot, RequestSpec) -> Result<ApiResponse, ApiError>`: builds URL with `prettyPrint=false` and optional `key`; body = context + endpoint body merged (context from `web_context` for WEB or `profile_context` for player); headers via builder; sends; captures status, `Retry-After`, all `Set-Cookie` headers into a `ResponseDelta`; reads bounded body (e.g. `content_length` check + `bytes_stream` cap 4–16 MiB; player responses can be ~100 KB–several MB with all formats; set e.g. 8 MiB); parses JSON; extracts `alerts` error; returns typed errors.
- `ResponseDelta { cookies: Vec<String>, visitor_data: Option<String>, rollout_token: Option<String>, datasync_id: Option<String> }`; `SessionStore::apply_delta(generation, delta)` merges only if current generation matches.
- `fetch_homepage` manual redirects as §4.1 with hop cookie capture and consent continue handling; use `session_http_client` (redirect none) rather than default-follow client.

### 5.4 Session store with single-flight, failure cooldown, and rate limiter

```rust
struct SessionStore {
    cached: tokio::sync::Mutex<Option<std::sync::Arc<SessionSnapshot>>>,
    refresh_gate: tokio::sync::Mutex<()>, // serializes fetches; held only by fetcher
    generation: std::sync::atomic::AtomicU64,
    cooldown_until: std::sync::Mutex<Option<Instant>>,
    refresh_after: std::sync::Mutex<Option<Instant>>, // failure backoff
}

impl SessionStore {
    async fn snapshot(&self, force_refresh: bool) -> Result<std::sync::Arc<SessionSnapshot>> {
        let now = Instant::now();
        if !force_refresh {
            if let Some(s) = self.cached.lock().await.clone() {
                if s.fetched_at.elapsed() < SESSION_TTL && !self.cooling_down(now) {
                    return Ok(s);
                }
            }
        }
        let _gate = self.refresh_gate.lock().await;
        // double-check after acquiring gate so concurrent callers single-flight
        if let Some(s) = self.cached.lock().await.clone() {
            if !force_refresh && s.fetched_at.elapsed() < SESSION_TTL {
                return Ok(s);
            }
        }
        if let Some(until) = *self.cooldown_until.lock().unwrap() {
            if now < until { anyhow::bail!("YouTube cooldown active until {:?}", until); }
        }
        if let Some(until) = *self.refresh_after.lock().unwrap() {
            if now < until { anyhow::bail!("YouTube session refresh backoff active"); }
        }
        match fetch_player_session().await {
            Ok(fields) => {
                let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                let snap = Arc::new(fields.into_snapshot(gen, Duration::ZERO));
                *self.cached.lock().await = Some(snap.clone());
                *self.refresh_after.lock().unwrap() = None;
                Ok(snap)
            }
            Err(e) => {
                *self.refresh_after.lock().unwrap() = Some(Instant::now() + Duration::from_secs(5));
                Err(e)
            }
        }
    }
    async fn apply_delta(&self, generation: u64, delta: ResponseDelta) { /* clone-modify-swap under cached lock if generation matches; merge Set-Cookie into jar, adopt non-empty visitorData/rolloutToken coherently */ }
}
```

- Keep `SESSION_TTL` 15–30 min (docs 02) with ±jitter on `fetched_at` comparison; add failure backoff (5 s exponential up to e.g. 60 s) and global rate-limit cooldown (honor `Retry-After`, default 60 s; cap 1 h for rate-limit reason).
- Lock scope: `refresh_gate` held across fetch prevents stampede; `cached` lock only short clone/swap, so readers don't block while network fetch runs (they see old snapshot only if not expired; after expiry they wait on refresh gate — acceptable or let old snapshot serve grace period `stale_grace` 60–120 s if fetch fails). Choose explicit stale-grace policy.
- `apply_delta` must avoid mixing visitorData from one snapshot with cookies from another: update both in one clone under cached lock and check generation.

### 5.5 Endpoint functions sketch

```rust
struct RequestSpec {
    endpoint: &'static str,
    query_key: Option<String>, // api_key only if configured; default None matches yt-dlp
    body: Value,               // endpoint-specific fields only
    client: ApiClient,         // Web | Profile(&'static ClientProfile)
    default_client: &'static str,
}

async fn post_api(session: &Arc<SessionSnapshot>, cfg: &RuntimeConfig, spec: RequestSpec)
    -> Result<(Value, ResponseDelta), ApiError>
{
    let host = spec.client.host();
    let mut body = spec.body;
    let ctx = match spec.client {
        ApiClient::Web => web_context(session, cfg),
        ApiClient::Profile(p) => json!({ "client": profile_context(p, session, cfg) }), // + user if chosen
    };
    body["context"] = ctx;
    let url = if let Some(key) = spec.query_key {
        format!("https://{host}/youtubei/v1/{}?prettyPrint=false&key={key}", spec.endpoint)
    } else {
        format!("https://{host}/youtubei/v1/{}?prettyPrint=false", spec.endpoint)
    };
    let headers = match spec.client {
        ApiClient::Web => web_api_headers(session, cfg, host),
        ApiClient::Profile(p) => api_headers(p, session, cfg, host),
    };
    // send, capture Set-Cookie/Retry-After, bounded read, parse JSON, alerts, classify
}
```

Player function updates:

```rust
async fn fetch_player_data(
    session: &Arc<SessionSnapshot>,
    cfg: &RuntimeConfig,
    video_id: &str,
    profile: &ClientProfile,
) -> Result<(Value, ResponseDelta), ResolveError> {
    let mut content_playback = json!({ "html5Preference": "HTML5_PREF_WANTS" });
    if profile.require_js_player {
        if let Some(sts) = session.sts { content_playback["signatureTimestamp"] = json!(sts); }
        // For TV suffix variants, STS should come from matching player JS/config, not WEB homepage.
    }
    // native profiles: omit signatureTimestamp/referer/cpn for yt-dlp exactness
    let mut body = json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "playbackContext": { "contentPlaybackContext": content_playback },
    });
    let ctx = json!({
        "client": profile_context(profile, session, cfg),
        "user": { "lockedSafetyMode": false }, // optional; test/remove if matching yt-dlp strictly
    });
    body["context"] = ctx;
    // post_api with profile headers, capture delta, map errors -> ResolveErrorKind
}
```

Metadata functions should call `post_api` with `ApiClient::Web` and `web_context`, e.g.:

```rust
pub async fn search_videos(query: &str, sp: &str, limit: usize) -> Result<Vec<Video>> {
    let session = crate::innertube::session_store().snapshot(false).await?;
    let mut body = json!({ "query": query });
    let params = decode_sp(sp);
    if !params.is_empty() { body["params"] = json!(params); }
    let (resp, delta) = post_api(&session, &runtime_config(), RequestSpec {
        endpoint: "search", query_key: None, body, client: ApiClient::Web, default_client: "web",
    }).await?;
    session_store().apply_delta(session.generation, delta).await;
    paginate_with(&session, "search", resp, limit, ...).await
}
```

Continuation helper:

```rust
#[derive(Clone)]
struct Continuation { token: String, click_tracking: Option<String> }

fn find_continuation(v: &Value) -> Option<Continuation> {
    // 1) known paths: contents/items/rows..., continuationItemRenderer continuationEndpoint
    //    button.buttonRenderer.command OR commandExecutorCommand.commands[],
    //    continuationItemViewModel.continuationCommand.innertubeCommand,
    //    legacy continuations[].nextContinuationData / continuation.reloadContinuationData.
    // 2) extract token + clickTrackingParams from same command.
    // 3) recursive fallback only after known-path search, returning first valid Continuation.
}

async fn next_page(session, endpoint, cont: Continuation, cfg) -> Result<(Value, ResponseDelta)> {
    let mut body = json!({ "continuation": cont.token });
    if let Some(ctp) = cont.click_tracking {
        body["clickTracking"] = json!({ "clickTrackingParams": ctp });
    }
    post_api(session, cfg, RequestSpec { endpoint, body, client: ApiClient::Web, .. }).await
}
```

### 5.6 Config additions sketch (`src/config.rs`) [P]

Add optional keys with defaults matching current behavior:

```rust
pub struct YoutubeConfig {
    // existing fields...
    pub youtube_lang: String,      // "YOUTUBE_LANG", default "en"
    pub youtube_region: String,    // "YOUTUBE_REGION", default "US"
    pub direct_clients: String,    // "DIRECT_CLIENTS", default "" => built-in [VISIONOS, ANDROID_VR, IOS_PRODUCER]
    pub session_ttl_secs: u64,     // "SESSION_TTL", default 900 (15 min)
    pub request_timeout_secs: u64, // optional; default current connect/read/total values
}
```

Parse in `load_youtube_config`, document in `write_default_youtube_config` comments; keep `YTDLP_CLIENT` unchanged for yt-dlp. Validate `direct_clients` against registry; reject unknown with warning/fallback. Do not store cookies/session on disk.

### 5.7 Offline fixture tests (no YouTube traffic) [P]

Use existing unit-test style in `src/innertube.rs` (or a Rust test module reading `include_str!`/`tests/fixtures` files). Fixtures created under `/tmp/opencode/it-session/` can be copied into a future repo test fixture directory; synthetic values only.

1. **ytcfg extraction**:
   - `extract_ytcfg` merges multiple blocks, ignores non-object `ytcfg.set("initialInnerWidth", ...)`, handles braces/quotes in strings, not confused by `var other = {...}`; test fixture `home.html`.
   - Assert fields: API key, visitorData, STS, WEB client version/name, `INNERTUBE_CONTEXT.client` fields, LOGGED_IN false, dataSyncId parse (`delegated_fixture`, `user_fixture`), session index, PLAYER_JS_URL, rolloutToken, experiment flag extraction.
   - Test malformed/missing API key/visitor/STS returns typed `SessionParse`, not panic; test fallback to `INNERTUBE_CONTEXT.client.visitorData`; test `find_json_string` escape handling.
2. **Cookie jar**:
   - Parse `home_headers.txt`: drops empty `__Secure-YEC`; drops `DELETED_COOKIE` Max-Age=0; keeps `QUOTED` value `a;b`; keeps `GPS` only before expiry and drops after expiry; respects `Domain=youtube.com`/`.youtube.com` and rejects unrelated domain; `Path=/foo` only matches `/foo/...`; deterministic header order; cap count/bytes.
   - Deletion header with non-empty value and `Max-Age=0`/past Expires removes prior entry; test `Secure` only sent over https/host match; test `header_for("www.youtube.com", "/youtubei/v1/search")` includes seeded PREF/SOCS after merge.
   - `PREF` merge preserves existing `f6`, `tz` overwritten to UTC, hl configured; `SOCS=CAI` insertion rules match yt-dlp (missing or starts CAA; leaves other values).
3. **Redirect/consent**:
   - Mock `tokio::net::TcpListener` server on `127.0.0.1`: 302 from `/` to `/consent` with `Set-Cookie` on hop; final 200 with ytcfg. Assert both hop cookies merged and final HTML parsed; test redirect to non-https/non-youtube host rejected; test `consent.youtube.com/m?continue=<encoded>` extraction (local pure function) and loop limit; test no Authorization/cookie leak to foreign host.
4. **Request builders**:
   - Golden header/body tests for `VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER` and WEB metadata: exact header set, cookie jar included, no auth headers when anonymous, context `hl/timeZone/utcOffsetMinutes`, no `signatureTimestamp`/`referer`/`cpn` on native profiles if adopting exact yt-dlp shape (assert explicit choice), `prettyPrint=false`, optional key behavior.
   - Redaction test: `format!("{:?}", session)`/error messages never contain API key/visitor/cookie values; use custom Debug that prints `<redacted>` or don't derive Debug over secrets.
5. **Player response parsing**:
   - `player_ok.json`: parse adaptive video/audio, muxed fallback, audio track ranking (drc/vb/descriptive), direct URLs, `videoDetails.videoId` mismatch, SABR-only detection (remove `url` fields/add `serverAbrStreamingUrl`), DRM skip, manifest fallback, live detection.
   - `player_botcheck.json`: classify `BotCheck` (curly apostrophe), assert no session refresh/retry amplification in `resolve_direct_stream` unit policy test (mock fetch layer or pure decision function).
   - `player_alert_error.json`: classify alert error / transient retry candidate; `errorScreen` subreason/captcha/rate-limit wording tests; `CONTENT_CHECK_REQUIRED`, `LIVE_STREAM_OFFLINE`, `UNPLAYABLE`, `AGE_*` mapping.
6. **Continuation fixtures**:
   - `browse_playlist_initial.json`: token `TOKEN_PAGE_2`, `clickTrackingParams` `CTP_FIXTURE` extracted.
   - `browse_continuation.json`: continuation in `commandExecutorCommand.commands[]` token `TOKEN_PAGE_3` + clickTracking `CTP_PAGE_3`; legacy `nextContinuationData`/`reloadContinuationData`; nested `continuationItemViewModel` test (current `continuation_token_found` test); continuation-only response followed; seen token loop stops; visitorData updated from response context.
7. **Endpoint parser fixtures**:
   - Search channel page parser (avatar, channel id), playlist lockup title/entries, channel tab videos/shorts/streams/playlists, `navigation/resolve_url` browse/watch mapping, channel metadata avatar uncropped `=s0`, mix detection classification.
8. **Mock HTTP policy tests**:
   - 429 with `Retry-After: 120` sets cooldown, stops burst; 403/401 triggers exactly one session refresh; 500 retries bounded with backoff; BotCheck does not refresh; concurrent `snapshot(false)` calls perform one homepage fetch; `apply_delta` generation check prevents stale overwrite.

The offline Python check already validates the synthetic fixture shapes:

```text
$ python3 /tmp/opencode/it-session/offline_check.py
fixtures ok: ytcfg keys=16 jar=GPS,QUOTED,VISITOR_INFO1_LIVE,VISITOR_PRIVACY_METADATA,YSC,__Secure-ROLLOUT_TOKEN,__Secure-YNID
```

---

## 6. Alternate endpoint/strategy assessment

| Strategy | Local evidence | Recommendation / caveats |
|---|---|---|
| Bootstrap from watch page `GET /watch?v=<id>&bpctr=9999999999&has_verified=1` | yt-dlp `_download_initial_webpage` [V] | Could replace/augment homepage fetch: gets ytcfg + ytInitialData + ytInitialPlayerResponse in one request. But payload larger (~?); homepage gives generic reusable session without video id. Keep homepage as default, allow watch-page fallback if homepage lacks API key/visitor or consent-blocked. |
| `/youtubei/v1/next` initial data | yt-dlp `_download_initial_data` body `{videoId, contentCheckOk:true, racyCheckOk:true}` [V] | Useful for watch metadata/description/comments if Vidi adds details; not needed for basic Watch direct stream. Requires web context/session headers. |
| `/youtubei/v1/next` inline playlist/mix | yt-dlp `_extract_inline_playlist` body `{playlistId, videoId, index, params}` [V] | Required for mixes (`RD...`) and watch playlists where `browse VL` doesn't work; implement as fallback for playlist URL containing `list=RD` or known unviewable IDs. |
| `/player` `params` / `pp` | yt-dlp `player_params`/`PLAYER_PARAMS` hooks exist but all clients None [V] | No known values; expose config hook only; don't guess values. `pp` belongs on watch webpage query when configured. |
| `TVHTML5_SIMPLY` | yt-dlp client table + docs 01 probe OK 30 direct URLs on 2026-12-20 [V] | Candidate optional rotation after native three only if raw `n=` media verified; yt-dlp requires JS player + forced STS suffix `001`; without JS solver may get 403 or raw URL may work experiment-dependently. Implement behind config/health cooldown. |
| `TVHTML5` / `TV_SAMSUNG` / `tv_downgraded` | yt-dlp table; probes mostly bot-check/SABR; DRM caveat [V]/[?] | Not a primary; TV may return SABR-only or DRM experiment; adding without JS solver/POT risky. |
| `WEB` / `WEB_SAFARI` / `MWEB` / `IOS` (player) | yt-dlp policy table; probes SABR/POT-gated; docs 01/02 [V] | Diagnostics or metadata bootstrap only; not direct-play candidates on tokenless path unless PO/JS solver added. |
| `WEB_EMBEDDED_PLAYER` / `youtube-nocookie` | yt-dlp embed page config + `_fix_embedded_ytcfg`; probe failed without embed config [V]/[?] | Potential age/community fallback: fetch `/embed/<id>?html5=1` with embed UA/Referer, extract `WEB_PLAYER_CONTEXT_CONFIGS.EMBEDDED_PLAYER.encryptedHostFlags`, set `thirdParty.embedUrl`; requires JS player in yt-dlp; verify live. `youtube-nocookie.com/embed/<id>` likely same embed context with matching Origin/Referer [?]. |
| `TVHTML5_SIMPLY_EMBEDDED_PLAYER` | Grayjay-only; probe HTTP 403 PERMISSION_DENIED with Vidi-like headers [S]/[V] | Only with exact Grayjay context/headers (UA CrKey, API format 2, clientScreen EMBED, platform TV, embedUrl watch URL, STS) and after live validation; do not add blindly. |
| `music.youtube.com` (`WEB_REMIX`) | yt-dlp `INNERTUBE_HOST` + version `1.20260707.12.00` / number 67 [V] | Only for `music.youtube.com` inputs if supported; music surfaces may differ; not needed for normal watch. |
| `m.youtube.com` config | yt-dlp `_download_ytcfg('mweb')` [V] | Only if implementing MWEB; same host `www.youtube.com` API used for `mweb`? yt-dlp `INNERTUBE_HOST` default www for mweb; config from m.youtube.com. |
| `youtubei.googleapis.com` / alternate API hosts | Not in local yt-dlp; `innertube_host` extractor arg can override [V] | Unverified for YouTube; don't use by default. |
| `youtubei/v1/visitor_id` | Not in local yt-dlp/yt_dlp_ejs [V absence] | [?] Do not implement by guess; rely on homepage/response visitorData and `VISITOR_INFO1_LIVE`. |
| `youtubei/v1/att/get` | Not in local yt-dlp/yt_dlp_ejs [V absence] | [?] Attestation/botguard API; no local contract; do not call. |
| `youtubei/v1/get_transcript` | Not in local yt-dlp; captions from player response baseUrl [V] | Use player `captions` tracks for subtitles; if `get_transcript` needed later, verify request contract first. |
| `youtubei/v1/live_chat/*` | Present only in yt-dlp downloader for chat [V] | Out of scope for Vidi (Twitch-only chat currently). |

---

## 7. Request budgets, caching, cooldowns, and success criteria

### 7.1 Proposed budgets [P]

| Operation | Budget |
|---|---|
| Session snapshot | 1 process-wide snapshot shared by player + metadata + search + browse; TTL 15–30 min ± jitter; single-flight; failure backoff 5 s → 60 s; refresh only on expiry/StaleSession/Transient after profiles or explicit invalidation; never refresh on BotCheck/Age/Login/Unplayable/RateLimited |
| Direct resolve | ≤2 profiles in normal mode (primary + one fallback) or 3 configured profiles only on `NoFormats`/`ClientRejected`; stop immediately on `BotCheck`/`RateLimited`/`AgeGate` except optional one alternate profile for BotCheck if policy chooses; max 1 session refresh; no request burst under 200 ms: jittered backoff 250 ms → 1 s → 3 s for transient only; total player requests per user watch ≤3 (excluding explicit retry) |
| Rate limiting | Shared cooldown across session/player/metadata; honor `Retry-After`; default 60 s on 429/captcha/rate-limit-reason, cap 1 h; metadata pagination pauses/returns clear error during cooldown; don't auto-launch yt-dlp fallback inside cooldown unless user explicitly retries |
| Metadata paging | `paginate` max pages configurable (default 5 for lists, explicit Play All/Download All allowed higher with page cap e.g. 50); loop guard token seen-set; per-page timeout; total request cap/budget; stop on repeated token/empty continuation |
| Partial batch | Subscription feed concurrency semaphore (keep 8 or lower), avatar 3; on shared cooldown, skip remaining requests and surface status rather than hammer; jitter between parallel workers |
| yt-dlp fallback | Preserve existing fallback behavior but avoid double-amplification: if direct ended in BotCheck/RateLimited cooldown, surface direct error and/or prompt/yt-dlp once, not repeated attempts; respect `PERMANENT_FAILURES` |

### 7.2 Session/caching invariants [P]

- Snapshot is immutable after creation; rotation via `apply_delta` creates a new generation (clone-modify-swap) so a request never mixes old visitorData with new cookies.
- Never send cookies/auth to non-YouTube hosts; store only anonymous cookies in memory; never log/print API key, visitorData, cookies, signed media URLs, or `remoteHost` from ytcfg context.
- `Set-Cookie` merged on every response and redirect hop; response `visitorData`/`rolloutToken` non-empty updates snapshot; empty/absent does not clear existing.
- `SESSION_CACHE` single-flight with lock ordering avoiding deadlock; no holding cached lock across `.await` except while waiting on refresh gate; cancellation does not leave cache inconsistent (fetch in leader; if leader cancelled, next caller refetches).
- `browse_ids.json` cache capped/TTL and not trusted forever; channel name/avatar caches already persistent; consider TTL there too.

### 7.3 Acceptance checklist [P]

- [ ] Every InnerTube request (player/metadata/browse/search/continuation/resolve) goes through one builder using the same session snapshot, jar, headers, and context.
- [ ] Homepage fetch handles PREF/SOCS, redirect hop cookies, consent continue URL, non-YouTube host rejection, body cap, manual bounded redirects.
- [ ] Cookie jar passes fixture tests for empty/expired/deletion/quoted/domain/path/queries; no __Secure-YEC/session deletion leaks.
- [ ] Player request golden tests match chosen exact profile shapes; BotCheck/RateLimited do not trigger session refresh or 6-request loops; Retry-After honored.
- [ ] Response Set-Cookie/visitorData/rolloutToken merged atomically; generation guard tested.
- [ ] Continuation supports token+clickTracking, legacy next/reload, continuation-only pages, seen-set loop guard, visitorData update; playlist/channel/search paging tested.
- [ ] Channel playlists/meta avatar/playlist title/mix handling flagged or implemented; `classify_url` covers `/playlists`, `/search?q=`.
- [ ] Offline fixtures/tests compiled/run without network; no secrets in docs/logs/fixtures.

---

## 8. Open questions / needs controlled verification [ ? ]

1. Whether Vidi's extra native body fields (`signatureTimestamp`, `referer`, `cpn`, `gl`, `visitorData`) materially affect bot-check rates vs exact yt-dlp native shape; test with a small controlled A/B against the same visitor/session and one video, sequentially spaced (not a burst), and monitor status. Do not run broad live probing from this doc task.
2. Whether `TVHTML5_SIMPLY` raw direct URLs containing `n=` play without JS `n` transformation in Vidi's current media path (range check then short playback) and whether adding optional EJS/JS solver is worth it; yt-dlp marks it JS-required and PO-policy required for HTTPS/DASH.
3. Whether sending `X-Goog-Api-Format-Version: 2` or Grayjay-style header subsets for native profiles changes bot-check/format outcomes; local yt-dlp does not send it; Grayjay does for some helpers (docs 01).
4. Exact behavior/contract of `youtubei/v1/visitor_id`, `att/get`, and `get_transcript` under current YouTube (absent from local yt-dlp/yt_dlp_ejs); only add after local verifiable request/response fixtures.
5. Whether consent wall currently appears for this IP/locale; mechanism is known from yt-dlp, but current live regional behavior was not probed here.
6. Whether native `gl`/`hl`/timezone/visitorData placement changes availability of region-restricted/made-for-kids/age-gated content; test with a controlled matrix after core session builder lands.
7. Whether reqwest rustls/HTTP2 TLS fingerprint differs enough from yt-dlp/Python/browser to affect bot checks; compare with a local TLS capture if issues persist (do not bake machine-local workarounds into shared defaults; see memory note on public projects).

---

## 9. Artifacts and references

- Current Vidi sources read (no edits): `src/innertube.rs` (full), `src/youtube.rs`, `src/config.rs`, `src/events/actions.rs`, `src/stream_proxy.rs`, `src/player.rs` (client constants), `Cargo.toml`.
- yt-dlp 2026.12.12 files read: `extractor/youtube/_base.py`, `_video.py`, `_tab.py`, `_search.py`, `_redirect.py`, `networking/_helper.py`, `networking/_requests.py`, `networking/common.py`, `cookies.py`, `utils/networking.py`, `YoutubeDL.py`, `extractor/common.py`, `extractor/youtube/jsc/_builtin/ejs.py`, `extractor/youtube/jsc/_director.py`, `utils/_jsruntime.py`; `/usr/lib/python3.14/site-packages/yt_dlp_ejs`.
- Saved local probe fixtures inspected (not re-fetched): `/tmp/opencode/auth/home.html`, `/tmp/opencode/auth/home.headers`, `/tmp/opencode/auth/player-*.json`, `/tmp/opencode/clients/player-TVHTML5_SIMPLY-YE7VzlLtp-4.json`, `/tmp/opencode/clients/summary-YE7VzlLtp-4.json`.
- New offline artifacts under `/tmp/opencode/it-session/`:
  - `home.html`, `home_headers.txt` — synthetic ytcfg/cookie fixture (no real secrets).
  - `player_ok.json`, `player_botcheck.json`, `player_alert_error.json` — synthetic player response fixtures.
  - `browse_playlist_initial.json`, `browse_continuation.json` — synthetic continuation fixtures.
  - `offline_check.py` — offline Python assertions validating the above; run with `python3 /tmp/opencode/it-session/offline_check.py`.
- Cross-references: docs 01 (`clients-and-player.md`), 02 (`botcheck-and-auth.md`), 03 (`feature-parity.md`), 06 (`url-refresh-and-long-playback.md`), 09 (`remaining-parity-edge-cases.md`), 13 (`network-session-cdn-resilience.md`); this doc supersedes their stale session/header details where noted.
