# 12 — Async event loop, input, cancellation, terminal/process lifecycle, and TUI responsiveness

Research + documentation only. No source files, git state, or commits were changed.
Working tree on top of `e937a4b` (v0.6.11) with the uncommitted direct-playback
changes present when this audit was written. Line numbers below are from that
working tree. This document deliberately focuses on the **event loop / input /
cancellation / terminal & process lifecycle / responsiveness** angle; where an
issue was already identified in doc 09 its entry here adds concrete mechanics,
failure scenarios, and tests rather than restating the same finding.

Legend:

- **[V]** verified by reading current code, or verified by a synthetic local check
  under `/tmp/opencode/tui/` (no network, fake `HOME`/`XDG_*`, stub `PATH`).
- **[P]** proposal / recommended change, not implemented.
- **[?]** unverified assumption or behavior that needs a controlled test.
- **Synthetic workspace:** `/tmp/opencode/tui/` (scripts listed in §8.4). All
  runs used `HOME=/tmp/opencode/tui/home*`, `XDG_CONFIG_HOME`/`XDG_CACHE_HOME`
  under the same temp tree, stub `mpv`/`yt-dlp`/`streamlink` executables, and
  `TERM=xterm-256color`. No YouTube/Twitch/Kick/PeerTube network requests were
  made and the user's real config/cache was not touched.

---

## 0. Executive summary / ranked findings

| # | Severity | Finding | Status |
|---|---|---|---|
| 1 | P0 | **Terminal is not restored on signals or worker-thread panics; active mpv/editor children can be orphaned.** `SIGTERM`/external `SIGINT` leave raw mode + alternate screen + hidden cursor + mouse capture active (PTY-verified). `SIGTERM` during animated playback also leaves mpv alive. | [V] |
| 2 | P0 | **Chat tasks are never cancelled and events are channel-agnostic.** Leaving a chat screen leaves a reconnecting IRC task alive forever; reopening chat spawns another; old messages/errors inject into whatever chat screen is current, and old `ChatError` clears `app.loading`/sets errors globally. Old chat traffic accumulates in the unbounded `AppEvent` channel during long playback. | [V] |
| 3 | P0 | **Single global `loading`/status with no request identity.** Stale results push lists over unrelated screens or overwrite the wrong list; stale errors clear another request's loading indicator; `StatusMessage` does not clear loading so “Live Now” with no live channels leaves the spinner stuck forever; concurrent fetches/downloads clobber each other. | [V] |
| 4 | P1 | **Event loop blocks with no redraw/cancel during several awaits:** `watch_live_stream` awaits `fetch_current_vod` (client with no explicit timeout) before any buffering UI, `watch_kick_vod` awaits a 90 s yt-dlp resolve with no loading animation, direct proxy probes run after `while_buffering` with the terminal frozen, and clipboard copy waits synchronously for the clipboard helper. | [V] |
| 5 | P1 | **Input is lost or misrouted.** During direct buffering keys queue and are later interpreted by `run_now_playing` as player commands (`q` stops playback, `space` pauses, `f` fullscreen); after loading clears (`loading_just_cleared`) or after a >150 ms draw (`draw_slow`) the event loop **discards every pending terminal event**, including Ctrl-C and key repeat. Key binds/search accept modifier combinations and grapheme/width bugs corrupt wide text. | [V] |
| 6 | P1 | **Suspend/resume to editor/player is incomplete.** `launch_external_status_watched` leaves cursor hidden (verified in PTY: no `\x1b[?25h` before editor starts) and leaves mouse capture enabled (no `\x1b[?1000l`/`1002l`/`1006l` before editor; nothing re-enables it after). Partial setup/restore errors propagate after raw mode is already toggled, and callers ignore them with `let _ =`. | [V] |
| 7 | P1 | **Idle redraw and per-frame cloning cost.** Main loop redraws unconditionally every 100 ms (10 fps) even when nothing changes; every frame `render_content` deep-clones the current `Screen` twice; 1000-item list idles at ~2.5% CPU and emits a style/cursor escape sequence every 100 ms. Chat re-wraps all 1000 messages every frame. | [V] |
| 8 | P1 | **Player lifecycle gaps beyond doc 09.** Initial IPC `connected=false` renders as “NOW PLAYING” instead of buffering; IPC connect failure takes 15 s then leaves controls silently dead; failed spawn leaves IPC/tracker tasks for ~16 s; `run_now_playing` error paths drop the child without killing/reaping; startup watcher only sends TERM once (no KILL escalation). | [V] |
| 9 | P2 | **Background task/process cleanup.** Background downloads/`yt-dlp` children are not killed when vidi exits (tokio `Child` default `kill_on_drop=false`); `xdg-open` inherits TUI stdio; stale mpv file pruning is pointed at the **wrong directory** (`preview_images/` instead of the cache root) and `.chapters` is never matched — verified synthetic check left root `mpv-*.log/.sock` untouched. | [V] |
| 10 | P2 | **Error UX.** `launch_player` errors are swallowed for Twitch/Kick/PeerTube/VOD/non-animated paths; direct/yt-dlp launch failures can still be silent in `watch_video` (doc 09 §1.1); background status messages overwrite playback/errors; `UpdateAvailable` can push a screen on top of active input/loading; errors have no detail/redaction path. | [V] |

---

## 1. Current event loop and rendering model

### 1.1 What `run_app` actually does [V]

`src/main.rs:243-291`:

```text
loop {
  if take_tui_suspended() { terminal.clear()?; app.kitty_displayed = None; }
  draw_start = Instant::now();
  terminal.draw(|f| ui::render(f, app))?;
  draw_slow = draw_start.elapsed() > 150 ms;
  preview::kitty_update_display(app);
  was_loading = app.loading.is_some();
  while let Ok(ev) = app.rx.try_recv() { events::handle_app_event(app, ev); }
  loading_just_cleared = was_loading && app.loading.is_none();
  if app.should_quit { break; }
  if loading_just_cleared || draw_slow {
      while event::poll(Duration::ZERO)? { let _ = event::read(); }   // discard ALL events
  } else if event::poll(Duration::from_millis(if app.splash_active() {40} else {100}))? {
      match event::read()? {
          Event::Key(k) => events::handle_key(app, k).await,
          Event::Mouse(m) => events::handle_mouse(app, m).await,
          _ => {}
      }
  }
}
```

Consequences:

1. **Every iteration draws first.** When `event::poll` times out after 100 ms
   with no input, the loop still calls `terminal.draw` again. In steady state
   ratatui emits `\x1b[m\x1b[m\x1b[m\x1b[0m\x1b[?25l` every frame (captured
   ~114 bytes per 0.55 s on the YouTube menu = 10 frames/s), even though no
   cell changed. See synthetic check `idle_out.py` / `idle_cpu.py`.
2. **`AppEvent`s are only checked between draws**, not in the same wait as
   terminal input. A network result that arrives right after `try_recv` waits
   up to ~100 ms (40 ms during splash) before it is handled/redrawn.
3. **Terminal input and async key handlers are awaited inline** in the main
   task. Most screen actions spawn tokio tasks, but several paths await I/O
   directly (see §2), freezing both drawing and the 100 ms event pump for the
   whole operation.
4. **No dirty flag, no select over input+events+animation timer.** The fixed
   100 ms sleep is both too slow for smooth animation when a key handles
   immediately after and an unnecessary 10 Hz wakeup when nothing animates.
5. **The input drain is destructive.** `loading_just_cleared || draw_slow`
   calls `event::read()` and ignores the event for every pending key, mouse and
   resize event. `draw_slow` is measured on a 150 ms threshold, so a slow
   terminal/SSH link, a huge list, or a big preview image can silently swallow
   Ctrl-C/q/Esc or pasted text.

### 1.2 Per-frame render cost and cloning [V]

- `src/ui/mod.rs:322-333`: `render_content` does
  `let screen = app.current_screen().clone();` and then for lists clones the
  current screen **again** (`match app.current_screen().clone()`) to get
  `ls`. That deep-clones every `ListItem`, every `Video` (title, description,
  URLs, playlist metadata) and in chat clones the whole `VecDeque<ChatMessage>`
  (up to 1000 messages) **on every frame**, even while the loading overlay is
  shown or the animation is paused.
- `src/ui/list.rs:58-60, 126-133` call `ls.filtered_items()` twice per render;
  `ListScreen::filtered_items` (`src/app.rs:139-149`) allocates a `Vec<&ListItem>`
  and, when a filter is active, lowercases every candidate string and does a
  fuzzy scan each call. `render_item_list` also calls `filtered.len()` for the
  title. Preview panel calls it again.
- `src/ui/chat_screen.rs:54-108` rebuilds and wraps every message into new
  `Line`/`Span`/`String`s every frame, then slices only the visible tail.
- `src/preview.rs:442-494` (`kitty_update_display`) is called every frame after
  `terminal.draw`. On selection change it does `std::fs::read`, image-header
  parse (`image_dims`), base64-encode the whole PNG, and synchronous writes to
  stdout **inside the event-loop task**; on a slow/SSH terminal this directly
  extends frame time. `clear_preview`/iTerm2 blanking also writes directly to
  stdout outside ratatui.
- `src/events/mod.rs:487-515` (`chrono_now`) spawns `date +%z` synchronously on
  the first chat message, on the main loop task.
- `src/events/list.rs:794-801`, `src/events/menus.rs:196-199`: `launch_external`
  for editor/config is awaited (intentionally terminal-suspending, see §4.3),
  but reloading config is synchronous file I/O afterward on the main task.

