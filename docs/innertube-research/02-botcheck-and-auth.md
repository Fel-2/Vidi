# Bot checks, client policies, sessions, and auth (InnerTube research)

Status: research/documentation only. No source code or git state was changed.
Date of research: 2026-12-20 (UTC).
Vidi revision: `e937a4b` (`Release v0.6.11`, `version = "0.6.11"`).
Reference tooling on this machine: yt-dlp `2026.12.12` (`/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/`), Grayjay YouTube plugin clone at `/tmp/opencode/grayjay-youtube/` (`YoutubeConfig.json` version 383, `YoutubeScript.js`).
Raw probe artifacts: `/tmp/opencode/auth/` (do not commit; they contain session/cookie response data).
No real cookies, PO tokens, API keys, or visitorData values are reproduced in this document.

---

## 1. Summary of findings and recommendations

1. **`LOGIN_REQUIRED: Sign in to confirm you're not a bot` is not a single global "IP banned" flag.** On 2026-12-20 the same IP and same homepage session got `OK` for `dQw4w9WgXcQ` and `9bZkp7q19f0` on `VISIONOS` while `jNQXAC9IVRw` returned `LOGIN_REQUIRED` for `VISIONOS`, `IOS_PRODUCER`, and `TVHTML5_SAMSUNG`. Other clients (`TVHTML5`, `ANDROID`, `ANDROID_VR`) still got `OK` for that same video. A fresh homepage session changed `IOS_PRODUCER` from challenged to `OK` while `VISIONOS` stayed challenged. The challenge is **client profile × visitor/session × video/experiment × IP/reputation × request pattern** dependent.
2. **Vidi's current 3×2 retry is too aggressive and misclassifies permanence.** `resolve_direct_stream()` makes up to **6 player POSTs and 2–3 homepage GETs** with only a 150 ms sleep between outer attempts, refreshes the session/homepage on every attempt, and does not stop on `LOGIN_REQUIRED`. A failed direct resolve is silently discarded before the yt-dlp fallback, so the user often never sees the real direct error.
3. **Keep the token-less, no-JS design, but add a typed error classification and backoff.** Vidi's `VISIONOS` and `IOS_PRODUCER` profiles need neither a PO token nor a JS player in yt-dlp's policy table, and their URLs worked directly (HTTP 206 Range responses, no `pot` parameter) in testing. Add `ANDROID_VR` only as an optional guarded fallback candidate: it worked token-less in testing and is the broadest token-less fallback, but yt-dlp's notes warn that its experiment/policy state changes and made-for-kids videos are unavailable on it.
4. **Do not rotate visitorData on every failure.** Rapidly forcing a fresh homepage visitor session looks less like a normal user, burns visitor identity state, and multiplies requests before yt-dlp is even tried. Reuse one session, refresh once only when the session is genuinely invalid or after a deliberate cooldown, and serialize/refresh single-flight.
5. **Cookies are not a substitute for proof-of-origin/PO tokens.** Cookies authenticate an account; BotGuard/DroidGuard/iOSGuard PO tokens attest the client and are bound to visitorData/DataSyncId/videoId. Imported cookies can sometimes clear sign-in/age/member gates and occasionally help with bot-check/CAPTCHA soft blocks when fresh and from the same IP/UA, but they also introduce rotation, account-flag, and privacy risk. Vidi should keep anonymous direct playback as the default and make any cookie use an explicit, opt-in yt-dlp fallback - not a requirement of the direct path.
6. **Rate-limit-friendly defaults:** one homepage session reused for 15–30 minutes (current TTL is 5 minutes), at most one alternate client per failed resolve, no immediate session churn, exponential backoff with full jitter, honor `Retry-After`, and treat `This content isn't available, try again later` as a rate-limit signal (yt-dlp says up to an hour). Do not treat bot check as a permanent "video unavailable" verdict in the UI; it is a temporary refusal of that request fingerprint that may later succeed or succeed on another client.

---

## 2. Evidence collected on 2026-12-20

### 2.1 Method and request budget

To avoid hammering YouTube, I reused two homepage sessions and spaced the player requests (approximately 1.2–2 s apart), sent only `player` probes (no media downloads beyond a Range 0-0 probe), and stopped after a small matrix. No HTTP 429 or CAPTCHA response was observed. The `/tmp/opencode/auth/` directory holds the exact response JSON and probe scripts so results can be audited without re-probing.

Commands used (values/headers redacted in this document):

```sh
date -u +%FT%TZ
# 2026-12-20T13:11:58Z

curl -sS --http1.1 --compressed -D /tmp/opencode/auth/home.headers \
  -o /tmp/opencode/auth/home.html \
  -A 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36' \
  -H 'Accept-Language: en-US' -H 'Cookie: PREF=hl=en&gl=US' \
  'https://www.youtube.com/'

# Second independent session at 2026-12-20T13:13:31Z (same command, home2.*)

python3 /tmp/opencode/auth/probe.py vidi dQw4w9WgXcQ 1.0
python3 /tmp/opencode/auth/probe.py vidi jNQXAC9IVRw 1.2
python3 /tmp/opencode/auth/probe.py clients dQw4w9WgXcQ \
  TVHTML5,WEB,ANDROID,IOS,ANDROID_VR,MWEB 1.5

# Fresh-session checks on jNQXAC9IVRw using home2 session
# Single-client yt-dlp check:
timeout 45 yt-dlp --simulate --no-warnings --no-playlist \
  --extractor-args 'youtube:player_client=visionos' \
  --print '%(id)s %(title)s %(format_id)s' \
  'https://www.youtube.com/watch?v=jNQXAC9IVRw'
# exit=1:
# ERROR: [youtube] jNQXAC9IVRw: Sign in to confirm you’re not a bot.
# This helps protect our community. Use --cookies-from-browser or --cookies
# for the authentication. ...
```

Local environment facts:

- `yt-dlp --version` → `2026.12.12`.
- `/usr/lib/python3.14/site-packages/yt_dlp_plugins` is absent: no PO-token provider plugin is installed on this machine.
- Grayjay clone `YoutubeConfig.json` version `383`, script timestamp 2026-12-20 12:40 local.
- Vidi's direct profiles match yt-dlp's current `VISIONOS` (`1.02`, client number `101`) and `IOS_PRODUCER` (`0.147.945`, client number `92`) entries, but Vidi's generic WEB `CLIENT_VERSION` constant is `2.20250520.01.00` while the 2026-12-20 homepage advertised `2.20261217.11.00`.

### 2.2 Homepage session observations (2026-12-20 13:11:58Z)

`ytcfg` parsed from the homepage (values redacted):

| Field | Observation |
|---|---|
| API key | Present, 39 characters |
| `STS` | `20802001` |
| `VISITOR_DATA` | Present, URL-encoded (`%3D` form), 450 chars in session 1, 456 in session 2 |
| `EOM_VISITOR_DATA` | Absent |
| `LOGGED_IN` | `false` |
| `INNERTUBE_CLIENT_NAME` / version | `WEB` / `2.20261217.11.00` |
| `PLAYER_JS_URL` | `/s/player/32ecd6ef/player_es6_tcl.vflset/en_US/base.js` |
| Experiment flags in `WEB_PLAYER_CONTEXT_CONFIGS` | `html5_generate_content_po_token=true` and `html5_generate_session_po_token=true` |

Set-Cookie headers returned by `https://www.youtube.com/` (names/attributes only):

| Cookie name | Observed expiry/attributes | Notes |
|---|---|---|
| `__Secure-YNID` | expires 2027-06-18 (~180 days); `Secure; HttpOnly; SameSite=None; Partitioned` | Long-lived secure identity/rollout-related cookie; preserve with the session |
| `GPS` | expires 2026-12-20 13:41:58Z (~30 min) | Short-lived visit cookie |
| `YSC` | session cookie (no expiry); `Secure; HttpOnly; SameSite=None; Partitioned` | Per-session |
| `__Secure-ROLLOUT_TOKEN` | expires 2027-06-18 (~180 days) | Experiment/rollout cohort state |
| `__Secure-YEC` | **`Expires: Mon, 25-Mar-2024` (already expired)** | Server sends an expired/deletion cookie; Vidi currently forwards it anyway |
| `VISITOR_INFO1_LIVE` | expires 2027-06-18 (~180 days) | Visitor/session identifier; tied to visitorData and logged-out GVS PO token binding |
| `VISITOR_PRIVACY_METADATA` | expires 2027-06-18 (~180 days) | Privacy/consent metadata |

`PREF=hl=en&gl=US` was sent manually to the homepage by the probe (and by Vidi); it was not returned as a Set-Cookie. `SOCS` was not sent; yt-dlp sets `SOCS=CAI` when no valid consent cookie is present.

### 2.3 Bot-check state observed (do not re-probe blindly)

This is the exact bot-check state at the end of the probe run. All times UTC (file mtimes minus local +0100 offset).

| Time | Video | Client | Session | Result |
|---|---|---|---|---|
| 13:12:27 | `dQw4w9WgXcQ` | `VISIONOS` | session 1 | `OK`: 27 formats, 27 direct URLs, heights 144–2160 |
| 13:12:29 | `dQw4w9WgXcQ` | `IOS_PRODUCER` | session 1 | `OK`: 8 formats, 8 direct URLs, 144–1080 |
| 13:12:39 | `dQw4w9WgXcQ` | `VISIONOS` **no cookies** | session 1 visitor | `OK`: 27 formats, 27 URLs |
| 13:12:40 | `dQw4w9WgXcQ` | `VISIONOS` **no visitorData** | session 1 cookies | `OK`: 27 formats, 27 URLs |
| 13:12:39 | `jNQXAC9IVRw` | `VISIONOS` | session 1 | **`LOGIN_REQUIRED`: "Sign in to confirm you’re not a bot"**, 0 formats, no `videoDetails` |
| 13:12:41 | `jNQXAC9IVRw` | `IOS_PRODUCER` | session 1 | **`LOGIN_REQUIRED`: same reason** |
| 13:12:55 | `dQw4w9WgXcQ` | `VISIONOS` | session 1 | `OK` again |
| 13:12:57 | `9bZkp7q19f0` | `VISIONOS` | session 1 | `OK`: 23 formats, 23 URLs |
| 13:12:59 | `jNQXAC9IVRw` | `TVHTML5` | session 1 | `OK`: 15 formats, only 1 direct URL (itag 18 progressive) |
| 13:13:00 | `jNQXAC9IVRw` | `ANDROID` | session 1 | `OK`: 19 formats, 0 direct URLs (SABR only) |
| 13:13:13 | `jNQXAC9IVRw` | `VISIONOS` | session 1 | **`LOGIN_REQUIRED` bot check** |
| 13:13:15 | `jNQXAC9IVRw` | `IOS_PRODUCER` | session 1 | **`LOGIN_REQUIRED` bot check** |
| 13:13:18 | `jNQXAC9IVRw` | `TVHTML5_SAMSUNG` | session 1 | **`LOGIN_REQUIRED` bot check** |
| 13:13:31 | n/a | homepage session 2 | fresh visitorData/cookies | Fetched fresh session |
| 13:13:46 | `jNQXAC9IVRw` | `VISIONOS` | session 2 | **`LOGIN_REQUIRED` bot check** |
| 13:13:48 | `jNQXAC9IVRw` | `IOS_PRODUCER` | session 2 | **`OK`: 5 formats, all direct URLs** |
| 13:13:48 | `jNQXAC9IVRw` | `yt-dlp --extractor-args player_client=visionos` | its own webpage/config session | exit 1: `Sign in to confirm you’re not a bot... Use --cookies-from-browser...` |
| 13:14:37–44 | `dQw4w9WgXcQ` | `TVHTML5`, `WEB`, `ANDROID`, `IOS`, `ANDROID_VR`, `MWEB` | session 1 | All HTTP 200 / `OK`; see client table for URL availability |
| 13:14:59 | `jNQXAC9IVRw` | `ANDROID_VR` | session 1 | `OK`: 11 direct URL formats (includes 144p/240p, all 11 URLs present) |

