# 18 — Direct media delivery: Googlevideo URLs → localhost proxy → mpv/ffmpeg (ironclad audit)

Research and documentation only. No source files, git state, commits, or user
configs were modified. Temp artifacts are under `/tmp/opencode/it-media/`.

Snapshot: 2026-12-20, current uncommitted working tree (`v0.6.11` + direct
playback work; `src/stream_proxy.rs`, `src/innertube.rs`, `src/player.rs`,
`src/events/actions.rs`, `src/download.rs`). Other worktree changes were in
flight while this audit was written, so line numbers may drift by a few lines;
verify against the named function, not only the number.

Legend:

- **[V]** verified in current Vidi source, local fixtures, installed
  `yt-dlp 2026.12.12` source, or a local `mpv v0.42.0` / `ffmpeg n9.1` check.
- **[R]** reference from local yt-dlp source or prior docs 01–14; not re-probed
  live in this pass.
- **[P]** proposal / concrete design, not implemented.
- **[?]** needs a controlled live/local measurement before relying on it.

No live YouTube/googlevideo requests were sent during this audit. Raw signed
URLs, cookies, API keys, visitorData and PO tokens are deliberately not copied
into this document. The sanitized fixture inventory is
`/tmp/opencode/it-media/fixture-url-inventory.txt` (query names only, no
values); source line map is `/tmp/opencode/it-media/source-map.txt`.

---

## 0. Executive summary / highest-value findings

| # | Sev | Finding | Evidence | Fix |
|---|---|---|---|---|
| 1 | **High** | Media transport deliberately uses a fresh connection per range (`pool_max_idle_per_host(0)` + `Connection: close`). An attempted keep-alive reuse produced local 502/upstream failures after roughly 20 MB. Googlevideo closes HTTP/1.1 connections/limits per-connection transfer even when advertising keep-alive; our strict validation turns transport/status failures into local 502 before headers or a silent mid-body close afterwards. | `[V]` current `stream_proxy.rs:149-170`, `open_upstream` `:625-681`; `[?]` exact 20 MB trigger; `[R]` Invidious-companion #403 (googlevideo closes connections after `videoplayback`, dead pooled connections), large-range throttling reports | Keep fresh connection per range as safe default. If reuse is attempted later, rotate connections after ≤8–16 MiB / N requests, cap pool idle timeout, never reuse after undrained body/error, retry once on a guaranteed fresh connection, and test with a mock that closes keep-alive sockets. See §2.4 / §3.4. |
| 2 | **High** | `process`/proxy cannot distinguish "signed URL expired" from "CDN 502/truncated/timeout" in a structured way. `open_upstream` retries 403/410 only once in the sense that validation rejects them; `stream_proxy` turns every first-chunk failure into generic local HTTP 502 (`stream_proxy.rs:480-488`) and every later failure into a mid-body socket close; no error reaches `attempt_watch_direct`. | `[V]` `stream_proxy.rs:557-681`, `683-803`, `actions.rs:51-131` | Typed `UpstreamError` + `ProxyEvent`; map 403/410/401 to `Expired` (single-flight refresh once), 429 to `RateLimited` with shared cooldown, 5xx/timeouts to transient bounded retry, range mismatch to `FormatChanged`. See §3.7 / §6. |
| 3 | **High** | Direct playback can still play video silently when audio fails: proxy opens audio lazily, local `206` headers may be sent before first body byte, and `attempt_watch_direct` only checks `● Audio` after mpv exits. Also the startup watcher does not require audio track selection before declaring Healthy. | `[V]` `actions.rs:125-130`, `player.rs:845-875`, proxy sends headers before reading first upstream body (`stream_proxy.rs:492-503`) | Buffer first non-empty body byte before writing local headers (return local 502/503/403/429 if it fails); proxy emits `TrackFirstByte`/`TrackFailed`; require audio track selected for audio-required streams; watchdog stops mpv via IPC if audio never opens/fails. See §3.6 / §5.2. |
| 4 | **High** | `parse_direct_stream` accepts any direct `url` including `n=` challenge URLs, and does not record itag/mime/length/lastModified/audio-track identity/expiry. `VISIONOS` currently gives no `n` [V], but a future profile/response with `n` will be accepted and silently throttled/403'd instead of being rejected or refreshed with a pinned format. | `[V]` `innertube.rs:409-420`, `527-613`; fixture inventory shows TVHTML5/TV_SAMSUNG/MWEB all URLs have `n=`, VISIONOS has none | Add URL capability inspector (`has_n`, `has_pot`, `sabr`, `expire`, `itag/clen`); reject `n` URLs when no JS solver exists; add pinned metadata for refresh matching (doc 06). See §2.2 / §2.7. |
| 5 | **High** | Keep-alive incident also exposes `probe_source`/validation dropping response bodies without draining; with pooling, a probe `bytes=0-0` or a rejected 4xx/5xx/odd-200 body could poison/reuse a half-read connection. Current `pool_max_idle_per_host(0)` hides this by closing every request. | `[V]` `stream_proxy.rs:193-238`, `564-615`, `625-681` | If pooling ever enabled: ensure every response is fully drained or connection explicitly closed; on any rejected response use `Connection: close`/fresh client; add mock test where probe/validation drops body. See §2.4 / §3.4. |
| 6 | **High** | Range/Content-Range validation is improved but still loose/edge-buggy: `validate_upstream_response` accepts `Content-Range end <= requested end` with mismatched `Content-Length` smaller than expected, does not require `resp_end == end`, does not verify `Content-Type`, and `parse_range` is case-sensitive on `bytes=`. `probe_source` does not reject `Content-Encoding` or validate 200 body semantics. | `[V]` `stream_proxy.rs:172-190`, `564-615`, `805-846`; docs 05/09/13 | Strict validators + unit/mock tests: exact requested span or explicit short-range handling, `Content-Length` equals span, `Content-Encoding: identity`, `Transfer-Encoding` rejected on 206, case-insensitive range unit, `checked_sub`, HEAD skips upstream. See §3.3. |
| 7 | **High** | Retry amplification still possible across layers: proxy `open_upstream` 3 attempts per chunk × 4 prefetch + audio; body retry loop 4 failures each calling `open_upstream`; mpv/libcurl retries a truncated local body 5×; then `watch_video` retries direct + up to 3 yt-dlp client attempts. No shared cooldown, no global upstream semaphore, no cancellation per seek. | `[V]` `stream_proxy.rs:625-681`, `683-803`; `actions.rs:133-267`; local `341-348` | Single attempt budget per range, shared `CooldownGate`, jitter/Retry-After, global upstream semaphore, per-connection `CancellationToken`; proxy returns valid HTTP errors before headers and uses transparent retry while headers not sent; controller stops on bot-check/rate-limit and bounds total attempts. See §3.4/§3.5/§6.3. |
| 8 | **Med-High** | Local proxy cancels listener on drop now (good), but a connection's prefetched chunk tasks are not cancelled when that connection ends (seek/client disconnect); they remain tracked globally until `StreamProxy` drop or upstream read timeout, wasting CDN connections/quota during seeks. | `[V]` `stream_proxy.rs:26-35`, `731-803`; `spawn_tracked` only aborts on proxy drop | Per-connection `JoinSet`/child cancellation token; abort chunk tasks on handler return/write error; global upstream semaphore. See §3.5 / §3.7. |
| 9 | **Med-High** | mpv/audio/fallback semantics are still log-scraping driven. `playback_error_summary` misses `Failed to recognize file format.` / `Transferred a partial file`; watcher has 20 s startup deadline and no mid-stream monitoring; direct resolution error is often obscured by yt-dlp log; `watch_video` falls back to yt-dlp even after bot checks (amplification). `PLAYER` config still ignored by direct/fallback mpv args (hardcoded `"mpv"`). | `[V]` `player.rs:830-958`, `1180-1195`, `1285-1324`; `actions.rs:133-267` | Typed log scanner + proxy events, persistent ring log on failure, audio-required gate, botcheck/rate-limit fallback suppression, bounded attempt budget, honor configured player/gate direct on `is_mpv_command`. See §5 / §6. |
| 10 | **Med** | `StreamProxy` hints/security: `validate_upstream_url` blocks private literal hosts but not DNS resolution/rebinding; redirect policy allows any public `http`/`https` target, not just `*.googlevideo.com`, and reqwest auto-referer is not disabled (signed URL could leak in `Referer` on redirect). | `[V]` `stream_proxy.rs:98-170` | Restrict redirects to `https` + `*.googlevideo.com` (and manifest hosts for live), set `.referer(false)`, reject downgrade, consider resolved-IP check, cap redirects. See §2.6. |
| 11 | **Med** | `download()` already rejects passthrough and uses temp+rename now [V], but has no proxy event/typed error, no retry after expired/format-changed refresh, no timeout/cancel for ffmpeg, and downloads compete with playback for resolve/media concurrency. | `[V]` `download.rs:118-214`; `run_command_captured` `player.rs:992-1006` | Integrate `StreamProxy::start_with` refresh, typed `DownloadError`, bounded restart-once policy, cancellation/timeout, global request budget. See §7. |
| 12 | **Med** | SABR/UMP is not playable through the range proxy and not supported by mpv/ffmpeg; fixtures show `serverAbrStreamingUrl` (`sabr=1`) and `videoPlaybackUstreamerConfig` on VISIONOS/WEB/ANDROID. Current code never uses it (correct) but lives pass it through as manifests, and live `hlsManifestUrl` is passed directly to mpv with only UA — no `n` path rewrite, no `/pot/`, no Referer/cookie options, no `n` detection. | `[V]` `innertube.rs:724-758`, `actions.rs:70-95`; fixture inventory; `[R]` yt-dlp `_video.py:3850-3919` | Treat SABR-only responses as `NoFormats`/fallback; document live HLS/DASH limits; add manifest capability check (`/n/`, `/pot/`, expiry) and optional headers; post-live/offline/upcoming classification. See §4. |

---

## 1. Current direct delivery map (verified)

### 1.1 Flow

```
watch_video (src/events/actions.rs:133)
  for direct attempt in 0..2:
    while_buffering(resolve_direct_stream(video_id, quality))        [innertube.rs:760]
      -> cached_player_session (300 s, homepage GET)                [innertube.rs:294]
      -> for profile in [VISIONOS, ANDROID_VR, IOS_PRODUCER]:
           POST /youtubei/v1/player -> DirectStream | ResolveError  [innertube.rs:657]
      -> live? manifest_direct_stream (passthrough=true)            [innertube.rs:724]
      -> parse_direct_stream (adaptive video+audio or muxed)        [innertube.rs:527]
    attempt_watch_direct(stream, resume)                            [actions.rs:51]
      if passthrough: mpv direct on manifest URL + UA (no proxy)
      else:
        join!(StreamProxy::start(stream), sponsorblock fetch)
        mpv_direct_watch_args(proxy.video_url, proxy.audio_url, title)
        push --chapters-file / --log-file / --start / --input-ipc-server
        launch_player_status_watched -> mpv (log file watched 20 s)
        drop(proxy); read log; check "][cplayer] ● Audio" [post-exit]
  if not played: yt-dlp + mpv attempts ["", primary, "visionos,web", "web"]
  final error: playback_error_summary(log) / direct_error
```

Downloads (`src/download.rs:118`): `resolve_direct_stream` → reject
`passthrough` → `StreamProxy::start` → `ffmpeg` on proxy URLs (temp `.part`,
rename) → on failure fall back to yt-dlp in `actions.rs`.

Non-YouTube Twitch/Kick VODs also call `mpv_direct_watch_args` on direct URLs
(`actions.rs:330-360`) without the proxy; they are outside this audit except
as another consumer of the same helper (no UA/headers passed there).

### 1.2 Current verified facts and gaps

