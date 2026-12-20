# 11 — State persistence, history, resume, recent/watched semantics, and failure consistency

Research date: 2026-12-20 UTC.  
Working tree: `/home/fel/Git/media/ytt` at `e937a4b` (v0.6.11) plus the existing
uncommitted direct-playback/download/SponsorBlock changes.  
Scope: research + documentation only. No source files, git state, or commits were
changed. No live YouTube requests were made. The user's real history/config was
not modified or read beyond directory metadata.

Legend:

- **[V]** — verified by reading the current working tree and/or by a local
  synthetic experiment under `/tmp/opencode/state/` (no network, no real user
  state).
- **[P]** — proposal / recommended design; not implemented.
- **[?]** — unverified behavior depending on mpv version/config, OS, filesystem,
  or future schema.

Related earlier audits: `03-feature-parity.md` §1.6/§3 (queue/progress overview),
`05-proxy-and-mpv.md` §5.3/§5.6 (IPC/progress and mpv `keep-open`/watch-later),
`09-remaining-parity-edge-cases.md` §1.1–§1.2/§4.1/§4.2 (queue stop/EOF,
failed-recent marking, live progress, multi-instance races, live progress,
`--keep-open`, PLAYER/queue). This document goes deeper on persistence format,
atomicity, corruption, concurrency, schema migration, mpv/yt-dlp resume
consistency, XDG/permissions/encoding, and concrete recovery tests.

---

## 0. Executive summary

Highest-value state bugs found in this pass:

1. **Every persistent store is a lockless truncate-in-place JSON write.** A
   crash, power loss, or concurrent instance can leave empty/partial JSON; the
   loader turns *any* parse failure (including one malformed entry or one
   missing required field) into `Default`, and the next ordinary update
   overwrites the file with only the new item. **All** prior progress/recent/
   saved data is silently lost. **[V]** (source + synthetic harness)
2. **Multi-instance lost updates are catastrophic for progress.** Two Vidi
   processes each do load-modify-write of the entire progress map every 2 s
   with no lock/merge. A synthetic 25-writer × 20-round test lost **299 of 500**
   updates (typically 8–23 of 25 surviving per round). **[V]** (harness)
3. **Recent and watched are conflated and wrong on failure.** `watch_video`
   unconditionally calls `add_to_recent` and inserts into `watched_ids` even
   when playback never succeeded or the user stopped at 0 s
   (`actions.rs:208-221`). At startup `watched_ids` is seeded from
   `recent.json` (`main.rs:99-102`), so every recent item is displayed as
   “watched ✓”, including failed attempts. Non-animated Queue marks *all*
   items recent/watched even if mpv failed to launch (`list.rs:825-851`). **[V]**
4. **Progress semantics have stale/near-EOF/live/zero-duration holes.** A
   progress entry is never finished when `duration` is `0`/unknown (live,
   failed metadata, IPC races); `resume_position` returns `Some(599.0)` for
   `duration=0.0` **[V harness]**. A single `NaN` written by `serde_json` becomes
   `null` and makes the *entire* progress file unparsable on next load **[V
   harness]**. The retry/fallback loops only replace `resume` on
   `Some(pos)`, so a retry after the entry disappeared/entered <30 s keeps
   using the stale old `resume` value (`actions.rs:172-174`, `201-203`). **[V]**
5. **mpv and Vidi keep two competing resume stores on the yt-dlp path.**
   `mpv_direct_watch_args` disables `--save-position-on-quit`, but
   `mpv_watch_args`, `mpv_queue_args`, and streamlink args do not
   (`player.rs:861-928`). Synthetic mpv test confirmed mpv writes watch-later
   entries and auto-resumes when no `--start` is passed; `--start` overrides
   watch-later. Thus disabling `WATCH_PROGRESS` does not disable mpv’s own
   resume, and after Vidi removes a >=90% progress entry mpv can still resume
   near EOF from its watch-later file. **[V]** (source + synthetic mpv test)
6. **Stale mpv logs/sockets are never pruned because the cleanup task scans the
   wrong directory.** `main.rs:108-111` calls `prune_stale_mpv_files` with
   `youtube_preview_cache_dir()`, while `player::log_path()`/
   `progress::socket_path()` place `mpv-*` files in `youtube_cache_dir()`
   (`player.rs:935`, `progress.rs:87`). The user cache already contains a
   39 MB stale `mpv-*.log` and an old `mpv-*.sock` **[V]**. Chapter files
   (`log.with_extension("chapters")`) are also never matched. **[V]**
7. **State files are private data at default umask permissions, written
   through symlinks, and use lossy `Path::display()` for mpv IPC/log paths.**
   Synthetic test: under umask 022 `watch_progress.json` is `0644`;
   `std::fs::write` follows an existing symlink and writes its target. **[V]**
   Non-UTF-8 cache paths or a cache path > ~108 bytes silently break mpv IPC
   sockets/logs because the path is stringified with `display()`. **[V code;
   ? exact socket-length failure depends on OS]**
8. **Config load failures are swallowed as “all defaults”, and config writes
   are non-atomic.** Any unreadable/invalid-UTF-8 `vidi.conf` causes
   `load_config().unwrap_or_default()` (`main.rs:74`) to discard *all* config
   (including keys/platforms from other files) with no message. **[V]**
9. **Direct downloads can overwrite or leave partial files.** ffmpeg writes
   directly to the final `<channel>/<title>.<ext>` with `-y`; two videos with
   the same title overwrite, and cancellation/SIGKILL leaves a partial file
   that is indistinguishable from complete. **[V]** (`download.rs:66-149`)

The fix shape is a small shared state layer, not piecemeal patches:
versioned schemas + per-entry tolerant parsing + atomic temp/fsync/rename +
advisory locking/merge + 0600 permissions + explicit playback outcome/event
model separating “recent”, “watched/completed”, and “resume checkpoint”, plus
disabling mpv watch-later on every Vidi launch. Section 7 has the concrete
design, touchpoints, and test list.

---

## 1. Persistence inventory (current tree)

All paths are under `dirs::config_dir()` / `dirs::cache_dir()` (Linux:
`$XDG_CONFIG_HOME/vidi` or `~/.config/vidi`; `$XDG_CACHE_HOME/vidi` or
`~/.cache/vidi`) with fallbacks to `.` when neither XDG nor home can be found
(`config.rs:224-285`). **[V]**

| File | Location | Writer(s) | Format | Atomic? | Parse-failure behavior | Sensitive? |
|---|---|---|---|---|---|---|
| `watch_progress.json` | cache | `progress.rs:27-35` | JSON map `video_key -> {position,duration,updated_at}` | No (`fs::write`) | `load_progress` -> empty map, next write erases old data | Watch history/position |
| `recent.json` | config | `youtube.rs:690-718` | JSON `{"entries":[Video...]}` pretty | No | `load_recent` -> empty, next add erases old data | Titles/URLs/channels |
| `saved_videos.json` | config | `youtube.rs:729-752` | JSON `{"entries":[Video...]}` pretty | No | empty; next save erases | Favorites |
| `custom_playlists.json` | config | `youtube.rs:763-800` | JSON array | No | empty; next save erases | Playlist list |
| `search_history.txt` | cache | `youtube.rs:815-827`, `list.rs:804` | newline text, append | Append is O_APPEND; clear truncates | non-UTF-8 read -> empty list | Search queries |
| `subscriptions` | config | `youtube.rs:829-878`, `subs_import.rs:142-147` | newline text | Append/rewrite | non-UTF-8 read -> empty | Subscriptions |
| `feed_cache.json` | cache | `youtube.rs:625-640` | JSON `{cached_at,videos}` | No | ignored (cache, acceptable) | Feed snapshot |
| `subs_live_cache.json` | cache | `youtube.rs:582-595` | JSON `{cached_at,subs_fingerprint,videos}` | No | ignored (cache) | Live snapshot |
| `browse_ids.json` | cache | `innertube.rs:1443-1462` | JSON map | No | empty cache | Channel IDs |
| `channel_names.json` / `channel_avatars.json` | cache | `youtube.rs:966-1050` | JSON map | No | empty cache | Channel metadata |
| `update_check` | cache | `update.rs:71-90` | Unix seconds text | No | parse -> 0 (check now) | None |
| `vidi.conf`, `twitch.conf`, `kick.conf`, `peertube.conf` | config | user editor, `config.rs:498-524`, default writers | line key/value | No | `load_config().unwrap_or_default()` wipes all settings | Download path/editor/client config |
| `twitch_subs`, `kick_subs`, `peertube_subs` | config | `twitch.rs:533-570`, `kick.rs:328-366`, `peertube.rs:397-436` | newline text | rewrite in place | empty | Follows |
| `mpv-<pid>-<nanos>.log` / `.sock` / `.chapters` | cache root | `player.rs:930-936`, `progress.rs:82-88`, `actions.rs:99-101` | log / Unix socket / metadata | n/a | stale cleanup bug (§6) | Logs may contain titles/flags/signed URLs [?] |
| mpv `watch_later/*` | `~/.config/mpv` via mpv | mpv | hash files | mpv | n/a | Resume data written outside Vidi |
| Downloads `<...>/<channel>/<title>.<ext>` | configurable | `download.rs:80-145`, yt-dlp | media | No (writes final path directly) | partial files remain on kill | User media |