Key interpretations:

- **No IP-wide block was active** during this window: the two other videos worked on `VISIONOS` in the same minute that `jNQXAC9IVRw` was challenged, and `ANDROID_VR` returned URLs for `jNQXAC9IVRw`.
- **Video and client matter:** `jNQXAC9IVRw` ("Me at the zoo") was challenged for `VISIONOS`/`IOS_PRODUCER`/`TVHTML5_SAMSUNG` but not for `TVHTML5`, `ANDROID`, or `ANDROID_VR` in session 1.
- **Fresh visitor/session state matters:** a fresh homepage session flipped `IOS_PRODUCER` on `jNQXAC9IVRw` from `LOGIN_REQUIRED` to `OK`, while `VISIONOS` remained challenged. So a controlled session refresh can occasionally help, but it is not a guaranteed fix and must not be looped.
- **Cookies/visitorData were not required for the easy video:** `dQw4w9WgXcQ` still returned `OK` with neither cookies nor visitorData. They are still important for identity coherence, auth, and PO-token binding, not a universal bot-check bypass.
- **The video itself is not permanently broken:** the README's sentence "If you see one of those, the video itself is the problem" is too strong under current behavior. For this video, `ANDROID_VR` and fresh-session `IOS_PRODUCER` worked. The refusal is a property of the request fingerprint/client/session at that time.

### 2.4 Direct media URL check

Using Range `bytes=0-0` against `dQw4w9WgXcQ` formats returned by the 2026-12-20 probe:

| Client | Video URL | Audio URL | `pot` query param? |
|---|---|---|---|
| `VISIONOS` (itag 313 video, 139 audio) | HTTP 206, `Content-Range: bytes 0-0/358608461` | HTTP 206, `bytes 0-0/1300631` | No |
| `IOS_PRODUCER` (itag 137 video, 139 audio) | HTTP 206, `bytes 0-0/80911999` | HTTP 206, `bytes 0-0/1300631` | No |
| `ANDROID_VR` (itag 313 video, 139 audio) | HTTP 206, `bytes 0-0/358608461` | HTTP 206, `bytes 0-0/1300631` | No |

The token-less path works today for these profiles: no `&pot=`, no JS `n`/signature solution, and Range downloads succeed. This is consistent with yt-dlp's policy table (see Section 3), but enforcement can change without notice.

---

## 3. Client profiles and yt-dlp PO-token policy model

### 3.1 How yt-dlp models policies

Source: `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py` (installed yt-dlp 2026.12.12, file timestamp 2026-12-13).

yt-dlp defines:

- `PoTokenContext`: `player`, `gvs` (Google Video Server / googlevideo stream requests), `subs`.
- `BasePoTokenPolicy(required, recommended, not_required_for_premium)`.
- `GvsPoTokenPolicy` adds `not_required_with_player_token`.
- `PlayerPoTokenPolicy` and `SubsPoTokenPolicy`.
- `WEB_PO_TOKEN_POLICIES` (lines 71–94): for HTTPS/DASH GVS, `required=True, recommended=True, not_required_for_premium=True, not_required_with_player_token=False`; HLS `required=False, recommended=True`; player `required=False`; subs `required=False` (detected via experiment; Premium users do require subs POT per comment).
- Defaults filled in `build_innertube_clients()` (lines 454–482): clients with no explicit GVS policy get `required=False, recommended=False` for all protocols; `PLAYER_PO_TOKEN_POLICY` defaults to not required/not recommended; `SUPPORTS_COOKIES` defaults to `False`; `REQUIRE_JS_PLAYER` defaults to `True`; `REQUIRE_AUTH` defaults to `False`; `SUPPORTS_AD_PLAYBACK_CONTEXT` defaults to `False`.
- `gvs_pot_required(policy, is_premium_subscriber, has_player_token)` in `_video.py` lines 3414–3418:
  `policy.required and not (not_required_with_player_token and has_player_token) and not (not_required_for_premium and is_premium_subscriber)`.
- When processing HTTPS formats (`_video.py` lines 3665–3678), yt-dlp special-cases `itag 18`: `require_po_token = stream_id[0] not in ['18'] and gvs_pot_required(...)`. HLS/DASH use their protocol-specific policies.
- If a required GVS POT is missing, yt-dlp normally **skips** those formats and warns (`_report_pot_format_skipped`, lines 3342–3353), unless the user passes `formats=missing_pot`. Formats are also skipped if they have `drmFamilies`.
- `fetch_pot` extractor arg (`_video.py` lines 2934–2945): `never`, `auto` (default; only fetch when `required=True`), `always`. Manual tokens use `--extractor-args "youtube:po_token=CLIENT.CONTEXT+TOKEN"` (lines 2805–2840); `CLIENT` is an internal client key (`web`, `android`, etc.), `CONTEXT` is `gvs`, `player`, or `subs`; old form without context assumes GVS.
- Player PO tokens go in the `/player` request body as `serviceIntegrityDimensions.poToken` (`_video.py` lines 3040–3041); GVS tokens are appended to HTTPS URLs as `pot=...` (lines 3737) or inserted as `/pot/<token>` in HLS/DASH manifest paths (lines 3862/3900); subtitle tokens use `pot=<token>&potc=1&c=<INNERTUBE_CLIENT_NAME>` (lines 4441–4442).

### 3.2 Policy table as of yt-dlp 2026.12.12

Legend: required/rec means `required=True` / `recommended=True`; "unless PT" means `not_required_with_player_token=True`; "premium exempt" means `not_required_for_premium=True`. "default" means no explicit policy was set (all false).

| yt-dlp client key | InnerTube client (number) | GVS HTTPS/DASH | GVS HLS | PLAYER | Cookies supported | JS player required | Notes / 2026-12-20 probe |
|---|---|---|---|---|---|---|---|
| `web` | `WEB` (1) | required, rec, premium exempt | rec only | not required | yes | yes | Probe `dQw4w9WgXcQ`: 27 formats, 0 URLs, `serverAbrStreamingUrl` only, itag 18 `signatureCipher`; SABR-only/POT-gated |
| `web_safari` | `WEB` (1) | required, rec, premium exempt | rec only | not required | yes | yes | Safari UA can yield pre-merged HLS on some sessions; HLS GVS POT not required in table |
| `web_embedded` | `WEB_EMBEDDED_PLAYER` (56) | inherits web policy in installed code: required, rec, premium exempt | rec only | not required | yes | yes | Only embeddable videos; yt-dlp uses it for age/community bypass. Note: PO Token Guide wiki table says "not required" for `web_embedded`, conflicting with the installed `_base.py` table - treat installed code as current behavior |
| `web_music` | `WEB_REMIX` (67) | required, rec, premium exempt | rec only | default (not required) | yes | yes | Host `music.youtube.com`; `SUPPORTS_AD_PLAYBACK_CONTEXT`; not probed |
| `web_creator` | `WEB_CREATOR` (62) | required, rec, premium exempt | rec only | not required | yes | yes | `REQUIRE_AUTH=True`; client requires sign-in; yt-dlp tries it for EU age-verification issues |
| `android` | `ANDROID` (3) | required unless PT | rec only | recommended, not required | no | no | Probe: 30 formats, only itag 18 had a URL; adaptive formats had no URL and `serverAbrStreamingUrl` present; no cookies supported |
| `android_vr` | `ANDROID_VR` (28) | required unless PT | rec only | recommended, not required | no | no | Probe: 27 URL formats all playable (206) on `dQw4w9WgXcQ`; `jNQXAC9IVRw` 11 URL formats OK. Comments in `_base.py`: made-for-kids unavailable; >1.65 may return SABR only; intermittent/selective POT enforcement since 2026.07; comment says since 2026.08.17 all formats 403'd with 1.65.10 (our 2026-12-20 probe did not reproduce that; enforcement varies) |
| `ios` | `IOS` (5) | HTTPS required unless PT; DASH has no explicit policy (default not required) | **required** unless PT (comment: HLS live requires POT 30 s in) | recommended, not required | no | no | Probe: 27 formats, 0 URLs, `hlsManifestUrl` + `serverAbrStreamingUrl` present |
| `ios_producer` | `IOS_PRODUCER` (92) | default (not required) | default (not required) | default (not required) | no | no | Only H.264/mp4a formats per comment; probe 8 URL formats (144–1080), all 206; `jNQXAC9IVRw` challenged on session 1 but OK on fresh session 2 |
| `visionos` | `VISIONOS` (101) | default (not required) | default (not required) | default (not required) | no | no | Comment: made-for-kids videos unavailable; probe 27 URL formats (144–2160), all 206; `jNQXAC9IVRw` challenged on both sessions; Vidi's primary direct client |
| `mweb` | `MWEB` (2) | required, rec, premium exempt | rec only | default | yes | yes | Probe: 30 formats, 0 URLs, SABR only, itag 18 `signatureCipher` |
| `tv` | `TVHTML5` (7) | default (not required) | default (not required) | default | yes | yes | `FORCE_STS_SUFFIX='001'`; PO Token Guide notes DRM if cookies absent and SABR in some cases; probe `dQw4w9WgXcQ` SABR only, but `jNQXAC9IVRw` returned OK with 1 direct URL (itag 18) |
| `tv_downgraded` | `TVHTML5` (7) | default (not required) | default (not required) | default | yes | yes | `FORCE_STS_SUFFIX='001'`, `DISCARD_FETCHED_CONFIG=True`; yt-dlp's authenticated/premium default client |
| `tv_samsung` | `TVHTML5` (7) | default (not required) | default (not required) | default | yes | yes | `DISCARD_FETCHED_CONFIG=True`; yt-dlp's non-JS default client (with visionos); probe `jNQXAC9IVRw` hit bot check on session 1 |
| `tv_simply` | `TVHTML5_SIMPLY` (75) | required, rec (no premium exemption) | rec only | default | no | yes (default) | `FORCE_STS_SUFFIX='001'`; account cookies not supported |

