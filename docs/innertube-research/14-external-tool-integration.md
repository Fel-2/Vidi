# 14 — External tool integration audit (mpv, yt-dlp, ffmpeg, streamlink)

Research + documentation only. No source files, git state, commits, or user
config/history were changed. Synthetic tests live under `/tmp/opencode/tools/`
and used only isolated `HOME`/`XDG_*` directories, fake PATH shims, and local
media; no live YouTube/Twitch/Kick/SponsorBlock network requests were made.

This pass deliberately focuses on **process/tool integration**: discovery,
PATH/version/capability detection, stdout/stderr/exit-code interpretation,
argument construction and escaping, locale/environment/working-directory
effects, timeouts, kill-on-drop/orphan/zombie handling, temp files, and
user-config precedence. It complements docs 05, 08 and 09 rather than
repeating their feature/UI/download-batch proposals. Items already described
there are marked **overlap** with a cross-reference and only the new verified
detail/fix is added.

Legend: **[V]** verified by source read and/or a local synthetic test in this
pass; **[P]** proposal/recommended change; **[?]** unverified assumption or
live-only behavior. Tool versions on this machine (used only as a local
baseline): `yt-dlp 2026.12.12`, `mpv v0.42.0`, `ffmpeg n9.1`,
`streamlink 8.6.3`.

---

## 0. Executive summary — highest-value concrete bugs

| # | Severity | Finding | Status | Touchpoints |
|---|---|---|---|---|
| 1 | **High** | `prune_stale_mpv_files` is called with the **preview-image** cache directory, not `youtube_cache_dir()`; every stale `mpv-*.log`/`.sock` (and never `.chapters`) leaks permanently. Verified with an isolated cache/pty run. | [V] | `src/main.rs:104-117`, `src/player.rs:930-970`, `src/config.rs:253-285` |
| 2 | **High** | `tokio::time::timeout(..., Command::output())` in three yt-dlp calls **does not kill the child** when the timeout expires; the future is dropped and yt-dlp is orphaned (verified: killing Vidi alone left `yt-dlp --version` child alive with PPID 1). | [V] | `src/youtube.rs:10-45`, `src/player.rs:889-915`, `src/twitch.rs:377-401` |
| 3 | **High** | `resolve_stream_url` (`yt-dlp -f bestvideo+bestaudio -g`) reads only the **first** stdout line; for split formats `yt-dlp -g` prints the video URL and audio URL on separate lines, so the audio URL is discarded. Verified with installed `yt-dlp` `_forceprint` (returns the two URLs joined by `\n`). | [V] | `src/player.rs:889-915`, `src/events/actions.rs:285-308` |
| 4 | **High** | A direct playback log that cannot be read/written is treated as an **audio failure** after a successful mpv run (`success && audio_url.is_some() && !log.contains("][cplayer] ● Audio")`). Local mpv with an unwritable `--log-file` exits 0 and plays, leaving an empty log; Vidi then re-resolves/relaunches playback. | [V] | `src/events/actions.rs:122-130` |
| 5 | **High** | `yt-dlp` is not isolated from user config (`--ignore-config` missing). A user `~/.config/yt-dlp/config` containing `--skip-download` (verified via `parseOpts`), `--print ...`, `--simulate`, `--cookies-from-browser`, etc. silently changes Vidi's `-J`/download behavior; README only claims the client pin overrides config. | [V] | `src/youtube.rs:10-33`, `src/player.rs:893-895,1042-1085`, `src/twitch.rs:382-386`, `README.md:204-224` |
| 6 | **High** | `ffmpeg -y` writes directly to the final path and the error path calls `remove_file(&path)`. A failed download **destroys a previously successful file**. Verified locally: existing 16-byte `existing.webm` was truncated to 264 bytes by a failing H.264→WebM copy; Vidi would then delete it. Overlap with doc 08 §5.2; new concrete proof/sequence. | [V] | `src/download.rs:88-145` |
| 7 | **High** | `run_background` (all yt-dlp download/Download All/Twitch/Kick VOD downloads) nulls stdout/stderr but leaves **stdin inherited** from the raw terminal, has no timeout, no kill-on-drop, and discards stderr/exit semantics (doc 08 overlap; stdin is the new integration detail). | [V] | `src/player.rs:775-789`, `src/events/actions.rs:383-398,441-588` |
| 8 | **Med-High** | Kick VOD passes streamlink-style quality names (`1080p60`, `audio_only`) through `live_quality` into `ytdl_format`, producing invalid `height<=1080p60` selectors; Twitch live archive converts to height but `watch_kick_vod` does not. | [V] | `src/events/actions.rs:285-308`, `src/player.rs:793-821` |
| 9 | **Med-High** | Startup `yt-dlp --version` check has **no timeout** and blocks before the TUI. Verified with a sleeping shim: Vidi hung ≥3 s (`timeout` exit 124) before any dependency/TUI output. It also ignores nonzero exit status and does not warn for pre-release versions such as `2026.07.04rc1` (`parse_ytdlp_version` returns `None`). | [V] | `src/main.rs:162-191`, `src/player.rs:831-838` |
| 10 | **Med-High** | `binary_exists` only checks `is_file`, not executable bit; verified a mode-644 `yt-dlp` on an isolated PATH was treated as present and produced no missing-tool warning. Overlap with doc 09 §5.4; test confirms. | [V] | `src/main.rs:155-160,193-241` |
| 11 | **Med** | `streamlink` status check has **no timeout**, no concurrency bound (one process per subscription), and treats nonzero/invalid JSON as offline; Twitch VOD yt-dlp fallback ignores exit status and returns empty success on failures. | [V] | `src/twitch.rs:232-286,377-401` |
| 12 | **Med** | `playlist_json` parsing maps `null` / playlist entries to empty `Video` rows instead of filtering; interactions can then pass empty URLs/titles to yt-dlp/mpv. | [V] | `src/youtube.rs:47-190` |
| 13 | **Med** | `--ytdl=no`/user mpv config is never overridden on the yt-dlp fallback path (`--ytdl=yes` missing), and `--save-position-on-quit=no` exists only on direct playback; user `ytdl=no` breaks all fallback/Play All/Queue/Twitch VOD playback. | [V] | `src/player.rs:861-887`, `src/events/actions.rs:20-50` |
| 14 | **Med** | Config parsing has no inline-comment/quote handling, and `EDITOR`/`PLAYER` values are not shell-split; `"vim"` or `code --wait` fails to spawn, while `check_dependencies` splits player names with `split_whitespace` and streamlink receives the whole string. | [V] | `src/config.rs:315-405`, `src/main.rs:202-221`, `src/events/list.rs:792-801`, `src/player.rs:1032-1040` |
| 15 | **Med** | External helpers report false success: `launch_external` drops exit status (`UpdatePrompt` shows “Installed …” even when `sh -c` fails); clipboard returns `Ok` after first spawnable candidate regardless of exit status (e.g. `wl-copy` present but Wayland unavailable) and never falls back. | [V] | `src/player.rs:37-108`, `src/events/list.rs:867-883`, `src/events/mod.rs:521-548` |
| 16 | **Med** | Absolute/relative path and escaping edges: relative `DOWNLOAD_DIRECTORY` resolves against the launch CWD; `~` only expands leading `~`; `%` in download directory becomes part of yt-dlp output template; update shell command interpolates `PREFIX='{}'` without escaping single quotes; arguments lack `--` terminators. | [V] | `src/config.rs:370-373,567-574`, `src/player.rs:1042-1085`, `src/update.rs:52-63`, all arg builders |

The rest of this document details each class, gives concrete failure scenarios,
code touchpoints, fixes and tests, and ends with a ranked action table and a
short overlap map.

---

## 1. Tool invocation inventory

Every external process in the current tree, with its actual process contract:

| Tool | Callsite(s) | Configurable? | stdin | stdout/stderr | Timeout | Kill on drop/cancel | Exit status checked? |
|---|---|---|---|---|---|---|---|
| `yt-dlp` metadata (`-J`) | `youtube.rs:10-45` (`run_yt_dlp`), `twitch.rs:377-401` (`fetch_vods_ytdlp`) | name hardcoded | `output()` => null | captured | 60 s wrapper, **child not killed** | no | `run_yt_dlp` yes; `fetch_vods_ytdlp` **no** |
| `yt-dlp` stream resolve (`-g`) | `player.rs:889-915` (`resolve_stream_url`) | name hardcoded | null via `output()` | captured | 90 s wrapper, **child not killed** | no | yes (full stderr) |
| `yt-dlp` download | `player.rs:1042-1085` args; `actions.rs:383-398,441-588`; Twitch/Kick VOD actions | name hardcoded; template fixed | **inherited via `status()`** | **nulled** | none | no | only `.success()`; stderr lost |
| `yt-dlp --version` | `main.rs:162-191` | name hardcoded | null `output()` | captured | **none** | no | **no** (stdout only) |
| `ffmpeg` direct download | `download.rs:66-149` | name hardcoded | `-nostdin` | captured stderr (stdout inherited? `Command::output()` captures both; stdout unused) | none | no | yes; removes final on failure |
| `mpv` watch/queue/direct | `player.rs:861-928`, `events/actions.rs`, `events/list.rs` | **hardcoded `"mpv"`** (ignores `PLAYER`; doc 09 overlap) | null (animated) / inherited (non-animated) | null (animated) / inherited | none (playback itself) | no | `.success()` + log scraping |
| `streamlink` playback | `player.rs:1032-1040`; Twitch/Kick actions | `twitch.player`/`kick.player`, **not shell-split** | null (animated)/inherited | null (animated)/inherited | none | no | ignored by callers |
| `streamlink --json` status | `twitch.rs:232-271` | name hardcoded | null | captured | **none** | no | **no** |
| `kill` utility | `player.rs:418-459` (`signal_pid`, `signal_group_pid`) | name hardcoded | inherited | inherited | none | n/a | only `signal_pid` checks `success()`; group ignores |
| `xdg-open` | `events/mod.rs:550-561`, `events/actions.rs:909-915` | name hardcoded; duplicate impl | inherited | **inherited** | none | handle dropped | no |
| clipboard (`wl-copy`/`xclip`/`xsel`/`pbcopy`/`clip.exe`) | `events/mod.rs:521-548` | fixed candidate order | pipe | null | none | blocking `wait()` in async path | **no**, never falls back after spawn |
| `date +%z` | `events/mod.rs:487-508` | name hardcoded | null | captured | none | blocking `output()` once | no |
| editor (`EDITOR`/config) | `events/list.rs`, `events/menus.rs` via `launch_external` | string from env/config, **not shell-split**, quotes not stripped | inherited | inherited | none | no | **no** (status discarded) |
| `sh -c <update cmd>` | `events/list.rs:867-883`, `update.rs:52-63` | generated; shell-interpolated path | inherited | inherited | none | no | **no** (`launch_external` discards exit status) |

Observations from this table:

- Only `streamlink`'s player and the editor are configurable; `yt-dlp`,
  `ffmpeg`, `mpv`, `streamlink`, `kill`, `xdg-open`, `date` are bare names
  resolved through PATH.
- `mpv` direct/fallback paths in `player.rs` still start with literal
  `"mpv"` despite `PLAYER` being documented/checked (`doc 09 §1.1`); the new
  angle here is that `TwitchConfig.player`/`KickConfig.player` are passed as a
  **single argv element** to `streamlink --player`, while
  `check_dependencies` splits them on whitespace, creating a check/runtime
  mismatch for values like `"mpv --fs"` or `"/opt/My Player/mpv"`.