Synthetic measurement (`/tmp/opencode/tui/list_perf.py`): with a synthetic
1000-entry `recent.json` (long CJK/emoji titles + descriptions), idle on the
Recent list consumed **0.10 s CPU over 4 s (10 clock ticks, ≈2.5% of one core)**
at 10 fps. On the small mode/YouTube menu, 0.02 s / 5 s. Key-to-first-output
latency was still small locally (0-3 ms), so this is mostly **idle CPU/battery
and terminal-stream churn**, not local key lag; it becomes real lag over SSH or
with preview images/chat active.

### 1.3 Unbounded event channel and stale-event latency [V]

`App` holds `tokio::sync::mpsc::unbounded_channel::<AppEvent>()` (`src/app.rs:305`,
`:345`). Every producer (`tokio::spawn` sites, preview fetch, chat IRC, update
check) clones the sender and never awaits capacity. There is no bound,
coalescing, or drop policy.

Failure scenarios:

- **Old chat task floods during playback.** Open Twitch chat, leave the chat
  screen (or use Watch + Chat with a backgrounded/detached playback), start a
  long playback. The chat task keeps reading IRC and pushing
  `ChatMessage` into `app.rx`; the main task is inside `watch_video`/
  `launch_player_status_watched` and is not draining `rx`. Messages accumulate
  in memory for the entire video; on return `while let Ok(ev) = try_recv()`
  drains a large backlog in one frame. With repeated chat opens, each adds
  another connection/backlog.
- **Stale result ordering.** A slow search/feed request from screen A can
  complete while screen B is active. Because results carry no request id or
  screen id, `VideoResults`, `ChannelTabMoreResults`, `SubFeedRefreshed`, etc.
  act on whatever screen is current (see §3.2).
- **No way to wake `event::poll` from a channel event** except the 100 ms
  timeout, so even a bounded channel would still add up to 100 ms latency
  unless the loop selects over both.

---

## 2. Blocking work on the event loop / UI freeze paths

These are concrete paths where the main loop is not drawing or pumping keys
(unless noted, they also bypass `while_buffering` entirely) [V]:

1. **`watch_live_stream` awaits Twitch VOD lookup before any UI**
   (`src/events/actions.rs:224-263`). `twitch::fetch_current_vod` calls
   `twitch::gql`, which constructs `reqwest::Client::new()` per call with **no
   explicit timeout** (`src/twitch.rs:8-24`) and is `.await`ed directly from
   `handle_twitch_stream_actions`/`item_shortcut`. While waiting, the TUI has
   no redraw, no spinner, and no key handling; pressing Esc/q does nothing.
   Same for Watch + Chat (`detached` branch awaits the lookup before opening
   chat). If the request stalls (half-open TCP/DNS/agent), vidi hangs
   indefinitely. `kick`/`peertube` also use `reqwest::Client::new()` per call
   (`src/kick.rs:10-25`, `src/peertube.rs:28-39`) without timeouts, though
   most callers spawn those tasks.
2. **`watch_kick_vod` awaits `resolve_stream_url` (`player::resolve_stream_url`,
   `src/events/actions.rs:285-308`, `src/player.rs:889-915`)**. It runs
   `yt-dlp -g` with a 90 s timeout with **no loading state, animation, or
   cancel**. The UI is frozen for up to 90 s; `q`/Esc cannot interrupt.
3. **Direct proxy setup + SponsorBlock are outside the buffering screen**
   (`src/events/actions.rs:53-123`; `while_buffering` only wraps
   `resolve_direct_stream` at `:147-151`). After resolution completes,
   `attempt_watch_direct` awaits `StreamProxy::start(stream)` (sequential
   `probe_source` for video then audio when lengths are unknown; each uses
   `connect_timeout 10 s`, `read_timeout 30 s`, no total request timeout,
   `src/stream_proxy.rs:84-186`) and joins SponsorBlock
   (`src/sponsorblock.rs:61-85`, 5 s timeout around `.send()` only; body JSON
   decode is bounded by the shared 20 s client timeout). During this time the
   alternate screen is still up but nothing redraws, no spinner, no key
   polling; `mark_tui_suspended()` only tells the loop to clear on the *next*
   outer iteration, which cannot run until `watch_video` returns.
4. **Play All fetch (`actions.rs:417-433`)** uses `while_buffering`, so it
   animates, but still has no cancellation (doc 09 §1.5); queued keys later
   hit `run_now_playing` (see §3.1).
5. **Clipboard copy is a synchronous child wait** (`src/events/mod.rs:521-548`).
   `copy_to_clipboard` spawns `wl-copy`/`xclip`/`xsel` with a pipe, writes
   text, closes stdin, then calls `child.wait()`. If the helper stays
   foreground (or is slow/hung), the main task blocks inside `handle_key`;
   no redraw/input until it exits. It also blocks a tokio runtime worker thread
   because the whole TUI runs on tokio. `xclip`/`wl-copy` normally fork or
   exit quickly on healthy systems [ ? exact behavior varies by helper/version ],
   but any slow helper creates a visible hang.
6. **Startup dependency check blocks before the TUI exists**
   (`src/main.rs:160-241`). `check_yt_dlp_version` runs `yt-dlp --version`
   synchronously with no timeout; `check_dependencies` sleeps 2 s on missing
   tools with `std::thread::sleep` even when stdin/stdout is not a TTY.
   `write_default_*` writes config files before any terminal/TTY validation
   (verified: non-TTY launch still creates config files before failing on raw
   mode).
7. **`copy`/`fetch` file I/O on the main task**: `progress::resume_position`
   (`actions.rs:135`), `progress::load_progress`/`update_entry` (sync
   read/modify/write on runtime workers, `src/progress.rs:20-68`), config
   reload after Edit Config, search history load/write, local PeerTube config
   save/import (`src/events/search.rs:203-221`), `preview::kitty_update_display`
   file read/base64, preview cache `cached_thumbnail_is_real` sync read plus image
   decode/PNG encode in `fetch_thumbnail` on a tokio worker (`src/preview.rs:345-389`).
   Most are small, but large files/cache/SSH terminals amplify them; image
   encode should use `spawn_blocking`.
8. **Download/yt-dlp background tasks** are properly spawned for downloads,
   but `run_background` (`src/player.rs:775-789`) has no timeout or cancel and
   captures/nowhere streams output; Download/Download All status only appears
   at start/finish (`actions.rs:443-591`) — UX freeze from the user's point of
   view even though UI redraws.

---

## 3. Input semantics and cancellation

### 3.1 Keys during buffering/resolve/download/Play All [V]

- **No cancellation source.** `while_buffering` (`src/player.rs:360-416`) only
  `tokio::select!`s the future against `sleep(100ms)`; it never polls
  `crossterm::event` and has no `CancellationToken`/oneshot. Doc 09 §1.5 notes
  this; the concrete new detail is what happens to queued bytes:
  - Keys pressed during direct resolution or Play All fetch sit in the terminal
    queue. When buffering ends, `run_app` eventually reads them; if the player
    is already animated, `launch_player_status_watched` enters
    `run_now_playing`, whose `playback_command` maps many ordinary navigation
    keys: `q`/Esc quit, `space` toggles pause, arrows seek ±10 s/volume,
    `m` mute, `f` fullscreen, `n`/`p` playlist next/prev, `[`/`]` speed.
    So typing `j`/`k` then pressing Enter/space while waiting can pause/seek
    the newly-started video; a queued `q` kills it immediately.
  - In non-animated mode, `launch_external_status_watched` disables raw mode and
    launches the player with inherited stdio. Queued bytes are then consumed by
    the child/terminal, potentially as mpv/yt-dlp input or typed into the
    shell/player log, not by vidi.
  - During `while_buffering`, keys are not crashed/dropped, so there is no
    responsive “Esc to cancel” affordance. Even a Ctrl-C key press just queues
    and may later be consumed by `run_now_playing` (`PlaybackCommand::Quit`)
    rather than aborting resolution; if the player was not launched (e.g.
    direct resolve failed), Ctrl-C remains queued and is eventually handled
    by `run_app` after the whole fallback sequence finishes.
- **`loading_just_cleared` / `draw_slow` drain discards events** (`main.rs:273-276`).
  The drain is intended to flush stale input after heavy work, but it flushes
  *all* pending events, with no screen/key filter. Concrete failure: a user
  presses Ctrl-C during a 160 ms frame draw (slow terminal/SSH/large render) or
  in the same loop tick the loading flag clears; the key is dropped and the app
  keeps running. A `Resize` event is also dropped (ratatui's next `draw`
  autoresizes, so the terminal redraws at the new size only on the following
  loop). A key repeat burst while a search result arrives loses keystrokes.
- **Loading is not modal.** `handle_key` does not check `app.loading`; while a
  search/feed is loading the user can still move, pop screens, press `q`, or
  trigger another request. Because results have no request identity, the stale
  result then reappears/pushes on top (see §4).
- **Download actions** spawn tasks immediately and return to list; there is no
  loading indicator/spinner for downloads and no cancellation UI. Key repeats
  on `d` can start N downloads of the same item because each key only calls
  `tokio::spawn` (`actions.rs:443-460`, `list.rs:271-273`).

Note: doc 09 §1.5 already proposes making `while_buffering` cancellable and
RAII cursor restore; §7 below proposes the event-loop-wide cancellation model
and concrete tests that cover queued-key routing and drain behavior.

### 3.2 Input correctness: key kinds, modifiers, quit, repeat, search/filter [V]