Notes:

- `Video` deserialization has almost no `#[serde(default)]` fields; only
  `is_short` has a default (`models.rs:4-20`). Removing/renaming any field or
  adding a new required field in a future version makes old/new files fail
  *whole-file* parse. Synthetic test: a `recent.json` entry with only
  `id,title,url` fails with `missing field 'channel'`, and `{"videos":[]}`
  fails with `missing field 'entries'`. **[V harness]**
- `RecentVideos`, `SavedVideos`, `CustomPlaylist`, `ProgressEntry` have no
  schema/version field. `serde_json` silently ignores unknown fields, so
  downgrade is tolerant, but upgrades with new required fields are not.
- `NTFS`/FAT/exFAT rename-over-open semantics, Windows rename-over-existing,
  and network filesystems are out of scope here **[?]**; the atomic-write
  helper should document/target Unix first (Vidi is primarily Linux TUI) and
  fall back carefully.

---

## 2. Systemic persistence defects (applies to most files)

### 2.1 Truncate-in-place writes (`std::fs::write`) **[V]**

`progress.rs:33`, `youtube.rs:709/735/769/978/1049`,
`innertube.rs:1460`, `config.rs:522/633/654/675`, `update.rs:89`, plus
follow/unfollow rewrites all call `std::fs::write(path, ...)`. On Unix that
opens the destination with `O_TRUNC` and writes in place:

- A crash/power loss/kill between truncate and completion leaves a 0-byte or
  partial file. With Vidi's loader, partial JSON is treated as “no data” and
  the next update destroys what remained.
- Concurrent readers (another Vidi instance) can observe empty/partial JSON
  during the write window. (In a quick 120-write synthetic race no reader hit
  the window because the map was ~30 KB, but the window is structurally
  present; under slow disks/network filesystems or larger files it is real.
  **[V code; ? timing on slow FS]**)
- Disk-full/EPERM/EISDIR errors are discarded by `.ok()` in progress/cache
  writers and callers of recent/saved. Synthetic tests: updating a `0444`
  progress file or making `watch_progress.json` a directory returns normally
  (exit 0) and leaves the old state unchanged/nonexistent. **[V harness]**

### 2.2 Fail-closed parsing destroys recoverable data **[V]**

`load_progress` (`progress.rs:20-25`), `load_recent` (`youtube.rs:681-688`),
`load_saved` (`youtube.rs:720-727`), `load_custom_playlists`
(`youtube.rs:754-761`) all map any read/decode failure to an empty value with
no warning and no quarantine/backup. Synthetic results with the actual
`progress.rs` compiled into a harness (under `/tmp/opencode/state/`):

| Synthetic file | Operation | Result |
|---|---|---|
| `{not json` | `update_entry("other",100,600)` | file replaced with only `other`; corrupt data discarded **[V]** |
| empty file | `update_entry("other",...)` | file replaced with only `other` **[V]** |
| one valid entry + one entry with `"position":"oops"` | `update_entry("other",...)` | **all** old entries discarded; only `other` survives **[V]** |
| `position = NaN` | `update_entry(id, NaN, 600)` | serializes as `"position":null`; subsequent `resume_position` parses whole map as `{}` -> `None`; next update overwrites file **[V]** |
| valid JSON missing a required `Video` field | `serde_json::from_str::<RecentVideos>` | whole file error (`missing field 'channel'`) -> `RecentVideos::default()` at `load_recent` **[V]** |
| `watch_progress.json` is a directory / `0444` | `update_entry` | error swallowed, caller unaware **[V]** |

Because `save_progress` reads-modifies-writes the whole map, a single bad row
poisons all other videos. Because corruption is never surfaced, users see
“resume just stopped working”/“recent is empty” with no path to recovery.

### 2.3 Concurrency and multi-instance lost updates **[V]**

Every list/map update is `load -> mutate -> save whole file` with no lock,
no merge, and no event log:

- `progress::update_entry` (`progress.rs:44-68`) loads the map, inserts/removes
  one key, and rewrites the file. `track` calls it every 2 s for the active
  video.
- `youtube::add_to_recent`/`save_recent` (`youtube.rs:690-718`), `save_video` /
  `unsave_video` (`youtube.rs:739-752`), `save_playlist_as_custom`
  (`youtube.rs:773-800`), `save_peertube_instance`
  (`config.rs:498-524`), channel/browse caches (`youtube.rs:974-980`,
  `1037-1051`, `innertube.rs:1454-1462`) all follow the same pattern.
- Even a single Vidi process spawns a background `progress::track` task while
  a second Vidi process (or one opened from another terminal) does the same.
  There is no single-instance guard.
- Synthetic test: 25 concurrent `update_entry` processes adding distinct IDs,
  repeated 20 times: **299/500 updates lost**, per-round survivors ranged from
  2/25 to 17/25. Every process exited successfully. **[V harness, artifacts
  `/tmp/opencode/state/harness/`; reproduction in §9]**

Same-file update from newer callers even within one process can overlap:
background download/refresh tasks call caches while UI thread saves saved/
recent entries.

### 2.4 No validation of numeric domains or timestamps **[V]**

- `ProgressEntry` accepts any `f64`; `NaN`/`inf` serialized to `null` (then
  breaks deserialization, §2.2); negative positions are stored (`resume_position`
  then rejects only `< 30`, leaving a dead entry); `duration < 0` bypasses
  finished check; position > duration removes the entry (intended finish) but
  `update_entry` still writes `{}` to disk.
- `updated_at` is wall-clock Unix seconds (`progress.rs:37-42`) and `MAX_ENTRIES`
  eviction sorts by it (`progress.rs:58-65`). Clock rollback (NTP/manual)
  makes fresh entries look oldest; ties are arbitrary; `SystemTime` before
  epoch becomes `0`. A forward clock jump then rollback can also make feed/
  subs/update caches (`now.saturating_sub(cached_at)`) treat future stamps as
  age 0 = fresh indefinitely (`youtube.rs:578-581`, `622-624`,
  `update.rs:79-85`). **[V code; ? likelihood on normal desktop]**
- Config numbers: `NO_OF_RECENT: 0` accepted (recent saved as empty, while
  in-memory `watched_ids` still updates); huge values accepted; negative/
  garbage silently falls back to default; `NO_OF_SEARCH_RESULTS` is parsed as
  `usize` then cast `as u32` (`search.rs:57/134/160/235`,
  `list.rs:683/706/746/909`, `actions.rs:698/1061`, `menus.rs:527`) so
  out-of-range values wrap. `DOWNLOAD_DIRECTORY:` empty resolves to `PathBuf("")` and
  downloads relative to CWD. **[V]**
- Socket/log names rely on `pid + subsec_nanos` (`progress.rs:82-88`,
  `player.rs:930-936`). Collision probability is low with Linux nanosecond
  clock, but there is no counter/random retry and the socket path itself is not
  checked for Unix `sockaddr_un` length or non-UTF-8 (§6). **[V code;
  ? collision on coarse clock]**

### 2.5 Permissions, symlinks, privacy, and broken writes **[V]**