- Three different process-spawning styles are in use (`std::process::Command`
  for animated mpv, `tokio::process::Command::output()`, `status()`,
  `spawn()`), with inconsistent stdin/timeout/kill policy.

---

## 2. Discovery, version parsing and feature detection

### E01 — `check_yt_dlp_version` blocks startup with no timeout [V]

**Touchpoints:** `src/main.rs:162-191`, `src/player.rs:831-838`.

`check_dependencies` runs before terminal setup and calls
`std::process::Command::new("yt-dlp").arg("--version").output()` synchronously.
There is no timeout and `output()` waits for completion; a wrapper/shim that
stalls, a slow NFS/container mount, or a stuck updater hangs Vidi forever with
no UI and no diagnostic.

**Verified synthetic test:** `/tmp/opencode/tools/hangbin/yt-dlp` writes its
PID and sleeps 30. Running the release binary with an isolated `HOME`/`XDG_*`
and `timeout 3` returned exit 124 after 3 s; no dependency/TUI output was
produced, proving the version check was still blocked. Killing Vidi alone left
the shim alive with PPID 1 (see E07).

**Fix [P]:**

- Make version checking non-blocking relative to startup: either skip it or
  run it in a spawned task after the TUI is up, show a status message on
  completion, and enforce a short timeout (e.g. 2–3 s).
- On timeout, kill/reap the child (`kill_on_drop(true)` plus explicit
  `start_kill()`/`wait()`), never rely on dropping an `output()` future.
- Check `output.status.success()` and log/report non-zero results
  separately instead of silently returning.

**Tests [P]:** shim that sleeps; assert `check_yt_dlp_version` returns within
the timeout and child is dead; shim exiting 1 with stderr; shim printing
version on stderr only.

### E02 — `parse_ytdlp_version` silently accepts unparseable/prerelease versions [V]

**Touchpoints:** `src/player.rs:831-838`, `src/main.rs:172-190`.

`parse_ytdlp_version` requires exactly three dot-separated numeric fields and
returns `None` on anything else; `check_yt_dlp_version` treats `None` as “no
warning”. Tests cover `2026.08.19.r34.g8973412` and `nightly`, but not
prerelease strings. A build reporting `2026.07.04rc1` (old minimum) is ignored
completely.

**Verified synthetic test:** executable shim printing `2026.07.04rc1`; Vidi
produced no “yt-dlp is older than …” warning and continued to terminal setup
(exit 1 “No such device or address” in the non-TTY harness).

Also, `check_yt_dlp_version` ignores a nonzero exit status if stdout happens to
contain a parseable string, and treats non-UTF-8 stdout as silently fine.

**Fix [P]:** parse a leading `YYYY.MM.DD` prefix with optional suffix
(`rc`, `.dev`, etc.) instead of requiring the third component to be purely
numeric; if the string cannot be parsed, emit a debug/verbose note rather than
assuming current; check exit status; use a bounded timeout as in E01.

**Tests [P]:** `2026.07.04rc1`, `2026.08.19.dev0`, `v2026.08.19`,
`2026.8.19`, whitespace/multiline, non-zero exit.

### E03 — `binary_exists` is not an executable/PATH capability check [V, overlap]

**Touchpoints:** `src/main.rs:155-160,193-241`. Already noted in doc 09
§1.7/§5.4 (`is_file` only). Confirmed experimentally:

- Isolated PATH containing a mode-0644 `yt-dlp` script plus symlinked
  `mpv`/`streamlink`: Vidi did **not** print the “required tools were not
  found” warning; it proceeded to terminal init and failed only because the
  harness had no TTY.
- Removing that file from the same isolated PATH immediately produced the
  expected `vidi: the following required tools were not found on your PATH:
  - yt-dlp ...` message.

Related discovery issues not covered by the executable-bit note:

- `binary_exists` calls `dir.join(bin).is_file()`; for a configured player
  string with spaces (`"mpv --fs"`), `check_dependencies` does
  `split_whitespace().next()` and checks `mpv`, while the actual launch paths
  either hardcode `mpv` or pass the entire string to streamlink/player. For a
  path containing spaces, both the check and runtime are wrong.
- On Windows, `is_file` does not apply PATHEXT (`mpv` vs `mpv.exe`), while
  `is_mpv_command` explicitly handles `mpv.exe`; the dependency check would
  falsely report `mpv` missing.
- `check_yt_dlp_version` runs even when `binary_exists` passed a
  non-executable file; it fails silently (as observed) and later `spawn`
  errors are swallowed in `watch_video` (`doc 09 §1.1`).

**Fix [P]:** implement `which` semantics: iterate PATH, require Unix execute
bit (`metadata.permissions().mode() & 0o111 != 0`) and regular file, handle
PATHEXT on Windows; return the resolved path/error kind (missing vs
not-executable) to the startup notice. For player/editor config, define
explicit splitting/quoting semantics (see E18) and use the same parser in
`check_dependencies` and launch builders.

**Tests [P]:** split PATH with empty/nonexistent/relative entries; mode-0644
file; directory named like tool; symlink chain; quoted paths/spaces; Windows
PATHEXT unit tests.

### E04 — No feature/capability detection for mpv/ffmpeg/streamlink [V, overlap + new]

**Touchpoints:** `src/main.rs:193-241`, `src/download.rs`, `src/player.rs`,
`src/twitch.rs`.

Doc 08 §5.5 covers the missing `ffmpeg` check/encoder probe; doc 09 §5.4
covers README/check updates. New integration detail:

- No checks at all for `mpv` version/options used by Vidi:
  `--input-ipc-server`, `--audio-file`, `--chapters-file`,
  `--ytdl-raw-options-append`, `--save-position-on-quit`, `--keep-open`
  behavior, or mpv log message format. Older builds silently degrade (no IPC
  controls/progress) or misparse startup logs.
- No `streamlink` version/`--json` feature check; older streamlink lacking
  `--json` or changing its JSON shape silently reports every subscription
  offline (E11).
- No `ffmpeg` capability check for `libmp3lame` (audio-only direct always
  passes `-c:a libmp3lame`), HTTP/TLS protocol support, or demuxers; failure
  only appears as an opaque `ffmpeg failed: …` tail. Doc 08 proposes the
  capability probe; add `--hide_banner -encoders`/version parsing with timeout
  and kill-on-drop.
- `yt-dlp` version floor only covers `visionos`; it does not verify hidden
  `-g`/`--get-url` availability (suppressed from `--help` in yt-dlp 2026.12.12)
  or future output schema changes.

**Fix [P]:** centralize a lazy `ToolCapabilities` probe (PATH lookup +
bounded `--version`/`-hide_banner -encoders` where cheap), cache in
`OnceLock`, and expose friendly errors before download/playback. Prefer
capability/behavior checks (IPC property queries, `--print urls`/JSON parsing)
over parsing human log strings. Do not run probes synchronously before the TUI.

### E05 — yt-dlp invocations inherit user config [V]

**Touchpoints:** all yt-dlp builders: `youtube.rs:10-33`, `player.rs:893-895`,
`player.rs:1042-1085`, `twitch.rs:382-386`. None pass `--ignore-config` or
`--no-config-locations`.

**Local verification:** with isolated `XDG_CONFIG_HOME` containing
`yt-dlp/config` = `--skip-download`, calling yt-dlp's `options.parseOpts()`
with Vidi-like args (`url --output ...`) produced `skip_download=True`; the
user config is loaded from `~/.config/yt-dlp/config` and user/system config
dirs by yt-dlp's `load_configs()`. Consequences:

- Download actions run `yt-dlp <url> --output <template>`; with
  `--skip-download`/`--simulate` in config, yt-dlp exits 0 without writing a
  file, and Vidi reports **“Download complete”**. With `--print title` in
  config, `-J` output can be prefixed/suffixed with extra lines, making
  `serde_json::from_slice` fail for metadata calls. With
  `--cookies-from-browser` it may prompt or fail; with `--flat-playlist` or
  `--playlist-items` it changes playlist resolution; with
  `--sponsorblock-mark` it adds chapters unexpectedly.
- README (`204-224`) says “vidi sets this explicitly on every yt-dlp
  invocation … so it takes precedence over … any ~/.config/yt-dlp/config”.
  That is only true for the scalar/`extractor-args` key it passes; other user
  config options are still active.

**Caveat [?]:** some users may intentionally put auth/cookie options in a
yt-dlp config. If Vidi adds explicit opt-in cookie/auth config later (doc 09
§5.2), decide whether to keep user config only for that or provide a
“pass-through config” option. For deterministic behavior, Vidi's own calls
should be isolated (`--ignore-config`), while an optional documented
`YTDLP_EXTRA_ARGS`/cookie file could be explicit.

**Fix [P]:** add `--ignore-config` (and/or `--no-config-locations` depending on
yt-dlp support/version) to every Vidi yt-dlp invocation; add tests that place
a hostile config in a temp XDG dir and assert the invocation is unaffected.
Update README to stop overstating precedence.

### E06 — mpv user config precedence is only partially controlled [V, overlap]

**Touchpoints:** `player.rs:861-928`, `events/actions.rs:20-50`.

Overlap with docs 05 §5.6 and 09 §1.2 (`keep-open`, watch-later, scripts,
codec/format). New concrete integration edge:

- `mpv_watch_args` (yt-dlp fallback, Play All, Queue, Twitch/Kick VODs,
  Kick resolved URL) never passes `--ytdl=yes`. If a user's `mpv.conf` has
  `ytdl=no` (common when users want pure local playback), all fallback and
  VOD URLs fail to resolve with mpv trying to open `https://youtube.com/...`
  as raw media; direct playback explicitly passes `--ytdl=no` and works, so
  the failure is confusingly partial. Conversely, direct path relies on
  `--ytdl=no` being present; good.
- `--save-position-on-quit=no` is added only by `mpv_direct_watch_args`;
  fallback/Twitch VODs may create mpv watch-later entries while Vidi also
  passes `--start=<resume>`, producing two competing resume mechanisms/side
  files.
- User `script-opts=ytdl_hook-try_ytdl_first=no` still lets ytdl_hook run on
  proxy failures (docs 05); user `load-scripts=no` or scripts that alter
  `--input-ipc-server` can disable Vidi controls.
- `--msg-level=ffmpeg=error` only adjusts ffmpeg; user `msg-level`/`log-file`
  configs interact with the log-watcher design (E36/E39).

**Fix [P]:** for Vidi-managed sessions pass explicit `--ytdl=yes` on
yt-dlp-intended paths (or fail fast with a clear message if `--ytdl=no` was
forced), pass `--save-position-on-quit=no` consistently when
`watch_progress` is enabled, and consider `--no-config` plus an allowlist of
user options only if user-config surprises are to be eliminated. At minimum
document `--ytdl=no`/script interactions in Troubleshooting and test with a
temp `MPV_HOME` containing those options.

---

## 3. Process lifecycle: timeouts, cancellation, orphan/zombie and signals

### E07 — Dropping a timeout future does not kill yt-dlp [V]

**Touchpoints:** `src/youtube.rs:10-33` (60 s), `src/player.rs:891-899`
(90 s), `src/twitch.rs:382-390` (60 s).

Each wraps `tokio::process::Command::output()` in
`tokio::time::timeout`. When the timeout fires, only the future is dropped.
Tokio does not kill a child merely because its `Child`/output future is
dropped unless `kill_on_drop(true)` was set (default false); the child keeps
running (and its stdout/stderr pipes are closed).

**Verified synthetic test:** started Vidi with a fake `yt-dlp` that writes its
PID then `sleep 30`; after 1 s the process tree was:

```
10721  vidi
10731  /bin/sh .../hangbin/yt-dlp --version   (parent 10721)
```

After `kill -TERM 10721` (Vidi only), the shim was reparented:

```
10731  PPID 1  /bin/sh .../hangbin/yt-dlp --version
```

This is the same pattern used by metadata search/feed fallbacks and stream
resolution: a timed-out yt-dlp continues consuming CPU/network, may hold
locks/temp files, and may make YouTube requests after Vidi already reported
failure — bad for rate limits and on a 7.6 GB machine.

**Failure scenario:** flaky network causes 8 subscription-feed fallbacks to
hit the 60 s timeout; eight yt-dlp processes keep running, continue retry
logic, and can overlap the next UI refresh/request cycle.

**Fix [P]:**

- Add `mut cmd = tokio::process::Command::new(...)`; set
  `.kill_on_drop(true)` (and `.stdin(Stdio::null())`, `.stdout(piped)`,
  `.stderr(piped)`), then run under timeout with a helper that on timeout
  calls `child.start_kill()` / `child.kill().await`, awaits the child, and
  returns a typed `TimedOut` error. On Unix consider `process_group(0)` and
  killing the group so yt-dlp's postprocessors/ffmpeg children don't survive
  either.
- Bound all yt-dlp calls through one wrapper (`run_ytdlp(args, timeout)`), so
  kill/status/stderr policy is uniform.
- Consider cancelling in-flight yt-dlp on app exit as well (E09).

**Tests [P]:** fake PATH shim that writes PID and sleeps; assert the wrapper
returns timeout error and `kill(pid, 0)` fails/process reaped; assert no
children left; cancellation by dropping outer future; stdout/stderr drain on
large output.

### E08 — `run_background` process contract is unsafe [V, overlap + stdin detail]

**Touchpoints:** `src/player.rs:775-789`; callers `events/actions.rs:383-398,
441-588`, `events/list.rs:304-326,347-369`.

```rust
tokio::process::Command::new(args[0])
    .args(&args[1..])
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .status()
    .await
```

- **stdin is inherited** from the parent (raw-mode TUI terminal), unlike
  `spawn_detached` and the player spawn paths which set stdin null. Any
  yt-dlp prompt or input read (cookie/keyring prompt from a user config,
  extractor prompts) competes with TUI key events and can hang/corrupt the
  terminal. Add `.stdin(Stdio::null())` and yt-dlp `--no-input` (check
  availability).
- stdout/stderr are nulled: all useful errors are lost; only
  `"Process exited with <status>"` is shown (doc 08 §1.1/§5.2 overlap). The
  process can run indefinitely (no timeout/cancel) and is not killed when
  the spawned tokio task/app exits.
- Exit status is only `.success()`; signal terminations show `signal: N`
  (fine) but stderr reason is gone. Combining E08 + doc 08's captured
  stderr-tail runner is high value.

**Tests [P]:** fake command reading stdin must see EOF immediately; command
writing stderr returns non-zero with tail retained; timeout/cancel kills and
reaps; app shutdown cancels background jobs.

### E09 — No signal handling / shutdown cleanup for child processes and terminal [V, overlap + signal detail]

**Touchpoints:** `src/main.rs:34-153,243-295`, `src/player.rs:461-626`,
`src/events/actions.rs` download tasks.

Doc 09 §1.5 covers panic-hook/RAII terminal/cursor issues. New integration
angle:

- Only a panic hook restores terminal state; there is **no SIGTERM/SIGINT/SIGHUP
  handler**. If Vidi is killed by the session manager, `kill`, SSH hangup, or
  system shutdown while:
  - mpv is playing (animated child has `process_group(0)`), mpv/streamlink
    may stay alive; direct proxy task dies with runtime so mpv logs failures;
  - yt-dlp/ffmpeg download tasks are running, dropping the tokio runtime does
    not kill them (no `kill_on_drop`), so downloads continue orphaned;
  - the terminal may be left in raw mode/alternate screen/mouse-capture mode
    (panic hook does not run on signals).
- Even normal `Ctrl-C` is only a crossterm key event while raw mode is active;
  non-animated external players restore raw mode before spawning, and if a
  signal arrives there behavior depends on the default handler.
- `spawn_detached` (`player.rs:762-773`) drops the `Child` immediately; it
  relies on tokio's orphan reaping and gives callers no PID to clean up on
  app exit. For “Watch + Chat” streamlink/mpv, closing Vidi leaves playback
  running by design, but failures are silently swallowed (`.ok()`).

**Fix [P]:**

- Install signal handling (e.g. `tokio::signal::unix` for SIGTERM/SIGINT/
  SIGHUP) that sets the same shutdown path as Ctrl-C: restore terminal state
  via an RAII guard, kill/reap owned player/download child process groups with
  a timeout, and remove temp files. On Windows handle console close if
  relevant.
- Track every spawned child/task in a small process registry; set
  `kill_on_drop(true)` for download/tool commands or explicitly kill on
  shutdown; cancel download tasks via `JoinHandle::abort` + cleanup.
- Consider not detaching “Watch + Chat” child or at least record PID/log for
  diagnostics.

### E10 — Signaling uses external `kill` and has PID/group races [V]

**Touchpoints:** `player.rs:418-459,604-615,484-497`.

- `signal_pid`/`signal_group_pid` spawn `kill` from PATH. In a minimal PATH
  (systemd user service, cron, container, restricted desktop launcher) the
  command may be missing; `signal_group_pid` ignores the result, so the 2 s
  SIGTERM escalation never happens. At 4 s `run_now_playing` calls
  `child.kill()` which signals only the direct child, not a process group
  containing streamlink's player or a wrapper's children.
- `signal_group_pid(pid, "-TERM")` uses `kill -TERM -<pid>`; BusyBox/procps
  variants differ on negative-PID parsing/`--` semantics.
- Watcher race: `launch_player_status_watched` spawns a detached watcher task
  that returns a boolean and then calls `signal_group_pid(pid, "-TERM")`
  (`604-615`). `done` is only set after `run_now_playing` returns; if the
  child exits right around that check (or `child.try_wait` returns first),
  the watcher can signal a PID/PGID that has exited and been reused. It also
  has no ownership of/reaping of the child.
- Use in-process `libc::kill`/`nix::sys::signal::killpg` or `CommandExt`/
  pidfd where available; store a unique child process group handle and check
  liveness before signaling; cancel watcher before reaping/exit.

**Tests [P]:** PATH without `kill`; fake child spawning a grandchild; assert
group termination and no survivors; watcher/exit race with a short-lived
child; non-Unix compile guard.

### E11 — Additional lifecycle edges in player/download tasks [V, overlap]

- `run_now_playing` returning `Err` (terminal poll/write, `try_wait`) drops the
  child without kill; doc 09 §1.5 covers; add that the proxy is then dropped
  while mpv continues, and `attempt_watch_direct` returns `Err` which
  `watch_video` swallows (`doc 09 §1.1`).
- `progress::track`/`spawn_ipc_session` tasks are detached and can run up to
  15 s after a failed spawn; doc 09 §1.5 covers double IPC client. New
  detail: `socket_path()` (`progress.rs:82-88`) uses only `subsec_nanos()`
  (not full `as_nanos()`), so on filesystems/clocks with coarse resolution
  two rapid calls in the same second can collide; existing
  `socket_paths_unique` test is thus clock-resolution dependent. Use full
  timestamp + atomic counter + random suffix.
- Unix-domain socket path length: `mpv-<pid>-<nanos>.sock` under arbitrary
  `XDG_CACHE_HOME` can exceed Linux's ~108-byte `sun_path` limit; mpv fails
  to create the IPC socket (playback may continue), progress stays
  disconnected, and the 15 s connect loop runs. Check path length and fall
  back to `/tmp`/short socket dir or use a short hashed name.
- `spawn_ipc_session` and its `pending` queue mid-layer no bug; note poll loop
  sends four property requests then sleeps 400 ms after waiting up to 400 ms,
  so state refresh is ~800 ms not 400 ms; `apply_ipc_reply` ignores `error`
  responses (e.g. `property unavailable`) but only updates on matched
  `request_id` with `data`; acceptable but tests should cover error/null/
  non-numeric `data` and multi-reply lines.

### E12 — streamlink status and Twitch VOD yt-dlp checks can hang or mask failure [V]

**Touchpoints:** `src/twitch.rs:232-271`, `273-286`, `377-401`.

- `check_streamlink_status`:
  - `Command::new("streamlink").args([url, "--json"]).output().await` has
    **no timeout**. A hung streamlink (network, DNS, interactive config)
    makes `fetch_subscriptions` wait forever because `streamlink_parallel`
    waits for all `JoinSet` tasks.
  - `streamlink_parallel` spawns **one process per subscription with no
    semaphore** (contrast feed semaphore 8). A user with 100 Twitch subs can
    fork 100 streamlink+Python processes on a 7.6 GB laptop.
  - It ignores `out.status`: nonzero with error JSON/no JSON becomes
    `is_live=false` (offline), indistinguishable from genuinely offline;
    stderr never surfaced.
  - JSON parsing uses `unwrap_or(Value::Null)` and only looks for
    `streams` object / `metadata.title` / `metadata.category`; streamlink
    output changes or partial JSON silently mark all channels offline.
- `fetch_vods_ytdlp` (`377-401`): checks only `output.stdout.is_empty()`;
  ignores nonzero exit status and uses `serde_json::from_slice(...).unwrap_or(
  Value::Null)`, returning `Ok(vec![])` on error. A failed Twitch VOD fetch
  appears as “no VODs” instead of an error. Its 60 s timeout also orphans
  yt-dlp (E07) and lacks `--ignore-config` (E05).
- `twitch::fetch_subscriptions` falls back to streamlink only when GQL fails
  or returns empty (`87-97`), so GQL failures can trigger the expensive
  fallback storm; bound concurrency and add a per-call timeout plus overall
  deadline.

**Fix [P]:** use the shared bounded process runner with timeout/kill;
semaphore cap (e.g. 4–8) and an overall deadline; treat streamlink exit
status/parse failures as per-channel error state rather than offline; parse
JSON with typed structs and bounded stderr tail; in `fetch_vods_ytdlp`,
check status, surface last stderr line, and kill on timeout.

**Tests [P]:** fake `streamlink` sleeping; 20 subscriptions assert max
concurrency/cancel; nonzero exit JSON; malformed JSON; fake yt-dlp nonzero
with stdout; timeout cleanup.

---

## 4. Argument construction, escaping, config precedence and working directory

### E13 — No `--` option terminators / user-controlled URLs and qualities can be parsed as options [V]

**Touchpoints:** all argument builders (`player.rs:840-1085`,
`youtube.rs:14-28`, `twitch.rs:234,385`, `download.rs:88-139`,
`events/mod.rs:550-561`).

Examples of current argv order:

```
yt-dlp <url> -J --flat-playlist ...
yt-dlp --no-warnings --no-playlist -f <selector> -g <url>
yt-dlp <url> --output <template> ...
streamlink --player <player> <url> <quality>
mpv <url> --force-media-title=... --ytdl-format=...
ffmpeg ... <output_path>
```

Risks:

- URLs normally generated (`https://...`) or prefixed (`ytsearchN:...`) are
  safe, but `custom_playlists.json`, `subscriptions`, and URLs returned by
  yt-dlp JSON are user-editable/persisted; a URL beginning with `-`
  (`--config-location ...`, `--skip-download`, `-o ...`) is treated as an
  option by yt-dlp/streamlink/mpv because no `--` precedes positional
  arguments. Quality strings from `twitch.conf`/`kick.conf` also flow into
  positional or selector contexts (`streamlink ... <quality>`,
  `ytdl_format`).