- **`KeyEventKind` is not filtered in `handle_key`** (`src/events/mod.rs:392`).
  `run_now_playing` checks only `Release` (`player.rs:539`); `handle_key` does
  not check `Press`/`Repeat` at all. On terminals/configs that report key
  release events (Kitty keyboard protocol if eventually enabled, Windows,
  some terminals), a single key press executes twice (once on Press, once on
  Release): e.g. Enter selects twice, `/` toggles filter, q pops two screens.
  On current Unix default crossterm mode only Press/Repeat arrive, so this is
  latent [V code / ? terminal-dependent]. Filtering should accept `Press` and
  `Repeat` (not `Release`) consistently in both TUI and player loops.
- **Modifier handling in text input is leaky.**
  - `src/events/search.rs:9-32`: `KeyCode::Char(c)` catches Ctrl/Alt modified
    chars as text. Ctrl-U/Ctrl-W/Ctrl-A/Ctrl-E produce plain letters appended to
    the query instead of editing; only Backspace/Esc/Enter are special. Ctrl-C
    is handled globally before the screen match, so it still quits.
  - `src/events/list.rs:82-118` filters `KeyCode::Char(c) if !ctrl`, so
    Ctrl-U/Ctrl-W work there, but `apply_keybindings` runs before and can map a
    user-configured key even with Ctrl held; the global Ctrl-C check runs after
    `apply_keybindings`, so a binding that maps `'c'` (e.g. `KEY_QUIT: c`)
    rewrites Ctrl-C to Ctrl-Q and defeats the emergency quit. Move Ctrl-C exit
    ahead of user bindings (or preserve Ctrl when matching bindings).
  - Mouse scroll is synthesized as `KeyEvent::new(Up/Down, NONE)` and passed
    through `handle_key`; on menus/search inputs this is ignored or edits text
    unexpectedly; during `show_help`, any synthetic key closes help and still
    moves the list.
- **Quit semantics:** q quits at top-level/mode select, pops a list/menu screen
  otherwise; in `TwitchChat` q is excluded from global quit and handled by
  `chat_screen` as back; in search/filter text fields q is literal. The Mode
  Select's `q` also sets `should_quit`; help overlay closes on first key and
  swallows it (intended). Escape in `Screen::List` pops screen even if
  filter active? filter handles first and clears filter; okay. There is no
  confirm for quitting while downloads/background tasks run; they are abruptly
  dropped/orphaned (see §4.4).
- **Key repeat:** Holding a navigation key is fine on lists; holding `p` on a
  list or `Enter` on VideoActions queues repeated playback launches. Because
  `handle_key` awaits `watch_video`, the next playback only starts after the
  previous player exits; this can lead to a queue of surprise successive
  launches (or repeated searches scrolled/triggered on menus). Holding `d`
  spawns unbounded duplicate downloads. Consider ignoring auto-repeat
  (`key.kind == Repeat`) for destructive/launch actions or debouncing/spawning
  with an in-flight guard per screen/action.

### 3.3 Unicode, wide characters, input editing [V]

- `app::truncate` (`src/app.rs:620-627`) and `ui::truncate_str`
  (`src/ui/mod.rs:620-628`) count `chars()`, not display width. CJK/emoji
  titles are truncated to N *chars* that occupy up to 2N terminal columns,
  overflowing fixed-width list rows, `now_playing_lines` panel rows/footer
  (which also computes gaps/centering with `chars().count()`),
  `render_quality_select` titles, and preview panel labels. Ratatui clips at
  the buffer edge, but borders/columns misalign and right-hand columns are
  pushed out, corrupting the visual table.
- `src/events/search.rs:23-29` and `src/events/list.rs:90-115` use
  `String::pop()`/push on `KeyCode::Char`, which removes one Unicode scalar,
  leaving broken combining sequences / emoji ZWJ parts on Backspace, and
  allows control/combining input. Filter `^W` uses `rfind(' ')`, which treats
  non-ASCII whitespace inconsistently. Input/filter lines are rendered as a
  single `Paragraph` line without wrapping or horizontal scrolling
  (`src/ui/actions.rs:145-154`, `src/ui/list.rs:25-47`); once the query exceeds
  terminal width the cursor/end of input is clipped and invisible.
- `src/ui/chat_screen.rs:66-79` wraps by `char_indices().take(width)`, using
  `width` chars, not display columns. Wide emoji/badges in chat make lines
  exceed the inner width and wrap visually at the terminal edge, breaking the
  chat layout. It also computes `ts_end`/`user_start`/`user_end` by byte
  lengths combined with `chunk.len()`; those byte offsets are UTF-8-safe only
  because the prefix is ASCII and the chunk boundary is a char boundary — if
  user/badge ordering changes, slicing assumes byte arithmetic across
  multi-byte user names (fragile, see tests).
- `truncate` tests cover `café` (narrow Latin) but not wide CJK/emoji or
  combining marks. Proposal: use `unicode-width` for display width and
  `unicode-segmentation` graphemes for editing, and have a single
  `fit_display(&str, width, ellipsis)` helper used everywhere (tests for
  CJK/emoji/combining).

### 3.4 Terminal resize and SIGWINCH [V]

- `run_app` ignores `Event::Resize` (`_ => {}`), relying on ratatui
  `Terminal::draw` autoresize on the next iteration. Latency is up to the
  100 ms poll timeout (or until next event), and if the Resize event wakes
  `event::poll` it is read and ignored, then the loop redraws — reasonable
  except it still burns a frame; the `loading_just_cleared`/`draw_slow` drain
  discards Resize events without even reading new dimensions until next draw.
- `while_buffering` (`player.rs:382-403`) and `run_now_playing`
  (`player.rs:507-528`) bypass ratatui and call `crossterm::terminal::size()`
  every 100 ms; on change they `Clear(ClearType::All)` and redraw. That works,
  but:
  - `while_buffering` never consumes pending `Resize` crossterm events; they
    remain queued and are read later by `run_app`/`run_now_playing` (where
    `run_now_playing` only processes `Event::Key`, so ignored).
  - `ClearType::All` + replaying from `prev_lines` can leave artifacts if the
    terminal does not actually clear (scrollback/alt-screen differences) or
    while ANSI-styled lines are compared with previous frame strings; resizing
    smaller/glyph width changes are not reflowed.
- **SIGWINCH during external player/editor**: vidi disables raw/leaves alt and
  waits; child handles resize. On return vidi redraws after `TUI_SUSPENDED`
  clears. Fine as long as no panic/error path (see §4).

### 3.5 Non-TTY / terminal capability startup [V]

- `vidi </dev/null` (synthetic check) exits with status 1 and
  `Error: No such device or address (os error 6)` from `enable_raw_mode()`, no
  ANSI bytes on stdout, no cleanup needed because setup never completed.
  However config default files were already written before this failure, and
  `check_dependencies` may run `yt-dlp --version`/sleep before failing.
- If stdout is redirected to a file/pipe while stdin is a TTY, raw mode
  succeeds and ratatui writes ANSI escape sequences into the pipe; there is no
  `IsTerminal` check on stdout or `TERM` capability check (no explicit
  `TERM=dumb` handling) [V code / ? exact visuals]. Proposal: validate
  `stdin().is_terminal() && stdout().is_terminal()` before creating config
  files/checking deps and print a plain error; check `TERM`/`NO_COLOR` as
  appropriate.
- `main` installs a panic hook that calls `disable_raw_mode` and
  `LeaveAlternateScreen`/`DisableMouseCapture` (`main.rs:78-83`) but **never
  calls `terminal.show_cursor()`**, and it runs for panics on **any thread**.
  A panic inside a tokio worker (e.g., an indexing bug in a spawned fetch or
  image task) tears down raw mode/alt screen from the worker while the main
  loop keeps rendering, corrupting the terminal; a panic in the main task
  leaves cursor hidden and any child player/proxy/editor running.
- Setup/teardown is not RAII: if `enable_raw_mode()` succeeds but
  `execute!(EnterAlternateScreen, EnableMouseCapture)` or `Terminal::new`
  fails, the `?` returns before any restore, leaving raw mode on. If
  `disable_raw_mode()` at exit fails, subsequent LeaveAlternateScreen/Show are
  skipped; error propagation from `run_app` still reaches the restore block at
  `main.rs:138-146`, but restore calls are individually `?` and can short
  circuit. The panic hook is also not installed before the fallible setup
  sequence (it is installed before raw mode, okay) but doesn't show cursor.

---

## 4. Cancellation, request identity, and lifecycle races

### 4.1 No request/screen identity [V]

`AppEvent` variants carry only payload/title, not a request id, screen id, or
generation (`src/app.rs:9-74`). `handle_app_event` acts on whatever state is
current (`src/events/mod.rs:18-353`):

- `VideoResults`, `TwitchSearchResults`, `KickSearchResults`, `SubFeedResults`,
  `ChannelList`, etc. always `app.push_screen(Screen::List(...))`. User starts
  search A, presses Esc/back or opens another menu while loading, result A
  arrives and pushes a new list on top of the user's current screen, with no
  way to know it's stale.
- `ChannelTabMoreResults` (`mod.rs:280-303`) replaces **any** `Screen::List`
  (`if matches!(app.current_screen(), Screen::List(_))`) without checking the
  list title/context/channel. User opens channel A tab “Videos”, loads more,
  navigates to another list (or channel B with same title), response from A
  overwrites B's list with A's items.
- `SubFeedMoreResults` likewise replaces any current `Screen::List`.
  `SubFeedRefreshed` only checks `ls.title == title`; two screens can share a
  title or user can be on a different platform's list with the same title after
  switching.
- `Error(e)` always sets `app.loading = None` and `set_error` on whatever screen
  is current; a stale error from an abandoned request clears the spinner of a
  new request and leaves its result arriving later with no loading state.
- `ChatError` additionally calls `set_error` globally even if not on chat
  (and clears loading), and sets `cs.connected=false` on whatever
  `Screen::TwitchChat` is current regardless of channel (see §4.3).