| Area | Current `[V]` | Gap `[P]` |
|---|---|---|
| `DirectStream` | `innertube.rs:41-50`: single video URL, optional audio URL, base MIME, optional lengths, profile UA, passthrough flag | No video id/quality/profile/itag/full mime/lastModified/expiry/audio-track identity/captions; cannot pin refresh; cannot detect `n`/`pot`/SABR URL capability |
| Resolver | `innertube.rs:760-844`: 3 profiles × up to 2 session rounds; 150 ms sleeps; `ResolveErrorKind` internal; fallback `manifest_direct_stream` when `NoFormats` | Retries all profiles for permanent errors; no `FormatChanged`; `last_error` is last profile only; bot-check falls through to yt-dlp fallback in `watch_video` |
| Proxy client | `stream_proxy.rs:149-170`: per-stream reqwest, `.http1_only()`, redirect policy (max 5, private-host block), `.pool_max_idle_per_host(0)`, connect 10 s, read 30 s; requests add `Connection: close` | No `.referer(false)`, no `.gzip(false)/.brotli(false)` (Cargo features now enabled globally), redirect target not restricted to YouTube CDN; no upstream semaphore |
| Proxy HTTP surface | `stream_proxy.rs:380-555`: token path exact match `/{token}/video|audio`, GET/HEAD, host check, Origin rejected, read timeout 5 s/cap 16 KiB, 416 invalid range, 503 local connection cap, HEAD no upstream, local `Connection: close` | Local header XML/CRLF safe; multiple ranges first only; no `If-Range`; no retry-after header on 429/503; no status/error side channel; no first-byte buffering; no per-connection cancellation |
| Proxy streaming | `FIRST_CHUNK_SIZE=256 KiB`, `CHUNK_SIZE=1 MiB`, `PREFETCH=4`, 64-message bounded channels, upstream explicit bounded `Range: bytes=start-end`, `Accept-Encoding: identity`, `Content-Range` validation, retry statuses 408/425/429/5xx (3 attempts, Retry-After numeric capped 30 s), TLS error string check, body retries ≤ 4 | Accepts short/loose Content-Range/Length, accepts 200 at start 0 without full body handling with reuse, `probe_source` no Content-Encoding/200 checks, no shared cooldown, no global concurrency cap, clean EOF with progress still counts a failure but budget not shared across open+body, no typed errors |
| mpv direct | `player.rs:1180-1195`: `mpv`, title/mpris, `--audio-file`, `--ytdl=no`, `--keep-open=no`, `--force-window=no`, `--save-position-on-quit=no`, `--watch-later-directory=...`, `--msg-level=ffmpeg=error`, `--`, URL; options pushed before `--` | Hardcoded `mpv`; no subtitle args (doc 07); no referer/UA on direct proxy (not needed) but passthrough only UA; script-opts comma in title; exact order tests limited |
| Watchdog | `player.rs:830-931`: 20 s log watcher; Healthy on `AO:` or restart complete `audio=ready`; Retryable on failed open for googlevideo.com or 127.0.0.1/localhost; audio EOF rule requires `● Audio` first; done flag set when mpv launched without IPC? | No first-byte/audio-open requirement; no mid-stream watcher; only `][e][stream] Failed to open` for local; `EDL` excluded from local branch; 20 s deadline can miss slow startup; only SIGTERM group in animated path (non-animated only PID) |
| Errors | `player.rs:933-958` backwards summary; `1285-1324` permanent/retryable lists; `actions.rs:125-130` post-exit audio check; log read then deleted | Direct proxy failures often surface as generic `Failed to recognize file format`/`Transferred a partial file`; proxy error discarded; direct_error hidden if yt-dlp log exists; log removed (only log path exists during run); signed manifest URLs can enter mpv log if passthrough fails |
| Downloads | `download.rs:118-214`: reject passthrough, proxy start, ffmpeg `-nostdin -y -hide_banner -loglevel error`, temp `.vidi-*.part`, atomic rename, stderr tail; `run_command_captured` `kill_on_drop(true)`; `configure_loopback_no_proxy_tokio` | No proxy refresh/error events, no timeout/cancel of ffmpeg, no retry policy beyond caller's yt-dlp fallback, no progress, temp left if rename fails |
| Features | `Cargo.toml` now enables reqwest `json, rustls-tls-native-roots, gzip, brotli, deflate, http2` [V] (changed during this workstream), but media client never disables decompression and proxy still `.http1_only()` | Media client should explicitly disable gzip/br/deflate and reject non-identity; metadata clients should have per-phase timeouts/read timeout; verify current feature behavior |

---

## 2. Googlevideo signed URL requirements

### 2.1 URL anatomy (from saved fixtures, names only)

Observed media URLs are HTTPS `https://rrN---sn-<edge>.googlevideo.com/videoplayback?...`
(sometimes the `rr` varies; manifests use `manifest.googlevideo.com`).
Query keys observed in VOD fixtures:

| Group | Keys | Meaning / handling |
|---|---|---|
| Identity / content | `id`, `itag`, `mime`, `clen`, `dur`, `lmt`, `mt`, `xtags`, `aitags`, `ns`, `cnr`, `lmw` | `id` video identity; `itag` format id; `mime` MIME; `clen` byte length; `dur` seconds; `lmt` last-modified microseconds. `xtags`/`aitags` variant/format groups. Use for integrity/format matching, never log full values |
| Auth / expiry | `expire`, `ei`, `ip`, `sig`, `lsig`, `sparams`, `lsparams`, `pot`, `n`, `sefc` | `expire` absolute Unix seconds (~21,540–22,000 s lifetime observed; `streamingData.expiresInSeconds=21540` on all successful `aqz-KE-bpKQ` responses). `ip` binds to resolver egress IP. `sig` signs params listed in `sparams`; `lsig` signs params in `lsparams`; must not modify/reorder/renormalize those signed query params. `n` is a JS challenge value; `pot` is a GVS PO token; `sefc` likely playback/experiment token |
| Client / session | `c`, `ei`, `fvip`, `txp`, `source`, `requiressl`, `vprv`, `svpuc`, `gir`, `rqh`, `keepalive`, `ratebypass`, `epbp`, `pcm2`, `pcm2cms`, `fexp`, `xpc`, `spc`, `bui`, `cps`, `met`, `initcwndbps`, `pl`, `mh`, `mm`, `mn`, `ms`, `mv`, `mvi`, `rms`, `pcm2` | `c` identifies issuing client (e.g. `VISIONOS`, `TVHTML5_SIMPLY`, `MWEB`, `WEB`). `mn`/`mm`/`ms`/`mv`/`mvi`/`mh`/`pl`/`rms` are CDN/edge-routing hints. `keepalive=yes` is a client hint, **not** a guarantee that googlevideo keeps HTTP connections reusable. Pass URL through byte-preserving reqwest `.get(&str)`; do not reconstruct query |
| SABR / UMP | `sabr=1` on `serverAbrStreamingUrl`; `range` may be added by some tools; `videoPlaybackUseUmp`, `videoPlaybackUstreamerConfig` in playerConfig | `serverAbrStreamingUrl` is not a byte-range file URL. `sabr=1` marks server-driven ABR endpoint; see §4 |
| Cipher-only format | JSON `signatureCipher` / `cipher` (not URL query) | Contains `s` (encrypted signature), `sp` (query param name, usually `sig`/`signature`), `url`; requires JS decipher. Current parser skips formats with no `url` `[V]` |

Fixture inventory summary `[V]`:

- VISIONOS VOD (`aqz-KE-bpKQ`, `dQw4w9WgXcQ`): 27–32 adaptive formats, 100% direct `url`, **0% with `n`**, no `signatureCipher`, no `pot`; has `hlsManifestUrl` and `serverAbrStreamingUrl`; query includes `sig`+`lsig`, `clen`, `dur`, `lmt`, `ip`, `expire`, `keepalive=yes`.
- TV_SAMSUNG: 42 direct URLs, **42/42 with `n`**; no `serverAbrStreamingUrl`/HLS; full audio variants; Vidi cannot play without JS `n` solver (must reject/skip or never pick this profile).
- TVHTML5: 1 direct muxed URL (`itag=18`, with `n`), 41 SABR-only formats; `serverAbrStreamingUrl`.
- WEB / WEB_SAFARI / ANDROID: 0 direct URLs, all SABR-only; `serverAbrStreamingUrl`; `mediaCommonConfig` has `videoPlaybackUstreamerConfig`; WEB/Android URL includes `n` on ABR endpoint.
- MWEB: 1 direct muxed URL with `n`, 28 SABR-only.
- Captions: signed `baseUrl` on `www.youtube.com/api/timedtext`; keys include `expire, signature, spars, key, lang, fmt, kind, ip, ipbits, caps, opi, xoaf, xowf, ei, hl, v`; manual and `kind=asr`; no `pot` in fixtures; doc 07 has full design.
- Live fixtures in `/tmp/opencode/parity/player_live_*` were bot-check responses during this session (`LOGIN_REQUIRED`), so live manifest/auth behavior is `[R]` from docs 03/04/09 and yt-dlp source, not re-observed `[?]`.

### 2.2 `sig` / `s` / `n` / `pot` requirements without JS

**Current practical path** `[V]`: VISIONOS returns direct URLs with `sig`/`lsig`
already in query, no `n`, and yt-dlp policy marks VISIONOS/IOS_PRODUCER as not
requiring GVS PO tokens (`_base.py` client table: `REQUIRE_JS_PLAYER` false for
visionos, ios_producer; GVS PO token policy default empty/not required for
those clients). Android/Web/TVHTML5 policies require or recommend PO tokens for
many protocols; TVHTML5/TV_SAMSUNG require JS player for `n`.

Rules for Vidi:

1. **Direct URL is necessary but not sufficient.** Check query capability:
   - If `url` absent and `signatureCipher`/`cipher` present → unsupported without
     JS signature solver `[V]`.
   - If `url` present but has `n=` param → yt-dlp treats it as requiring player
     JS `n` transform; raw value may be throttled/rejected `[R]`. `VISIONOS`
     fixtures have none, so **reject/skip `n` formats** and if no format remains
     report `NoFormats`/client rejection rather than handing it to proxy `[P]`.
     (Alternative: call local `yt-dlp`/JS runner as an explicit opt-in fallback;
     do not add a JS runtime implicitly.)
   - If `url` has `pot=` (or manifest `/pot/<token>`), preserve it verbatim; do
     not strip query params. Vidi cannot mint PO tokens `[V]`.
   - `signatureCipher` `s` transform is a JS-derived permutation (`sp` selects
     `sig`/`signature` param) `[R]`; nothing in pure Rust current code handles
     it; skip.
2. **Never normalize/rewrite signed URLs.** Parsing with `reqwest::Url` to
   extract query keys for diagnostics is fine for inspection, but the actual
   request should use the original string so percent encoding/case/order of
   signed fields is not altered `[P]`. Do not append/remove `sparams`/`lsparams`
   covered fields. Extra query params (`pot`) are only appended by YouTube
   tooling when minted; Vidi does not mint.
3. **PO token policy awareness**: if a profile/format requires PO token
   (`yt-dlp` GVS policy), expect 403 on HTTPS URLs unless URL already carries a
   valid `pot`; do not retry in a loop. Treat as client rejection/fallback `[P]`.
4. **Manifest `n` / PO token**: yt-dlp rewrites `/n/<challenge>/` in HLS/DASH
   manifest paths using the JS solver and appends path suffix `/pot/<token>`
   (`_video.py:3850-3919` `[R]`). Vidi's `manifest_direct_stream` copies the
   raw URL unchanged; add detection/rejection or explicit capability error
   instead of silently passing a bad manifest `[P]`.

### 2.3 IP binding, expiry, session

- `ip` is in the query and matches the egress IP observed by YouTube at
  resolve time `[V]`; a network switch/VPN toggle or different proxy env
  between `/player` POST and media fetch can yield 403/410 or a `302` to a
  different edge (NeriPlayer note: signed URL whose IP does not match answers
  302 to another node `[R]`). Metadata (`innertube` clients) and media
  (`stream_proxy`, reqwest) must resolve proxy env consistently; child mpv
  only fetches localhost proxy (loopback `NO_PROXY` is already injected) except
  passthrough manifests, where mpv talks googlevideo directly and must share
  the same egress `[V]/[P]`. Note reqwest clients capture env at build time
  (doc 13) and static clients stay fixed; document restart requirement.
- URL expiry: ~6 h from resolution (`expire - now` ≈ 21.5k s; `expiresInSeconds`
  21540 `[V]`). Resolve near playback start; a paused mpv > expiry, long video,
  seek, or queue item restart must re-resolve. Store `expires_at` per track
  from `expire=` first, fallback to now + `expiresInSeconds - safety`; do not
  use only `Instant` across suspend/resume (wall-clock `SystemTime` is right)
  `[P]`.
- Session/cookies: `/player` uses visitorData/cookies from homepage session
  `[V]`; session cache TTL 300 s `[V]`; static files preserve same egress/IP.
  URL expiry and session expiry are independent; refreshing URL needs a fresh
  `/player` response (ideally same visitor/session, same pinned client).
- Downloads/playback concurrency: multiple concurrent direct resolutions
  (download + play + queue) share session mutex in `cached_player_session` now
  serialized (lock held across fetch? current code holds `guard` across
  `fetch_player_session().await` `[V]` — yes `let mut guard = cache.lock(); ...
  let session = fetch_player_session().await?;` so single-flight serialization
  exists but one slow fetch blocks all; no rate-limit cooldown). Add shared
  cooldown/budget `[P]`.

### 2.4 Throttling, range limits, and the keep-alive ~20 MB 502 incident

#### Observed / reference behavior

- **Bounded Range is mandatory.** Googlevideo serves bounded range requests at
  line speed; large single/open-ended requests get throttled hard (reports:
  >~12 MB or open-ended `Range: bytes=0-` → ~32 KiB/s; `Range:
  bytes=0-7999999` fast; `bytes=0-15999999` throttled `[R]`). yt-dlp avoids
  this by requesting 10 MiB chunks (`CHUNK_SIZE = 10 << 20` in
  `extractor/youtube/_video.py:3375,3410,3770`) and by using a fresh/ordinary
  HTTP request per chunk; its native downloader sends `Connection: keep-alive`
  by default (`networking/_requests.py:311`) but each chunk is 10 MiB and
  yt-dlp has retry/error handling `[R]`.
- **Unsolved `n` causes throttling/rejection** `[R]`; no pure-Rust solver in
  Vidi. Reject `n` formats.
- **Per-connection/keep-alive behavior.** An earlier keep-alive attempt in this
  workstream (removing `Connection: close` / `pool_max_idle_per_host(0)`)
  produced 502s after roughly 20 MB of playback `[user-observed; no saved log
  artifact at this snapshot]`. The concrete root-cause mix `[R]/[?]`:
  1. **Googlevideo closes pooled connections.** Invidious-companion #403
     (reported 2026-11) diagnosed googlevideo closing the connection after
     answering `videoplayback` even with `connection: keep-alive`; Deno/HTTP
     pools put the dead socket back, next request fails with peer-closed/
     TLS close_notify; with a proxy that sent 206 before fetching body, clients
     saw empty 206. Our reqwest/hyper HTTP/1 pool has the same stale-pool race:
     a request written to a closing socket fails or gets an edge error; our
     `open_upstream` retries 3 times with 100–200 ms sleeps and then returns
     local `502 Bad Gateway` (or closes mid-body if headers already sent).
  2. **Per-connection byte/request cap or server-side throttle.** ~20 MiB is
     consistent with a per-connection data/request limit or connection lifetime
     expiry on a GVS edge; sequential 1 MiB chunks on one reused connection
     reach the cap after ~20 requests while every fresh connection starts
     clean. Exact threshold is `[?]` and may vary by edge/experiment.
  3. **Our pool/reuse hygiene:** `probe_source` reads only headers/0–0 body and
     drops the response; `validate_upstream_response` rejects non-206/4xx/5xx
     without draining; a 200-at-start0 response can be dropped before full
     body. With keep-alive, any undrained body/error response leaves the
     connection unusable or reused incorrectly (hyper normally handles close on
     drop, but error/validation paths combined with server-closes make this
     fragile). `Connection: close`/pool off sidesteps all of it.
  4. **Prefetch concurrency multiplies the failure:** 4 prefetched chunk tasks
     + audio run concurrently; if pooled connections go stale/throttled, several
     fail in lockstep, each retries 3×, and the local proxy returns 502s in a
     burst. `pool_max_idle_per_host(0)` avoided this at cost of a fresh
     DNS/TCP/TLS per chunk.