Other yt-dlp defaults in `_video.py` lines 144–148:

- `_DEFAULT_CLIENTS = ('tv_samsung', 'visionos')` **when a JS runtime is available**.
- `_DEFAULT_JSLESS_CLIENTS = ('visionos',)` **when no JS runtime is available**.
- `_DEFAULT_AUTHED_CLIENTS = ('tv_downgraded', 'web')`.
- `_DEFAULT_PREMIUM_CLIENTS = ('tv_downgraded', 'web')`.
- When authenticated, yt-dlp removes requested clients whose `SUPPORTS_COOKIES` is false and logs `Skipping client "..." since it does not support cookies` (`_video.py` lines 3110–3119). That removes `visionos`, `ios_producer`, `android`, `android_vr`, `ios`, `tv_simply`.

Vidi's pins for yt-dlp are `YTDLP_CLIENTS = "visionos,web"` and fallback `"web"` (`src/player.rs` lines 813–815, `src/config.rs` lines 43 and 602–606). Vidi's direct path uses only `VISIONOS` and `IOS_PRODUCER` (`src/innertube.rs` lines 57–69, 510–546). Note that the PO Token Guide wiki's table says `web` currently returns SABR-only formats, `web_safari` gives HLS not requiring GVS POT, `mweb` requires GVS POT, `android`/`ios` require GVS or Player, `tv` not required (DRM caveats), `android_vr` not required, `web_embedded` not required according to wiki, etc. The wiki is a moving summary; the installed code table above is what this environment actually runs.

### 3.3 Clients that occasionally work without PO tokens

Current observations and yt-dlp table:

- **`visionos`**: defaults are all not-required; returns direct URLs for normal videos and max 2160p adaptive in probe. Exceptions: made-for-kids videos are unavailable per comment; bot checks can target this client/video/session (`jNQXAC9IVRw` failed on both sessions).
- **`ios_producer`**: defaults are all not-required; returns direct URLs only for H.264/mp4a formats (probe 144–1080, 8 formats). Good low-quality/fallback client. Also can be bot-challenged; fresh session fixed it in one probe.
- **`android_vr`**: GVS/PLAYER policies are technically marked required/recommended but waived if a player token is provided (there is no player token in the tokenless path, yet our probe still got URLs and 206 for two videos). yt-dlp notes say it is the tokenless fallback the ecosystem often uses, but warns "Made for kids" videos are unavailable, newer client versions may return SABR only, and selective/intermittent POT enforcement has been observed. It is the best candidate for an optional third direct client because it returned all adaptive URL formats in the probe, while still not requiring cookies or JS.
- **`tv` / `tv_downgraded` / `tv_samsung`**: default no GVS/PLAYER policy, but in practice may return only SABR (`serverAbrStreamingUrl`) or a single progressive itag 18 URL, may DRM when cookies are missing/guest, and `TVHTML5_SAMSUNG` was bot-challenged on `jNQXAC9IVRw`. Not a good primary for Vidi's split `bestvideo+bestaudio` workflow unless parsing progressive/HLS and handling DRM; still could be an emergency fallback.
- **`web_embedded`**: yt-dlp uses it as an age/community bypass; embeddable videos only; installed code still marks GVS required, wiki says not required - inconsistent, not safe to rely on.
- **`web_safari`**: wiki says provides HLS formats that do not require GVS POT "at this time"; not tested here; HLS handling would require ffmpeg/mpv HLS and GVS policy can change.
- **Progressive `itag 18`**: yt-dlp exempts itag 18 from the GVS POT requirement in HTTPS format processing (`stream_id[0] not in ['18']`), and `ANDROID` exposed an itag 18 URL in probe. It is only 360p/combined; not sufficient for Vidi's default 1080p preference but useful as an emergency playability fallback.

### 3.4 Why other clients return SABR-only / no URLs

On `dQw4w9WgXcQ` on 2026-12-20:

- `WEB`, `TVHTML5`, `MWEB` each returned 26–29 adaptive formats with **no `url`** and a `serverAbrStreamingUrl`; only the progressive itag 18 had `signatureCipher` (not a plain URL). This is SABR/POT-gated playback: Vidi's `parse_direct_stream()` requires `format.url` and would report "YouTube returned no playable video format" (it does not parse `serverAbrStreamingUrl` or solve signature ciphers).
- `ANDROID` returned 29 adaptive formats with no URL plus one itag 18 direct URL.
- `IOS` returned 27 adaptive formats with no URL plus `hlsManifestUrl` (and `serverAbrStreamingUrl`).
- `VISIONOS` 27/27 formats had `url`; `IOS_PRODUCER` 8/8 had `url`; `ANDROID_VR` 26/26 adaptive + 1 muxed had `url`.

This matches yt-dlp's warning in `_video.py` around lines 3694–3703: YouTube may force SABR streaming or withhold URLs unless the client has a required GVS/player PO token or is a client where enforcement is not active.

---

## 4. Anonymous cookie/session strategy

### 4.1 What Vidi currently does

`src/innertube.rs`:

- `fetch_player_session()` (lines 231–279) GETs `https://www.youtube.com/` with `DIRECT_WEB_UA`, `Accept-Language: en-US`, and a manual `Cookie: PREF=hl=en&gl=US`. It collects **only** the response's `Set-Cookie` name=value pairs via `collect_cookies()` (lines 156–173), extracts `INNERTUBE_API_KEY`, `VISITOR_DATA` (or context client visitorData or regex), and `STS`.
- `collect_cookies()` splits each `Set-Cookie` on `;` and keeps `name=value`, ignoring `Expires`/`Max-Age`/`Domain`/`Path`/`HttpOnly`/`Secure`. It therefore includes the already-expired `__Secure-YEC` and joins all cookies into one `Cookie` header.
- `PlayerSession` has `api_key`, `visitor_data`, `sts`, `cookies`. Cache: one global `OnceLock<Mutex<Option<CachedSession>>>`, `SESSION_TTL = 300 s` (lines 192–229). Only `fetched.elapsed() < 300s` is checked; there is no per-response cookie rotation, no `Retry-After`, no backoff, no single-flight async lock (the mutex is only held briefly around cache reads/writes; concurrent callers can each fetch a homepage).
- Player request (`fetch_player_data`, lines 459–508):
  - URL: `https://www.youtube.com/youtubei/v1/player?key=<api_key>&prettyPrint=false&id=<video_id>`.
  - Body: `videoId`, random `cpn`, `contentCheckOk: true`, `racyCheckOk: true`, client context from profile with `VISITOR_DATA`, `hl: en`, `gl: US`; `user.lockedSafetyMode: false`; playback context with `html5Preference: HTML5_PREF_WANTS`, `signatureTimestamp: STS`, `referer`.
  - Headers: `Content-Type: application/json`, profile `User-Agent`, `Accept-Language: en-US,en;q=0.9`, `x-youtube-client-name`, `x-youtube-client-version`, `X-Goog-Visitor-Id`, `Origin: https://www.youtube.com`, and `Cookie` from homepage if non-empty.
  - It does **not** send `PREF` to the player, does not compute `SAPISIDHASH`/`Authorization`, does not send `X-Goog-AuthUser`/`X-Goog-PageId`, does not ingest `Set-Cookie` or `responseContext.visitorData` from player responses, and does not check for `responseContext.mainAppWebResponseContext.loggedOut`.
- List/search path (`post()`, lines 548–563) uses `http_client()` with a fixed Web UA (`Chrome/124`) and `client_context()` with `clientName: WEB`, `clientVersion: 2.20250520.01.00`, `hl/gl` only - **no visitorData, no cookies, no API key query parameter, no `X-Goog-Visitor-Id`**. This is separate from the player session and may have different bot-check/rate-limit behavior. The stale WEB client version (homepage advertised `2.20261217.11.00`) is also a policy/experiment mismatch risk.
- Direct resolver (`resolve_direct_stream`, lines 510–546):
  - Outer loop `for attempt in 0..3`, inner profiles `[VISIONOS, IOS_PRODUCER]`.
  - `refresh` starts false; first attempt uses cache if <300s old, else fetches homepage; immediately `refresh = true`, so every subsequent attempt forces a fresh homepage fetch.
  - Each attempt makes 2 player POSTs unless the first returns a usable stream. On session fetch error it `continue`s without sleeping.
  - Sleeps only `tokio::time::sleep(150ms)` between outer attempts (`if attempt < 2`). No sleep between the two profiles within an attempt; no `Retry-After`; no exponential backoff; no early exit on `LOGIN_REQUIRED`.
  - Worst case for one `resolve_direct_stream` call: 3 homepage GETs (if cache empty; 2 if a fresh cached session existed) + 6 player POSTs, all within a few hundred ms plus network RTT.
  - If all attempts fail it returns only the last error string; `parse_direct_stream` returns `"YouTube returned {STATUS}: {reason}"` for any non-OK status (lines 314–324), with no typed classification.
- Playback action (`src/events/actions.rs` lines 84–148):
  - Calls `resolve_direct_stream` up to 2 times (`for attempt in 0..2`) if mpv exits retryably. If direct used once, `direct_used = true`, and there is **no yt-dlp fallback** even if both direct playback attempts fail.
  - If `resolve_direct_stream` fails the first time, the code does `let Ok(stream) = resolved else { break; };` - the direct error is thrown away, `direct_used` stays false, and it falls back to yt-dlp with clients `primary, primary, fallback` (default `visionos,web`, `visionos,web`, `web` since primary != `web`). `should_retry_playback` stops after the first yt-dlp attempt if the log matches `PERMANENT_FAILURES` (which includes `"Sign in to confirm you"` and `"not a bot"`), but yt-dlp itself may make multiple client/page requests before producing that log.
  - Thus a bot-checked video can trigger 6 direct player POSTs + 2–3 homepages + at least one yt-dlp run (which itself may fetch webpage/config/player for its client list), all because the bot check was treated as a generic resolve failure.