- `UpdateAvailable` pushes a modal-like `UpdatePrompt` list whenever the startup
  check completes, even if the user is typing in SearchInput, in a filter, or
  mid-loading; a keystroke intended for search then selects an update prompt
  entry. It should queue/defer until an idle/top-level state or show a
  non-modal status.

### 4.2 Loading/status state machine bugs [V]

- **`StatusMessage` does not clear loading.** `src/events/mod.rs:194-196` only
  `app.set_info(msg)`. In `youtube_menu_action("Live Now")`
  (`src/events/menus.rs:62-90`), `app.loading = Some("Checking subscriptions…")`
  is set; if the fetch succeeds with `items.is_empty()`, the task sends
  `AppEvent::StatusMessage("None of your subscribed channels are live right
  now.")`. No later event clears `app.loading`; the loading overlay/spinner
  remains on screen indefinitely (until another action triggers a result/error
  that clears it). The status message is also hidden behind the loading popup.
- **`DownloadStarted`** also uses `set_info` and leaves loading untouched; if a
  download is started while loading is set (possible because loading is not
  modal), the overlay persists.
- **Single global loading string:** two concurrent requests overwrite each
  other's message; the first completion sets `loading=None` even though the
  second is still running; then any error/result clears it again. Double-Enter
  on menus/search (key repeat or fast typing) spawns duplicate tasks; both
  results push screens.
- **Message priority is last-writer-wins:** `set_info`, `set_success`,
  `set_error` all replace `app.message` with no queue/priority. A background
  download completion (`StatusMessage`) can overwrite a playback error or
  “Update available” info; a background chat error sets the status bar red
  and wipes `loading`. Any key clears non-error messages (`events/mod.rs:404-406`),
  so a completion message can vanish on the next navigation key; errors are
  sticky until overwritten (no explicit dismiss, no history/detail).
- **Spinner animation uses `SystemTime`** (`ui/mod.rs:519-522`) rather than a
  monotonic instant, so wall-clock jumps change the spinner phase; minor.
- **Loading overlay does not truncate/wrap** the message (`render_loading`,
  `ui/mod.rs:518-550`): long error/loading strings (yt-dlp stderr, long names)
  are clipped by the 50-column popup with no detail view.

### 4.3 Chat task lifecycle [V]

`src/chat.rs:15-37` spawns an infinite reconnect loop with a cloned
`UnboundedSender<AppEvent>`. `AppEvent::ChatMessage` carries no channel id
(`src/app.rs:32-38`). Call sites (`actions.rs:782-813`) spawn a task when Open
Chat / Watch + Chat is selected, but **nothing stores or aborts it**; pressing
Esc/q in `chat_screen::handle_chat` only pops the screen (`events/chat_screen.rs:4-9`).
Consequences:

1. Leaving chat never stops the TCP/IRC task; it reconnects forever with
   exponential backoff (1→30 s) as long as vidi runs.
2. Reopening chat (same or different channel) spawns a second task. Both tasks
   push into the same channel; old channel A's `ChatMessage`/`ChatConnected`
   are applied to channel B's `ChatScreen` because the handler checks only
   `if let Screen::TwitchChat(ref mut cs)`.
3. Old `ChatError` fires `app.set_error` on arbitrary screens and clears
   `app.loading` for unrelated requests.
4. During long playback or editor suspension, old chat messages accumulate in
   the unbounded `app.rx` channel (memory growth / burst on return).
5. `ChatError` on every reconnect failure can spam the status bar indefinitely.
6. `spawn_chat_task` holds `tx`; when the chat screen is gone, the only way it
   stops is when `App` (and `tx`) is dropped at process exit.

Proposal: `ChatSession { channel, abort: JoinHandle/AbortHandle, generation }`
stored in App/ChatScreen; abort on pop/replace/drop; include channel/generation
in events and ignore mismatches; use bounded channel/coalescing for messages
and cap message count at ingestion (already capped at 1000 only when screen is
current); don't send global errors for chat failures — keep status inside chat
screen.

### 4.4 Preview and background task accumulation [V]

- `trigger_preview_for_selected` (`preview.rs:5-47`) runs on every selection
  move/filter keystroke and spawns a task per uncached key. Each `fetch_thumbnail`
  tries up to 4 URL candidates sequentially, each with the shared 20 s HTTP
  timeout (`preview.rs:320-389`); result events carry only `video_id` and update
  `preview_cache` even if the user scrolled far away. Rapid scrolling through
  100s of items (key repeat / PageDown) can leave many concurrent image tasks
  and downloads (shared pooled client limits connections but tasks/queues
  accumulate); no cancellation when selection changes or screen pops.
- Image decode/PNG encode in `download_image` runs on a tokio worker (not
  `spawn_blocking`); many previews can starve other async tasks (direct stream
  resolution, proxy) on small worker pools.
- `PreviewFailed` sets a 60 s retry backoff; revisiting later retries; fine.
- Downloads (`actions.rs:443-591`, `list.rs:302-380`, `actions.rs:887-925`):
  each action spawns a task; there is no registry/cancel on quit; tokio runtime
  shutdown drops futures but does not kill spawned `tokio::process::Child`
  (`kill_on_drop` default false) — `yt-dlp`/`ffmpeg` can continue writing after
  vidi exits (orphan processes/partial files). Multiple concurrent downloads
  write statuses into one global message with arbitrary ordering.
- `main.rs:105-118` spawns a 30-minute pruner via `tokio::time::interval`
  (first tick immediate) using `spawn_blocking`; `prune_thumbnail_cache(&dir)`
  is correct, but `player::prune_stale_mpv_files(&dir)` is passed
  `youtube_preview_cache_dir()` while `player::log_path()`/`progress::socket_path()`
  put `mpv-*.log/.sock` in the parent `youtube_cache_dir()` (`src/config.rs:253-285`,
  `src/player.rs:930-969`). Synthetic check `/tmp/opencode/tui/prune_check.py`
  seeded stale 48 h files in both directories: root `mpv-1-1.log` and `.sock`
  **survived**, while `preview_images/mpv-2-2.log` was pruned; `.chapters` was
  never matched in either directory. So stale mpv logs/sockets/chapters
  accumulate forever in the real cache directory on crashes/kills.
- `progress::socket_path()` uses pid + `SystemTime` subsec_nanos only
  (`progress.rs:82-88`); rapid calls could theoretically collide if clock
  resolution is coarse [ ? depends on platform; current Linux ns clock likely
  distinct, but an atomic counter is cheap]. `log_path` uses as_nanos; same
  consideration.

### 4.5 Progress/IPC races beyond doc 09 §1.5 [V]

- `spawn_ipc_session` (`progress.rs:134-230`) starts with
  `PlaybackState { connected: false, position: None, .. }`. `now_playing_lines`
  (`player.rs:242-250`) only shows “Buffering…” when
  `state.connected && state.position.is_none()`; with initial
  `connected == false` it renders **“▶ NOW PLAYING”** even though no IPC
  connection exists yet and position is unknown. If mpv never creates the IPC
  socket (wrong player, socket path issue, permission), the task retries for
  `30 * 500 ms = 15 s`, then sets `finished=true` and removes the socket;
  during all that time the UI says NOW PLAYING and footer advertises controls
  (`has_ipc = true`), but commands sent to `cmd_tx` are dropped because the
  receiver task exited after failure. `q` still works via `quit_at` timeout;
  space/seek/volume silently do nothing with no feedback.
- `launch_player_status_watched` spawns the IPC task (`player.rs:617`) but
  never aborts it on early error/spawn failure; `attempt_watch*` also spawns
  `progress::track` before launch (`actions.rs:40-44, 110-115`). On spawn
  failure the tracker runs ~16 s (15 s connect timeout + 2 s poll) before
  exiting. On retry, old and new trackers/sessions exist concurrently; old
  tracker can write a stale position for the same video after a newer attempt
  has progressed (doc 09 notes stale writes; add attempt/generation token so
  only the current attempt may write).
- Double IPC client per playback (doc 09 §1.5): both sessions poll every
  ~800 ms (inner 400 ms reply deadline + outer 400 ms sleep, `progress.rs:165-218`)
  and both unlink the same socket; a session exiting can remove a socket that
  was recreated by a new playback only if paths collided (rare). More
  importantly two tasks per track + two poll request streams double wakeups
  and race `remove_file`.
- `progress::update_entry` from `track` every 2 s does synchronous
  read/modify/write of `watch_progress.json`; slow disk blocks a runtime worker
  and concurrent `resume_position` from the main task can read partial writes
  (`save_progress` uses `std::fs::write`, not atomic rename+fsync). Multi-instance
  races already noted in doc 09; add atomic temp+rename and spawn_blocking or
  async fs.
- `PLAYBACK_STOPPED` is a process-global `AtomicBool` (`player.rs:19`), reset
  only by `watch_videos_sequence` (`actions.rs:373-375`). It is not scoped to a
  playback controller; a future concurrent/secondary player action could
  observe another playback's stop. With a `PlaybackSession` per watch a
  cancellation token replaces this global.
- `while_buffering` always uses `title` for top panel and constructs a
  synthetic `PlaybackState { connected: true, position: None }`; it ignores
  terminal events (see §3.1) and on return doesn't restore any terminal state
  other than `Show` cursor. Frame redraw only touches changed lines and
  does `Clear(ClearType::All)` on size change, but leaves cursor hidden on
  panic/error paths because no RAII guard (`player.rs:368-415`).

---

## 5. Player / external process lifecycle

### 5.1 Animated player (`launch_player_status_watched` / `run_now_playing`) [V]

