# 15 — InnerTube client matrix, request parity, and bot-check resilience for Vidi's pure-Rust direct resolver

Date: 2026-12-20 UTC  
Branch/worktree: `experiment/direct-playback` (`HEAD e937a4b` plus current uncommitted `src/` changes)  
Scope: **research + documentation only**. No source code, git state, commits, config, or user data were modified.  
Legend: **[V]** verified from current Vidi source, installed `yt-dlp 2026.12.12` / `yt-dlp_ejs 0.9.0` source, local Grayjay plugin source, saved probe fixtures, or the one explicitly noted live probe; **[P]** proposal / design; **[?]** unverified behavior, server-side weighting, or future-dependent assumption.

Local references used:

- Current Vidi: `src/innertube.rs`, `src/stream_proxy.rs`, `src/player.rs`, `src/events/actions.rs`, `src/config.rs`, `src/youtube.rs`, `Cargo.toml`.
- Installed yt-dlp: `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py`, `_video.py`, `jsc/`, `pot/`; version `2026.12.12`; `yt_dlp_ejs 0.9.0`; system `deno 2.9.9`; **no `yt_dlp_plugins` directory** (no PO-token provider plugin).
- Grayjay YouTube plugin clone: `/tmp/opencode/grayjay-youtube/YoutubeScript.js` and `YoutubeConfig.json` (config version 383, commit `a135f66`).
- Saved local fixtures from the 2026-12-20 research runs: `/tmp/opencode/clients/`, `/tmp/opencode/auth/`, `/tmp/opencode/formats/`, `/tmp/opencode/parity/`, `/tmp/opencode/proxy/`.
- Temp artifacts for this pass: `/tmp/opencode/it-clients/` (`client_matrix.json`, `home-summary.json`, `tv_samsung_n_raw.headers`). No API keys, cookies, visitorData, PO tokens, or signed media URLs are reproduced here.

**One controlled live probe was made in this pass and is the only live network request** (see §4.3): a single HTTP Range `bytes=0-1` GET to one saved, unexpired TV_SAMSUNG media URL from the 13:12 UTC fixture. No YouTube homepage/API requests were made for this document. The probe returned **HTTP 403 Forbidden** (gvs 1.0, empty body). No other live probes were made. All other claims come from local source/fixtures.

---

## 0. Executive summary: diagnosis and bottom line

### 0.1 What is verified

1. **Vidi's direct player profiles are exactly three today** **[V]** (`src/innertube.rs:33-135`):
   - `VISIONOS` `1.02`, client number `101`, Safari Mac UA
   - `ANDROID_VR` `1.65.10`, client number `28`, Oculus app UA
   - `IOS_PRODUCER` `0.147.945`, client number `92`, iOS Producer app UA

   They match yt-dlp 2026.12.12's context values for `visionos`, `android_vr`, and `ios_producer`.

2. **`LOGIN_REQUIRED` / “Sign in to confirm you’re not a bot” is per-request-fingerprint, not a global IP ban.** **[V]** Saved fixtures show the same IP and same session getting `OK` and bot-check for different clients/videos; fresh session flipped `IOS_PRODUCER` from bot-check to `OK` on one video; `TVHTML5_SIMPLY`, `TV_SAMSUNG`, `TVHTML5`, `ANDROID`, `WEB`, `WEB_SAFARI`, `MWEB`, `VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER`, `IOS` have each been observed `OK` and/or bot-checked across saved runs. See §4.1.

3. **yt-dlp with deno does not use deno to “defeat” the bot check, and has no PO-token provider installed.** **[V]** The system JS runtime (deno + `yt_dlp_ejs`) only solves `n` / signature (`s`) challenges for formats/manifests and extracts `signatureTimestamp` from player JS. No BotGuard/WAA, WebPO, DroidGuard, or iOSGuard token is minted. (`grep` over `yt_dlp` and `yt_dlp_ejs` finds no `jnn-pa`, `GenerateIT`, BotGuard, or `Waa`, and `yt_dlp_plugins` is absent.)

4. **What deno *does* change is yt-dlp's default client choice.** **[V]** `_get_requested_clients()` in `_video.py:3070-3078`:
   - JS runtime available (deno): `_DEFAULT_CLIENTS = ('tv_samsung', 'visionos')`
   - no JS runtime: `_DEFAULT_JSLESS_CLIENTS = ('visionos',)`
   - authenticated: `('tv_downgraded', 'web')`; premium: `('tv_downgraded', 'web')`

   yt-dlp processes requested clients in order (`tv_samsung` first, then `visionos`). With deno it can use `TV_SAMSUNG` direct formats by fetching player JS and solving every URL's `n` parameter. Without deno it falls back to `visionos` alone — the same no-JS client Vidi relies on. Docs 02 already recorded that `yt-dlp --extractor-args 'youtube:player_client=visionos'` failed with the same bot-check on `jNQXAC9IVRw` while default yt-dlp succeeded on other cases.

5. **`TV_SAMSUNG`'s direct URLs cannot be used by Vidi's no-JS proxy as-is.** **[V]** In the saved `aqz-KE-bpKQ` fixture all 42 TV_SAMSUNG URLs had `n=` (no `pot`), and the one controlled Range probe against an unexpired TV_SAMSUNG itag 18 URL returned **HTTP 403 Forbidden** from `gvs 1.0`. Thus TV_SAMSUNG is *not* a drop-in fourth no-JS profile unless Vidi gains an `n`/sig solver (JS runtime or equivalent), which the hard constraint excludes.

6. **`TVHTML5_SIMPLY`/`MWEB` are not a clean pure-Rust escape either.** **[V]** Earlier saved probe: `TVHTML5_SIMPLY` returned 30 direct URLs all with `n=`, `MWEB` returned only one muxed itag 18 direct URL with SABR-only adaptive; another run got SABR-only for `MWEB`. `TVHTML5_SIMPLY`'s yt-dlp policy also requires GVS PO tokens for HTTPS/DASH. Treating it as a pure-Rust direct profile would face the same raw-`n` 403 problem and policy risk.

7. **Vidi's direct request shape differs materially from yt-dlp's player request, and Grayjay's native helpers differ from both.** **[V]** Differences are catalogued in §3. The most likely bot-check-relevant classes are:
   - yt-dlp sends **no `cpn`**, **no `referer`**, **no `signatureTimestamp`** for no-JS clients, **no `visitorData` in the body** for native defaults, **no context `user` object** for native defaults, **no API key**, and **no `id` query parameter**; Vidi sends all of those (or most of them).
   - yt-dlp sends **PREF=hl=en&tz=UTC** and **SOCS=CAI** cookies plus a watch-page-derived cookie jar; Vidi sends only filtered homepage `Set-Cookie` pairs (no PREF, no SOCS on `/player`).
   - yt-dlp downloads the **video watch page** (`/watch?v=...&bpctr=9999999999&has_verified=1`) and a `/next` initial-data response before `/player`, carries forward server cookie rotation, and fetches player JS for `REQUIRE_JS_PLAYER` clients. Vidi fetches only `/`, caches one snapshot for 300 s, never merges `Set-Cookie`/`responseContext.visitorData` from `/player`, and never warms the watch page.
   - Vidi puts homepage **web cookies** on native profiles that yt-dlp/youtube policies mark `SUPPORTS_COOKIES=false`; although yt-dlp's anonymous cookie jar also carries site cookies, the specific issue is fingerprint coherence: Vidi mixes a homepage web session with app-profile bodies/headers and omits yt-dlp's baseline PREF/SOCS.

8. **Even the strongest pure-Rust strategy is a mitigation, not an unconditional bypass.** **[V]/[P]** The server-side risk function is opaque; `sps_enable_antiscraping_rules=true`, `enable_antiscraping_web_player_expired=true`, `html5_generate_content_po_token=true`, and `html5_generate_session_po_token=true` are present in the saved homepage experiment flags **[V]**. With no cookies, no JS runtime, no PO-token provider, no Piped/Invidious, a pure-Rust Vidi can:
   - maximize its chance of passing by matching a proven client request shape and maintaining coherent session state,
   - rotate a small set of genuinely no-`n` client fingerprints with sane error/cooldown budgeting,
   - detect n/signature/SABR/DRM responses before trying to play them,
   - retain yt-dlp as the final fallback (which succeeds today largely because of `TV_SAMSUNG` + deno, not because of a secret bypass).

### 0.2 Why “suddenly” all three Vidi profiles bot-check while yt-dlp defaults + deno succeed

Two non-exclusive hypotheses fit all evidence:

- **H1 (high confidence, [V] source + fixture, [?] live weighting): yt-dlp succeeds via `TV_SAMSUNG` + deno, not via `VISIONOS`.** Default yt-dlp tries `tv_samsung` first because deno is available; `TV_SAMSUNG` is often not challenged on the same videos/sessions where the no-JS native profiles are. Vidi has no TV_SAMSUNG profile and cannot play TV_SAMSUNG's `n`-challenged URLs without JS (403 confirmed in our one probe). This exactly explains “yt-dlp defaults + deno succeeds while VISIONOS/ANDROID_VR/IOS_PRODUCER fail,” including docs 02's earlier result that explicit `player_client=visionos` yt-dlp failed with the same bot-check.
- **H2 (plausible, [?]): yt-dlp's request/session fingerprint avoids some bot-checks even on no-JS clients.** yt-dlp's exact player request and session lifecycle differ from Vidi's in ways that could move server risk scoring: no `cpn`/`referer`/STS for native clients, no key/id on the URL, baseline PREF/SOCS cookies, watch-page warm-up, server cookie/visitor rotation. No local fixture isolates this variable because no A/B probe was run under this hard constraint; it is the highest-value first experiment after implementing parity knobs.

**Practical conclusion:** first make Vidi's no-JS request shape match yt-dlp/Grayjay (low effort, low risk, testable offline), add a Grayjay-style VISIONOS variant as a second fingerprint, tighten bot-check classification/cooldown/budget, and keep yt-dlp as the fallback. Do **not** pretend a pure-Rust `n` solver bypass exists; do **not** add random UA/client-number fuzzing or rapid visitor rotation, which look more bot-like and burn state.

---

## 1. Current Vidi implementation audit (working tree, verified)