- Default umask 022 produces state files `0644` and dirs `0755` (synthetic
  `stat`: `644 regular file .../watch_progress.json`). `recent.json`,
  `saved_videos.json`, `search_history.txt`, download paths, and possibly
  `mpv-*.log` are readable by other local users. Logs can contain media URLs,
  titles, and response details. No explicit `OpenOptionsExt::mode(0o600)` /
  directory `0o700`.
- `std::fs::write` follows a symlink at the state path. Synthetic test:
  replacing `watch_progress.json` with a symlink to `outside.json` writes the
  update into `outside.json` and preserves the symlink. **[V harness]** This is
  both a data-location hazard (user symlinked dotfiles/cache) and a local
  symlink attack if the cache/config dir is writable by another user.
- A failed write is never reported in the UI for progress/recent/saved
  (`actions.rs:218-219` `.ok()`, `589-598` `.ok()`, `youtube.rs` callers `.ok()`).
  Actions still update in-memory `saved_ids`/`watched_ids` and show success, so
  the UI lies until restart. `list.rs:804` reports “Search history cleared”
  after `std::fs::write(path, "").ok()` even when the cache directory does not
  exist or the write failed.

### 2.6 Non-UTF-8 filesystem / path encoding **[V code; ? OS-specific]**

- `read_to_string` treats any invalid UTF-8 byte in a JSON/text state file or
  config as complete failure (`Default`), leading to overwrite (§2.2). A
  config value containing a non-UTF-8 editor/path cannot be represented.
- State file *names* are ASCII, but the cache/config directory path may be
  non-UTF-8. All mpv flags are `Vec<String>` built with `socket.display()` /
  `log.display()` (`progress.rs:91`, `actions.rs:34/84/99`, `player.rs:935`),
  which replaces invalid bytes with U+FFFD; mpv then cannot create/open the
  socket/log, so progress tracking fails silently. Use `OsString` arguments
  (`--input-ipc-server=` prefix + `OsStr` path) or fall back to an ASCII path
  under `$XDG_RUNTIME_DIR`/`/tmp/opencode`-style temp dir.
- Unix domain socket paths are limited to ~107–108 bytes on Linux. A long
  `$XDG_CACHE_HOME` or username can make `youtube_cache_dir()/mpv-<pid>-<nanos>.sock`
  exceed the limit; mpv bind fails and progress tracking is silently dead
  (connect retries 30×500 ms then exits). `socket_path` should prefer a short
  runtime dir (`$XDG_RUNTIME_DIR/vidi` with fallback `std::env::temp_dir()/vidi-<uid>`)
  and check length. **[V code; ? exact bind error on mpv]**

---

## 3. Progress and resume audit (`src/progress.rs`)

### 3.1 Current format and lifecycle **[V]**

`ProgressEntry { position: f64, duration: f64, updated_at: u64 }` stored as a
single JSON object keyed by raw `video_id` in
`$XDG_CACHE_HOME/vidi/watch_progress.json` (`progress.rs:5-25`).

Constants: `FINISHED_FRACTION = 0.90`, `MIN_RESUME_SECS = 30.0`,
`MAX_ENTRIES = 500` (`progress.rs:12-14`).

Flow:

1. `watch_video` computes `resume = resume_position(video.id)` once before
   attempts (`actions.rs:134-136`).
2. Direct and yt-dlp paths append `--start={start as u64}` if `Some`
   (`actions.rs:37-39`, `107-109`), add `--input-ipc-server=<socket>` when
   `watch_progress && !video.id.is_empty()`, and spawn
   `progress::track(socket, video.id)` (`actions.rs:40-43`, `110-113`).
   Twitch/Kick VODs use keys `twitchvod_<id>` / `kickvod_<id>`
   (`actions.rs:237`, `299`).
3. `launch_player_status_watched` calls `ensure_mpv_ipc_arg` (reuses the same
   socket), then spawns a **second** `progress::spawn_ipc_session` for the
   now-playing animation (`player.rs:585`, `617`). Two IPC clients poll the
   same mpv every ~400–800 ms; both remove the socket file on exit.
4. `track` calls `spawn_ipc_session` (a third session handle in effect: its
   own connection + `launch_player`'s) and every 2 s calls
   `update_entry(video_id, position, duration.unwrap_or(0.0))`
   (`progress.rs:246-262`). It breaks only when `finished` is set.
5. `update_entry` removes the entry if `duration > 0 && position/duration >= 0.90`,
   else inserts/updates and prunes oldest by `updated_at` above 500, then
   rewrites the whole JSON file. `resume_position` rejects `<30 s` and
   `>=90%`; returns `Some(entry.position)` otherwise.

### 3.2 Verified bugs and failure scenarios

#### A. Corrupt/empty/one-bad-row file wipes all progress **[V harness]**

Already demonstrated in §2.2. Concrete real-world path: power loss during the
2-second `fs::write` truncate; next playback's first 2 s poll loads default
`{}` and overwrites the file with one entry. All other videos lose resume.

#### B. Non-finite/NaN value poisons the whole map **[V harness]**

`serde_json` serializes `f64::NAN`/infinities as JSON `null` (experiment:
`{"vid...":{"position":null,"duration":600.0,"updated_at":...}}`), which then
fails strict `f64` deserialization for the entire map on next load. Even
without IPC producing NaN today, any future arithmetic (`duration - pos`,
division by zero, mpv returning weird property) or hand-edited/exported file
can create it. Validate `is_finite()`, clamp/drop invalid entries per-row.

#### C. Zero/unknown duration never finishes; stale resume forever **[V harness]**

`update_entry(id, 599.0, 0.0)` writes entry; `resume_position` returns
`Some(599.0)` because the finished check is skipped when `duration <= 0.0`.
`track` calls `update_entry(..., duration.unwrap_or(0.0))` (`progress.rs:256`),
so:

- live/passthrough streams (`stream.passthrough`, duration `None`/`0`) save
  an ever-growing position; next “Watch” passes `--start=<position>` to a
  live URL. Docs 09 §4.1 already notes this; here the persistence result is
  that entries never auto-finish and consume the 500-entry cap.
- If mpv fails to report `duration` before exit (fast failure, audio-only/
  unusual container, IPC null reply), the entry persists forever and can
  resume near EOF on retry.
- `apply_ipc_reply` (`progress.rs:109-122`) unconditionally assigns
  `state.position = data.as_f64()` / `duration = ...`; a JSON reply with
  `"data": null` (mpv unloaded/eof) clears the last good value to `None`.
  `track` skips writing while `position` is `None`, but the next partial
  reply with only `time-pos` writes `duration.unwrap_or(0.0) = 0.0`, reopening
  the stale-resume case. **[V code; ? whether mpv 0.42 sends null vs error for
  get_property at EOF/idle]**

#### D. Stale `resume` Option on retry/fallback **[V]**

Both loops only refresh `resume` when `resume_position` returns `Some`:

```rust
// actions.rs:171-175 (direct) and 200-204 (yt-dlp)
if app.config.youtube.watch_progress && !video.id.is_empty() {
    if let Some(pos) = crate::progress::resume_position(&video.id) {
        resume = Some(pos);
    }
}
```

If the initial resume was `Some(300)`, a direct attempt starts at 300, reaches
>=90% (entry removed) or <30 s after seek-back, then fails with a retryable
error: `resume_position` is now `None`, so `resume` stays `Some(300)` and the
retry/fallback restarts at 300 instead of 0/current. Fix: assign the Option
directly (`resume = resume_position(...)`) and/or read live IPC position before
the next attempt.

#### E. Threshold and near-EOF semantics **[V]**

- Exactly 90% removes progress. On a 2-hour video, anything from 1:48:00
  onward has no resume; if playback fails after that point, next watch starts
  from 0. For short videos (e.g. 4 minutes), 3:36 removes progress.
- `MIN_RESUME_SECS=30` means shorts/clips <30 s never resume, yet `track`
  still writes entries for them every 2 s until 90% (wasted writes and entry
  churn). A 30–33 s video at 29 s has no resume despite 97% remaining.
- There is no explicit “start over”/“mark finished”/“clear progress” UI; a
  rewatch that seeks to 5 s and quits overwrites a valid 50% checkpoint with
  5 s (then `resume_position` returns `None`, so next watch starts at 0 —
  effectively clearing progress unintentionally). Conversely, rewatching from
  0 without seeking overwrites the checkpoint on first 2 s poll (position 2 <
  old 300), losing prior position immediately. Whether users expect rewatch
  to overwrite or prompt is a product decision **[?]**; at minimum a
  progress update should not regress solely due to a fresh start from 0
  unless intended, or UI should offer “Resume / Start over”.
- `duration` itself can change (live-to-VOD, metadata correction, broken
  header); stored ratio is only evaluated at update/resume time.

#### F. Unnecessary writes and EOF behavior **[V]**

`track` writes every 2 s whenever `position` is `Some`, even while paused,
while `keep-open=yes` sits at EOF, and even if position is unchanged. At
>=90%, `update_entry` removes the entry and **still** calls `save_progress`
every 2 s (`progress.rs:46-67` unconditional `save_progress(&map)`), rewriting
the entire map at EOF forever until mpv exits. With `keep-open=yes` (docs 05
§5.6) this is a continuous disk churn loop and multiplies multi-instance race
opportunities. Pause state is available in `PlaybackState` but ignored.

#### G. Fast exit / IPC connect leak **[V]**

`track` spawns a second IPC session that retries `UnixStream::connect` 30×500
ms = 15 s; if mpv exits immediately (startup error, user presses q instantly),
the task lives 15 s and then removes the socket path, while `launch_player`'s
session also removes it. Not user-visible except process residue/timing; tests
should verify no orphan tasks and no stale socket after normal/error exit.

#### H. mpv watch-later competes with Vidi progress **[V synthetic mpv 0.42]**

- `mpv_direct_watch_args` includes `--save-position-on-quit=no`
  (`player.rs:883`), but `mpv_watch_args` (`player.rs:861-871`, used by yt-dlp
  fallback, Twitch/Kick VOD, non-animated Play All), `mpv_queue_args`
  (`player.rs:917-928`), and `streamlink_args` do **not**. User's
  `~/.config/mpv/mpv.conf` may also set `save-position-on-quit=yes`; only
  explicit `--save-position-on-quit=no` overrides it for direct.
- Synthetic test with a local 12 s MP4, `--watch-later-directory` temp, mpv
  without `--no-config` default: quitting at ~4 s wrote multiple watch-later
  files (`start=4.000000` plus redirect entries); a second run with no
  `--start` auto-resumed at ~4 s (`time-pos` reached 5 after 1 s); a run with
  `--start=2` ignored watch-later and started at 2. **[V]**
- Consequences:
  1. `WATCH_PROGRESS: false` disables Vidi JSON progress but **not** mpv
     watch-later on the yt-dlp/Play All/Queue paths — videos still resume
     unexpectedly.
  2. After `update_entry` removes a >=90% progress entry, Vidi passes no
     `--start` next time, so mpv can auto-resume near EOF from its own
     watch-later file.
  3. Twitch/Kick VOD and queue entries share the same URL keys across runs;
     stale watch-later positions leak between attempts/queues.
  4. Watch-later files accumulate in the user's real mpv config (including
     redirect entries) outside Vidi's state/privacy model; docs 05 §5.6 also
     noted accumulation for direct localhost URLs before
     `--save-position-on-quit=no` was added, and a rare port reuse collision.