`src/player.rs:571-626`, `:461-561`:

- **Child is `std::process::Command` with `process_group(0)` on Unix**
  (`player.rs:586-594`). Good for quit signaling, but:
  - `run_now_playing` returns `Err` on `child.try_wait()?`, `execute!(...)?`, or
    `event::poll()?`/`event::read()?` without killing/reaping the child or
    signaling its process group. Caller `launch_player_status_watched` clears
    `Show` and sets `TUI_SUSPENDED`, then propagates the error; `attempt_watch*`
    may break/fallback; the mpv child can remain running in its own process
    group, still holding the proxy connection (dropped by `attempt_watch_direct`
    after return -> proxy tasks abort, mpv sees stream failure/exit eventually
    or plays cached content), and `progress::track` remains until connect
    timeout/socket close.
  - On `PlaybackCommand::Quit`, quit timeout waits 2 s before TERM and 4 s
    before KILL (`player.rs:470-490, 544-550`). Repeated `q` presses do not
    escalate or shorten; if IPC is unavailable, user waits 2 s minimum.
  - `signal_group`/`signal_pid` spawn `/bin/kill` synchronously
    (`std::process::Command`, `player.rs:418-459`) from the async loop; usually
    fast, but it is another sync wait/process spawn on the main task and
    depends on `kill` being present; using `libc::kill`/`nix` avoids it.
  - `watch_done` watcher task (`player.rs:600-616`) signals only once with
    `signal_group_pid(pid, "-TERM")` and does not escalate to KILL, unlike
    quit path; mpv ignoring TERM can hang startup-failure handling until user
    quits or process exits. Also `watch_done` is only set after
    `run_now_playing` returns; if `run_now_playing` errors, done is set and
    watcher stops, but child remains as above.
  - `run_now_playing` uses `std::process::Child::try_wait` and blocking
    `crossterm::event::poll` inside an async fn; acceptable only because it is
    the sole main task, but it blocks tokio runtime worker and makes unit
    testing impossible without injecting a terminal/child fake. `std::process`
    Child is not `kill_on_drop`.
  - `PLAYBACK_STOPPED` set only on Quit key; if child exits via its own window
    close/crash, sequence continues as expected unless error.
- **Startup log watcher** (`watch_startup_log`, `player.rs:681-735`) polls the
  log file every 50 ms until it exists and reads to EOF then sleeps 100 ms;
  `done` checked between reads. It can continue reading a huge log until
  Healthy/failure/timeout 20 s; `watch_done` is **not** set to true on natural
  completion? `watch_startup_log` returns false/true; task ends; done only used
  to cancel early on run end. Fine. But `watch_startup_log` swallows I/O errors
  (returns false) and does not distinguish file removed/replaced; mpv log
  rotation not relevant. Startup failure detection is string-based (doc 09
  §1.6); note it reads the log concurrently with mpv writing; line buffering
  works, last partial line not processed until newline; truncated max 16 KiB
  handled.
- **`attempt_watch*` log handling**: after player exits, reads the entire log
  with `tokio::fs::read_to_string` then removes it (`actions.rs:48-49, 122-123`).
  On long playback default mpv info logging can create a large file; read
  duplicates memory and may block runtime worker (async fs uses blocking pool
  but allocates whole string); if `run_now_playing` returns Err via `status?`
  in `attempt_watch_direct` at line 124, log/chapters cleanup runs before
  `status?`? Check order: drop(proxy), remove chapters, read log, remove log,
  status? -> cleanup occurs even on error, good; `attempt_watch` does
  `status?` then reads/removes log (line 47 then 48): if `launch_player` returns
  Err (spawn failure/terminal error), `attempt_watch` returns early **without
  removing the log**, leaving `mpv-*.log` (never pruned due wrong-dir bug).
  Same if `launch_player` future panics.
- **Watcher non-animated** (`launch_external_status_watched`, `player.rs:41-101`):
  - Uses `tokio::process::Command` without `process_group(0)`; startup failure
    signal sends TERM to parent PID only (`signal_pid`), and if it doesn't exit
    in 2 s calls `child.start_kill()` (parent PID only). If command is
    `streamlink` wrapping `mpv` or a wrapper script launching a player child,
    killing the parent can leave the real player running (doc 09 §1.5 notes this;
    new detail: watcher has no KILL escalation on the child if TERM is ignored
    in the `launch_external_status_watched` path — it does `start_kill` after
    2 s timeout, actually this path does have `start_kill` after timeout, see
    lines 61-81; the animated watcher lacks escalation). Still group needed.
  - It disables raw mode and leaves alternate screen, but does **not**
    disable/re-enable mouse capture and does **not** show cursor before launching
    the editor/player. Verified in PTY (`editor_mouse_check.py`,
    `editor_cursor2.py`): sequence before editor is `...\x1b[?25l\x1b[?1049l`
    with no `\x1b[?25h`; initial `\x1b[?1000h`/`1002h`/`1006h` remains enabled
    across the editor; after editor returns there is no re-enable sequence.
    Editors expecting a visible cursor (nano/vim/helix without their own
    cursor-show) get an invisible cursor; mouse events are sent to the editor
    as escape sequences unless it disables them, and if the editor resets mouse
    mode on exit vidi's wheel scrolling silently stops for the rest of the
    session.
  - TUI is not redrawn while external child runs; `TUI_SUSPENDED` is set only
    after the child exits (`player.rs:98`), so if the child exits and
    `enable_raw_mode()?` or `EnterAlternateScreen?` fails, propagation with
    `let _ = launch_external` leaves vidi running with raw mode off and terminal
    not in alt screen, while `TUI_SUSPENDED` is never set. `disable_raw_mode()?`
    failing after partially toggling also leaves inconsistent state.
  - `launch_external` swallows child error in callers: `Edit Config`
    (`menus.rs:196-200`) ignores error and reloads old config; Update install
    (`list.rs:879-881`) handles error; Misc editors (`list.rs:794-801`),
    Twitch/Kick/PeerTube Edit Subs (`menus.rs:371-375, 479-483, 627-630`)
    ignore errors; if editor missing, nothing is shown.
  - Ctrl-C/SIGINT while external child runs: raw mode is disabled, so terminal
    sends SIGINT to the foreground process group containing vidi and child;
    vidi's default SIGINT handler terminates immediately with no restore needed
    for raw/alt (already disabled/left), but `TUI_SUSPENDED` not set (process
    exits anyway), child may or may not die depending on its handler, and any
    download tasks are orphaned. If vidi is resumed from SIGTSTP while TUI is
    active raw/alt mode remains; there is no SIGTSTP/SIGCONT handling [V code,
    ? terminal behavior].
- **External SIGTERM/SIGINT during TUI/playback** (synthetic verified):
  - `pty_lifecycle.py`: launch vidi in a PTY, wait for UI, send `SIGTERM`.
    Output contained `\x1b[?1049h` and `\x1b[?25l` initially, no
    `\x1b[?1049l`, no `\x1b[?25h`, no mouse-off sequences after kill.
  - `termios_after_sigterm.py`: `termios` on the PTY after `SIGINT` still had
    `ICANON=false`, `ECHO=false`, `ISIG=false` (raw mode left enabled). Note
    keyboard Ctrl-C in raw mode arrives as byte 0x03 and is handled by
    `handle_key` (verified `pty_input.py`: graceful `\x1b[?1049l` +
    `\x1b[?25h`), but `kill -INT`, `timeout`, systemd stop, SIGHUP, SIGTERM,
    crash, or a panic hook that misses are not covered.
  - If SIGTERM hits while animated mpv is running, mpv is in its own process
    group (`process_group(0)`) and is not signaled; vidi dies, proxy task dies
    with runtime, mpv can keep playing buffered audio / retrying, and the
    process remains orphan. `progress::track`/socket files remain until OS
    cleanup (socket file on disk stays forever due wrong-dir prune and no
    parent cleanup).

### 5.2 Detached / background child processes [V]

- `open_url_in_browser` (`events/mod.rs:550-565`) spawns `xdg-open` with
  inherited stdin/stdout/stderr and `.spawn().ok()` without waiting/reaping or
  redirecting stdio. `xdg-open`/browser stderr/stdout can print into the
  alternate screen and corrupt the TUI until next redraw; if the browser
  launcher stays alive, dropping tokio `Child` leaves reaping to runtime orphan
  handling, not killed. `twitch_vod_actions` uses a direct
  `tokio::process::Command::new("xdg-open").arg(&url).spawn().ok()` with the
  same issue (`actions.rs:905-910`).
- `spawn_detached` (`player.rs:762-773`) redirects all stdio to null, good, but
  does not set a new process group/session; quitting vidi leaves detached
  streamlink/mpv running by design (`DISOWN_STREAMING_PROCESS`), but a crash
  cleanup cannot find them. `Watch Stream` detached errors are `.ok()` ignored
  (silent if streamlink/mpv missing).
- `run_background` (`player.rs:775-789`) spawns yt-dlp/ffmpeg with null output
  and awaits status with no timeout/cancellation; on vidi quit, tokio drops the
  future without killing the child (no `.kill_on_drop(true)`), so orphan
  downloads continue in the background. Starting another download while one is
  running is allowed; no concurrency cap (doc 08 covers batch orchestration).
- `launch_external_status_watched` child (editor/player) inherits stdio and
  process group; not `kill_on_drop`. If vidi panics/SIGTERM while editor open,
  editor may survive while vidi's cleanup left terminal cooked, then shell
  prompt overlaps? Usually terminal foreground process group keeps editor; after
  it exits shell is okay, but raw/alt transitions from panicking vidi may
  corrupt.

---