| Area | Current behavior | Reference |
|---|---|---|
| Direct profiles | 3: `VISIONOS` 1.02 (#101), `ANDROID_VR` 1.65.10 (#28), `IOS_PRODUCER` 0.147.945 (#92); `DIRECT_PROFILES` order VisionOS → AndroidVr → IosProducer | `src/innertube.rs:33-135` |
| Metadata WEB client | `CLIENT_VERSION = 2.20261217.11.00`, UA Chrome/124 in `http_client()`, `post()` sends `context` only with clientName/version/hl/gl; no visitorData, no cookies, no API key, no `X-Goog-Visitor-Id` | `src/innertube.rs:7-31`, `844-858` |
| Direct HTTP client | `direct_http_client()`: connect 10 s, read 15 s, total 20 s, no explicit HTTP/1-only (reqwest defaults), compression features enabled crate-wide (`gzip`, `brotli`, `deflate`, `http2`) | `src/innertube.rs:154-165`, `Cargo.toml:17` |
| Session fetch | GET `https://www.youtube.com/`, UA Chrome/131, `Accept-Language: en-US`, `Cookie: PREF=hl=en&gl=US`; parses merged `ytcfg.set` blocks for API key, visitorData, STS; collects non-empty `Set-Cookie` name=value pairs (ignores Expires/Domain/Path, no merge across responses); caches one snapshot 300 s; async mutex held across fetch (single-flight for non-refresh callers) | `src/innertube.rs:240-366` |
| Session snapshot | `PlayerSession { api_key, visitor_data, sts, cookies: String }`; no response cookie/visitor update; no watch page `/next`; no PREF/SOCS on player; no expiry-aware cookie jar | `src/innertube.rs:277-292` |
| Player URL | POST `https://www.youtube.com/youtubei/v1/player?key=<api_key>&prettyPrint=false&id=<video_id>` | `src/innertube.rs:679-682` |
| Player body | `videoId`, random 16-char `cpn`, `contentCheckOk:true`, `racyCheckOk:true`, `context.client` per style containing `visitorData`, `hl:"en"`, `gl:"US"`, device fields + `userAgent`; `context.user.lockedSafetyMode:false`; `playbackContext.contentPlaybackContext` with `html5Preference:"HTML5_PREF_WANTS"`, `signatureTimestamp: session.sts`, `referer: watch URL` | `src/innertube.rs:615-678` |
| Player headers | `Content-Type: application/json`, profile UA, `Accept-Language: en-US,en;q=0.9`, lowercase `x-youtube-client-name`/`x-youtube-client-version`, `X-Goog-Visitor-Id`, `Origin: https://www.youtube.com`, `Cookie` (homepage cookies if non-empty); no `X-Goog-Api-Format-Version`, no `Accept`, no `Sec-Fetch-*`, no Authorization | `src/innertube.rs:683-697` |
| Error mapping | non-2xx: 429→RateLimited, 401/403→StaleSession, other→ClientRejected; send/JSON errors→Transient; `parse_direct_stream`: `LOGIN_REQUIRED`+`not a bot`→BotCheck; other LOGIN_REQUIRED→LoginRequired; AGE_*→AgeGate; everything else non-OK→Unplayable; `OK` with no usable direct video/audio URL→NoFormats | `src/innertube.rs:527-612`, `699-721` |
| Resolver loop | `session_attempt` 0 then 1; for each profile in 3; if any profile error `refreshable()` (StaleSession/Transient) and attempt 0 → sleep 150 ms, refresh session, retry all 3 profiles once; all BotCheck/Unplayable/NoFormats stop after one pass; no profile cooldown, no `n`/cipher detection, no errorScreen parsing, no Retry-After/loggedOut/visitor rotation | `src/innertube.rs:760-843` |
| Live/manifest | If `response_is_live` or NoFormats with hls/dash manifest, returns manifest passthrough stream (video_url manifest, no audio file); no HLS n-challenge detection | `src/innertube.rs:724-758`, `800-818` |
| Playback/fallback | `watch_video`: up to 2 direct attempt loop only if playback log retryable; if not played successfully and not stopped, yt-dlp fallback with client args attempts `""` (no pin → yt-dlp defaults incl. `tv_samsung,visionos` when deno available), then `visionos,web`, then `web`; because current config default `ytdlp_client` is empty, the first fallback attempt uses yt-dlp defaults; bot-check logs do not stop fallback attempts (`failure_is_permanent && !is_bot_check_log` check) | `src/events/actions.rs:133-247`, `src/config.rs:19,43`, `src/player.rs:1080-1082,1285-1323` |
| Proxy media request | Sends only profile `User-Agent` + `Range`; no cookies/referer; chunk loop retries same signed URL; doesn't inspect `n`; no preflight if `contentLength` exists; media 403 from raw/expired/signature-bound URL is distinct from API bot-check | `src/stream_proxy.rs:193-240`, `src/innertube.rs:41-50` |

Verified defects relevant to this audit:

- **Direct profile coverage is narrow and includes a profile yt-dlp warns about.** `ANDROID_VR` is last-resort per yt-dlp comments (made-for-kids unavailable, >1.65 SABR, selective POT, 2026-08-17 “all formats 403’d with 1.65.10” comment), yet Vidi tries it second by default **[V]** (`_base.py` comments, `src/innertube.rs:130-134`).
- **Unnecessary mismatch multipliers.** Vidi sends `cpn`, `referer`, homepage STS, body visitorData, `context.user`, API key, `id` query, `gl`, homepage web cookies, and no PREF/SOCS/watch warm-up, whereas yt-dlp's no-JS native request has a different shape **[V]** (§3).
- **Retry behavior can amplify flags.** Any `StaleSession` (including HTTP 403 from a client rejection) on one profile schedules a second full 3-profile pass after 150 ms; a single resolution can make up to 6 `/player` POSTs, and Play All/direct retry can repeat this **[V]** (`src/innertube.rs:760-831`, `src/events/actions.rs:143-155`).
- **Format-level `n` challenge is ignored.** `parse_direct_stream` returns any direct `url`; it will hand TV_SAMSUNG-like `n=` URLs to proxy/mpv and fail at media time with 403 **[V]** (confirmed by the single probe).
- **Bot-check detection is only top-level `playabilityStatus.reason` substring.** Most saved bot-checks have top-level reason, but error text can live in `errorScreen.playerErrorMessageRenderer.{reason,subreason}` / `playerInterstitialRenderer` / `playerCaptchaViewModel`; rate-limit and auth-gate reasons are currently collapsed into `Unplayable`/`LoginRequired` **[V]** (`src/innertube.rs:533-551`).
- **Metadata `post()` path is a separate, incoherent session.** It uses Chrome/124 UA, no visitorData/cookies, and WEB 2.20261217 while direct session homepage was also 2.20261217; still not sharing visitor/cookies with direct playback **[V]**.

---

## 2. Complete yt-dlp 2026.12.12 YouTube player_client matrix

Source of truth for this section: `INNERTUBE_CLIENTS` in `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py:97-432` and defaults in `build_innertube_clients()` lines 454-482. `clientNumber` is `INNERTUBE_CONTEXT_CLIENT_NAME` sent as `X-YouTube-Client-Name`. `PLAYER_PARAMS` is **`None` for every client in installed code**, so no `/player` `params`/`pp` is sent by default. All hosts are `www.youtube.com` except `web_music` (`music.youtube.com`). Every client has `hl: "en"` default added by `build_innertube_clients`; `_extract_context()` additionally adds `timeZone: "UTC"` and `utcOffsetMinutes: 0` for the request body (and keeps any `gl` only where the config already has it; native default contexts have no `gl`).

### 2.1 Identity, context, UA, headers, flags

| yt-dlp key | clientName | clientVersion | num | Context device/client fields (beyond defaults) | UA sent (also context `client.userAgent` unless noted) | JS player? | Cookies? | STS/params flags | Priority |
|---|---|---|---:|---|---|---|---|---|---:|
| `web` | `WEB` | `2.20260708.00.00` | 1 | none | none in context; yt-dlp `std_headers` random UA (unless ytcfg webpage UA used for webpage client) | yes | yes | `FORCE_STS_SUFFIX=False`, `DISCARD_FETCHED_CONFIG=False`, `PLAYER_PARAMS=None` | 30 |
| `web_safari` | `WEB` | `2.20260708.00.00` | 1 | `userAgent` Safari Mac | `Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)` | yes | yes | same | 30 |
| `web_embedded` | `WEB_EMBEDDED_PLAYER` | `2.20260708.00.00` | 56 | `userAgent` Safari Mac; `context.thirdParty.embedUrl = https://www.reddit.com/` via `_fix_embedded_ytcfg` | same Safari UA | yes | yes | same | 30 |
| `web_music` | `WEB_REMIX` | `1.20260707.12.00` | 67 | none; host `music.youtube.com` | none in context | yes | yes | `SUPPORTS_AD_PLAYBACK_CONTEXT=True`; same JS/STS defaults | 30 |
| `web_creator` | `WEB_CREATOR` | `1.20260708.06.00` | 62 | none | none in context | yes | yes | `REQUIRE_AUTH=True` | 30 |
| `android` | `ANDROID` | `21.26.364` | 3 | `androidSdkVersion:30`, `osName:"Android"`, `osVersion:"11"`, `userAgent` app UA | `com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip` | **no** | no | same defaults, `PLAYER_PARAMS=None` | 10 |
| `android_vr` | `ANDROID_VR` | `1.65.10` | 28 | `deviceMake:"Oculus"`, `deviceModel:"Quest 3"`, `androidSdkVersion:32`, `osName:"Android"`, `osVersion:"12L"`, `userAgent` | `com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip` | **no** | no | defaults | 10 |
| `ios` | `IOS` | `21.26.4` | 5 | `deviceMake:"Apple"`, `deviceModel:"iPhone16,2"`, `osName:"iPhone"`, `osVersion:"18.3.2.22D82"`, `userAgent` | `com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)` | **no** | no | defaults | 0 |
| `ios_producer` | `IOS_PRODUCER` | `0.147.945` | 92 | `deviceMake:"Apple"`, `deviceModel:"iPhone16,2"`, `osName:"iPhone"`, `osVersion:"18.3.2.22D82"`, `userAgent` | `com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)` | **no** | no | defaults | 0 |
| `visionos` | `VISIONOS` | `1.02` | 101 | `deviceMake:"Apple"`, `deviceModel:"RealityDevice17,1"`, `osName:"visionOS"`, `osVersion:"26.5.23O471"`, `userAgent` | `Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15` | **no** | no | defaults | -10 |
| `mweb` | `MWEB` | `2.20260708.05.00` | 2 | `userAgent` iPad UA | `Mozilla/5.0 (iPad; CPU OS 16_7_10 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1,gzip(gfe)` | yes | yes | `SUPPORTS_AD_PLAYBACK_CONTEXT=True` | 20 |
| `tv` | `TVHTML5` | `7.20260707.07.00` | 7 | `userAgent` Cobalt | `Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)` | yes | yes | `FORCE_STS_SUFFIX='001'`; fetch `/tv` config; strips `configInfo.appInstallData` for anonymous | 40 |
| `tv_downgraded` | `TVHTML5` | `5.20260707` | 7 | `userAgent` Cobalt/Version | `Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version` | yes | yes | `FORCE_STS_SUFFIX='001'`, `DISCARD_FETCHED_CONFIG=True` | 40 |
| `tv_samsung` | `TVHTML5` | `5.20260707` | 7 | `deviceMake:"Samsung"`, `deviceModel:"UKS9800"`, `osName:"Tizen"`, `osVersion:"2.4.0"`, `userAgent` | `Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1` | yes | yes | `DISCARD_FETCHED_CONFIG=True`; **no `FORCE_STS_SUFFIX`** in this version | 40 |
| `tv_simply` | `TVHTML5_SIMPLY` | `1.0` | 75 | none | none in context; yt-dlp falls back to `std_headers` UA | yes | no | `FORCE_STS_SUFFIX='001'` | 40 |

**Headers generated by yt-dlp for player requests [V]** (`_base.py:1010-1028`, `_call_api:877-895`):
`X-YouTube-Client-Name` (string number), `X-YouTube-Client-Version`, `Origin: https://<host>` (`https://music.youtube.com` for `web_music`), `X-Goog-Visitor-Id`, `User-Agent` (context UA or default), `Content-Type: application/json`, plus global `std_headers` (`Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8`, `Accept-Language: en-us,en;q=0.5`, `Sec-Fetch-Mode: navigate`) and cookie-jar `Cookie` (`PREF=hl=en&tz=UTC`, `SOCS=CAI`, plus rotated/site cookies). No `X-Goog-Api-Format-Version`, no `Authorization` when anonymous, no `X-Origin`, no `X-Goog-AuthUser`, no `X-Goog-PageId` when anonymous. For `tv_samsung`, `/tv` config fetch uses Tizen UA; player request uses default context UA (Tizen).

**Clients absent from installed 2026.12.12 registry [V]:**
`android_music`, `ios_music`, `tv_embedded`, `tv_samsung_embedded`, `web_kids`, `web_music` variants beyond `WEB_REMIX` — none exist as keys in `INNERTUBE_CLIENTS`; passing them to `player_client=` produces `Skipping unsupported client "..."` and they are not tried. `TVHTML5_SIMPLY_EMBEDDED_PLAYER` is **not** in yt-dlp's registry; it exists only in Grayjay (see §2.4). Dotted/underscore variants inside yt-dlp are internal (`_split_innertube_client`) for fallback injection, not separate registry keys.

### 2.2 PO-token, cookie, auth and JS policy matrix

Policy fields: `req` = `required=True`, `rec` = `recommended=True`, `PT` = `not_required_with_player_token=True`, `prem` = `not_required_for_premium=True`, default = all false. `GVS` is the googlevideo stream URL token; `PLAYER` goes in `serviceIntegrityDimensions.poToken`; `SUBS` is subtitles (not used by Vidi direct playback). Installed `_video.py:3414-3418`: `gvs_pot_required = required and !(PT && has_player_token) and !(prem && premium)`. Itag 18 HTTPS is exempt from GVS POT requirement (`_video.py:3665-3678`). No PO-token provider plugin is installed here, so `fetch_po_token` returns `None` for all clients in local runs. There is **no separate `visitor` PO-token context** in installed yt-dlp; `PoTokenContext` is only `gvs`, `player`, `subs`. "Visitor" appears as a token **content binding**: `pot/utils.py` `ContentBindingType` has `VISITOR_DATA`, `DATASYNC_ID`, `VIDEO_ID`, `VISITOR_ID`; `get_webpo_content_binding()` binds GVS tokens to `visitor_data` (or extracted 11-char visitor ID when `bind_to_visitor_id=true`), to `video_id` when the `html5_generate_content_po_token` experiment sets `_gvs_bind_to_video_id`, or to `data_sync_id` when authenticated; the built-in WebPo cache keys include `t=webpo`, `cb` binding, `cbt` type, `ip` remoteHost, `sa` source address, `px` proxy (TTL 21600 s).

| key | GVS HTTPS/DASH | GVS HLS | PLAYER | SUBS | require_po_token in practice | require_js_player | 2026-12-20 status / notes |
|---|---|---|---|---|---|---|---|
| `web` | req+rec+prem | rec | not req | not req | yes for HTTPS/DASH unless premium | yes | Default webpage client; saved probes `OK` but SABR-only (0 direct URLs); JS/POT needed. |
| `web_safari` | req+rec+prem | rec | not req | not req | yes HTTPS/DASH | yes | Safari UA may return pre-merged HLS only for trusted/logged-in sessions since 2026.07; saved probe SABR-only. |
| `web_embedded` | req+rec+prem (same web table in installed code) | rec | not req | not req | yes HTTPS/DASH; wiki disagrees (says not req) — trust installed code for current behavior | yes | Embed-only; used by yt-dlp for age/community bypass; saved probe `ERROR: This video is unavailable` (needs embed page config + `thirdParty.embedUrl` + likely `encryptedHostFlags`). |
| `web_music` | req+rec+prem | rec | not req | not req | yes HTTPS/DASH | yes | Only for `music.youtube.com`; not relevant to normal watch URLs. |
| `web_creator` | req+rec+prem | rec | not req | not req | yes; auth required | yes | `REQUIRE_AUTH=True` — requires sign-in; not anonymous; EU age-verification workaround. |
| `android` | req+rec+PT | rec+PT | rec (not req) | not req | GVS req unless player token; PLAYER recommended | **no** | Saved probe: `OK`, 39 formats, 0 direct URLs (SABR-only); docs 02 once saw itag 18 direct URL. Used by yt-dlp for live muxed HLS. |
| `android_vr` | req+rec+PT | rec+PT | rec | not req | GVS req unless player token (yet saved probes sometimes returned direct URLs without token) | **no** | Direct URLs observed on dQw4 (27/27, 206) and jNQX (11); but bot-checked on aqz/probe; comments: made-for-kids unavailable; >1.65 SABR; selective POT since 2026.07; 2026.08.17 all formats 403 with 1.65.10. **Vidi current profile.** |
| `ios` | req+rec+PT | req+rec+PT (live POT after 30 s) | rec | not req | HTTPS/HLS required unless player token; DASH default no policy | **no** | Saved probes: `OK` with 0 direct URLs (SABR/HLS) or bot-check; HLS live support. Not direct-VOD-friendly. |
| `ios_producer` | none (all default false) | none | none | none | no | **no** | Saved probe OK: 8/8 direct URLs 144–1080, 206; H.264/mp4a only; can bot-check; fresh session once fixed jNQX. **Vidi current profile.** |
| `visionos` | none | none | none | none | no | **no** | Saved probe OK: 27–32 direct URLs 144–2160, no `n`, 206; made-for-kids unavailable; bot-check video/session-dependent. **Vidi primary.** |
| `mweb` | req+rec+prem | rec | not req | not req | yes HTTPS/DASH | yes | Saved probe: SABR-only or only muxed itag 18 direct; supports cookies/ad context. |
| `tv` | none | none | none | none | no in policy; DRM experiment risk issue #12563 | yes | Saved probe: mostly SABR-only with only itag 18 direct (and that had `n`); bot-check observed in one run; `FORCE_STS_SUFFIX=001`. |
| `tv_downgraded` | none | none | none | none | no | yes | yt-dlp authed/premium default; `FORCE_STS_SUFFIX=001`, discards fetched config. |
| `tv_samsung` | none | none | none | none | no in policy | yes | yt-dlp default first with deno; saved probe: 42/42 direct URLs 144–2160, every URL has `n`; bot-check on some videos/sessions; `/tv` config + player JS fetch + n solve needed. Raw `n` probe returned 403. |
| `tv_simply` | req+rec (no prem, no PT) | rec | not req | not req | yes in installed policy; saved probe still returned direct URLs without `pot` | yes | Earlier probe: 30/30 direct URLs all `n`, heights 144–1080; another profile probe `TVHTML5_SIMPLY` was OK while many other clients bot-checked. Not pure-Rust due `n` + policy. |

### 2.3 Default client sets and selection/fallback algorithm [V]

Source: `_video.py:144-150, 3070-3121, 3129-3336`.

- `_DEFAULT_CLIENTS = ('tv_samsung', 'visionos')` (when any JS runtime is available; deno is enabled by default and available on this box).
- `_DEFAULT_JSLESS_CLIENTS = ('visionos',)` (when no JS runtime available; also triggers a deprecation warning from yt-dlp).
- `_DEFAULT_AUTHED_CLIENTS = ('tv_downgraded', 'web')`.
- `_DEFAULT_PREMIUM_CLIENTS = ('tv_downgraded', 'web')`.
- `player_client=default` expands the relevant default tuple; `player_client=all` expands all registry keys sorted by descending `priority` (TV 40 → web family 30 → mweb 20 → android/VR 10 → ios/ios_producer/visionos); `-client` excludes; unknown key warns and skips; authenticated runs drop clients with `SUPPORTS_COOKIES=False` (`visionos`, `ios_producer`, `android`, `android_vr`, `ios`, `tv_simply`).
- Execution order is the requested list order (internally reversed then popped from end): `tv_samsung` first, then `visionos`.
- Per client:
  - If client == `webpage_client` (default `web`), uses fetched webpage ytcfg and optional initial player response metadata; otherwise if not `player_skip=configs`, fetches client-specific config via `_download_ytcfg()` (`mweb`→m.youtube.com, `web`/`web_safari`→youtube.com, `web_music`→music.youtube.com, `web_creator`→studio.youtube.com, `web_embedded`→youtube.com/embed/<id>?html5=1, `tv`/`tv_downgraded`/`tv_samsung`→youtube.com/tv; **native no-config clients `visionos`/`ios_producer`/`android`/`android_vr`/`ios`/`tv_simply` return `{}`**).
  - `REQUIRE_JS_PLAYER` default True; false only for `android`, `android_vr`, `ios`, `ios_producer`, `visionos`.
  - If require_js false → `player_url=None`. If `FORCE_STS_SUFFIX` (tv, tv_downgraded, tv_simply) → constructs 8-digit-STS player URL variant (`tcl`). Otherwise extracts `PLAYER_JS_URL` from fetched/webpage ytcfg and constructs URL; `_construct_player_url` applies default variant override (e.g. 001 suffix → `player_ias_tcl` instead of `player_es6_tcl`).
  - `DISCARD_FETCHED_CONFIG` clients (`tv_downgraded`, `tv_samsung`) clear fetched player ytcfg after extracting player URL, so API request uses default client context/headers.
  - `visitor_data` comes from webpage ytcfg/initial response/player ytcfg and is passed as `X-Goog-Visitor-Id` header; for native clients whose player ytcfg is default `{}`, it is **not** inserted into body `context.client`.
  - Player request body: `videoId`, `contentCheckOk:true`, `racyCheckOk:true`, `context` from `_extract_context(player_ytcfg or default)` (updates `hl`, `timeZone:"UTC"`, `utcOffsetMinutes:0`), `playbackContext.contentPlaybackContext` with `html5Preference:"HTML5_PREF_WANTS"` and `signatureTimestamp` **only if `sts` was computed and `player_url` exists** (so no STS for no-JS clients). Optional `serviceIntegrityDimensions.poToken`; optional `params` if configured; optional `adPlaybackContext.pyv`; `encryptedHostFlags` for embedded variants.
  - `_call_api` URL is `https://www.youtube.com/youtubei/v1/player?prettyPrint=false` — **no `key=`, no `id=`**.
  - Player response processed; wrong `videoDetails.videoId` → warning and skip that response; otherwise stored with per-format metadata (`client`, PO fetcher, etc.). Processing continues to next requested/appended clients.
  - Fallback append rules:
    - live and unauthenticated → append `android` (muxed HLS); live + authenticated + JS → append `mweb`.
    - `visionos`/`android_vr` response `UNPLAYABLE`/`ERROR` and webpage contains `"made for kids"` → append `ios_producer` (and `web_embedded` if JS runtime).
    - gated community: `LOGIN_REQUIRED` with reason exactly `"Please sign in"` and client not `REQUIRE_AUTH` → append `web_embedded` if JS; warn login hint.
    - age-gated (`desktopLegacyAgeGateReason` or reason/status contains `confirm your age`/`age-restricted`/`inappropriate`/`age_verification_required`/`age_check_required`) → append `web_embedded.<base_client>`; if unauthenticated warn.
    - authenticated + age-gated or embed disabled → append `web_creator`.
    - **No append/fallback is made specifically for bot-check `LOGIN_REQUIRED` “not a bot”**; only remaining requested clients are tried. If all responses lack formats, `_real_extract` picks reason from PEMR/interstitial or playability `reason`; “sign in” reason gets login/cookies hint; `playerCaptchaViewModel` adds captcha note; `"This content isn't available, try again later"` maps to rate-limit warning (“up to an hour”).
  - Format extraction merges formats from all successful player responses (dedupe by itag/audioTrack/isDrc), solves n/sig challenges in bulk via JSC director (deno), skips GVS-POT-required formats when no token (itag 18 exempt), attaches `pot` if token available, skips DRM, skips SABR-only formats with no URL/cipher; warning text for SABR-only / missing URL mentions issues #12482/#12563.

### 2.4 Grayjay-only native profile (not in yt-dlp registry) [V]

`YoutubeScript.js` (`/tmp/opencode/grayjay-youtube`, version 383):

| Key | clientName | version | num | Context fields | UA | Request shape / headers |
|---|---|---:|---:|---|---|---|
| `TVHTML5_SIMPLY_EMBEDDED_PLAYER` | `TVHTML5_SIMPLY_EMBEDDED_PLAYER` | `2.0` | 85 (docs probe value; Grayjay helper sends no client-name header) | `clientScreen:"EMBED"`, `platform:"TV"`, `hl`, `gl`; `context.thirdParty.embedUrl = https://www.youtube.com/watch?v=<id>` | `Mozilla/5.0 (CrKey armv7l 1.5.16041) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/31.0.1650.0 Safari/537.36` | `playbackContext.contentPlaybackContext` has `signatureTimestamp=STS`, `referer=https://www.youtube.com/watch?v=<id>`; body has `cpn`, `contentCheckOk:"true"` string, `racyCheckOn:"true"` typo; headers Content-Type, UA, `X-Goog-Api-Format-Version: 2` (no client name/version/Origin/visitor header in that helper) |
| `VISIONOS` Grayjay variant | `VISIONOS` | `1.04` | 101 | `deviceMake:"Apple"`, `deviceModel:"RealityDevice17,1"`, `osName:"visionOS"`, `osVersion:"26.6.0"`, `hl`, `gl`, `utcOffsetMinutes:0`, body `visitorData` | `com.google.visionos.youtube/1.04 (RealityDevice17,1; U; CPU visionOS 26_6_0 like Mac OS X; US) gzip` | Native helper (lines 8529-8580): body `videoId`, `cpn`, `contentCheckOk:"true"` string, `racyCheckOn:"true"` typo, `context.client` (no `userAgent` in context! only UA header), `context.user.lockedSafetyMode:false`; **no `playbackContext`**; headers Content-Type, UA, `X-Goog-Api-Format-Version: 2`, `Accept-Language: en-US, en;q=0.9`; URL `https://youtubei.googleapis.com/youtubei/v1/player?key=<key>&prettyPrint=false&t=<12>&id=<videoId>` (note different host `youtubei.googleapis.com`). |
| `IOS_PRODUCER` Grayjay variant | `IOS_PRODUCER` | `0.147.945` | 92 | same device fields as yt-dlp | same UA | Body has `cpn`, `contentCheckOk:true`, `racyCheckOk:true`, context client `hl/gl/utcOffsetMinutes:0`, `visitorData`; no playbackContext; headers Content-Type, UA, `x-youtube-client-name:92`, `x-youtube-client-version:0.147.945`, `X-Goog-Api-Format-Version:2`, `Accept-Language`, `X-Goog-Visitor-Id`; URL `youtubei.googleapis.com` with key/t/id. |
| `ANDROID_VR` Grayjay variant | `ANDROID_VR` | `1.65.10` | 28 | `deviceMake:"Oculus"`, `deviceModel:"Quest 3"`, `platform:"MOBILE"`, `androidSdkVersion:32`, `osName:"Android"`, `osVersion:"12L"`, `hl/gl/utcOffsetMinutes` | `com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; en_US; Quest 3 Build/SQ3A.220605.009.A1) gzip` | Body `cpn`, content/racy, context client visitorData; no playbackContext; headers Content-Type, UA, API format 2, Accept-Language; URL `youtubei.googleapis.com` key/t/id. |
| `TV_SAMSUNG` Grayjay variant | `TVHTML5` | `5.20260707` | 7 | device Samsung/Tizen, UA, `hl/gl/utcOffsetMinutes`, body visitorData | Tizen UA (same as yt-dlp) | Body `cpn`, content/racy booleans, context user, `playbackContext` `{html5Preference:"HTML5_PREF_WANTS"}` + `signatureTimestamp` if finite; headers Content-Type, UA, x-youtube-client-name:7, x-youtube-client-version:5.20260707, Origin https://www.youtube.com, Accept-Language, optional X-Goog-Visitor-Id; URL `youtubei.googleapis.com` key/t/id. |
| Primary WEB (`getPlayerData`) | `WEB` | context from homepage | 1 | entire homepage `INNERTUBE_CONTEXT` (includes `visitorData`? Grayjay explicitly clears `innerContext.client.visitorData` at init then primary body uses context; initial data may update) | default/bridge | Body includes `contentCheckOk` (and duplicate), `context`, `playbackContext.contentPlaybackContext` with `html5Preference`, `referer`, `signatureTimestamp`, `currentUrl`, `autonavState:"STATE_OFF"`, `lactMilliseconds:"-1"`, `splay:false`, `vis:0`, ambient fields; headers authHeaders + `Accept-Language: en-US`, `Cookie: PREF=hl=en&gl=US`; URL `https://www.youtube.com/youtubei/v1/player?prettyPrint=false` (no key/id). |

Grayjay also has `getVisitorId(client, useLogin)` at `YoutubeScript.js:8639-8670`:
`POST https://youtubei.googleapis.com/youtubei/v1/visitor_id?prettyPrint=false` with native client `context.client`, `context.request.internalExperimentFlags: []`, `useSsl: true`, `user.lockedSafetyMode: false`, headers `UserAgent` (not standard caseless? likely `User-Agent`), `X-Goog-Api-Format-Version:2`, `Content-Type`, `Accept-Language`; returns `responseContext.visitorData`. **It is defined but never called in the plugin's main flow** (`grep getVisitorId(` shows only the definition) **[V]**. Treat as a possible optional visitor bootstrap, not proven to affect bot checks.

Grayjay primary flow sends `WEB` player and initial data in one batch, plus conditional secondary `VISIONOS`, `TV_SAMSUNG`, `IOS_PRODUCER` (and legacy Android/IOS helpers mostly commented/disabled in latest script); it verifies candidate audio/media with Range requests and has separate login fallback, TVHTML5_SIMPLY_EMBEDDED age/controversial path, and BotGuard/WAA PO token implementation. None of that changes the fact that Vidi's hard constraint excludes JS files/runtime/plugins/browser.

---

## 3. Exact request differences: Vidi vs yt-dlp vs Grayjay

### 3.1 URL and query parameters

| Item | Vidi current [V] | yt-dlp 2026.12.12 player [V] | Grayjay player helpers [V] | Difference / bot-check relevance |
|---|---|---|---|---|
| Endpoint host | `www.youtube.com` | `www.youtube.com` | primary `www.youtube.com`; native helpers `youtubei.googleapis.com` | Host variant is an extra fingerprint dimension; yt-dlp proves `www.youtube.com` works with no key. |
| Path | `/youtubei/v1/player` | `/youtubei/v1/player` | `/youtubei/v1/player` | same |
| `key` query | always API key from homepage | **absent** (unless `innertube_key` extractor arg) | present for native helpers; absent for primary `getPlayerData` | Vidi+Grayjay vs yt-dlp; key is public web key but tying native client to web key may be extra feature. [?] |
| `id` query | always `&id=<video_id>` | **absent** (videoId only in body) | present in native helpers, absent in primary | Exact parity discrepancy. [?] |
| `prettyPrint` | `false` | `false` | `false` | same |
| `t` query | absent | absent | random 12-char in native helpers (`&t=...`), absent primary | Grayjay-only anti-cache marker. [?] |
| `pp` query | absent | absent on `/player`; webpage GET only if `player_params` configured (`pp`), default None | absent | No default difference. |
| `params` body | absent | only if `PLAYER_PARAMS`/`player_params` set; **None for all clients** | absent | same by default. |

### 3.2 Request body comparison

Vidi current (`src/innertube.rs:661-681`):

```json
{
  "videoId": "<id>",
  "cpn": "<16 random>",
  "contentCheckOk": true,
  "racyCheckOk": true,
  "context": {
    "client": {
      "clientName": "VISIONOS",
      "clientVersion": "1.02",
      "deviceMake": "Apple",
      "deviceModel": "RealityDevice17,1",
      "userAgent": "<profile UA>",
      "osName": "visionOS",
      "osVersion": "26.5.23O471",
      "visitorData": "<session visitorData>",
      "hl": "en",
      "gl": "US"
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

yt-dlp exact shape for `visionos` / `ios_producer` / `android_vr` (default context, no fetched config) [V from source + local computation]:

```json
{
  "videoId": "<id>",
  "context": {
    "client": {
      "clientName": "VISIONOS",
      "clientVersion": "1.02",
      "deviceMake": "Apple",
      "deviceModel": "RealityDevice17,1",
      "userAgent": "<profile UA>",
      "osName": "visionOS",
      "osVersion": "26.5.23O471",
      "hl": "en",
      "timeZone": "UTC",
      "utcOffsetMinutes": 0
    }
  },
  "playbackContext": {
    "contentPlaybackContext": {
      "html5Preference": "HTML5_PREF_WANTS"
    }
  },
  "contentCheckOk": true,
  "racyCheckOk": true
}
```

yt-dlp shape for `tv_samsung` (once/if `n` solved) [V from source]: same as above but `clientName:"TVHTML5"`, `clientVersion:"5.20260707"`, `deviceMake:"Samsung"`, `deviceModel:"UKS9800"`, `userAgent:Tizen UA`, `osName:"Tizen"`, `osVersion:"2.4.0"`, and `playbackContext.contentPlaybackContext.signatureTimestamp` set to **the STS extracted from the fetched player JS** (not the homepage STS directly, though in the current fixture it is `20802001`); no `referer`.

Summary of body differences:

| Field | Vidi | yt-dlp native default | Grayjay native helper | Impact assessment |
|---|---|---|---|---|
| `cpn` | always random 16 | **absent** | present (16) | yt-dlp comment in `_mark_watched` says cpn works even dummy; presence/absence probably low risk, but parity says omit for yt-dlp shape. [?] |
| `contentCheckOk` / `racyCheckOk` | booleans true | booleans true | sometimes strings `"true"` and typo `racyCheckOn` in older helpers; booleans true in TV_SAMSUNG/IOS_PRODUCER | Vidi already matches yt-dlp booleans. |
| `context.user.lockedSafetyMode` | always present false | **absent** for default native contexts | present false | yt-dlp native default has no `user`; minor parity. [?] |
| `context.client.visitorData` | always in body | **absent** for native default; sent only in `X-Goog-Visitor-Id` header (for native defaults; web webpage ytcfg body may contain it) | always in body for native helpers | Could be significant fingerprint duplication/coherence; test by omitting for yt-dlp shape. [?] |
| `context.client.hl` | `"en"` | `"en"` | `"en"` / `"en-US"` | Vidi matches yt-dlp. |
| `context.client.gl` | `"US"` | **absent** in native default context (only if fetched ytcfg had gl; native config `{}` does not) | present `gl:"US"` | Extra field vs yt-dlp; Grayjay includes it. [?] |
| `context.client.timeZone` / `utcOffsetMinutes` | **absent** | `"UTC"` / `0` | present `utcOffsetMinutes:0` (some helpers omit timeZone) | Vidi missing yt-dlp's exact fields; likely low risk but part of parity. [?] |
| Device fields | matches yt-dlp per profile | authoritative from `INNERTUBE_CLIENTS` | Android/VR include `platform:"MOBILE"`, `clientScreen` etc. | Vidi matches yt-dlp; Grayjay variant adds `platform`/`hl:en-US` style. |
| `playbackContext` | always, with html5Preference + STS + referer | always `playbackContext` with `html5Preference`; STS only if `player_url` exists (so **omitted for no-JS clients**); **no referer** | native helpers: **no playbackContext** (except TV_SAMSUNG html5Preference + STS, no referer); primary/web has full fields incl. referer | Highest-looking difference: Vidi sends web/player-like STS+referer for VISIONOS/AndroidVR/iOSProducer where both yt-dlp and Grayjay either omit STS/referer or omit playbackContext entirely. Test yt-dlp shape first (Html5Only), then Grayjay shape (None). [?] |
| `serviceIntegrityDimensions.poToken` | absent | only when provider/config token exists; no provider here | present when Grayjay BotGuard token exists | Both Vidi and local yt-dlp are tokenless; Vidi matching yt-dlp here. |
| Extra `context.request`, `params`, etc. | absent | absent | absent except ad/embedded fields | irrelevant |

### 3.3 Header comparison

| Header / item | Vidi current [V] | yt-dlp player [V] | Grayjay native [V] | Notes |
|---|---|---|---|---|
| `Content-Type` | `application/json` | `application/json` | `application/json` | same |
| `User-Agent` | profile UA | profile context UA (from `generate_api_headers`); `std_headers` random UA only if context lacks UA (`web`, `tv_simply`) | profile UA; Grayjay `VISIONOS` uses app UA 1.04 | Vidi matches yt-dlp for its 3 profiles. |
| `Accept-Language` | `en-US,en;q=0.9` | `en-us,en;q=0.5` (from `std_headers`) | `en-US, en;q=0.9` on some native helpers; primary `en-US` | Minor difference; parity option. |
| `Accept` | reqwest default `*/*` (if any) | `text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8` | not specified (bridge default) | Minor; yt-dlp `std_headers` also sends `Sec-Fetch-Mode: navigate`. |
| `Sec-Fetch-Mode` | absent | `navigate` from `std_headers` | absent | minor [?] |
| `x-youtube-client-name` / `x-youtube-client-version` | always lowercase name/value | always `X-YouTube-Client-Name`/`X-YouTube-Client-Version` | present on TV_SAMSUNG/IOS_PRODUCER; absent on VISIONOS/ANDROID_VR/IOS helpers | Vidi matches yt-dlp for its 3; Grayjay variant intentionally omits on VISIONOS/Android VR. |
| `Origin` | always `https://www.youtube.com` | always `https://www.youtube.com` (`music.youtube.com` for web_music) | origin only on TV_SAMSUNG/primary; absent on VISIONOS/IOS/AndroidVR helpers | Vidi matches yt-dlp; Grayjay style differs. |
| `X-Goog-Visitor-Id` | always sent (raw visitorData, percent-encoded as returned by ytcfg) | always sent when visitor_data available (`visitor_data or _extract_visitor_data(ytcfg)`); raw value | sent on IOS_PRODUCER/TV_SAMSUNG; VISIONOS/AndroidVR helpers don't send header (only body) | Vidi matches yt-dlp. |
| `X-Goog-Api-Format-Version` | **absent** | **absent** | `2` on native helpers/embeds; absent on TV_SAMSUNG/primary | Vidi matches yt-dlp; Grayjay has it. Could test as variant for native profiles; unknown if important. [?] |
| `Cookie` | homepage Set-Cookie pair string, non-empty only; no PREF/SOCS on player; no expiry filtering | cookie jar automatically: **PREF=hl=en&tz=UTC**, **SOCS=CAI**, plus cookies from watch page `/next` `/tv` player/redirect responses; filtered/merged by cookie jar; also deletes expired | primary sends `Cookie: PREF=hl=en&gl=US`; native helpers rely on bridge cookie store/anon (no explicit header in helpers) | **Concrete mismatch.** Especially PREF and SOCS absent in Vidi player requests; Vidi also doesn't update from player rotation. |
| `Authorization`, `X-Origin`, `X-Goog-AuthUser`, `X-Goog-PageId` | absent | absent when anonymous | absent anonymous | matches (Vidi anonymous). |

### 3.4 Session / bootstrap sequence comparison [V]

| Step | Vidi | yt-dlp | Grayjay |
|---|---|---|---|
| Initialization | None beyond lazy homepage fetch on first direct resolve | `_initialize_pref()` sets `PREF=hl=en&tz=UTC` cookie; `_initialize_consent()` sets `SOCS=CAI` if no consent; `_initialize_cookie_auth()` (no auth cookies here) | Full plugin init `GET https://www.youtube.com/` with `Accept-Language: en-US`, `Cookie: PREF=hl=en&gl=US`; parses ytcfg/context; `initialData` too; also GET m.youtube.com if logged in; supports consent form `POST consent.youtube.com/save` |
| Per-video webpage | No | GET `https://www.youtube.com/watch?v=<id>&bpctr=9999999999&has_verified=1` (webpage client UA if any; query `bpctr`/`has_verified`), parse ytcfg + `ytInitialPlayerResponse`; cookie jar captures Set-Cookie | No yt-dlp-style `/watch?...` bootstrap; main flow uses home-page ytcfg and batched player/next API helpers (`getPlayerData`, `getVideoDetailsInitialData`) |
| Initial data API | `post()` metadata only for lists; not used in direct resolve | POST `/youtubei/v1/next` with webpage ytcfg context and `{videoId, contentCheckOk:true, racyCheckOk:true}`; no API key; captures responseContext/cookies | Primary `getVideoDetailsInitialData` in batch |
| Per-client config fetch | None | only mapping table: `mweb`, `web`, `web_safari`, `web_music`, `web_creator`, `web_embedded`, `tv`, `tv_downgraded`, `tv_samsung`; native no-config clients `{}` | N/A: uses one homepage context and native helper contexts |
| VisitorData source | `ytcfg` from homepage; sent in both body and header; cached 300 s | extracted from webpage ytcfg/initial_pr/player_ytcfg/responseContext; sent in header; not inserted into native default body; updated only from those fields | `getBGDataFromClientConfig`: `EOM_VISITOR_DATA ?? VISITOR_DATA`, replaces `%3D` with `=`; clears context visitorData at init; uses per-request body/header |
| STS source | homepage `STS` numeric; same for all profiles | `_extract_signature_timestamp`: override arg, else ytcfg `STS`, else regex from downloaded player JS; only passed to body if `player_url` exists (so none for no-JS clients; tv_samsung uses JS variant STS) | regex `signatureTimestamp[=:]\d+` from fetched player JS (`ensureSts`); used in TV_SAMSUNG/web/embed helpers |
| Player JS fetch | none | `tv_samsung` (and other `REQUIRE_JS_PLAYER` clients) fetches `/s/player/<id>/...` variant (`player_ias_tcl` rewrite for 001 suffix) before player POST to get STS; after response fetches/uses JSC to solve `n`/sig | fetches `PLAYER_JS_URL`, `prepareCipher(jsUrl)` and executes JS to solve cipher/n; `getJSDOM`/native JS; also BotGuard WAA |
| Cookies on player | homepage cookies only | full jar incl. PREF/SOCS/watch/tv/rotation | primary explicit PREF; bridge cookie jar |
| Session TTL | 300 s, no jitter; fresh refresh on retryable errors immediately | per yt-dlp run/downloader lifespan; no fixed 300 s session cache; cookies persist/rotate | state saved across plugin runs via `saveState` (`clientContext`/auth); no fixed 300 s |
| Response cookie/visitor handling | none (`resp.json()` discards headers/responseContext) | cookie jar processes every response; `_extract_visitor_data` may read `responseContext.visitorData` later | adopts `responseContext.visitorData` in `validateContinuation` / `getInitialData` if missing; primary authenticate renewal etc. |

### 3.5 Omitted/mismatched items ranked by likelihood of mattering

Not all can be proven locally; ranking is engineering judgment **[P]/[?]**:

| Rank | Mismatch | Why it could trigger bot-check / formatting failure | Verification path |
|---|---|---|---|
| 1 | **No `TV_SAMSUNG` / default yt-dlp difference** (not a header bug; client coverage) | yt-dlp succeeds with `tv_samsung` first when deno exists; Vidi's 3 no-JS clients can all be bot-checked while yt-samsung is `OK`. This is the clearest explanation **[V]** | Compare same video direct vs yt-dlp debug; no code needed to confirm client coverage; but requires JS to exploit TV_SAMSUNG URLs. |
| 2 | **`playbackContext` with homepage STS + referer on no-JS native profiles** | yt-dlp and Grayjay omit these for VISIONOS/IOS_PRODUCER/ANDROID_VR; server sees a web-player-like payload attached to app/native client requests. Could be a risk feature. | Offline fixture/test + one controlled A/B if allowed; implement `PlaybackShape` toggles. |
| 3 | **`visitorData` duplicated in body + missing PREF/SOCS cookie jar** | Native yt-dlp sends visitorData only in header; no PREF/SOCS in Vidi player (because PREF only sent on homepage and SOCS never); cookie jar rotation ignored. Session coherence is a plausible anti-abuse signal. | Implement cookie jar + shape toggles; compare debug outcomes over time (not rapid probes). |
| 4 | **No watch-page warm-up / no `/next` initial data / no response cookie adoption** | yt-dlp visits `/watch?...&bpctr=9999999999&has_verified=1` and `/next` before `/player`; Vidi only GETs `/`. Server may treat a homepage-only visitor hitting `/player` directly as scripted; response cookies/visitorData rotations are ignored. | Add optional watch warm-up; measure with non-invasive diagnostics. |
| 5 | **API key + `id` query vs keyless/idless body-only URL** | yt-dlp's `/player` call has only `prettyPrint=false`; Vidi always sends `key` and `id`; Grayjay native sends key/t/id on different host. Extra web-key signal on native client could affect fingerprint. | Implement `RequestShape`; test request URL in unit test. |
| 6 | **`cpn`, `context.user`, `gl`, missing `timeZone/utcOffsetMinutes`** | Exact schema differences; cpn is user-playback nonce; context user/gl/timezone are low-cost to match. | Unit shape tests; include in A/B shape change. |
| 7 | **`X-Goog-Api-Format-Version: 2` absent** | Grayjay native helpers send it; yt-dlp does not. Not likely to be required for yt-dlp-parity but worth a Grayjay variant field. | Grayjay VISIONOS variant test. |
| 8 | **Metadata/session incoherence (`post()` old/no session; Chrome/124 UA vs Chrome/131 homepage; homepage visitor not reused for lists)** | Search/list traffic can affect IP/visitor reputation or trigger bot-check on metadata; direct path's session not shared with metadata calls. | Reuse `PlayerSession` in `post()` / current UA; add circuit breaker later. |
| 9 | **`ANDROID_VR` and old versions / profile order** | yt-dlp warns ANDROID_VR 1.65.10 was 403'd for all formats since 2026-08-17 and made-for-kids is unavailable; trying it second may waste budget and look noisy. | Reorder/disable by default or guard last; track per-profile success health. |

---

## 4. Bot-check behavior: how and why

### 4.1 Saved-fixture evidence matrix

All values are from saved local fixtures (not new live requests). Dates/times in UTC; some runs share or reuse sessions, so treat cells as observations, not a controlled factorial experiment.

| Video | Fixture run | Observed results (`OK`/direct URLs unless noted) |
|---|---|---|
| `aqz-KE-bpKQ` (4K Big Buck Bunny) | `/tmp/opencode/formats/responses` 13:11-13:12, fresh homepage session (`STS=20802001`, visitor len ~450, 6 non-empty cookies) | `VISIONOS`: **OK**, 32 adaptive, 32 direct, **0 with `n`**, heights 144–2160, plus HLS + SABR endpoint. `TV_SAMSUNG`: **OK**, 42 formats (1 muxed + 41 adaptive), 42 direct, **42 with `n`**, heights 144–2160, no HLS/SABR. `TVHTML5`: OK, 42 formats, only 1 direct URL (itag 18) with `n`, SABR present. `ANDROID`: OK, 39 formats, **0 direct URLs** (SABR only). `WEB` / `WEB_SAFARI`: OK, 40 formats, **0 direct URLs**. `MWEB`: (docs 01/02 similar) either SABR-only or only itag 18 direct. `ANDROID_VR`, `IOS`, `IOS_PRODUCER`: **LOGIN_REQUIRED “not a bot”**. `WEB_EMBEDDED`: **ERROR “This video is unavailable”**. |
| `dQw4w9WgXcQ` | `/tmp/opencode/auth` 13:12 | `VISIONOS`: OK 27 direct (no n, heights 144–2160); `IOS_PRODUCER`: OK 8 direct; `VISIONOS` no cookies: OK 27; `VISIONOS` no visitorData: OK 27; `ANDROID_VR`: OK 27 direct (206 media verified in docs 02); `ANDROID`: OK with 1 direct URL; `IOS`: OK 0 direct (HLS+SABR); `WEB`/`TVHTML5`/`MWEB`: OK but 0 direct URLs (SABR or cipher-only); no botcheck observed in this run. |
| `jNQXAC9IVRw` | `/tmp/opencode/auth` 13:12-13:14 | Session 1: `VISIONOS`/`IOS_PRODUCER`/`TVHTML5_SAMSUNG`: **botcheck**; `TVHTML5`: OK 15 formats, 1 direct (itag 18, n); `ANDROID`: OK 19 formats, 0 direct; `ANDROID_VR`: OK 11 direct. Fresh session 2: `VISIONOS` botcheck; `IOS_PRODUCER`: **OK 5 direct**; `IOS_PRODUCER` later recheck botcheck; `TVHTML5_SAMSUNG` recheck botcheck. Explicit yt-dlp `player_client=visionos`: exit 1 same bot-check. |
| `YE7VzlLtp-4` | `/tmp/opencode/clients` earlier | 11/14 profiles botcheck (VISIONOS 1.02, VISIONOS Grayjay 1.04, IOS_PRODUCER, ANDROID, ANDROID_VR, IOS, TVHTML5, TV_SAMSUNG, WEB, WEB_SAFARI); `TVHTML5_SIMPLY`: **OK 30 direct, all `n`**, heights 144–1080; `MWEB`: OK 1 direct (muxed 360p) + SABR; `TVHTML5_SIMPLY_EMBEDDED_PLAYER`: HTTP 403 `PERMISSION_DENIED`; `WEB_EMBEDDED`: ERROR unavailable. |
| `hUYP14z7zOQ` | `/tmp/opencode/formats/responses` 13:13 | `TV_SAMSUNG`: **botcheck**; `VISIONOS`: **botcheck**. (Shows TV_SAMSUNG is not immune; likely experiment/video/time dependent.) |
| `9bZkp7q19f0` | `/tmp/opencode/auth` 14:12 recheck | `VISIONOS`: OK 23 direct. |
| Earlier docs 01/02 `dQw4w9WgXcQ`, `jNQXAC9IVRw` runs | docs 01/02 saved fixtures | Same variability; docs 02 confirmed `VISIONOS` OK on dQw4 with and without cookies/visitor, botcheck on jNQX; `TVHTML5`/`ANDROID`/`ANDROID_VR` OK on jNQX in session 1; fresh session flipped IOS_PRODUCER. |

**Interpretation:** No client is intrinsically “the bot-checked one.” The refusal is a server-side classification of `(client profile + version + context/headers/params + visitorData/cookies/session trajectory + video ID + IP/time/rate + experiment)`. The only consistent pattern is that **no-JS native profiles currently carry elevated bot-check risk** (VISIONOS fluctuates, ANDROID_VR/IOS_PRODUCER/IOS often challenged), while `TV_SAMSUNG`/`TV_SIMPLE` alternate channels are often (but not always) available, and `WEB`/`ANDROID` etc. are `OK` but format-gated (SABR/PO/JS).

### 4.2 Levels of checks and where they manifest

1. **Homepage/session fetch level** **[V]/[?]**:
   - Not usually a bot-check JSON; risks are consent redirects (Vidi follows redirects automatically; cookie on 302 lost, final page may lack ytcfg), missing/rotated visitorData, empty cookies, expired cookies (`__Secure-YEC` empty is dropped; a non-empty expired cookie would be forwarded), missing PREF/SOCS, cached 300 s session reused after server state changes. Homepage GET does not set `SOCS` or `PREF` response cookies; only request `PREF=hl=en&gl=US`.
   - `ytcfg` exposes API key, visitorData (percent-encoded), STS, `PLAYER_JS_URL`, experiment flags. The saved homepage had 966 experiment flags including `sps_enable_antiscraping_rules=true`, `enable_antiscraping_web_player_expired=true`, `html5_generate_content_po_token=true`, `html5_generate_session_po_token=true`, `html5_set_video_id_as_expected_content_binding=true`, `html5_skip_empty_po_token=true`, `html5_use_ump=true` **[V]**.
2. **Player/session-identity level (where the visible bot check happens)** **[V]**:
   - `POST /youtubei/v1/player` returns HTTP **200** JSON with `playabilityStatus.status = "LOGIN_REQUIRED"`, `reason = "Sign in to confirm you’re not a bot"` (U+2019 apostrophe in saved fixtures; straight apostrophe in user-facing docs), no `videoDetails`, no `streamingData`, only `responseContext` + `trackingParams` + `adBreakHeartbeatParams` (sometimes `errorScreen.playerErrorMessageRenderer` or `playerCaptchaViewModel` on web-like clients). This is not an HTTP error; HTTP status alone won't reveal it.
   - `responseContext.visitorData` in bot-check responses was returned with same length/format as request visitor; fixtures show a `visitorData` in responseContext for native profile botchecks but empty for TV_SAMSUNG OK response. Vidi ignores it.
   - It varies by video (jNQX challenged VISIONOS while dQw4 OK in same minute), by client (TVHTML5/ANDROID/ANDROID_VR OK on jNQX while VISIONOS/IOS_PRODUCER/TV_SAMSUNG challenged), and by fresh session (IOS_PRODUCER flipped). Therefore it is not merely IP-global.
   - Likely inputs: client name/version/server-side attestation/known app signatures, headers/context/body coherence, `X-Goog-Visitor-Id`/cookies, request history/timing, IP/ASN reputation, video/experiment. Exact weights are unknown **[?]**.
3. **Format/policy level (after `OK`)**:
   - `OK` but SABR-only (`serverAbrStreamingUrl`, no `url` on adaptive formats) for WEB/WEB_SAFARI/ANDROID/TVHTML5/MWEB; needs UMP/SABR client, not HTTP Range; UMP also may require PO token.
   - `OK` but `signatureCipher`/`cipher` (WEB/MWEB/TVHTML5 some formats) needs JS signature transform before URL usable.
   - `OK` and `url` present but URL contains `n=` (TV_SAMSUNG, TVHTML5 itag18, TVHTML5_SIMPLY, Grayjay-decoded URLs) → needs n transform; raw n returned HTTP 403 in our probe; likely throttled/rejected otherwise. `hlsManifestUrl`/`dashManifestUrl` path can contain `/n/<challenge>/`.
   - `drmFamilies` non-empty → unsupported; TV may DRM all formats in some sessions (issue #12563).
   - GVS PO token required formats (WEB family, ANDROID/VR/IOS HTTPS; per policy) may be skipped/403 without token; `pot=` absent in all saved direct URLs because clients used were no-PO profiles.
   - Media 403/410/truncation from googlevideo (CDN) is a **different failure** from API bot-check; it can mean unsolved `n` (confirmed), expired URL, IP change, signature issue, or CDN transient. Vidi proxy retries same URL and currently reports generic playback errors.
4. **Request-rate/IP level**:
   - Vidi's worst case 6 `/player` + 2 homepages within ~hundreds of ms for one resolve (when one profile yields StaleSession/Transient; all-BotCheck is 3 POSTs + 1 homepage), plus yt-dlp fallback multiple requests, plus direct retry/Play All. This is scripted-looking. No HTTP 429 seen in saved fixtures, but docs 02/yt-dlp mention “This content isn't available, try again later” / up to 1 hour rate limit and 429/captcha; respect cooldowns.
   - Session TTL 300 s means frequent homepage GETs during long viewing (each resolve cache expired after 5 min); a 15–30 min jittered TTL reduces traffic and looks calmer.

### 4.3 Controlled live probe result (the only live request in this pass)

- **Time:** 2026-12-20 16:49 UTC.
- **Target:** saved, unexpired `TV_SAMSUNG` itag 18 URL from `/tmp/opencode/formats/responses/aqz-KE-bpKQ_TV_SAMSUNG.json` (issued ~13:12 UTC, `expire` ~19:12 UTC; URL contains `n=`, `sig`, `lsig`, `c=`TVHTML5, IP-bound to saved fixture session IP).
- **Request:** single `GET` with `Range: bytes=0-1`, HTTP/1.1, saved fixture's Tizen UA; no cookies/session/API call.
- **Result:** `HTTP/1.1 403 Forbidden`, `Content-Type: text/plain`, `Content-Length: 0`, `Server: gvs 1.0`, `Vary: Origin`, `Cross-Origin-Resource-Policy: cross-origin`, `X-Content-Type-Options: nosniff`.
- **Caveat:** If the machine's public IP changed since the fixture, IP binding alone could produce 403; the fixture was captured earlier the same day on the same machine, and the URL was unexpired. Either way, the probe **does not show raw-n TV_SAMSUNG URLs working in Vidi's no-JS path**. We did **not** make a second request to disambiguate IP binding (respecting the single-request constraint). Treat as **[V] 403 observed; [?] exact cause but strong evidence raw `n` is rejected**.

### 4.4 What deno/EJS is actually doing locally [V]

- yt-dlp detects deno 2.9.9 (min supported `(2,3,0)`), uses built-in `EJS` challenge provider with `yt_dlp_ejs` package scripts (`yt.solver.core.js` 23 KB, `yt.solver.deno.lib.js` vendored tiny lib, or cached npm) and runs deno `--ext=js --no-code-cache --no-prompt --no-remote --no-lock --node-modules-dir=none --no-config`.
- It solves `JsChallengeType.N` (URL `n` parameter transform) and `JsChallengeType.SIG` (signature cipher spec) by executing the downloaded YouTube player JS in deno and caching results in-process/disk; it also extracts `signatureTimestamp` regex from player JS when ytcfg lacks STS.
- It does **not** mint PO tokens (no BotGuard WAA `Create`/`GenerateIT`, no minter, no `serviceIntegrityDimensions.poToken`, no `pot` appended). `yt_dlp_plugins` absent → no PTP provider. `fetch_po_token` returns None; GVS-POT-required formats would be skipped, and TV_SAMSUNG/VISIONOS have default-no-PO policies so no token needed.
- With deno present, `js_runtime_available=True`, so yt-dlp defaults change from `visionos` to `tv_samsung,visionos`; that is the behavior difference most likely responsible for yt-dlp's default success where Vidi's no-JS profiles fail.

---

## 5. Viable pure-Rust strategies and alternatives

Hard constraints treated as non-negotiable: **no JS runtime, no JS player files/solver execution, no cookies/auth import, no PO-token plugins, no Piped/Invidious**. We can still use Chromium-mimicking HTTP headers, anonymous session cookies/cookies from responses, PREF/SOCS, visitor_id endpoint (if it proves useful), and yt-dlp as fallback (outside Vidi's direct pure-Rust path).

| # | Strategy | Effort | Expected impact | Risk / verdict |
|---|---|---|---|---|
| 1 | **yt-dlp/Grayjay request parity knobs for current no-JS profiles** (`RequestShape` toggles: omit key/id/cpn/referer/STS/body visitorData/context.user for yt-dlp shape; add timeZone/utcOffsetMinutes; optional Grayjay app UA/version 1.04/API-format-2/no client headers/no playbackContext) | Low | Medium–High (`[?]` unproven but directly tests H2; fixes obvious coherence mismatches) | **Do first.** Safe, testable offline. |
| 2 | **Cookies/session parity**: in-memory jar honoring Expires/Max-Age/Domain/Path, merge Set-Cookie from every response, seed `PREF=hl=en&tz=UTC` + `SOCS=CAI`, adopt responseContext.visitorData, TTL 15–30 min + jitter, single-flight, no 150 ms refresh loop | Low–Med | Medium (coherence, fewer homepage hits, avoids stale state) | **Do early.** Pure Rust/no JS, no privacy risk if memory-only. |
| 3 | **Optional watch-page warm-up** per resolve or on first bot-check: GET `/watch?v=<id>&bpctr=9999999999&has_verified=1` with session cookies/UA; parse ytcfg/cookies/visitorData and reuse; optionally `/next` only if needed | Med | Medium (`[?]`; mirrors yt-dlp and may reduce homepage-only scripted fingerprint) | **Pilot behind a flag/logging**, costs 1 GET per watched video; don't do both homepage+watch every time? Can cache session; watch page per video for fresh ytcfg/cookies. |
| 4 | **Grayjay VISIONOS variant** (clientName VISIONOS, version 1.04, app UA, `osVersion 26.6.0`, headers only Content-Type/UA/Api-Format-Version 2/Accept-Language, no client headers/Origin, no playbackContext, body visitorData+cpn) as second fingerprint after yt-dlp-shape VISIONOS | Low | Medium (`[?]`; docs fixture showed Grayjay variant botchecked same as VISIONOS once, but not exhaustive) | **Try as alternate**, one attempt per resolve; keyed separately from primary for cooldown. |
| 5 | **Typed classification + cooldown/budget**: detect BotCheck/LoginRequired/AgeGate/Captcha/RateLimited/NoFormats/NeedsJs/SabrOnly/Drm/ClientRejected/StaleSession/Transient; no refresh on BotCheck; stop on RateLimited/Auth/Unplayable; per-profile cooldown (e.g. 5 min after botcheck), global cooldown on repeated botcheck/429; max 3/4 `/player` POSTs per resolve; exponential jittered backoff not flat 150 ms | Med | High for avoiding amplification and surfacing useful errors; not a bypass by itself | **Do with #1.** Core resilience. |
| 6 | **Format eligibility filtering**: detect `n` in URLs/manifest paths and `signatureCipher`/`cipher`; skip such formats/profiles in pure-Rust direct; if all direct candidates need JS, return `NeedsJs` before proxy/mpv; keep only `n`-free usable URLs; distinguish SABR-only/DRM; preflight media Range 0-1 before mpv for selected formats (optional) | Med | High correctness (prevents 403-later confusion); necessary for any TV profile experiment | **Do with #5.** TV_SAMSUNG parsed but expected to yield NeedsJs until a solver exists. |
| 7 | **Client registry/rotation/health ordering**: keep VISIONOS 1.02, add Grayjay variant, IOS_PRODUCER, ANDROID_VR guarded last/disabled by default; include TV_SAMSUNG/TVHTML5_SIMPLY/TVHTML5 in registry as `direct_eligible=false` diagnostic entries so diagnostics show why; optional config/env override of direct order for experimentation; no random UA/client-number fuzzing | Med | Medium; avoids trying broken/low-quality profiles first; enables future clients without code sprawl | **Do with #1/#5.** |
| 8 | **Metadata path coherence**: reuse session visitor/cookies and current UA/clientVersion in `post()` list/search/browse; add shared circuit breaker/backoff; keep separate low-volume budgets | Low–Med | Medium lower risk, indirect effect on reputation; fixes stale Chrome/124 UA and separate WEB session | **Do after core direct fixes.** |
| 9 | **Use TV_SAMSUNG directly without n solver** | Low | **None / negative** — 403 media (confirmed one probe), and policy may require JS for signatures; no pure-Rust path | **Blocked** unless external JS solver allowed (constraint says no). |
| 10 | **Add TVHTML5_SIMPLY / TVHTML5 / MWEB / WEB / WEB_SAFARI / WEB_EMBEDDED / IOS / ANDROID as pure-Rust direct profiles** | Low each | Very low: SABR-only/PO required/cipher/`n`; `TVHTML5_SIMPLY` all URLs `n` + GVS PO policy required; `ANDROID` occasionally direct itag18 but mostly SABR; `WEB_EMBEDDED` needs embed page + JS + encryptedHostFlags; `IOS` HLS live only/PO required HLS pot after 30 s | **Likely blocked** for normal VOD; except `ANDROID` itag18 emergency (360p muxed) if direct URL present and n-free — low value, can remain optional diagnostic/emergency. |
| 11 | **Generate visitorData with `/youtubei/v1/visitor_id`** (Grayjay helper) | Low | Low/unknown; fresh visitor identity might occasionally flip a challenge (as fresh homepage did for IOS_PRODUCER), but rotating on failures looks bot-like and destroys coherence; endpoint untested locally | **Optional single retry after cooldown**, not automatic per-failure; needs controlled verification. Do not loop. |
| 12 | **`att/get` endpoint / attestation** | Med–High | Unknown/likely not usable; no local source evidence; `/att/get` appears to be web player attestation endpoint related to BotGuard/attestation challenge; needs browser/JS/attestation token; not present in yt-dlp/Grayjay main flow | **Speculative/likely blocked** under no-JS/no-token constraint. Do not send blindly. |
| 13 | **SABR/UMP client in Rust** | Very high | Could unlock WEB/ANDROID/TVHTML5 metadata, but UMP protocol + `videoPlaybackUstreamerConfig` + likely PO tokens/attestation; mpv/ffmpeg can't consume it; Grayjay has an implementation but JS/PO tokens involved | **Not viable near-term**; out of scope; mark informational. |
| 14 | **`/player` vs `/next`** | Low | `/next` gives metadata/initial data/possibly visitorData; does not provide streaming formats; some pages include playerOverlays; not a bypass for `/player`; `/next` may require visitor/cookies just like player | **Use only as optional warm-up/adopt visitorData**, not a substitute. |
| 15 | **UA/client-number rotation, forged `gl`, X-Forwarded-For, cookie import/SAPISIDHASH** | Low | Likely harmful/unstable; server validates client version/name/UA coherence; forged IP headers easily rejected; cookie auth changes path and still needs PO tokens for web GVS; violates user constraints | **Do not do** (except documented coherent Grayjay/yt-dlp versions; no random fuzzing; no forged headers). |
| 16 | **Piped/Invidious** | — | Explicitly excluded by hard constraint | Do not propose. |

### 5.1 What "ironclad" means within constraints

Within no-cookie/no-JS/no-PO/no-third-party, there is no way to force YouTube's server to stop challenging a client fingerprint, nor to convert TV_SAMSUNG/`n`-challenged URLs into playable media without implementing the player's `n` transform. The achievable robust design is:

1. Match the request shapes of the few clients known to yield **direct URLs without `n`** and **without required PO tokens**: `VISIONOS` (yt-dlp and Grayjay variants) and `IOS_PRODUCER`, plus guarded `ANDROID_VR` when it works.
2. Keep session state coherent (cookies/PREF/SOCS/visitorData/rotation/watch warm-up) and low-volume.
3. Detect non-usable OK responses accurately (`n`/cipher/SABR/DRM) instead of failing at media time.
4. Rotate only a small bounded number of profiles with cooldowns and backoff; stop on botcheck/rate-limit; never hammer.
5. Preserve yt-dlp fallback (which currently succeeds via its default `TV_SAMSUNG` + deno/n solver) and surface a clear bot-check message if both fail. Document that fallback requires yt-dlp ≥2026.08.19 + deno for best success; do not remove yt-dlp fallback.

This is honest “best achievable under constraints,” not a guarantee against future YouTube policy changes.

---

## 6. Concrete Rust implementation blueprint (proposals aligned to `src/innertube.rs`)

The sketches below are **[P]** design proposals; they do not modify source. Names follow existing `src/innertube.rs` (`ClientProfile`, `direct_client_context`, `fetch_player_data`, `parse_direct_stream`, `resolve_direct_stream`, `PlayerSession`, `ResolveErrorKind`).

### 6.1 Expand `ClientProfile` and registry

Current struct (`src/innertube.rs:96-135`) has only version/number/UA/style. Replace with a data-driven registry that records both yt-dlp and Grayjay shape knobs plus policy metadata for diagnostics:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ClientKey {
    VisionOsYtDlp,
    VisionOsGrayjay,
    IosProducer,
    AndroidVr,
    AndroidEmergency,
    TvSamsungDiagnostic,
    TvSimplyDiagnostic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestShape {
    YtDlp,
    Grayjay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaybackShape {
    None,
    Html5Only,
    Html5StsReferer,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ClientProfile {
    pub key: ClientKey,
    pub ytdlp_key: &'static str,
    pub client_name: &'static str,
    pub client_version: &'static str,
    pub client_number: &'static str,
    pub user_agent: &'static str,
    pub device_make: Option<&'static str>,
    pub device_model: Option<&'static str>,
    pub os_name: Option<&'static str>,
    pub os_version: Option<&'static str>,
    pub android_sdk: Option<u32>,
    pub platform: Option<&'static str>,
    request_shape: RequestShape,
    send_client_headers: bool,
    send_origin: bool,
    send_api_format_version: bool,
    send_visitor_header: bool,
    visitor_in_body: bool,
    context_user: bool,
    context_gl: Option<&'static str>,
    playback: PlaybackShape,
    pub require_js_player: bool,
    pub gvs_requires_po_token: bool,
    pub player_requests_po_token: bool,
    pub supports_cookies: bool,
    pub direct_eligible: bool,
}
```

Static profiles (values verified against yt-dlp/Grayjay source):

```rust
const VISIONOS_YTDLP: ClientProfile = ClientProfile {
    key: ClientKey::VisionOsYtDlp,
    ytdlp_key: "visionos",
    client_name: "VISIONOS",
    client_version: "1.02",
    client_number: "101",
    user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
    device_make: Some("Apple"),
    device_model: Some("RealityDevice17,1"),
    os_name: Some("visionOS"),
    os_version: Some("26.5.23O471"),
    android_sdk: None,
    platform: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    require_js_player: false,
    gvs_requires_po_token: false,
    player_requests_po_token: false,
    supports_cookies: false,
    direct_eligible: true,};

const VISIONOS_GRAYJAY: ClientProfile = ClientProfile {
    key: ClientKey::VisionOsGrayjay,
    ytdlp_key: "visionos_grayjay",
    client_name: "VISIONOS",
    client_version: "1.04",
    client_number: "101",
    user_agent: "com.google.visionos.youtube/1.04 (RealityDevice17,1; U; CPU visionOS 26_6_0 like Mac OS X; US) gzip",
    device_make: Some("Apple"),
    device_model: Some("RealityDevice17,1"),
    os_name: Some("visionOS"),
    os_version: Some("26.6.0"),
    android_sdk: None,
    platform: None,
    request_shape: RequestShape::Grayjay,
    send_client_headers: false,
    send_origin: false,
    send_api_format_version: true,
    send_visitor_header: false,
    visitor_in_body: true,
    context_user: true,
    context_gl: Some("US"),
    playback: PlaybackShape::None,
    require_js_player: false,
    gvs_requires_po_token: false,
    player_requests_po_token: false,
    supports_cookies: false,
    direct_eligible: true,};

const IOS_PRODUCER_PROFILE: ClientProfile = ClientProfile {
    key: ClientKey::IosProducer,
    ytdlp_key: "ios_producer",
    client_name: "IOS_PRODUCER",
    client_version: "0.147.945",
    client_number: "92",
    user_agent: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    device_make: Some("Apple"),
    device_model: Some("iPhone16,2"),
    os_name: Some("iPhone"),
    os_version: Some("18.3.2.22D82"),
    android_sdk: None,
    platform: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    require_js_player: false,
    gvs_requires_po_token: false,
    player_requests_po_token: false,
    supports_cookies: false,
    direct_eligible: true,};

const ANDROID_VR_PROFILE: ClientProfile = ClientProfile {
    key: ClientKey::AndroidVr,
    ytdlp_key: "android_vr",
    client_name: "ANDROID_VR",
    client_version: "1.65.10",
    client_number: "28",
    user_agent: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
    device_make: Some("Oculus"),
    device_model: Some("Quest 3"),
    os_name: Some("Android"),
    os_version: Some("12L"),
    android_sdk: Some(32),
    platform: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    require_js_player: false,
    gvs_requires_po_token: true,
    player_requests_po_token: true,
    supports_cookies: false,
    direct_eligible: true,};

const TV_SAMSUNG_DIAGNOSTIC: ClientProfile = ClientProfile {
    key: ClientKey::TvSamsungDiagnostic,
    ytdlp_key: "tv_samsung",
    client_name: "TVHTML5",
    client_version: "5.20260707",
    client_number: "7",
    user_agent: "Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1",
    device_make: Some("Samsung"),
    device_model: Some("UKS9800"),
    os_name: Some("Tizen"),
    os_version: Some("2.4.0"),
    android_sdk: None,
    platform: None,
    request_shape: RequestShape::YtDlp,
    send_client_headers: true,
    send_origin: true,
    send_api_format_version: false,
    send_visitor_header: true,
    visitor_in_body: false,
    context_user: false,
    context_gl: None,
    playback: PlaybackShape::Html5Only,
    require_js_player: true,
    gvs_requires_po_token: false,
    player_requests_po_token: false,
    supports_cookies: true,
    direct_eligible: false,};
```

Default pure-Rust rotation order proposal:

```rust
const DIRECT_PROFILES: &[&ClientProfile] = &[
    &VISIONOS_YTDLP,
    &VISIONOS_GRAYJAY,
    &IOS_PRODUCER_PROFILE,
    &ANDROID_VR_PROFILE,
];
```

Rationale/options:

- Put `VISIONOS_YTDLP` first (best quality + no `n`/POT, yt-dlp shape).
- Put `VISIONOS_GRAYJAY` second only if we want a second fingerprint; it costs another `/player` POST and some risk of looking like client-version probing, so cap total attempts.
- `IOS_PRODUCER` is lower quality (H.264/mp4a, typically ≤1080p) but proven to give direct URLs when VISIONOS bot-checks; good fallback.
- `ANDROID_VR` last and guarded: yt-dlp source warns 403/SABR/made-for-kids; keep it configurable/eligible only if `DIRECT_ELIGIBLE` stays true or behind env/config; track health.
- `TV_SAMSUNG_DIAGNOSTIC` and `TVHTML5_SIMPLY` should be in registry only as `direct_eligible=false` diagnostic entries (or hidden tests) because their `n` URLs are not directly playable; if future YouTube returns n-free TV formats, flipping `direct_eligible` plus parser check can enable them without new code.
- Keep `DirectStream` + parser policy: never select a format whose URL has `n=` / `/n/` or only `signatureCipher`/`cipher` unless an explicit JS solver exists.

### 6.2 Request body/header/URL builders

Keep pure functions so tests need no network:

```rust
fn direct_client_context(
    profile: &ClientProfile,
    visitor_data: &str,
    video_id: &str,
) -> Value
```

Build exact JSON according to `profile.request_shape`:

- Common client fields: `clientName`, `clientVersion`, `userAgent` (yt-dlp shape includes it; Grayjay VISIONOS context does **not** include `userAgent` but header has UA), device fields if Some, `hl: "en"` (Grayjay variant uses profile language), `timeZone:"UTC"`, `utcOffsetMinutes:0` for yt-dlp shape; `gl:"US"` only when `context_gl` Some or preserve existing current config if choosing explicit `VidiLegacy` temporarily.
- `visitorData` only if `profile.visitor_in_body`.
- `platform` if Some (Grayjay AndroidVR uses `MOBILE`); yt-dlp shape omits platform for its profiles.
- Context wrapper: add `"user": {"lockedSafetyMode": false}` only if `profile.context_user`; for Grayjay shape include `thirdParty` only in embed profiles (none in default list).
- `playbackContext`: `PlaybackShape::None` → omit; `Html5Only` → `{"contentPlaybackContext":{"html5Preference":"HTML5_PREF_WANTS"}}`; `Html5StsReferer` (legacy/Vidi shape or future TV) → include `signatureTimestamp: session.sts`, `referer: watch URL`. For yt-dlp shape, STS is **not** included for `require_js_player == false`; TV profile would use STS extracted from player JS (requires JS, not implemented).

```rust
struct PlayerRequest {
    url: String,
    headers: Vec<(&'static str, String)>,
    body: Value,
}

fn player_request_url(profile: &ClientProfile, session: &PlayerSession, video_id: &str) -> String {
    match profile.request_shape {
        RequestShape::YtDlp => "https://www.youtube.com/youtubei/v1/player?prettyPrint=false".to_string(),
        RequestShape::Grayjay => format!(
            "https://www.youtube.com/youtubei/v1/player?key={}&prettyPrint=false&t={}&id={}",
            session.api_key,
            grayjay_t_nonce(),
            video_id
        ),
    }
}

fn player_request_body(
    profile: &ClientProfile,
    session: &PlayerSession,
    video_id: &str,
    cpn: Option<&str>,
) -> Value
```

Header builder:

```rust
fn player_request_headers(
    profile: &ClientProfile,
    session: &PlayerSession,
    cookie_header: &str,
) -> Vec<(&'static str, String)>
```

Rules:

- Always: `Content-Type: application/json`, `User-Agent: profile.user_agent`, and `Cookie: cookie_header` if non-empty.
- YtDlp shape: `Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8`, `Accept-Language: en-us,en;q=0.5`, `Sec-Fetch-Mode: navigate` (matching `std_headers`), `X-YouTube-Client-Name: profile.client_number`, `X-YouTube-Client-Version: profile.client_version`, `Origin: https://www.youtube.com`, `X-Goog-Visitor-Id: session.visitor_data`. No `X-Goog-Api-Format-Version`.
- Grayjay shape: `Accept-Language: en-US, en;q=0.9`; if `send_api_format_version` add `X-Goog-Api-Format-Version: 2`; if `send_client_headers` add client name/version; if `send_origin` add Origin; if `send_visitor_header` add `X-Goog-Visitor-Id`. Grayjay's VISIONOS helper sends no visitor header (body has visitorData), so `VISIONOS_GRAYJAY` has `send_visitor_header: false`; `IOS_PRODUCER`/`TV_SAMSUNG` Grayjay helpers send true.
- Never log header values that are session identifiers; tests assert header names/presence and redacted values.

Cookie jar/session:

```rust
#[derive(Clone, Debug, Default)]
pub(crate) struct CookieJar {
    entries: std::collections::BTreeMap<String, CookieEntry>,
}

#[derive(Clone, Debug)]
struct CookieEntry {
    name: String,
    value: String,
    expires: Option<std::time::SystemTime>,
    domain: String,
    path: String,
}

impl CookieJar {
    fn seed_yt_dlp_defaults(&mut self) { /* PREF=hl=en&tz=UTC; SOCS=CAI */ }
    fn merge_set_cookie_headers(&mut self, headers: &reqwest::header::HeaderMap) -> usize { /* parse attributes, expire, deletion */ }
    fn header_value(&self, now: SystemTime) -> String { /* deterministic, bounded ~4 KiB */ }
    fn has_pref_socs(&self) -> bool;
}
```

`PlayerSession` extension:

```rust
struct PlayerSession {
    api_key: String,
    visitor_data: String,
    sts: u64,
    cookies: CookieJar,
    fetched: Instant,
    generation: u64,
    logged_out: Option<bool>,
}
```

Session bootstrap changes:

- `fetch_player_session()`: seed jar with `PREF=hl=en&tz=UTC` and `SOCS=CAI`; GET homepage with Chrome/131 UA, `Accept: text/html,...` , `Accept-Language: en-US,en;q=0.9`, `Cookie` from jar; parse Set-Cookie into jar (drop empty/expired, last-write-wins by name/domain/path); keep `visitor_data` and STS; optionally store `PLAYER_JS_URL` for diagnostics only (do not fetch/execute).
- Optional `fetch_watch_session(video_id)` behind `cfg!(...)`/internal flag for experiment: GET `https://www.youtube.com/watch?v={video_id}&bpctr=9999999999&has_verified=1` with same UA/cookies; merge Set-Cookie; parse ytcfg; prefer watch ytcfg's visitorData/STS if present; merge old jar with response cookies. **Do not** fetch `/next` unless needed for metadata; if used, send context from watch ytcfg and parse response.visitorData.
- On every `/player` response, before consuming JSON, capture `Set-Cookie` headers into jar and inspect `responseContext.visitorData` (if non-empty and changed, adopt atomically). Ignore `responseContext.mainAppWebResponseContext.loggedOut` except diagnostics (anonymous).
- `SESSION_TTL = 900..1800s` with jitter; single-flight; on `StaleSession` refresh once; never refresh on BotCheck/RateLimited/Auth/Unplayable.