- **Server `Connection: keep-alive` header and query `keepalive=yes` are not
  trustworthy** for reuse `[R]/[V]`; do not infer connection lifetime from
  them.
- **HTTP status from GVS:** 206 normal; 403/410 expiry/IP/PO-token/n/signature;
  416 range invalid/mismatch; 429 rate-limit (honor `Retry-After` if present);
  5xx/502/503/504 edge; 302 redirect when IP/edge changes `[R]`.

#### Safe connection/chunk policy `[P]`

Default (recommended until a controlled experiment passes):

```toml
# conceptual constants, not config yet
MEDIA_CONNECTION_MODE = FreshPerRange  # reqwest: pool_max_idle_per_host(0) + Connection: close
CHUNK_SIZE = 1 MiB                     # <= 10 MiB hard cap; 512 KiB–2 MiB tunable
FIRST_CHUNK_SIZE = 256 KiB             # 128–256 KiB good TTFB
PREFETCH = 2..4 per track              # but global upstream semaphore 4–6 total
MAX_UPSTREAM_CONCURRENCY = 6           # shared video+audio, not 5*connections
```

- Always send **explicit bounded** upstream `Range: bytes=start-end`; never
  `bytes=start-` or no Range to googlevideo. `probe_source` stays `bytes=0-0`.
  Local client may send open-ended Range; proxy converts to bounded chunks.
- Keep per-proxy client fresh with `pool_max_idle_per_host(0)`,
  `.http1_only()`, `.gzip(false).brotli(false).deflate(false)`,
  `.referer(false)`, redirect policy restricted to `https://*.googlevideo.com`
  max 3 hops (or 4) — current `validate_upstream_url` only blocks private
  hosts and allows public http/cross-host; tighten `[P]`.
- If you want connection reuse later, use an explicit **rotation** strategy,
  not an unbounded pool:
  - `pool_max_idle_per_host(1..=2)`, `pool_idle_timeout(5..=10 s)`;
  - rotate/close client after ≤ `8 MiB` or ≤ `8` successful requests per
    connection, whichever first; easier: a per-source `ConnectionPlan` that
    rebuilds the reqwest client or uses `Connection: close` on every Nth
    request, or share a client only within one chunk task's retry loop;
  - on any send/read error, retry once on a **guaranteed fresh** connection
    (new client or `Connection: close` request); never retry on the same
    pooled connection; do not count the stale-pool retry against content
    failure budget more than once;
  - fully consume or explicitly abort+discard any 4xx/5xx/odd body before
    reuse; reject any 200/206 validation failure with connection close;
  - benchmark against a local mock that closes sockets after N responses/bytes
    and a mock that returns 502 on reused socket; only then consider a single
    controlled live request with counters (no URL logging).
- Prefer fresh connections over H2 for media until measured; HTTP/2
  multiplexing may concentrate per-connection limits/head-of-line and is `[?]`.

### 2.5 HTTP status semantics and classification `[P]`

| Upstream status | Meaning | Retry? | Proxy action |
|---|---|---|---|
| `200` | Range ignored/full body (or no Range) | only if `start == 0` and bounded body verified; otherwise format/protocol error | Accept only at offset 0 and treat as body from 0; ensure extra bytes beyond requested end are drained/connection closed, or reject if `Content-Length` > requested span when client asked Range; do not silently stitch at nonzero offset |
| `206` | Partial content | Validate `Content-Range` start/end/total and `Content-Length`, `Content-Encoding: identity` | Stream; mismatch → `RangeMismatch`/`FormatChanged`, no bytes |
| `301/302/303/307/308` | Edge redirect / `cms_redirect=yes` / IP mismatch | followed by controlled redirect policy | Up to 3–4 hops only to `https://*.googlevideo.com` (or manifest host for live); no Referer leak; preserve Range/UA; cache final edge URL per source optionally with fallback to original once |
| `400/401/404/405/410/451` | Bad/expired/permission/removed | 401/403/410 → `Expired` once refresh; 400/404/405/451 permanent | Do not hammer; typed error; close/return 4xx locally before headers |
| `403` | Very common: expired URL, IP/UA/client mismatch, missing PO token, unsolved `n`, rate-limit/edge policy | **Do not generic retry.** One refresh attempt for expired URL if budget and pinned identity matches; then fail typed | Local 403/502 with reason event; never loop same URL |
| `416` | Range not satisfiable / total mismatch | no | Re-probe/format changed path or local 416; record total mismatch |
| `429` | Rate limited | Yes bounded, honor numeric/date `Retry-After`; shared cooldown; do not trigger URL refresh immediately | Return local 503/429 with Retry-After if before headers; otherwise close + event; budget |
| `408/425/500/502/503/504` | Transient/edge | Yes bounded exponential+jitter, Retry-After on 503; shared cooldown | Same |
| `3xx` loop/other | unsafe | no | permanent `Redirect` error |
| Body read error/early EOF/Content-Length mismatch | `BodyTruncated` | retry from byte offset with new bounded Range, bounded count/backoff | Keep headers only if before local headers; after headers close mid-body + emit event |
| TLS cert / DNS / connect refused / abandoned | permanent/fresh retry | TLS/DNS no retry (or one fresh-connection retry for connect); classify | Typed error; local 502/504 before headers |

### 2.6 CDN host/redirect rules `[P]`

- Allow only `https`; if manifest live passthrough, allow `manifest.googlevideo.com`
  and `*.googlevideo.com`.
- Redirect policy currently in `stream_proxy.rs:149-170` allows any public
  host and both http/https; replace with `allowed_media_host(url)`:
  scheme == `https`, host == `googlevideo.com` or endswith `.googlevideo.com`
  (and optionally `manifest.googlevideo.com`). Reject downgrade, credentials,
  non-YouTube hosts. On final redirect target, disable `.referer(false)` to
  avoid leaking signed query in `Referer` (reqwest default `referer(true)`).
- Redirects can be per-request (edge assignment changes) or cached by original
  URL for a bounded TTL (e.g., 10 min) per source; if cached target fails/403/5xx,
  retry original URL once, then fail `[P]`. Do not carry cookies to CDN (media
  requests should send only UA, Range, Accept-Encoding: identity; no
  Cookie/Referer/Origin).
- If googlevideo redirects due to IP mismatch, refreshing URL alone may not
  fix; surface `IpMismatch`/proxy config hint if redirect target host differs
  or repeated 302/403 `[?]`.

### 2.7 Concrete URL inspection design `[P]`

```rust
// src/innertube.rs (or new src/media_url.rs)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectClient { VisionOs, AndroidVr, IosProducer }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MediaUrlKind {
    Progressive,       // rr*.googlevideo.com/videoplayback, no sabr=1
    Sabr,              // serverAbrStreamingUrl / sabr=1 / videoPlaybackUseUmp
    HlsManifest,
    DashManifest,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MediaUrlInfo {
    pub kind: MediaUrlKind,
    pub host: String,             // only host; never the URL with query
    pub expires_at: Option<std::time::SystemTime>,
    pub itag: Option<u64>,
    pub clen: Option<u64>,
    pub has_sig: bool,
    pub has_lsig: bool,
    pub has_n: bool,
    pub has_pot: bool,
    pub has_sabr: bool,
    pub has_ump: bool,
    pub signature_cipher: bool,
}

impl MediaUrlInfo {
    pub(crate) fn inspect(url: &str) -> Self { /* parse with Url; query keys only; no value logging */ }
    pub(crate) fn direct_playable(&self) -> Result<(), UrlReject> {
        match self.kind {
            MediaUrlKind::Progressive => {}
            MediaUrlKind::Sabr => return Err(UrlReject::Sabr),
            _ => return Err(UrlReject::Manifest),
        }
        if self.signature_cipher { return Err(UrlReject::Cipher); }
        if self.has_n { return Err(UrlReject::NChallenge); }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlReject {
    Cipher, NChallenge, Sabr, Manifest, BadScheme, MissingExpire(/* not reject, optional */),
}
```

Rules:

- `format_direct_url` should not just return `&str`; return a candidate only if
  `MediaUrlInfo::inspect(url).direct_playable().is_ok()`, or record a
  `skipped_reason` for diagnostics (`NChallenge`, `Cipher`, `SabrOnly`).
- Add unit tests against query-key fixtures (never containing real signed
  tokens/values): `has_n`, `has_pot`, `sabr=1`, `expire`, `sparams` etc.
- `parse_direct_stream` should populate `video_meta`/`audio_meta` with itag,
  raw `mimeType`, base `content_type`, contentLength, lastModified, audioTrack
  identity/xtags, protocol; expiry from URL/`expiresInSeconds`; client profile.
- `expires_at`: parse `expire=` query value (Unix seconds) without printing;
  fallback `fetch_wall_time + expiresInSeconds.saturating_sub(30)`; wall clock
  `SystemTime`.

Tests:

```rust
#[test] fn inspects_n_and_pot_without_logging_values();
#[test] fn rejects_n_challenge_and_sabr_as_direct_playable();
#[test] fn visionos_fixture_formats_are_direct_playable_and_have_no_n();
#[test] fn expire_falls_back_to_expires_in_seconds();
#[test] fn sparse_query_order_does_not_change_inspection();
```

---

## 3. Range/chunk protocol and proxy design

### 3.1 mpv/libcurl request behavior

- mpv uses libcurl/ffmpeg HTTP for the main URL and `--audio-file`; it sends
  `Range` for seeks/probing, typically open-ended `Range: bytes=0-` or
  `bytes=X-` as verified in earlier doc 05/07 (`[V]` for proxy and local
  media experiments; exact libcurl headers can vary by version).
- The local proxy converts any client Range into bounded upstream chunks
  (first 256 KiB then 1 MiB), so mpv never sends large/open-ended requests
  directly to googlevideo `[V]`.
- Separate demuxers for `/video` and `/audio`: each connection independently
  requests byte ranges at the same timestamps; proxy serves exact byte offsets
  based on `source.total`. Both must remain on the same generation/layout.
- When mpv seeks, it may abort/close the previous HTTP connection and issue a
  new local connection with `Range: bytes=newpos-`; old proxy handler and
  prefetched chunk tasks must stop immediately `[P]`.
- mpv may issue a HEAD or initial `Range: bytes=0-0`; proxy handles HEAD
  without upstream; `bytes=0-0` returns one byte with `Content-Range` `[V]`.

### 3.2 Local HTTP contract and parsing

Current verified behavior (`stream_proxy.rs:380-555,805-846`):

- Exact routed paths `/{24-char-token}/video` and `/{token}/audio`, query
  ignored; other paths 404. `Host` must equal `127.0.0.1:<port>`; any `Origin`
  header → 403; GET/HEAD only (others 405). Token from `/dev/urandom` `[V]`.
- Header read: 5 s per read timeout, 16 KiB cap; no total header deadline
  across slow drip; no HTTP version/Transfer-Encoding validation; request body
  not drained (GET/HEAD only).
- Range: `parse_range` supports single `bytes=a-b`, `bytes=a-`, `bytes=-n`;
  clamps end to total-1; rejects `start >= total`, suffix 0, reverse, other
  units; **unit comparison is case-sensitive** (`Bytes=` rejected) `[V]`.
  Multiple ranges: first only. `total == 0` answered with 200 zero-length even
  for Range. Invalid → 416 with `Content-Range: bytes */total` `[V]`.
- Response: `Content-Type` sanitized metadata type, `Content-Length` full
  requested span, `Content-Range` only when client sent Range, `Accept-Ranges`,
  `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`,
  `Connection: close`. HEAD returns headers and does not contact upstream `[V]`.