## 6. Error-reporting UX audit [V]

- **Silent playback launch failures outside `watch_video`:**
  - `watch_live_stream` (`actions.rs:263`), `watch_kick_stream` (`:281`),
    `watch_kick_vod` (`:308`), Twitch VOD Watch (`:880`), non-animated Play All
    (`:438`), non-animated Queue (`list.rs:843`), Twitch VOD list shortcut
    (`list.rs:302`), detached streams (`:255, :273`) all do
    `let _ = player::launch_player(...).await` or `spawn_detached(...).ok()`.
    A missing/non-executable player, permission error, or terminal error shows
    **no message**; the user returns to the previous screen with no clue.
  - `Watch VOD` in `handle_twitch_vod_actions` also has a copy-paste path where
    Watch builds args and ignores spawn error (`:850-881`).
- **`watch_video` attempt errors** are swallowed (`let Ok(...) else { break; }`,
  `actions.rs:160, 186`) and both failing can produce no message (doc 09 §1.1
  already reports this; the event-loop angle is that `attempt_watch_direct`
  also loses cleanup/log file on early error as in §5.1).
- **Status overwritten / hidden:**
  - `StatusMessage` can overwrite an error; `DownloadStarted` can overwrite
    info; `UpdateAvailable` can overwrite errors with info and push a screen.
  - Loading popup covers status bar while stuck (Live Now empty case).
  - Background `ChatError` replaces status bar and clears loading; old chat
    task failures keep popping errors on unrelated screens.
  - `handle_key` clears non-error status on any key, so completion messages are
    easy to miss; errors cannot be dismissed except by overwriting.
- **No progress/feedback for long operations:** `watch_live_stream` Twitch VOD
  lookup, `watch_kick_vod` yt-dlp resolve, direct proxy setup/SponsorBlock,
  `Download`/`Download All` (only start/end status), editor launch errors,
  search history writes (`.ok()`), save/save playlist errors (`.ok()` in
  `video_action_execute` Save/UnSave/Save Playlist `actions.rs:594-613`),
  clipboard failure shows only if no helper found (child write/wait errors
  ignored: `stdin.write_all(text).ok(); child.wait().ok(); return Ok(())` at
  `events/mod.rs:540-546` — if helper exits nonzero or pipe fails, UI reports
  “Copied: …” anyway!). Concrete bug: `copy_to_clipboard` returns `Ok(())`
  after spawning any candidate even if write/wait failed; only no-candidate
  errors. Should check child status and write errors, and not block the loop.
- **Long/raw error text** is truncated only by terminal width; `set_error` does
  not store details or offer scroll/copy; doc 09 §1.6 notes signed URL
  exposure and summary gaps; add a structured error type/classification and
  redaction at the display boundary.

---

## 7. Proposed architecture and concrete fixes [P]

### 7.1 P0 — Terminal/session RAII, signals, panic safety

1. Introduce a `TerminalSession` guard in `main` created before `enable_raw_mode`,
   with `Drop` performing best-effort cleanup in reverse order:
   `show_cursor`, `DisableMouseCapture`, `LeaveAlternateScreen`,
   `disable_raw_mode`, kill any active player child/group. Track booleans for
   each successfully entered mode so partial setup failure restores only what
   was applied, and never use `?` between entering a mode and recording it in
   the guard.
2. Install `tokio::signal` handlers (Unix `SIGTERM`, `SIGHUP`, `SIGINT`,
   `SIGQUIT`, optionally `SIGTSTP`/`SIGCONT`) in `run_app` using
   `tokio::select!` or a dedicated task that sets a cancellation token/quit
   flag; on quit abort active playback via a `PlaybackController` (kill process
   group, reap), abort downloads/chat/preview tasks, then return normally so the
   guard drops. Keep keyboard Ctrl-C handling in raw mode as is. For SIGTSTP:
   leave raw/alt, restore cursor/mouse, then raise default SIGTSTP; on SIGCONT
   re-enter and clear/redraw.
3. Fix the panic hook: either only restore on the main thread and terminate
   cleanly (poisoned app should not continue with raw mode off), or use a
   process-wide cleanup function called from a main-thread panic hook + guard
   drop; always `show_cursor` and disable mouse; signal/kill active player
   group; avoid background task panics tearing down the live TUI (log them and
   mark task failed; optionally configure a task-level catch or abort the app).
   Add a test simulating panic on a worker thread asserting terminal state
   isn't half-toggled while main loop still owns it.
4. `launch_external_status_watched` should use an RAII `SuspendGuard` around the
   whole child lifetime: leave alternate screen, disable raw, show cursor,
   disable mouse capture **before** spawn; on exit (success, Err, or panic)
   re-enter alternate screen, re-enable raw, re-enable mouse capture, clear
   screen; set `TUI_SUSPENDED` before/after in the right order so the outer loop
   resets ratatui. Propagate errors to callers but callers must display them
   (or guard handles restore and error is shown via status). Add PTY test for
   cursor/mouse sequences around editor.
5. Check `stdin().is_terminal() && stdout().is_terminal()` early; avoid writing
   default config files before validation; make dependency checks bounded
   (timeout on `yt-dlp --version`) and async/after entering UI or purely
   non-blocking with a short timeout; sleep warning only when interactive.

### 7.2 P0 — Unified event loop, cancellation tokens, request identity

1. Model input as an event source feeding a `tokio::sync::mpsc` (bounded or
   `select!` directly on `crossterm::event::EventStream` with the `event-stream`
   feature, or a blocking reader task using `spawn_blocking` + wake channel).
   Define `UiEvent { Key(KeyEvent), Mouse(MouseEvent), Resize(u16,u16),
   Tick(Instant), App(AppEvent), Signal(...) }` and a single loop:

   ```rust
   loop {
       if app.needs_redraw() || app.animating() { draw(...)?; }
       let timeout = app.next_animation_deadline(); // None for static screens
       tokio::select! {
           ev = input.next() => handle_input(ev),
           ev = app.rx.recv() => apply_app_event(ev),
           _ = sleep_until_or_pending(timeout) => {},
           sig = signals.next() => handle_signal(sig),
       }
   }
   ```

   Redraw on demand (state dirty after any event; animation ticker only while
   splash/loading/now-playing animation/buffering is visible). This removes the
   unconditional 10 fps idle draws/wakeups, eliminates the 100 ms AppEvent
   latency, and lets Escape/cancel be handled during buffering/proxy setup
   without a frame loop running inside `while_buffering` (replace
   `while_buffering` with a state in `App`/playback controller and a spinner
   tick).
2. Make cancellation explicit: each screen request gets a `RequestId` +
   `CancellationToken` (or `AbortHandle`) stored in `App.pending`; events carry
   `request_id` and the originating screen key/generation. On result: if the
   request is no longer current (screen changed/popped/superseded), either
   ignore silently or store in a cache but **do not push a screen, clear
   loading, or set an error on the new screen**. Cancel the task on screen pop
   or new request in the same slot (search/feed/channel tab/preview/chat).
   Add request ids to `ChatMessage`/`ChatConnected`/`ChatError` (or channel id +
   generation) and abort chat task when leaving/replacing chat and on quit.
