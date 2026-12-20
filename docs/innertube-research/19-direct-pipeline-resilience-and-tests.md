# 19 — Direct InnerTube pipeline: resilience architecture, diagnostics, and offline test plan

Research + documentation only. No source files, git state, or commits were changed.
Date: 2026-12-20. Scope: Vidi v0.6.11 working tree on top of `e937a4b` (the
uncommitted direct-playback work in `src/innertube.rs`, `src/stream_proxy.rs`,
`src/player.rs`, `src/events/actions.rs`, `src/events/mod.rs`, `src/main.rs`,
`src/download.rs`, `src/config.rs`, `src/progress.rs`, `src/state_store.rs`,
`Cargo.toml`).

Companion research already in this directory (read before changing behavior):
`01-clients-and-player.md`, `02-botcheck-and-auth.md`,
`06-url-refresh-and-long-playback.md`, `09-remaining-parity-edge-cases.md`,
`11-state-persistence-and-history.md`, `12-event-loop-tui-lifecycle.md`,
`13-network-session-cdn-resilience.md`, `14-external-tool-integration.md`.
This document does not repeat their full audits; it defines the target
architecture and the offline test plan that proves every branch without live
YouTube traffic.

Label convention used below:

- **[V]** verified in the current tree, local yt-dlp `2026.12.12` source, or
  the saved sanitized probe summaries from 2026-12-20.
- **[P]** proposal / target design, not implemented.
- **[?]** unverified live behavior; must be covered behind a mock switch or a
  controlled, rate-limited probe before relying on it.

No cookie values, visitor IDs, API keys, or signed media URLs are reproduced
here. All raw captures stay under `/tmp/opencode/auth`, `/tmp/opencode/clients`,
or the task workspace `/tmp/opencode/it-resilience` — never in the repo.
Temporary test artifacts created for this task:

- `/tmp/opencode/it-resilience/mock_innertube.py` — dependency-free Python
  mock InnerTube + media server with scenario scripting and stats.
- `/tmp/opencode/it-resilience/sanitize_fixtures.py` — allowlist/redaction
  converter for saved player JSON; output must still be inspected manually
  before it becomes a checked-in fixture.

---

## 0. Executive summary

The current tree already contains several improvements over the earlier doc
snapshots: typed `ResolveErrorKind` (including `BotCheck`/`RateLimited`),
three direct profiles (`VISIONOS`, `ANDROID_VR`, `IOS_PRODUCER`), a fresh WEB
version constant, homepage/player timeouts, proxy task tracking and abort on
drop, exact local proxy routes with `Host`/`Origin` checks, tokenless/raw
fallback attempts, direct→yt-dlp fallback after direct **playback** failure,
`--ytdl=no`/`--keep-open=no`/`--save-position-on-quit=no`, atomic state writes
with locks, and a corrected audio-open log check. Those should be preserved,
not rewritten from scratch.

What is still missing is a **resilience contract** between the components:

1. **Resolver service with budgets and single-flight state instead of nested
   retry loops.** `resolve_direct_stream` currently tries up to 3 profiles per
   pass and can loop once more after a session refresh (up to 6 player POSTs
   and up to 2 homepage fetches), continues across all profiles even after
   `LOGIN_REQUIRED` bot checks, uses flat 150 ms sleeps, has no jitter, no
   `Retry-After` handling at resolve time, no client-health/cooldown, no
   negative caching, and only one shared homepage `STS` for all profiles. The
   session mutex is held across the homepage fetch, which serializes callers
   but does **not** share an in-flight result/failure or preserve the previous
   snapshot on forced-refresh failure.
2. **Session snapshot integrity.** Cookies are joined from `Set-Cookie` pairs
   without expiry/domain/path filtering, homepage `Set-Cookie` is dropped if a
   refresh fails, `/player` response `Set-Cookie` and
   `responseContext.visitorData` are never observed, `PREF` is not re-sent to
   `/player`, and `STS` is not tracked with profile/player-version context.
   The session tuple (`api_key`, `visitor_data`, `cookies`, `sts`,
   `client_version`, `fetched_at`) must change atomically as one snapshot.
3. **Oracle-quality failure classification.** A `LOGIN_REQUIRED` bot check,
   private/age/geo/member refusal, SABR-only format set, client rejection,
   invalid session, HTTP 429, network timeout and TLS error must produce
   distinct typed outcomes with distinct retry/cooldown/fallback policy. The
   player JSON `errorScreen`, `subreason`, HTTP response body (redacted) and
   `Retry-After` must be parsed before deciding to spend another request.
4. **Pinned mid-stream refresh contract.** `DirectStream` still carries only
   raw URLs/lengths/content types. There is no format identity (`itag`,
   full `mimeType`, `lastModified`, audio track/`xtags`), no expiry, no
   resolver callback in the proxy, no generation/snapshot, no single-flight
   refresh, no format-change restart path, and no proxy→controller event.
   A 403/410 mid-playback currently fails the chunk with the same URL and
   eventually closes the local socket; mpv is not restarted at the saved
   position with fresh URLs.
5. **Playback controller lifecycle.** Direct launch always goes through
   `launch_player_status_watched`, but the proxy is only dropped after mpv
   returns, there is no cancellation token/stop flag threaded through resolve
   and proxy startup, no IPC socket unless `watch_progress` is enabled, no
   shared playback state between animation/progress/restart, no handling of a
   `RestartRequired` event, and no explicit budget for direct restarts vs
   yt-dlp fallback. The buffering animation does not cover proxy startup or
   SponsorBlock fetch (the UI thread is between `while_buffering` and
   `attempt_watch_direct`), so startup can still look frozen.
6. **Observability is unstructured.** Errors are plain strings; `reqwest` errors
   are wrapped with `without_url()` in some places but body/JSON summaries,
   attempt traces, client id, HTTP status and `Retry-After` are not retained
   consistently; there is no opt-in safe failure artifact, no redaction helper
   shared by resolver/proxy/UI, and no counters for session/player requests,
   bot checks, cooldown skips, refreshes or restarts.
7. **No offline test harness.** Existing unit tests cover format selection,
   cookie helpers indirectly, proxy range parsing and player arg builders, but
   nothing exercises session single-flight, bot-check budgets, rotation,
   cooldowns, refresh-on-403, format-change restart, cancellation, or the mpv
   lifecycle against deterministic local servers. The mock server and fixture
   convertor under `/tmp/opencode/it-resilience` define that harness; the plan
   in §8–§9 ports it to Rust `#[cfg(test)]` seams.

Target shape in one sentence: **one process-wide `Resolver` with an atomic
session snapshot, typed outcomes, bounded per-failure budgets, jittered
backoff, in-memory + persisted cooldowns, and a pinned refresh path; one
`StreamProxy` snapshot/generation with a single-flight refresh coordinator and
cancellation; one playback controller that owns mpv/IPC/progress and reacts
to typed proxy events with bounded restart-or-fallback decisions; all of it
observable through structured, redacted events and testable against local
mock InnerTube/googlevideo servers.**

---

## 1. Current-state audit (working tree, 2026-12-20) [V]

### 1.1 `src/innertube.rs`

