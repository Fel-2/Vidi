use anyhow::{Context, Result};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    },
    execute,
    style::Print,
    terminal::{
        disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen,
        LeaveAlternateScreen,
    },
};
use std::collections::HashSet;
use std::io::stdout;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static TUI_SUSPENDED: AtomicBool = AtomicBool::new(false);
static PLAYBACK_STOPPED: AtomicBool = AtomicBool::new(false);
static ACTIVE_CHILDREN: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

fn active_children() -> &'static Mutex<HashSet<u32>> {
    ACTIVE_CHILDREN.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) struct ActiveChildGuard {
    pid: Option<u32>,
}

impl ActiveChildGuard {
    pub(crate) fn register(pid: Option<u32>) -> Self {
        if let Some(pid) = pid {
            if let Ok(mut guard) = active_children().lock() {
                guard.insert(pid);
            }
        }
        Self { pid }
    }
}

impl Drop for ActiveChildGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            if let Ok(mut guard) = active_children().lock() {
                guard.remove(&pid);
            }
        }
    }
}

#[cfg(unix)]
fn send_signal(pid: i32, sig: i32) {
    if pid > 0 {
        unsafe {
            let _ = kill(pid, sig);
        }
    }
}

pub(crate) fn terminate_active_children() {
    let pids: Vec<u32> = active_children()
        .lock()
        .map(|g| g.iter().copied().collect())
        .unwrap_or_default();
    for pid in &pids {
        #[cfg(unix)]
        {
            let p = *pid as i32;
            send_signal(-p, 15);
            send_signal(p, 15);
        }
    }
    std::thread::sleep(Duration::from_millis(120));
    for pid in &pids {
        #[cfg(unix)]
        {
            let p = *pid as i32;
            send_signal(-p, 9);
            send_signal(p, 9);
        }
    }
}

pub fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(
        stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        MoveTo(0, 0),
        Show
    );
}

fn resume_tui() -> Result<()> {
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    Ok(())
}

struct SuspendedTui;