- Fix: pass `--save-position-on-quit=no` (and ideally a dedicated
  `--watch-later-directory` temp? not needed if save disabled) on **every**
  Vidi-launched mpv command, including `mpv_watch_args`, `mpv_queue_args`,
  `mpv_direct_watch_args`, and external-player paths where applicable; also
  consider `--resume-playback=no`? (`--save-position-on-quit=no` prevents
  writing; existing watch-later entries could still be loaded for a URL —
  pass `--load-position=no`/`--watch-later-dir` or clear/ignore via
  `--save-position-on-quit=no`? Verify mpv load behavior `[?]`; test with a
  pre-existing hash entry and no `--start`). Explicitly delete/ignore Vidi
  URLs from watch_later or document migration.

#### I. Progress keys and platform/URL mismatch **[V code]**

- `progress` key is raw `video.id`. Direct resolution normalizes
  `video_id_from_arg(&video.id).or_else(|| video_id_from_arg(&video.url))`
  (`actions.rs:138-139`, `youtube.rs:200-248`). If a `Video` has `id` empty
  or a URL stored in `id`, progress is skipped (`!video.id.is_empty()` gate)
  or keyed differently between direct/resume; if `id` is a URL, `resume`
  uses the URL string while direct uses extracted 11-char ID.
- PeerTube/other platform videos can flow through `watch_video`/attempt_watch
  with raw IDs; potential ID collision with YouTube 11-char IDs or prefixed
  Twitch/Kick keys (`twitchvod_`, `kickvod_`). Use composite key
  `platform:kind:id` and normalize/non-empty ID at ingestion.
- Deep-link `Video` has `title=id`, `channel=""`, `url` YouTube watch URL
  (`main.rs:130-140`); watching it writes this low-quality snapshot into
  `recent.json` (title replaced with ID, missing thumbnail/channel/duration),
  so recent UI degrades even on success. **[V]**

#### J. Out-of-range/format edge cases **[V code]**

- `--start={start as u64}` floors fractional seconds and saturates negatives/
  NaN to 0 (Rust float-to-int cast saturates; harmless but lossy). Progress
  positions are rounded/truncated, so repeated resume loses <1 s; fine, but
  tests should lock behavior.
- `duration`/`position` values from IPC are not checked for `is_finite()`,
  `<0`, or `position > duration` before saving; `duration` very small (0.1 s)
  makes threshold remove immediately.
- On finished removal, `MAX_ENTRIES` prune is skipped (only runs in `else`
  branch); map can remain >500 if it was oversized externally. Minor.

### 3.3 Proposed progress/checkpoint design **[P]**

1. **Store schema v2** (versioned envelope, atomic, lock/merge):
   ```json
   {
     "version": 2,
     "entries": {
       "youtube:video:dQw4w9WgXcQ": {
         "position": 123.45,
         "duration": 600.0,
         "updated_at": 1797777463,
         "completed": false,
         "source": "direct"
       }
     }
   }
   ```
   Loader accepts v0/v1 (`map<string,Entry>`) and v2; per-entry salvage:
   skip invalid entries with warning, never wipe sibling entries on one bad
   field. Reject non-finite/negative positions; normalize `position` to
   `<= duration` when duration > 0; `duration <= 0` marks entry
   indeterminate and is not used for resume (or only for explicit
   live/DVR key if ever wanted).
2. **Atomic write helper** (shared module, e.g. `src/state_store.rs`):
   - create parent dirs with `0o700`;
   - serialize; create unique temp file in same directory with
     `OpenOptions::new().write(true).create_new(true)` and mode `0o600`
     (or `tempfile`-like pid+counter+nanos), write all, `sync_all()`, then
     `fs::rename(temp, path)` (on Windows rename-over-existing needs
     fallback `rename` after remove or replace API), then `sync_all` parent
     directory on Unix;
   - verify existing path symlink policy: either reject symlink
     (`symlink_metadata`) with visible error or explicitly replace atomically
     (rename replaces symlink itself rather than target; document choice).
   - optional backup/previous (`path.bak`) rotated before rename or keep
     `.corrupt-<unix>` on parse failure; never overwrite corrupt file with
     fresh default without preserving `.corrupt-*`.
   - return `Result`; callers must surface errors in status/error message
     instead of `.ok()` and should not update in-memory “saved/watched” state
     when persistence failed (or mark unsaved).
3. **Concurrency**: advisory file lock (`flock`/`fs2` or lockfile with PID +
   timeout) around read-modify-write for progress/recent/saved/custom
   playlists/peertube config; alternatively maintain per-key last-write-wins
   merge under lock. For progress, on save reload current disk map under
   lock, prune by `updated_at`, apply this process's dirty entries, write
   atomically. Because each progress write currently happens every 2 s, lock
   contention must be short; merge avoids clobbering other process's other
   videos. Also add a single-instance guard? Recommend allowing multiple Vidi
   instances but using locks/merge; stop background writers on exit.