### 6.3 Bot-check/error classification and format eligibility

Extend `ResolveErrorKind`:

```rust
pub(crate) enum ResolveErrorKind {
    BotCheck,
    LoginRequired,
    AgeGate,
    Unplayable,
    RateLimited,
    Captcha,
    NoFormats,
    NeedsJs,
    SabrOnly,
    Drm,
    ClientRejected,
    StaleSession,
    Transient,
}
```

Add pure classification helpers:

```rust
fn playability_reason_text(data: &Value) -> Option<String>
fn classify_playability(data: &Value) -> Option<ResolveError>
fn classify_http_failure(status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> ResolveError
fn url_has_n_challenge(url: &str) -> bool
fn format_requires_js(format: &Value) -> bool
fn classify_direct_formats(adaptive: &[Value], muxed: &[Value], limit: Option<u64>) -> FormatSelection
```

Behavior details:

- `playability_reason_text`: first top-level `playabilityStatus.reason`; else `errorScreen.playerErrorMessageRenderer.reason`/`subreason` `simpleText`/`runs[].text`; else `errorScreen.playerInterstitialRenderer.content.interstitialViewModel` title/description; else `errorCode`/`errorScreen` fallback.
- BotCheck: status `LOGIN_REQUIRED` and normalized lower text contains `"not a bot"` (handles U+2019 and `'`), or `errorScreen.playerInterstitialRenderer` description mentions community/protect; `playerCaptchaViewModel` → Captcha; `"This content isn't available, try again later"` or HTTP 429 → RateLimited; `LOGIN_REQUIRED` with `"Please sign in"` → LoginRequired (community gate); age keywords/`desktopLegacyAgeGateReason`/AGE_* → AgeGate; `UNPLAYABLE`/`ERROR`/other → Unplayable; `LIVE_STREAM_OFFLINE` → separate? Could add `LiveOffline`.
- HTTP failure classification: 429 → RateLimited; 401/403 with JSON error `PERMISSION_DENIED`/caller does not have permission → ClientRejected not StaleSession (current Vidi maps all 403 to StaleSession and refreshes!). 5xx → Transient (current maps to ClientRejected). Parse `Retry-After` for 429/503.
- `url_has_n_challenge`: parse query with URL crate or manual query split, detect non-empty `n` parameter; also detect path segment `/n/<...>/` for HLS/DASH manifests (`yt-dlp` `get_manifest_n_challenge` pattern). Also detect `signatureCipher`/`cipher` fields and `format.url` absent.
- `format_requires_js`: `url_has_n_challenge(url) || has non-empty signatureCipher/cipher || url absent && cipher present`. `parse_direct_stream` should skip/annotate these formats; if a response has `OK` and direct formats but all require JS, return `ResolveErrorKind::NeedsJs` (with counts) instead of returning a URL that yields 403. If no direct formats but `serverAbrStreamingUrl` present → `SabrOnly`; if `drmFamilies` all → `Drm`; if only manifest with `/n/` path → `NeedsJs`; if manifest without n challenge (e.g. VISIONOS HLS) allow passthrough as current.
- Do not treat `NoFormats` as retryable on same client; rotate to next eligible profile once, then stop/fallback.