- `mpv_direct_watch_args` and `mpv_watch_args` place URLs in positional
  positions without `--`; mpv option parsing does accept options after a
  filename, so a filename/URL beginning with `-` is ambiguous.
- `ffmpeg` output path can begin with `-` only for weird relative
  `DOWNLOAD_DIRECTORY` (E17), but the same class of issue applies.
- `spawn_detached`/`launch_external` for editor path can receive a value
  starting `-` only in the editor argument slot; less severe.

**Fix [P]:** use `--` before positional URL/filename arguments where the
tool supports it (`yt-dlp ... -- <url>`, `mpv [options] -- <url>`,
`streamlink [options] -- <url> <quality>`, `ffmpeg [options] -- <path>` if
supported) and validate/reject URLs that do not match expected schemes for
each command; validate quality strings against known patterns. Add unit tests
for a URL/title/quality starting with `-`.

### E14 — Kick VOD quality names break `ytdl_format` [V]

**Touchpoints:** `src/events/actions.rs:285-308` (`watch_kick_vod`),
`src/player.rs:793-821`.

`watch_kick_vod` calls:

```rust
let quality = player::live_quality(&app.config.kick.quality);
let resolved = player::resolve_stream_url(&vod.url, &quality).await;
let mut args = player::mpv_watch_args(&playback_url, &vod.title, &quality, "");
```

`live_quality` returns `kick.quality` verbatim (it is a **streamlink**
quality list such as `720p60`, `1080p60`, `audio_only`, `worst`), whereas
`resolve_stream_url` calls `ytdl_format(quality)` which assumes a numeric
height prefix:

```
bestvideo[height<=1080p60]+bestaudio/...
```

yt-dlp rejects that format selection, so “Could not resolve VOD” appears for
any non-default Kick quality. `watch_live_stream` archives correctly use
`twitch_quality_to_height` (`actions.rs:234-235`), and Twitch VODs use
`youtube.video_quality` (numeric UI options), so this is specifically a Kick
VOD integration bug. Also `audio_only` maps through `live_quality` as
`audio_only` (invalid selector) instead of `bestaudio`.

**Fix [P]:** normalize platform quality before feeding yt-dlp:
`twitch_quality_to_height`-style parsing or a dedicated
`kick_quality_to_ytdlp`/`quality_to_ytdlp_height` helper; for `audio_only`
use `bestaudio`/`-x` or reject with clear message if mpv requires audio+video;
ensure the same normalized height is used for `mpv_watch_args`'s format.

**Tests [P]:** `ytdl_format`/conversion table for `best`, `1080p60`, `720p`,
`worst`, `audio_only`, numeric, whitespace; assert selector parses in a fake
yt-dlp argument test (and optionally a local yt-dlp `--simulate` against a
local manifest if available).

### E15 — `resolve_stream_url` loses the audio URL from multi-line `-g` output [V]

**Touchpoints:** `src/player.rs:889-915`.

`ytdl_format` selects `bestvideo+bestaudio/...`. For split formats yt-dlp's
`-g`/`--get-url` prints the URLs of **all requested formats**, newline
separated. Installed yt-dlp source confirms:

- `options.py:1276-1278`: `-g`, `--get-url` has `help=SUPPRESS_HELP`
  (hidden/deprecated surface, not in `--help`).
- `YoutubeDL.py:3230-3234,3283`: for `requested_formats`,
  `info_copy['urls'] = '\n'.join(...)`, and `print_field('url','urls')`
  prints the whole string with newlines.
- Local Python check with `YoutubeDL._forceprint` and a synthetic
  `requested_formats` returned `'https://example/video-only\nhttps://example/audio-only'`.

Vidi parses only:

```rust
let url = stdout.lines().map(str::trim).find(|l| !l.is_empty())
```

so only the video-only URL is returned and passed to mpv; audio is lost (or
yt-dlp resolves a muxed fallback only if the selector falls through to one
format). For Kick VODs/Twitch-like streams this can yield video-only silent
playback or failure; the bug is format-dependent (`[?]` for how often Kick
returns split formats; definitely wrong for any split format).

**Fix [P]:**

- Parse all non-empty stdout lines: one URL -> direct video (may include
  audio if muxed), two URLs -> map to `--video-file`/`--audio-file` (or pass
  to mpv via `--audio-file=` like direct path) with video/audio role
  semantics; reject >2 lines with clear error.
- Prefer `--print`/JSON (`-J`) or a format selector that guarantees a single
  muxed URL if mpv is expected to open one URL; avoid hidden/deprecated `-g`
  or version-gate it.
- Add a pure `parse_resolve_stream_urls(stdout: &str, stderr, status)` function
  with tests for 1 line, 2 lines, blank/warning lines, CRLF, error.

### E16 — Config parsing: inline comments, quotes, multiword editor/player, template values [V]

**Touchpoints:** `src/config.rs:315-405` (`parse_kv`, loaders),
`370-373` (`DOWNLOAD_DIRECTORY`), `567-574` (`shellexpand_tilde`),
`src/main.rs:202-221`, `src/player.rs:1032-1040`, `src/events/list.rs:792-801`,
`src/events/menus.rs` editor calls.

`parse_kv` trims the whole line, skips only full-line `#` comments, and
returns everything after the first `:` trimmed. It does not:

- strip inline comments: `PLAYER: mpv # terminal player` becomes executable
  name `"mpv # terminal player"`; `YTDLP_CLIENT: visionos,web # note` is
  passed into `youtube:player_client=...`; `QUALITY: 1080 # best` breaks
  selector parsing;
- strip surrounding quotes: `EDITOR: "vim"` yields `"vim"` with quotes and
  fails to spawn; generated `twitch.conf`/`kick.conf` use
  `PREFERRED_EDITOR="nano"` and their `=` branch strips quotes, but the `:`
  branch does not (inconsistent);
- shell-split commands with arguments: `EDITOR="code --wait"` or
  `PLAYER="mpv --fs"` are treated as one executable name by
  `launch_external`/`streamlink --player`; `check_dependencies` instead takes
  `split_whitespace().next()` (so it checks `mpv`/`code` but runtime passes
  the whole string to streamlink or hardcodes `mpv`).
- handle values with trailing spaces/`#` intended literally (need documented
  quoting escape if inline comments become supported).

`DOWNLOAD_DIRECTORY` handling only expands a leading `~` via string
concatenation (`~user` becomes `home + "user"` wrongly; `$HOME`/`${HOME}`
remain literal; relative paths stay relative — E17).

**Fix [P]:**

- Define and implement a tiny config value parser: optional surrounding
  quotes (`"..."`/`'...'`), escape handling, inline comments only when
  preceded by whitespace + `#` outside quotes; apply consistently to all
  `vidi.conf`/twitch/kick/peertube keys. Add unit tests for values with `#`,
  quotes, `=`, spaces.
- Decide command semantics for `EDITOR`/`PLAYER`: either parse a quoted
  argv-like string (shell-words parser, no shell execution) into
  program+args and use it everywhere (including check_dependencies), or
  document single-executable values only and validate/warn at startup that
  spaces/quotes are unsupported. For `streamlink --player`, if multiple args
  are supported by streamlink use `--player-args`/`--player` separately; do
  not pass a whole command string as one executable.
- Expand `~` only for exact `~`/`~/...`; reject `~user` or leave literal;
  expand environment variables only if explicitly supported; normalize
  `download_directory` to an absolute path at load (E17).

### E17 — Relative/tilde/`%` download directory and path templating [V]

**Touchpoints:** `src/config.rs:370-373,567-574`, `src/player.rs:1042-1085`,
`src/download.rs:83-145`.

- All commands inherit Vidi's CWD. If `DOWNLOAD_DIRECTORY: downloads` is
  configured, direct `tokio::fs::create_dir_all(&dir)` and ffmpeg output are
  relative to wherever Vidi was launched (desktop launcher vs terminal differ
  and may be unwritable); yt-dlp `--output` is likewise relative. Normalize
  to absolute on load.
- `ytdlp_download_args`/`_audio_args` build an output template by joining
  `download_dir` with `%(channel)s/%(title)s.%(ext)s`. A literal `%` in the
  configured directory (e.g. `/home/fel/Videos/100%`) becomes a yt-dlp output
  template directive and causes “Invalid output template”/unexpected path.
  Either reject/escape `%` in the literal prefix (yt-dlp template escaping)
  or use `--paths` (`-P`) / a cwd-independent template plus a safe temp dir.
- Direct audio/video output uses `sanitize_component` for channel/title but
  does not cap filename byte length, handle Windows reserved names
  (`CON`, `NUL`, `COM1`, trailing dots/spaces after sanitization), or
  normalize Unicode/case collisions. Very long titles or reserved channel
  names can fail/behave differently across platforms.
- `sanitize_component` replaces control chars and path separators (good);
  `ffmpeg` output path is a separate argv but no `--` guard if it starts `-`
  (E13).
- Direct output directory is created with `create_dir_all`; errors propagate
  for downloads, but `attempt_watch_direct` ignores `create_dir_all` failure
  for cache logs/sockets (E36).

**Fix [P]:** resolve relative paths against a stable base (HOME/config dir;
probably reject relative `DOWNLOAD_DIRECTORY` or document), escape `%` for
yt-dlp template, cap UTF-8 filenames safely (byte length preserving
extension, e.g. 180–200 bytes), map reserved names, and use a temp sibling
file for direct download (E30).

**Tests [P]:** config path parser (quoted/relative/tilde/`%`), `absolute`
normalization, yt-dlp template escaping, long Unicode title truncation,
reserved names; CLI argv contains one element with spaces/Unicode/newlines.

### E18 — Remote titles/control characters reach argv/logs unfiltered [V/P]

**Touchpoints:** `src/player.rs:861-887`, `src/events/actions.rs:31-38,84-108`,
`src/download.rs:102-104`, `src/sponsorblock.rs:140-155`.

Filenames are sanitized for direct downloads, but titles from YouTube/Twitch/
Kick/PeerTube metadata are passed raw to:

- `--force-media-title=<title>` and
  `--script-opts-append=mpris-title=<title>`;
- `--metadata title=<title>` for ffmpeg;
- chapters metadata titles from SponsorBlock descriptions (doc 08 §3.3
  already proposes FFmetadata escaping; note here it crosses external tool
  input);
- TUI status/log/error strings (newline/ANSI control characters can break
  layout; titles can theoretically contain newlines/control chars from API).