- Connection cap `MAX_CONNECTIONS=32`; exhaustion sends `503 Service
  Unavailable` with `Content-Length: 0` and `Connection: close` (current code
  already does this; doc 13's "silent drop" is stale) `[V]`.
- First upstream `open_upstream` happens before local headers (good); if it
  fails → local 502 `send_error` (no reason/header); if it returns valid 206
  headers but body fails immediately, local 206 already sent and body is short
  `[V]`.
- Chunk path after first chunk: spawn up to 4 prefetched chunk tasks, each
  with bounded mpsc channel capacity 64 messages; chunks are written in order;
  any error closes client socket mid-body (return Ok); no error status can
  reach mpv after headers `[V]`.

Proposed local contract fixes `[P]`:

- Accept case-insensitive `bytes` (`eq_ignore_ascii_case`) per RFC 9110; handle
  whitespace strictly; use `checked_sub` everywhere; reject multi-range with
  `416` or first-range documented (mpv uses single; tests keep behavior).
- Validate request line has `HTTP/1.1`/`1.0`; reject `Transfer-Encoding`/body on
  GET/HEAD or read/drain small body; add total header deadline (5 s) and cap
  lower e.g. 8 KiB.
- Add `Date` optional no; keep no-store/nosniff.
- On 429/503 upstream before headers, return local `503`/`429` with
  `Retry-After` numeric (capped) and short reason; on 403/410 return local 403
  or 502? Use 403 if expired/forbidden so mpv log shows HTTP 403; 502 for
  proxy/upstream edge; 416 for total drift? Prefer typed event plus status;
  mpv/libcurl treats 4xx/5xx as open error. If `source.total` changed, fail
  connection and emit `FormatChanged`.
- **First-byte buffering:** wait for the first non-empty upstream body chunk
  (or an initial span up to `FIRST_BODY_BYTES`, e.g. 32–64 KiB / full first
  chunk) before writing local response headers. If upstream errors/EOF before
  that, return local `502`/`403`/`429`/`416` with reason so mpv sees a clean
  open failure and can classify; only after first bytes write headers and stream.
  This delays local headers by at most one upstream TTFB and is key for 403/
  audio-failure visibility. Tradeoff: mpv startup waits for first bytes (which
  it needed anyway) `[P]`.
- Add `ProxyEvent` first-byte/failed per track; `attempt_watch_direct` uses it.

### 3.3 Upstream validation contract (strict)

Current `validate_upstream_response` (`stream_proxy.rs:564-615`) already checks:

- `Content-Encoding` non-empty must be `identity` (for `open_upstream`; probe
  does not);
- 206: `Content-Range` parse, `resp_start == start`, `resp_end <= end` and
  `resp_end >= resp_start` (second condition redundant with parser), total
  exact, `Content-Length <= expected`;
- 200: only if `start == 0`;
- anything else error.

Tighten `[P]`:

1. `Content-Range` parser: require `bytes` case-insensitive, `start <= end <
   total`, `total > 0`, no whitespace garbage; reject `*/total` except explicit
   416 handling; checked arithmetic.
2. 206 must cover `start` exactly; decide `resp_end`: for googlevideo probe with
   explicit `bytes=start-end`, require `resp_end == end` OR treat
   `resp_end < end` as explicit short range (accepted) **only if**
   `Content-Length == resp_end - resp_start + 1`, then fetch remaining from
   `resp_end+1` (current body loop does this but should validate). Simplest
   robust: require exact requested end; if shortened, class `RangeMismatch`/
   retry-once with bounded range? GogleVideo normally returns exact for <=10
   MiB; exact requirement catches ignored/clamped ranges early. Document both;
   recommend exact for googlevideo, optional short-range support for tests.
3. If `Content-Length` present: require exact equals requested span (for 206) /
   body length; parse and reject invalid; if absent (chunked) allow only if
   `Transfer-Encoding: chunked` and track bytes until `end`; reject
   `Content-Encoding` non-identity and any `Transfer-Encoding` plus
   `Content-Length` ambiguity.
4. Reject `206` with `Content-Type` base mismatch vs `source.content_type`
   (after sanitize) or missing? If source content type was metadata/user input;
   allow mismatch only with debug warning? Better type mismatch -> `FormatChanged`
   (mime changed) to avoid corrupting demuxer.
5. For 200 at start 0: allow only if requested/no-Range semantics; if proxy
   requested `bytes=0-end` and server ignores Range returning full file, read
   only up to `end` and **drop/close** the upstream connection (never pool),
   or reject 200 and retry with fresh? GVS should 206; accepting 200 for initial
   chunk with 256 KiB end means extra unread body; with fresh connection/drop
   it's safe. Prefer reject 200 unless `end == total-1` (full requested span),
   else error `RangeIgnored` and retry/fallback; at least never reuse conn.
6. `probe_source`: require 206 + valid Content-Range (start 0, total > 0) OR
   200 with `Content-Length > 0` + identity encoding; reject any Content-Encoding
   non-identity; drain/discard nothing? response dropped; with fresh conn fine.
   Add HEAD fallback for 405/400/501/missing headers; use metadata length when
   available; probe video/audio concurrently (`tokio::try_join!`) if both
   lengths missing.
7. Validate `total` from metadata vs upstream: first mismatch should emit
   `FormatChanged`/`TotalMismatch` and trigger re-probe/refresh rather than
   generic 502.

### 3.4 Chunk/prefetch/concurrency and safe tuning

Current `[V]`: 256 KiB first, 1 MiB chunks, `PREFETCH=4`, no global upstream
semaphore; each `source` is cloned per chunk task (`Source` owns URL/UA/total/ct);
bounded channel cap 64 messages (each reqwest `Bytes` chunk becomes a `Vec<u8>`
message; memory bounded by channel depth × message size + tasks, but can still
buffer several MiB/track while paused).

Recommended defaults `[P]` (after fixing correctness first; benchmark on local
mock + one controlled live run):

- `CHUNK_SIZE = 1 MiB` (safe; hard cap ≤10 MiB; consider 512 KiB for seeks/TTFB);
- `FIRST_CHUNK_SIZE = 256 KiB` (128 KiB plausible; ensure first-byte buffering
  works with it);
- `PREFETCH = 2..=4` per track but global upstream semaphore `4..=6` shared
  across video+audio; audio (low bitrate) gets lower priority/permits so it
  doesn't starve video; when audio completes, release permits;
- `MAX_CHANNEL_BYTES`/coalesced `Bytes` channel instead of per-chunk `Vec<u8>`
  messages; preserve backpressure; bound channel by bytes (e.g., 2–4 MiB) so
  paused mpv doesn't pin huge buffers/connections; or reduce prefetch to 1–2
  while paused (hard to know pause via HTTP, but bounded channel + upstream read
  timeout limits);
- spawn prefetch only after first byte buffered/first chunk start? Current waits
  until first chunk fully written before spawning; spawning next chunks after
  first upstream response/first bytes improves pipeline (doc 05); with first-byte
  buffering, write local headers after first chunk body byte and start prefetch
  concurrently; ensure no unbounded memory;
- `read_timeout(30s)` per read is okay for slow trickle; add separate
  connect timeout 10s; no total timeout on chunk (long slow link); add
  per-connection/request cancellation on client disconnect and proxy drop;
- per-connection `JoinSet` or `CancellationToken` for prefetch tasks; abort on
  handler exit; `StreamProxy` shutdown token aborts all.

Benchmark plan `[P]`: local mock server with configurable per-connection
bytes/sec, RTT, per-connection max bytes/requests, stale keep-alive closes;
test matrix chunk 256K/512K/1M/2M × prefetch 1/2/4 × global permits 4/6/8 ×
video+audio; measure TTFB, wall time, upstream request count, max active
connections, bytes buffered during pause, seek abandon latency.

### 3.5 Slow reader, pause, seek, cancellation, retries, early EOF

- **Slow reader/pause:** `write_all_timeout` 30 s per write; mpv cache can
  read ahead 150 MiB (`mpv.conf` user), so pause after buffer full causes proxy
  writes to block; upstream prefetch tasks fill bounded channels and hold
  upstream connections open. Data is bounded but CDN connections remain open
  during pause; add cancellation when client socket closes/seek (read half
  close/write error), global upstream semaphore bounds connections; consider
  lower read timeout or 15s write timeout? `write_all_timeout` total per call
  (not idle) could kill legitimate very slow clients; use idle timeout or larger
  30–60 s; document.
- **Seek:** new local connection from new offset; old handler should cancel its
  prefetch immediately (current requires next channel send/read timeout). Add
  cancellation token per connection canceled when handler ends; abort child
  tasks; release global permit. mpv may not close old socket before opening new
  (overlap during seek), so per-proxy upstream semaphore prevents burst.
- **Retries/budget:** collapse `open_upstream` (3 attempts) and body retry loop
  (4 failures) into one budget per range request:
  - `MAX_RANGE_ATTEMPTS = 3` (initial + 2 retries) across open+body, maybe 4 for
    flaky edge; body EOF with progress resumes from `pos`; count each reconnect
    toward budget; reset? Allow a small progress-based budget e.g. total
    attempts max 4 per chunk or minimum progress ratio; cap total reconnects per
    local connection (`MAX_RECONNECTS_PER_CONNECTION = 10`).
  - Backoff full jitter: base 200 ms, factor 2, cap 4 s; honor numeric
    `Retry-After` seconds (cap 30–60 s, and if wait exceeds remaining patience
    return typed `RateLimited`; also parse HTTP-date `[P]`). Share cooldown gate
    per source if 429/503 (all prefetch tasks wait same deadline).
  - Never retry 401/403/404/410/416/451 blindly; 403/410 -> single-flight
    refresh (doc 06) once; 429 -> no refresh immediately; TLS/DNS -> no retry;
    connect/timeout -> one fresh retry maximum then typed failure.
  - Body early EOF: current code increments failure every EOF (even with
    progress) and bounds at 4 `[V]`; keep bounded but add typed `BodyTruncated`,
    progress cap, backoff; don't hammer with 4 prefetch tasks all retrying same
    status (shared gate).
- **Mid-stream failure:** after local headers sent, cannot send HTTP error;
  close socket and record typed `ProxyEvent::TrackFailed`; mpv sees partial
  transfer; controller uses event to decide restart/refresh/fallback and avoids
  letting libcurl retry 5× against same bad URL. If first-byte buffering catches
  before headers, clean HTTP error.

### 3.6 Audio/video sync and mandatory audio handshake

- `--audio-file` is a second independent demuxer `[V]`; mpv syncs timestamps;
  byte-exact proxy required. Audio failure currently may be silent (mpv exits
  0, no `● Audio`) `[V]`; post-exit synthetic check works only if log readable
  and after full playback. Design:
  - `TrackKind` first-byte/open/failed events from proxy; `ProxyStatus` tracks
    `video_opened`, `audio_opened`, `audio_failed`, bytes/requests.
  - `attempt_watch_direct` requires `stream.audio_url.is_some()` → expect
    `audio_opened` and `video_opened`; start a watchdog on `ProxyEvent`: if audio
    fails or no audio first byte within N seconds (e.g. 10–15 s) while mpv is
    running, send IPC `quit`/`stop` or SIGTERM group, return typed
    `AudioOpenFailed`; do not let video play silently.
  - `StartupLogScan` awareness of `audio_required` and only Healthy after
    `● Audio` (or proxy event) for audio-required; `audio=eof` mid-stream
    while video playing and not at content end -> `AudioEndedEarly`.
  - If audio EOF occurs when total audio bytes served == expected total and
    timestamp near end, it is normal (video may be longer); only treat as
    failure if audio bytes < expected or position far from end. Proxy knows
    bytes per track; expose completion event.
- On mid-stream restart (expired URL/format change), restart both tracks in one
  mpv process at same `time-pos`; never swap only one URL [doc 06].

### 3.7 Concrete proxy Rust design `[P]`

Suggested types (names fit current module; keep existing public fields
`video_url`/`audio_url` so `actions.rs`/`download.rs` compile while migrating):

```rust
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken; // or implement with watch/Notify if no new dep

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackKind { Video, Audio }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ByteRange { pub start: u64, pub end: u64 } // inclusive, end >= start

#[derive(Debug, Clone)]
pub(crate) enum UpstreamErrorKind {
    Expired { status: u16 },                    // 401/403/410 on signed URL
    RangeMismatch { expected: ByteRange, got: Option<(u64, u64, u64)>, reason: &'static str },
    ContentEncoding { encoding: String },
    RateLimited { retry_after: Option<Duration> }, // 429
    TransientStatus { status: u16, retry_after: Option<Duration> }, // 408/425/5xx
    PermanentStatus { status: u16 },
    TotalMismatch { expected: u64, got: u64 },
    Redirect { reason: String },
    TlsCertificate { detail: String },
    Dns { detail: String },
    Connect { detail: String },
    Timeout { phase: Phase },
    BodyTruncated { pos: u64, expected_end: u64 },
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase { Connect, Read, Write, Total }

#[derive(Debug, Clone)]
pub(crate) struct UpstreamError {
    pub kind: UpstreamErrorKind,
    pub attempt: u8,
    pub host: String,          // redacted host only
    pub track: TrackKind,
    pub range: ByteRange,
}

#[derive(Debug, Clone)]
pub(crate) enum ProxyEvent {
    TrackFirstByte { track: TrackKind, status: u16 },
    TrackFailed { track: TrackKind, error_summary: String, status: Option<u16> },
    TrackCompleted { track: TrackKind, bytes: u64 },
    RefreshStarted { generation: u64 },
    Refreshed { generation: u64 },
    FormatChanged { track: TrackKind, reason: String },
    RestartRequired { reason: String, fresh_stream: Option<Arc<DirectStream>> },
    BudgetExhausted { reason: String },
}

#[derive(Debug, Default)]
pub(crate) struct ProxyStatus {
    pub video: TrackState,
    pub audio: TrackState,
    pub generation: u64,
    pub upstream_requests: u64,
    pub upstream_retries: u64,
    pub bytes_served: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaConnectionMode {
    FreshPerRange,              // default: pool_max_idle_per_host(0) + Connection: close
    RotateAfter { bytes: u64, requests: u32 }, // explicit safe rotation experiment
}

#[derive(Debug, Clone)]
pub(crate) struct ProxyConfig {
    pub chunk_size: u64,
    pub first_chunk_size: u64,
    pub prefetch: usize,
    pub max_local_connections: usize,
    pub max_upstream_concurrency: usize,
    pub connection_mode: MediaConnectionMode,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub max_range_attempts: u8,
    pub max_reconnects_per_connection: u8,
    pub retry_base: Duration,
    pub retry_cap: Duration,
    pub retry_after_cap: Duration,
    pub first_body_bytes: usize, // e.g. 1..=64 KiB; 0 = current behavior
}

impl Default for ProxyConfig { /* values from §3.4 */ }

pub(crate) struct StreamProxy {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub status: Arc<ProxyStatus>,
    pub events: tokio::sync::mpsc::UnboundedReceiver<ProxyEvent>, // or sender+receiver split
    shutdown: CancellationToken,
    tasks: Arc<tokio::task::JoinSet<()>>,
}

impl StreamProxy {
    pub(crate) async fn start(stream: &DirectStream) -> Result<Self> {
        Self::start_with(stream, ProxyConfig::default(), None).await
    }
    pub(crate) async fn start_with(
        stream: &DirectStream,
        config: ProxyConfig,
        refresher: Option<Arc<dyn StreamRefresher>>,
    ) -> Result<Self> { /* bind, probe concurrently, serve */ }
}
```

Internal fns signature sketch:

```rust
async fn fetch_range(
    state: &Arc<Shared>,
    track: TrackKind,
    range: ByteRange,
    budget: &mut RangeBudget,
) -> Result<reqwest::Response, UpstreamError>;

fn validate_response(
    resp: &reqwest::Response,
    expected: ByteRange,
    total: u64,
    track: TrackKind,
) -> Result<(), UpstreamError>;

fn classify_reqwest_error(
    err: &reqwest::Error,
    track: TrackKind,
    range: ByteRange,
    phase: Phase,
) -> UpstreamError;

async fn handle_connection(
    socket: TcpStream,
    state: Arc<Shared>,
    conn_cancel: CancellationToken,
) -> Result<()>;
```

Key behavior changes in `handle_connection`:

1. Parse/validate request, route exact path, origin/host, GET/HEAD, Range
   (case-insensitive). `HEAD` returns headers only (no upstream).
2. Acquire local connection permit (already); acquire global upstream permit
   only around actual range fetches; if unavailable wait briefly/cancel.
3. Open first range upstream with `fetch_range` (first-chunk size 256 KiB).
   Validate strictly. If error → send explicit local error status:
   - `Expired`/`PermanentStatus(403)` → local 403 or 502 after refresh budget;
   - `RateLimited` → local 503/429 with `Retry-After`;
   - `RangeMismatch`/`TotalMismatch` → local 502 + `FormatChanged`/refresh;
   - TLS/DNS/timeout → local 502/504 without URL details.
   Emit `TrackFailed`.
4. Buffer first non-empty body chunk/up to `first_body_bytes`; if failure before
   bytes → local error status; if bytes ready → write local headers, emit
   `TrackFirstByte`, write buffered bytes, continue streaming first range and
   prefetched chunks.
5. Per-connection child `JoinSet`/`CancellationToken` for prefetch tasks;
   abort on socket write error/return; link to `StreamProxy` shutdown.
6. On mid-body failure emit `TrackFailed` with typed summary and close; if
   refresh single-flight succeeds same layout, transparently retry range from
   current `pos` once (only if headers not yet written; after headers keep
   simple close + controller restart to avoid `Content-Length` mismatch;
   header already promised full span; closing mid-body is only safe option).
7. `ProxyStatus` counters updated atomically/Mutex; `ProxyEvent` receiver in
   `attempt_watch_direct` drives audio watchdog and error display.

Refresh seam (doc 06 summary, aligned to current code):

```rust
#[derive(Debug, Clone)]
pub(crate) struct RefreshRequest {
    pub video_id: String,
    pub quality: String,
    pub client: DirectClient,
    pub pin: StreamPin,
    pub force_session_refresh: bool,
}

pub(crate) trait StreamRefresher: Send + Sync {
    fn refresh<'a>(
        &'a self,
        req: RefreshRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<DirectStream, ResolveError>> + Send + 'a>>;
}

struct Shared {
    snapshot: std::sync::RwLock<Arc<SourceSnapshot>>, // clone Arc, release before await
    refresh: RefreshCoordinator,                      // single-flight, budget, spacing
    cooldown: CooldownGate,                           // per-source/shared
    upstream: Arc<tokio::sync::Semaphore>,
    // client per config / connection rotation
}
```

`SourceSnapshot { generation, video: Arc<TrackSource>, audio: Option<Arc<TrackSource>> }`
where `TrackSource { url, user_agent, total, content_type, meta, expires_at, kind }`.
A refresh must verify itag/mime/length/lastModified/audio identity/presence
before atomic swap; format change emits `RestartRequired` and stops mixing
bytes (doc 06 §4). Proactive refresh: before a new range/open, if
`now >= expires_at - 300s` trigger single-flight refresh; min spacing 30 s;
max 4 flights per playback; at most cached-session + forced-session pinned
resolve per failure; no refresh on 429.

Tests for proxy (all local mock TCP/HTTP servers, no YouTube):

```rust
#[tokio::test] async fn proxy_rejects_non_206_at_nonzero_offset();
#[tokio::test] async fn proxy_handles_short_content_range_and_exact_length();
#[tokio::test] async fn proxy_rejects_gzip_content_encoding_on_media();
#[tokio::test] async fn proxy_first_byte_failure_returns_http_error_before_headers();
#[tokio::test] async fn proxy_audio_failure_emits_track_failed_event();
#[tokio::test] async fn proxy_403_refreshes_once_and_retries_same_range();
#[tokio::test] async fn proxy_429_honors_retry_after_shared_across_prefetch();
#[tokio::test] async fn proxy_5xx_retries_bounded_with_jitter();
#[tokio::test] async fn proxy_tls_error_does_not_retry();
#[tokio::test] async fn proxy_total_mismatch_emits_format_changed();
#[tokio::test] async fn proxy_seek_disconnect_cancels_prefetch_tasks();
#[tokio::test] async fn proxy_keepalive_stale_socket_falls_back_to_fresh_or_is_disabled();
#[tokio::test] async fn proxy_head_makes_no_upstream_request();
#[tokio::test] async fn proxy_range_parser_case_insensitive_and_no_overflow();
#[tokio::test] async fn proxy_connection_cap_returns_503_with_retry_after();
#[tokio::test] async fn proxy_upload_never_follows_redirect_outside_googlevideo();
#[tokio::test] async fn proxy_early_eof_with_progress_is_bounded();
#[tokio::test] async fn proxy_paused_client_holds_bounded_upstreams();
```

---

## 4. SABR/UMP/live HLS/DASH

### 4.1 Fields observed in fixtures `[V]`

- VISIONOS VOD: `streamingData.hlsManifestUrl` present
  (`https://manifest.googlevideo.com/api/manifest/hls_variant/expire/<val>/ei/<val>/ip/<val>/id/<val>/source/youtube/...`;
  no query string; path-based signed tokens); `serverAbrStreamingUrl` present
  (`https://rr*.googlevideo.com/videoplayback?...&sabr=1&...`); `playerConfig.
  mediaCommonConfig.mediaUstreamerRequestConfig` has `videoPlaybackUseUmp=true`,
  `videoPlaybackUstreamerConfig=<long base64 protobuf>`; `sabrClientConfig`,
  `mediaFetchRetryConfig`, `useServerDrivenAbr`, etc.
- TV_SAMSUNG: no HLS/DASH/SABR URL; 42 direct formats with `n`.
- TVHTML5: `serverAbrStreamingUrl`; only muxed itag 18 direct URL; 41 SABR-only
  adaptive formats (`url` absent, no cipher); `mediaUstreamerRequestConfig`
  `videoPlaybackUstreamerConfig`.
- WEB/WEB_SAFARI/ANDROID: 0 direct URLs; all SABR-only; `serverAbrStreamingUrl`
  and `videoPlaybackUstreamerConfig`; WEB URL has `n` too.
- MWEB: 1 direct muxed URL with `n`; rest SABR-only.
- `dashManifestUrl` not present in any saved VOD fixture; `[R]` live/other
  responses may have it.
- Live fixture probes in this pass were bot-checked (`LOGIN_REQUIRED`), so live
  HLS/videoDetails shape is `[R]`/`[?]`.

### 4.2 Can mpv play SABR/UMP via proxy or directly? `[P]/[R]`

**No, not without implementing a SABR/UMP client.** `serverAbrStreamingUrl` is
not a finite byte file and not a standard DASH/HLS manifest; it is the
server-driven adaptive bitrate (SABR) endpoint using UMP (Ustreamer Media
Protocol/UPF) framing over HTTP. Playback requires:

- POST/GET requests carrying `videoPlaybackUstreamerConfig` (base64 protobuf
  from `playerConfig.mediaCommonConfig.mediaUstreamerRequestConfig`), player
  time/reverse readahead/format selection/state, cache/sequence handling, and
  parsing protobuf/UMP frames; `videoPlaybackUseUmp` indicates UMP path;
- obeying server readahead/backoff/retry configs (`sabrClientConfig`,
  `mediaFetchRetryConfig`, `bandwidthEstimationConfig`) and handling
  init/index/media segment responses and audio/video muxing;
- likely PO token / client attestation for clients that need it.

mpv/ffmpeg/libcurl only understand HTTP byte streams/manifests; a local Range
proxy cannot invent byte offsets for SABR because there is no linear file to
range-serve. yt-dlp also does not implement SABR playback; it skips SABR-only
clients/formats and chooses clients with direct URLs (`_video.py:3696-3704`
warns "YouTube may have enabled the SABR-only streaming experiment" and
skips) `[R]`.

Therefore `[P]`:

- Keep skipping formats without `url`/`signatureCipher`; also skip profiles
  returning only SABR (record `NoFormats::SabrOnly` reason for diagnostics).
- Never pass `serverAbrStreamingUrl` to `manifest_direct_stream`/proxy/mpv.
- Treat SABR-only responses as a reason to try the next client profile (or
  yt-dlp fallback once), not a parsing error.
- Future SABR support would be a separate module implementing UMP/SABR with
  protobuf schemas and its own engine; not a proxy extension.

### 4.3 Live HLS/DASH passthrough `[V]/[P]/[?]`

Current `[V]`:

- `response_is_live` checks only `videoDetails.isLive == true` or
  `microformat.playerMicroformatRenderer.liveBroadcastDetails.isLiveNow == true`
  (`innertube.rs:750-758`); earlier bug treating `isLiveContent` as live is
  fixed (post-live VOD now goes adaptive path if `isLive` false).
- If live + `hlsManifestUrl` (preferred) or `dashManifestUrl`, `manifest_direct_stream`
  returns `passthrough=true`, video URL manifest, content type
  HLS/DASH, no lengths, profile UA. If live but no manifest:
  `NoFormats("YouTube live streams are not supported ...")`; note
  `parse_direct_stream` is bypassed for `isLive` so a live response with only
  adaptive formats also gets NoFormats (existing behavior).
- In `attempt_watch_direct`, passthrough skips `StreamProxy`, passes manifest
  URL directly to `mpv_direct_watch_args` plus `--user-agent=<profile UA>`,
  still fetches/awaits SponsorBlock segments (up to 5 s) before launch `[V]`
  (`actions.rs:62-95`); adds chapters/log; progress/resume logic still runs
  (duration None → no progress entry now because `update_entry` rejects
  duration<=0 `[V]`; `--start` only if resume exists from old malformed entry?
  `resume_position` requires finite duration >0; so likely none `[V]`).
  Post-exit audio check skipped (`stream.audio_url` None).
- If live response has `playabilityStatus` `LIVE_STREAM_OFFLINE` (scheduled/
  offline) and `isLive`/`isLiveNow` false, `parse_direct_stream` returns kind
  `Unplayable` with `LIVE_STREAM_OFFLINE: reason` — permanent; should be
  mapped explicitly to `Upcoming/Offline` and not retried across profiles/
  yt-dlp `[P]`. If `liveStreamability` present but isLive false, current code
  doesn't treat as live (changed from old docs) `[V]`.
- `playabilityStatus.status` `LIVE_STREAM_OFFLINE`/`UPCOMING`/`PREMIERE` not in
  `parse_direct_stream` special cases -> falls to `Unplayable` `[V]`.
- Manifest auth/headers:
  - `hlsManifestUrl` path carries signed `expire/ei/ip/id/...` and possibly
    `/n/<challenge>/` and `/pot/<token>` per yt-dlp; Vidi does not rewrite `n`
    or append `pot` `[V]`/`[R]`. If manifest has `/n/` or requires PO token,
    playback will fail/throttle; detect `/n/` (and `has_n`/`pot`) and report
    unsupported or apply only if a solver exists `[P]`.
  - `mpv` receives only `--user-agent`; no `--referrer`, `--http-header-fields`,
    cookies, or profile `Origin`. Whether HLS manifest/segments require
    Referer/cookies is unverified `[?]`; HLS segments may be signed separately
    and absolute URLs to other googlevideo hosts; mpv fetches them directly
    with same UA and network/env (must share egress IP with resolve).
  - Signed manifest URL must not leak into logs/UI (it contains IP/expire/
    signature tokens); currently mpv log includes URL and `--log-file` may
    contain it; error summary truncates/sanitizes? `sanitize_terminal_text`
    only strips controls, not query secrets; log deleted after read but can
    surface in error "Failed to open ..." line? `playback_error_summary`
    returns line with URL up to 160 chars (could include signed path/query);
    redact URLs in UI/log `[P]`.
- DASH: Vidi prefers HLS; DASH manifest URL would be passed to mpv similarly.
  DASH in YouTube may use SegmentTemplate/SABR/n challenges; treat as
  experimental `[?]`; test with local synthetic DASH; no DASH segments proxy.
- Proxy vs direct for manifests: finite Range proxy cannot serve live sliding
  windows/HLS segments (unless rewriting m3u8 and proxying all segments
  dynamically); current passthrough to mpv is appropriate. If you ever proxy
  HLS: fetch manifest with profile UA/headers, rewrite segment URLs to local
  token endpoints, handle relative/absolute signed URLs and live window
  refresh, preserve byte ranges, enforce IP/header consistency; out of scope
  first pass `[P]` (high complexity).
- Post-live VOD: when `isLiveContent=true` and `isLive=false`, prefer adaptive
  direct formats; if none, fall back to `hlsManifestUrl` only as explicit
  fallback, and advertise VOD quality selection `[P]`. Scheduled upcoming:
  statuses `LIVE_STREAM_OFFLINE`, `UPCOMING`, `PREMIERE`, reason strings
  "Premieres in", "Scheduled for"; map to `ResolveErrorKind::Upcoming`/
  `Offline` permanent, show scheduled time if present, no profile/yt-dlp
  retry storm `[P]`.
- Live HLS quality cap: `VIDEO_QUALITY` not applied to master playlist; mpv
  selects variant; document or pass `--hls-bitrate` if available `[P]`.

### 4.4 Captions and audio tracks

- Captions: player response `captions.playerCaptionsTracklistRenderer.captionTracks`
  gives signed `baseUrl` (`fmt=vtt` query append works; no JS needed; UA/profile;
  doc 07 verified local temp file approach and `--sub-file`, `--sub-auto=no`,
  `--sid=1`). Current `DirectStream` discards captions and multi-audio entirely
  `[V]`. For playback ironclad scope: reference doc 07; keep subtitle failures
  non-fatal, never let `Failed to open` for a local subtitle trigger media
  retry (filter `.vtt`/sub title path in startup scanner); temp file cleanup;
  timedtext rate-limit 429 possible after few requests `[V]` doc 07.
- Audio tracks: formats carry `audioTrack.id`, `displayName`, `audioIsDefault`;
  current `audio_candidate` ranks display name/original/default and clean
  stereo bitrate, keeps only one URL; multi-audio not in saved fixtures;
  Option A from doc 07 (select one track, proxy single `/audio`, retain all
  candidates in memory) is compatible with current proxy design. `--audio-file`
  external label is basename only; no `--track-name`. If Option B multi
  `--audio-file` proxy endpoints later, ensure each track has independent
  source metadata/generation and startup watcher filters by path.
- Live HLS/DASH captions/audio renditions: mpv/ffmpeg can select English audio/
  subtitle from manifest via `--alang`/`--slang` if tracks embedded; no Vidi
  proxy endpoints for live; document.

### 4.5 Concrete manifest/mpv additions `[P]`

```rust
pub(crate) enum StreamKind {
    Progressive { video: TrackSource, audio: Option<TrackSource> },
    LiveManifest { url: String, manifest: ManifestKind, user_agent: String, expires_at: Option<SystemTime>, requires_n: bool, requires_pot: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManifestKind { Hls, Dash }

impl DirectStream {
    pub(crate) fn manifest_playable(&self) -> Result<(), ResolveError> {
        if self.passthrough && (url_has_n(&self.video_url) || url_has_pot_required(&self.video_url)) {
            return Err(ResolveError::new(ResolveErrorKind::UnsupportedManifestAuth, "..."));
        }
        Ok(())
    }
}
```

For passthrough args add optional:
`--referrer=https://www.youtube.com/watch?v=<id>` or
`--http-header-fields=Referer: https://www.youtube.com/watch?v=<id>` (test mpv
syntax with `--list-options` first; keep optional `[?]`), `--user-agent=<profile UA>`,
`--ytdl=no`, `--audio-file` absent, `--start` absent for active live. Do not
pass signed manifest URL in error messages/log retention.

Tests:
- `manifest_direct_stream` prefers HLS, falls back DASH, rejects/handles `/n/`
  and `pot`; `response_is_live` only true for `isLive`/`isLiveNow`, false for
  `isLiveContent=true,isLive=false`; `LIVE_STREAM_OFFLINE` -> Upcoming/Offline;
  mpv passthrough args contain `--ytdl=no`, UA, no `--audio-file`, optional
  Referer; URL redaction helper; local synthetic HLS served via `python http.server`
  with mpv `--no-config` to confirm args/progress/EOF.

---

## 5. mpv invocation and playback lifecycle

### 5.1 Exact arguments and order

Current direct (`player.rs:1135-1195` `[V]`):

```
mpv
  [--force-media-title=<sanitized title>]
  [--script-opts-append=mpris-title=<sanitized title>]
  [--audio-file=<proxy audio URL>]        # only when audio_url Some
  --ytdl=no
  --keep-open=no
  --force-window=no
  --save-position-on-quit=no
  --watch-later-directory=<cache>/watch-later-off
  --msg-level=ffmpeg=error
  <added by attempt_watch_direct, inserted before "--" by push_mpv_option>
    [--chapters-file=<cache>/mpv-...chapters]
    --log-file=<cache>/mpv-<pid>-<nanos>.log
    [--start=<resume floor seconds>]
    [--input-ipc-server=<cache>/mpv-...sock]
  --
  <proxy video URL or manifest URL>
```

Notes:

- All options are single argv elements; title sanitized control chars; URL
  after `--` protects leading `-`. `push_mpv_option` inserts before `--`
  (`player.rs:1145-1161`), so added options stay valid; keep this invariant
  when adding `--sub-file`, headers, etc.
- `--msg-level=ffmpeg=error` reveals ffmpeg errors in log; `--log-file` mpv
  writes all levels by default? mpv log level default maybe info; existing
  tests rely on `][i][cplayer] ● Audio` etc. Keep log level stable or parse
  both; `--msg-level=ffmpeg=error` only suppresses ffmpeg noise, good.
- `--ytdl=no` verified prevents `ytdl_hook` spawning yt-dlp Generic on local
  proxy failure (doc 05); keep always for direct/passthrough and Twitch/Kick
  direct URLs too.
- `mpv_common_args` overrides user `keep-open=yes`, `force-window=immediate`,
  `save-position-on-quit=yes`; `--watch-later-directory` avoids user watch-later
  collisions; unique token path `/token/video` already prevents stale
  watch-later entries (no `--save-position-on-quit` anyway). Document that
  these overrides are intentional; user `cache=yes`, `demuxer-max-bytes=150MiB`,
  `hwdec`, `vo` still apply and increase proxy buffering/concurrency; consider
  optional `--demuxer-max-bytes=64MiB`/`--demuxer-max-back-bytes=32MiB` for
  direct only? Do not override user preferences unless memory pressure reported;
  at least document interaction `[V]/[P]`.
- `--audio-file` aliases `--audio-files-append`; order before `--`; repeated
  loads all external tracks; no language metadata; use `--aid`/`--alang` if
  needed (doc 07).
- Subtitle additions (doc 07): `--sub-file=<abs temp .vtt>`, `--sub-auto=no`,
  optional `--sid=1`; subtitles loaded before/after audio either works; all
  before `--`.
- Passthrough live: add `--user-agent=<profile UA>` currently; optional
  Referer/header. Do not pass `--referrer` for localhost proxy (unneeded;
  harmless but avoid leaking YouTube referer to local proxy logs).
- Configured `PLAYER` ignored by `mpv_direct_watch_args`/all mpv arg helpers
  (`"mpv"` literal) `[V]`; direct mode inherently requires mpv for `--audio-file`,
  IPC, log formats. Gate direct path on configured player being mpv
  (`is_mpv_command`) or build argv[0] from config and fallback otherwise `[P]`.

### 5.2 Startup watcher, audio log check, mid-stream monitor

Current `StartupLogScan::feed` (`player.rs:845-875` `[V]`):

- `Healthy` when line contains `][cplayer] AO: ` or `][cplayer] playback
  restart complete` with `audio=ready`.
- `RetryableFailure` when:
  - `Failed to open`/`EDL: Could not open source file` AND line contains
    `googlevideo.com`, or `][e][stream] Failed to open` AND line contains
    `127.0.0.1:`/`localhost:`;
  - after `● Audio` seen, restart complete with `audio=eof` and
    `video=playing|ready`.
- Watcher opens log with retries until 20 s deadline; reads lines max 16 KiB;
  returns true for RetryableFailure; `launch_player_status_watched` spawns it
  and sends SIGTERM to process group (`signal_group_pid`) on true; animated
  path. Non-animated `launch_external_status_watched` uses `signal_pid` only
  (not group) and `tokio::process` without `process_group(0)` `[V]`.

Gaps/design `[P]`:

1. **Audio-required streams**: pass `audio_required` to scanner; do not return
   `Healthy` until `● Audio` seen (or proxy `TrackFirstByte`/log `audio=ready`
   plus audio evidence). If audio fails to open, log `Failed to open
   http://127.../audio`; scanner should catch and terminate early. Post-exit
   check remains fallback but shouldn't be only line.
2. **Localhost patterns**: include `EDL: Could not open source file` for
   `127.0.0.1:`/`localhost:`; distinguish `/audio` vs `/video`; avoid matching
   subtitle `.vtt`/chapter paths; include `[ffmpeg] http: HTTP error 403/410/
   429/502/503` + `Failed to open` / `Failed to recognize file format` /
   `Transferred a partial file` lines as `RetryableFailure` early; watcher
   currently only returns bool RetryableFailure/Healthy; extend to enum
   `MonitorEvent { HealthyAudio, OpenFailed{ track, status }, AudioEofEarly,
   StreamTruncated, FormatUnrecognized, Exited }`.
3. **Mid-stream monitoring**: current watcher returns after first event and
   stops at 20 s. Add a long-lived monitor task (or reuse proxy events) until
   mpv exits; watch for audio EOF early while video playing and position <
   expected, repeated proxy errors, or log growth truncated; emit failure to
   controller; do not kill on normal end/EOF or user quit. Use `--msg-level`
   defaults ensure lines; test with synthetic logs.
4. **First-byte audio handshake**: proxy `ProxyEvent::TrackFirstByte` for
   audio/video; `attempt_watch_direct` receives events via channel and if audio
   failed/not opened within e.g. 12 s kills mpv via IPC/SIGTERM and returns
   typed failure. This is earlier and more reliable than log scraping.
5. **Audio EOF normal vs early**: if proxy reports audio completed with bytes
   == expected total, it's normal even if video continues; only early EOF
   (`audio_expected && served < total`) is failure. Current startup rule
   `audio=eof, video=playing` treats any audio EOF early; use proxy totals.
6. **Non-animated path**: set process group for mpv too; signal group on
   watchdog kill; capture log even when stdout/stderr inherited; ensure log
   file is created before launch.
7. **20 s deadline**: for slow networks, resolution/probing can push mpv startup
   beyond 20 s; watcher deadline only stops monitoring, doesn't kill. Keep or
   make 30 s; rely on proxy first-byte events for failures.

### 5.3 IPC, progress, resume, keep-open, cache

Current `[V]`:

- `progress::spawn_ipc_session` dedupes by socket path via weak map: multiple
  callers (`progress::track` and animation `launch_player_status_watched`) share
  one IPC connection/state now (doc 05/09 "double IPC" is fixed at this code
  level; verify in runtime). It sends `get_property` for `time-pos`, `duration`,
  `pause`, `volume` every 400 ms + 400 ms sleep floor; animation uses shared
  `PlaybackState`; `progress::track` loop sleeps 2 s and writes
  `watch_progress.json` every 2 s via `update_entry`; removes at ≥90%; requires
  `duration > 0`, so live (`duration None`) no entries now `[V]`.
- `--input-ipc-server` added in `attempt_watch_direct` if `watch_progress` and
  non-empty video id; `progress::track` spawned before mpv; `launch...` calls
  `ensure_mpv_ipc_arg`, reuses existing arg, spawns `spawn_ipc_session` (shared
  state). Animation sends playback keys via IPC; Quit sends `["quit"]` then
  SIGTERM/SIGKILL escalation at 2/4 s; sets `PLAYBACK_STOPPED`.
- Resume: `--start` truncates `resume` to whole seconds; `resume_position`
  suppresses <30 s or ≥90%; `watch_video` refreshes resume after failed attempts
  only on paths that continue (bug: early break leaves stale resume for
  fallback `[V]`); direct retry uses same initial `resume` if direct attempt 1
  fails and breaks? Actually code updates resume after retry-continue branch;
  ensure always read latest position from shared `PlaybackState`/JSON before
  retry/restart/fallback `[P]`.
- `keep-open=no` override ensures mpv exits at EOF for sequence; user config
  `keep-open=yes` overridden by CLI `[V]` docs 07; verify with live mpv test
  after adding flags. `force-window=no` overrides `force-window=immediate`
  user config; animated now-playing UI in terminal draws instead.
- `--watch-later-directory` + unique URL token avoids stale watch-later hash
  collisions (doc 05 old issue) `[V]`.
- `--start` with proxy/`--audio-file` works; both tracks seek to same time
  `[V]` doc 05. For restart at `time-pos` read from shared IPC state before
  stopping, preserve fractional? `--start` truncates seconds; could use
  `--start=<f64>` with decimal for accuracy? mpv accepts float seconds; current
  casts to u64; consider lower precision or `--start=<seconds.fraction>` `[P]`.
- Progress writes every 2 s; on user quit/natural exit, latest position may
  be lost if last write >2 s ago; on restart/fallback read `PlaybackState.position`
  from IPC state before exit (or send `get_property time-pos` via IPC and wait
  reply) `[P]`. Current `track` task may outlive mpv and race new playback;
  stop/cancel track per playback generation and write final position once on
  exit `[P]`.

### 5.4 Error log parsing and classification

Current `playback_error_summary` (`player.rs:933-957`): backwards scan skipping
`][d][`/`][v][`/`][t][`; fallback `Exiting... (errors when loading file)`;
returns first line containing case-insensitive "error", "Failed to open", "No
video or audio streams selected"; misses "Failed to recognize file format."/
"Transferred a partial file"/"HTTP error" beyond "error" (ffmpeg lines include
"error" so `HTTP error 403` matches case-insensitive "error" yes; "Failed to
recognize" lacks "error"; "Transferred a partial file" lacks "error").

`failure_is_permanent` / `should_retry_playback` (`player.rs:1285-1324`) operate
on whole log substring; `PERMANENT_FAILURES` includes bot/auth/private/geo/
membership/premieres/unsupported; `RETRYABLE_FAILURES` includes Failed to open,
Could not open source, No video/audio streams, Failed to recognize, HTTP error
403/404/5xx, Failed to open audio stream, Transferred a partial file. Direct
localhost failures mostly match "Failed to open"/"HTTP error", but wrapper
`attempt_watch_direct` returns `(false, log)` with synthetic appended
`Failed to open audio stream`; direct error string stored separately; final
message chooses fallback summary over direct in some cases.

Proposed `[P]`:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MpvFailureKind {
    SpawnFailed(String),
    LogUnavailable(String),
    VideoOpenFailed { status: Option<u16> },
    AudioOpenFailed { status: Option<u16> },
    AudioEndedEarly,
    StreamTruncated,
    FormatUnrecognized,
    HttpError { status: u16, source: UrlLayer }, // local proxy vs manifest vs yt-dlp
    UserQuit,
    NaturalEnd,
    Unknown(String),
}

#[derive(Debug, Clone)]
pub(crate) struct PlaybackFailure {
    pub kind: MpvFailureKind,
    pub mpv_summary: Option<String>,     // sanitized, URL-redacted
    pub proxy_error: Option<String>,     // typed summary no URLs
    pub direct_error: Option<String>,    // resolver error redacted
    pub log_tail: Vec<String>,           // sanitized; max N lines/bytes
}

pub(crate) fn classify_mpv_failure(
    exit: std::process::ExitStatus,
    log: &str,
    audio_required: bool,
    proxy_status: Option<&ProxyStatusSnapshot>,
) -> PlaybackFailure;
```

Rules: prefer typed proxy failure; distinguish local proxy URL (`127.0.0.1`/
`localhost`) vs googlevideo manifest vs `youtube.com/api/timedtext` vs yt-dlp
log; include both direct resolver error and fallback failure in final UI
message (not one hidden); redact URL query/path tokens and local token path in
both summary and logs; keep last playback log in cache dir (e.g.
`last-playback.log`, mode 0600) or print path only when debug enabled; current
deletes log always `[V]`. Tests with synthetic logs for each error string.

### 5.5 Concrete player signatures/tests `[P]`

```rust
pub(crate) struct MpvDirectOptions<'a> {
    pub video_url: &'a str,
    pub audio_url: Option<&'a str>,
    pub title: &'a str,
    pub start: Option<f64>,
    pub subtitle_file: Option<&'a std::path::Path>,
    pub chapters_file: Option<&'a std::path::Path>,
    pub log_file: &'a std::path::Path,
    pub ipc_socket: Option<&'a std::path::Path>,
    pub user_agent: Option<&'a str>,
    pub referer: Option<&'a str>,
    pub player_program: &'a str, // configured PLAYER first token, default "mpv"
}

pub(crate) fn mpv_direct_args(opts: &MpvDirectOptions<'_>) -> Vec<String>;
pub(crate) fn mpv_direct_watch_args(video_url: &str, audio_url: Option<&str>, title: &str) -> Vec<String>;
```

Keep `mpv_direct_watch_args` wrapper so existing callers/tests still work while
migrating. Tests: exact arg vector order; all options before `--` and URL last;
`--audio-file` only when Some; `--sub-file` + `--sub-auto=no` (+ `--sid=1`);
`--ytdl=no` always direct; passthrough has `--user-agent`/optional referer and
no audio/sub; titles with commas/equals/control chars remain single argv and
sanitized; `player_program` non-mpv disables direct path or falls back; log
at 0600; `classify_mpv_failure` table + redaction tests; watcher tests for
audio-required healthy only after `● Audio`, local 403/truncation, subtitle open
failure ignored, EDL/localhost, live manifest fail, mid-stream audio EOF.

---

## 6. Failure diagnostics, observability, and fallback policy

### 6.1 Layer taxonomy: how to tell what failed

| Layer | Current signals `[V]` | What can go wrong | Add `[P]` |
|---|---|---|---|
| Resolver: homepage/session | `ResolveErrorKind::Transient/StaleSession`, message `YouTube homepage request failed...`; `cached_player_session` serialized; `fetch_player_session` errors with `err.without_url` | Timeout, TLS, consent HTML, no API key/visitor/STS, session stale | Stage-tagged `ResolveError { stage, kind, retry_after, profile }`; redact URLs; single-flight session refresh + TTL jitter; record profile attempts |
| Resolver: player API | `fetch_player_data`: 429→RateLimited, 401/403→StaleSession, other non-2xx→ClientRejected, JSON/network→Transient | Bot check, login/age/upcoming/permanence, 403 semantics, wrong video, no formats/SABR-only, profile rotation | Parse playability status/reason first; map `BotCheck`, `LoginRequired`, `AgeGate`, `Unplayable`, `Upcoming/Offline`, `RateLimited`, `NoFormats(SabrOnly)`, `FormatChanged`, `StaleSession`, `Transient`; preserve most informative error; no profile retry on permanent |
| Resolver: format selection | `parse_direct_stream` returns messages; `format_direct_url` skips cipher/no-url; no capability info | Accepts `n` URLs, picks codec/DRC/audio track poorly, no identity pin for refresh | `MediaUrlInfo` capability reject; `DirectStream` metadata/pin; better error reason (e.g. "only SABR formats returned", "all direct URLs contain n challenge") |
| Proxy startup/probe | `StreamProxy::start` anyhow; probe errors; local 502 if open fails | Wrong/missing total, probe fails 403/502, TLS/DNS, audio probe fail | Typed `ProxyStartError { track, kind: UpstreamErrorKind, total? }` surfaced to playback error; probe concurrent, HEAD fallback, validate encoding/length |
| Proxy runtime | No side channel; local 502 before headers; close mid-body; log only mpv; status not exposed | Expiry, 403/410, 429, 5xx, range mismatch, content-encoding, truncation, slow reader, keepalive stale | `ProxyStatus` counters + `ProxyEvent` channel; `attempt_watch_direct` returns `ProxyStatusSnapshot`; debug log lines with host/status/bytes/attempt but never signed URL; local HTTP error statuses + Retry-After before headers |
| mpv log/process | `StartupLogScan`, `playback_error_summary`, `should_retry_playback`; log path in cache; log deleted after read | Startup/audio silent failure, mid-stream EOF, format unrecognized, truncation, manifest 403, user quit vs error, spawn missing binary, non-mpv player | Typed `MpvFailureKind`/`PlaybackFailure`; first-byte proxy events; mid-stream monitor; retain sanitized log on failure; classify exit status + log + proxy snapshot together |
| Download | ffmpeg stderr tail, exit status; temp cleanup; proxy start error; direct -> yt-dlp fallback in action | 403 expiry mid-download, ffmpeg format error, proxy error hidden, no progress/timeout | typed `DownloadError` with `source: Proxy/Resolve/Ffmpeg/Io`; include proxy status snapshot; capture stderr full tail; optional `-progress pipe:1`; retain log/tail on failure; no silent fallback masks direct error (show both) |

### 6.2 Redaction, logs, metrics/tools to add `[P]`

- Central `redact_url(raw) -> String`: scheme + host + normalized path marker
  only (no query/userinfo/fragment); for local proxy URL keep `http://127.0.0.1:<port>/<track>` but replace token with `<token>`; helper `redact_mpv_line(line)` replaces URLs with `<url>` (especially manifest/passthrough signed URLs) and truncates 200 chars.
- Never log/display: cookies, `Set-Cookie`, visitorData, `X-Goog-Visitor-Id`,
  API `key=`, signed googlevideo URLs/query including `sig/lsig/ip/expire`,
  `pot`, local proxy token, proxy credentials. Current error formatting still
  may include URLs in mpv log summary and reqwest errors; fix systematically.
- Debug log (`VIDI_DEBUG=1` or `VIDI_NET_DEBUG=1`): file under cache dir
  `vidi-debug.log` mode 0600, bounded/rotated; structured key=value/JSON lines:
  timestamp, layer/event (`resolve.homepage`, `resolve.player`,
  `proxy.probe`, `proxy.range`, `proxy.refresh`, `mpv.launch`, `mpv.monitor`,
  `download`), track, attempt, status, bytes, duration_ms, host (only),
  error kind, retry/cooldown decision, generation. No values from signed URL.
- Metrics/status snapshot (internal, shown in debug/error only): homepage
  requests, player requests per profile, profile last error kind, probe
  requests, upstream range requests/retries/bytes per track, max active
  upstream connections, 403/410/429/5xx counts, refresh attempts/success,
  first-byte latency, audio/video opened flags, mpv exit status/classified
  failure. Expose `ProxyStatus::snapshot()` and include concise reason in UI
  error.
- Preserve last failure evidence: on playback failure keep sanitized
  `last-playback.log` and `last-proxy.json` (or tail) in cache dir, print path
  in status/error; add `vidi --doctor`? Not required; at minimum a status
  message and files mode 0600. On success delete temp logs as now. Ensure
  `--log-file` path itself doesn't leak signed URL (path is cache/timestamp).
- MPV log redaction: mpv logs URLs on open; either read and redact before
  writing a copy/display, or pass `--log-file` and sanitize stored copy; delete
  raw log after extracting typed summary; check current log reading/removal
  after `launch...` returns — if process crash/signal, temp log may remain;
  prune handles old logs.
- Tools: local mock server harness under `/tmp/opencode/it-media/mock_media.py`
  (tests only) and Rust tests; no live probing needed; if one controlled live
  probe is done later, log only request counts/hosts/status/bytes, never full
  URLs or headers.

### 6.3 Bounded fallback / refresh / retry policy

| Situation | Resolver | Proxy / media | Playback controller | Downloads |
|---|---|---|---|---|
| BotCheck / LoginRequired / AgeGate | Stop profile loop on permanent; one profile/try; do not refresh session unless transient/stale | n/a | Do **not** launch up to 3 yt-dlp clients by default; show reason; optional opt-in cookies path only if user configured | fail direct; optionally one yt-dlp attempt only if user has cookies/auth; no loop |
| Unplayable / Upcoming / Offline | Permanent; map clear message | n/a | No yt-dlp fallback loops | fail |
| NoFormats (SABR-only/cipher/n-only) | Try next profile (bounded 3) once; then fallback | n/a | One yt-dlp attempt fallback (bounded; currently up to 3 attempts; reduce to 1–2) | one yt-dlp fallback as existing |
| RateLimited 429 | Shared process-wide direct-resolve cooldown (5–10 min) + Retry-After; no immediate retry/refresh | Honor Retry-After, shared cooldown across chunks; do not refresh URL on 429; if wait > cap fail typed | Show rate-limit message with wait; do not immediately hammer yt-dlp (fallback may hit same limit) | fail/retry after cooldown once |
| Expired/403/410 | Single-flight pinned refresh (same client/itag/mime/length); max 4 refreshes/playback, min spacing 30 s; cached-session + forced-session stages max 2/failure | On 403/410: attempt one refresh and retry same range once; if refreshed URL fails again → terminal; no generic retry of 403 | If same layout: transparent; if `FormatChanged`/`RestartRequired`: stop mpv, read latest position, relaunch fresh proxy/mpv at position once; if refresh unavailable/terminal: fallback yt-dlp once (if policy allows) within total budget | Same proxy refresh for same layout; on `FormatChanged` fail download (typed), caller may try one fresh direct download or yt-dlp once; no mid-ffmpeg format splice |
| Transient 5xx/timeouts/EOF | One session refresh only when resolver transient; profiles bounded | Bounded 3 attempts/range, jitter+Retry-After, shared gate; body reconnect budget 4; no TLS/DNS retry; stale pooled retry only on fresh conn | Direct mpv open/truncation: one direct retry (fresh resolve) only if retryable and not stopped; then bounded yt-dlp fallback; overall budget | one direct retry or yt-dlp fallback; ffmpeg failure stderr classified |
| User stop / seek / pause | Cancel resolve (`while_buffering` already cancelable now `[V]`) | Cancel prefetch tasks; release connections | Never retry/fallback on user Quit; respect `PLAYBACK_STOPPED`; close proxy; stop child group | Cancel download child + temp cleanup |
| Keep-open/cache/user config | n/a | Lower write/read timeouts/bounded channels; global upstream semaphore | `keep-open=no` etc. override; progress state final flush | n/a |

Global budgets `[P]`: per playback total direct resolver calls ≤ 2 (initial +
pinned refresh chain), upstream range requests bounded by bytes/chunks + small
retry overhead, yt-dlp fallback attempts ≤ 2 unique client configs,
rate-limit cooldown shared across playback/download/queue; no retry loop when
`PLAYBACK_STOPPED`.

### 6.4 Position-preserving restart flow `[P]`

```rust
pub(crate) struct RestartPlan {
    pub position: Option<f64>,
    pub reason: RestartReason,
    pub fresh_stream: Option<Arc<DirectStream>>,
}
```

In `attempt_watch_direct` (or new `PlaybackSession`):
1. Start `StreamProxy::start_with` with events/status.
2. Launch mpv; concurrently select on: mpv exit, proxy `ProxyEvent`,
   startup/midstream log events, user stop.
3. On `RestartRequired`/fatal proxy event: read latest `time-pos` from shared
   `PlaybackState` (request via IPC if connected; wait short timeout; fallback
   progress JSON); send IPC `quit` then SIGTERM/SIGKILL group; await child;
   drop proxy; return `DirectOutcome::Retry { position, fresh_stream }`.
4. Controller re-resolves/uses fresh stream and relaunches once at `position`;
   never loop if same error repeats; update resume from actual position.
5. For downloads no restart inside ffmpeg: fail typed, remove temp, optionally
   retry fresh download once from scratch only if format same; never concatenate
   different total/layout.

---

## 7. Downloads (direct media path)

### 7.1 Current verified `[V]`

`download.rs:118-214`:

- Parse YouTube id from `video.id` or `video.url`; quality forced `best` for
  audio-only.
- `resolve_direct_stream` errors wrapped as `anyhow::anyhow!(err.to_string())`
  (loses kind); passthrough rejected with clear error now `[V]` (good).
- `StreamProxy::start(&stream)` then filenames sanitized; unique output path;
  temp `.vidi-<id>-<pid>-<nanos>.part` in destination dir; `ffmpeg -nostdin -y
  -hide_banner -loglevel error -i <proxy video> [-i <proxy audio> -map 0:v:0
  -map 1:a:0 | -map 0:v:0 -map 0:a:0?] -c copy <temp>`; audio-only `-vn -c:a
  libmp3lame -b:a 192k -metadata title=... <temp>`.
- `configure_loopback_no_proxy_tokio` sets NO_PROXY/no_proxy for ffmpeg;
  `run_command_captured` captures stdout/stderr with `kill_on_drop(true)`;
  failure removes temp and reports last 3 stderr tokens with local proxy URLs
  redacted by token check; success renames temp to final; proxy dropped after
  rename. If `rename` fails, temp remains (`with_context` no cleanup) `[V]`;
  no timeout/cancel/progress; ffmpeg error cause is only stderr tail.
- Actions fall back to yt-dlp on any direct error (or when SponsorBlock set),
  including span of yt-dlp arguments; final message combines yt-dlp error and
  direct error.

### 7.2 Proxy integration for downloads `[P]`

- Use `StreamProxy::start_with(stream, config, Some(InnertubeRefresher))` so
  expired URLs mid-download refresh same layout transparently; if
  `FormatChanged`, abort download with typed error (`DownloadError::FormatChanged`)
  and let action decide one fresh resolve/restart or yt-dlp fallback (bounded
  one each).
- Start download with typed `DownloadError`:

```rust
#[derive(Debug)]
pub(crate) enum DownloadError {
    NotYoutube,
    UnsupportedStream(&'static str), // live/HLS/DASH manifest
    Resolve(crate::innertube::ResolveError),
    ProxyStart(String),
    FormatChanged { track: &'static str, reason: String },
    RateLimited { retry_after: Option<Duration> },
    Ffmpeg { status: Option<std::process::ExitStatus>, stderr_tail: String, proxy: Option<ProxyStatusSnapshot> },
    Timeout,
    Cancelled,
    Io(std::io::Error),
}
```

- Add cancellation/timeout: `download` accepts optional `DownloadControl`
  (`cancel: watch::Receiver<bool>`, `tx: Option<UnboundedSender<AppEvent>>`);
  spawn ffmpeg with `kill_on_drop(true)` and `tokio::select!` over child wait,
  cancel, and idle/progress timeout (e.g., total timeout optional; no output
  for 60 s fails). On cancel kill child, await, remove temp via RAII guard.
- Add RAII `TempGuard` so any early return/rename failure removes temp.
- `-progress pipe:1 -nostats` optional for progress; capture stderr bounded
  ring buffer (e.g. 64 KiB) so tail accurate; preserve proxy error alongside
  ffmpeg stderr in `DownloadError::Ffmpeg`.
- `-rw_timeout`/network timeout for ffmpeg may cause false failures on slow
  links; rely on proxy/process timeout unless needed; test with local slow
  server.
- Add `ffmpeg` capability check already in `check_dependencies` `[V]`; verify
  `libmp3lame` availability fallback (doc 08).
- Concurrency: global upstream semaphore should be shared across active
  `StreamProxy`s? At minimum per-proxy cap + download workers bounded (doc 08
  batch); individual download + playback can still open 2 proxies; add process
  `MediaBudget` semaphore for total upstream range requests (e.g., 12) `[P]`.

### 7.3 Download Rust signatures/tests `[P]`

```rust
pub(crate) async fn download(
    video: &Video,
    quality: &str,
    download_dir: &Path,
    audio_only: bool,
) -> Result<PathBuf, DownloadError>;

pub(crate) async fn download_with(
    video: &Video,
    quality: &str,
    download_dir: &Path,
    audio_only: bool,
    control: &DownloadControl,
) -> Result<DownloadOutcome, DownloadError>;
```

Tests: reject passthrough before proxy; temp file removed on ffmpeg failure and
rename failure; success atomic rename and output extension matrix; cancellation
kills ffmpeg and cleans temp; typed resolve error preserved; proxy FormatChanged
aborts without mixing bytes; local mock server for expired refresh same-layout
completes and format change fails; stderr tail redacts local proxy token and
signed URLs; ffmpeg command args order/map filters; audio-only chooses
audio_url else video_url.

---

## 8. Implementation plan and test matrix

### Phase 0 — correctness/safety (small, immediately valuable) `[P]`

1. `StreamProxy` media client hardening: `.referer(false)`,
   `.gzip(false).brotli(false).deflate(false)`, strict redirect allowlist
   (`https://*.googlevideo.com`, max 3–4), keep `FreshPerRange` default;
   explicit `Accept-Encoding: identity`; comment/const asserting why keep-alive
   is off (brief code comment per user no-comments preference? Put rationale in
   commit/docs; constants naming enough).
2. Strict `validate_response`/`probe_source`/`parse_range` fixes + unit tests
   (`Bytes=`, checked arithmetic, exact length/encoding, 200 handling, HEAD no
   upstream, probe Content-Encoding).
3. First-byte buffering before local response headers; typed local HTTP error
   statuses + Retry-After; `ProxyEvent`/`ProxyStatus` minimal (TrackFirstByte,
   TrackFailed, status snapshot); wire `attempt_watch_direct` audio watchdog and
   always update resume from latest position; bounded retry/cooldown basic.
4. `MediaUrlInfo` capability inspector; reject `n`/SABR/cipher direct formats;
   populate `DirectStream` metadata + expiry; map `LIVE_STREAM_OFFLINE`/
   upcoming/offline; prevent bot-check→yt-dlp amplification (at least record
   and skip yt-dlp on permanent resolver kinds).
5. Player: honor configured player/gate direct; extend log scanner/audio
   required; enrich `playback_error_summary`; redact URLs in summary/errors;
   retain sanitized failure log; preserve both direct and fallback errors.
6. Download: temp guard/cleanup on rename failure; typed error; cancel/timeout;
   reject passthrough already; surface proxy status.

### Phase 1 — transport/refresh/lifecycle architecture `[P]`

1. Per-connection `JoinSet`/CancellationToken; global upstream semaphore;
   per-connection retry budget collapse with full jitter, shared cooldown,
   Retry-After numeric+date; strict Content-Length/Content-Range/Type; no
   body drop without close under any future pooling.
2. Single-flight `RefreshCoordinator` + pinned resolver + source snapshot
   generation swap/format identity checks per doc 06; proactive expiry margin;
   format change `RestartRequired` + position-preserving mpv restart; download
   integration; one controlled live test only if needed, else mock.
3. Media connection reuse experiment behind config/flag with rotation,
   stale-socket fresh retry, mock tests; only enable after passing; otherwise
   keep fresh per range.
4. Live manifest capability checks (`/n/`, pot, Referer optional), post-live
   VOD/premiere/offline classification; subtitles/audio-track wiring (doc 07)
   keeping nonfatal/cleanup.

### Phase 2 — observability/performance/tuning `[P]`

1. Debug log/status snapshot, diagnostic file tail, proxy metrics; bounded
   channel bytes/coalesced `Bytes`; chunk/prefetch/semaphore benchmark local
   matrix; tune defaults; test slow-link/pause/seek.
2. Shared media budget across playback + downloads; download progress/cancel
   UI per doc 08; cleanup/prune; docs update.

### Test matrix (all local, no YouTube; mock server + fixtures)

| Area | Cases |
|---|---|
| URL inspector/fixtures | VISIONOS direct playable/no n; TVHTML5/TV_SAMSUNG n rejected; SABR serverAbr rejected; cipher skipped; expire parsing; query order preservation; no secrets in Debug/Display |
| Range parser | None/`bytes=a-b`/`a-`/`-n`/`Bytes=`/multi/reverse/overflow/`total=0`/whitespace/invalid 416 |
| Content-Range/response | valid exact; short valid; start mismatch; end > requested; total mismatch; reversed; `*/total`; Content-Length mismatches; missing; gzip/br encoding; 200 at 0 with extra bytes; 200 at nonzero; content-type change |
| Proxy HTTP | exact token path, `/video/audio` 404, methods 405, Host/Origin 403, header timeout/oversize, connection cap 503, HEAD zero upstream, status codes/Retry-After, no-store/nosniff, first-byte buffering |
| Chunking/concurrency | first chunk 256K + 1M chunks; prefetch ordering; global semaphore max; seek cancels prefetch; drop cancels all; bounded channel/pause holds bounded upstream; slow client write timeout; keepalive stale/rotation mock; no pool after dropped body |
| Error policy | 403/410 single refresh/no loop; 429 Retry-After shared cooldown/no refresh; 5xx bounded jitter; TLS/DNS single attempt; body truncation bounded; range mismatch format changed; cancelled not refreshed |
| Audio/startup | audio open failure before bytes returns clean local error/event; no `● Audio` and exit 0 -> failure; watcher Healthy audio-required; subtitle failure ignored; midstream audio EOF early vs normal; EDL/localhost patterns; midstream log monitor |
| mpv args | exact order, `--` last, audio-file, sub-file, chapters/log/start/ipc insertion, title special chars, passthrough UA/referer/no audio, `PLAYER` behavior |
| Refresh/restart | pinned same itag/mime/length swap; changed itag/mime/length/audio presence -> RestartRequired; position read via IPC/state and relaunch once; budgets/no loop; download same-layout completes, format change fails |
| Download | ffmpeg args/map filters, temp/rename/cleanup on failure/cancel, stderr tail redacted, typed errors, progress/cancel |
| No network | tests use local `TcpListener`/mock HTTP servers + saved JSON fixtures only; assert no real hosts resolved |

---

## 9. Open questions `[?]`

1. Exact GVS per-connection byte/request limit or server-side timeout that
   caused ~20 MB keep-alive 502s (20 MiB? request count? edge experiment?).
   Resolve with a controlled mock-like live test only after mock suite passes:
   one video, fresh vs reused connection, log only counts/status/bytes, stop on
   first error/429.
2. Does googlevideo support HTTP/2 for `videoplayback` ranges, and is
   multiplexing safe/faster than fresh HTTP/1.1 connections? Do not assume.
3. Whether `keepalive=yes` or server `Connection: keep-alive` ever permits safe
   reuse with rotation; verify with single connection reuse up to 8/16 MiB.
4. Live HLS auth requirements: does manifest/segments require Referer, cookies,
   `pot`/`n`? Current probes bot-checked; rely on yt-dlp source only.
5. Whether manifest segments are absolute URLs to different hosts and whether
   they carry independent expiry/signatures; affects any future HLS proxy.
6. `serverAbrStreamingUrl` UMP/SABR protocol details if ever considered (not
   for this path); no schedule.
7. Real SABR-only frequency and whether VISIONOS remains `n`-free long-term;
   monitor `parse_direct_stream` reject reasons via debug metrics.
8. mpv `--referrer` vs `--http-header-fields` exact behavior/order for HLS
   segments; test with local HLS fixture/echo headers.
9. `--msg-level`/log format stability across mpv versions for log parser;
   keep fallback proxy events authoritative.
10. Exact ffmpeg/MP4 timeline behavior when audio length differs from video at
    mid-stream restart; local synthetic tests needed before relying on
    position-preserving restart for all formats.

---

## 10. Artifacts and cross-references

Temp artifacts (not committed):

- `/tmp/opencode/it-media/fixture-url-inventory.txt` — sanitized fixture query
  key inventory and format counts per saved player response (no values).
- `/tmp/opencode/it-media/source-map.txt` — function/line map at audit time.
- `/tmp/opencode/proxy/` — earlier synthetic proxy harness/edge tests (doc 05);
  `/tmp/opencode/network/` — reqwest/mpv proxy env probes (doc 13);
  `/tmp/opencode/media-ui/` — subtitle/audio mpv checks (doc 07).
- No live YouTube requests were made in this audit; no raw signed URLs/cookies
  copied into this document.

Cross-references:

- `01-clients-and-player.md` — client profiles, URL query observations,
  playability statuses, session details.
- `02-botcheck-and-auth.md` — bot check state, client policies, request
  budgets, fallback/rate-limit rules.
- `04-formats-and-quality.md` — format field reference, codec/quality choice,
  prior proxy findings.
- `05-proxy-and-mpv.md` — legacy proxy benchmarks and mpv tests (some notes
  stale relative to current tree; use current code for behavior).
- `06-url-refresh-and-long-playback.md` — refresh coordinator, pinned format
  matching, budgets, restart semantics.
- `07-subtitles-audio-quality-ui.md` — captions timedtext, audio tracks,
  `--audio-file`/`--sub-file` verified behavior.
- `08-downloads-all-and-sponsorblock.md` — download orchestration, ffmpeg,
  SponsorBlock, batch design.
- `09-remaining-parity-edge-cases.md` — earlier lifecycle/security gaps
  (several already fixed in tree: token exact paths, drop tasks, HEAD, bounded
  channel, `--ytdl=no`, temp downloads, loopback NO_PROXY).
- `10-security-and-local-surface.md` — localhost proxy threat model/redaction.
- `13-network-session-cdn-resilience.md` — HTTP feature/client topology,
  retry/validators, typed network error model, error redaction (note Cargo
  feature findings there superseded by current enabled features).
- `14-external-tool-integration.md` — process lifecycle/arg parsing/ffmpeg/mpv
  integration details.