| Area | Current behavior | Consequence |
|---|---|---|
| Profiles | `VISIONOS` (1.02 / #101), `ANDROID_VR` (1.65.10 / #28), `IOS_PRODUCER` (0.147.945 / #92); all use the same `playbackContext.signatureTimestamp = session.sts`; no per-profile header policy or `X-Goog-Api-Format-Version`; `TVHTML5_SIMPLY` is absent even though it was the only live `OK` in the 2026-12-20 probe of one video. | Rotation order and headers are not grounded in the policy table; one shared STS may be wrong for TV-style profiles; dead profiles are retried on every resolve. |
| Direct resolver loop | For each session attempt: iterate all 3 profiles; on any `Err` continue; if no success and at least one error was `StaleSession`/`Transient`, force-refresh session and loop once; 150 ms sleep between loops. Bot-check/`LoginRequired`/`AgeGate`/`NoFormats` do not stop rotation and are not counted separately. | Up to 6 `/player` POSTs + up to 2 homepage GETs for one Watch click; bot-checked clients still get hammered by the remaining profiles; no per-video budget or cooldown; no backoff/jitter. |
| Error classification | `parse_direct_stream`: `LOGIN_REQUIRED` + reason contains `"not a bot"` → `BotCheck`; any other `LOGIN_REQUIRED` → `LoginRequired`; `AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED` → `AgeGate`; all other non-`OK` statuses → `Unplayable`. `fetch_player_data`: 429 → `RateLimited`, 401/403 → `StaleSession`, other non-2xx → `ClientRejected`, transport/JSON errors → `Transient`. No `Retry-After`, body JSON inspection, `errorScreen`/`subreason`, `SABR-only` subtype, TLS/DNS split. | A 403 `PERMISSION_DENIED` client rejection is treated as a stale session (triggers refresh); "try again later" text in a 200 is `Unplayable`; bot check only recognized by one phrase. |
| Session cache | `SESSION_CACHE` is a single `tokio::sync::Mutex<Option<CachedSession>>`; the lock is held across `fetch_player_session().await`; TTL 300 s; `refresh = true` always replaces the cache on success; on failure the old cache stays because the assignment never runs, but each waiting caller then retries the homepage itself. No jitter; no expiry/failure timestamp; no in-flight receiver. | Serializes concurrent callers accidentally, but does not share failures or deduplicate forced refresh; forced refresh failure returns error and retries sequentially; 5-minute homepage churn. |
| Homepage parsing | `extract_ytcfg` brace-aware; reads `INNERTUBE_API_KEY`, `VISITOR_DATA`/context fallback, `STS`. Ignores `INNERTUBE_CLIENT_VERSION`, `LOGGED_IN`, context details. `collect_cookies` keeps non-empty `name=value` only; ignores `Expires`/`Max-Age`/`Domain`/`Path`/`Secure`/`SameSite`; drops refreshed cookies if a later homepage fails; never merges player response cookies. | Forwards expired cookies in principle (the current homepage's empty expired `__Secure-YEC` happens to be skipped only because its value is empty); loses cookie rotation from `/player`; `PREF` is not sent to `/player`. |
| Player request | POST `.../player?key=<key>&prettyPrint=false&id=<id>`; JSON body with `cpn`, checks, context client + visitorData, user, playback context; headers include UA, `x-youtube-client-name/version`, visitor id, Origin, Cookie if non-empty. `cpn` uses time/pid xorshift, not a CSPRNG. | Structurally coherent; no response cookie/visitor-data capture; `cpn` uniqueness under fork/time resolution is weak [?] but not security-critical. |
| Player response parsing | `parse_direct_stream`: requires `OK`; adaptive video+audio preferred, muxed fallback; skips `drmFamilies`; uses only `url` (not `signatureCipher`); ignores `serverAbrStreamingUrl`/HLS/DASH for VOD unless no formats; no format identity kept; first successful profile wins even if requested height is higher than any returned format. | No refresh pin; no cross-client quality escalation; SABR-only response is a generic `NoFormats`; muxed-only okay; no format-expiry calculation. |
| Live | `response_is_live` checks `isLive`/`liveBroadcastDetails.isLiveNow`; returns `hlsManifestUrl`/`dashManifestUrl` as passthrough. | Passthrough bypasses proxy/refresh; okay as documented limitation, but offline/upcoming statuses collapse into generic errors. |
| General metadata `post()` | Separate `http_client()` (Chrome/124 hardcoded UA, `.pool_max_idle_per_host(32)`, 20 s total timeout, `CLIENT_VERSION = 2.20261217.11.00`); context has `WEB` only, no visitorData/cookies/Origin; no API key. | Search/browse/playlist calls share neither session coherence nor resolver cooldown; stale UA mismatch vs direct path; still functional for many lists. |

### 1.2 `src/stream_proxy.rs`

- `Source` / `Sources` are immutable: `{url, user_agent, total, content_type}`.
  `StreamProxy::start` probes only if length is `None`, validates the public
  URL (rejects non-http(s), userinfo, private/loopback hosts), and stores no
  expiry, itag, mime or audio identity. **[V]**
- `Drop` aborts the accept loop and drains the shared task `Vec<AbortHandle>`
  (connection handlers + prefetch chunk tasks are registered via
  `spawn_tracked`); this is a real improvement over detached tasks. It still
  cannot abort an in-flight refresh (there is none) and does not stop upstream
  reads via a cooperative signal before abort. **[V]**
- `open_upstream`: up to 3 attempts; retries 408/425/429/5xx plus transport
  errors; honors numeric `Retry-After` capped at 30 s; flat 100/200 ms+jitter
  on transport errors; 401/403/410 are not retried; request sends UA, Range,
  `Accept-Encoding: identity`, `Connection: close`; client is HTTP/1 only,
  `pool_max_idle_per_host(0)`, 10 s connect / 30 s read timeout. **[V]**
- `validate_upstream_response` requires 206 with matching start/end/total,
  rejects non-identity `Content-Encoding`? (encoding check exists — see
  `validate_upstream_response`). Still accepts upstream `200` for start 0
  without checking `Content-Length` vs requested span, and doesn't compare
  upstream `Content-Type` to `source.content_type`. **[V]**
- Connection handler sends local headers after the first upstream range opens;
  if a prefetched/first chunk later errors, it closes the socket; typed reason
  is lost in `Err(String)` channel sends. No refresh event; 403/410 mid-stream
  fails every in-flight chunk independently with the same URL. **[V]**
- Only tests: `parse_range` and `parse_content_range`. No mock upstream tests.

### 1.3 Playback / event flow

- `watch_video`: computes `resume` from progress at start; tries direct resolve
  up to 2 times (each `resolve_direct_stream` may spend up to 6 player POSTs);
  if both fail or playback returns failure, proceeds to yt-dlp attempts
  (`""` unpinned, configured primary, `visionos,web`, `web`, deduped). Stops
  if `is_playback_stopped()` or `should_retry_playback` says no; classifies
  logs via `PERMANENT_FAILURES`/`RETRYABLE_FAILURES`; final error summary
  combines fallback and direct errors. **[V]**
- `resume` is only refreshed after a retryable failure branch; on other
  break paths it stays stale (doc 09). Recent/watched are gated on
  `played_successfully && !stopped`, already better than doc 11's snapshot. **[V]**
- `attempt_watch_direct`: starts `StreamProxy` and SponsorBlock fetch
  concurrently after `while_buffering` returns; only adds `--input-ipc-server`
  when `watch_progress` is on and `video.id` non-empty; spawns
  `progress::track`; launches mpv with log; reads/removes log; treats missing
  `● Audio` line as failure only if both status success and log was readable
  (current line 125 includes `log_ok`, better than doc 14 finding). No
  cancellation during proxy start/sponsor fetch; no IPC session shared with
  the playback controller; no proxy event subscription. **[V]**
- `main.rs`: signal cleanup restores terminal and terminates tracked active
  children; `TerminalGuard`; deep link runs `play_video_directly` before the
  loop (so no splash/loading UI during the first resolve? `while_buffering`
  itself draws the buffering animation and handles q/Esc/Ctrl-C). **[V]**
- `progress.rs`: finite/negative validation, atomic write via `state_store`,
  `flock`, corrupt JSON preservation, <30 s / ≥90% resume filters; `track`
  polls the shared IPC session when `watch_progress` is on; 2 s write cadence;
  no explicit flush on stop/quit unless finished; direct restarts would need
  explicit position handoff. **[V]**
- `player.rs`: `mpv_common_args` now forces `--keep-open=no`,
  `--force-window=no`, `--save-position-on-quit=no`,
  `--watch-later-directory=<cache>/watch-later-off` for both direct and yt-dlp
  args; `launch_player_status_watched` spawns in a process group, tracks
  active child PIDs, watches startup log, stops child on error/timeout,
  supports animated key input (`q`, seek, etc.) with `PLAYBACK_STOPPED`
  flag; non-animated path uses `launch_external_status_watched`. Direct args
  hardcode `"mpv"` (config `PLAYER` is checked at startup but not used by
  direct args) **[V]** (doc 09 §1.1.6).

### 1.4 Evidence of the failure pattern being designed for

The 2026-12-20 observations (docs 01/02, saved fixtures under
`/tmp/opencode/auth` and `/tmp/opencode/clients`) showed:

- Same IP and homepage session: `dQw4w9WgXcQ` and `9bZkp7q19f0` returned
  `OK` on `VISIONOS` while `jNQXAC9IVRw` returned `LOGIN_REQUIRED "Sign in to
  confirm you're not a bot"` on `VISIONOS`, `IOS_PRODUCER`, `TVHTML5_SAMSUNG`;
  on the same video `TVHTML5`, `ANDROID`, `ANDROID_VR` returned `OK` (with
  varying direct URL availability), and a fresh homepage session flipped
  `IOS_PRODUCER` to `OK` while `VISIONOS` remained challenged. **[V]**
- Tokenless direct URLs worked for `VISIONOS`, `IOS_PRODUCER`, `ANDROID_VR`
  on `dQw4w9WgXcQ` (HTTP 206 on `bytes=0-0`, no `pot` param) while
  `WEB`/`MWEB`/`TVHTML5` on the same session returned formats with no direct
  URLs (`serverAbrStreamingUrl`/cipher only). **[V]**
- yt-dlp `2026.12.12` with its own homepage/config session and
  `player_client=visionos` reported the same bot check on `jNQXAC9IVRw`,
  while with a JS runtime available its default clients (`tv_samsung`,
  `visionos`) are tried in sequence and sometimes succeed via another client;
  without a JS runtime its default is `visionos` only. This is consistent with
  the challenge being **client profile × visitor/session × video/experiment ×
  IP/request pattern** dependent, not a global "video broken" flag. **[V]/[S]**
- The current resolver's response to that situation is the wrong shape:
  it spends 3 profiles × (up to 2 passes) requests on a bot-checked video,
  refreshes the homepage on `StaleSession` errors, and then yt-dlp also runs
  its own multi-request sequence. A graceful system should spend at most a
  small bounded number of requests per failure class, stop earlier on
  bot-check/rate-limit, remember the refusal for a short cooldown, and fall
  back without looking like a retry storm. **[P]**

---

## 2. Target architecture

### 2.1 Components and ownership

```
UI / actions (watch_video, download, sequence)
        │  cancel + typed request
        ▼
PlaybackCoordinator (per watch item) ──────┐  owns cancel token, resume, budgets
        │ resolve(video_id, quality)       │  listens to proxy events
        ▼                                  │
Resolver service (process-wide Arc)         │
  ├─ ClientRegistry (profiles, headers)     │
  ├─ SessionStore (single-flight snapshot)  │
  ├─ Cooldown / ProfileHealth               │
  ├─ ResolvePolicy (budgets/backoff)        │
  ├─ Metrics / Diag sink                    │
  └─ player request/parse/select            │
        │ DirectStream (pinned metadata)    │
        ▼                                  │
StreamProxy (per playback/download) ◄──────┘
  ├─ SourceSnapshot (generation, tracks)    │
  ├─ StreamRefresher (pinned resolver)      │
  ├─ RefreshCoordinator (single-flight)     │
  ├─ fetch_range (validation, backoff)      │
  └─ ProxyEvents ───────────────────────────┘
        ▼ local 127.0.0.1 HTTP
mpv / ffmpeg  ◄── PlaybackController owns IPC, progress, stop/restart
```

Process-wide shared state: one `Resolver` and one metadata session snapshot per
Vidi process (plus one download path shares the same resolver). Playback
state, proxy snapshots and refresh coordinators are **per item** so a restart
in one Play All item cannot poison another. Cooldown/health is shared across
items to avoid bot-check amplification in sequences.

### 2.2 Client registry `[P]`

Replace `ClientProfile` constants with a table-driven registry. The registry
is data, so tests can use small synthetic profiles and config can override the
order/subset without code changes.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ClientId {
    VisionOs,
    AndroidVr,
    IosProducer,
    TvSimply, // optional, disabled by default until live-verified with Vidi headers/STS
}

pub(crate) struct ClientProfile {
    pub id: ClientId,
    pub client_name: &'static str,
    pub client_version: &'static str,
    pub client_number: &'static str,
    pub user_agent: &'static str,
    pub context: ClientContext,       // device make/model/os fields or unit
    pub header_policy: HeaderPolicy,  // client-name/version, origin, visitor, api-format-2
    pub requires_sts: bool,
    pub sts_suffix: Option<&'static str>, // e.g. TV profile STS handling [?]
    pub supports_cookies: bool,
    pub js_player_required: bool,
    pub po_token_policy: PoPolicy,    // diagnostic metadata only
    pub enabled: bool,
}
```

Profile guidance from docs 01/02 and local yt-dlp `2026.12.12`:

- Default enabled order **[P]**: `VISIONOS` → `IOS_PRODUCER` → `ANDROID_VR`.
  All are tokenless/no-JS/no-cookie profiles with direct URLs observed on
  2026-12-20. `VISIONOS` has the broadest quality (up to 2160p observed);
  `IOS_PRODUCER` is H.264/AAC-oriented and works as fallback for some
  bot-checked/video-specific cases; `ANDROID_VR` was the broadest tokenless
  fallback in yt-dlp's ecosystem but has known made-for-kids unavailability,
  selective POT enforcement and version-dependent SABR behavior. [?]
- `TVHTML5_SIMPLY` observationally returned `OK` with 30 direct URLs on
  2026-12-20, but yt-dlp marks it `REQUIRE_JS_PLAYER`, forces an STS suffix,
  and it returns direct URLs carrying `n=`; it should stay an opt-in profile
  (`DIRECT_CLIENTS` override) until media playback with raw `n` is verified on
  a controlled live test and per-profile STS behavior is understood. **[V]/[?]**
- Browser profiles (`WEB`, `MWEB`, embedded) require JS/signature/PO-token
  handling Vidi deliberately does not implement; leave them out of the default
  registry. Do not add machine-local codec workarounds to shared defaults
  (AGENTS.md note: `~/Git/ytt` is public). **[P]**
- Each profile should send the exact header set from the yt-dlp/Grayjay policy
  table (client name/version, Origin, UA, visitor id, optional
  `X-Goog-Api-Format-Version: 2`). Do not send cookies to profiles declared
  `supports_cookies = false`; all three defaults are anonymous cookieless
  clients. The session cookie header is only attached to profiles that opt in,
  and only from the coherent session snapshot. **[P]**

Resolution order for a call: fixed list from `ResolverConfig::client_order`
(default above), filtered to enabled profiles, rotated by `ProfileHealth`
(healthy before cooled-down profiles) but **never** reordered randomly per
request; deterministic ordering makes tests and diagnostics reproducible. If a
profile is in cooldown, skip it unless all profiles are cooled down (then
respect the shortest cooldown or fail fast with `Cooldown`).

### 2.3 Session snapshot + single-flight `[P]`

```rust
#[derive(Clone)]
pub(crate) struct SessionSnapshot {
    pub generation: u64,
    pub api_key: String,          // Debug redacted; never logged/displayed
    pub visitor_data: String,     // Debug redacted; never logged
    pub cookies: CookieJar,       // memory-only, bounded
    pub sts: u64,
    pub client_version: String,
    pub fetched_at: Instant,
    pub fetched_unix: u64,
    pub valid_until: Instant,     // TTL + jitter
    pub refresh_after: Instant,   // proactive refresh margin
}

pub(crate) struct SessionStore {
    state: tokio::sync::Mutex<SessionState>,
    metrics: Arc<Metrics>,
    diag: Arc<Diag>,
}

struct SessionState {
    current: Option<Arc<SessionSnapshot>>,
    generation: u64,
    inflight: Option<tokio::sync::watch::Receiver<Option<SessionFetchResult>>>,
    last_failure: Option<(Instant, ResolveErrorKind)>,
    consecutive_failures: u32,
    last_forced_refresh: Option<Instant>,
}
type SessionFetchResult = Result<Arc<SessionSnapshot>, ResolveError>;
```

Behavior **[P]**:

1. `session(&self, need: SessionNeed) -> Result<Arc<SessionSnapshot>, ResolveError>`
   where `SessionNeed::{Cached, RefreshIfStale, ForceRefresh}`.
   - `Cached`/`RefreshIfStale`: return current if `now < valid_until` (and
     `RefreshIfStale` returns current even if past `refresh_after` while still
     valid, or optionally starts background refresh — keep v1 simple: reuse
     until valid_until; proactive refresh only at margin).
   - If stale/absent or `ForceRefresh`: if `inflight` exists, drop the lock and
     await the watch receiver with a bounded timeout (e.g. 20 s), then clone
     the shared `Arc<Result>`. Joiners never start a second fetch.
   - Otherwise claim leader, insert receiver/closed state, spawn a task that
     fetches the homepage with a total timeout, parses and validates it, writes
     the new snapshot/generation atomically on success, records failure on
     error, broadcasts via watch, clears `inflight`. A dropped caller does not
     abort the shared flight; the leader task is bounded and cancellation-aware
     when the entire resolver is shut down.
   - On forced refresh failure: keep the previous `current` snapshot intact
     (it may still be usable by other videos) but return the error to the
     forced caller. Do **not** overwrite a newer snapshot fetched after the
     call started; compare generation before commit.
   - Add jittering to `valid_until` (TTL 900–1800 s default; ±60 s random) so
     multiple Vidi processes don't synchronize homepage fetches. Current 300 s
     TTL is too short for a normal viewing session (doc 02 recommends
     15–30 min).
2. **Homepage fetch** uses a dedicated client with `gzip`/`brotli` (already in
   `Cargo.toml`), connect/read/total timeouts, and a response size cap
   (e.g. 4 MiB compressed/decoded); `PREF=hl=en&gl=US` (or locale config) sent
   as a cookie; parse `ytcfg.set` blocks with the existing brace-aware parser;
   validate `api_key` non-empty, `visitor_data` non-empty, `sts > 0`,
   `client_version` sane. Capture every `Set-Cookie` header into the jar.
3. **Cookie jar** (`CookieJar` custom struct, no new crate necessary):
   parse `name=value`; ignore empty names/values; parse `Expires`
   (RFC 1123-ish / epoch), `Max-Age`, `Domain`, `Path`, `Secure`; ignore
   cookies already expired or `Max-Age<=0`; enforce `youtube.com`/`.youtube.com`
   domain scope; dedupe by name (last write wins); merge updates rather than
   replacing unrelated live cookies; cap to e.g. 64 cookies / 8 KiB header;
   send `PREF` in `/player` request cookies along with the snapshot cookies
   (unless a conflict, then snapshot wins). Never persist cookies.
4. **Player response updates**: after parsing a 200 `/player` JSON, if the
   response contains `Set-Cookie` (from HTTP headers) and/or
   `responseContext.visitorData` (non-empty), propose a `SessionDelta`.
   Commit only if the request used the current generation; merge cookies,
   replace `visitor_data` if changed, bump generation, update `fetched_at`?
   Keep `api_key`/`sts`; do not resurrect expired cookies. If commit races
   another update, re-validate generation and retry once or discard delta
   (never mix visitorData from session B with cookies from session A). This is
   important because the 2026-12-20 bot-check responses contained
   `responseContext.visitorData` with `maxAgeSeconds: 0`; adopting a
   server-issued visitorData/`Set-Cookie` rotation preserves fingerprint
   coherence. `?` whether those specific responses always want adoption;
   treat `maxAgeSeconds == 0` as "do not adopt/clear old visitor" and test both
   cases.
5. **Per-profile STS**: v1 uses the snapshot `sts` for all no-JS profiles; for
   profiles with `sts_suffix`/TV metadata, either disable until a fixture test
   or derive pin per profile. Store `sts` with `player_id`/`source` in the
   snapshot so diagnostics can tell if a refresh changed it. **[?]**

### 2.4 Typed errors and classification `[P]`

Unify resolver and proxy errors around a small taxonomy; separate
transport/proxy detail can be embedded as data but the policy is driven by the
kind.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolveErrorKind {
    BotCheck,        // LOGIN_REQUIRED + "not a bot"/captcha-ish challenge
    LoginRequired,   // private/members/community gate: "Please sign in"
    AgeGate,
    Unplayable,      // removed/geo/made-for-kids/other permanent for video
    RateLimited,     // HTTP 429, 402 soft block, "try again later" text
    SabrOnly,        // streamingData exists but all formats lack direct url/cipher
    NoFormats,       // no usable video/audio/muxed formats
    ClientRejected,  // HTTP 4xx JSON permission/profile rejection, wrong video id
    StaleSession,    // HTTP 401, invalid API key/session, signature/staleness signal
    TransientNetwork,// DNS/connect/reset/EOF/timeouts (retryable with backoff)
    TlsCertificate,  // certificate validation failure (permanent/config)
    MalformedResponse,
    Cancelled,
    FormatChanged,   // pinned refresh got a different encoding/length
    BudgetExhausted,
    Cooldown,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolveError {
    pub kind: ResolveErrorKind,
    pub message: String,            // already redacted, concise
    pub http_status: Option<u16>,
    pub retry_after: Option<Duration>,
    pub client: Option<ClientId>,
    pub reason_class: Option<&'static str>, // parsed server reason category, no raw payload
    pub retryable_same_client: bool,
    pub session_stale: bool,
    pub detail: Option<Arc<ResponseSummary>>, // sanitized fields only, never raw JSON/URL
}
```

Classification rules (evaluated in this order) **[P]**:

1. Transport errors: inspect source chain for certificate (`UnknownIssuer`,
   `InvalidCertificate`, etc.) → `TlsCertificate` (never retry); timeout/connect
   → `TransientNetwork` with retryable flag; JSON decode/body read →
   `MalformedResponse` unless timeout; HTTP 3xx unexpected → `ClientRejected`
   unless redirect was a signed media redirect handled by proxy.
2. HTTP 429 or 402 with soft-block semantics → `RateLimited`; parse numeric
   and HTTP-date `Retry-After`; cap for backoff but remember full cooldown.
3. HTTP 401 → `StaleSession`; HTTP 403: parse JSON body error message; if
   `caller does not have permission`/`PERMISSION_DENIED`/`UNAUTHENTICATED`
   wording → `ClientRejected` or `StaleSession` per wording; if HTML/captcha or
   rate-limit wording → `RateLimited`; if body unparseable, treat as
   `ClientRejected` rather than blindly refreshing (avoid session churn).
4. HTTP 5xx → `TransientNetwork` (bounded retry, jitter); 4xx other →
   `ClientRejected`.
5. 200 JSON: read `playabilityStatus.status` plus `reason`, `subreason` and
   `errorScreen.playerErrorMessageRenderer`/`playerCaptchaViewModel`/
   `playerInterstitialRenderer` text. Detection order:
   - status `OK` but `videoDetails.videoId` mismatch (when present) →
     `ClientRejected` (different video) unless response has no videoDetails.
   - status `OK` with zero video/audio/muxed formats, or all formats have
     no `url` while `serverAbrStreamingUrl`/`hlsManifestUrl`/cipher fields are
     present → `SabrOnly` (subtype of no direct formats; separate so rotation
     can prefer another client/profile and diagnostics are clear).
   - status `OK` with formats that are all DRM (`drmFamilies` non-empty) →
     `Unplayable` reason `drm` (no point rotating profiles blindly).
   - `LOGIN_REQUIRED` reason containing `not a bot`, `confirm you` + `bot`,
     captcha, `Sign in to confirm you’re not a bot` (curly quote too) →
     `BotCheck`; `Please sign in`/community/gated wording → `LoginRequired`;
     age phrases or `AGE_CHECK_REQUIRED`/`AGE_VERIFICATION_REQUIRED` →
     `AgeGate`; reason `This content isn't available, try again later` →
     `RateLimited`; `Private video`/members/geo/made-for-kids/unavailable →
     `Unplayable` with reason class; `LIVE_STREAM_OFFLINE`/upcoming →
     `Unplayable` (live_offline subtype); `ERROR` with no recognizable phrase →
     `Unplayable` (client-specific if reason hints at entitlement/region).
   - `LIVE_STREAM_OFFLINE` / scheduling state should not be reported as
     "live unsupported"; expose separate reason class for UI.
6. 200 `playabilityStatus.status == "OK"` but selection cannot meet quality
   is **not** an error; selection returns `capped` metadata.

Retry policy matrix **[P]**:

| Kind | Same-client retry? | Rotate to next client? | Refresh session? | Cooldown / action |
|---|---|---|---|---|
| `TransientNetwork` | Yes, 1 retry max with 200–600 ms full-jitter backoff (depth shared with resolve budget) | Only after retry fails | No | No global cooldown unless repeated across resolves; metrics |
| `TlsCertificate` | No | No | No | Tell user CA/TLS error; do not hammer |
| `RateLimited` | No | No | No | Set global rate-limit cooldown (`Retry-After` or default 300 s; cap 1 h); stop direct, allow fallback only if not also cooled? Show message; never immediate retry |
| `BotCheck` | No (same video/client) | Yes, at most remaining budget until a cap (e.g. 3 total player requests), no sleep between different clients | No in same resolve; optional only after cooldown/session policy | Mark profile/video soft ban; if all candidates bot-check → short global/per-video cooldown (e.g. 60–120 s, cap; persist opt-in) and fall back |
| `LoginRequired` / `AgeGate` | No | One alternate client only if capability/embed fallback exists in registry [?]; otherwise stop direct | No | Mark content class; fallback to yt-dlp; UI explains sign-in/age |
| `Unplayable` | No | Only if reason is known client-specific (e.g. made-for-kids on visionos → try ios_producer once) | No | Stop direct; permanent for direct; UI reason |
| `SabrOnly` / `NoFormats` | No | Yes, next healthy profile (no sleep) | No | Mark profile failure count; after 2 consecutive SABR-only failures for a profile, short profile cooldown (e.g. 120 s) |
| `ClientRejected` (wrong id/profile/headers) | No | Yes, next healthy profile once | No (unless explicit invalid-key wording) | Profile health penalty; never refresh session for permission denial |
| `StaleSession` | No | No (stay on pinned/current client first) | Yes, exactly once (`ForceRefresh` single-flight), then retry the same client once | If refresh fails or retry stale again → stop/fallback |
| `MalformedResponse` | No | Maybe next profile? Prefer stop/fallback | No | Record sanitized snippet summary (no body) |
| `FormatChanged` | No (pinned refresh only) | No profile rotation in refresh | No | Mark stream terminal, emit `RestartRequired` with fresh stream for controller restart |
| `Cancelled` | No | No | No | Drop future/proxy tasks; no yt-dlp fallback on user cancel |

Budget configuration `[P]` (constants first, optional config later):

```rust
pub(crate) struct ResolvePolicy {
    pub max_player_requests: usize,       // default 3 (hard cap 4)
    pub max_same_client_retries: usize,   // default 1, TransientNetwork only
    pub max_session_refreshes: usize,     // default 1 per resolve
    pub max_session_fetches: usize,       // default 2 incl. initial
    pub per_request_timeout: Duration,    // ~12 s
    pub resolve_deadline: Duration,       // ~25 s total incl. session fetch
    pub backoff_base: Duration,           // 200 ms
    pub backoff_cap: Duration,            // 5 s
    pub botcheck_cooldown: Duration,      // 60–120 s
    pub ratelimit_default_cooldown: Duration, // 300 s (or Retry-After up to 1 h)
    pub profile_sabr_cooldown: Duration,  // 120 s
    pub enable_session_refresh_on_botcheck: bool, // default false
}
```

The resolver should also enforce a **hard request counter** (increment before
sending, never let nested loops exceed `max_player_requests`; session fetch
counter separate) and a total `resolve_deadline` (`tokio::time::timeout` /
`select!` with cancel token) so a slow network cannot freeze the TUI for
minutes.

### 2.5 Session refresh policy and cooldowns `[P]`

- Do not force-refresh on `BotCheck`, `LoginRequired`, `AgeGate`,
  `RateLimited`, `Unplayable`, `SabrOnly`, `ClientRejected` (except explicit
  invalid-key/unauthorized session phrase). Refresh on `StaleSession` once per
  resolve, on absent/expired session, and optionally proactively at TTL
  margin.
- One deliberate `BotCheck` recovery policy if desired: after all clients fail
  with bot-check and the cooldown has elapsed, a single new session fetch may
  be tried on a later user action (not inside the same request burst), gated by
  `enable_session_refresh_on_botcheck = false` default and never more than once
  per `min_session_rotation_interval` (e.g. 5 min). Document that a fresh
  session helped `IOS_PRODUCER` but not `VISIONOS` in the 2026-12-20 probe, so
  it is a measured option, not a guaranteed bypass. **[V]/[P]**
- **Cooldown state** (in-memory, optional persisted cache file):

```rust
pub(crate) struct CooldownTable {
    pub global_until: Option<SystemTime>,       // botcheck/rate-limit across videos
    pub rate_limit_until: Option<SystemTime>,
    pub per_video: HashMap<String, CooldownEntry>, // keyed by video_id or hash
    pub per_profile: HashMap<ClientId, SystemTime>,
    pub last_forced_session_refresh: Option<SystemTime>,
}
pub(crate) struct CooldownEntry {
    pub until: SystemTime,
    pub kind: ResolveErrorKind,
    pub consecutive: u32,
}
```

Persistence policy park: persist only `global_until`, `rate_limit_until`,
per-profile cooldown expiry, and optionally per-video hashed cooldown under
`config/cache dir` using `state_store::atomic_write`/`state_lock` mode 0600;
schema-versioned, capped at 64 entries / 16 KiB, ignore entries in the past
or absurdly far future (clamp max 6 h), do not store tokens/cookies/titles.
This prevents a Vidi restart from immediately re-triggering a bot-check. Make
persistence configurable/opt-out if privacy is a concern; no raw failure
payload is stored. On startup load with tolerant parser; if corrupt, preserve
via state_store and start empty.

### 2.6 Caching decisions

| Item | Decision **[P]** | Rationale |
|---|---|---|
| Homepage session snapshot | Cache in memory; TTL + jitter; single-flight; refresh on explicit signals | Avoids extra homepage requests; visitor/cookie coherence; no disk secrets |
| Raw `/player` JSON | **Do not cache** (except test fixtures on disk under `tests/fixtures`) | Signed URLs are IP-bound/expiring; response contains visitor/experiment state; caching would produce stale/botcheck-prone playback |
| Resolved `DirectStream` | Optional tiny in-memory LRU (max 16 entries, TTL min(120 s, `expires_at-300s`)) keyed `(video_id, quality, profile)` only for immediate retry of same watch or queue duplicate? Default: **disable**; instead reuse within the same `PlaybackCoordinator` attempt/restart (`fresh_stream` from refresh/restart) | A 2-minute stale signed URL can still fail on network switch; avoiding cache is simpler and safer. If enabled, invalidate on 403/410 or network change. |
| URL expiry | Parse `expire=` from selected media URL and `expiresInSeconds` from response (`SystemTime` absolute, cap by both); store `expires_at` and `expires_in` in `DirectStream`; proactive refresh margin 5 min | Pause/resume after long pause; survives suspend/wall clock change |
| Negative results | In-memory cooldowns above (+ optional persisted timestamps only) | Prevents loop amplification; no content/PII |
| Client health | In-memory per profile: consecutive failures, last success, cooldown until; reset/decay on success (e.g. half count) | Rotation picks healthy profiles first; avoids dead/SABR profile spam |
| Metadata session for `post()` | Share the same snapshot visitorData/API version where safe; separate rate budget; no player-session cookies unless profile supports cookies | Coherent fingerprint; prevents list requests hammering YouTube during a bot-check cooldown |

### 2.7 Request budgets, backoff, jitter, cancellation

- **Resolve budget** enforced by a small `Budget` struct attached to the
  resolve call (not a global sleep loop). Every `player` request decrements
  remaining; session fetch attempts decrement separate counter; deadline via
  `tokio::time::Instant::now() + policy.resolve_deadline`. On budget exhaustion
  return `ResolveErrorKind::BudgetExhausted` carrying the last meaningful error
  kind/message so UI/fallback still knows whether the last issue was botcheck,
  rate limit or network.
- **Backoff**: full-jitter exponential (`sleep = rand(0..min(cap, base*2^n))`)
  for transient retries and chunk retries; honor `Retry-After` (numeric and
  HTTP date) when present, respecting cancel; never sleep on client rotation
  after `ClientRejected`/`SabrOnly` (just move on, or small jitter ≤50 ms if
  needed to avoid synchronized bursts across queue items). Current flat 150 ms
  and proxy 100/200 ms sleeps should be replaced with a shared pure helper
  (`backoff_delay(attempt, base, cap, rng)`), unit-tested for bounds and
  deterministic with a seed.
- **Jitter RNG**: no rand dependency currently; use a tiny xorshift/time PID
  helper already present or add a small dependency only if desired. For tests
  inject `Clock`/`Rng` trait or pass delay function into resolver config so
  time-based tests run instantly with a fake clock. [P]
- **Cancellation**: every awaiting loop (`select!`) listens to a `CancelToken`
  (watch channel) or deadline. Cancellation propagates from `while_buffering`
  q/Esc, playback quit, proxy drop, and process shutdown; on cancel, do not
  start yt-dlp, do not record recent/watched, drop proxy tasks and refresh
  flight, and return `Cancelled`/`stopped`. HTTP requests are dropped with the
  future; shared single-flight home/player requests may continue only if
  another caller still needs them (use watch/reference semantics or spawn only
  for shared session fetch; don't leak detached resolve tasks per click).

### 2.8 Multi-video / playlist / queue behavior `[P]`

- `watch_videos_sequence` must create a fresh `PlaybackCoordinator` per item
  but reuse the process-wide `Resolver` session, health/cooldown tables and
  metrics. Before each item's direct resolve, consult cooldowns:
  - if global `RateLimited` cooldown active → skip direct entirely for that
    item and go straight to fallback/error message (or if configured "wait",
    surface remaining time rather than silently sleeping for minutes);
  - if `BotCheck` cooldown for the video or global is active → skip direct
    for that item; if 2–3 consecutive items ended in BotCheck/RateLimited,
    open the global circuit breaker for all remaining items rather than
    probing direct for each item;
  - successful direct playback resets consecutive failure counter, decays
    profile health.
- Preserve stop semantics: `q` sets cancel/stop flag; outer sequence stops at
  that index and returns consumed count; already-played items' recent/watched
  semantics unchanged; failed/skipped items are not marked watched/recent.
  A failed item does not prevent the next item unless cooldown/circuit breaker
  says otherwise or the user stops; the UI should show a per-item/status
  message and continue (or ask) per existing sequence behavior.
- Playlist metadata fetch (`youtube::fetch_playlist`, `search`, channel tabs)
  should use a bounded metadata client + shared cooldown gate, with a small
  concurrency and jitter, so a botcheck/429 on `/player` pauses metadata calls
  too instead of triggering parallel requests from UI tasks. Keep existing
  request identity/generation guards from doc 12 to avoid stale UI updates.
- Queued (unanimated) playback via `mpv_queue_args` remains a separate
  yt-dlp-driven path; either migrate it to per-item Rust playback (preferred
  for uniform progress/cancel/resilience, doc 09) or explicitly document that
  direct resilience/cooldowns do not apply to unanimated queue. No change to
  this document's core path should break that fallback.

### 2.9 Startup / deep-link flow `[P]`

- `main` currently parses a URL/id, builds a minimal `Video` for deep link and
  runs `play_video_directly` before the main loop; `while_buffering` handles
  cancel keys and draws the animation. That is the right user-visible entry
  point, but add:
  - cancellation token wired into `resolve_direct_stream` and proxy setup so
    `q`/Esc during buffering cancels network/proxy work promptly; do not start
    yt-dlp after cancel; do not mark watched/recent after cancel;
  - move `attempt_watch_direct`'s proxy probe + SponsorBlock fetch + probe
    timeout inside the cancellable/visual buffering phase (or spawn a task and
    keep the buffering renderer/event loop alive) so the TUI never looks hung
    while `StreamProxy::start` does range probes;
  - startup resolution failure still falls back to yt-dlp once; errors should
    surface both direct and fallback causes redacted; config parse failures
    currently `unwrap_or_default` silently in `main` — surface a non-fatal
    warning/sanitized diagnostic (doc 11);
  - session fetch is shared if the user quickly starts a second watch/deep
    link; no network fetch during plain app boot (`check_dependencies` remains
    local only).
- If `DIRECT_CLIENTS` config is added, parse/validate whitelist of known
  `ClientId`s, reject unknown or duplicate entries with a warning and fall
  back to defaults; logging shows profile IDs only, never secrets.

---

## 3. Failure evidence, fixtures, and mock servers

### 3.1 Saved observed states to model (no live traffic needed)

Saved artifacts (reference only; raw files stay outside repo):

| Source | Useful for test fixture | Sanitized fields to keep |
|---|---|---|
| `/tmp/opencode/auth/*-{VISIONOS,IOS_PRODUCER,TVHTML5_SAMSUNG}.json` for `jNQXAC9IVRw` | `LOGIN_REQUIRED` + bot-check reason, no `streamingData`, `videoDetails` absent/present variations | `playabilityStatus.status/reason`, `videoDetails.videoId`, presence/absence of keys |
| `/tmp/opencode/auth/dQw4w9WgXcQ-*.json` | `OK` responses: `VISIONOS` 27 direct URLs/2160 max, `IOS_PRODUCER` 8/1080, `ANDROID_VR` direct URLs, `WEB`/`MWEB`/`TVHTML5` SABR/cipher-only | formats array with `itag`, `mimeType`, width/height/fps/bitrate/contentLength, presence flags `has_url`/`has_cipher`/`drmFamilies`, `streamingData.expiresInSeconds`, no real URLs |
| `/tmp/opencode/clients/player-*.json` | profile variety, SABR-only and DRM examples, video-details metadata | same, plus `serverAbrStreamingUrl` presence flag (not URL) |
| Synthetic fixtures | edge cases not observed: 429 with `Retry-After`, 401/403 body JSON, malformed JSON, truncation, slow response, wrong `videoDetails.videoId`, cookie rotation via `Set-Cookie`, relative/absolute expiry edge, live/offline statuses, muxed-only/adaptive-only/DRM-only/SABR-only | controlled values |

`/tmp/opencode/it-resilience/sanitize_fixtures.py SRC DST` strips
`visitorData`, `responseContext`, `playerConfig`, `playbackTracking`,
`captions`, thumbnails, `signatureCipher`, URLs and long free-form reason
strings, and replaces selected format URLs with `MEDIA:<itag>` markers plus a
boolean `_had_direct_url`. It is a starting point only: always grep the output
for `http`, `AIza`, `googlevideo`, `visitor`, cookie-like strings and inspect
before committing to `tests/fixtures/innertube/`. Proposed checked-in fixture
names:

- `ok_visionos_1080.json`, `ok_ios_producer_720.json`,
  `ok_android_vr_multi.json`, `muxed_only_itag18.json`,
  `sabr_only_mweb.json`, `cipher_only_web.json`, `drm_only.json`
- `botcheck_login_required.json`, `login_community_required.json`,
  `age_gate.json`, `unplayable_geo.json`, `private_video.json`,
  `live_offline.json`, `live_hls_manifest.json`, `wrong_video_id.json`
- `rate_limited_body.json`, `http_403_permission.json`,
  `malformed.json`, `empty.json`
- `home_ytcfg_normal.json`, `home_ytcfg_cookie_rotation.json`,
  `home_ytcfg_missing_key.json`, `home_ytcfg_expired_cookie.json`

The checked-in fixtures contain no real URLs or identifiers; the Python/Rust
mock server dynamically wraps fixture formats with deterministic local media
URLs (`MEDIA:<itag>`) for tests.

### 3.2 Mock InnerTube / googlevideo server design

Two tiers:

1. **Manual/exploratory Python harness** at
   `/tmp/opencode/it-resilience/mock_innertube.py` (created; stdlib only,
   ThreadingHTTPServer). It serves:
   - `GET /` — HTML with `ytcfg.set({...})` (plus a non-object
     `ytcfg.set("initialInnerWidth", ...)` to test the brace parser), optional
     `Set-Cookie` list, configurable status/delay/body.
   - `POST /youtubei/v1/player` — scenario matched by
     `player:<clientName>` / `player:*`; reads request videoId/client to select
     fixture; supports OK JSON, botcheck JSON, SABR-only, wrong videoId,
     HTTP 429 (`Retry-After`), HTTP 403 JSON, HTTP 500, invalid JSON, bounded
     list of responses consumed per call (e.g. first call 403, second 200),
     `drop_connection`, `delay_ms`, `set_cookie`.
   - `GET /media/<token>?itag=...` — deterministic byte buffer (1 MiB / 256
     KiB), Range parsing, modes: valid 206, 403/410 after N requests / expiry
     check, 429 + Retry-After, 503, 200 ignoring Range, wrong
     `Content-Range`/total, truncated body, wrong `Content-Encoding`, delay.
   - `/__stats` and optional `--stats FILE`: request count per route, method,
     path, Range, UA presence, cookie/visitor boolean (not values), label.
   - The script is scenario-driven (`--scenario JSON`) so test cases can be
     expressed as small JSON files; no YouTube network access is possible
     unless a scenario intentionally returns external URLs (don't).
   Extend with a small control endpoint or mutable scenario file if manual
   interactive tests need to flip modes mid-run; keep it under `/tmp` and
   never commit secrets/cookies.

2. **Rust integration-test harness** (proposed `tests/support/mod.rs` or
   `#[cfg(test)] mod mock_http` using only `tokio` + std; no new crates):
   - `MockServer::start(scenario) -> MockServer { base_url, stats, handle }`
     binds `127.0.0.1:0`; a minimal HTTP/1.1 request parser handles GET/POST,
     content-length, Range, headers; response queue per key supports scripted
     sequences and delays/aborts; stats are `Arc<Mutex<Vec<RequestLog>>>`;
     `Drop` aborts listener/tasks.
   - `MockServer::media_url(itag, total)` returns local URL; tracks bytes
     served, range requests, concurrent requests; supports switch to 403 at
     request index, expiry timestamp, connection reset, slow trickle.
   - Test seams in production code:
     - `ResolverConfig.endpoints: Endpoints { youtube_base,
       innertube_base, homepage_url, media_origin? }`; production defaults are
       the real `https://www.youtube.com` URLs; tests inject
       `http://127.0.0.1:<port>`. Never let a test accidentally call real
       hosts: assert base host is loopback in test constructors; also set
       process env `NO_PROXY=127.0.0.1,localhost` for test client builds.
     - `Resolver::with_config(policy, endpoints, clock, rng)` and
       `Resolver::resolve(..., cancel)` so tests can use fake clock/delays and
       an injected HTTP client if desired.
     - `StreamProxy::start_with_resolver(stream, Arc<dyn StreamRefresher>)`
       and proxy event receiver; `FakeRefresher` with queued outcomes,
       call counter, gate (`Notify`/watch) to test single-flight.
     - `PlaybackBackend` trait or testable helper for mpv spawn/IPC/stop so
       controller restart logic can be tested with a fake backend or a shell
       script fake-mpv (doc 06 §9.3).
   - Run all tests single-process with serial guard around env changes, or
     avoid env mutation by explicit config; current tests already share
     process state (some use temp paths/file state), so doc/test plan should
     recommend `serial_test`-like lock or avoid global env in unit tests.

Contract tests to enforce fixtures stay clean: a test walks
`tests/fixtures/innertube/*.json` and fails on `http://`/`https://`,
`AIza`, `visitorData` values, `set-cookie`, `googlevideo`, `signatureCipher`.
Also add a test that `Debug`/`Display` of `SessionSnapshot`, `ResolveError`
detail, and diagnostics never contain API key/visitor/cookie/URL query.

### 3.3 Mock scenario matrix (what each test manipulates)

| Scenario | Mock behavior | Assertion focus |
|---|---|---|
| Happy VisionOS | homepage ok; `/player` OK fixture with 1080 direct + audio | 1 homepage max (cached later), 1 player request, direct stream chosen, UA/profile headers correct, `PREF` cookie present |
| Rotate after botcheck | visionos → botcheck JSON; ios_producer → OK | exactly 2 player requests, no sleep/no session refresh, stream from ios, profile health updated, trace records both |
| All botcheck | all profiles botcheck | player requests ≤ profile count/budget (3), no forced session fetch in same resolve, botcheck cooldown set, `BotCheck` returned, no further direct calls while cooldown active (next resolve returns `Cooldown` without network) |
| 429 Retry-After | first player 429 with `Retry-After: 120`; then anything | 1 player request only, `RateLimited` with retry_after, global cooldown 120 s (clamped/parsed), no rotation/session refresh, next resolve blocked; fake clock advances → allowed |
| "try again later" in 200 | `UNPLAYABLE` reason phrase | `RateLimited`, same cooldown as 429 |
| SABR-only rotation | visionos OK but adaptive only no url + muxed absent; ios_producer OK direct | visionos classified `SabrOnly`, next profile used once, profile health penalty; no session refresh |
| Stale session staged | valid cached session; first player 401; homepage2 returns new key/visitor; second player OK | exactly 1 forced homepage fetch, 1 retry on same profile, new snapshot generation used, old snapshot preserved if homepage2 fails instead |
| Session single-flight | 16 concurrent resolve calls with cache empty/stale, homepage delayed | exactly 1 homepage request; all get same snapshot/result; forced refresh joins existing flight; failure shared; no duplicate fetch on wake |
| Cookie rotation/expiry | homepage `Set-Cookie` includes expired/empty/domain-mismatch/long-lived; player response sets rotated cookie + `responseContext.visitorData` | expired/empty/dropped, long-lived kept, `PREF` sent on player, rotated cookie/visitor adopted atomically into next request; no cookie in logs/artifacts |
| Transient timeout | first player delayed > timeout, second connection reset, third OK or budget | retry count bounded to `max_same_client_retries`, jittered delay range, then next profile or `TransientNetwork`; deadline respected |
| TLS failure | local self-signed HTTPS / error injection | classified `TlsCertificate`, zero retries, actionable user message, no URL in error |
| Malformed JSON / wrong videoId | `/player` returns invalid JSON or different id | `MalformedResponse`/`ClientRejected`, stop/fallback appropriately, no panic |
| Quality cap | requested 1440, visionos returns max 1080, next profile returns 1440 or none | policy tries at most one extra profile for high request or reports capped; selection picks best across candidates; `achieved_height` metadata |
| Muxed/DRM/live | muxed-only; DRM-only; live with HLS manifest | muxed works as no-audio direct stream; DRM `Unplayable` no rotation; live returns passthrough and skips proxy |
| Proxy 403 mid-stream | media first range 206, next range 403; fake refresh returns same layout/new URL | refresh called once, client receives complete correct byte ranges, retried range uses new URL, `Range`/`Content-Range` validated |
| Concurrent video+audio 403 | both tracks hit 403 with refresh gated | exactly 1 refresh flight, both waiters resume with new URLs, no duplicate resolve |
| Format changed | refreshed stream itag/length/mime/track differs | no swap; old connections closed/terminated; `RestartRequired` event carries fresh stream & reason; old proxy rejects further requests |
| Refresh loop/budget | every refreshed URL returns 403; refresh provider always returns new stream | refresh attempts capped per failure/playback, no session refresh churn, terminal event then controller falls back once |
| 429 on media | media returns 429 with Retry-After | zero resolver calls; shared cooldown/gate; bounded local retries with backoff; typed failure after budget |
| Truncated/range violations | short 206, reversed Content-Range, wrong total, 200 ignoring range, wrong Content-Encoding, early clean EOF | retry exact range, never write mismatched bytes, terminal failure/refresh as classified; no underflow/panic |
| Cancellation | delayed homepage/player/media/refresh gate; cancel token/stop triggered | future returns `Cancelled` promptly; no yt-dlp fallback; proxy tasks stop (no further upstream requests), child tracked-stopped, no recent/watched/progress false completion |
| Playback restart | fake mpv/IPC + proxy `RestartRequired` at position 123.4s | controller reads position, updates progress, IPC quit + TERM/KILL bounds, new proxy/stream, new mpv receives `--start=123`, old progress tracker stops, restart budget bounded; ≥90% treated finished not restarted |
| Play All cooldown | item1 botcheck, item2 video; global/cooldown active | item2 skips direct network during cooldown, reports/skips or uses fallback, does not restart botcheck storm, stop flag honored |
| Deep-link cancel | CLI deep link, session fetch delayed, user sends q | buffering animation handles cancel, no fallback, no watched/recent, terminal restored, active child killed |

---

## 4. Diagnostics and observability

### 4.1 Error taxonomy and user-facing messages

Use `ResolveErrorKind` from §2.4 and a matching `NetError` for media/proxy
upstreams (status, retry-after, phase header/body, kind
`Expired|RateLimited|Transient|RangeViolation|Tls|Cancelled`). Map to concise
user strings (never raw URLs/secrets; sanitize with `sanitize_terminal_text`
and truncate):

| Kind | User-facing message (status line / error banner) | Log/detail (opt-in) |
|---|---|---|
| `BotCheck` | "YouTube asked Vidi to confirm it's not a bot. Direct playback paused; trying fallback…" / final: "YouTube bot check blocked playback. Try again later, or update yt-dlp / try another network." | client id, video id, request count, cooldown expiry; no reason raw beyond class |
| `LoginRequired` | "This video requires sign-in (private, members, or community-gated); Vidi's direct mode is anonymous. Trying fallback…" | reason class, status |
| `AgeGate` | "This video is age-restricted; direct anonymous playback can't bypass the age gate." | status/reason class |
| `Unplayable` | "YouTube cannot play this video directly: <short reason class>." (geo/private/removed/live-offline/DRM) | reason class |
| `RateLimited` | "YouTube rate-limited requests. Wait <N>s (or a few minutes) before retrying." | retry_after, cooldown |
| `SabrOnly`/`NoFormats` | "YouTube returned no direct media URLs for this client; trying next profile/fallback…" | client, format counts, has_server_abr |
| `ClientRejected` | "YouTube rejected this direct client request; trying next profile/fallback…" | http status, permission class |
| `StaleSession` | "YouTube session expired; refreshing…" once, then fallback message | generation old/new |
| `TransientNetwork` | "Network error talking to YouTube; retrying…" / final with timeout/DNS class | kind, attempts |
| `TlsCertificate` | "TLS certificate validation failed (check system clock/CA/proxy)." | error class only |
| `Cancelled` | no error banner; status "Playback cancelled." | cancelled phase |
| `FormatChanged` | "Stream format changed; restarting playback at <time>." (or fallback if restart budget exhausted) | mismatch fields (itag/mime/length) |
| `BudgetExhausted` | summarize last meaningful kind, not generic "failed" | counters |
| Proxy media | "Stream URL expired/rejected; refreshing…" / "Playback stream failed; falling back…" | status/range phase, generation, diff |

Error composition in `watch_video` must preserve both direct and fallback
causes briefly (e.g. `"Playback failed: <yt-dlp summary> (direct: <classified
reason>)"`) without printing signed URLs or raw HTTP bodies; existing code
combines `fallback_summary` and `direct_error` but direct errors are not
classified/redacted yet. Ensure an error is always shown even if the failing
attempt returned `Err` before `last_failure` was set (currently
`attempt_watch`/`attempt_watch_direct` error handling needs audit against doc
09 §1.1; set `launch_error`/`direct_error` on every `Err` path).

### 4.2 Structured logs and redaction

- Add a small `diag` module (`src/innertube/diag.rs` or `src/diag.rs`) rather
  than writing unstructured `eprintln!` inside the TUI. Format one JSON object
  per line to an opt-in file (`config` `DIRECT_DEBUG`/env
  `VIDI_DIRECT_DEBUG=1`; path under cache `vidi/direct-debug.log`, 0600, rotate
  by size e.g. 2 MiB × 2, never stderr in raw mode). Each event:
  `{"ts": unix_ms, "level": "info|warn|error", "event": "session.refresh|resolve.attempt|player.call|resolve.outcome|cooldown.set|proxy.refresh|playback.restart|fallback", "req": 12, "video": "dQw4w…" or hash, "client": "VISIONOS", "phase": "...", "kind": "BotCheck", "http": 200, "attempt": 2, "duration_ms": 312, "counters": {...}}`.
  Video id is public but allow hash/truncate if privacy option desired; never
  log titles/URLs/queries/headers/cookies/visitor/API key/response body.
- **Redaction utilities**:
  - `redact_url(raw) -> String`: parse `Url`; output only
    `https://media.invalid/<path-derived-tag>` or `scheme://host[:port]/…`
    (drop userinfo, query, fragment; if parse fails return
    `"<invalid-url>"`). Use in every error/context message (`reqwest` errors
    must go through `error.without_url()` + source class; never
    `format!("{err:?}")` in UI/logs except a sanitized `cause_class()`).
  - `error_class(err: &reqwest::Error) -> &'static str`: timeout/connect/TLS
    (inspect `source()` chain for rustls `UnknownIssuer`/`InvalidCertificate`
    or error kind)/redirect/body/decode; no raw URL.
  - Manual redacted `Debug` for `SessionSnapshot`, `PlayerSession`,
    `CookieJar`: show `api_key: <redacted>`, `visitor: <redacted>`,
    `cookies: N entries`, `sts/generation/fetched_age`.
  - Response summary sanitizer: `ResponseSummary { http_status, playability:
    Option<String>, reason_class, format_count, adaptive_count, muxed_count,
    direct_url_count, cipher_count, sabr_present: bool, hls_present: bool,
    dash_present: bool, drm_count, expires_in_seconds, visitor_rotated: bool,
    set_cookie_names: Vec<String> }` — never raw JSON/URLs.
- **Persistent debug artifact (opt-in)**:
  `--write-direct-debug` config/env or a status-screen action after a failed
  attempt; write one file per failed resolve/refresh to
  `cache/vidi/direct-debug/<unix>-<short-hash>.json` mode 0600 atomic, cap
  last 20 files / rotate. Contents: sanitized request metadata (client id,
  version, endpoint path only, video id/hash, attempt number, timings,
  classifications, cooldown decisions, `ResponseSummary` list, policy
  version, Vidi/yt-dlp versions), **not** request headers, cookies, visitor
  data, API key, raw body, URLs or query strings. Provide a unit test that
  serialized artifact contains none of the forbidden markers. Never
  automatically upload/telemetry. Capture command for users: reproduce with
  `VIDI_DIRECT_DEBUG=1 vidi <url>`. Use actual binary `vidi` and note artifact
  path; redact before sharing.
- **Counters/metrics**: process-wide atomics in `ResolverMetrics`/`ProxyMetrics`:
  `homepage_fetches`, `homepage_failures`, `session_refreshes`,
  `player_requests{client}`, `player_success{client}`, `botcheck`,
  `rate_limited`, `sabr_only`, `no_formats`, `client_rejected`,
  `stale_session`, `transient`, `cooldown_skips`, `budget_exhausted`,
  `proxy_range_requests`, `proxy_refresh_attempts`, `proxy_refresh_success`,
  `proxy_format_changed`, `proxy_restarts`, `fallback_attempts`,
  `fallback_success`. Include snapshot in debug log summary and optionally a
  hidden diagnostics screen; no PII/secrets, no network reporting.
- **Tracing**: if adding a dependency later, `tracing` spans with fields is
  fine, but do not require it for the core patch; the structured event sink
  + pure redaction helpers are enough and avoid dependency risk for the
  public build. Keep all diagnostic logging gated by a cheap atomic flag so
  disabled overhead is negligible.

### 4.3 Capturing a failing direct attempt safely (procedure)

1. Enable `VIDI_DIRECT_DEBUG=1` (or config flag) before reproducing; logs are
   already redacted by construction and written 0600 in cache dir.
2. Reproduce **once**, do not click repeatedly; note timestamp/video id.
3. Inspect artifact with jq; verify no `http`, `?`, `key=`, `visitor`,
   `cookie`, `authorization`, `googlevideo`, `sig=`, `n=`, `pot` appear
   (`grep -E`). If anything matches, delete artifact; never paste raw probe
   JSON that has not passed `sanitize_fixtures.py` + grep.
4. For a new fixture, copy raw saved JSON only under `/tmp`, run
   `sanitize_fixtures.py`, grep, then add minimal selected fields to
   `tests/fixtures/innertube/` and use the mock server to test; never commit
   raw responses or cookies/visitor values.
5. If the failure is a shape not represented by fixtures, extend the fixture
   with synthetic fields (e.g. `{"playabilityStatus":{"status":"LOGIN_REQUIRED",
   "reason":"Sign in to confirm you're not a bot"}}`), not a raw capture.

---

## 5. Proxy, mpv, and lifecycle resilience (non-overlapping summary)

This section summarizes the concrete integration of docs 06/09/11/12/13/14
into the direct pipeline; details/signatures in doc 06 remain the base, with
differences from the current tree noted.

### 5.1 `DirectStream` and pin metadata `[P]`

Extend `DirectStream` with `TrackMeta` per track (`itag`, full `mime_type`,
sanitized `content_type`, `length`, `last_modified`, `audio_track`,
`xtags`), `video_id`, `quality`, `client: ClientId`, `expires_at` parsed from
`expire=` and capped by `expiresInSeconds`, and `selected_height`/`capped`
metadata. Keep `passthrough` for live manifests; guard downloads and proxy
refresh so passthrough never enters the finite-range refresh path. Add
`StreamPin` + `DirectStream::pin()` and `Resolver::resolve_pinned(video_id,
quality, &pin, force_session_refresh, cancel)` which selects the exact pinned
encoding (by itag + mime/container/audio identity/length) rather than
re-running best-format selection. Never swap formats during refresh; mismatch
returns `FormatChanged` with a fresh stream for controller restart.

### 5.2 Proxy snapshots, refresh coordinator, fetch path `[P]`

- `Sources` becomes `Shared` with an `Arc<RwLock<Arc<SourceSnapshot>>>`
  (or watch) holding both video/audio `TrackSource`s + generation, expiry,
  pin/identity; atomic swap of both tracks; `shutdown` watch + cancellation
  tokens; `ProxyEvent` sender
  (`Refreshed{generation}`, `RestartRequired{reason, fresh_stream}`,
  `Failed{kind,message}`). Drop cancels coordinator/refresh flight and all
  connection/prefetch tasks (current `AbortHandle` tracking is a good base;
  add cooperative `select!` shutdown for sleeps/reads/refresh waits).
- `RefreshCoordinator` single-flight: generation check before starting;
  followers await watch/broadcast outcome with bound; only leader calls
  `StreamRefresher` (pinned resolver); failures clear flight; budget per
  playback (`MAX_REFRESH_PER_PLAYBACK` e.g. 4 total; per failure chain at
  most 1 cached-session pinned resolve + 1 forced-session pinned resolve;
  after refreshed URL fails again, stop). Minimum spacing between refresh
  attempts (e.g. 30 s) prevents storms; proactive refresh margin 5 min before
  expiry; 429 never triggers resolver refresh.
- `fetch_range` replaces `open_upstream` for media: typed `FetchError`
  (`Expired`, `RateLimited{retry_after}`, `Transient`, `RangeViolation`,
  `Mismatch`, `Cancelled`); validates 206 `Content-Range` start/end/total and
  `Content-Length`; rejects non-identity encoding; optional content-type
  consistency check; same-URL transient retries bounded 2–3 with full jitter
  and Retry-After; 401/403/410 trigger refresh via coordinator and retry the
  failed range once with new URL; shared per-proxy rate-limit cooldown gate so
  concurrent chunks don't stampede 429s; check shutdown/generation before
  sending/writing each chunk. First request/probe failure before local headers
  can return a typed 502/429; after headers, close socket and emit event.
- Keep HTTP/1.1 media client but enable connection reuse (remove
  `Connection: close`/`pool_max_idle_per_host(0)` unless measured otherwise;
  see doc 13) and a global upstream concurrency semaphore. Proxy `Source` initial
  setup should validate/reflect content-type/length without trusting
  conflicting metadata; preserve localhost token path/Host/Origin checks and
  GET/HEAD semantics.

### 5.3 Playback controller, IPC, progress, cancellation `[P]`

- `attempt_watch_direct` returns/owns a `PlaybackOutcome` rather than only
  `(bool, log)`. Always create the mpv IPC socket for direct playback (even
  when `watch_progress` is off) and use one shared `Arc<Mutex<PlaybackState>>`
  IPC session for animation, progress and restart controller; query current
  `time-pos`/`duration` before deciding a restart. Keep `--keep-open=no`,
  `--save-position-on-quit=no`, watch-later-disabled args (already present).
  Honor configured `PLAYER` or explicitly gate direct playback on mpv.
- Run direct playback as a race between:
  `launch_player_status_watched` future, `ProxyEvent` receiver (e.g.
  `RestartRequired{reason, fresh_stream}`/`Failed`), cancel/stop token, and a
  bounded startup/watchdog timer. On `RestartRequired`:
  1. Clamp/read position from shared IPC state (fallback to progress entry;
     if ≥90% duration or finished, treat as completed and do not restart).
  2. Persist current progress immediately (`progress::update_entry`) if
     tracking enabled; preserve explicit in-memory resume even if <30 s (for
     restart only; normal new watch still applies 30 s/90% rules).
  3. Quit mpv gracefully: send IPC `quit` with timeout (~2 s), escalate
     `SIGTERM` then `SIGKILL` by process group (current `stop_child` pattern).
     Stop/join old progress tracker so it cannot overwrite new state.
  4. Drop old proxy (drop must cancel all tasks/refresh flight). Start new
     proxy from `fresh_stream` (or one pinned non-rotating re-resolve if event
     had none), then launch new mpv with fresh URLs and `--start=<position>`
     (fractional if possible; current u64 truncation is acceptable ±1 s but
     document). Recreate chapters file if SponsorBlock active, reusing
     already-fetched segments. Bounded `MAX_DIRECT_RESTARTS` (e.g. 4) per
     watch; on exhaustion or permanent resolver error (`BotCheck`,
     `RateLimited`, `Unplayable`, `LoginRequired`, `AgeGate`) fall through to
     yt-dlp once and surface the classified reason.
- **Fallback boundaries**: direct resolve failure → yt-dlp attempts (skip if
  cancelled/stopped); direct playback failure or restart exhaustion → yt-dlp
  attempts once; yt-dlp retry classification already distinguishes bot check
  vs permanent; don't re-enter direct after falling back for same item; total
  attempts bounded; dedupe client lists; preserve both direct/fallback
  summaries. `q`/Esc during any phase sets cancel/stop and must prevent a
  fallback launch (current `while_buffering` cancel sets stopped and
  `run_now_playing` sets `PLAYBACK_STOPPED`, but audit every `Err`/break path
  in `watch_video` and `watch_videos_sequence`; also prevent queued input from
  being interpreted as mpv controls after buffering).
- **TUI freeze/input**: wrap pre-mpv work (resolve + proxy probe/start +
  SponsorBlock fetch) in the cancellable buffering loop or spawn a playback
  task with `AppEvent` updates and a cancel token; currently proxy startup
  happens after `while_buffering` returns and can block the event loop during
  range probes. At minimum pass a cancel token, show buffering, and enforce
  `resolve_deadline`/proxy probe timeouts. Do not drain/drop user input
  blindly (doc 12); make `q` during any phase cancel the operation and make
  the main loop redraw status/errors when playback task reports.
- **Progress/history semantics**: only record recent/watched for successful
  playback (not failed, cancelled, or zero-progress start); update progress
  before quit/restart and on natural exit; stop progress writes when finished
  ≥90%; ignore unknown duration/non-finite; `resume` update after every failed
  attempt with the current entry rather than only on retryable branch; clear
  stale resume after stop/cancel? Do not carry a stale pre-playback resume
  into a fallback if the failed attempt actually made progress; use the
  freshly read position. Current progress storage/atomic writes/locking are
  already improved; keep tests for flush-on-quit and no corruption.

---

## 6. Proposed Rust module/file layout and signatures

Concrete boundaries (keep public surface `pub(crate)`; split `innertube.rs`
incrementally so existing imports can re-export):

```
src/innertube/
  mod.rs          // pub(crate) use resolver::{Resolver,...}; existing metadata/search helpers stay or move later
  error.rs        // ResolveErrorKind, ResolveError, ResponseSummary, redaction helpers
  profiles.rs     // ClientId, ClientProfile, registry, header policy, STS policy
  session.rs      // CookieJar, SessionSnapshot, SessionStore, homepage fetch/ytcfg parse
  client.rs       // reqwest client builders + timeouts (api, session, media? media in proxy), error_class
  player.rs       // request body/headers, player POST, parse playability/formats, selection
  formats.rs      // DirectStream, TrackMeta, format parsing, pin/StreamPin, expiry parse
  policy.rs       // ResolvePolicy, budgets, backoff/jitter (fake clock/rng), random_cpn
  cooldown.rs     // CooldownTable, ProfileHealth, persistence file schema/load/save
  resolver.rs     // Resolver service, resolve(), resolve_pinned(), attempt trace, metrics
  diag.rs         // Diag event sink, counters, debug artifact writer, safe JSON scrubber
src/stream_proxy.rs (or src/proxy/{mod,snapshot,fetch,refresh,server}.rs)
  // Shared, SourceSnapshot, TrackSource, RefreshCoordinator, StreamRefresher,
  // InnertubeRefresher, FetchError, ProxyEvent, StreamProxy::start(_with_resolver)
src/playback.rs or extend src/events/actions.rs + src/player.rs
  // CancelToken, PlaybackCoordinator, PlaybackBackend (mpv), restart loop helpers
src/progress.rs   // keep atomic state; add flush/finalize helper, explicit position handoff (no persistence format break needed)
```

Key sketches (all `[P]` except noted `[V]`):

```rust
// src/innertube/error.rs
#[derive(Debug, Clone)]
pub(crate) struct ResolveError {
    pub kind: ResolveErrorKind,
    pub message: String,
    pub http_status: Option<u16>,
    pub retry_after: Option<std::time::Duration>,
    pub client: Option<ClientId>,
    pub reason_class: Option<&'static str>,
    pub retryable_same_client: bool,
    pub session_stale: bool,
    pub summary: Option<Arc<ResponseSummary>>,
}
impl ResolveError {
    pub(crate) fn from_http(status: u16, headers: &reqwest::header::HeaderMap, body: &[u8]) -> Self;
    pub(crate) fn from_reqwest(err: reqwest::Error, phase: &'static str) -> Self;
    pub(crate) fn from_player_json(v: &serde_json::Value, client: ClientId) -> Option<Self>; // playability errors
    pub(crate) fn is_soft_content(&self) -> bool { matches!(self.kind, ResolveErrorKind::BotCheck | ResolveErrorKind::RateLimited) }
}
pub(crate) fn redact_url(raw: &str) -> String;
pub(crate) fn error_cause_class(err: &(dyn std::error::Error + 'static)) -> &'static str;
pub(crate) fn summarize_response(v: &serde_json::Value) -> ResponseSummary;
```

```rust
// src/innertube/session.rs
impl SessionStore {
    pub(crate) async fn get(
        &self,
        need: SessionNeed,
        cancel: &CancelToken,
    ) -> Result<Arc<SessionSnapshot>, ResolveError>;
    pub(crate) async fn apply_delta(&self, used_generation: u64, delta: SessionDelta);
}
pub(crate) struct SessionDelta {
    pub cookies_from_response: Vec<String>, // raw Set-Cookie headers parsed before insert
    pub visitor_data: Option<String>,
    pub max_age_zero: bool,
}
pub(crate) struct CookieJar { /* name -> Cookie { value, expires_at, domain, path } */ }
impl CookieJar {
    pub(crate) fn from_set_cookie_headers(headers: &reqwest::header::HeaderMap) -> (Self, Vec<String>);
    pub(crate) fn merge_set_cookie(&mut self, headers: &reqwest::header::HeaderMap);
    pub(crate) fn header_value(&self, now: SystemTime) -> Option<String>; // bounded, drops expired
}
```

```rust
// src/innertube/resolver.rs
pub(crate) struct Resolver { inner: Arc<ResolverInner> }
impl Resolver {
    pub(crate) fn process_default() -> &'static Resolver; // OnceLock
    pub(crate) fn with_config(cfg: ResolverConfig) -> Self; // tests/config
    pub(crate) async fn resolve_direct(
        &self,
        video_id: &str,
        quality: &str,
        cancel: &CancelToken,
    ) -> Result<ResolvedStream, ResolveError>;
    pub(crate) async fn resolve_pinned(
        &self,
        video_id: &str,
        quality: &str,
        pin: &StreamPin,
        force_session_refresh: bool,
        cancel: &CancelToken,
    ) -> Result<DirectStream, ResolveError>;
    pub(crate) fn cooldown_gate(&self) -> CooldownGate; // for metadata/other callers
    pub(crate) fn metrics(&self) -> MetricsSnapshot;
}
pub(crate) struct ResolvedStream {
    pub stream: DirectStream,
    pub requested_height: Option<u64>,
    pub achieved_height: Option<u64>,
    pub client: ClientId,
    pub attempts: Vec<AttemptRecord>,
}
```

```rust
// src/stream_proxy.rs
pub(crate) trait StreamRefresher: Send + Sync {
    fn refresh<'a>(&'a self, req: RefreshRequest)
        -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<DirectStream, ResolveError>> + Send + 'a>>;
}
pub(crate) struct RefreshRequest {
    pub video_id: String, pub quality: String, pub client: ClientId,
    pub pin: StreamPin, pub force_session_refresh: bool,
}
pub(crate) enum ProxyEvent {
    Refreshed { generation: u64 },
    RestartRequired { reason: MismatchReason, fresh_stream: Option<Arc<DirectStream>> },
    Failed { kind: ResolveErrorKind, message: String },
}
impl StreamProxy {
    pub(crate) async fn start(stream: &DirectStream) -> Result<Self>;
    pub(crate) async fn start_with_resolver(stream: &DirectStream, resolver: Arc<dyn StreamRefresher>) -> Result<Self>;
    pub(crate) fn events(&self) -> tokio::sync::mpsc::UnboundedReceiver<ProxyEvent>;
}
```

```rust
// playback controller (actions.rs/playback.rs)
#[derive(Clone)]
pub(crate) struct CancelToken { /* Arc<CancelInner>: watch::Sender<bool> + AtomicBool */ }
impl CancelToken {
    pub(crate) fn new() -> Self;
    pub(crate) fn cancel(&self);
    pub(crate) fn is_cancelled(&self) -> bool;
    pub(crate) async fn cancelled(&self);
    pub(crate) fn child(&self) -> Self;
}
pub(crate) enum DirectPlaybackOutcome {
    Completed { position: f64, duration: Option<f64> },
    UserStopped,
    Failed { kind: Option<ResolveErrorKind>, message: String, log_excerpt: Option<String> },
    RestartRequired { reason: MismatchReason, fresh_stream: Option<Arc<DirectStream>>, position: Option<f64>, duration: Option<f64> },
}
```

The controller's restart loop should be unit-testable via pure decision
helpers: `decide_restart(position, duration, budget_left, error_kind) ->
Restart|Complete|Fallback`, `format_start_arg(position)`,
`should_mark_watched(outcome)`, and `compose_failure_message(direct, yt_dlp)`.

---

## 7. Test plan

All tests must be offline by default. Use `Resolver::with_config(endpoints =
mock localhost)` and/or mock trait implementations; no test may resolve
`www.youtube.com` or `googlevideo.com`. Add a test helper that fails if a
request URL host is not `127.0.0.1`/`localhost` or a test-only fixture marker.
No live YouTube calls in CI or normal `cargo test`. Keep sleep-based tests
fast using injected fake time/backoff or tokio paused time where practical.

### 7.1 Pure unit tests (no network, no filesystem beyond temp dirs)

1. **Classification** (`error.rs`/`player.rs`): table-driven `playabilityStatus`
   / HTTP / transport → expected `ResolveErrorKind` and flags:
   - `OK` valid; `OK` with wrong `videoDetails.videoId`; `OK` zero formats;
     SABR-only (adaptive no url + serverAbr/hls); cipher-only (signatureCipher
     entries); DRM-only (`drmFamilies`); muxed-only itag 18; adaptive-only.
   - `LOGIN_REQUIRED` with curly/straight `not a bot`, `Please sign in`,
     community gate, `try again later`; `AGE_CHECK_REQUIRED`,
     `AGE_VERIFICATION_REQUIRED`, reason phrases; `UNPLAYABLE` private/geo/
     members/made-for-kids/removed; `ERROR` generic; `LIVE_STREAM_OFFLINE`;
     errorScreen nested `playerErrorMessageRenderer`/captcha.
   - HTTP 429 with numeric/date/invalid `Retry-After`; 401; 403 JSON
     `caller does not have permission`, 403 captcha/rate body, 403 unknown
     body; 400/404; 500/503; timeout/connect/TLS error classification (mock
     `reqwest` error or helper input).
2. **Redaction/error formatting**: `redact_url` strips userinfo/query/fragment
   and handles malformed/relative URLs; `safe_reqwest_error`/`error_cause_class`
   never outputs URL/query/key; `ResolveError` Display/Debug contains no
   secrets; `SessionSnapshot`/`CookieJar` Debug redacted; fixture-scrub test
   over `tests/fixtures/innertube` (forbidden markers) and debug artifact
   serializer test.
3. **Cookie jar**: parsing multiple `Set-Cookie` headers, attributes
   (`Expires` past/future, `Max-Age` 0/negative/positive, quoted values,
   `Domain=.youtube.com`/`youtube.com`/`evil.com`, `Path`, `Secure`,
   `Partitioned`), empty name/value skip, duplicate name last-wins, merge
   preserves unrelated cookie, deletion removes cookie, header size/count cap,
   expired dropped at `header_value(now)`, `PREF` merge precedence and no
   secret in Debug.
4. **Session state machine** (fake async provider/clock): cache hit uses one
   snapshot; TTL/jitter boundaries; `ForceRefresh` joins in-flight; failure
   preserves old snapshot and returns error; concurrent waiters share error;
   leader cancellation semantics; generation monotonic; stale delta discarded;
   visitorData rotation merges with response cookies; `Max-Age: 0` handling.
5. **Player/format parsing**: adaptive video+audio selection under height
   limits (`best`, `2160`, `1440`, `1080`, `720`, vertical video), muxed
   fallback, audio ranking/default/stereo/DRC/voice-boost filtering, DRM skip,
   missing `contentLength`/`lastModified`, `expire=` parse and
   `expiresInSeconds` cap, `TrackMeta` extraction, `StreamPin` construction,
   pinned exact-itag selection (higher-ranked format present doesn't override
   pin), pinned missing itag → `FormatChanged`, audio identity mismatch,
   muxed→adaptive change, `format_length` strings/numbers, malformed format
   entries skipped without panic.
6. **Policy/budget/backoff**: backoff delay bounds and jitter with seeded RNG,
   no-delay on rotation, budget counts decrement before request, resolve
   deadline, `Retry-After` clamping, cooldown expiry/clock jump guard, profile
   health decay/order, cooldown persistence serialization/tolerant load/reject
   corrupt/future cap, config parsing `DIRECT_CLIENTS` validation.
7. **Proxy pure helpers**: existing `parse_range` expanded (None, suffix,
   reversed, overflow, total 0, multi-range, case sensitivity); `parse_content_range`
   strict; `validate_upstream_response` valid/invalid start/end/total,
   200-at-nonzero, short body, non-identity encoding, content-type mismatch;
   `RefreshOutcome`/`FormatChanged` reason mapping; `fetch_range` retry state
   machine with fake transports; refresh budget predicates/spacing.
8. **Playback controller pure helpers**: restart decision near end/≥90%/zero
   duration/budget exhausted/permanent kinds; `--start` formatting/truncation;
   failure composition/precedence; watched/recent predicate on cancelled,
   failed launch, failed playback, success; resume Option update after failed
   attempt; `CancelToken` propagation; progress flush/finished filter.

### 7.2 Mock-server integration tests (Rust mock, optional Python parity)

Use `MockServer` + `Resolver::with_config` (loopback only) and
`StreamProxy::start_with_resolver` + fake resolvers. Required cases in
addition to the scenario matrix in §3.3:

- **Header/request contract**: capture request headers/body; assert profile
  `clientName`/`clientVersion`/client-number headers/UA/Origin/visitor id per
  profile, `contentCheckOk`/`racyCheckOk`, `playbackContext.signatureTimestamp`,
  `referer`, `cpn` length/format; assert no cookies for cookie-incompatible
  profiles, `PREF` included for profiles supporting session cookies, no
  `Authorization`/auth headers ever, no API key/cookie/visitor in debug logs.
- **Turn loop fixtures**: homepage ytcfg with multiple `ytcfg.set` blocks
  including strings containing braces/escapes; non-object calls ignored;
  missing fields produce typed errors; response cookie rotation after
  homepage; gzip/brotli compressed homepage (if client tests enabled) decodes.
- **Rotation/budget exact counts**: assert exact request counts on mock
  per scenario (botcheck 3 max, rate-limit 1, SABR 2, stale staged 2 player +
  1 homepage, all profiles no-formats 3, cooldown skip 0); assert no request
  when cooldown active; assert `Deadline`/cancel stops pending requests.
- **Proxy refresh with real local HTTP media server**: streams deterministic
  `N` bytes; client range requests (`bytes=0-65535`, mid-range, EOF/suffix)
  verify exact bytes; switch server to 403 after request k; fake refresher
  returns new media URL same layout; assert full output equals source bytes
  and retried request range; mismatch case closes client without wrong bytes
  and emits `RestartRequired`; two concurrent video/audio ranges with gated
  refresh assert single resolver call; server 429 shared cooldown and
  Retry-After wait (paused time/real short); server 5xx/transient/truncated
  retries bounded; proxy drop cancels active request/task (server observes no
  further requests after cancellation).
- **Orchestration**: scripted fake `PlaybackBackend`/fake mpv IP C;
  `RestartRequired` sequence asserts IPC quit → old proxy dropped → new proxy
  → `--start` args; stop during restart aborts; direct error + yt-dlp error
  message composition; Play All item1 botcheck sets cooldown, item2 makes
  zero direct requests and consumes item correctly; stop flag halts sequence.
- **Cancel/terminal**: run core logic with `CancelToken` during delayed
  resolve, proxy startup, SponsorBlock fetch, restart; assert no fallback/no
  recent/no watched/progress writes; no spawned tasks remain (JoinSet/abort
  count); active child fake terminated with TERM/KILL timeouts.

### 7.3 Optional local harness tests (not required in CI)

- Python `mock_innertube.py` + a small Rust probe binary or Vidi built with
  endpoints override (dev-only env) for manual end-to-end TUI: verify
  buffering cancellation, no TUI freeze, live mock stream, proxy restart.
- Fake mpv Python/shell script that opens `--input-ipc-server`, writes
  `time-pos` responses, logs args, exits on quit/EOF; drive controller; no
  real googlevideo. Keep under `/tmp/opencode/it-resilience` (or test
  `tests/support` script checked in without secrets).
- If a real live check is ever done after implementation, do one controlled
  public video, one profile, no loops, stop on botcheck/429, log only sanitized
  summaries — never CI.

### 7.4 Coverage gates / acceptance criteria

- Every `ResolveErrorKind` variant and every row of the §2.4 retry matrix has
  at least one unit classification test + one resolver-orchestration mock
  test.
- Every `FetchError` variant and every `ProxyEvent` variant tested via local
  mock media server.
- No test requires internet; grep test sources for `youtube.com` URLs only as
  production defaults/config tests, never as test request targets. Assert
  mock endpoints are loopback.
- Fixture/redaction test passes (no secrets/signed URLs in repo fixtures/logs/
  artifacts).
- `cargo test` remains deterministic (fake clock/injected RNG; timeouts max a
  few seconds).

---

## 8. Prioritized implementation order

### Phase 0 — foundations and safety (highest value, low risk)

1. **Test seams first**: `Endpoints`/`ResolverConfig`, `Resolver` struct
   skeleton around existing parsing, `tests/support/mock_http` or Rust mock
   server + sanitized fixture files + forbidden-marker test. Move existing
   free functions behind it without changing user-visible behavior yet.
2. **Error taxonomy + redaction + diagnostics primitives** (`error.rs`,
   `client.rs` cause classification, `diag.rs` counters/event sink, manual
   redacted Debug, `redact_url`, `ResponseSummary` sanitizer). Fix any display
   paths leaking URLs/API key; update `watch_video` error composition to keep
   typed info and always surface an error.
3. **Session snapshot + cookie jar + single-flight** (`session.rs`): TTL/jitter
   15–30 min, single-flight with shared success/failure, preserve old snapshot
   on forced-refresh failure, cookie expiry/domain merge, `PREF` on player,
   capture `/player` `Set-Cookie`/`responseContext.visitorData` deltas
   atomically. Tests: cookie table + session concurrency + mock homepage.
4. **Resolver policy/budgets/cooldowns** (`policy.rs`, `cooldown.rs`,
   `resolver.rs`): request cap/deadline, classification matrix, stop
   botcheck/rate-limit loops, jittered transient retry, stale-session staged
   refresh once, profile health ordering, in-memory cooldown + optional
   persisted cooldown state (atomic, no secrets), injectable clock/RNG. Tests:
   scripted mock scenarios with exact request counts.
5. **Cancellation token + request budget threading**: pass cancel through
   `while_buffering` → resolver → proxy setup; ensure cancelled paths don't
   launch yt-dlp or mark recent/watched; enforce resolve deadline in `main`
   deep-link and UI actions.

### Phase 1 — stream/proxy and playback controller resilience

6. **Format identity/expiry + proxy snapshot/refresher interfaces** (doc 06
   phases 1–2): extend `DirectStream`/`TrackMeta`/`StreamPin`; populate in
   parser; add `StreamPin` exact selection `resolve_pinned`; add
   `StreamRefresher` trait/fake; refactor `Sources` to shared snapshots with
   generation + shutdown/cancel; wrap task ownership.
7. **Typed media fetch + refresh coordinator** (`stream_proxy.rs` or
   `proxy/` modules): `FetchError`, validated ranges, jitter/Retry-After, 403/
   410 single-flight refresh, proactive expiry, budget/spacing, 429 shared
   cooldown without resolver, format mismatch terminal + `ProxyEvent`,
   cancellation/cleanup on drop. Tests: mock media server suite.
8. **Playback controller restart + IPC + progress handoff**: always IPC for
   direct, shared `PlaybackState`, race mpv vs proxy events, graceful quit/
   TERM/KILL, restart at position with fresh stream, bound restarts/fallback,
   move proxy start/SponsorBlock into cancellable buffering/task, only
   successful playback updates recent/watched, flush progress correctly. Tests
   with fake mpv/backend and mock proxy.
9. **Multi-video/sequence/cooldown integration**: shared resolver across
   Play All/Queue/download, skip direct while cooldown/circuit open, stop
   semantics, bounded metadata requests/cooldown gate.

### Phase 2 — optional quality/diagnostics polish

10. Cross-client quality escalation (requested high height) with capped
    metadata/UI notice; keep deterministic behavior and budget caps.
11. Optional profile `TVHTML5_SIMPLY` behind config only after controlled
    media verification/STS validation; `DIRECT_CLIENTS` config whitelist;
    per-profile header/STS matrix fixtures.
12. Opt-in persistent debug artifact UI/CLI flag + rotation/permissions +
    redaction tests; optional diagnostics screen exposing counters.
13. Downloads integration with the new resolver/refresher (same-layout
    transparent refresh; format-change fails cleanly; passthrough live
    download rejected); `--ytdl=no`/player config consistency.

### Known risks / open questions [?]

- Does a refreshed same-itag resolution after a long pause/session/IP change
  require a forced homepage refresh to avoid immediate 403, or is cached
  session enough on most networks? The staged pinned design covers both within
  a small budget; live validation should be minimal/controlled.
- `TVHTML5_SIMPLY` raw `n=` URLs: media playback without JS/n transform and
  per-profile STS suffix behavior are unverified; keep opt-in.
- Response `responseContext.visitorData` adoption semantics on botcheck
  (`maxAgeSeconds: 0`) need live confirmation; fixture covers both adopt and
  ignore paths.
- Whether persisting bot-check/rate-limit cooldowns across restarts is
  desirable by default or opt-in due to privacy; recommendation: persist
  only coarse expiry/reason, no ids or payloads, with config off-switch; test
  clock rollback.
- Proxy HTTP/1 keep-alive/H2 media tuning after doc 13 transport changes may
  change chunk prefetch defaults; keep validation/retry tests independent of
  constants.
- Animated vs non-animated playback paths and configured non-mpv `PLAYER`
  behavior: decide policy and test both; do not silently hardcode mpv in
  direct args when user configured another player.