3. Replace `app.loading: Option<String>` with a small state machine:
   `pending: HashMap<RequestId, PendingKind>`, `active_loading_ids`, or at
   minimum a token `loading: Option<LoadingState { token, label }>` where only
   the matching token clears; status messages carry source/priority and never
   silently hide a loading overlay/error. `StatusMessage` should clear the
   matching loading request; derive loading from remaining pending requests.
   Keep a message queue/priority (Error sticky until dismissed/replaced by
   explicit action; background info/success into a transient toast area or
   queue; don't let background tasks overwrite foreground errors). Add an
   explicit dismiss/detail view and redaction of URL query strings.
4. Replace destructive `loading_just_cleared`/`draw_slow` event draining with a
   policy: never discard keys/Resize/Ctrl-C. If stale queued keys after player
   return are a concern, tag input with a generation/epoch at entry to
   buffering/player and only drop events from the **pre-playback** epoch, while
   preserving Esc/Ctrl-C/resize; handle keys during buffering as cancel/ignore
   rather than replaying them as player commands. Flush/ignore keys typed into
   an external terminal by the child? In raw mode vidi owns the queue; during
   player start decide explicitly whether queued keys belong to vidi or mpv.
5. Bounded events/coalescing: use a bounded channel for `AppEvent` with
   explicit policy (chat: coalesce/drop oldest per channel, keep only current
   channel, cap per-frame drain; preview: coalesce by key/drop stale; status:
   coalesce). Keep a hard cap on pending event count and drop/log with a
   structured warning rather than unbounded memory during long playback.

### 7.3 P1 — Input semantics and text/width

- Filter `KeyEventKind`: accept `Press`/`Repeat` in TUI; ignore `Release`
  (or configure crossterm consistently). Document whether repeat triggers
  destructive actions; debounce/guard playback/download launches with a
  `launch_in_flight` flag or require key-up.
- Move Ctrl-C handling before `apply_keybindings` (preserve Ctrl modifier in
  binding matching; never map Ctrl-C to another key). In text inputs handle
  Ctrl-U/Ctrl-W/Ctrl-A/Ctrl-E/Ctrl-K and ignore other Ctrl/Alt chars unless
  intentionally supported; handle mouse scroll only where meaningful; don't
  pass synthetic keys through help-dismissal.
- Use `unicode-width` (`UnicodeWidthStr`) for display truncation/padding in
  lists, titlebar, preview labels, now-playing panel/footer, chat wrapping,
  quality/action menus; use grapheme-aware editing (`unicode-segmentation`) or
  at least cluster-aware Backspace/delete for input/filter. Add horizontal
  scrolling or wrapping for search/filter input and show cursor position.
- Handle `Event::Resize` explicitly (invalidate cached preview layout/kitty
  image, redraw immediately) and remove reliance on 100 ms timeout; test
  shrinking/growing, wide chars at edges, tiny terminals (`0x0`, 1x1, height <
  panel min), NO_COLOR.

### 7.4 P1 — Remove blocking from the loop

- Wrap `StreamProxy::start` + SponsorBlock fetch inside the cancellable
  buffering phase, and probe video/audio sources concurrently with a total
  timeout; poll cancellation while waiting; or perform proxy probing in a
  spawned task with progress/error event and let the buffering state redraw and
  accept Esc/q. Provide an explicit “preparing stream…” phase distinct from
  resolving.
- Add total timeouts to Twitch/Kick/PeerTube HTTP clients (share static
  clients like `innertube::http_client` rather than `Client::new()` per call);
  await `fetch_current_vod` under the same buffering/cancelable state;
  `watch_kick_vod` resolve inside buffering with cancellation (abort/kill
  yt-dlp child on cancel via `kill_on_drop(true)` + process group).
- Make clipboard copy non-blocking: `tokio::process::Command` with stdin/stdout
  null, `kill_on_drop`, spawn a short task that reports success/failure by
  `AppEvent`/status token; check child status; do not `wait()` on main task.
  Replace `date +%z` spawn with pure local-time calculation (libc/time crate
  or parse `/etc/localtime` offset once) or compute timestamp off-loop.
- Use `spawn_blocking`/`tokio::fs` for config/progress/cache/thumbnail file
  I/O and image decode/encode; move `progress` persistence to a dedicated
  worker with atomic write+rename and generation checks; avoid reading entire
  huge mpv logs on main task (stream/tail bounded last N KiB or parse during
  watch; truncate logs periodically / set mpv log level).
- `while_buffering`/now-playing/loading rendering should only render on timer
  tick/dirty; reuse buffers (`Vec<String>` with capacity) and avoid ANSI
  regeneration for unchanged lines; batch frame output with `queue!` + one
  flush; compare cells/diff instead of full ANSI strings.

### 7.5 P1 — Player/child lifecycle

- Create a single `PlaybackController`/`PlaybackSession` per watch owning:
  child process group, proxy (`StreamProxy` + abort all handler tasks; doc 09
  notes connection handlers outlive abort), startup watcher task, single IPC
  client, progress tracker, log/chapters temp files. Drop implementation is
  idempotent and kills process group (TERM then KILL timeout), awaits/reaps
  child (`try_wait`/`wait` with timeout), aborts watcher/tracker/IPC, removes
  socket/log/chapters via RAII guard. On any `?` in `run_now_playing` or
  `launch_player_status_watched`, drop the controller (guard) before returning.
- Use one IPC client; expose commands/state through it to both animation and
  progress tracking (no second `spawn_ipc_session`). Add generation id so only
  the current attempt writes progress; abort IPC task on child exit/spawn fail;
  delete socket once in controller Drop; prefer abstract Unix namespace socket
  or unique atomic counter + cleanup.
- Set `kill_on_drop(true)` and `process_group(0)` for every spawned player,
  editor, downloader, browser/launcher, chat/yt-dlp child; wait/reap on child
  exit; maintain a registry for shutdown (signals/panic) to kill groups. For
  `spawn_detached` intentionally leave detached but set process group and
  ensure stdio null; for `open_url_in_browser` redirect stdio null and
  `kill_on_drop(true)`/reap in background.
- Startup watcher: signal whole group, escalate TERM→KILL with timeout; don't
  declare Healthy before required audio (doc 09); bound log watcher cancellation
  cleanly on controller drop.
- `PLAYER` configured command consistency (doc 09); report launch errors in
  every caller via shared `report_playback_error(app, ...)`.
- Fix prune: call `prune_stale_mpv_files(&youtube_cache_dir())` (or pass both
  dirs), match `mpv-*.log`, `mpv-*.sock`, `mpv-*.chapters`, and any future temp
  naming; add temp-file RAII and periodic cleanup; test wrong-dir regression.
- Progress: make update_entry async/atomic; add attempt token; flush final
  position on controller drop/exit (from IPC snapshot or last poll), avoid
  stale tracker writes; cap JSON etc (doc 09 multi-instance).

### 7.6 P1 — Chat / preview / background tasks

- Chat: `ChatSession` with abort handle and generation/channel; abort on screen
  pop/replace/quit; carry channel+generation in events; bounded/coalesced
  delivery (keep latest N or batch), cap processing per frame; errors stay in
  chat screen, not global status/loading.
- Preview: debounce selection-triggered fetches (e.g. 50-100 ms or only after
  idle), cancel in-flight fetch when selection moves far away/away from screen,
  cap concurrent fetches via Semaphore, process image decode/encode under
  `spawn_blocking`, cache decoded PNG bytes/kitty payload per key/selection to
  avoid re-read/re-encode on every render/scroll, make cache writes atomic, and
  handle screen size changes by re-emitting only if still selected. Bound
  `preview_cache` size (remove old failed/ready entries or LRU) — currently
  grows with every visited video id for process lifetime.
- Downloads/update: download registry with cancel/abort and bounded concurrency;
  coalesce progress; keep per-download error/status rather than one global
  message; shutdown kills children.

### 7.7 P2 — Rendering performance

- Remove `Screen` cloning from `render_content`: split `App` into renderable
  state and mutable caches, or match `app.current_screen()` immutably and only
  take `&mut` for the fields that need updating (`list_visible_rows`,
  `preview_thumb_area`, `kitty_displayed`), e.g. use `std::mem::take` only for
  the preview cache or interior mutability/RefCell for render-only scratch.
- Precompute/filtered list cache in `ListScreen` keyed by `filter` (rebuild on
  filter change instead of twice per frame), store displayed rows; avoid
  lowercasing all titles every frame. Render only visible rows and preview
  metadata for selected item.
- Cache chat lines per message/width or only wrap visible tail; cap message
  rendering work; reuse buffers.
- Draw on dirty/animation only; skip terminal draw when no state changed and no
  animation tick; avoid ratatui hide-cursor/reset emissions when unchanged (or
  accept at animation rate only). Add an idle CPU/write regression check.

---

## 8. Testability plan [P]

### 8.1 Refactor seams needed

- Pure reducer: extract `App::apply_event(&mut self, UiEvent)` and
  `handle_key` state transitions separate from I/O; make player/editor/chat/
  network operations async trait methods (`PlayerLauncher`, `ChatTransport`,
  `PreviewFetcher`, `Clock`, `TerminalOps`) or inject a `TaskRunner`/command
  factory into `App` for tests. Keep real implementations default.
- `run_app` generic over `EventSource` (`next_event` async), `Renderer`
  (`draw(&mut App) -> Duration`), and `SignalSource`; tests drive a fake clock
  (`tokio::time::pause` with `test-util`, or inject `Instant`/timer) and
  `TestBackend` terminal. `while_buffering` should be a state in `App` or
  accept a cancellation future + key source rather than owning stdout/event.
- Terminal guard testable with a fake `TerminalModes { raw, alt, mouse,
  cursor }` state object; PTY integration tests spawn the real binary with
  stub PATH and a temp `HOME`/`XDG_*` (pattern in `/tmp/opencode/tui/`).
- Local fake servers: bind `127.0.0.1` TCP/HTTP listeners for PeerTube/IRC/
  Proxy/SponsorBlock tests; never hit real YouTube in unit/integration tests.
  (Streaming proxy tests already exist/doc 06; extend with timing/cancel.)

### 8.2 Concrete unit tests

1. `apply_event_stale_result_ignored`: start request A with request id/screen
   token, navigate to screen B, deliver A result; assert B unchanged, no push,
   loading token B intact, no message overwrite. Same for stale `Error`,
   `ChatError`, `ChannelTabMoreResults`, `SubFeedRefreshed`.
2. `status_message_clears_matching_loading`: set loading token for Live Now,
   deliver empty StatusMessage with token; assert `loading.is_none()` and info
   shown; unrelated request loading remains. Deliver stale StatusMessage token
   ignored.
3. `concurrent_loading_owners`: two pending requests, first result clears only
   its token; spinner remains until second; loading text reflects active set.
4. `drain_policy_preserves_ctrl_c_and_resize`: feed fake input queue with
   Ctrl-C/q/resize during simulated slow draw/loading clear; assert keys are
   handled/cancel appropriately, never silently discarded.
5. `buffering_cancel_returns_distinct_result`: drive cancellable buffering with
   a pending future and Esc/q/Ctrl-C events; assert future dropped, result
   `Cancelled`, no playback launch/fallback, cursor restored, and queued keys
   are not replayed to `run_now_playing` (test via fake key source).
6. `key_event_kinds_and_modifiers`: Release ignored, Repeat accepted/ignored
   per action policy; Ctrl-C not remapped by `KEY_QUIT: c`; Ctrl-U/W in search
   input edits not inserts; SearchInput ws filter parity.
7. `wide_char_truncation`: table tests for CJK/emoji/combining strings across
   `truncate`, `truncate_str`, now-playing row/footer, chat wrap, preview labels;
   assert `UnicodeWidthStr::width(line_without_ansi) <= width` for all widths
   (1..80). Test grapheme Backspace (`e\u{301}`, ZWJ emoji).
8. `chat_session_aborted_and_channel_scoped`: fake chat transport emits messages
   for channel A; pop/replace chat with B; assert A task stopped and A events
   ignored; reopening chat doesn't leave two tasks; read error doesn't set
   global error/clear loading. Test bounded queue max/coalescing.
9. `terminal_guard_restores_all_modes_on_err_and_drop`: fake modes, simulate
   partial setup failure at each step and panic unwind; assert reverse cleanup,
   cursor shown, mouse off, raw off, alt left; panic hook worker-thread test.
10. `suspend_guard_editor`: fake terminal asserts Show + mouse-off before child
    spawn, raw/alt/mouse restore after, including child spawn Err and restore
    error; no `TUI_SUSPENDED` ordering bug.
11. `prune_uses_cache_root_and_chapters`: temp dir layout root mpv log/sock/
    chapters + preview_images thumbnails with stale/fresh; call prune APIs;
    assert root mpv files and chapters removed after TTL, previews pruned by
    thumbnail cache; regression for wrong-dir.
12. `single_ipc_owner_and_generation`: fake Unix socket server (tokio
    `UnixListener`) responds to poll requests; one session connects only once;
    commands delivered; disconnect marks state; spawn failure aborts task;
    stale tracker with old generation cannot write progress.
13. `now_playing_state_labels`: initial disconnected state is Buffering/
    Connecting not NOW PLAYING; connected+no position = Buffering; connected+
    position = Playing; paused; IPC failed status hint; test in `player::tests`.
14. `player_error_kills_group_and_reaps`: fake child script ignoring TERM starts
    grandchild writing PID; trigger `run_now_playing` error/Quit; assert process
    group dead, child reaped, temp log/chapters/socket removed. Timeout
    escalation TERM→KILL. Non-animated watcher kills streamlink+child group.
15. `no_orphan_downloads_on_drop`: start fake long-running download child,
    drop controller/runtime; assert child killed (`kill_on_drop`/registry);
    cleanup partial file policy per doc 08.
16. `background_tasks_coalesced_capped`: flood `ChatMessage`/status/preview
    events while main loop blocked (fake), assert channel budget/coalescing and
    bounded memory, no stale-screen side effects.
17. `render_no_screen_clone_and_idle_no_draw`: test render helper takes refs;
    measure `needs_redraw` false when idle and true on event/animation tick;
    with TestBackend assert zero draw calls for static screen over simulated
    seconds; animation draws capped rate.
18. `progress_update_atomic_generation`: concurrent update/resume with temp
    dir injection (fix existing test that writes real cache, doc 09); atomic
    rename; final flush on drop.
19. `non_tty_startup`: spawn binary with stdin/stdout closed/pipe under temp
    env; assert non-zero exit, plain error, no ANSI, no config/cache files
    created, no 2 s sleep when non-interactive.
20. `loading_live_now_empty_clears_spinner`: fake fetch success empty ->
    StatusMessage token clears loading; UI TestBackend no loading popup.

### 8.3 PTY/integration tests (shell/Python/Rust harness)

- **Signal cleanup:** spawn vidi in a PTY with temp HOME; wait for alt-in;
  send SIGTERM, SIGINT, SIGHUP; assert process exits, output contains
  `\x1b[?1049l`, `\x1b[?25h`, mouse-off sequences, and `tcgetattr` on slave has
  original `ICANON|ECHO|ISIG`; repeat while animated stub mpv child is running
  and assert child/group gone and temp files removed. (Existing scripts
  `pty_lifecycle.py`, `termios_after_sigterm.py`, `pty_input.py` are starting
  points.)
- **Editor/player suspend:** stub editor prints marker; assert cursor-show and
  mouse-disable sequences appear before marker, alt-leave before marker, and
  alt-enter/raw/mouse/cursor restore after; failure/missing editor shows error.
  (`editor_cursor2.py`, `editor_mouse_check.py`).
- **Buffering/input:** run with stub/local slow resolver (e.g. local proxy
  probe server delaying 2 s or fake resolver hook in a test build); press Esc/q
  during buffering; assert immediate cancel and no playback command replay;
  press keys during loading/clear and assert none lost except explicitly
  filtered; verify Ctrl-C during slow draw exits gracefully.
- **Idle responsiveness:** run list/menu for N seconds in PTY; assert no output
  / bounded output when static (after dirty-draw optimization), CPU below a
  small threshold, and animation frame rate bounded; test 1000-item list and
  filter typing latency.
- **Chat isolation:** local fake IRC listener; open chat channel A, close,
  open B; assert A connection closed, no A messages in B, one connection at a
  time, errors scoped to chat.
- **Proxy cancellation/freeze:** local HTTP upstream that stalls headers/body;
  start direct watch with fake resolver hook; assert buffering remains animated
  and Esc cancels promptly, no orphan upstream task/socket after exit.

### 8.4 Synthetic artifacts already in `/tmp/opencode/tui/`

- `pty_lifecycle.py` — SIGTERM terminal state (verified missing alt-out,
  cursor-show, mouse-off).
- `termios_after_sigterm.py` — SIGINT leaves raw mode (`ICANON/ECHO/ISIG` all
  false after kill).
- `pty_input.py` — keyboard Ctrl-C byte path restores alt-out + cursor-show.
- `editor_cursor2.py`, `editor_mouse_check.py` — editor inherits hidden cursor
  and active mouse capture; no restore sequences after editor.
- `idle_cpu.py`, `idle_out.py` — idle 10 fps style/cursor escape emission and
  CPU measurement; `list_perf.py` — 1000-item idle ~2.5% CPU.
- `prune_check.py` — confirms `prune_stale_mpv_files` scans `preview_images/`,
  leaving root `mpv-*.log/.sock` and `.chapters` unpruned.
- `nontty.err` — non-TTY raw-mode failure (`os error 6`) before any ANSI.
- Helper configs/stubs under `/tmp/opencode/tui/home*`, `/tmp/opencode/tui/bin`,
  `/tmp/opencode/tui/stub_editor*.sh`.

---

## 9. Open questions / unverified [?]

- Exact behavior of `wl-copy`/`xclip`/`xsel` in this environment when invoked
  by `copy_to_clipboard`: whether `child.wait()` returns immediately on the
  user's versions and whether they daemonize; test with real helper and a
  timeout in a PTY before changing to async copy.
- Terminal behavior of leaving alternate screen with cursor hidden on all
  targets (kitty/ghostty/iTerm2/WezTerm/linux console): confirm hidden cursor
  and mouse capture persist across `EDITOR`/player (synthetic xterm PTY showed
  no restore sequences; real terminals may differ but the sequences are absent
  by code).
- Whether `reqwest::Client::new()` defaults to no timeout on this version's
  features (checked behavior in code/docs says no explicit timeout; controlled
  local blackhole test can confirm hang) and whether shared client's 20 s timeout
  includes JSON body decode for SponsorBlock (verify with local server).
- Terminal key event kinds emitted on the user's terminals/config (whether
  Release/Repeat events are ever delivered without enabling keyboard
  enhancement); current code has no Press filter so safe default is to add
  one, but test matrix should include kitty keyboard protocol.