4. **Write policy**: update in-memory state on each IPC poll (~400–800 ms),
   but persist only when position changed by ≥1 s or on pause/quit/finish/error
   / every 5 s, and **never** while paused at unchanged position; at >=90%
   persist removal once and stop repeated writes (mark finished state in
   session). Flush final position on `q`/exit before killing mpv? Note
   `run_now_playing` sends IPC quit then waits; capture last snapshot after
   mpv exits / on timeout and have `track` finalize before exit; currently
   track loop may miss the last 2 s poll.
5. **Finished/near-EOF policy**: make threshold configurable or use
   `duration - position <= 15s` OR `ratio >= 0.95` (or keep 90% plus explicit
   “mark unwatched/start over” action); treat `<30s` no-resume consistently and
   don't persist entries that can never resume; skip progress entirely for
   passthrough/live streams (use `stream.passthrough`/live metadata; docs 09
   §4.1). Add `Clear progress for this video` / “Start over” in video actions
   and a prompt/status when resuming (“Resuming at 5:12 — press X to start
   over”).
6. **IPC fixes**: share one IPC connection/session between animation and
   progress instead of spawning two; do not clear last known `position`/
   `duration` on `null` reply (only update on `Some`; distinguish explicit
   error); validate finite; `track` should watch a shutdown/quit channel rather
   than poll 15 s after mpv exits; put sockets in short runtime dir and use
   `OsString` args; unique counter/random suffix; remove socket only by owner.
7. **mpv args**: add `--save-position-on-quit=no` to every Vidi-launched mpv
   (and test loading existing watch-later hash is suppressed; consider
   `--save-position-on-quit=no --watch-later-directory=<temp-empty>` if
   needed). Ensure direct/yt-dlp fallback preserve the same `resume`
   correction (Option assign, not `if let Some`) and pass current position on
   retries.

---

## 4. Recent / watched / saved / search-history semantics

### 4.1 What actually happens today **[V]**

| Event | `recent.json` | `watched_ids` (session) | Progress | Notes |
|---|---|---|---|---|
| `watch_video` succeeds | added (`actions.rs:218`) | inserted (`:221`) | tracked if `video.id` non-empty | always |
| `watch_video` fails resolution/permanent error | **added** | **inserted** | maybe old entry remains; no new entry if mpv never launched | `played_successfully=false` but lines 218-221 unconditional |
| user presses `q` at 0 s / before startup | **added** | **inserted** | track may see position 0 and write entry | same |
| direct fails → yt-dlp succeeds | added after fallback returns | inserted | tracked on both attempts (could overwrite checkpoint) | resume Option bug §3.2D |
| deep link `vidi <url>` fails | **added** with `title=id`, empty channel/thumbnail | inserted | keyed ID | recent pollution |
| animated Play All | per item through `watch_video` | per item | per item | stopped/failed item still recorded; loop continues after failure; stop only breaks after current returns (docs 09 §1.2) |
| animated Queue `play` | per item through sequence | per item | per item | `app.queue.clear()` unconditionally after sequence, even if stopped at item 1 (`list.rs:820-824`) — loses tail (docs 09 §1.2) |
| non-animated Play All | **not updated** | **not updated** | none | launches mpv playlist and ignores result (`actions.rs:432-435`) |
| non-animated Queue `play` | **all** items added after mpv exits (`list.rs:844-848`) | **all** inserted (`:849-850`) | none | `launch_player` result ignored (`let _ =`), even immediate launch failure/exit error marks all recent/watched and clears queue (`:851`) |
| Save/UnSave | n/a | n/a | n/a | `youtube::save_video(...).ok()` / app sets success regardless (`actions.rs:589-598`) |
| startup | loads `recent` | **seeds all recent entries into `watched_ids`** (`main.rs:99-102`) | loads lazily | every recent/failed item shows ✓ watched; recent max truncation not reflected until restart |

UI uses `watched_ids.contains(&v.id)` to draw ✓ (`ui/list.rs:69-88`);
there is no separate watched store and no completion timestamp.

### 4.2 Concrete bugs

1. **Failed/cancelled playback pollutes recent and marks watched.** Both
   persistence and UI claim a video was watched when nothing played or user
   aborted. Because `watched_ids` is seeded from `recent.json`, a permanent
   failure (region block, bot check, no mpv) permanently marks the video
   “watched” across restarts until pushed out of the 80/30-entry list. **[V]**
2. **“Watched” is derived from “recent”, not completion.** Dropping old items
   from `recent` (`no_of_recent`) erases watched marks on next restart; during
   the same session `watched_ids` keeps them (inconsistent until restart).
   Recent list is MRU of clicked/attempted items, not history of completions;
   there is no watch history with timestamps/outcomes.
3. **Non-animated Queue marks all items recent/watched even if launch failed
   or user stopped early.** `let _ = launch_player(...)` discards both spawn
   error and non-zero exit; then loops all entries and clears queue. A user
   with missing yt-dlp/mpv loses queue and gets false history. **[V]**
4. **Animated Queue loses unplayed tail** on stop/failure (already docs 09;
   state consequence here) and clears even items never attempted. **[V]**
5. **Failure to write `recent.json`/`saved_videos.json` is silent and UI
   lies.** `.ok()` discards EACCES/ENOSPC/EISDIR; `saved_ids`/`watched_ids` and
   success toast still update. On restart, item is gone. **[V]**
6. **Corrupt/old-schema file wipes all recent/saved/custom playlists on next
   save.** See §2.2; no backup/quarantine; `Video` missing field breaks whole
   file. **[V]**
7. **Dedupe/order/limit edge cases:** `save_recent` dedupes by `v.id`, so
   multiple entries with empty `id` collapse to one and `retain(|v| v.id != ...)`
   removes all empty-id entries. Order is oldest→newest in file (menus
   reverses for display, `menus.rs:167-175`), fine, but `no_of_recent=0`
   drops everything while still marking `watched_ids`; changing the limit does
   not prune until next save. `update_recent: false` stops file writes but
   `watched_ids` still marks in memory; deep-link low-quality entries replace
   good metadata when same ID re-watched (retain removes old rich entry, push
   degraded one). **[V]**
8. **Saved/custom playlist issues:** no cap; `save_playlist_as_custom` always
   appends duplicates (no dedupe), and for non-playlist video constructs
   `...&list=` empty (`youtube.rs:783-793`; docs 09 §1.4 already notes). **[V]**
9. **Search history:** unbounded append with no dedupe/latest-move/cap
   (`youtube.rs:815-827`); stored in **cache** dir while recent/saved are in
   **config** dir, so cache cleaners/size tools can erase it unexpectedly;
   clear action does not create parent dir and swallows failure while showing
   success (`list.rs:802-805`); corrupt/non-UTF-8 read returns empty; editor
   action on nonexistent parent may fail silently (`let _ = launch_external`);
   queries containing CR/newline? terminal input single-line so low risk. **[V]**
10. **Multi-instance lost updates:** recent/saved/channel caches same
    load-modify-write race as progress; two windows saving different videos
    lose one. **[V code; same harness pattern]**

### 4.3 Proposed model separating recent, watched, and resume **[P]**

Use distinct, explicitly defined stores/events:

1. **Playback outcome object** from `run_now_playing`/`watch_video`:
   `PlaybackOutcome { Completed, UserStopped(position), Failed(reason),
   ResolverFailed, LaunchFailed }` plus last `position`, `duration`, item
   metadata. Have `watch_video` return it (not `()`), and decide persistence
   in one place. This also fixes docs 09’s `q`-during-retry/stop gap.
2. **Recent** = “items the user started watching” (maybe include failed for
   retry convenience? choose policy and document). Suggested:
   - add to recent only when playback actually launched and played
     (mpv started and reached any position / not immediate launch failure), or
     expose separate attempt status; do not mark watched on failure.
   - keep `recent.json` as lightweight MRU list of `Video` snapshots, but
     merge metadata with existing richer snapshot (don't overwrite title with
     deep-link id; fetch/enrich metadata when possible; at least keep old
     entry if new one is sparse).