`parse_direct_stream` signature can stay (`data, quality, user_agent`), but it needs an internal `parse_direct_stream_detailed` returning `ParsedStream`/`ResolveError`; unit tests assert error kinds. Add check `videoDetails.videoId` mismatch in resolver (already does) and missing/empty `streamingData` name.

### 6.4 Resolver flow, budgets, cooldowns

Proposed `resolve_direct_stream` state machine:

```rust
const MAX_PLAYER_POSTS_PER_RESOLVE: usize = 3;
const MAX_SESSION_REFRESHES: usize = 1;
const BOTCHECK_PROFILE_COOLDOWN: Duration = Duration::from_secs(300);
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60 * 60);

struct ResolveBudget {
    player_posts: usize,
    session_refreshes: usize,
}

static PROFILE_COOLDOWNS: OnceLock<tokio::sync::Mutex<HashMap<ClientKey, Instant>>> = OnceLock::new();
```

Algorithm:

1. Validate `video_id`; check global rate-limit/bot-check cooldown (if not expired return classified error without network? For botcheck maybe allow user-triggered after cooldown; at least skip recently cooldowned profiles).
2. Get cached session (single-flight; if expired/fetch error handle transient with one jittered retry, not 150 ms).
3. Build candidate list from `DIRECT_PROFILES`: filter `direct_eligible`, skip profiles in cooldown, cap `MAX_PLAYER_POSTS_PER_RESOLVE` (e.g., 3). Order as registry.
4. For each candidate:
   - build `PlayerRequest` for shape; send POST; measure latency (diagnostics).
   - merge response cookies/visitorData; classify HTTP/JSON/playability/formats.
   - On `Ok(stream)` return.
   - On `NeedsJs`/`SabrOnly`/`NoFormats`/`Drm`/`Unplayable`/`ClientRejected`: note classification; if player-specific not auth/rate, move to next candidate (no sleep).
   - On `BotCheck`: record profile cooldown (and optional `(clientName, video)` if desired); do **not** refresh session; move to next candidate only while budget allows; if all profiles botcheck, return last BotCheck with informative message; do not schedule second pass.
   - On `StaleSession`: if session refreshes <1 and budget allows, mark need refresh after trying remaining? Suggested: stop profile loop, refresh once with 250 ms + jitter, reset candidate attempt count down to 1 retry (not full 3× again; at most one alternate after refresh) to keep max ≤3–4 POSTs.
   - On `Transient`: bounded retry of same profile only (e.g., max 1 with 250–500 ms + jitter) if budget; else next/return.
   - On `RateLimited`: record global cooldown from Retry-After or 1 h for “try again later”; stop immediately (no other profiles, no fallback auto-loop? App layer decides; yt-dlp fallback may still be tried by watch_video but should respect global cooldown/circuit breaker; at minimum direct path stops).
   - On `LoginRequired`/`AgeGate`/`Captcha`/`Unplayable` (non-client-specific): stop; do not try other profiles for auth/age/geo/private/members; client-specific made-for-kids/UNPLAYABLE on VISIONOS/ANDROID_VR can try `IOS_PRODUCER` once (and maybe don't retry embed without JS).
5. Before returning any `DirectStream`, optionally preflight selected URLs? If `parse_direct_stream` already rejects `n`/cipher, preflight is extra defense for CDN 403; coordinate with `stream_proxy.rs` (probe first range in `StreamProxy::start` even when contentLength present; or resolver performs 1-byte Range HEAD for selected format and on 403 tries next profile once). Keep this optional/low-priority relative to request parity; note media 403 may be transient CDN.

Also adjust `watch_video` fallback behavior in docs/comments? Out of innertube scope but note: current fallback attempts `["", "visionos,web", "web"]` even after BotCheck because condition skips permanent break for botcheck logs; decide whether to keep first unpinned default attempt (which is what lets yt-dlp + deno succeed today) while avoiding redundant pinned attempts after a botcheck. At minimum preserve default yt-dlp fallback behavior (do not break current success) and surface both direct and fallback errors.

### 6.5 Diagnostic logging (redacted, opt-in)

Add a small helper (no new dependency):

```rust
fn trace_enabled() -> bool { std::env::var_os("VIDI_YT_TRACE").is_some() }

fn log_player_outcome(
    profile: &ClientProfile,
    request: &PlayerRequest,
    status: Option<u16>,
    data: Option<&Value>,
    error: Option<&ResolveError>,
) {
    if !trace_enabled() { return; }
    let p = data.and_then(|d| d.get("playabilityStatus"));
    let sd = data.and_then(|d| d.get("streamingData"));
    let adaptive = sd.and_then(|s| s.get("adaptiveFormats")).and_then(Value::as_array).map_or(0, Vec::len);
    let muxed = sd.and_then(|s| s.get("formats")).and_then(Value::as_array).map_or(0, Vec::len);
    // emit to stderr/eprintln: profile key, shape, http status, playability status/reason-kinds,
    // format counts, direct/cipher/n/sabr/drm/hls/dash booleans, status category, session age,
    // response visitor changed bool, cookie names only, request query keys only.
}
```

Never log: API key, visitorData value, cookie values, PO tokens, Authorization, signed media URLs, full request/response bodies. Log reason text safely (sanitize control characters; truncate) or only classification. Include a `PLAYER_TRACE` schema in tests with fixture redaction.

### 6.6 Unit tests and fixtures

All offline; place sanitized fixtures either inline `json!` (current style) or under `tests/fixtures/youtube/` as proposed (no signed URLs/secrets; replace URLs with short synthetic strings or only path/query-key forms). Suggested tests:

| Test name | What it verifies |
|---|---|
| `client_registry_matches_yt_dlp_pins` | Each direct profile's clientName/version/number/UA/device/policy matches expected constants from §2; `direct_eligible` false for `n`-requiring TV entries. |
| `player_request_url_matches_yt_dlp_shape` | `VISIONOS_YTDLP` URL == `https://www.youtube.com/youtubei/v1/player?prettyPrint=false` (no key/id); Grayjay variant contains `t=`/`id=`/`key=` and correct host; no `pp`/`params` unless configured. |
| `player_body_yt_dlp_shape` | For `VISIONOS_YTDLP`: exactly keys `videoId,context,playbackContext,contentCheckOk,racyCheckOk`; no `cpn`, no `referer`, no STS, no body visitorData, no `user`; context has `timeZone:"UTC"`, `utcOffsetMinutes:0`, no `gl`; contentPlaybackContext only `html5Preference`. Same for IOS_PRODUCER/ANDROID_VR. |
| `player_body_grayjay_variant_shape` | `VISIONOS_GRAYJAY` has version 1.04/app UA, no client headers/Origin, API format version 2, no playbackContext, body visitorData/cpn/user, `gl:"US"`. |
| `player_headers_pref_socs_and_origin` | Yt-dlp shape sends PREF=hl=en&tz=UTC + SOCS=CAI cookies; X-Goog-Visitor-Id; Origin; client headers; no X-Goog-Api-Format-Version; Grayjay variant as configured. |
| `cookie_jar_parses_attributes_and_expiry` | Set-Cookie with Expires=`Mon, 25-Mar-2024` / Max-Age=0 dropped; empty value dropped; PREF/SOCS preserved; two responses last-write-wins by name/domain/path; execution time injected so no clock flake. |
| `session_adopts_visitor_rotation` | Synthetic player response with `responseContext.visitorData` updates snapshot; response without it retains existing; cookies header from response merges. |
| `parse_playability_botcheck_curly_and_straight_apostrophe` | Both `you’re` and `you're` and errorScreen PEMR/interstitial variants classify as BotCheck; captcha errorScreen → Captcha; `"try again later"` → RateLimited; `"Please sign in"` → LoginRequired; age → AgeGate; geo/private/members reasons mapped appropriately. |
| `parse_direct_stream_rejects_n_and_cipher` | `OK` fixture with VISIONOS-like URLs → Ok; TV_SAMSUNG-like fixture with `&n=` on all direct URLs → `Err(NeedsJs)` not Ok; `signatureCipher`-only → NeedsJs/NoFormats; SABR-only (`serverAbrStreamingUrl`, no URLs) → SabrOnly; DRM-only → Drm; HLS `/n/.../` path → NeedsJs; muxed-only fallback still works. |
| `resolve_budget_stops_after_botcheck_and_cooldown` | Inject test transport/mock (abstract `fetch_player_data` behind `trait PlayerTransport` or pure `plan_next_profile(error, state)` helper) — all BotCheck makes ≤3 POSTs, no session refresh, records cooldown; second resolve within cooldown skips cooled profile; RateLimited stops after 1 POST; Transient refreshes once only; 403 JSON permission error does not trigger full second pass. |
| `parse_http_failure_classification` | 429→RateLimited + Retry-After; 401/403 permission JSON→ClientRejected; 5xx→Transient; 200 invalid JSON→Transient; no URL leaks in error strings. |
| `watch_video_fallback_budget` | Existing behavior tests still pass; with mocked failures, botcheck direct error is surfaced and default yt-dlp attempt remains first for fallback. |
| `trace_redaction` | Captured trace line contains profile/status/format counts, not visitor/cookie/key/url values. |

If avoiding external fixture files, encode sanitized fixture JSON in test functions (like current `direct_stream_*` tests at `src/innertube.rs:1659-2020`). If adding files, strip signed URLs and replace with `https://example.invalid/...` while preserving query keys (`n`, `sig`, `lsig`, `pot`, `c=`) for detection tests.

---

## 7. Ranked action plan and effort/impact

| Rank | Action | Effort | Impact | Touchpoints / tests |
|---|---|---|---|---|
| 1 | Add `RequestShape` parity knobs; make current no-JS profiles send yt-dlp-shaped requests (no key/id/cpn/referer/STS/body visitorData/context.user, add timeZone/utcOffsetMinutes, yt-dlp headers) and keep legacy shape as A/B/internal fallback | Low | High (fixes coherence mismatches; tests H2) | `src/innertube.rs` structs/builders/tests; no config change needed initially |
| 2 | Cookie jar + PREF/SOCS + response cookie/visitor merge + TTL 15–30 min jitter + single-flight; never refresh on BotCheck | Low–Med | High/Med (coherence, lower request rate) | `PlayerSession`, `CookieJar`, `fetch_player_session`, `fetch_player_data`, tests |
| 3 | Typed playability/HTTP classification + botcheck/rate-limit cooldowns + request budget + remove 150 ms full-profile retry; classify NeedsJs/SabrOnly/Drm | Med | High (no amplification, correct UX/fallback) | `ResolveErrorKind`, `parse_direct_stream`, `fetch_player_data`, `resolve_direct_stream`, tests |
| 4 | `n`/signature candidate detection; never hand `n=` URLs to proxy; add `ANDROID_VR` last/guarded; add registry diagnostic entries for TV profiles | Low–Med | High correctness (prevents 403 media confusion) | `src/innertube.rs`, tests with saved-like synthetic fixtures |
| 5 | Add Grayjay `VISIONOS` 1.04 variant and shape as second direct candidate; A/B observe success rates over time (no rapid live probing) | Low | Med (`[?]`) | `ClientProfile`, tests |
| 6 | Optional watch-page warm-up (and optional `/next` only if needed) + adopt cookies/visitorData; measure request budget | Med | Med (`[?]`) | `fetch_player_session` / new `warm_watch_session`, tests/mocks |
| 7 | Reuse session/visitor/cookies & current UA in `post()` list metadata; add shared rate-limit cooldown/circuit breaker | Low–Med | Med (reputation coherence) | `post()`, `http_client()` UA, session cache, tests |
| 8 | Preflight selected media via Range 0-1 before mpv / proxy first-chunk validation; distinguish media 403 | Med | Med (UX/avoid mpv failure) | `stream_proxy.rs`, `events/actions.rs`, tests (doc 06 overlap) |
| 9 | Document yt-dlp fallback requirement & retain default fallback; update README botcheck wording (not “video itself is problem”; mention yt-dlp fallback/deno default behavior) | Low | Med (user expectations) | README, docs (future source task; not this doc) |
| 10 | Evaluate post-botcheck single visitor refresh via `visitor_id` endpoint only if controlled test shows benefit; never loop | Med | Low/unknown | Controlled probe/fixture, config/flag |
| 11 | Verify/consider `TVHTML5_SIMPLY`/`TV_SAMSUNG` only if future responses are n-free or if external JS solver allowed (constraint says no) | — | Low/blocked | Keep diagnostic only |
| 12 | SABR/UMP Rust implementation | Very high | Potentially high but outside near-term constraints | Separate research project |

### 7.1 Open questions / verification checklist

- [ ] Does matching yt-dlp shape alone (H2) flip any currently bot-checked VISIONOS/AndroidVR/IOS_PRODUCER request? Needs a small controlled A/B with a saved session and limited requests; not required to implement safe parity fixes first.
- [ ] Does the Grayjay VISIONOS 1.04 app variant succeed where yt-dlp 1.02 fails (or vice versa) on the same video/session? Existing fixture showed both failed together once; needs future observation.
- [ ] Does adding watch-page warm-up reduce bot checks or only add requests? Test with diagnostics; avoid per-profile warming.
- [ ] Does `PREF=hl=en&tz=UTC` vs `gl=US` / `SOCS=CAI` affect results on this IP/region? Local probes are outside EU consent wall; keep SOCS=CAI for compatibility.
- [ ] Can `TV_SAMSUNG`/`TVHTML5_SIMPLY` ever return direct URLs without `n=` for some videos/sessions? Current saved fixtures say no; parser should reject if `n` appears.
- [ ] Does HTTP 403 on raw-`n` TV_SAMSUNG hold on a fresh fixture/current IP? Single probe observed 403; do not repeat live probes casually.
- [ ] When YouTube next changes `INNERTUBE_CLIENTS`, re-check `_base.py` client versions/PO policies and update registry; keep direct profiles pinned and testable.
- [ ] Consider resetting per-profile cooldowns on process restart only; no persistence needed initially (prevents stale negative state).

---

## Appendix A — Saved local fixture inventory used (no secrets reproduced)

| Path | Contents / use |
|---|---|
| `/tmp/opencode/clients/home.html`, `home.headers` | 2026-12-20 13:11 UTC homepage ytcfg/cookies/experiment flags; `STS=20802001`, `PLAYER_JS_URL=/s/player/32ecd6ef/player_es6_tcl.vflset/en_US/base.js`, 85 ytcfg keys, visitorData ~458 chars, cookies `__Secure-YNID`, `GPS`, `YSC`, `__Secure-ROLLOUT_TOKEN`, empty expired `__Secure-YEC`, `VISITOR_INFO1_LIVE`, `VISITOR_PRIVACY_METADATA`. |
| `/tmp/opencode/clients/summary-YE7VzlLtp-4.json`, `player-*.json` | Earlier 14-profile probe: only TVHTML5_SIMPLY/MWEB OK; 11 botchecks; embed 403/unavailable. |
| `/tmp/opencode/auth/home.headers`, `home2.headers`, `home-summary.json`, `player-*/video-*.json`, `*recheck*.json` | 13:11–13:14 sessions/video matrix (dQw4w9WgXcQ, jNQXAC9IVRw, 9bZkp7q19f0), fresh-session flip of IOS_PRODUCER, TVHTML5/ANDROID/ANDROID_VR OK on jNQX, docs 02 media 206 checks. |
| `/tmp/opencode/formats/responses/*` | 13:11–13:13 `aqz-KE-bpKQ`, `dQw4w9WgXcQ`, `hUYP14z7zOQ` per-client responses: VISIONOS 32 direct no-n, TV_SAMSUNG 42 direct all-n, TVHTML5 1 direct n, ANDROID/WEB SABR-only, botchecks, etc. |
| `/tmp/opencode/parity/` | Earlier docs 03/04/06/07 fixtures including live/VISIONOS/IOS_PRODUCER; no new claims beyond docs. |
| `/tmp/opencode/it-clients/home-summary.json` | Local extraction of saved homepage flags (966 flags; selected PO/antiscraping/attestation flags). |
| `/tmp/opencode/it-clients/client_matrix.json` | Local normalized dump of installed yt-dlp `INNERTUBE_CLIENTS` (values used in §2 tables). |
| `/tmp/opencode/it-clients/tv_samsung_n_raw.headers` | Response headers of the one controlled live Range probe (403; no URL). |
| `/tmp/opencode/grayjay-youtube/YoutubeScript.js`, `YoutubeConfig.json` | Grayjay client constants/helpers, visitor_id helper, raw-n solver/POT flow reference. |

## Appendix B — Local source map for implementation/re-check

| Path | Relevant areas |
|---|---|
| `src/innertube.rs` | `DIRECT_WEB_UA`/profile constants 33-135; `extract_ytcfg` 200-238; `collect_cookies` 240-257; `random_cpn` 259-275; `PlayerSession`/cache 277-318; `fetch_player_session` 320-371; `parse_direct_stream` 527-613; `direct_client_context` 615-655; `fetch_player_data` 657-722; `manifest_direct_stream` 724-758; `resolve_direct_stream` 760-843; `post` 844-858; unit tests 1659+. |
| `src/stream_proxy.rs` | `probe_source` 193-238; `source_for` 240-262; `StreamProxy::start` 264+; upstream request/headers/Range handling 557-710. |
| `src/player.rs` | `YTDLP_CLIENTS`/fallback 1080-1082; ytdlp/mpv arg builders 1110-1180; failure lists/classifier 1285-1323. |
| `src/events/actions.rs` | `watch_video` direct + yt-dlp fallback attempts 133-247. |
| `src/config.rs` | `ytdlp_client` default empty 19,43; config template comment 606. |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py` | PO dataclasses/policies 33-94; `INNERTUBE_CLIENTS` 97-432; defaults/build 454-482; cookie/consent/PREF 704-721; auth headers 806-1028; `_download_ytcfg` 1042-1086; `_extract_response` 1334-1398. |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_video.py` | defaults 144-150; player JS variant/STS 1884-2353; cpn 2354-2362; `_generate_player_context` 2780-2803; PO token fetch 2850-2950; `_is_agegated`/`_is_gated_community` 2986-3013; `_extract_player_response` 3015-3062; `_get_requested_clients` 3070-3121; `_extract_player_responses` 3129-3336; format extraction/n-sig 3370-3910; `_download_initial_webpage` 3963-4010; `_initial_extract` 4068-4090; error/reason handling 4200-4247. |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/jsc/` | director/provider; builtins `deno.py`/`ejs.py`/`node.py`/`bun.py`/`quickjs.py`; vendor solver hashes; EJS is N/SIG only. |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/pot/` | provider API/director/cache; built-in WebPo cache spec and `WEBPO_CLIENTS`; no provider plugin installed here. |
| `/usr/lib/python3.14/site-packages/yt_dlp/utils/networking.py` | `std_headers` default `Accept`/`Accept-Language`/`Sec-Fetch-Mode`. |
| `/usr/lib/python3.14/site-packages/yt_dlp_ejs` | EJS package 0.9.0; no BotGuard/WAAPO implementation. |
| `/tmp/opencode/grayjay-youtube/YoutubeScript.js` | client constants ~120-275; init/home/client config ~500-660, 1207-1260; player helpers 8019-8625; getVisitorId 8639-8670; primary getPlayerData ~2745-2820; TVHTML5_SIMPLY_EMBED helper 8586-8625; BotGuard/WAA ~13930-14180. |