- Impact of `Clear(ClearType::All)` + direct ANSI writes in `while_buffering`/
  `run_now_playing` on terminals with graphics/scrollback (kitty images may
  persist after clear or overlap ratatui cells; verify with real kitty).
- Whether tokio runtime drop reaps orphaned `tokio::process::Child` in the
  installed tokio version without `kill_on_drop` (process may remain alive;
  test with stub long-running child after vidi exit).
- Actual `yt-dlp`/`ffmpeg` child process groups on user's configured `PLAYER`/
  wrappers; test wrappers that launch mpv as a grandchild.

---

## 10. Touchpoint index

| Area | Code |
|---|---|
| Main loop, startup, panic hook, prune task | `src/main.rs:35-151, 243-291` |
| App state, AppEvent, unbounded channel, filters, truncate | `src/app.rs:9-74, 300-386, 620-627` |
| App event handler, key routing, chrono/date, clipboard, browser | `src/events/mod.rs:14-353, 355-565` |
| Actions: watch direct/fallback, live/vod, downloads, actions | `src/events/actions.rs:20-616, 734-1099` |
| List input/filter, shortcuts, load more, feed, queue | `src/events/list.rs:42-255, 260-395, 398-535, 536-930` |
| Search input & tasks, import/editor | `src/events/search.rs:9-261` |
| Menus, feed fetch spawning | `src/events/menus.rs:13-230, 230-265, 289-673` |
| Chat screen key handler | `src/events/chat_screen.rs:4-37` |
| Chat IRC task (never cancelled) | `src/chat.rs:15-84` |
| Render loop, cloning, loading/status/splash | `src/ui/mod.rs:175-203, 322-445, 518-570` |
| List render filtered_items / preview panel | `src/ui/list.rs:1-480` |
| Chat render all-messages wrap | `src/ui/chat_screen.rs:1-111` |
| Preview fetch tasks/kitty display/prune/cache | `src/preview.rs:5-184, 247-396, 442-560` |
| Player external/animated, IPC, watcher, logs, prune | `src/player.rs:18-104, 186-416, 418-626, 681-789, 889-969` |
| Progress/state/IPC/tracker | `src/progress.rs:20-260` |
| Stream proxy probes/timeouts/lifecycle | `src/stream_proxy.rs:84-245, 406-549` |
| Config dirs/default writes | `src/config.rs:224-285, 578-690` |
| Update notification | `src/update.rs:9-96` |

Doc 09 already covers the direct-playback retry/error semantics (§1.1), Play
All/Queue stop semantics (§1.2), buffering no-cancel/RAII/double-IPC summary
(§1.5), startup watcher/error classification (§1.6), and multi-instance/config
drift (§1.7-1.8). This document is intended to be implemented together with
those fixes: the event/cancellation architecture (§7) addresses both the doc 09
items and the new races above.