### 4.2 Cookie roles (anonymous)

Using the observed homepage cookies and yt-dlp's login/token notes:

- `VISITOR_INFO1_LIVE` / `VISITOR_DATA`: the anonymous visitor identity. `VISITOR_DATA` from `ytcfg`/`INNERTUBE_CONTEXT.client.visitorData` is sent in `X-Goog-Visitor-Id`; `VISITOR_INFO1_LIVE` is the corresponding cookie. For logged-out Web GVS PO tokens, the token is bound to the visitor ID/visitorData (yt-dlp PO Token Guide; `fetch_po_token` lines 2875–2884 requires visitor_data). Keep these coherent with each other and with any PO token if one is ever used. Vidi uses visitorData from ytcfg and sends the homepage cookie string; that is coherent when both come from the same response.
- `__Secure-YNID`, `__Secure-ROLLOUT_TOKEN`, `VISITOR_PRIVACY_METADATA`: long-lived (observed ~180 days) secure/rollout/privacy state. They help keep the same session/experiment assignment and should be preserved when reusing a session; Vidi does preserve them only until its next forced homepage refresh, because it replaces rather than updates its cookie string.
- `GPS` (~30 min) and `YSC` (per-session): short-lived visit/session cookies. A long-lived session cache should not pretend these are valid forever without refreshing on expiry; however, refreshing the whole homepage just to refresh GPS can itself increase request volume. A cookie jar with expiry checks is cleaner than a single joined string.
- `__Secure-YEC`: the server sent it with an expiry in 2024 (already expired), which browsers treat as deletion. Vidi forwards it because it ignores expiry attributes. Filtering expired cookies is safer/cleaner and matches browser behavior.
- `PREF`: language/region preferences; yt-dlp initializes/merges it (`hl`, `tz=UTC`) and sends it through its cookie jar. Vidi sends `PREF=hl=en&gl=US` only on homepage GET, not player POST; `hl`/`gl` are instead in the client context. That is not known to break playback, but it is another coherence detail to keep in mind.
- `SOCS`: consent cookie. yt-dlp sets `SOCS=CAI` when no consented cookie is present (`_initialize_consent`, `_base.py` lines 704–710). Vidi does not. This may matter more in EU consent-wall regions than in our probe; document as a regional risk.
- `responseContext.visitorData`: player responses can carry a visitorData (bot-check responses in our probe had `responseContext.visitorData` with `maxAgeSeconds: 0`; `responseContext.mainAppWebResponseContext.datasyncId` is used by yt-dlp for account sessions). Vidi ignores it and never checks whether the server rotated visitorData. If YouTube rotates the visitor ID on a response, continuing to send the old `VISITOR_DATA`/`X-Goog-Visitor-Id` with old cookies may create an inconsistent fingerprint. A cookie jar/session state that adopts server-issued visitorData is more faithful.

### 4.3 Session TTL and rotation

- **Vidi's TTL:** 300 s. That is short enough that a normal viewing session of several videos refreshes the homepage every 5 minutes, but it is still not short enough to protect against a session that becomes challenged mid-window; conversely, on any error it immediately throws the session away and fetches another.
- **STS rotation:** `STS` is tied to the player JS version (`PLAYER_JS_URL`). Our homepage had `STS=20802001` and `WEB_PLAYER_CONTEXT_CONFIGS` experiments `html5_generate_content_po_token=true` / `html5_generate_session_po_token=true`. Vidi parses STS once per homepage and caches it; refresh on a session error is reasonable, but refresh on every failed profile is not.
- **visitorData/visitor cookie rotation:** YouTube can rotate `VISITOR_DATA`/`VISITOR_INFO1_LIVE`; treat the `(api_key, visitor_data, cookies, sts, client_version, player_js_url)` tuple as one session snapshot. Never mix visitorData from one snapshot with cookies/STS from another. Refresh only the whole tuple at once.
- **Recommended TTL:** 15–30 minutes for an anonymous session, or longer with error-driven refresh; keep one session per Vidi process, shared across all direct watches, and refresh once on explicit session-invalid signals (missing API key/STS/visitorData, HTTP 401/403, server `loggedOut`, invalid session) rather than on every bot check. If a bot check is tied to the session, a deliberate single refresh after a cooldown can be tried, but not a 3-times-in-300ms loop.

### 4.4 Request budgeting and avoiding unintended flags

- Current worst-case direct-click amplification: 6 player POSTs + up to 3 homepage GETs, then yt-dlp's own multi-request run. At 150 ms spacing, this looks like scripted traffic, not human playback, and it burns fresh visitor identities precisely when YouTube is suspicious.
- Recommended anonymous budget:
  - 1 session snapshot shared process-wide, refreshed at most once per 15–30 minutes or on a real session-invalid error.
  - 1 player request per (video, profile) attempt; 2–3 profiles maximum only if the failure is a soft/format failure, never all profiles on `LOGIN_REQUIRED` bot check.
  - No parallel direct player resolves; allow at most one client alternation per watch, then stop and surface the error or fall back to yt-dlp once.
  - For feed/search/list requests (`post()`): use the same session snapshot's `visitor_data` and cookies and a current client version; enforce a small concurrency limit and jittered spacing. Do not launch many concurrent channel requests while a bot check/429 is active; add a global cooldown circuit breaker.
  - Honor `Retry-After` on 429/503; treat `This content isn't available, try again later` as rate-limit/cooldown (yt-dlp says up to an hour).
  - Preserve a normal header/fingerprint set: matching clientName/clientVersion/UA/visitorData/cookies; avoid old `CLIENT_VERSION` values for WEB list calls; keep `hl`/`gl` consistent; don't send an expired cookie.
  - Never automatically mix authenticated cookies with rapid anonymous visitor rotation; that is the worst combination for account flags.

---

## 5. Auth-required content and cookie/login handling

### 5.1 Content classes and how they appear

These are the `playabilityStatus` classes yt-dlp checks (`_video.py` lines 2986–3013 and 4220–4247) and Vidi's current handling:

| Content class | Typical playability response | Anonymous direct possible? | What is required | yt-dlp behavior | Vidi current behavior |
|---|---|---|---|---|---|
| Public | `status: OK` | Usually yes (unless bot check/POT/DRM) | nothing | tries multiple clients, PO-token policy table | direct `VISIONOS`/`IOS_PRODUCER`, then yt-dlp |
| Unlisted | `status: OK` by direct URL | Usually yes; not auth-required by itself | nothing (access is by URL) | same as public | same; do not confuse unlisted with private |
| Private | `LOGIN_REQUIRED` / `UNPLAYABLE`; reason like "This video is private" or "Private video. Sign in if you've been granted access..." | No (unless leaked/embedded, not general) | account session cookies with access; cookie-supporting client; SAPISIDHASH auth headers | requires cookies via `--cookies`/`--cookies-from-browser`; otherwise error/login hint | `PERMANENT_FAILURES` includes `"Private video"`; no auth path -> fails |
| Members-only | `UNPLAYABLE` / `LOGIN_REQUIRED`; reason like "Join this channel to get access to members-only content" / "This video is available to this channel's members..." | No | account session cookies for a member account; cookie-supporting client; delegated channel headers if brand account | requires cookies; may use `X-Goog-PageId`/`X-Goog-AuthUser`; otherwise login hint/unavailable | `PERMANENT_FAILURES` includes `"Join this channel"` |
| Age-restricted | `LOGIN_REQUIRED` with "confirm your age"/"age-restricted"/"inappropriate", or `AGE_CHECK_REQUIRED` / `AGE_VERIFICATION_REQUIRED`; `desktopLegacyAgeGateReason` also detected | Sometimes embeddable videos via `web_embedded` client; otherwise no | account cookies with age-verified account (EU may require account age verification); `web_embedded` fallback for embeddable; `web_creator` workaround for some EU cases requires auth + PO token | yt-dlp `_is_agegated`; appends `web_embedded` for embeddable; warns login/age verification needed; may append `web_creator` if authenticated | Vidi has no age-specific client fallback; `PERMANENT_FAILURES` substring `"Sign in to confirm you"` accidentally matches `"Sign in to confirm your age"` too; message is from yt-dlp log |
| Sign-in / community gate | `LOGIN_REQUIRED` reason `"Please sign in"` (distinct from bot check; web clients may show interstitial "This helps protect our community") | Sometimes `web_embedded` bypass if embeddable; otherwise no | authenticated cookies / trusted session | `_is_gated_community`; appends `web_embedded` if JS runtime available; warns "some clients are being asked to sign in" | no special handling; treated as generic `LOGIN_REQUIRED` error |
| Region-restricted | `UNPLAYABLE`; reason "The uploader has not made this video available in your country" | No (location/IP based; `gl`/country metadata not a bypass) | matching region/IP; account does not normally bypass uploader blocking | `raise_geo_restricted` with `availableCountries`; no retry | `PERMANENT_FAILURES` includes `"available in your country"`; no retry |
| Rate-limited / unavailable-later | `UNPLAYABLE` or no formats; reason "This content isn't available, try again later"; HTTP 429 or 402 soft block; 429 body may contain captcha | May work later / after cooldown | wait; retry with backoff; CAPTCHA may need browser + same IP/UA/cookies | yt-dlp appends rate-limit warning (up to an hour, recommends sleep); FAQ says 429/402 = IP overuse/soft block, solve CAPTCHA in browser and pass cookies with same IP/UA | current direct retry would hammer 3×2; yt-dlp LOGIN_REQUIRED/bot string only is permanent; 429 direct HTTP error is generic `anyhow` failure and not specially backoff-handled |
| Bot check | HTTP 200, `playabilityStatus.status=LOGIN_REQUIRED`, `reason="Sign in to confirm you’re not a bot"` (curly U+2019); no videoDetails/streamingData | Sometimes on another client/session; cookies may help but are not sufficient alone | less suspicious fingerprint/client/session or cookies/PO token/premium; wait | yt-dlp reports login hint; treats as no formats for that client; may still get formats from another client | direct retry loops 3×2; then falls back to yt-dlp; README says video is the problem (inaccurate) |

Other states worth recognizing:

- `status: "LIVE_STREAM_OFFLINE"`, `"ERROR"`, `"UNPLAYABLE"` for unavailable/removed/premiere/membership; `Vidi` currently only treats non-`OK` as a generic error in `parse_direct_stream`.
- `drmFamilies` non-empty: Vidi skips those formats; yt-dlp reports DRM (`report_drm`) and skips. Not a bot check and not solvable by retry.
- `playabilityStatus.errorScreen.playerCaptchaViewModel`: yt-dlp appends "YouTube is requiring a captcha challenge before playback"; Grayjay detects HTTP 429 body containing `"captcha"` and raises `CaptchaRequiredException`.

### 5.2 Cookie and header requirements for auth

**Account/session cookies** (Netscape cookie file or browser import; names only):

- Identity/login: `SID`, `HSID`, `SSID`, `APISID`, `SAPISID`, `__Secure-1PSID`, `__Secure-3PSID`, `__Secure-1PAPISID`, `__Secure-3PAPISID`, plus `LOGIN_INFO`.
- Rotating/continuation cookies: `__Secure-1PSIDTS`, `__Secure-3PSIDTS`, `SIDCC`, `__Secure-1PSIDCC`, `__Secure-3PSIDCC` (Chromium/Google rotate these; yt-dlp's Grayjay equivalent renews `__Secure-1PSIDTS`). Older `__Secure-3PSID`/`__Secure-3PAPISID` may persist longer than other cookies during rotation; yt-dlp notes it does not appear to clear 3PAPISID on rotation as of 2025-04-26, and `LOGIN_INFO` is cleared when the session rotates/is signed out.
- Google-wide cookies (`NID`, `AEC`, `CONSENT`/`SOCS`, etc.) are not YouTube auth by themselves; `SOCS` is consent state.

**yt-dlp's definition of authenticated** (`_base.py` lines 806–875):

- `_has_auth_cookies` requires `LOGIN_INFO` **and** at least one of `SAPISID`, `__Secure-1PAPISID`, `__Secure-3PAPISID`.
- After every webpage response, if auth cookies were passed and `_has_auth_cookies` becomes false, it warns "The provided YouTube account cookies are no longer valid. They have likely been rotated in the browser as a security measure." and links the cookie-export wiki. This is why stale exported cookie files break.
- `_get_sid_authorization_header()` generates `Authorization` values in the form `SCHEME timestamp_hash` for `SAPISIDHASH` (from `SAPISID`), `SAPISID1PHASH` (`__Secure-1PAPISID`), and `SAPISID3PHASH` (`__Secure-3PAPISID`). `_make_sid_authorization()` uses `sha1` over timestamp, SID, origin (plus optional user-session-id part) per lines 790–850; this is not a bearer token, it must be computed per request/origin.
- `generate_api_headers()` (`_base.py` lines 1009–1028) sends: `X-YouTube-Client-Name`, `X-YouTube-Client-Version`, `Origin`, `X-Goog-Visitor-Id`, `User-Agent`, and, when authenticated, `X-Origin` and `Authorization`; `_generate_cookie_auth_headers()` adds `X-Goog-PageId` for delegated session IDs, `X-Goog-AuthUser` for account session index (default 0), and `X-Youtube-Bootstrap-Logged-In: true` when ytcfg says `LOGGED_IN`.
- `DATASYNC_ID` (or `responseContext.mainAppWebResponseContext.datasyncId`) is the account's data-sync ID; in `_extract_data_sync_id()` it has format `DELEGATED_SESSION_ID||USER_SESSION_ID` (or `USER_SESSION_ID||` for primary). When logged in, logged-in Web GVS PO tokens are bound to the **data_sync_id** (account Session ID), not to visitorData (`fetch_po_token` validation lines 2893–2910; PO Token Guide wiki); if a GVS PO token is fetched for an authenticated session without a data_sync_id, yt-dlp warns formats may not work.
- **yt-dlp login support:** `_perform_login()` (`_base.py` lines 735–741) explicitly rejects OAuth ("Login with OAuth is no longer supported") and password login ("Login with password is not supported for YouTube"). Authentication is via cookies only: `--cookies FILE` (Netscape format) or `--cookies-from-browser BROWSER[:PROFILE]` (firefox, safari, chromium-based: chrome/chromium/brave/edge/opera/vivaldi/whale). Cookie extraction details live in `yt_dlp/cookies.py`; yt-dlp can export browser cookies with `--cookies-from-browser chrome --cookies cookies.txt` but warns the export contains cookies for all sites; use `--cookies` file permissions carefully.
- **Cookie-supporting clients only:** `SUPPORTS_COOKIES` is true for `web`, `web_safari`, `web_embedded`, `web_music`, `web_creator`, `mweb`, `tv`, `tv_downgraded`, `tv_samsung`. It is false for `visionos`, `ios_producer`, `android`, `android_vr`, `ios`, `tv_simply`. yt-dlp skips cookie-incompatible clients when authenticated (lines 3110–3119). Vidi's direct profiles (`VISIONOS`, `IOS_PRODUCER`) are cookie-incompatible by this table, and Vidi computes no SAPISIDHASH, so simply setting a `Cookie` header on the existing direct profiles would not replicate yt-dlp's authenticated path.
- **Grayjay auth handling (for comparison):**
  - `YoutubeScript.js` maintains two client contexts: anonymous and authenticated (`_clientContext`/`_clientContextAuth`), gets logged-in state from its bridge, fetches homepage context with cookies, and detects signed-out responses via `responseContext.mainAppWebResponseContext.loggedOut`, HTTP 401, or `UNAUTHENTICATED`.
  - `allowLoginFallback` setting: when a player response is `LOGIN_REQUIRED` / `UNPLAYABLE` / `CONTENT_CHECK_REQUIRED` and the user is logged in, Grayjay retries with the authenticated context; if that still fails, it can call auth renewal.
  - `renewAuthentication()` GETs `https://accounts.youtube.com/RotateCookiesPage?origin=https://www.youtube.com&yt_pid=1`, parses an `init(..., <number>, ...)` value, then POSTs JSON `[null, <number>, 1]` to `https://accounts.youtube.com/RotateCookies` requiring `__Secure-1PSIDTS` to change; if 401, it falls back to a passive ServiceLogin URL. This is account-session maintenance; not applicable to Vidi's anonymous direct path.
  - `getAuthContextHeaders()` sends `x-goog-authuser: 0`, `x-goog-pageid: DELEGATED_SESSION_ID`, `x-origin`, client name/UA; the bridge/http layer injects cookies and auth state. Grayjay's login fallback is convenient for a desktop app with a login bridge; Vidi has no browser/bridge and should not try to emulate account login ad hoc.

### 5.3 Do browser cookies help with bot checks?

Short answer: **sometimes for account/sign-in/CAPTCHA soft blocks, but not as a general substitute for PO tokens, and not a good requirement for Vidi's direct path.**

Why they can help:

- A fresh browser session with a trusted account, on the same IP and matching UA, can satisfy YouTube's sign-in/CAPTCHA challenge and produce a trusted session; yt-dlp's FAQ explicitly recommends solving a CAPTCHA in a browser and passing cookies/UA/source-address for 429/402 soft blocks, and recommends fresh cookies (<30 min) from the same IP/UA for anti-bot 403s. yt-dlp error messages for "Sign in to confirm you're not a bot" point the user at `--cookies-from-browser` / `--cookies` (we observed this exact yt-dlp error text).
- Some `LOGIN_REQUIRED` reasons are really "please sign in" gates (community gate, private, members, age) where authenticated cookies are the actual requirement.
- Cookies carry a stable account/session identity (`VISITOR_INFO1_LIVE`, `LOGIN_INFO`, etc.) that can look more consistent than a never-settling anonymous visitor.

Why they may not help (and can hurt):

- A bot check can be triggered by **proof-of-origin/attestation** or IP/request-pattern reputation, not merely missing login. Generating a PO token requires BotGuard/DroidGuard/iOSGuard; cookies do not mint one.
- For logged-in Web sessions, GVS PO tokens are bound to the account's **Data Sync ID / account Session ID**, not to the logged-out visitor ID. yt-dlp's `fetch_po_token` explicitly warns if an authenticated GVS request has no `data_sync_id`, and Vidi has no PO-token provider. So imported cookies alone may still get SABR-only/no-URL formats or 403s on GVS.
- Vidi's direct clients (`VISIONOS`, `IOS_PRODUCER`) are declared not to support cookies in yt-dlp's table; attaching arbitrary cookies to them is not a tested/coherent auth path. Real authenticated clients (`web`, `tv_downgraded`, `web_creator`, etc.) need cookie-compatible behavior plus `Authorization: SAPISIDHASH ...`, `X-Origin`, `X-Goog-AuthUser`/`X-Goog-PageId`, and matching `ytcfg`/DataSync state. Without those, cookies can look like an invalid mixed fingerprint.
- Browser cookie exports rotate (`__Secure-1PSIDTS`, `LOGIN_INFO`, etc.), expire, and must match the same IP/UA/session; stale files yield "cookies are no longer valid" warnings. `--cookies-from-browser` also requires reading the browser's cookie store (keyring/decryption; yt-dlp supports Firefox/Safari/Chromium variants but Linux keyring setups vary) and exporting all sites is sensitive.
- Using personal account cookies automatically after a bot check can link requests to the account and risk account flags; YouTube's own bot check is often trying to force sign-in, but the browser session has to be legitimate/trusted. A thrown-together cookie import is not equivalent to a real browser login.
- Privacy/security: cookie files are bearer credentials; storing them in `vidi.conf` or logs would be bad. Any future integration must be opt-in, permission-restricted (0600), never logged, never sent during anonymous retries, and easy to revoke.

Conclusion for Vidi: do **not** make cookies a requirement of the no-JS direct path. Keep anonymous direct playback as the default; if auth-required content matters later, prefer delegating to yt-dlp with explicit user-supplied cookies (see Section 5.4) rather than adding ad hoc cookie handling to the direct InnerTube client.

### 5.4 Secure optional integration designs if Vidi ever adds auth

If auth is ever added, the safe options in descending order of simplicity/security:

1. **Delegate to yt-dlp fallback (recommended).**
   - Add an explicit opt-in config (for example `YOUTUBE_AUTH: off | ytdlp`, plus optional `YTDLP_COOKIES: /path/to/cookies.txt` or `YTDLP_COOKIES_FROM_BROWSER: chrome`), default `off`.
   - Pass `--cookies`/`--cookies-from-browser` only to yt-dlp/mpv invocations, never to Vidi's direct InnerTube session; show a clear notice that cookies grant account access and may be rotated/flagged.
   - Keep error classification so auth-required content shows "Sign in needed (private/members/age); enable yt-dlp cookies or open in browser" instead of silently retrying bot-check loops.
   - This keeps Vidi pure Rust/no-JS and reuses yt-dlp's cookie parsing, SAPISIDHASH, cookie-supporting client selection, PO-token plugin framework, and rotation warnings. Caveat: yt-dlp may still need a PO-token provider or JS runtime for some authenticated clients; document that as an external yt-dlp setup concern.
2. **Explicit cookie-file import with a hardened native jar (only if direct auth is truly needed).**
   - Require the user to provide a Netscape/JSON cookie file path or env var outside the repo; check file mode (reject group/world-readable), never write cookies to config/logs/error messages, clear on logout/startup if configured ephemeral.
   - Implement a proper cookie jar with domain/path/expiry filtering (fix the current expired `__Secure-YEC` and joined-string issues), update from `Set-Cookie` and `responseContext.visitorData`.
   - Require `LOGIN_INFO` + a SAPISID-family cookie; compute `SAPISIDHASH`/`SAPISID1PHASH`/`SAPISID3PHASH` per request with SHA-1 (Rust crate or small implementation), send `Authorization`, `X-Origin`, `X-Goog-AuthUser`, `X-Goog-PageId` when `DATASYNC_ID`/`SESSION_INDEX` is present.
   - Restrict direct authenticated requests to cookie-supporting clients listed in Section 3.2; handle `loggedOut`/401 as session-expired and stop. Do not implement password/OAuth login; yt-dlp itself says OAuth and password login are unsupported for YouTube.
   - This still does **not** solve PO-token enforcement for logged-in GVS tokens (bound to DataSyncId); expect SABR/403 on clients that enforce GVS POT unless a PO-token provider is also added. The complexity/security cost is high; this is why option 1 is preferable.
3. **OS keyring or browser-cookie importer helper (optional).**
   - Store a cookie header/token in the OS keyring (not plaintext), or call an external trusted helper (yt-dlp `/cookies-from-browser` export is simplest) rather than reimplementing Chromium/Firefox cookie decryption. Never ship a browser-cookie-stealing routine; require explicit user action each time. Must still satisfy the SAPISIDHASH/coherence/rotation issues above.
4. **What not to do:** do not auto-import cookies on bot check, do not send `Cookie` headers with mismatched visitorData/UA/client versions, do not store cookies in `vidi.conf` or logs, do not use the user's account silently for anonymous retries, and do not attempt to bypass age/region restrictions with forged `gl`/`origin` alone.

---

## 6. PO-token / BotGuard landscape

### 6.1 Grayjay's local BotGuard/WAA flow (from `/tmp/opencode/grayjay-youtube/YoutubeScript.js`)

Grayjay's plugin implements local Web PO token generation and browser-backed generation, plus JS player challenge solving. Relevant pieces (line numbers from the clone):

- **Session/bootstrap (`getClientConfig`, home fetch):** loads `https://www.youtube.com/` (or mobile) with `PREF=hl=en&gl=US`, extracts `ytcfg` and `ytInitialData`, `PLAYER_JS_URL`, `sts`; builds `bgData` from `VISITOR_DATA`/`EOM_VISITOR_DATA` (`replaceAll("%3D", "=")`), `DATASYNC_ID`, `visitorDataType` (`EOM`, `VisitorData`, `DataSyncID`) (`getBGDataFromClientConfig`, around lines 9300–9320). Keeps separate anonymous and logged-in contexts (lines ~490–660) and caches them in `saveState`.
- **Local BotGuard VM (`BotGuardGenerator`, ~lines 13930–14180):**
  1. POSTs `https://jnn-pa.googleapis.com/$rpc/google.internal.waa.v1.Waa/Create` with `[requestKey]` (`requestKey` is a fixed public string), `content-type: application/json+protobuf`, `x-user-agent: grpc-web-javascript/0.1`, and an embedded public Google API key (not reproduced here). Response is protobuf/JSON-wrapped base64; Grayjay decrypts bytes by `(byte + 97) & 0xFF` and parses the attestation tuple (messageId, interpreter script, wrapped URL, interpreter hash, program, global name, experiments state blob).
  2. Executes the returned interpreter JS with `new Function(...)()`, finds the global VM (`globalObj[globalName]`), calls its `a(program, snapshotCallback, true, null, ..., [[], []])` to obtain a snapshot and the minter constructor.
  3. POSTs `https://jnn-pa.googleapis.com/$rpc/google.internal.waa.v1.Waa/GenerateIT` with `[requestKey, snapshotResult]`; receives `[integrityToken, expire]`; decodes the base64url integrity token into bytes and constructs the minter `mintConstructor(integrityTokenBytes)`. The minter has an expiry (`expire` seconds; yt-dlp's cache spec defaults to 6 hours even though the integrity token response usually states 12 hours).
  4. `getTokenOrCreate(visitorId, dataSyncId, cb, type, force)` binds the minted PO token to `visitorId ?? dataSyncId` (UTF-8 bytes passed to the minter), base64url-encodes the result, caches it by `(kind, id)`, and refreshes/recreates the minter when expired. `getTokenOrCreateCustom(videoId, ...)` mints a video-bound token.
  5. Player requests pass `serviceIntegrityDimensions.poToken`; GVS/format URLs and HLS/DASH URLs receive the token as `pot` parameters/path (see `extractAdaptiveFormats_VideoDescriptor_WithPOT` and related functions). Experiment detection uses `html5_generate_content_po_token` vs `html5_generate_session_po_token` to choose video-bound vs session-bound player token (around lines 1228–1245, 1320–1330).
  6. `BotGuardBrowserGenerator` (~lines 13725–13925) is the browser-backed variant: loads YouTube in a hidden browser, injects hooks to capture the page's BotGuard minter (`trayride`/`poMinter`), caches/refreshes minters, and is required for native UMP playback attestation (`withPOTGenerator`, around lines 13405–13435).
- **JS player/challenge work:** Grayjay also executes YouTube's `base.js` to solve signature/`n` challenges (`prepareCipher`, `decryptUrl`, `decryptUrlN`), including in a JSDOM/engine or browser. This is separate from PO tokens but another reason Grayjay needs a JS environment; yt-dlp's `REQUIRE_JS_PLAYER` clients (`web`, `tv`, etc.) need the same kind of JS challenge solver (yt-dlp EJS).
- **Rate-limit/captcha handling:** `throwIfCaptcha(resp)` treats HTTP 429 with a body containing `"captcha"` as `CaptchaRequiredException` (line ~4575); `throwIfCaptcha` is called on homepage/context and some page requests. UMP/DASH streaming uses server `backOffTime` and retry/backoff loops in `generateDash`; there is no crypto fix for bot checks beyond alternate clients/auth fallback.

This shows why a "pure Rust/no JS" Vidi path deliberately avoids `web`/`tv` style clients whose formats require JS `n`/signature solving and avoids BotGuard minting by choosing `VISIONOS`/`IOS_PRODUCER` (and optionally `ANDROID_VR`) whose formats expose plain URLs without PO tokens. The tradeoff is that YouTube can change policy/enforcement and bot-check those clients.

### 6.2 yt-dlp PO-token provider plugin approach

Sources: `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/pot/` (`provider.py`, `_provider.py`, `_director.py`, `cache.py`, `_builtin/webpo_cachespec.py`) and `_video.py` lines 2805–2983, 3219–3263, 3342–3353, 3640–3910, 4410–4450.

Architecture:

- **Provider API:** `PoTokenProvider` subclass (suffix `PTP`) implements `_SUPPORTED_CONTEXTS` (`GVS`, `PLAYER`, `SUBS`), `_SUPPORTED_CLIENTS` (e.g., `WEB`, `MWEB`, `TVHTML5`, `WEB_EMBEDDED_PLAYER`, `WEB_CREATOR`, `WEB_REMIX`, `TVHTML5_SIMPLY`, `TVHTML5_SIMPLY_EMBEDDED_PLAYER` for WebPO), `_SUPPORTED_EXTERNAL_REQUEST_FEATURES` (proxy schemes, source address, TLS verification), and `_real_request_pot(PoTokenRequest) -> PoTokenResponse`. `PoTokenRequest` carries context, `innertube_context`, host, session index, player URL, video webpage, internal client name, authentication flag, visitorData, dataSyncId, video_id, `_gvs_bind_to_video_id` (experiment), cookie jar, proxy/headers/timeouts/source-address/TLS settings. Providers are registered with `register_provider` and ordered by `register_preference`.
- **Director/cache:** `PoTokenRequestDirector` validates requests, optionally bypasses cache (`bypass_cache=True`), asks providers, and caches valid tokens. `PoTokenCache` uses `PoTokenCacheSpecProvider` (built-in `WebPoPCSP` / `webpo`) to derive a cache key from content binding type/value (`visitor_data`, `visitor_id`, `datasync_id`, `video_id`), `ip` from `innertube_context.client.remoteHost`, `source_address`, and `proxy`; default TTL 21600 s (6 h). The cache is local to yt-dlp (memory/disk providers; built-in memory cache), and `clean_pot()` normalizes/strips invalid characters/base64url form.
- **Policy-driven fetching:** yt-dlp only fetches when a policy is required/recommended and `fetch_pot` allows it (`auto` default fetches only when `required=True`; `always` fetches recommended too; `never` disables). Manual `--extractor-args "youtube:po_token=web.gvs+TOKEN"` bypasses providers; missing required tokens cause formats to be skipped with a debug/warning pointing at `--extractor-args` and the PO Token Guide, unless `formats=missing_pot`.
- **Token attachment:** player context token goes in `serviceIntegrityDimensions.poToken` (`_video.py` line 3040); GVS token is appended as `pot=<token>` to HTTPS URLs (line 3737) or `/pot/<token>` to HLS/DASH paths (lines 3862, 3900); subtitles get `pot`/`potc=1`/`c=CLIENT`. A `web` GVS token is bound to visitorData (or DataSyncId when authenticated) unless the experiment flag `html5_generate_content_po_token` sets `_gvs_bind_to_video_id=true`, in which case it is bound to the video ID. For `ANDROID`/`IOS`/`ANDROID_VR`, `not_required_with_player_token=True` means providing a player token satisfies GVS policy; for web-family clients it does not. For HLS, yt-dlp also solves `n` challenges in manifest URLs if a JS runtime is available.
- **Installed state:** no `yt_dlp_plugins` directory exists on this machine, so yt-dlp has **no PO-token provider registered**; its built-in policy/cache framework is present, but tokens can only be supplied manually or via a user-installed plugin. The yt-dlp wiki (fetched 2026-12-20; updated 2026-07-12) recommends PO-token provider plugins, noting manual extraction is no longer recommended because tokens are often bound to video ID; it lists `bgutil-ytdlp-pot-provider` (Brainicism/BgUtils-based) and `yt-dlp-getpot-wpc` (browser-based) as featured third-party plugins. It also documents the BgUtils/WebPO flow (WAA Create/GenerateIT/WebPoMinter) essentially matching Grayjay's local flow.
- **Rate/security notes:** PO-token providers make requests to `jnn-pa.googleapis.com` and/or YouTube/your browser; they must be trusted third-party code, handle proxy/IP binding (`ip`, `sa`, `px` in cache key), and should not be mixed across IP/proxy because tokens are bound to the request/visitor identity. yt-dlp warns that tokens from one platform (Web BotGuard vs Android DroidGuard vs iOS iOSGuard) are not interchangeable.

### 6.3 Why the pure-Rust/no-JS path avoids this - and what changing would require

The current Vidi path (`VISIONOS` + `IOS_PRODUCER`, and potentially `ANDROID_VR`) relies on clients whose policy entries do not require a GVS/player token (or where enforcement is currently not active) and whose `/player` responses expose plain `url` fields that need no `n`/signature JS decryption. In probe on 2026-12-20 all three returned direct URLs and 206 Range responses with no `pot` parameter and no JS runtime. This is why Vidi is lightweight and works without cookies or a browser.

If Vidi ever needs to change that, the options and tradeoffs are:

| Approach | What it needs | Pros | Cons |
|---|---|---|---|
| Keep token-less direct clients (current) | No JS, no cookies, no plugins | Small, pure Rust, fast; already works on 2026-12-20 probes | Fragile to policy/experiment changes, bot checks, SABR-only enforcement, made-for-kids exclusions; client versions must track YouTube |
| Delegate to yt-dlp for hard cases | yt-dlp fallback plus optional user-installed provider plugin / JS runtime | Reuses ecosystem; Vidi remains no-JS by default; auth cookies/rotation handled by yt-dlp | External dependency/user setup; yt-dlp may still fail without plugin/JS; errors need classification |
| Call an external PO-token helper service (e.g., bgutil/provider-compatible HTTP/CLI) | Sidecar process, trust/config, HTTP client, token cache/binding | Keeps Vidi binary Rust-only, isolates JS/VM to helper | Still a JS/VM/runtime in another process; setup/packaging complexity; network/token binding (visitorData/DataSyncId/ip) and expiry/caching must be implemented in Vidi; security review |
| Embed a JS engine and BotGuard flow natively | JS engine (QuickJS/Boa/etc.), WAA `Create`/`GenerateIT`, interpreter/VM execution, minter binding, cache/refresh, n/sig solver for JS-player clients | Single binary, no external helper | Very high maintenance and fragility, obfuscated VM JS, frequent YouTube breaks, larger binary/security surface; contrary to "no JS runtime" design goal |

Do not propose requiring JS in Vidi unless the tradeoffs above are explicitly accepted. The least disruptive resilience improvement is to keep the no-JS direct path, add a typed error/backoff/fallback policy, optionally add `ANDROID_VR` as a last-resort tokenless profile, and leave PO-token/plugin/auth support to opt-in yt-dlp fallback.

---

## 7. User-facing error classification and graceful fallback design

### 7.1 Proposed classification (map raw InnerTube/mpv signals to user meanings)

`parse_direct_stream` only checks `status != "OK"` and returns an `anyhow` string; `player.rs` only classifies mpv/yt-dlp log text with `PERMANENT_FAILURES`/`RETRYABLE_FAILURES`. Recommend replacing this with a structured error (conceptual; implementation is future work):

| Class | Raw signal examples | Retryable? | Recommended fallback/UX |
|---|---|---|---|
| `BotCheck` | HTTP 200, `playabilityStatus.status=LOGIN_REQUIRED`, reason contains "not a bot" (accept U+2019 apostrophe); HTTP 429/403 body/captcha if applicable; `playerCaptchaViewModel` | Not on the same fingerprint; cooldown before any retry | Do **not** refresh homepage and loop all profiles. Try at most one alternate client if no recent cooldown, otherwise stop, record a short cooldown for `(video, client)` or global, show "YouTube is asking for sign-in / bot verification. Wait a few minutes, open in browser, or try yt-dlp fallback." Keep the video available for later retry. |
| `AuthRequired` subtypes: `Private`, `MembersOnly`, `AgeRestricted`, `SignIn` | `LOGIN_REQUIRED`/`UNPLAYABLE` reasons: private, "Join this channel...", "Sign in to confirm your age"/`AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED`, "Please sign in"/community gate | No (unless user opts into auth/embed fallback) | No retry loop. Message names the actual reason. If `AgeRestricted`, optionally note embeddable-video workaround or yt-dlp-with-cookies path; private/members require account cookies; do not conflate with bot check. |
| `RegionRestricted` | `UNPLAYABLE` "The uploader has not made this video available in your country" (and yt-dlp geo reason) | No | "Not available in your region." No retry, no cookie suggestions. |
| `Unavailable` | `UNPLAYABLE`/`ERROR`: "Video unavailable", "This video is not available", removed, premiere, made-for-kids client restriction | No for same client; maybe one alternate client for client-specific unavailability | "Video unavailable." If reason indicates made-for-kids/unavailable on `VISIONOS`/`ANDROID_VR`, try `IOS_PRODUCER` once; otherwise stop. |
| `RateLimited` | HTTP 429, HTTP 402, `Retry-After`, reason "This content isn't available, try again later", repeated 403/5xx from player/media | Yes, with backoff and global cooldown | Honor `Retry-After`; otherwise exponential backoff with full jitter; 60-min cooldown guidance for "try again later"; show "YouTube is rate-limiting requests; retrying in Ns" or stop and let user retry later. Do not rotate visitorData rapidly. |
| `SessionInvalid` | Homepage non-2xx, missing API key/visitorData/STS, malformed `ytcfg`, HTTP 401/403 on API, `loggedOut` response when expecting session | Once after cooldown/only if session genuinely stale | Refresh one session snapshot single-flight; if refresh fails, surface network/session error; never loop refresh. |
| `TransientNetwork` | Timeouts, connection reset/DNS/TLS, HTTP 5xx/408, empty/truncated JSON | Yes, capped (e.g., 3 attempts) | Exponential backoff with jitter; fall back to yt-dlp once for playback if still failing; show network error. |
| `TransientMedia` (playback stage) | mpv log `Failed to open ...googlevideo.com`, HTTP 403/404/5xx, audio-only refusal | Yes (existing retry logic) | Keep existing non-destructive retry; refresh stream once; if still failing, allow one yt-dlp fallback unless user disabled it. Distinguish from API bot check. |
| `FormatUnavailable` | `status=OK` but no `url` formats, only `serverAbrStreamingUrl`, DRM `drmFamilies`, missing `pot`/POT required, HLS-only no URL | Sometimes by another client | Try next client once; if none, fall back to yt-dlp once; message "YouTube returned no direct stream (format/DRM/PO token may be required)" rather than "bot check". |
| `ParseError` | Invalid JSON, missing expected fields | Maybe one retry on transient JSON | Log safely (no body/cookies); fallback once. |
| `PermanentPlayback` | Log contains permanent refusal/Vidi's not a bot/private/geo/membership/premiere strings | No | Surface summary; do not retry. |

Important string details:

- The bot reason in raw JSON uses a typographic apostrophe `you’re` (`\u{2019}`), while some logs use straight `you're`; match both or match `"not a bot"` plus status.
- `PERMANENT_FAILURES` currently includes `"Sign in to confirm you"` which matches both bot check and age confirmation (`"Sign in to confirm your age"`), and `"not a bot"`; classification should not rely on that substring order for distinguishing `AgeRestricted` vs `BotCheck`.
- `parse_direct_stream` should inspect `playabilityStatus.reason`, `errorScreen.playerErrorMessageRenderer.reason/subreason`, `playerInterstitialRenderer`, `playerCaptchaViewModel`, `playableInEmbed`/microformat where available, and `streamingData` key presence before deciding `FormatUnavailable`.

### 7.2 Recommended direct resolution flow

For each watch request (conceptual; no code changes here):

1. Ensure a single cached session snapshot exists (single-flight refresh). Do not refresh per attempt.
2. Build ordered profiles: `VISIONOS` (full adaptive direct URLs), `IOS_PRODUCER` (H.264/mp4a fallback), optionally `ANDROID_VR` (guarded; mention made-for-kids/experiment caveats). Respect a per-profile cooldown map: skip profiles recently marked `BotCheck`/`RateLimited`.
3. For each profile at most once per watch (unless a transient network error says retry), send one player request. Stop immediately on `BotCheck`, `AuthRequired`, `RegionRestricted`, `Unavailable` that is not client-specific. No 150 ms tight retry.
4. On `OK`, require at least one playable video + audio URL format (skipping DRM as now). If `OK` but no URL formats, classify `FormatUnavailable` and try the next profile once.
5. On all profiles exhausted:
   - Surface the most specific error to the user (keep `last_error` from direct; do not discard it). If falling back to yt-dlp succeeds, great; if not, show both/primary classified reason.
   - For `BotCheck`, do not automatically run yt-dlp unless the user has explicitly opted into fallback-on-bot-check or it is not a bot-check-classified failure; if fallback is attempted, do it once with a different client list (e.g., include `android_vr`) and respect the global backoff. Avoid multiplying requests.
   - For `TransientNetwork`/`FormatUnavailable`, one yt-dlp fallback is reasonable.
6. After direct stream resolves, if mpv playback fails:
   - If log matches existing retryable media refusal (`googlevideo` 403/404/5xx/audio-only), re-resolve once (fresh URLs, same session; maybe alternate profile) and retry playback. Do not loop indefinitely.
   - If playback still fails, allow one yt-dlp fallback (currently `direct_used` prevents this); if failure is permanent/classified, skip fallback and show message.
   - If the failure is direct media **403** (CDN), distinguish it from Player API bot check: it's a different server, usually transient per README, and does not mean the video is bot-gated.
7. If `resolve_direct_stream` returns a `DirectStream`, do not also run yt-dlp in parallel; sequential fallback only.

### 7.3 Rate-limit-friendly retry/backoff recommendations (concrete defaults)

- **Session:** global `Arc<tokio::sync::Mutex<Option<Session>>>` with single-flight refresh; TTL 15–30 minutes (instead of 5) for healthy sessions; one refresh allowed on explicit session-invalid; if a bot check occurs, do not refresh unless a cooldown elapsed and user retries. Persist `(visitorData, cookies, STS, api_key, fetched_at)`; update cookies and visitorData from response headers/`responseContext` when present rather than replacing blindly.
- **Backoff:** use exponential backoff with full jitter:
  - transient network/5xx: base 250 ms, factor 2, max 3 attempts (roughly 0.25–1 s, then 0.5–2 s), plus jitter;
  - rate limit 429/503: honor `Retry-After` if present; else base 30 s, factor 2, cap 15 min for interactive retries; if reason is `"This content isn't available, try again later"`, set a 60-min cooldown (yt-dlp's stated "up to an hour") and do not retry within the process until cooldown expires;
  - bot check: no immediate retry; cooldown for the specific `(client, video)` (e.g., 5–15 min) and global backoff if multiple videos in a row fail; do not spin new visitor IDs. If a refresh is attempted after cooldown, refresh only once with jitter (e.g., 1–2 s minimum sleep, not 150 ms).
  - `Retry-After`/cooldown should be checked before any profile loop; if a global cooldown is active, return `RateLimited`/`BotCheck` immediately without network I/O.
- **Concurrency/budget:**
  - Player resolves: sequential, one per user action; no parallel player POSTs; max 2–3 total player requests per watch (one primary + one alternate + optional media refresh) instead of up to 6 + yt-dlp multiple.
  - Homepages: at most one per process per TTL/cooldown; no homepage fetch between profiles within a resolve.
  - Feeds/list/search: reuse session visitorData/cookies/current client version; cap concurrency (existing semaphore for subscriptions is good; reduce on repeated errors); add jitter and a shared circuit breaker so a rate-limit/bot-check stops new list requests too.
  - Cap automatic retries in `watch_video` direct loop at 2 playback attempts and then one yt-dlp fallback; never retry permanently classified errors.
- **Cache/cooldown state:** distinguish "this client/video is temporarily challenged" from "video is unavailable"; a cooldown map keyed by `(client, video_id)` or `client` with timestamps; clear on session refresh/new process; expose user action "Retry later" rather than auto-looping. Persisting the last bot-check timestamp in cache could let a new Vidi launch respect cooldown, but keep it small/no secrets.
- **Observability:** debug-log classification, client, status, reason, retry/backoff decision, session age/refresh count; never log cookie/token/visitorData/Authorization values; optionally record metrics to detect YouTube policy changes (e.g., rate of `FormatUnavailable` vs `BotCheck`).

### 7.4 Concrete action items for Vidi (documentation recommendations)

1. Add a typed `PlayerError` classification in `innertube.rs` from `playabilityStatus`/HTTP status, mapping `LOGIN_REQUIRED` reasons to `BotCheck` vs `AuthRequired` vs `RegionRestricted`/`Unavailable`/`RateLimited`/`SessionInvalid`/`FormatUnavailable`/`TransientNetwork`.
2. Rework `resolve_direct_stream`:
   - remove the 3×2 tight loop for permanent/bot-check errors; do one attempt per profile with single session reuse;
   - treat `LOGIN_REQUIRED` "not a bot" as non-retryable within the call; optionally try one alternate tokenless profile (`ANDROID_VR`) once;
   - refresh the homepage session only once on explicit session invalid or after cooldown, never on every profile;
   - preserve the direct error when falling back and show it if yt-dlp also fails.
3. Add a proper in-memory cookie jar/session snapshot: parse `Set-Cookie` attributes, ignore expired cookies (e.g., `__Secure-YEC`), consume player `Set-Cookie`/`responseContext.visitorData`, and keep visitorData/cookies/STS coherent; raise `SESSION_TTL` and add single-flight refresh.
4. Update `post()`/list path to use the same session snapshot (`visitorData`, current WEB client version, key/cookies as appropriate) or at least current client version and visitor identity; consider a shared rate-limiter/backoff circuit breaker for all InnerTube endpoints. Verify the no-key/old-version behavior on a low request budget before changing.
5. Add `ANDROID_VR` as an optional guarded direct fallback profile (test with made-for-kids/age-gated content; respect yt-dlp's caveat that its enforcement changes). Keep `VISIONOS` primary, `IOS_PRODUCER` fallback; consider whether `IOS_PRODUCER` alone can satisfy 1080p (it has no AV1/VP9/4K, only H.264/mp4a).
6. Allow yt-dlp fallback after a resolved direct stream's playback fails and direct retry fails; keep direct media 403 (transient CDN) separate from API bot check.
7. Update README troubleshooting wording: bot check is not necessarily "the video itself is the problem"; it can be client/session/video-specific and transient. Advise waiting/opening in browser/trying yt-dlp fallback, not hammering, and mention `ANDROID_VR`/yt-dlp as escape hatches if appropriate; do not promise cookies are required.
8. If auth is ever requested, implement only the opt-in delegation design (Section 5.4 option 1) first; do not add direct cookie parsing/SAPISIDHASH to the anonymous path unless PO-token/logged-in GVS behavior is also designed and tested.

---

## 8. Open questions / re-check checklist

- Re-check `INNERTUBE_CLIENTS` policies in the installed yt-dlp source after every yt-dlp update (`_base.py` lines 71–432 and 454–482); policies are clearly changing over time (comments mention 2026.07/2026.08.17 experiments).
- Re-check whether `android_vr` still exposes direct URLs and whether version `1.65.10` triggers SABR/403 on this IP; probe showed 206 on 2026-12-20 despite the source comment about 403s.
- Re-check whether `visionos`/`ios_producer` remain tokenless and whether bot-check frequency increases with repeated Vidi use; the `jNQXAC9IVRw` challenge may be a per-video experiment or a transient risk state.
- Re-check `web_embedded` policy discrepancy between installed yt-dlp code and wiki; if Vidi ever adds an embed/age fallback, test with a low request budget.
- Re-check `__Secure-YNID` / `__Secure-ROLLOUT_TOKEN` / `VISITOR_INFO1_LIVE` behavior after YouTube changes; do not assume values are stable/required beyond identity coherence.
- Re-check whether Vidi's `post()` endpoints still accept no API key/old client version; if they start failing, adopt the session snapshot there too.
- If browser cookie import is ever considered, verify yt-dlp's current cookie export/keyring support and PO-token provider requirements on this Artix/Linux setup; do not commit real cookie/token artifacts.

---

## Appendix A: Local reference map

| Path | Relevant lines / contents |
|---|---|
| `src/innertube.rs` | 9–20 `http_client`; 22–31 WEB client context (old `CLIENT_VERSION`); 33–69 direct profiles/UAs; 156–173 `collect_cookies`; 192–279 session cache/fetch (300 s TTL, visitorData/STS); 309–427 `parse_direct_stream` (`status != OK` generic error, DRM skip, requires `url`); 459–508 `fetch_player_data`; 510–546 `resolve_direct_stream` (3 attempts × 2 profiles, 150 ms); 548–563 `post` (no visitor/cookies/key, old WEB version) |
| `src/events/actions.rs` | 53–82 `attempt_watch_direct`; 84–148 `watch_video` (direct retry loop, dropped direct error, yt-dlp fallback only if `!direct_used`, `should_retry_playback` gating) |
| `src/player.rs` | 813–815 `YTDLP_CLIENTS = "visionos,web"`, fallback `"web"`; 958–990 `PERMANENT_FAILURES`/`should_retry_playback`; 725–748 playback error summary |
| `src/config.rs` | 43 default `ytdlp_client`; 602–606 config comment on pinning clients |
| `README.md` | 193–217 direct playback/yt-dlp client pin; 244–280 troubleshooting (bot check wording) |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_base.py` | 36–94 policy dataclasses/web policies; 97–432 `INNERTUBE_CLIENTS`; 454–482 defaults; 704–721 PREF/SOCS; 806–875 cookie auth/SAPISID; 989–1028 auth/API headers; 735–741 login OAuth/password unsupported; 1059–1082 ytcfg fetch |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/_video.py` | 144–148 default clients; 2805–2983 manual/fetch PO tokens; 2866–2929 visitor/DataSync binding; 2986–3013 age/community/unplayable/error predicates; 3070–3121 client selection/auth cookie filtering; 3129–3336 player response loop and fallbacks; 3342–3353 PO-token format skip warnings; 3414–3418 `gvs_pot_required`; 3650–3710 HTTPS formats/itag18 exception; 3720–3910 pot attachment/HLS/DASH; 4220–4247 error/rate-limit/login hint handling; 4410–4450 subs POT |
| `/usr/lib/python3.14/site-packages/yt_dlp/extractor/youtube/pot/` | `provider.py` provider API/request/response; `_director.py` director/cache; `cache.py` cache spec/TTL; `_builtin/webpo_cachespec.py` webpo cache key bindings/default TTL 21600; `utils.py` WEBPO_CLIENTS/content binding |
| `/tmp/opencode/grayjay-youtube/YoutubeScript.js` | ~490–660 context/auth init/saveState; ~580–640 `renewAuthentication`; 1155–1290 `YTSessionClient`/`getClientInit`; 1390–1445 login fallback; 4575–4581 `throwIfCaptcha`; 7714–7735 auth headers; ~9300–9320 `getBGDataFromClientConfig`; ~13725–13925 `BotGuardBrowserGenerator`; ~13930–14180 `BotGuardGenerator`/WAA flow; ~13340–14300 PO mint/caching/tryGetPOT |
| `/tmp/opencode/grayjay-youtube/YoutubeConfig.json` | Version 383; settings `allowLoginFallback`, `detect_session_pot`, `use_html5_livestreams_pot`, etc.; package requirements include optional Browser. |

## Appendix B: External sources consulted (2026-12-20; treated as untrusted data)

- yt-dlp PO Token Guide wiki: <https://github.com/yt-dlp/yt-dlp/wiki/PO-Token-Guide> (page edited 2026-07-12) - PO Token contexts, current client enforcement table, provider plugin recommendations, content binding/lifespan.
- yt-dlp FAQ: <https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp> (edited 2025-11-18) - browser cookie import, same-IP/UA advice, 429/402 soft-block behavior.
- LuanRT/YouTube.js issue #1119 (search result, 2026-01-15) - community report of `LOGIN_REQUIRED` bot checks across WEB/ANDROID/iOS/WEB_EMBEDDED, TV_EMBEDDED workaround, PO-token/cookies discussion; not authoritative for current YouTube policy.