impl Drop for SuspendedTui {
    fn drop(&mut self) {
        let _ = resume_tui();
        TUI_SUSPENDED.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn append_loopback_no_proxy(value: Option<std::ffi::OsString>) -> String {
    let mut parts: Vec<String> = value
        .unwrap_or_default()
        .to_string_lossy()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for host in ["127.0.0.1", "localhost", "::1"] {
        if !parts.iter().any(|p| p == host) {
            parts.push(host.to_string());
        }
    }
    parts.join(",")
}

pub(crate) fn configure_loopback_no_proxy_std(cmd: &mut std::process::Command) {
    let no_proxy = append_loopback_no_proxy(std::env::var_os("NO_PROXY"));
    let lower = append_loopback_no_proxy(std::env::var_os("no_proxy"));
    cmd.env("NO_PROXY", no_proxy).env("no_proxy", lower);
}

pub(crate) fn configure_loopback_no_proxy_tokio(cmd: &mut tokio::process::Command) {
    let no_proxy = append_loopback_no_proxy(std::env::var_os("NO_PROXY"));
    let lower = append_loopback_no_proxy(std::env::var_os("no_proxy"));
    cmd.env("NO_PROXY", no_proxy).env("no_proxy", lower);
}

pub(crate) fn sanitize_terminal_text(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

pub fn reset_playback_stopped() {
    PLAYBACK_STOPPED.store(false, Ordering::Relaxed);
}

pub fn take_playback_stopped() -> bool {
    PLAYBACK_STOPPED.swap(false, Ordering::Relaxed)
}

pub fn is_playback_stopped() -> bool {
    PLAYBACK_STOPPED.load(Ordering::Relaxed)
}

pub fn mark_playback_stopped() {
    PLAYBACK_STOPPED.store(true, Ordering::Relaxed);
}

pub fn take_tui_suspended() -> bool {
    TUI_SUSPENDED.swap(false, Ordering::Relaxed)
}

pub fn mark_tui_suspended() {
    TUI_SUSPENDED.store(true, Ordering::Relaxed);
}

pub async fn launch_external_status(args: &[&str]) -> Result<std::process::ExitStatus> {
    launch_external_status_watched(args, None).await
}

async fn launch_external_status_watched(
    args: &[&str],
    watch_log: Option<&Path>,
) -> Result<std::process::ExitStatus> {
    if args.is_empty() {
        anyhow::bail!("no command to run");
    }
    disable_raw_mode()?;
    let _guard = SuspendedTui;
    execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture, Show)?;

    let mut cmd = tokio::process::Command::new(args[0]);
    cmd.args(&args[1..]).kill_on_drop(true);
    configure_loopback_no_proxy_tokio(&mut cmd);
    let status = match cmd.spawn() {
        Ok(mut child) => {
            let _child_guard = ActiveChildGuard::register(child.id());
            let status = if let Some(log) = watch_log {
                let done = Arc::new(AtomicBool::new(false));
                let watch = watch_startup_log(log.to_path_buf(), done);
                tokio::pin!(watch);
                let mut watching = true;
                loop {
                    tokio::select! {
                        result = child.wait() => break result,
                        failure = &mut watch, if watching => {
                            watching = false;
                            if failure {
                                if let Some(pid) = child.id() {
                                    if !signal_pid(pid, SIGTERM) {
                                        let _ = child.start_kill();
                                    }
                                }
                                match tokio::time::timeout(
                                    Duration::from_secs(2),
                                    child.wait(),
                                )
                                .await
                                {
                                    Ok(result) => break result,
                                    Err(_) => {
                                        let _ = child.start_kill();
                                        break child.wait().await;
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                child.wait().await
            };
            status.context("failed to run external process")
        }
        Err(e) => Err(e).context("failed to run external process"),
    };

    status
}

pub async fn launch_external(args: &[&str]) -> Result<()> {
    if args.is_empty() {
        return Ok(());
    }
    let status = launch_external_status(args).await?;
    if !status.success() {
        anyhow::bail!("process exited with {status}");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlaybackCommand {
    Ipc(String),
    Quit,
}

fn ipc_json(command: serde_json::Value) -> String {
    serde_json::json!({ "command": command }).to_string()
}

pub fn playback_command(key: &KeyEvent) -> Option<PlaybackCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && key.code == KeyCode::Char('c') {
        return Some(PlaybackCommand::Quit);
    }
    let seek: i64 = if ctrl { 60 } else { 10 };
    let cmd = |command: serde_json::Value| Some(PlaybackCommand::Ipc(ipc_json(command)));
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => Some(PlaybackCommand::Quit),
        KeyCode::Char(' ') => cmd(serde_json::json!(["cycle", "pause"])),
        KeyCode::Left => cmd(serde_json::json!(["seek", -seek, "relative"])),
        KeyCode::Right => cmd(serde_json::json!(["seek", seek, "relative"])),
        KeyCode::Up | KeyCode::Char('+') | KeyCode::Char('=') => {
            cmd(serde_json::json!(["add", "volume", 5]))
        }
        KeyCode::Down | KeyCode::Char('-') => cmd(serde_json::json!(["add", "volume", -5])),
        KeyCode::Char('m') => cmd(serde_json::json!(["cycle", "mute"])),
        KeyCode::Char('f') => cmd(serde_json::json!(["cycle", "fullscreen"])),
        KeyCode::Char('n') => cmd(serde_json::json!(["playlist-next"])),
        KeyCode::Char('p') => cmd(serde_json::json!(["playlist-prev"])),
        KeyCode::Char('[') => cmd(serde_json::json!(["add", "speed", -0.1])),
        KeyCode::Char(']') => cmd(serde_json::json!(["add", "speed", 0.1])),
        _ => None,
    }
}

pub fn is_mpv_command(cmd: &str) -> bool {
    let base = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    base.eq_ignore_ascii_case("mpv") || base.eq_ignore_ascii_case("mpv.exe")
}

pub fn ensure_mpv_ipc_arg(args: &mut Vec<String>) -> Option<std::path::PathBuf> {
    if args.is_empty() || !is_mpv_command(&args[0]) {
        return None;
    }
    if let Some(existing) = args.iter().find_map(|a| {
        a.strip_prefix("--input-ipc-server=")
            .map(std::path::PathBuf::from)
    }) {
        return Some(existing);
    }
    let socket = crate::progress::socket_path();
    args.push(format!("--input-ipc-server={}", socket.display()));
    Some(socket)
}

fn color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

fn paint_styled(s: &str, rgb: (u8, u8, u8), enabled: bool, bold: bool) -> String {
    if enabled {
        let weight = if bold { "1;" } else { "" };
        format!("\x1b[{weight}38;2;{};{};{}m{s}\x1b[0m", rgb.0, rgb.1, rgb.2)
    } else {
        s.to_string()
    }
}

const TEXT_RGB: (u8, u8, u8) = (205, 214, 244);
const SUBTEXT_RGB: (u8, u8, u8) = (147, 153, 178);
const OVERLAY_RGB: (u8, u8, u8) = (108, 112, 134);
const TEAL_RGB: (u8, u8, u8) = (148, 226, 213);
const PEACH_RGB: (u8, u8, u8) = (250, 179, 135);
const YELLOW_RGB: (u8, u8, u8) = (249, 226, 175);

pub fn now_playing_lines(
    title: &str,
    state: &crate::progress::PlaybackState,
    has_ipc: bool,
    anim_ms: u64,
    wall_ms: u64,
    width: u16,
    height: u16,
) -> Vec<String> {
    let title = sanitize_terminal_text(title);
    let enabled = color_enabled();
    let w = width as usize;
    let h = height as usize;

    let panel_w = if w == 0 {
        0
    } else {
        w.saturating_sub(4).clamp(20, 76).min(w)
    };
    let pad = 2usize;
    let content_w = panel_w.saturating_sub(2 + 2 * pad).max(1);
    let left_pad = " ".repeat(w.saturating_sub(panel_w) / 2);

    let row = |left: String, left_rgb: (u8, u8, u8), bold: bool, right: &str| -> String {
        let right_len = right.chars().count();
        let gap = content_w
            .saturating_sub(left.chars().count())
            .saturating_sub(right_len);
        format!(
            "{}{}{}",
            paint_styled(&left, left_rgb, enabled, bold),
            " ".repeat(gap),
            paint_styled(right, SUBTEXT_RGB, enabled, false)
        )
    };
    let blank_row = || " ".repeat(content_w);

    let mut inner: Vec<String> = Vec::new();

    let (status, status_rgb) = if state.paused {
        ("❚❚ PAUSED".to_string(), YELLOW_RGB)
    } else if state.connected && state.position.is_none() {
        (
            format!("{} Buffering…", crate::anim::spinner_frame(wall_ms)),
            PEACH_RGB,
        )
    } else {
        ("▶ NOW PLAYING".to_string(), TEAL_RGB)
    };
    let vol_text = match state.volume {
        Some(vol) => format!("vol {}", vol.round() as u64),
        None => String::new(),
    };
    inner.push(row(status, status_rgb, true, &vol_text));

    let title_text = crate::app::truncate(&title, content_w);
    inner.push(row(title_text, TEXT_RGB, true, ""));

    inner.push(blank_row());

    let eq_rows: usize = if h >= 18 {
        5
    } else if h >= 12 {
        3
    } else {
        0
    };
    if eq_rows > 0 {
        let bars = content_w;
        let heights = crate::anim::equalizer_heights(anim_ms, bars, eq_rows);
        for r in (0..eq_rows).rev() {
            let mut line = String::new();
            for (i, &height) in heights.iter().enumerate() {
                if height > r {
                    let frac = if bars > 1 {
                        i as f64 / (bars - 1) as f64
                    } else {
                        0.0
                    };
                    line.push_str(&paint_styled(
                        "█",
                        crate::anim::gradient_at(frac),
                        enabled,
                        false,
                    ));
                } else {
                    line.push(' ');
                }
            }
            inner.push(line);
        }
        inner.push(blank_row());
    }

    if let Some(pos) = state.position {
        let dur = state.duration.filter(|d| *d > 0.0);
        let right = dur
            .map(crate::anim::format_clock)
            .unwrap_or_else(|| "LIVE".to_string());
        inner.push(row(crate::anim::format_clock(pos), TEXT_RGB, false, &right));
        if let Some(dur) = dur {
            let frac = (pos / dur).clamp(0.0, 1.0);
            let filled = (frac * content_w as f64).round() as usize;
            let bar = format!(
                "{}{}",
                paint_styled(&"█".repeat(filled.min(content_w)), TEAL_RGB, enabled, false),
                paint_styled(
                    &"░".repeat(content_w.saturating_sub(filled)),
                    OVERLAY_RGB,
                    enabled,
                    false
                )
            );
            inner.push(bar);
        }
    }

    let border = |s: &str| paint_styled(s, OVERLAY_RGB, enabled, false);
    let mut panel: Vec<String> = Vec::new();
    if panel_w >= 2 {
        panel.push(format!(
            "{}{}{}",
            left_pad,
            border("╭"),
            border(&format!("{}{}", "─".repeat(panel_w - 2), "╮"))
        ));
        for line in &inner {
            panel.push(format!(
                "{}{}{}{}{}{}",
                left_pad,
                border("│"),
                " ".repeat(pad),
                line,
                " ".repeat(pad),
                border("│")
            ));
        }
        panel.push(format!(
            "{}{}{}",
            left_pad,
            border("╰"),
            border(&format!("{}{}", "─".repeat(panel_w - 2), "╯"))
        ));
    } else {
        panel = inner;
    }

    let footer = if has_ipc {
        "space pause · ←→ seek · ↑↓ volume · m mute · f fullscreen · n/p next/prev · q stop"
    } else {
        "q stop · focus the player window for controls"
    };
    let footer = crate::app::truncate(footer, w.saturating_sub(2).max(1));
    let footer_line = format!(
        "{}{}",
        " ".repeat(w.saturating_sub(footer.chars().count()) / 2),
        paint_styled(&footer, SUBTEXT_RGB, enabled, false)
    );

    let mut block = panel;
    block.push(String::new());
    block.push(footer_line);

    if h == 0 || block.len() >= h {
        block.truncate(h.max(1));
        return block;
    }
    let top = (h - block.len()) / 2;
    let bottom = h - block.len() - top;
    let mut lines = vec![String::new(); top];
    lines.extend(block);
    lines.extend(vec![String::new(); bottom]);
    lines
}

fn drain_pending_input() {
    while let Ok(true) = event::poll(Duration::ZERO) {
        if event::read().is_err() {
            break;
        }
    }
}

fn is_cancel_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('q')
        || key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

pub async fn while_buffering<F, T>(title: &str, fut: F) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    let mut fut = std::pin::pin!(fut);
    let start = Instant::now();
    let mut last = start;
    let mut anim_ms: u64 = 0;
    let mut prev_lines: Vec<String> = Vec::new();
    let mut prev_size = (0u16, 0u16);
    let _ = execute!(stdout(), Hide);
    let result = loop {
        while let Ok(true) = event::poll(Duration::ZERO) {
            let Ok(ev) = event::read() else { break };
            if let Event::Key(key) = ev {
                if key.kind != event::KeyEventKind::Release && is_cancel_key(&key) {
                    let _ = execute!(stdout(), Show);
                    return None;
                }
            }
        }
        let now = Instant::now();
        anim_ms += now.duration_since(last).as_millis() as u64;
        last = now;
        let state = crate::progress::PlaybackState {
            position: None,
            duration: None,
            paused: false,
            volume: None,
            connected: true,
            finished: false,
        };
        let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
        let frame_lines = now_playing_lines(
            title,
            &state,
            false,
            anim_ms,
            start.elapsed().as_millis() as u64,
            w,
            h,
        );
        if (w, h) != prev_size {
            let _ = execute!(stdout(), Clear(ClearType::All));
            prev_lines.clear();
            prev_size = (w, h);
        }
        for (i, line) in frame_lines.iter().enumerate() {
            if prev_lines.get(i) != Some(line) {
                let _ = execute!(
                    stdout(),
                    MoveTo(0, i as u16),
                    Clear(ClearType::CurrentLine),
                    Print(line)
                );
            }
        }
        prev_lines = frame_lines;
        tokio::select! {
            result = &mut fut => break Some(result),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    };
    let _ = execute!(stdout(), Show);
    drain_pending_input();
    result
}

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

fn signal_pid(pid: u32, signal: i32) -> bool {
    #[cfg(unix)]
    {
        if pid > 0 {
            return unsafe { kill(pid as i32, signal) == 0 };
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
        false
    }
}

fn signal_group_pid(pid: u32, signal: i32) {
    #[cfg(unix)]
    {
        if pid > 0 {
            unsafe {
                let _ = kill(-(pid as i32), signal);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
    }
}

fn signal_group(child: &std::process::Child, signal: i32) {
    #[cfg(unix)]
    signal_group_pid(child.id(), signal);
    #[cfg(not(unix))]
    {
        let _ = (child, signal);
    }
}

fn stop_child(child: &mut std::process::Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    signal_group(child, SIGTERM);
    #[cfg(not(unix))]
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    signal_group(child, SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
}

async fn run_now_playing(
    child: &mut std::process::Child,
    title: &str,
    ipc: Option<(
        std::sync::Arc<std::sync::Mutex<crate::progress::PlaybackState>>,
        tokio::sync::mpsc::UnboundedSender<String>,
    )>,
) -> Result<std::process::ExitStatus> {
    let start = Instant::now();
    let mut last = start;
    let mut anim_ms: u64 = 0;
    let mut quit_at: Option<Instant> = None;
    let mut term_sent = false;
    let mut kill_sent = false;
    let mut prev_lines: Vec<String> = Vec::new();
    let mut prev_size = (0u16, 0u16);

    loop {
        if let Some(status) = child.try_wait()? {
            let _ = execute!(stdout(), Clear(ClearType::All));
            return Ok(status);
        }
        if let Some(message) = crate::stream_proxy::fatal_error() {
            return Err(anyhow::anyhow!("direct stream failed: {message}"));
        }

        if let Some(q) = quit_at {
            let elapsed = q.elapsed();
            if elapsed > Duration::from_secs(2) && !term_sent {
                signal_group(child, SIGTERM);
                #[cfg(not(unix))]
                let _ = child.kill();
                term_sent = true;
            }
            if elapsed > Duration::from_secs(4) && !kill_sent {
                signal_group(child, SIGKILL);
                let _ = child.kill();
                kill_sent = true;
            }
        }

        let snapshot = ipc
            .as_ref()
            .map(|(state, _)| state.lock().unwrap().clone())
            .unwrap_or_default();
        let now = Instant::now();
        if !snapshot.paused {
            anim_ms += now.duration_since(last).as_millis() as u64;
        }
        last = now;

        let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
        let frame_lines = now_playing_lines(
            title,
            &snapshot,
            ipc.is_some(),
            anim_ms,
            start.elapsed().as_millis() as u64,
            w,
            h,
        );
        if (w, h) != prev_size {
            execute!(stdout(), Clear(ClearType::All))?;
            prev_lines.clear();
            prev_size = (w, h);
        }
        for (i, line) in frame_lines.iter().enumerate() {
            if prev_lines.get(i) != Some(line) {
                execute!(
                    stdout(),
                    MoveTo(0, i as u16),
                    Clear(ClearType::CurrentLine),
                    Print(line)
                )?;
            }
        }
        prev_lines = frame_lines;

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == event::KeyEventKind::Release {
                    continue;
                }
                match playback_command(&key) {
                    Some(PlaybackCommand::Quit) => {
                        PLAYBACK_STOPPED.store(true, Ordering::Relaxed);
                        if quit_at.is_none() {
                            if let Some((_, tx)) = &ipc {
                                let _ = tx.send(ipc_json(serde_json::json!(["quit"])));
                            }
                            quit_at = Some(Instant::now());
                        }
                    }
                    Some(PlaybackCommand::Ipc(cmd)) => {
                        if let Some((_, tx)) = &ipc {
                            let _ = tx.send(cmd);
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

pub async fn launch_player_status(
    args: Vec<String>,
    title: &str,
    animated: bool,
) -> Result<std::process::ExitStatus> {
    launch_player_status_watched(args, title, animated, None).await
}

pub async fn launch_player_status_watched(
    mut args: Vec<String>,
    title: &str,
    animated: bool,
    watch_log: Option<&Path>,
) -> Result<std::process::ExitStatus> {
    if args.is_empty() {
        anyhow::bail!("no command to run");
    }
    if !animated {
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        return launch_external_status_watched(&refs, watch_log).await;
    }

    drain_pending_input();
    let _ = std::fs::create_dir_all(watch_later_dir());
    let socket = ensure_mpv_ipc_arg(&mut args);
    let mut cmd = std::process::Command::new(&args[0]);
    cmd.args(&args[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    configure_loopback_no_proxy_std(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            TUI_SUSPENDED.store(true, Ordering::Relaxed);
            return Err(e).context(format!("failed to run {}", args[0]));
        }
    };
    let _child_guard = ActiveChildGuard::register(Some(child.id()));

    let watch_done = watch_log.map(|log| {
        let done = Arc::new(AtomicBool::new(false));
        let task_done = done.clone();
        let log = log.to_path_buf();
        let pid = child.id();
        tokio::spawn(async move {
            if watch_startup_log(log, task_done).await {
                signal_group_pid(pid, SIGTERM);
            }
        });
        done
    });

    let ipc = socket.map(crate::progress::spawn_ipc_session);
    let _ = execute!(stdout(), Hide);
    let result = run_now_playing(&mut child, title, ipc).await;
    if result.is_err() {
        stop_child(&mut child);
    }
    if let Some(done) = watch_done {
        done.store(true, Ordering::Relaxed);
    }
    let _ = execute!(stdout(), Show);
    TUI_SUSPENDED.store(true, Ordering::Relaxed);
    result
}

pub async fn launch_player(args: Vec<String>, title: &str, animated: bool) -> Result<()> {
    launch_player_status(args, title, animated)
        .await
        .map(|_| ())
}

const STARTUP_WATCH_LIMIT: Duration = Duration::from_secs(20);

const MAX_STARTUP_LOG_LINE: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupLogEvent {
    Healthy,
    RetryableFailure,
}

#[derive(Debug, Default)]
pub struct StartupLogScan {
    audio_track_selected: bool,
}

impl StartupLogScan {
    pub fn feed(&mut self, line: &str) -> Option<StartupLogEvent> {
        if line.len() > MAX_STARTUP_LOG_LINE {
            return None;
        }
        if line.contains("][cplayer] ● Audio") {
            self.audio_track_selected = true;
        }
        if line.contains("][cplayer] AO: ")
            || (line.contains("][cplayer] playback restart complete")
                && line.contains("audio=ready"))
        {
            return Some(StartupLogEvent::Healthy);
        }
        let failed_open = line.contains("][e][stream] Failed to open ")
            || line.contains("EDL: Could not open source file");
        let direct_failed_open = line.contains("][e][stream] Failed to open ")
            && (line.contains("127.0.0.1:") || line.contains("localhost:"));
        if failed_open && (line.contains("googlevideo.com") || direct_failed_open) {
            return Some(StartupLogEvent::RetryableFailure);
        }
        if self.audio_track_selected
            && line.contains("][cplayer] playback restart complete")
            && line.contains("audio=eof")
            && (line.contains("video=playing") || line.contains("video=ready"))
        {
            return Some(StartupLogEvent::RetryableFailure);
        }
        None
    }
}

async fn watch_startup_log(path: PathBuf, done: Arc<AtomicBool>) -> bool {
    use tokio::io::AsyncReadExt;

    let deadline = tokio::time::Instant::now() + STARTUP_WATCH_LIMIT;
    let mut file = loop {
        if done.load(Ordering::Relaxed) {
            return false;
        }
        match tokio::fs::File::open(&path).await {
            Ok(file) => break file,
            Err(_) => {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };

    let mut scan = StartupLogScan::default();
    let mut line: Vec<u8> = Vec::new();
    let mut discarding = false;
    let mut buf = [0u8; 8192];
    loop {
        if done.load(Ordering::Relaxed) || tokio::time::Instant::now() >= deadline {
            return false;
        }
        let read = match tokio::time::timeout_at(deadline, file.read(&mut buf)).await {
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) => return false,
        };
        if read == 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        for &byte in &buf[..read] {
            if byte == b'\n' {
                if !discarding {
                    if let Some(event) = scan.feed(&String::from_utf8_lossy(&line)) {
                        return event == StartupLogEvent::RetryableFailure;
                    }
                }
                line.clear();
                discarding = false;
            } else if !discarding {
                if line.len() >= MAX_STARTUP_LOG_LINE {
                    line.clear();
                    discarding = true;
                } else {
                    line.push(byte);
                }
            }
        }
    }
}

pub fn playback_error_summary(log: &str) -> Option<String> {
    let mut fallback = None;
    for line in log.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains("][d][") || trimmed.contains("][v][") || trimmed.contains("][t][") {
            continue;
        }
        let lower = trimmed.to_lowercase();
        if lower.contains("exiting... (errors when loading file)") {
            fallback
                .get_or_insert_with(|| crate::app::truncate(&sanitize_terminal_text(trimmed), 160));
            continue;
        }
        if lower.contains("error")
            || trimmed.contains("Failed to open")
            || trimmed.contains("No video or audio streams selected")
        {
            return Some(crate::app::truncate(&sanitize_terminal_text(trimmed), 160));
        }
    }
    fallback
}

pub fn spawn_detached(args: &[&str]) -> Result<()> {
    if args.is_empty() {
        return Ok(());
    }
    let mut cmd = tokio::process::Command::new(args[0]);
    cmd.args(&args[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    configure_loopback_no_proxy_tokio(&mut cmd);
    cmd.spawn()?;
    Ok(())
}

pub(crate) async fn run_command_with_timeout(
    mut cmd: tokio::process::Command,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().context("Failed to run process")?;
    let _guard = ActiveChildGuard::register(child.id());
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(result) => {
            let output = result.context("Failed to wait for process")?;
            Ok((output.status, output.stdout, output.stderr))
        }
        Err(_) => anyhow::bail!("process timed out"),
    }
}

pub(crate) async fn run_command_captured(
    mut cmd: tokio::process::Command,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().context("Failed to run process")?;
    let _guard = ActiveChildGuard::register(child.id());
    let output = child
        .wait_with_output()
        .await
        .context("Failed to wait for process")?;
    Ok((output.status, output.stdout, output.stderr))
}

pub async fn run_background(args: &[&str]) -> Result<()> {
    if args.is_empty() {
        return Ok(());
    }
    let mut cmd = tokio::process::Command::new(args[0]);
    cmd.args(&args[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    configure_loopback_no_proxy_tokio(&mut cmd);
    let child = cmd.spawn()?;
    let _guard = ActiveChildGuard::register(child.id());
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        let tail = String::from_utf8_lossy(&output.stderr);
        let detail: Vec<&str> = tail
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if detail.is_empty() {
            anyhow::bail!("Process exited with {}", output.status);
        }
        anyhow::bail!(
            "Process exited with {}: {}",
            output.status,
            detail.join(" | ")
        );
    }
    Ok(())
}

const PREFER_NON_HLS: &str = "[protocol!*=m3u8]";

pub fn ytdl_format(quality: &str) -> String {
    let q = quality.trim();
    if q.is_empty() || q.eq_ignore_ascii_case("best") {
        format!("bestvideo{PREFER_NON_HLS}+bestaudio/bestvideo+bestaudio/best")
    } else {
        format!(
            "bestvideo[height<={q}]{PREFER_NON_HLS}+bestaudio/\
             bestvideo[height<={q}]+bestaudio/best[height<={q}]/best"
        )
    }
}

pub fn twitch_quality_to_height(quality: &str) -> String {
    let digits: String = quality.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        "best".to_string()
    } else {
        digits
    }
}

pub fn live_quality(quality: &str) -> String {
    let q = quality.trim();
    if q.is_empty() {
        "best".to_string()
    } else {
        q.to_string()
    }
}

const QUIET_FFMPEG: &str = "--msg-level=ffmpeg=error";

pub const YTDLP_CLIENTS: &str = "visionos,web";

pub const YTDLP_CLIENTS_FALLBACK: &str = "web";

pub const MIN_YTDLP_VERSION: (u32, u32, u32) = (2026, 8, 19);

pub fn parse_ytdlp_version(raw: &str) -> Option<(u32, u32, u32)> {
    let mut parts = raw.trim().split('.');
    let mut fields = [0u32; 3];
    for (idx, field) in fields.iter_mut().enumerate() {
        let part = parts.next()?;
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        if idx == 2 && digits.len() != part.len() {
            let suffix = &part[digits.len()..];
            if !suffix
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            {
                return None;
            }
        }
        *field = digits.parse().ok()?;
    }
    Some((fields[0], fields[1], fields[2]))
}

pub fn ytdlp_client_args(clients: &str, url: &str) -> Vec<String> {
    let clients = clients.trim();
    if clients.is_empty() || !is_youtube_url(url) {
        return Vec::new();
    }
    vec![
        "--extractor-args".to_string(),
        format!("youtube:player_client={clients}"),
    ]
}

pub fn mpv_client_args(clients: &str, url: &str) -> Vec<String> {
    let clients = clients.trim();
    if clients.is_empty() || !is_youtube_url(url) {
        return Vec::new();
    }
    vec![format!(
        "--ytdl-raw-options-append=extractor-args=youtube:player_client={clients}"
    )]
}

fn watch_later_dir() -> PathBuf {
    crate::config::youtube_cache_dir().join("watch-later-off")
}

fn mpv_common_args() -> Vec<String> {
    vec![
        "--keep-open=no".to_string(),
        "--force-window=no".to_string(),
        "--save-position-on-quit=no".to_string(),
        format!("--watch-later-directory={}", watch_later_dir().display()),
        QUIET_FFMPEG.to_string(),
    ]
}

pub fn push_mpv_option(args: &mut Vec<String>, opt: impl Into<String>) {
    let opt = opt.into();
    if let Some(pos) = args.iter().position(|a| a == "--") {
        args.insert(pos, opt);
    } else {
        args.push(opt);
    }
}

pub fn extend_mpv_options<I>(args: &mut Vec<String>, opts: I)
where
    I: IntoIterator<Item = String>,
{
    for opt in opts {
        push_mpv_option(args, opt);
    }
}

pub fn mpv_watch_args(url: &str, title: &str, quality: &str, clients: &str) -> Vec<String> {
    let title = sanitize_terminal_text(title);
    let mut args = vec!["mpv".to_string()];
    if !title.is_empty() {
        args.push(format!("--force-media-title={}", title));
        args.push(format!("--script-opts-append=mpris-title={}", title));
    }
    args.push(format!("--ytdl-format={}", ytdl_format(quality)));
    args.extend(mpv_client_args(clients, url));
    args.push("--ytdl-raw-options-append=ignore-config=".to_string());
    args.push("--ytdl=yes".to_string());
    args.extend(mpv_common_args());
    args.push("--".to_string());
    args.push(url.to_string());
    args
}

pub fn mpv_direct_watch_args(video_url: &str, audio_url: Option<&str>, title: &str) -> Vec<String> {
    let title = sanitize_terminal_text(title);
    let mut args = vec!["mpv".to_string()];
    if !title.is_empty() {
        args.push(format!("--force-media-title={}", title));
        args.push(format!("--script-opts-append=mpris-title={}", title));
    }
    if let Some(audio) = audio_url {
        args.push(format!("--audio-file={audio}"));
    }
    args.push("--ytdl=no".to_string());
    args.extend(mpv_common_args());
    args.push("--".to_string());
    args.push(video_url.to_string());
    args
}

pub async fn resolve_stream_urls(url: &str, quality: &str) -> Result<Vec<String>> {
    let selector = ytdl_format(quality);
    let mut cmd = tokio::process::Command::new("yt-dlp");
    cmd.args([
        "--ignore-config",
        "--no-warnings",
        "--no-playlist",
        "-f",
        &selector,
        "-g",
        "--",
        url,
    ]);
    let (status, stdout, stderr) = run_command_with_timeout(cmd, Duration::from_secs(90))
        .await
        .context("yt-dlp timed out resolving the stream")?;
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr);
        anyhow::bail!("yt-dlp could not resolve the stream: {}", err.trim());
    }
    let stdout = String::from_utf8_lossy(&stdout);
    let urls: Vec<String> = stdout
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if urls.is_empty() {
        anyhow::bail!("yt-dlp returned no stream URL");
    }
    Ok(urls)
}

pub fn mpv_queue_args(urls: &[String], quality: &str, clients: &str) -> Vec<String> {
    let mut args = vec!["mpv".to_string()];
    args.push(format!("--ytdl-format={}", ytdl_format(quality)));
    if let Some(yt) = urls.iter().find(|u| is_youtube_url(u)) {
        args.extend(mpv_client_args(clients, yt));
    }
    args.push("--ytdl-raw-options-append=ignore-config=".to_string());
    args.push("--ytdl=yes".to_string());
    args.extend(mpv_common_args());
    args.push("--".to_string());
    args.extend(urls.iter().cloned());
    args
}

pub fn log_path() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    crate::config::youtube_cache_dir().join(format!("mpv-{}-{}.log", std::process::id(), nanos))
}

pub fn prune_stale_mpv_files(dir: &std::path::Path) -> usize {
    const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for e in rd.flatten() {
        let path = e.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_mpv = name.starts_with("mpv-")
            && (name.ends_with(".log") || name.ends_with(".sock") || name.ends_with(".chapters"));
        if !is_mpv {
            continue;
        }
        let Ok(md) = e.metadata() else {
            continue;
        };
        let age = now
            .duration_since(md.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH))
            .unwrap_or_default();
        if age < MAX_AGE {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

const PERMANENT_FAILURES: &[&str] = &[
    "Sign in to confirm you",
    "not a bot",
    "Video unavailable",
    "This video is not available",
    "Private video",
    "available in your country",
    "Join this channel",
    "Premieres in",
    "Incomplete YouTube ID",
    "Unsupported URL",
];

const RETRYABLE_FAILURES: &[&str] = &[
    "Failed to open",
    "Could not open source file",
    "No video or audio streams selected",
    "Failed to recognize file format",
    "HTTP error 403",
    "HTTP error 404",
    "HTTP error 5",
    "Failed to open audio stream",
    "Transferred a partial file",
];

pub fn failure_is_permanent(log: &str) -> bool {
    PERMANENT_FAILURES.iter().any(|needle| log.contains(needle))
}

pub fn is_bot_check_log(log: &str) -> bool {
    log.contains("Sign in to confirm you") || log.contains("not a bot")
}

pub fn should_retry_playback(log: &str) -> bool {
    if log.is_empty() || failure_is_permanent(log) {
        return false;
    }
    RETRYABLE_FAILURES.iter().any(|needle| log.contains(needle))
}

pub fn is_youtube_url(url: &str) -> bool {
    let u = url.to_lowercase();
    u.contains("youtube.com") || u.contains("youtu.be")
}

pub fn mpv_sponsorblock_args(categories: &str, url: &str) -> Vec<String> {
    let cats = categories.trim();
    if cats.is_empty() || !is_youtube_url(url) {
        return vec![];
    }
    vec![format!(
        "--ytdl-raw-options-append=sponsorblock-mark={}",
        cats
    )]
}

pub fn ytdlp_sponsorblock_args(categories: &str, url: &str) -> Vec<String> {
    let cats = categories.trim();
    if cats.is_empty() || !is_youtube_url(url) {
        return vec![];
    }
    vec!["--sponsorblock-remove".to_string(), cats.to_string()]
}

pub fn streamlink_args(url: &str, quality: &str, player: &str) -> Vec<String> {
    vec![
        "streamlink".to_string(),
        "--player".to_string(),
        player.to_string(),
        "--".to_string(),
        url.to_string(),
        quality.to_string(),
    ]
}

fn ytdlp_output_template(download_dir: &std::path::Path, kind: &str) -> String {
    let dir = download_dir.to_string_lossy().replace('%', "%%");
    format!(
        "{}/{}/individual/%(channel)s/%(title)s.%(ext)s",
        dir.trim_end_matches('/'),
        kind
    )
}

pub fn ytdlp_download_args(
    url: &str,
    download_dir: &std::path::Path,
    clients: &str,
) -> Vec<String> {
    let output_template = ytdlp_output_template(download_dir, "videos");
    let mut args = vec![
        "yt-dlp".to_string(),
        "--ignore-config".to_string(),
        "--output".to_string(),
        output_template,
    ];
    args.extend(ytdlp_client_args(clients, url));
    args.push("--".to_string());
    args.push(url.to_string());
    args
}

pub fn ytdlp_download_audio_args(
    url: &str,
    download_dir: &std::path::Path,
    clients: &str,
) -> Vec<String> {
    let output_template = ytdlp_output_template(download_dir, "audio");
    let mut args = vec![
        "yt-dlp".to_string(),
        "--ignore-config".to_string(),
        "-x".to_string(),
        "-f".to_string(),
        "bestaudio".to_string(),
        "--audio-format".to_string(),
        "mp3".to_string(),
        "--output".to_string(),
        output_template,
    ];
    args.extend(ytdlp_client_args(clients, url));
    args.push("--".to_string());
    args.push(url.to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn mpv_args_uses_script_opts_append() {
        let args = mpv_watch_args("https://youtu.be/abc", "Test Title", "1080", YTDLP_CLIENTS);
        let opts_arg = args.iter().find(|a| a.contains("script-opts")).unwrap();
        assert!(opts_arg.starts_with("--script-opts-append="));
    }

    #[test]
    fn mpv_direct_args_attach_audio_without_ytdl() {
        let args = mpv_direct_watch_args(
            "http://127.0.0.1:1234/video",
            Some("http://127.0.0.1:1234/audio"),
            "Title",
        );
        assert!(args
            .iter()
            .any(|a| a == "--audio-file=http://127.0.0.1:1234/audio"));
        assert!(args.iter().any(|a| a == "--force-media-title=Title"));
        assert!(args.iter().any(|a| a == "--ytdl=no"));
        assert!(args.iter().any(|a| a == "--save-position-on-quit=no"));
        assert!(!args.iter().any(|a| a.contains("--ytdl-format")));
        assert_eq!(args.last().unwrap(), "http://127.0.0.1:1234/video");
    }

    #[test]
    fn mpv_args_title_with_comma() {
        let args = mpv_watch_args(
            "https://youtu.be/abc",
            "Monopoly, but SERIOUS.",
            "720",
            YTDLP_CLIENTS,
        );
        let opts_arg = args.iter().find(|a| a.contains("mpris-title")).unwrap();
        assert_eq!(
            opts_arg,
            "--script-opts-append=mpris-title=Monopoly, but SERIOUS."
        );
    }

    #[test]
    fn mpv_args_title_with_equals() {
        let args = mpv_watch_args("https://youtu.be/abc", "a=b", "1080", YTDLP_CLIENTS);
        let title_arg = args
            .iter()
            .find(|a| a.contains("force-media-title"))
            .unwrap();
        assert_eq!(title_arg, "--force-media-title=a=b");
    }

    #[test]
    fn mpv_args_quality_format() {
        let args = mpv_watch_args("https://youtu.be/abc", "T", "720", YTDLP_CLIENTS);
        let fmt_arg = args.iter().find(|a| a.contains("ytdl-format")).unwrap();
        assert!(fmt_arg.contains("height<=720"));
        assert!(!fmt_arg.contains("height<=1080"));
    }

    #[test]
    fn ytdl_format_avoids_hls_video() {
        for quality in ["best", "", "1080", "720"] {
            let selector = ytdl_format(quality);
            let first = selector.split('/').next().unwrap();
            assert!(first.contains(PREFER_NON_HLS), "{selector}");
            assert!(first.starts_with("bestvideo"), "{selector}");
        }
    }

    #[test]
    fn ytdl_format_still_falls_back_to_hls() {
        let selector = ytdl_format("1080");
        assert!(selector.ends_with("/best"), "{selector}");
        let alternatives: Vec<&str> = selector.split('/').collect();
        assert!(alternatives.len() >= 3, "{selector}");
        assert!(!alternatives[1].contains(PREFER_NON_HLS), "{selector}");
    }

    #[test]
    fn mpv_args_contains_url() {
        let args = mpv_watch_args("https://youtu.be/abc", "T", "1080", YTDLP_CLIENTS);
        assert_eq!(args[0], "mpv");
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[sep + 1], "https://youtu.be/abc");
        assert_eq!(args.last().unwrap(), "https://youtu.be/abc");
    }

    #[test]
    fn mpv_args_pin_youtube_clients_only() {
        let yt = mpv_watch_args("https://youtu.be/abc", "T", "1080", YTDLP_CLIENTS);
        let pinned = yt
            .iter()
            .find(|a| a.contains("player_client"))
            .expect("youtube playback must pin the client");
        assert!(pinned.starts_with("--ytdl-raw-options-append="));
        assert!(pinned.ends_with(&format!("player_client={YTDLP_CLIENTS}")));

        let twitch = mpv_watch_args("https://twitch.tv/x", "T", "1080", YTDLP_CLIENTS);
        assert!(!twitch.iter().any(|a| a.contains("player_client")));
    }

    #[test]
    fn mpv_args_blank_clients_pin_nothing() {
        let args = mpv_watch_args("https://youtu.be/abc", "T", "1080", "  ");
        assert!(!args.iter().any(|a| a.contains("player_client")));
    }

    #[test]
    fn queue_pins_clients_when_any_entry_is_youtube() {
        let urls = vec![
            "https://twitch.tv/x".to_string(),
            "https://youtu.be/abc".to_string(),
        ];
        let args = mpv_queue_args(&urls, "1080", YTDLP_CLIENTS);
        assert!(args.iter().any(|a| a.contains("player_client=")));
        assert_eq!(
            args.iter().filter(|a| a.contains("player_client")).count(),
            1
        );

        let all_twitch = vec!["https://twitch.tv/x".to_string()];
        let args = mpv_queue_args(&all_twitch, "1080", YTDLP_CLIENTS);
        assert!(!args.iter().any(|a| a.contains("player_client")));
    }

    #[test]
    fn bot_check_is_not_retried() {
        let log = "[ytdl_hook] ERROR: [youtube] x: Sign in to confirm you\u{2019}re \
                   not a bot. Use --cookies-from-browser\nFailed to open https://rr1\
                   ---sn-x.googlevideo.com/videoplayback?itag=251\nNo video or audio \
                   streams selected.";
        assert!(failure_is_permanent(log));
        assert!(!should_retry_playback(log));
    }

    #[test]
    fn permanent_refusals_are_not_retried() {
        for log in [
            "[youtube] Video unavailable",
            "[youtube] This video is not available",
            "[youtube] Private video. Sign in if you've been granted access",
            "[youtube] The uploader has not made this video available in your country",
            "[youtube] Join this channel to get access to members-only content",
        ] {
            assert!(failure_is_permanent(log), "{log}");
            assert!(!should_retry_playback(log), "{log}");
        }
    }

    #[test]
    fn transient_media_failures_are_retried() {
        for log in [
            "[ffmpeg] https: HTTP error 403 Forbidden\nFailed to open https://rr1\
             ---sn-x.googlevideo.com/videoplayback?itag=251\nNo video or audio streams selected.",
            "EDL: Could not open source file 'https://rr2---sn-x.googlevideo.com/videoplayback'",
            "[ffmpeg] https: HTTP error 503 Service Unavailable",
        ] {
            assert!(should_retry_playback(log), "{log}");
        }
    }

    #[test]
    fn unrecognised_or_empty_failures_are_left_alone() {
        assert!(!should_retry_playback(""));
        assert!(!should_retry_playback("mpv: some unrelated complaint"));
    }

    #[test]
    fn startup_scan_recognizes_healthy_audio() {
        let mut scan = StartupLogScan::default();
        let ao = "[   2.937][i][cplayer] AO: [pipewire] 48000Hz stereo 2ch floatp";
        assert_eq!(scan.feed(ao), Some(StartupLogEvent::Healthy));

        let mut scan = StartupLogScan::default();
        let ready = "[   2.992][v][cplayer] playback restart complete @ 0.000000, audio=ready, video=playing";
        assert_eq!(scan.feed(ready), Some(StartupLogEvent::Healthy));
    }

    #[test]
    fn startup_scan_detects_audio_stream_refusal() {
        let mut scan = StartupLogScan::default();
        let line = "[   3.320][e][stream] Failed to open https://rr1---sn-x.googlevideo.com/\
                    videoplayback?itag=251&mime=audio%2Fwebm";
        assert_eq!(scan.feed(line), Some(StartupLogEvent::RetryableFailure));

        let mut scan = StartupLogScan::default();
        let edl =
            "EDL: Could not open source file 'https://rr2---sn-x.googlevideo.com/videoplayback'";
        assert_eq!(scan.feed(edl), Some(StartupLogEvent::RetryableFailure));
    }

    #[test]
    fn startup_scan_ignores_metadata_and_non_media_failures() {
        let mut scan = StartupLogScan::default();
        let json = format!(
            "[   2.700][v][cplayer] Set property: user-data/mpv/ytdl/json-subprocess-result={}{}",
            "[e][stream] Failed to open https://x.googlevideo.com/videoplayback ".repeat(400),
            "https://x.googlevideo.com/"
        );
        assert!(json.len() > MAX_STARTUP_LOG_LINE);
        assert_eq!(scan.feed(&json), None);

        let sub =
            "[   3.000][e][stream] Failed to open https://www.youtube.com/api/timedtext?lang=en";
        assert_eq!(scan.feed(sub), None);
    }

    #[test]
    fn startup_scan_detects_audio_eof_only_after_audio_track_selected() {
        let restart = "[  12.173][v][cplayer] playback restart complete @ 2.266667, \
                       audio=eof, video=playing";

        let mut scan = StartupLogScan::default();
        assert_eq!(scan.feed(restart), None);

        let mut scan = StartupLogScan::default();
        let track = "[   2.924][i][cplayer] ● Audio  --aid=1  '251-20 - audio only \
                     (English (US) original (default), medium)' (opus 48000 Hz 109 kbps) [default]";
        assert_eq!(scan.feed(track), None);
        assert_eq!(scan.feed(restart), Some(StartupLogEvent::RetryableFailure));

        let mut scan = StartupLogScan::default();
        assert_eq!(scan.feed(track), None);
        let eof = "[  12.173][v][cplayer] playback restart complete @ 2.266667, \
                   audio=eof, video=eof";
        assert_eq!(scan.feed(eof), None);
    }

    #[tokio::test]
    async fn watch_startup_log_spots_failure_written_to_growing_file() {
        use std::io::Write;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "vidi-startup-watch-{}-{nanos}.log",
            std::process::id()
        ));
        std::fs::write(&path, "[   0.001][v][cplayer] starting\n").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let watcher = tokio::spawn(watch_startup_log(path.clone(), done.clone()));
        tokio::time::sleep(Duration::from_millis(100)).await;
        {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            writeln!(
                file,
                "[   3.320][e][stream] Failed to open https://rr1---sn-x.googlevideo.com/\
                 videoplayback?itag=251"
            )
            .unwrap();
        }
        let result = tokio::time::timeout(Duration::from_secs(3), watcher)
            .await
            .unwrap()
            .unwrap();
        assert!(result);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parses_dated_ytdlp_versions() {
        assert_eq!(parse_ytdlp_version("2026.08.19"), Some((2026, 8, 19)));
        assert_eq!(
            parse_ytdlp_version("2026.08.19.r34.g8973412\n"),
            Some((2026, 8, 19))
        );
        assert_eq!(
            parse_ytdlp_version("2026.10.10.123456"),
            Some((2026, 10, 10))
        );
    }

    #[test]
    fn unversioned_builds_are_not_treated_as_old() {
        assert_eq!(parse_ytdlp_version(""), None);
        assert_eq!(parse_ytdlp_version("nightly"), None);
        assert_eq!(parse_ytdlp_version("2026"), None);
        assert_eq!(parse_ytdlp_version("v2026.08"), None);
    }

    #[test]
    fn version_floor_matches_the_client_pin() {
        assert_eq!(parse_ytdlp_version("2026.07.04"), Some((2026, 7, 4)));
        assert!(parse_ytdlp_version("2026.07.04").unwrap() < MIN_YTDLP_VERSION);
        assert!(parse_ytdlp_version("2026.08.19").unwrap() >= MIN_YTDLP_VERSION);
    }

    #[test]
    fn twitch_quality_maps_to_height() {
        assert_eq!(twitch_quality_to_height("best"), "best");
        assert_eq!(twitch_quality_to_height("1080p60"), "1080");
        assert_eq!(twitch_quality_to_height("720p"), "720");
        assert_eq!(twitch_quality_to_height("audio_only"), "best");
    }

    #[test]
    fn live_quality_passes_names_through() {
        assert_eq!(live_quality("best"), "best");
        assert_eq!(live_quality("1080p60"), "1080p60");
        assert_eq!(live_quality("  "), "best");
        assert_eq!(live_quality(""), "best");
    }

    #[test]
    fn streamlink_args_order() {
        let args = streamlink_args("twitch.tv/user", "best", "mpv");
        assert_eq!(
            args,
            vec![
                "streamlink",
                "--player",
                "mpv",
                "--",
                "twitch.tv/user",
                "best"
            ]
        );
    }

    #[test]
    fn ytdlp_download_args_output_template() {
        let args = ytdlp_download_args("https://youtu.be/x", Path::new("/tmp/dl"), YTDLP_CLIENTS);
        assert_eq!(args[0], "yt-dlp");
        assert!(args.contains(&"--ignore-config".to_string()));
        let output_idx = args.iter().position(|a| a == "--output").unwrap();
        assert!(args[output_idx + 1].contains("videos/individual"));
        assert!(args[output_idx + 1].contains("%(channel)s"));
        assert!(args.contains(&format!("youtube:player_client={YTDLP_CLIENTS}")));
        assert_eq!(args.last().unwrap(), "https://youtu.be/x");
        assert_eq!(args[args.len() - 2], "--");
    }

    #[test]
    fn download_args_pin_youtube_clients_only() {
        let twitch = ytdlp_download_args("https://twitch.tv/videos/1", Path::new("/tmp/dl"), "");
        assert!(!twitch.iter().any(|a| a.contains("player_client")));
    }

    #[test]
    fn ytdlp_audio_args_has_extract_audio() {
        let args =
            ytdlp_download_audio_args("https://youtu.be/x", Path::new("/tmp/dl"), YTDLP_CLIENTS);
        assert!(args.contains(&"-x".to_string()));
        assert!(args.contains(&"bestaudio".to_string()));
        assert!(args.contains(&"mp3".to_string()));
        let output_arg = args
            .iter()
            .find(|a| a.contains("audio/individual"))
            .expect("output template");
        assert!(output_arg.contains("%(title)s"));
    }

    #[test]
    fn prune_stale_mpv_files_keeps_fresh_and_foreign_files() {
        let dir = std::env::temp_dir().join("vidi-mpv-prune");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let stale_log = dir.join("mpv-1-1.log");
        let stale_sock = dir.join("mpv-1-1.sock");
        let fresh_log = dir.join("mpv-2-2.log");
        let other = dir.join("feed_cache.json");
        for p in [&stale_log, &stale_sock, &fresh_log, &other] {
            std::fs::write(p, b"x").unwrap();
        }

        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
        for p in [&stale_log, &stale_sock, &other] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }

        assert_eq!(prune_stale_mpv_files(&dir), 2);
        assert!(!stale_log.exists() && !stale_sock.exists());
        assert!(fresh_log.exists(), "a live session's log must survive");
        assert!(other.exists(), "non-mpv cache files are not ours");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ipc_of(cmd: &PlaybackCommand) -> serde_json::Value {
        match cmd {
            PlaybackCommand::Ipc(s) => serde_json::from_str(s).unwrap(),
            PlaybackCommand::Quit => panic!("expected an IPC command, got Quit"),
        }
    }

    #[test]
    fn playback_keys_map_to_mpv_commands() {
        assert_eq!(
            playback_command(&key(KeyCode::Char('q'))),
            Some(PlaybackCommand::Quit)
        );
        assert_eq!(
            playback_command(&key(KeyCode::Esc)),
            Some(PlaybackCommand::Quit)
        );
        assert_eq!(
            playback_command(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(PlaybackCommand::Quit)
        );
        assert_eq!(
            ipc_of(&playback_command(&key(KeyCode::Char(' '))).unwrap()),
            serde_json::json!({"command": ["cycle", "pause"]})
        );
        assert_eq!(
            ipc_of(&playback_command(&key(KeyCode::Right)).unwrap()),
            serde_json::json!({"command": ["seek", 10, "relative"]})
        );
        assert_eq!(
            ipc_of(&playback_command(&key(KeyCode::Left)).unwrap()),
            serde_json::json!({"command": ["seek", -10, "relative"]})
        );
        assert_eq!(
            ipc_of(
                &playback_command(&KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL)).unwrap()
            ),
            serde_json::json!({"command": ["seek", 60, "relative"]})
        );
        assert_eq!(
            ipc_of(&playback_command(&key(KeyCode::Up)).unwrap()),
            serde_json::json!({"command": ["add", "volume", 5]})
        );
        assert_eq!(
            ipc_of(&playback_command(&key(KeyCode::Char('m'))).unwrap()),
            serde_json::json!({"command": ["cycle", "mute"]})
        );
        assert_eq!(playback_command(&key(KeyCode::Char('z'))), None);
    }

    #[test]
    fn mpv_detection_handles_paths() {
        assert!(is_mpv_command("mpv"));
        assert!(is_mpv_command("/usr/bin/mpv"));
        assert!(is_mpv_command("mpv.exe"));
        assert!(!is_mpv_command("streamlink"));
        assert!(!is_mpv_command("/usr/bin/mpv-extra"));
    }

    #[test]
    fn ensure_ipc_arg_adds_socket_once_for_mpv_only() {
        let mut args = vec!["mpv".to_string(), "https://youtu.be/x".to_string()];
        let socket = ensure_mpv_ipc_arg(&mut args).unwrap();
        assert!(args.iter().any(|a| a.contains("--input-ipc-server=")));
        let again = ensure_mpv_ipc_arg(&mut args).unwrap();
        assert_eq!(socket, again);
        assert_eq!(
            args.iter()
                .filter(|a| a.contains("--input-ipc-server="))
                .count(),
            1
        );

        let mut args = vec![
            "mpv".to_string(),
            "--input-ipc-server=/tmp/existing.sock".to_string(),
        ];
        assert_eq!(
            ensure_mpv_ipc_arg(&mut args),
            Some(Path::new("/tmp/existing.sock").to_path_buf())
        );

        let mut args = vec!["streamlink".to_string()];
        assert_eq!(ensure_mpv_ipc_arg(&mut args), None);
        assert_eq!(args.len(), 1);
    }

    #[test]
    fn error_summary_picks_the_last_error_line() {
        let log = "Everything fine so far\n\
                   [ffmpeg] https: HTTP error 403 Forbidden\n\
                   Failed to open https://example.invalid/videoplayback\n\
                   No video or audio streams selected.\n";
        let summary = playback_error_summary(log).unwrap();
        assert!(
            summary.contains("No video or audio streams selected"),
            "{summary}"
        );
        assert_eq!(playback_error_summary("all quiet\n"), None);
        assert_eq!(playback_error_summary(""), None);
    }

    #[test]
    fn error_summary_ignores_generic_mpv_exit_line() {
        let log = "[   5.737][e][ytdl_hook] ERROR: [youtube] 3-hZ2pv-61I: \
                   Sign in to confirm you\u{2019}re not a bot.\n\
                   [   7.976][i][cplayer] Exiting... (Errors when loading file)\n";
        let summary = playback_error_summary(log).unwrap();
        assert!(summary.contains("Sign in to confirm you"), "{summary}");
        assert!(!summary.contains("Exiting..."), "{summary}");

        let only_exit = "[   7.976][i][cplayer] Exiting... (Errors when loading file)\n";
        assert_eq!(playback_error_summary(only_exit).unwrap(), only_exit.trim());

        let log = "[   0.302][d][vo/gpu-next/libplacebo]         EGL_KHR_create_context_no_error\n\
                   [   1.000][e][stream] Failed to open http://127.0.0.1:1234/video\n";
        let summary = playback_error_summary(log).unwrap();
        assert!(summary.contains("Failed to open"), "{summary}");
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c2 in chars.by_ref() {
                    if c2.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn now_playing_frame_shows_title_progress_and_hints() {
        let mut state = crate::progress::PlaybackState {
            position: Some(65.0),
            duration: Some(600.0),
            paused: false,
            volume: Some(80.0),
            connected: true,
            finished: false,
        };
        let lines = now_playing_lines("A Great Video", &state, true, 1000, 1000, 100, 24);
        let text: String = lines
            .iter()
            .map(|l| strip_ansi(l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("NOW PLAYING"), "{text}");
        assert!(text.contains("A Great Video"), "{text}");
        assert!(text.contains("╭"), "panel border present: {text}");
        assert!(text.contains("1:05"), "{text}");
        assert!(text.contains("10:00"), "{text}");
        assert!(text.contains("vol 80"), "{text}");
        assert!(text.contains("space pause"), "{text}");
        assert!(text.contains("q stop"), "{text}");
        for line in &lines {
            let visible = strip_ansi(line);
            assert!(visible.chars().count() <= 100, "line too wide: {visible:?}");
        }

        state.paused = true;
        let lines = now_playing_lines("A Great Video", &state, true, 1000, 1000, 100, 24);
        let text: String = lines
            .iter()
            .map(|l| strip_ansi(l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("PAUSED"), "{text}");

        state.connected = false;
        state.position = None;
        let lines = now_playing_lines("Live", &state, false, 0, 0, 80, 24);
        let text: String = lines
            .iter()
            .map(|l| strip_ansi(l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("focus the player window"), "{text}");
        assert!(!text.contains("Buffering"), "{text}");
    }

    #[test]
    fn now_playing_frame_buffers_before_first_position() {
        let state = crate::progress::PlaybackState {
            connected: true,
            ..Default::default()
        };
        let lines = now_playing_lines("Slow Start", &state, true, 0, 300, 80, 24);
        let text: String = lines
            .iter()
            .map(|l| strip_ansi(l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Buffering"), "{text}");
    }
}