3. **Watch history/completion** = append-only event log
   `watch_history.jsonl` (or `history.json`) with
   `{video_key, title, url, channel, started_at, ended_at, outcome,
   max_position, duration, completed}`. `watched` marker is derived from
   “any event with completed=true OR progress checkout removed by finish”;
   `recent` is derived from latest events; do not seed `watched_ids` from
   recent. Cap/compact history separately (e.g., 1000 events / 90 days).
   This gives real history/resume/recent consistency and crash resilience
   (JSONL append + `O_APPEND`; atomic compaction under lock; tolerate partial
   trailing line by ignoring last incomplete line).
4. **Saved** stays a set keyed by composite `platform:id`; write errors
   propagate to UI; don't mutate `saved_ids` on failed write (or mark dirty
   and retry/show unsaved).
5. **Queue** persisted (see §5).
6. **Search history**: config dir (or clearly documented cache), dedupe
   move-to-end, cap (e.g. 200), sanitize newline (strip/replace), atomic
   rewrite under lock or append+compaction; clear creates dir and checks
   error; editor path exists.
7. Migrate existing `recent.json`/progress on first v2 load: backup old files
   (`*.v1.bak`), import entries, do not destroy on parse failure.

---

## 5. Queue, config, downloads, and temporary files

### 5.1 Queue is volatile and cleared unsafely **[V]**

- `app.queue: Vec<Video>` is memory-only (`app.rs:315`), lost on quit/crash;
  no persistence file, no max length, dedupe by raw `id` (empty IDs all
  considered same; `list.rs:241-251`, `actions.rs:603-609`).
- Queue play clears all items regardless of stopped/failed (see §4.1) and
  non-animated path hides progress/resume (docs 09 §1.2). There is no restore
  on startup.
- **[P]** Persist `queue.json` (versioned, atomic, lock) containing ordered
  entries `{platform, id, url, title, channel, added_at}`; on play track
  current index and remove only completed/consumed items (or mark played);
  preserve tail on stop/failure; cap length; dedupe by composite key; load on
  startup with “Queue restored (N items)”/“Clear” action; sanitize malformed
  entries per-item rather than wiping all.

### 5.2 Config load/write semantics **[V]**

- `main.rs:70-74`: default config writers run with `.ok()` (errors silent),
  then `load_config().unwrap_or_default()`: if *any* of
  `load_youtube_config`/`load_twitch_config`/`load_kick_config` returns Err
  (permission denied, invalid UTF-8, I/O error, path is directory), the entire
  `Config` silently becomes defaults, including platforms list and keybindings
  read from `vidi.conf`. `load_peertube_config().unwrap_or_default()`
  (`config.rs:551`) similarly hides errors. `load_keybindings`/`load_platforms`
  (`config.rs:530-565`) also silently default on read failure.
- `write_default_youtube_config` creates a 40-line template with mode 0644;
  race between check and write for two first-run instances (same content
  mostly harmless, but partial write possible on crash).
- `parse_kv` (`config.rs:315-329`): first occurrence wins (later duplicate keys
  ignored); `PLAYER_EXTRA: x` does not match `PLAYER` (good), but `PLAYER : x`
  works; no inline comments; booleans only exact `"true"` after lowercase
  (`anything else` = false, typo silently disables feature); numbers parse
  failures ignored; no range checks (§2.4); empty `DOWNLOAD_DIRECTORY` yields
  relative path.
- `save_peertube_instance` (`config.rs:498-524`) reads existing, rewrites
  entire file non-atomically; concurrent updates/lost user comments? It keeps
  lines except `INSTANCE:` replaced, but if file had invalid UTF-8 read
  defaults to empty then overwrites with only header+INSTANCE. `search.rs:208`
  updates in-memory config even if save failed (prints error but continues).
- “Edit Config” (`menus.rs:195-200`): launches editor, then `if let Ok(cfg) =
  load_config()` replaces config; if user introduced a syntax/read error, old
  config silently remains with no message. Edits to `vidi.conf` outside
  Vidi also only reload here or at restart.