A NUL byte in a title makes `Command::arg` fail with “nul byte found” on
Unix; a title beginning with `-` is safe inside `--opt=value`, but newline/
control chars remain. `--script-opts` comma/title tests pass with mpv v0.42
(we verified `mpris-title=Title,osc=no,foo=bar` is preserved as one value —
do not report comma splitting as a bug on this mpv), but mpv version changes
or title newlines remain an integration surface. `--chapters-file` metadata
syntax injection from SponsorBlock descriptions is covered by doc 08; mention
escaping (`\`, `=`, `;`, `#`, newline) and sanitization before passing to
mpv/ffmpeg.

**Fix [P]:** sanitize display/title strings for control characters/NUL before
argv/TUI (replace newlines/ANSI with spaces or strip; keep original for
metadata if valid), reject titles containing NUL with a user message, and
escape FFmetadata/ffmpeg metadata values per format. Add tests for `-`,
spaces, quotes, newline, ANSI, non-BMP Unicode, and NUL.

### E19 — Update shell command interpolation and ignored exit status [V]

**Touchpoints:** `src/update.rs:52-63`, `src/events/list.rs:867-883`,
`src/player.rs:103-108`.

`install_command` returns:

```
curl -fsSL <URL> | PREFIX='<dir.display()>' sh
```

executed through `launch_external(&["sh", "-c", &cmd])`. If the executable
directory contains a single quote, the shell quoting breaks (unmatched quote
or injection); path also not escaped for other shell cases. `launch_external`
maps any `ExitStatus` to `Ok(())` (`launch_player_status(...).map(|_| ())`),
so `UpdatePrompt` unconditionally reports “Installed <tag> — restart vidi”
even when `curl`/`sh` failed (offline, permission denied, wrong PREFIX).
Same ignored-status problem affects editor launches (`let _ = launch_external`
in list/menus), so a bad `EDITOR` exits with no feedback.

**Fix [P]:** avoid `sh -c` string interpolation: run the installer script via
`curl`/download with allowed exit code checked, or shell-quote the path
robustly (`'` -> `'\''`) and pass the prefix as an environment variable to a
fixed script; make `launch_external` return `Result<ExitStatus>` or check
`status.success()` in callers and show errors. For editors, parse argv and
surface spawn/nonzero status in status bar (keep terminal restore).
**Tests [P]:** path with `'`, spaces, `$`; failing fake `sh`/`curl` returns
error and no success message; editor missing/exit 1.

---

## 5. yt-dlp output parsing and failure classification

### E20 — `parse_playlist_json` keeps invalid/null entries as empty videos [V]

**Touchpoints:** `src/youtube.rs:47-77`, `json_to_video` `79-190`.

`entries.iter().map(|e| json_to_video(e, ...))` maps every entry, including:

- `null` entries (unavailable/removed videos in yt-dlp playlists);
- playlist/channel entries (`_type: "playlist"`) from search/channel
  playlists returned by fallback runs;
- entries missing `id` or `url` (schema/partial error).

`json_to_video` fills `title = "(no title)"`, `id = ""`, `url = ""` (or
watch URL only if id nonempty). `parse_playlist_json` only filters empty id
for the single-object branch, not for `entries`. Result: blank/empty URL rows
in the UI; selecting one passes empty URL/title to mpv/yt-dlp or triggers
misleading errors; duplicates/ordering may be polluted. This is especially
likely on `run_yt_dlp` fallbacks for channel `/playlists` tabs or searches
(doc 09 §2.1 notes playlist-card handling; independent parsing bug).

**Fix [P]:** skip `Value::Null`, non-object, entries without usable
`id`/`url`; explicitly decide how playlist entries are represented (don't
pretend they are `Video`); use `webpage_url`/`url` validation; dedupe
preserving order; handle yt-dlp schema fields `duration` fallback to
`duration_string`, `uploader`/`channel` variants, `ie_key`. Add fixtures:
null entry, playlist entry, partial entry, missing url but id, deleted video,
mixed.

### E21 — Error/stderr extraction is lossy or inconsistent [V]

**Touchpoints:** `youtube.rs:35-45`, `player.rs:901-904`,
`twitch.rs:392-401`, `download.rs:49-64`, `player.rs:737-760`.

- `run_yt_dlp` reports only `stderr.lines().last()` (or `"no output"`), which
  for yt-dlp's multi-line errors often misses the actual `ERROR:` line or
  takes a trailing hint/help line; a `\r`-progress line or color escape can
  also be the “last line”. `lines()` drops trailing blank lines but not
  earlier warnings.
- `resolve_stream_url` includes the **entire** trimmed stderr in the error
  string; a verbose warning-heavy stderr can be huge and end up in the status
  bar (truncation happens later in UI; still poor).
- `fetch_vods_ytdlp` ignores status entirely (E12).
- `download.rs::stderr_tail` keeps last 3 non-empty lines; ffmpeg errors
  sometimes end in a generic line, losing the first `Error …` line. It also
  joins with `" | "` and does not strip ANSI/control chars or bound size
  beyond 3 lines.
- `mpv` error parsing (`playback_error_summary`) is string/format based and
  localized/version-dependent (docs 05/09 overlap); no structured exit reason
  from mpv/IPC.

**Fix [P]:** shared bounded stderr accumulator (ring buffer ~8–16 KiB) plus
extraction that prefers `ERROR:`/`Error` lines (first or all), strips ANSI/CR,
redacts signed URL query strings, and reports `(status/signal, tail)` rather
than only last line/whole stderr. Keep full stderr in debug logs if needed.
Tests with multi-line yt-dlp/ffmpeg fixtures (bot check, 403, network, partial
file, ANSI, CR progress).

### E22 — `-J`/`-g` JSON/schema fragility under tool updates [V/R/P]

**Touchpoints:** `youtube.rs:10-45`, `twitch.rs:377-401`,
`player.rs:889-915`, `youtube.rs:47-190`.

- `-J --flat-playlist` assumes single JSON object from yt-dlp; any stdout
  contamination (user config `--print`, warning to stdout, ANSI, extra text)
  fails serde parse with `Failed to parse yt-dlp JSON output` and loses all
  entries. Parse only the JSON document or use `--dump-single-json` with
  `--no-warnings` and `--ignore-config`; consider stderr capture/status first.
- `-g` is a suppressed/deprecated option in yt-dlp 2026.12.12; an update can
  remove or alter it without a parseable version check noticing beyond the
  date floor. Prefer documented `--print`/JSON or mpv's ytdl hook; if keeping
  `-g`, feature-test/version-gate and handle multi-line output.
- `parse_ytdlp_version` floor check only runs for a literal `yt-dlp` file;
  nightly/dev builds may report formats not parsed (E02).
- `json_to_video` assumes `url`/`webpage_url` and `duration_string` present;
  flat-playlist entries may provide `duration` numeric instead, yielding empty
  duration; capture both.

**Fix [P]:** centralize `YtDlpOutput` parser with status/stderr handling and
JSON extraction tolerant of leading/trailing noise (or enforce clean config),
typed schema fallbacks, and tests for yt-dlp fixtures/version-specific
fields. Version-gate `-g` or replace it.

---

## 6. ffmpeg and direct-download integration

### E23 — `ffmpeg -y` destroys existing output on failure [V, overlap + verified]

**Touchpoints:** `src/download.rs:88-145`.

Overlap with doc 08 §5.2 (“on kill/power loss partial remains; `-y` also
destroys previous good file on failure”). New verified evidence and sequence:

1. Existing final path `/tmp/.../existing.webm` contains 16 bytes of “good old
   content”.
2. Run the equivalent direct copy command with `ffmpeg -nostdin -y
   -hide_banner -loglevel error -i test.mp4 -c copy existing.webm` (H.264
   into WebM, a codec/container mismatch). ffmpeg exits 234 with
   `Only VP8 or VP9 or AV1 ...` after opening/truncating the output; file is
   now 264 bytes (corrupted/partial), not the old content.
3. Vidi's error branch then calls `tokio::fs::remove_file(&path)` unconditionally
   (`download.rs:108,142`), so the previous successful download is deleted.
4. The same happens on SIGKILL/disk full/network abort mid-write or if the
   app exits while ffmpeg runs (orphan may continue/remove not run, leaving a
   partial file that looks complete).

**Fix [P]:** write to a unique temp file in the same directory (e.g.
`.vidi-<pid>-<counter>.<ext>`; ffmpeg needs recognized extension for format
inference), run ffmpeg with `kill_on_drop(true)` and cancellation/timeout,
verify exit status + basic probe/duration, then `fs::rename` atomically to
final; remove temp on every error path; never remove a pre-existing final
file. Add `--no-overwrite`/collision option in future. Tests: simulate failing
ffmpeg (bad map/codec) while final file exists and assert final bytes
unchanged and temp removed; concurrent same-title downloads don't clobber.

### E24 — Stream selection / container assumptions lack validation [V]

**Touchpoints:** `download.rs:29-47,88-139`, `innertube.rs:518-604`.

- Video `-map 1:a:0` is not optional when `proxy.audio_url` is Some; if the
  audio input is malformed/missing stream (wrong content type or an empty
  proxy response), ffmpeg fails (then falls back yt-dlp). If audio is absent
  in muxed stream, `-map 0:a:0?` optional handles it.
- Container extension is inferred from **MIME content type** only; it does
  not inspect codecs. Cross-container `-c copy` can fail (as E23 test shows
  H.264 into WebM) or produce incompatible output if content-type metadata
  lies/changes. YouTube adaptive mime typically matches codecs, but a media
  server/format change or a fallback resolver could break assumptions.
- Audio-only pipes `proxy.audio_url.unwrap_or(proxy.video_url)` into
  `-vn -c:a libmp3lame -b:a 192k`; for a live/passthrough manifest
  (`stream.passthrough` not rejected; doc 08 §1.1) or a video-only input with
  no audio, failure is delayed/opaque. `libmp3lame` availability is unprobed
  (E04).
- No `ffprobe`/post-mux validation: ffmpeg can exit 0 with a zero/truncated
  output under upstream truncation; direct download reports “complete”
  without checking duration/streams/file size vs `video_length+audio_length`
  (doc 08 proposes progress/verification).
- Metadata: only audio path sets `title=`; video path omits title/artist/
  channel/date/cover art; audio lacks `-id3v2_version 3` compatibility
  (doc 08 §2.4 overlap).
- `stderr_tail` (E21) can hide actual cause; `Command::output()` captures
  stdout/stderr in memory and is not cancellable (doc 08 overlap).

**Fix [P]:** reject `stream.passthrough` before proxy/ffmpeg (cross-ref doc
08); probe or know selected codecs from InnerTube and choose container/maps
deterministically; add `?`/explicit stream validation and error messages; add
optional `ffprobe` validation/duration check (if present) or at least output
size/exit sanity; run via shared process runner with kill/cancel/progress;
temp file + atomic rename (E23); metadata fields from UI.

### E25 — Direct download `ffmpeg` path starts relative/with `-` / no timeout [V]

- Output path is passed as the last arg without `--`; relative configured
  directory means CWD dependence (E17/E13). Spawn failure (`failed to run
  ffmpeg`) returns raw OS error, no fallback message distinction, but caller
  does fall back to yt-dlp; `ffmpeg` not checked at startup (doc 08 overlap).
- No timeout: a stalled localhost proxy/ffmpeg stays in `output()` forever;
  dropping the spawned tokio download task on app exit doesn't kill ffmpeg
  (E09). Add `kill_on_drop(true)` and cancellation wiring.

---

## 7. mpv integration and IPC

### E26 — Post-exit `● Audio` log check falsely fails when log is missing/unreadable [V]

**Touchpoints:** `src/events/actions.rs:122-130`, `src/player.rs:634-735`.

```rust
let mut log_text = tokio::fs::read_to_string(&log).await.unwrap_or_default();
let mut success = status.success();
if success && stream.audio_url.is_some() && !log_text.contains("][cplayer] ● Audio") {
    success = false;
    log_text.push_str("\n[e][cplayer] Failed to open audio stream\n");
}
```

If `log_path` cannot be created/written (read-only `XDG_CACHE_HOME`, full
disk, permission error on cache dir, `create_dir_all` failure ignored at
`actions.rs:28-29`, path too long), mpv still plays successfully but its log
is empty or missing. Vidi then marks success false with synthetic retryable
failure; `watch_video` re-resolves and launches mpv again, then may enter
the yt-dlp fallback — after the user already watched/listened once.

**Verified synthetic test:** local mpv with Vidi-like args
(`--audio-file=test.m4a --ytdl=no --save-position-on-quit=no
--msg-level=ffmpeg=error --log-file=/nonexistent-dir-vidi/x.log test.mp4`,
`--vo=null --ao=null --frames=2`) exited **0** and printed
`Failed to open log file '/nonexistent-dir-vidi/x.log'` to stderr; the log
file did not exist. With a normal writable log, mpv v0.42 wrote
`[   0.045][i][cplayer] ● Audio ...` and `AO: ...` lines.

**Additional fragility:** the check/monitor depends on exact human log strings
(`][cplayer] ● Audio`, `AO: `, `googlevideo.com`); mpv version changes or a
future log formatting change can silently cause false failures/retries (doc 09
§1.1/§1.6 notes early-quit/build variation; this adds the log-I/O failure
mode and suggests replacing with a positive runtime signal). Also
`create_dir_all` errors are ignored at `actions.rs:28-29`; `--log-file`
failure itself isn't checked.

**Fix [P]:**

- Never treat missing/unreadable log as evidence of audio failure. Distinguish
  `log_unavailable`/`exit status` from `log says audio failed`; only synthesize
  failure when log was readable and either contains an explicit audio-open
  failure or playback/IPC/proxy evidence says audio never opened.
- Prefer positive signals: ask the proxy for `audio_bytes_sent > 0`/open
  counters (already available in `StreamProxy`) and/or query mpv IPC
  properties (`track-list`/`audio-codec`/`audio-params`/`ao`/`eof-reached`)
  after startup instead of scraping log lines. This also gives a robust
  startup-health decision (docs 05/09 proposals).
- Check/treat log-file open failure explicitly: ensure cache dir writable up
  front or pass a temp path known writable; surface a warning rather than
  retrying playback.
- Tests: analyzer fn with (status, log_option) cases — unreadable log + exit 0
  with audio URL should be **success**; readable log with no audio + open
  failure should fail; early user quit; `AO:` only; new mpv log format fixture.

### E27 — `prune_stale_mpv_files` scans the wrong directory [V]

**Touchpoints:** `src/main.rs:104-117`:

```rust
let dir = config::youtube_preview_cache_dir();
...
preview::prune_thumbnail_cache(&dir);
player::prune_stale_mpv_files(&dir);
```

`youtube_preview_cache_dir()` is
`youtube_cache_dir().join("preview_images")` (`config.rs:283-285`), whereas
`player::log_path()` (`player.rs:930-936`) and `progress::socket_path()`
(`progress.rs:82-88`) create files in `youtube_cache_dir()` itself
(`~/.cache/vidi/`). Therefore the periodic prune:

- never visits the directory containing `mpv-*.log` / `mpv-*.sock`;
- scans `preview_images` for `mpv-*`, which will not match real logs;
- additionally `prune_stale_mpv_files` matches only `.log`/`.sock`, so
  `actions.rs:99` `log.with_extension("chapters")` (`mpv-<pid>-<nanos>.chapters`)
  is never pruned even if the directory is fixed (doc 09 §1.1 notes the
  `.chapters` omission; the wrong directory is new).

**Verified synthetic test:** isolated `XDG_CACHE_HOME/vidi/mpv-1-1.log` with
mtime 3 days old; ran the release binary under a pty for 3 s (the background
prune task runs at startup). File still exists afterward; only
`update_check` was written in `vidi/`.

**Failure scenario:** every crash/exiting anomaly leaves mpv logs, sockets and
chapters in `~/.cache/vidi`; over months this grows unbounded. Meanwhile a
long-running instance's files would never be cleaned by the intended 24 h
rule.

**Fix [P]:** call `prune_stale_mpv_files` on `config::youtube_cache_dir()`;
include `.chapters` (and any future temp patterns) in its match; maybe move
mpv temp files into a dedicated `youtube_cache_dir().join("mpv")` subdir and
prune that; add integration test invoking prune on a temp dir with log/sock/
chapters/fresh/foreign files and assert only stale ours removed. The
background loop body runs before `ticker.tick()`, so the corrected prune will
run immediately at startup and then every 30 minutes.

### E28 — mpv argument/config precedence gaps [V, overlap]

**Touchpoints:** `player.rs:861-928`; overlap docs 05 §5.6, 09 §1.2.

- `--ytdl=yes` missing on fallback paths (E06): user `ytdl=no` kills them.
- `--save-position-on-quit=no` only direct; fallback can write mpv watch-later
  and conflict with Vidi `--start`.
- `--keep-open` still user-controlled for sequence; docs 09 §1.2 covers
  stop/EOF behavior; not repeated.
- `mpv_queue_args` has no per-URL title/log/IPC args; non-animated queue uses
  mpv's own playlist and no log file (errors produce no log summary), and
  `--save-position-on-quit=no`/SponsorBlock args only bonus. Existing docs 09
  covers queue gaps; integration note: mpv URL list has no `--` terminator
  (E13), and queue URLs are all passed in one process so one bad URL/option-
  like URL affects the whole queue.

### E29 — mpv IPC: state parsing, timing, socket lifecycle [V/P]

**Touchpoints:** `progress.rs:82-262`, `player.rs:151-164,585-624`.

- `apply_ipc_reply` requires `"data"` and matches `request_id`. mpv returns
  `{"error":"property unavailable"}` (no `data`) for unavailable properties
  like `time-pos` before playback; code ignores it (fine), but `data: null`
  sets `position=None`/`duration=None` and could clear UI state on transient
  errors; `as_f64` rejects integer/string? mpv returns JSON numbers, so fine.
  Add explicit `error == "success"` check and preserve previous value on
  error/null rather than clobbering (especially `duration`/`pause`).
- Poll loop sends 4 requests, waits up to 400 ms for lines, then sleeps
  400 ms; effective ~0.8 s update cadence. `pending` VecDeque is unused dead
  state. User commands (`seek`, `quit`) are sent through `cmd_rx` in inner
  loop or next outer write; ordering relative to poll responses is not
  correlated beyond `request_id` (commands have no request_id) — fine, but
  tests should verify command delivered before quit timeout and after
  reconnect? No reconnect exists after connection ends (`break 'outer` sets
  finished); if mpv IPC socket is temporarily unavailable at startup >15 s,
  progress never connects even if mpv starts later.
- On connect failure `finished=true` after 15 s; `track` polls every 2 s and
  writes position when Some; after normal mpv exit, socket is removed by both
  IPC session(s) (double client docs 09); `socket_path` collision length/
  resolution issues (E11). On Windows `spawn_ipc_session` is a no-op finished
  state while `mpv_ipc_args` still passes Unix-style path to mpv; either
  implement named pipes or don't add IPC args on non-Unix.
- `existing --input-ipc-server` detection only matches exact prefix
  `--input-ipc-server=` and basename `mpv`/`mpv.exe`; if user/wrapper path is
  not named mpv, `ensure_mpv_ipc_arg` returns None and animation shows no
  controls/no IPC; direct `attempt_watch_direct` adds socket itself only when
  `watch_progress` is true, so `PLAYBACK_ANIMATION` with `WATCH_PROGRESS:
  false` has no controls even if player is mpv. Document/test this matrix.

**Fix [P]:** single IPC session shared by progress and animation (doc 09),
typed state updates preserving values on errors, event-driven subscription
(e.g. `observe_property` for time-pos/pause/eof-reached instead of polling),
shorter/cancel-safe loop; short/validated socket path with collision-proof
random suffix; detect actual player binary (not only name) or always add IPC
when player supports it; Linux/Unix first, explicit Windows handling.

### E30 — Startup log watcher false negatives / format dependence [V, overlap]

**Touchpoints:** `player.rs:634-735,972-1006`, `events/actions.rs:47-50`.

- Watcher only treats `][e][stream] Failed to open ...` / EDL as failures,
  and only if URL contains `googlevideo.com` or `127.0.0.1:`/`localhost:`;
  format/decoder/403/partial errors may only appear via ffmpeg lines or
  generic exit (doc 09 §1.6 covers). New: watcher uses **tail-read log file**,
  no awareness of log write failure/permissions; combined with E26 causes
  double launch.
- `Healthy` on `AO: ` or `audio=ready` can fire before external audio selected
  (doc 09 §1.6); post-exit E26 check then catches but only after full playback.
- Line parsing uses `String::from_utf8_lossy`; invalid UTF-8 replaced; log
  line >16 KiB discarded; good against yt-dlp JSON, but a huge log line could
  hide a real error if mpv ever combines fields.
- No `LC_ALL`/locale control passed to mpv; if mpv/ffmpeg messages are
  localized or changed in a future version, all substring classifiers
  (`Failed to open`, `error`, `● Audio`, `AO: `) degrade. `[?]` whether mpv
  localizes gettext; still version-sensitive [V for format dependence].

**Fix [P]:** make startup health IPC/proxy-driven (E26), keep log scraper as
best-effort with case-insensitive structured patterns, surface raw last error
tail as fallback, add a short timeout/abort for watcher when child exits, and
test with representative mpv versions/logs.

---

## 8. streamlink, Twitch/Kick specifics

### E31 — streamlink invocation/quality/player edges [V]

**Touchpoints:** `player.rs:1032-1040`, `events/actions.rs:224-309`.

- `streamlink_args` builds `["streamlink", "--player", player, url, quality]`
  with no `--` terminator (E13) and no `--player-args`. A config player
  `"mpv --fs"` is passed as one executable name and fails; `check_dependencies`
  checks only `mpv` (E03/E16). If the user configures a non-mpv player
  (e.g. `vlc`), `launch_player_status_watched` still calls
  `run_now_playing` in animated mode (no IPC; cursor hidden, panel drawn
  for a GUI player; `q` waits 2 s before SIGTERM), and `ensure_mpv_ipc_arg`
  returns None (no socket) — acceptable but should detect non-mpv player and
  choose non-animated behavior or document.
- Quality string is passed raw to streamlink. Twitch/Kick configs can contain
  comma? streamlink supports `fallback,1080p60` maybe; if starts `-` option
  injection (E13). For Twitch archive `twitch_quality_to_height("audio_only")`
  returns `best` (loses audio-only); `worst`/`best` similarly -> `best`;
  `audio_only` on Kick live stream passes fine but VOD breaks (E14).
- `streamlink` live has no IPC channel; `run_now_playing` on Quit sends
  nothing and still waits the 2 s TERM grace (`player.rs:542-549`) because
  `quit_at` is set even when `ipc` is None. The UI freezes on the animation for
  2 s before killing streamlink; direct process group kill should be immediate
  when there is no IPC or use streamlink's `--player-args`/IPC.
- `watch_live_stream` detached mode (`"Watch + Chat"`) calls
  `spawn_detached(...).ok()` and ignores spawn failure: if streamlink is
  missing, the chat opens with no error and no video. Same for Kick detached.
  For archive branch, `progress::track` spawned even if detached spawn fails,
  lingering 15 s.
- `watch_kick_vod` awaits `resolve_stream_url` inline in the key handler with
  no `while_buffering`/animation: UI is blocked/frozen for up to 90 s with no
  feedback/cancel. Spawn error from `launch_player` is ignored (`let _ =`), so
  missing mpv/streamlink gives no status message on non-YouTube paths.
- `item_shortcut('p')` for Twitch VOD (`events/list.rs:297-303`) bypasses
  progress/resume/IPC/log watcher entirely, unlike the action menu “Watch
  VOD”; inconsistent external integration.

**Fix [P]:** add `--` and argv-split player args (`--player <bin>
--player-args <args>` if supported), validate quality and normalize via
shared mapping, use shared buffering/cancel UI for Kick VOD resolution,
surface spawn errors, and use an immediate process-group kill when no IPC;
make Twitch/Kick watch paths consist of one builder/runner (progress/log/
watcher included). Add tests for args, quality mapping, detached failure
messages.

### E32 — Twitch/Kick downloads use yt-dlp with shared Template assumptions [V/P]

**Touchpoints:** `events/list.rs:304-326,347-369`,
`events/actions.rs:882-908,1011-1037`, `player.rs:1042-1085`.

- VOD downloads call `ytdlp_download_args(url, &download_dir, "")`; no
  `--ignore-config` (E05), no `--no-playlist` (could download playlist if URL
  ever contains list; doc 09 §1.3 overlap), stdin inherited/stderr lost (E08).
- Twitch/Kick VODs can be long/offset; output template channel field may be
  `NA` if extractor doesn't populate `channel`; direct layout uses
  `Unknown Channel` fallback; inconsistent directory names could duplicate
  libraries. Add explicit `--output` templates matching direct fallback
  semantics or read channel fallback (`%(channel,uploader|Unknown Channel)s`
  style; verify yt-dlp syntax) and test with local fixtures/fake yt-dlp args.
- No progress/size limit for multi-hour VODs; docs 08 covers general download
  manager; ensure Twitch/Kick share it.

---

## 9. Clipboard, browser, editor, date helpers

### E33 — Clipboard reports success without checking tool exit/fallback [V]

**Touchpoints:** `events/mod.rs:521-548`.

```rust
for (bin, args) in CANDIDATES {
    let child = Command::new(bin).args(*args).stdin(piped)...spawn();
    let Ok(mut child) = child else { continue };
    if let Some(mut stdin) = child.stdin.take() { stdin.write_all(text.as_bytes()).ok(); }
    child.wait().ok();
    return Ok(());
}
```

- Candidate order is fixed `wl-copy, xclip, xsel, pbcopy, clip.exe`. If
  `wl-copy` is installed but no Wayland compositor (`WAYLAND_DISPLAY` unset,
  X11/XWayland session), `spawn` succeeds and the process exits nonzero later;
  code ignores status and returns `Ok(())` without trying `xclip`/`xsel`.
  User sees “Copied: <url>” but clipboard is unchanged.
- `stdin.write_all` errors (broken pipe) ignored; `wait()` error/nonzero
  ignored; no timeout; `std::process::Command` + blocking `wait()` runs on the
  async event handler thread and can block TUI if a candidate hangs (some
  clipboard helpers wait for clipboard ownership or have slow startup). Use
  `tokio::process`, timeout, check status and continue on failure, prefer
  environment-aware selection (`WAYLAND_DISPLAY` vs `DISPLAY`); `pbcopy`/
  `clip.exe` platform gates.
- Ensure long URLs/Unicode written fully; close stdin before wait (current
  `if let Some(mut stdin)` drop at end of block closes before wait? It is
  dropped at block end before `child.wait()`, yes).

**Tests [P]:** fake PATH `wl-copy` exits 1 and `xclip` records input; assert
fallback succeeds; all fail returns Err; stdin write failure; hung candidate
times out.

### E34 — Browser opener inherits terminal I/O and ignores failures [V]

**Touchpoints:** `events/mod.rs:550-561`, duplicate `events/actions.rs:909-915`.

- `open_url_in_browser` spawns `xdg-open <url>` with **inherited stdout/stderr**
  and drops the child handle. `xdg-open`/browser launcher diagnostics
  (“xdg-open: no method available”, GTK warnings, browser console output) can
  print over the alternate-screen TUI and corrupt the display; failures are
  ignored and UI still reports “Opening: <url>”.
- `events/actions.rs` Twitch VOD “Open in Browser” duplicates
  `Command::new("xdg-open").arg(&url).spawn().ok()` without the helper; keep
  one implementation.
- On Windows `cmd = "start"` is a shell builtin, not an executable;
  `Command::new("start")` fails always; use `cmd /C start "" <url>` or
  `open` equivalent. Validate URL scheme/host before opening; consider
  `--`/quoting for URLs starting `-`.
- No wait/reap; child handle dropped (tokio reaper handles on Unix mostly but
  errors unavailable).

**Fix [P]:** redirect stdio to null (or log file), spawn via platform-specific
command with proper argv, optionally wait briefly/nonblocking reap, report
spawn/exit failure; deduplicate in `events/mod.rs`.

### E35 — `date` external dependency for chat timestamps [V]

**Touchpoints:** `events/mod.rs:487-508`.

`chrono_now()` calls external `date +%z` synchronously once (first chat
message) to derive UTC offset; if `date` is missing/restricted or outputs
unexpected/non-UTC format, silently falls back to offset 0 (UTC), and offset
is cached forever even if `TZ` changes during the session. This is a
surprising external-tool dependency for a timestamp; use a Rust date/time
library (or libc localtime_r/timezone parsing) to avoid spawning/blocking and
get correct local time. If keeping external date, set `LC_ALL=C`, stdin null,
timeout/kill, and handle `date -u +%z`? Add tests with `TZ` values if using
library.

---

## 10. Environment, locale, temporary files, working directory summary

### Environment/locale

- Child tools inherit the entire environment (`PATH`, `HOME`, `XDG_*`,
  `MPV_HOME`, `WAYLAND_DISPLAY`, `DISPLAY`, `TZ`, `LANG`/`LC_*`, `EDITOR`,
  `NO_COLOR`, `XDG_CACHE_HOME` etc). Consequences covered above: user yt-dlp
  config (E05), user mpv config/scripts (E06), clipboard display env (E33),
  `PATH`-missing `kill` (E10), `XDG_CACHE_HOME` unwritable/long (E11/E26/
  E27).
- No command forces `LC_ALL=C`/`LANG=C` for output that Vidi parses
  (mpv log, yt-dlp stderr, ffmpeg stderr, streamlink JSON). Whether mpv/
  ffmpeg localize is `[?]` on this install, but log/error classifiers are
  string-based and future/tool-version dependent; set `LC_ALL=C`/`LANG=C` on
  parsed invocations (or ensure tools support `--msg-level`/structured output)
  while leaving user-facing metadata/language unaffected. `yt-dlp --version`
  output is numeric and unaffected; `date +%z` numeric.
- `NO_COLOR` is respected by Vidi's own styling only; child color output is
  not forced off explicitly for inherited-stdio player/editor (mpv may color
  terminal output if configured; not a bug on current default). For captured
  output, strip ANSI before parsing/display.
- `TERM`/`COLORTERM`/graphics env are inherited by mpv/streamlink; expected.

### Temporary files & cleanup

- `~/.cache/vidi/mpv-<pid>-<as_nanos>.log` (`player.rs:930-936`) and
  `.chapters` sibling (`actions.rs:99`), `mpv-<pid>-<subsec_nanos>.sock`
  (`progress.rs:82-88`): normal path deletes log after read/chapters after
  playback; failures/crashes can leave all three. Prune is wrong dir (E27)
  and does not match `.chapters`; fix both. `create_dir_all` errors ignored in
  playback path (E26).
- Direct download final path used directly (E23); yt-dlp partial `.part`/
  `.ytdl` files in destination (doc 08 overlap; use `--paths temp:`/job temp
  dir and cleanup); concurrent same-title downloads collide (docs 08/09).
- `StreamProxy` binds ephemeral TCP port, no file; aborted on drop; in-flight
  handlers/chunks may outlive (doc 09 §1.4 overlap).
- IPC socket path length/collision (E11); on non-Unix `spawn_ipc_session` is
  no-op but args still add Unix-style path (E29).
- SponsorBlock chapters temp file contains remote descriptions; sanitize/
  escape (E18/doc 08); no persistent cache (doc 08 overlap).

### Working directory

- All tools inherit Vidi's launch CWD; relative `DOWNLOAD_DIRECTORY` and any
  relative user path resolve there (E17). `EDITOR` relative path/file path
  passed absolute config file paths (`config::youtube_*_file` uses dirs dir
  which may be relative only if `HOME` weird? `dirs` returns env path; usually
  absolute; if `XDG_CONFIG_HOME` relative, configs relative too — normalize
  config/cache dir paths). No `current_dir(...)` is set on any `Command`;
  consider setting a known dir (e.g. home) for tools or using absolute paths
  everywhere; tests can run Vidi from a temp CWD with relative config to prove.

---

## 11. Ranked action plan and touchpoints

| Priority | Item | Fix sketch | Effort | Touchpoints | Verification |
|---|---|---|---|---|---|
| P0 | Fix prune target dir + `.chapters` | Pass `youtube_cache_dir()`; extend match; unit test temp dir | XS | `main.rs:108-112`, `player.rs:938-970` | synthetic pty/cache test already shows current bug; new unit test |
| P0 | Kill/reap on yt-dlp timeout and process exit | Shared `run_ytdlp` with timeout + `kill_on_drop(true)` + explicit kill/wait (process group on Unix) | S | `youtube.rs:10-45`, `player.rs:889-915`, `twitch.rs:377-401`, `download.rs`, `main.rs` shutdown | fake sleeping shim; assert child gone/reaped; test cancel |
| P0 | Fix direct playback audio post-check false failure | Treat missing log as unknown; positive proxy/IPC audio signal; writable temp log; check log open | M | `actions.rs:122-130`, `player.rs:634-735`, `stream_proxy.rs` | analyzer table tests; headless mpv with unwritable log; local file |
| P0 | Make direct download atomic and non-destructive | Temp sibling + `kill_on_drop` + rename; never delete existing final on failure; reject passthrough | M | `download.rs:66-149` | local ffmpeg failing copy while existing final exists; concurrent test |
| P0 | Isolate yt-dlp config & fail on missing tool | Add `--ignore-config`; stdin null/status/stderr runner; `binary_exists` exec bit; capability check | M | yt-dlp builders, `main.rs:155-241` | temp hostile yt-dlp config; mode-0644 PATH; fake missing/tool probes |
| P1 | Fix `resolve_stream_url` multi-line output & quality | Parse 1/2 URLs; map video/audio; normalize Kick/Twitch quality; drop hidden `-g` or feature-detect | S-M | `player.rs:793-915`, `actions.rs:224-308` | fake yt-dlp stdout 2 URLs; quality table |
| P1 | Add `--`/argv validation for all external tools | Put `--` before positional URLs/filenames where supported; validate URL/quality; argv-parse EDITOR/PLAYER | S | arg builders `player.rs`, `youtube.rs`, `twitch.rs`, `download.rs`, config | unit tests with leading `-`, spaces, quotes, `%` |
| P1 | Harden config/editor/update tools | Inline-comment/quote parser; absolute download dir; safe shell escaping/no `sh -c`; check exit status and errors | S-M | `config.rs`, `update.rs`, `events/list.rs/menus.rs`, `player.rs:37-108` | config parser cases; failing fake update/editor |
| P1 | Fix Kick VOD UX/timeout and streamlink status checks | Timeout/concurrency cap + status/typed JSON; buffering/cancel for resolve; immediate kill when no IPC; propagate spawn errors | M | `twitch.rs:232-286`, `actions.rs:285-308,224-283`, `player.rs:542-550` | fake hung/nonzero streamlink; local VOD fake yt-dlp; spawn missing test |
| P1 | Clipboard/browser/date cleanup | Tokio clipboard with status/fallback/env order; xdg-open stdio null/dedupe/platform; remove `date` process | S | `events/mod.rs:487-561`, `actions.rs:909-915` | fake PATH tests |
| P2 | Structured mpv/IPC health and args overrides | IPC `track-list`/`observe_property`, preserve state on errors, `--ytdl=yes`, `--save-position-on-quit=no` consistent, socket path length/random | M | `progress.rs`, `player.rs:861-928,461-626` | fake Unix socket tests; mpv local config fixtures |
| P2 | yt-dlp parser robustness/tests | Filter null entries; schema fallbacks; JSON extraction; stderr ring buffer; cap/cleanup output names | M | `youtube.rs:47-190`, `youtube.rs:35`, `player.rs:103-105`, `download.rs` | fixtures + fake yt-dlp output |
| P2 | Locale/env/control-char hardening | `LC_ALL=C` for parsed tools; sanitize/escape titles; reject NUL; `%`/reserved/length path handling | S | all arg builders, config, sponsorblock | fixture/unit tests |

---

## 12. Synthetic verification log (this pass)

Artifacts are in `/tmp/opencode/tools/` only; no user config/cache paths were
touched. Isolated runs used temp `HOME`, `XDG_CONFIG_HOME`,
`XDG_CACHE_HOME`, and PATH shims.

1. **Wrong prune directory** — created
   `/tmp/opencode/tools/fakecache2/vidi/mpv-1-1.log` with mtime 3 days old;
   ran release `target/release/vidi` under `script` pty for 3 s with isolated
   `HOME/XDG_*`; stale log file remained (while `update_check` was created).
   Matches `main.rs:108-112` scanning `preview_images`.
2. **Non-executable tool treated as present** — mode-0644 `yt-dlp` file in
   an isolated PATH directory containing only `mpv`/`streamlink` symlinks:
   Vidi printed no missing-tool warning and proceeded to terminal setup;
   removing `yt-dlp` from that PATH produced the missing `yt-dlp` warning.
3. **Hung `yt-dlp --version`** — fake script wrote PID then slept 30;
   `timeout 3 vidi` exited 124 with no dependency/TUI output. Killing Vidi
   alone (`kill -TERM`) left the yt-dlp child alive with PPID 1; cleaned up
   afterward.
4. **Prerelease version ignored** — fake `yt-dlp` printing `2026.07.04rc1`
   produced no “older than 2026.08.19” warning; Vidi proceeded to terminal
   init.
5. **mpv log-file failure** — local `test.mp4`/`test.m4a` generated with
   ffmpeg; `mpv --no-config --vo=null --ao=null --frames=2 --audio-file=test.m4a
   --ytdl=no --save-position-on-quit=no --msg-level=ffmpeg=error
   --log-file=/nonexistent-dir-vidi/x.log test.mp4` exited 0, logged
   `Failed to open log file '…'`, and wrote no log. A writable log contained
   `][cplayer] ● Audio` and `AO: [null]` lines.
6. **mpv script-opts comma/equal behavior** — IPC `get_property
   options/script-opts` with `--script-opts-append='mpris-title=Title,osc=no,foo=bar'`
   returned the full string as `mpris-title`; no comma-splitting bug found on
   mpv v0.42.0 (do not report this as a defect).
7. **yt-dlp `-g` multi-URL** — local instantiations of yt-dlp 2026.12.12
   `YoutubeDL._forceprint` with synthetic `requested_formats` returned
   `'https://example/video-only\nhttps://example/audio-only'`; source lines
   `YoutubeDL.py:3230-3234,3283` confirm `urls` is newline-joined for
   `-g`/`--get-url`.
8. **yt-dlp user config not isolated** — temp `XDG_CONFIG_HOME/yt-dlp/config`
   with `--skip-download`; `yt_dlp.options.parseOpts()` returned
   `skip_download=True` for Vidi-style args (`url --output ...`) without
   `--ignore-config`; `get_user_config_dirs('yt-dlp')` resolves the user
   config dir.
9. **Failed ffmpeg copy truncates existing final** — existing
   `existing.webm` 16 bytes replaced with 264-byte incomplete output by
   `ffmpeg -y -i test.mp4 -c copy existing.webm` exit 234; Vidi's error path
   then removes final path.
10. **Shell quoting of update prefix** — generated
    `curl ... | PREFIX='/tmp/.../it's dir' sh` demonstrates broken quoting
    for a single quote in executable directory; `launch_external` maps exit
    status to Ok (string build checked; no network curl run).

---

## 13. Test plan additions (no YouTube/network required)

Add pure tests where possible and a thin process-runner test suite:

1. **Arg builders** (`player.rs`, `youtube.rs`, `twitch.rs`, `download.rs`):
   - leading `-` URL/title/quality; spaces/quotes/newlines/Unicode/control;
     `--` placement; exact argv vectors for watch/direct/queue/download/streamlink;
   - Kick/Twitch quality mapping (`best`, `1080p60`, `720p`, `worst`,
     `audio_only`, whitespace, numeric) into valid format selectors and
     streamlink args;
   - output templates escape `%`, relative path normalized, long filename cap.
2. **Version/config parsers** (`main.rs`/`player.rs`/`config.rs`):
   - `parse_ytdlp_version` prereleases/dev/nightly/leading whitespace/non-UTF8;
   - `parse_kv` inline comments/quotes/`#` in quotes/`=` values; tilde
     expansion boundaries; path normalization;
   - `binary_exists` executable bit, split PATH, empty entry, symlink,
     directory, quoted player args.
3. **Process runner** (new shared helper tests with fake PATH shims):
   - timeout kills/reaps child and grandchildren, returns typed error;
   - stdout/stderr large output drained concurrently; bounded tail; status
     code/signal preserved; stdin null causes immediate EOF; hostile user
     yt-dlp config ignored;
   - cancellation/drop kills; app shutdown cleanup registry.
4. **yt-dlp/JOutput parsers**:
   - `resolve_stream_url` 1-line/2-line/blank/warning/CRLF/error stdout;
   - `parse_playlist_json` null/playlist/partial/url-only/id-only entries;
   - JSON extraction with leading/trailing noise (if tolerated) and schema
     fallbacks (`duration` numeric, `uploader`/`channel`, `webpage_url`);
   - stderr selector picks `ERROR:` over trailing hint, strips ANSI/CR and
     redacts signed URLs.
5. **mpv/IPC/log**:
   - `apply_ipc_reply` success/error/missing data/null/non-finite/multiple
     replies; preserve prior values on error;
   - startup audio-health analyzer with missing/unreadable log, readable log
     with/without `● Audio`, early quit, exit statuses; assert unreadable log
     doesn't force retry;
   - temp prune test with cache root log/sock/chapters/fresh/foreign and call
     the actual `prune_stale_mpv_files(youtube_cache_dir())` wiring;
   - local mpv fixture (ffmpeg-generated) under `--no-config`/temp `MPV_HOME`
     with `ytdl=no`, bad log path (not in normal CI if mpv absent: mark
     optional).
6. **ffmpeg/download**:
   - failing map/codec leaves existing final untouched and temp removed;
     atomic rename; missing ffmpeg friendly error; passthrough rejection;
     `-nostdin`/stdin EOF; cancellation kills child and cleans temp;
     output extension/codec matrix.
7. **streamlink/Twitch/Kick**:
   - fake `streamlink --json` success/offline/nonzero/malformed/timeout, max
     concurrency integration; hung process killed; spawn-missing error surfaces;
     detached failure status message; no-IPC quit immediate kill (mock child).
8. **Clipboard/browser/editor/update/date**:
   - fake candidates with exit codes; fallback order under Wayland/X11 env;
     stdin write error; browser stdio redirection/spawn failure; editor
     multiword/quote parsing/nonzero status; update command path with quote;
     remove/replace `date` behavior with TZ tests.
9. **Environment/CWD**:
   - run args builders/process runner from a temp CWD with relative
     `DOWNLOAD_DIRECTORY` and assert paths are absolute/stable; `LC_ALL`
     set for parsed commands; sanitize control/NUL titles.

---

## 14. Open questions / live-only checks [?]

- Does Kick VOD resolution actually return split video+audio URLs from
  `yt-dlp -g` in practice? The multi-line handling is unambiguously wrong for
  split formats; one controlled `yt-dlp -g` on a single Kick VOD would confirm
  frequency. Do not loop.
- mpv/ffmpeg/streamlink localization: whether any installed build localizes
  the parsed log/error strings under `LANG`/`LC_ALL`; setting `LC_ALL=C` for
  parsed tools is safe regardless.
- Future yt-dlp removal/change of hidden `-g/--get-url`; check release notes
  before relying on it. A version-gated fallback to mpv ytdl hook or JSON
  format selection is safer.
- streamlink CLI support for `--player-args` in the installed version and
  whether `--player` can be a wrapper command; verify before shipping
  multiword player support.
- Whether user-config isolation (`--ignore-config`) should be unconditional or
  paired with an explicit Vidi cookie/auth setting (docs 02/09 §5.2).
- Exact Windows behavior of `open_url_in_browser`/IPC (currently no Unix IPC
  session; named-pipe path untested on this Linux box).

---

## 15. Overlap map with docs 05 / 08 / 09 (already-known items)

To avoid duplicating prior proposals, these were referenced rather than
re-proposed in detail:

| Prior doc | Item | This doc adds |
|---|---|---|
| 08 §1.1/§5.5 | `ffmpeg` unchecked/missing; download stderr null; no progress/cancel/atomic temp | Local proof that `-y` failure truncates existing final; `binary_exists`/capability angle; temp/rename test sequence |
| 08 §1.2 | Download All uses one yt-dlp process, no `--no-playlist`/`--ignore-errors`/limit | `--ignore-config`/stdin-inherited runner issue; template `%`/path normalization |
| 08 §3.3 | SponsorBlock chapter metadata escaping | Cross-reference to argv/tool input sanitization; no re-derivation |
| 08 §5.2 | Kill-on-cancel/partial cleanup | Concrete `-y` destruction/repro, plus process signal/exit tracking |
| 09 §1.1 | `watch_video` swallows attempt errors; `direct_error`; resume; Recent on failure | Adds log-unavailable false failure and config/log-path angle |
| 09 §1.2 | Play All/Queue legacy mpv path; keep-open; `PLAYER` ignored | Adds missing `--ytdl=yes` for fallback, queue URL/arg escaping |
| 09 §1.3 | Passthrough download; non-YouTube ID; ffmpeg dep; collisions | Adds relative/`%` path, atomic overwrite proof, stream/container validation |
| 09 §1.4 | Proxy cleanup/task lifetime/security | Adds socket path length/collision and tool-side lifecycle reference |
| 09 §1.5 | Buffering cancel; RAII terminal; double IPC; non-animated PID kill | Adds SIGTERM/SIGINT handler/orphan children, external `kill` dependency/PID race, streamlink 2 s quit delay |
| 09 §1.6 | Watcher pattern gaps; error summary hides causes; localized/version strings | Adds missing/unreadable log false failure proof; `LC_ALL=C`; IPC/proxy positive health alternative |
| 09 §1.7/§5.4 | `binary_exists` executable bit; README/doc drift; yt-dlp version warning | Adds hanging version check test, prerelease parse none, yt-dlp config isolation test, dependency/player quoting mismatch |
| 05 §5.6 | User mpv config (`keep-open`, save-position, scripts, ytdl_hook) | Adds `ytdl=no` breaks fallback; `--save-position-on-quit=no` inconsistency; `LC_ALL` |

Everything else in this document (startup version hang, yt-dlp timeout orphan,
multi-URL `-g`, prune wrong directory, Kick quality selector, yt-dlp config
isolation, stdin inherited in `run_background`, clipboard/browser/editor/date,
relative/`%` download paths, null playlist entries, streamlink status timeout,
external `kill`, update shell quoting) is new relative to docs 01–09 to the
best of this audit's cross-check.