- `PLAYER` setting is still validated by dependency check but hardcoded mpv
  args ignore it (docs 09 §1.1 #6); state-wise, config says one player while
  playback state (progress/watch-later) is mpv-specific. Resolve by honoring
  configured player for mpv-compatible path or explicitly marking
  progress/resume mpv-only and warning.
- **[P]** Load each config file independently; on error surface a visible
  warning and keep going with defaults for that file (do not discard all).
  Parse booleans strictly with warning on invalid values; validate
  `NO_OF_RECENT`/`NO_OF_SEARCH_RESULTS` bounds (e.g., recent 0..=1000, search
  1..=200); reject empty/relative download dir or expand/validate; atomic
  save preserving comments/permissions (`0600`? config may not be secret but
  download paths/editor; at least atomic); `save_peertube_instance` preserves
  original content on read failure with error instead of overwriting; after
  Edit Config reload failure show “Config not reloaded: <error>”.

### 5.3 Downloads: partial files, collisions, cancellation **[V]**

- Direct `download` (`download.rs:66-149`):
  - output path `<dir>/videos/individual/<channel>/<title>.<ext>` or
    `<dir>/audio/individual/<channel>/<title>.mp3`; title/channel sanitized
    only for filesystem-illegal chars, **not video ID**; two different videos
    with same channel+title overwrite each other (`ffmpeg -y`,
    `download.rs:91/126`), and yt-dlp fallback uses same template
    (`player.rs:1042-1085`) creating cross-path collisions.
  - ffmpeg writes directly to final path; cleanup on non-zero exit removes
    path (`:108`, `:142`), but if Vidi is killed/quit (task cancelled) or
    ffmpeg killed/child outlives runtime, a partial file remains at final
    path indistinguishable from complete. `tokio::process::Command` default
    `kill_on_drop(false)` means spawning task cancellation can leave ffmpeg
    running/orphaned **[? exact tokio runtime shutdown behavior, but no
    kill_on_drop set]**.
  - concurrent downloads same title/path race, duplicate `d` presses spawn
    duplicate ffmpeg writing same path.
  - audio-only uses `proxy.audio_url.unwrap_or(video_url)`; if audio missing
    and video includes video stream, `-vn` extracts audio, fine; but if ffmpeg
    fails after writing partial, remove_file ignores failure.
- yt-dlp downloads: output template no `--no-overwrites`/video id; yt-dlp
  handles `.part` internally on some paths but fallback from a failed ffmpeg
  may see existing/partial final file; no bounded concurrency/cancel.
- **[P]** Write to `<title>.<ext>.part.<pid>.<rand>` then `rename` into place
  only on success; include video ID or short hash in filename (or at least
  suffix `[<id>]`) and avoid overwrite by default (configurable); set
  `kill_on_drop(true)` or explicit cancellation channel killing child process
  group; prune stale `.part.*` files (see §5.4); serialize downloads per
  destination path; use atomic rename and fsync; record errors visibly.

### 5.4 Stale temp files/logs/sockets and cleanup bug **[V]**

- `player::log_path()` (`player.rs:930-936`) and `progress::socket_path()`
  (`progress.rs:82-88`) place `mpv-<pid>-<nanos>.log`/`.sock` in
  `youtube_cache_dir()` root. `actions.rs` removes log normally and chapters
  normally (`:48-49`, `:120-123`), but crashes leave them; `sponsorblock`
  chapters path is `log.with_extension("chapters")` (`actions.rs:99`), which
  `prune_stale_mpv_files` does not match (only `.log`/`.sock`).
- `main.rs:105-115` background task computes
  `let dir = config::youtube_preview_cache_dir();` then calls
  `preview::prune_thumbnail_cache(&dir)` and `player::prune_stale_mpv_files(&dir)`.
  Preview cache dir is `youtube_cache_dir()/preview_images`
  (`config.rs:283-285`); it never contains `mpv-*` files. Verified on this
  machine: `~/.cache/vidi/` contains a 39 MB `mpv-<pid>-...log` and a stale
  `mpv-*.sock`; `preview_images` does not. The unit test only calls
  `prune_stale_mpv_files` directly (`player.rs:1437-1461`), so integration
  path never tested. **[V]**
- Logs/sockets are created by mpv; socket observed mode `srw-------` (0600)
  but log `0644` and can be huge/sensitive; chapters metadata too.
- **[P]** Fix schedule to call `prune_stale_mpv_files(&youtube_cache_dir())`
  in addition to preview prune; include `.chapters`/`.part` and maybe old
  `mpv-*` lock/temp patterns; enforce max log size/truncation (mpv
  `--log-file` grows until exit; consider only enabling verbose log for
  startup detection or rotate/limit via `--msg-level`/reading fifo?);
  remove stale files at startup too; use runtime dir for sockets separately
  from cache; test integration through the actual cache-dir function.

---

## 6. Filesystem / time / encoding checklist **[V]**

- **XDG paths**: `dirs::config_dir` / `cache_dir` honor XDG on Linux; if both
  XDG and home missing, fallback `"."` puts `.config/vidi`/`.cache/vidi` in
  the process CWD (e.g., started from `/` fails writes silently or creates
  files in unexpected place). Prefer erroring or using a temp/known dir; in
  tests set `XDG_CONFIG_HOME`/`XDG_CACHE_HOME`/`HOME` to `/tmp/opencode/state/...`
  (never real home).
- **Atomicity**: all persistent writes need temp+rename+fsync; directory
  creation errors should not be discarded. Preserve backup/corrupt file.
- **Permissions**: explicit `0600` files, `0700` dirs for progress/history/
  config/saved; sockets runtime only; avoid world-readable logs. Check umask
  not relied upon.
- **Symlinks**: decide reject vs follow; atomic rename replaces link rather
  than target. Avoid `fs::write` through symlink for state. Use
  `O_NOFOLLOW`/`symlink_metadata` check if rejecting.
- **Clock**: use wall clock only for display/age; use monotonic for durations;
  store both Unix and monotonic where needed; treat future `cached_at` as
  stale (not fresh) on clock rollback; for eviction use sequence/insertion
  order not only `updated_at`; handle `SystemTime` errors without panics.
- **Non-UTF-8**: read bytes + lossy fallback? For JSON, invalid UTF-8 means
  corrupt -> quarantine/report, not overwrite. For text history, decode
  lossy or rewrite sanitized with backup. mpv args use `OsString`; paths in
  config are strings by format; document UTF-8 requirement or support escapes.
- **Socket path**: keep under `XDG_RUNTIME_DIR/vidi` (create 0700) with
  fallback `/tmp/vidi-<uid>` if cache path too long/non-UTF8; verify mpv
  `--input-ipc-server` length; use `pid + atomic counter + random` not just
  nanos; ensure single owner cleanup.
- **Network FS/NFS**: `flock` may be advisory/unsupported; document local
  filesystem assumption or fallback lockfile; rename semantics vary **[?]**.

---

## 7. Proposed implementation plan (touchpoints and order)

### 7.1 New shared layer `src/state_store.rs` **[P]**

Suggested responsibilities (no new heavy deps; `serde`, `serde_json`, std +
optional `libc`/`fs2` for flock or small lockfile):

```rust
pub struct StatePaths { /* injectable base dir for tests + XDG production */ }
pub fn state_dir/ cache_dir() -> Result<PathBuf>; // 0700 creation, error surfaced
pub fn read_json_versioned<T: DeserializeOwned>(path) -> LoadResult<T>;
// LoadResult: Ok(T) | Missing | Corrupt { quarantined: PathBuf, err }
pub fn atomic_write_json<T: Serialize>(path, value) -> Result<()>;
// temp in same dir (create_new, 0600), write, sync_all, rename, fsync dir;
// reject/handle symlink per policy; preserve error.
pub fn with_file_lock<T>(path, f: impl FnOnce() -> Result<T>) -> Result<T>;
// advisory lock file or flock around load-modify-write
pub fn update_json_map_locked(...);
```

Implement:

1. **Atomic JSON/text writes** across `progress.rs`, `youtube.rs`,
   `innertube.rs`, `config.rs` (peertube instance/default configs), `update.rs`.
   Keep a `.corrupt-<timestamp>` copy when parse fails; never silently replace.
   Add per-entry tolerant deserialization for `Video`/`ProgressEntry`/custom
   playlist: `#[serde(default)]` on fields plus custom `Vec` entry salvage
   (deserialize as `Vec<Value>`, skip/log bad entries).
2. **Versioned envelopes + migrations**:
   - progress: v2 envelope with `entries` map; migrate v0 map; normalize keys
     (`platform:kind:id`; for legacy bare YouTube IDs treat as YouTube);
   - recent/saved/custom playlists: envelope with `version`, `entries`;
     preserve unknown fields? `#[serde(flatten)]` optional extras or ignore;
   - add schema versions to cache files too if needed; cache corruption can
     just be ignored/deleted (not user data), but still atomic write.
3. **Locked read-modify-write / merge**:
   - progress: lock; reload disk map; remove/insert key; enforce 500 by
     `updated_at` + tie-break key; write atomically; skip write if unchanged.
   - recent: lock; merge dedupe by composite id; persist; propagate errors.
   - saved/custom playlists/subscriptions/follows: lock + atomic rewrite;
     append operations under lock.
4. **Playback outcome refactor**:
   - `watch_video` returns `WatchResult` with
     `played: bool, completed: bool, stopped_by_user: bool, max_position,
     duration, error: Option<String>, elapsed`.
   - Persist recent only on `played` (or explicit “add failed attempt”
     policy), watched/completion only when `completed`/threshold or explicit
     mark; separate history log (`watch_history.jsonl`) with append + partial
     last-line tolerance + compaction.
   - Remove unconditional `add_to_recent`/`watched_ids.insert`
     (`actions.rs:218-221`); update `main.rs:99-102` to seed watched from
     history/watched store, not recent.
   - Dedupe recent by composite key; preserve richer metadata when new entry
     lacks fields (deep-link title=id/channel empty).
5. **Resume logic fixes**:
   - `resume = resume_position(...)` unconditional on retry; read live
     tracked position before retry/fallback instead of stale captured value;
     don't re-add `--start` if new position invalid.
   - Validate finite, non-negative; skip live/passthrough; skip entries with
     unknown duration for resume; finished policy + explicit “Start over”;
     persist on change/pause/exit/final, not every 2 s at EOF/paused.
   - Pass `--save-position-on-quit=no` everywhere; test pre-existing watch-later
     load prevention.
6. **Queue persistence + semantics**: `queue.json` atomic/locked; track
   index/consumed; preserve tail on stop; restore/clear UI; non-animated
   path either route through sequence or mark nothing until exit success.
7. **Config robustness**:
   - per-file load error handling (return `Result` per platform; warn and
     fallback only broken file); validate booleans/numbers/empty download dir;
     atomic writes; surface save/reload errors; preserve config on corrupt
     read; `0600`/`0700` if desired.
8. **Downloads/temp cleanup**:
   - `.part` temp filename + atomic rename + unique ID/hash filename; avoid
     `-y` overwrite or make collision-safe; kill child on cancellation
     (`kill_on_drop(true)` / cancellation); clean stale `.part` at startup;
   - fix `main.rs` prune roots; include `.chapters`; prune user cache and
     runtime sockets; test actual cache path.
9. **Encoding/socket/permissions**:
   - `OsString` mpv args; runtime dir sockets; length check/fallback; explicit
     modes; symlink policy; test non-UTF8 temp path.

### 7.2 Concrete code touchpoints

| Area | Files / functions |
|---|---|
| Atomic/versioned state core | new `src/state_store.rs`; replace `std::fs::write` in `progress.rs:27-35`, `youtube.rs:690-800/815-827/966-1050/582-640`, `innertube.rs:1443-1462`, `config.rs:498-524/576-677`, `update.rs:80-90` |
| Progress/resume/IPC | `progress.rs` (`ProgressEntry`, `load_progress`, `save_progress`, `update_entry`, `resume_position`, `apply_ipc_reply`, `socket_path`, `spawn_ipc_session`, `track`); `actions.rs:37-43/107-113/134-136/172-174/200-204/218-221/237-243/299-305`; `player.rs:571-631/861-928` |
| Playback outcomes/history | `actions.rs` `watch_video`, `watch_videos_sequence`; `player.rs` `run_now_playing`/`PlaybackCommand`; `list.rs:813-855`; `main.rs:94-102`; new history store/UI marker derivation in `app.rs`/`ui/list.rs` |
| Queue | `app.rs:315`, `events/list.rs:238-255/381-400/813-855`, `events/actions.rs:603-609`, startup `main.rs`; new queue persistence |
| Config | `config.rs` all loaders/writers/`parse_kv`; `main.rs:70-74`; `events/menus.rs:195-200`; `events/search.rs:208-218` |
| Downloads | `download.rs:66-149`; `actions.rs` Download/Download All; `player.rs:1042-1085`; `list.rs` `d` shortcuts; cleanup task in `main.rs:105-116` |
| Logs/sockets | `player.rs:930-970`, `progress.rs:82-88`, `actions.rs:28-49/57-123`, `main.rs:105-116` |
| Tests | injected state dir (`VIID_STATE_DIR`/`StatePaths` or `XDG_*`+/tmp), never real home; see §8 |

---

## 8. Concrete tests to add **[P]**

All tests must use per-test temp directories under `/tmp/opencode/state/` (or
`tempdir` env overrides) and must **not** call `config::youtube_cache_dir()` in
`$HOME`. Note existing `progress::tests::progress_file_roundtrip`
(`progress.rs:271-282`) currently mutates the user's real
`~/.cache/vidi/watch_progress.json` (docs 09 §1.4 already flagged); refactor
`progress_file`/paths to injectable base or test-only override.

Unit tests (state layer):

1. **Atomic write**: write v1, simulate crash/error by failing rename/write
   (inject writer/disk-full mock), verify old file intact or temp orphan
   cleaned, JSON never empty/partial; reader stress test sees old or new only.
2. **Corruption recovery**: empty file, truncated JSON, one bad entry,
   trailing junk, non-UTF8 bytes, wrong root type; verify valid sibling entries
   preserved, corrupt file quarantined, no silent erase; unknown fields and
   missing optional fields tolerated; legacy v0/v1 migration backups.
3. **Numeric edge**: `NaN`/`Inf`/negative/`position>duration`/zero/negative
   duration; ensure finite validation, no `null` poison, `resume_position`
   None for unknown duration/live; out-of-range config numbers.
4. **Thresholds**: <30 s, exactly 30 s, 89.9/90/90.1%, near EOF, rewatch
   regression, duration changes, explicit reset; test write-skip when
   unchanged/paused/at EOF.
5. **Concurrency**: N threads/processes updating distinct keys concurrently
   under lock/merge -> all survive; same-key last-writer-wins deterministic;
   recent/saved concurrent adds survive; read during write never sees corrupt
   JSON.
6. **Permissions/symlink**: verify `0600` file/`0700` dir regardless umask;
   readonly parent/file surfaces error; symlink at target path rejected or
   atomically replaced per chosen policy; non-UTF8 cache path socket/log arg
   uses OsString/fallback temp dir; overlong socket path fallback.
7. **Clock**: `updated_at` rollback/future, eviction order, feed/subs cache
   age with future `cached_at` treated stale; `SystemTime` before epoch.
8. **Progress retry/fallback**: mock `resume_position`/outcomes -> verify
   retry uses updated/None resume, not stale Option; mpv args always include
   `--save-position-on-quit=no` (all builders).
9. **mpv synthetic integration** (local lavfi clip under
   `/tmp/opencode/state/mpvtest/`, `--no-config --watch-later-directory=...`):
   run Vidi arg builder with clip, quit at X s, verify no watch-later written;
   with pre-existing watch-later verify no auto-resume when no `--start`.
10. **Outcome/history semantics**: failed launch, resolution failure, user q
    at 0 s, stop mid-queue, natural EOF; assert recent/watched/history/progress
    matches policy; queue tail preserved; non-animated queue launch failure
    doesn't mark/recent/clear.
11. **Config**: unreadable/invalid-UTF8 file doesn't discard other configs;
    invalid bool/number warnings; empty download dir rejected/validated;
    atomic save; concurrent peertube instance saves don't lose comments;
    Edit Config reload error shown.
12. **Downloads**: two videos same title/channel with `-y`/ID suffix no
    overwrite; kill/cancel leaves no final partial (`.part` cleaned or
    pruned); concurrent same path serialized; stale `.part` prune; prune
    integration test invokes `main` cache-root function and finds
    `.log`/`.sock`/`.chapters`.
13. **XDG/path**: run with `XDG_CONFIG_HOME`/`XDG_CACHE_HOME` temp; unset
    HOME/XDG fallback safety; verify no writes outside temp.

---

## 9. Synthetic reproduction log (artifacts under `/tmp/opencode/state/`)

All experiments were local, offline, using synthetic files/MP4; no user state
or network touched.

1. **Progress harness**: compiled actual `src/progress.rs` via
   `/tmp/opencode/state/harness` with a stub cache dir env `STATE_CACHE`; test
   cases under `/tmp/opencode/state/cases/`:
   - `corrupt`, `empty`, `corrupt_entry`: each next `update_entry` retained
     only the new ID (all prior entries lost).
   - `nan`: wrote `"position":null`, then `resume_position` returned `None`
     (whole map unreadable).
   - `zero_dur`: `update_entry(id, 599.0, 0.0)` -> `resume_position` returned
     `Some(599.0)`.
   - `mode`: `stat` -> `644 watch_progress.json` under umask 022.
   - `symlink`: symlinked `watch_progress.json -> outside.json`; update wrote
     into `outside.json`, symlink preserved.
   - `readonly`: `chmod 444` then update; exited 0, file unchanged, no error.
     Directory in place of file: exited 0, no file, no error.
   - `race`: 25 concurrent processes × 20 rounds adding unique IDs; total
     299/500 entries lost; survivors 2–17 per round; no process reported an
     error. Torn-read loop (120 updates, 27 reads of ~30 KB map) did not
     catch partial JSON in the short window, but the code path has no
     temp/rename (crash/truncate risk remains).
   - `video_parse`: `RecentVideos` with old full fields parsed OK; entry
     missing `channel` failed `missing field 'channel'`; missing `entries`
     failed `missing field 'entries'`.
2. **mpv watch-later probe** (`/tmp/opencode/state/mpv_watchlater_probe.py`,
   12 s lavfi MP4): with `--watch-later-directory` temp, first run quit at
   ~4 s created `start=4.000000` plus redirect entries; second run with no
   `--start` auto-resumed to ~4 s (time-pos 5 at 1 s); run with `--start=2`
   started at 2. Confirms `--save-position-on-quit=no` is required on all
   Vidi mpv launches and `--start` precedence over watch-later. **[V]**
3. **Real cache metadata check** (directory listing only, no content read):
   observed stale `mpv-*.log` (about 39 MB) and `mpv-*.sock` in
   `~/.cache/vidi/`, while `main.rs:108-111` prunes
   `~/.cache/vidi/preview_images/` only. **[V]**

---

## 10. Open questions / unverified **[?]**

- Exact mpv 0.42 behavior for `get_property` replies at EOF/idle (`data:null`
  vs error) — code handles `null` by clearing last known value; verify with
  local IPC and whichever mpv versions Vidi supports.
- Whether `--save-position-on-quit=no` alone prevents *loading* a pre-existing
  watch-later entry for the same URL when no `--start` is given; test with
  pre-populated temp watch-later dir. Consider `--load-position=no` if such
  option/version behavior exists.
- `tokio::process::Child` behavior on runtime shutdown/cancelled download task
  (whether orphan ffmpeg continues writing); verify with synthetic slow ffmpeg
  download.
- Filesystem semantics on non-Unix/Windows and network filesystems for
  atomic rename/flock; decide supported platforms in implementation.
- Product policy: should failed/aborted playback appear in Recent for easy
  retry? Should rewatching from 0 overwrite a saved resume checkpoint, prompt
  “Resume / Start over”, or keep max position? Document chosen behavior in UI
  and tests.
- Whether the 90% finish threshold should be replaced by `duration - position
  <= N` or configurable; short/live video treatment.
- Expected behavior for `WATCH_PROGRESS=false` when user's mpv.conf has
  `save-position-on-quit=yes`: Vidi passing `--save-position-on-quit=no` on all
  launches will disable mpv resume globally for Vidi sessions; verify users do
  not rely on it (they likely expect Vidi's toggle to control resume).
