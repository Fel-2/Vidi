mod anim;
mod app;
mod chat;
mod config;
mod events;
mod innertube;
mod kick;
mod models;
mod peertube;
mod player;
mod preview;
mod progress;
mod subs_import;
mod twitch;
mod ui;
mod update;
mod youtube;

use anyhow::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::io::stdout;
use std::time::Duration;

use app::App;

// ─────────────────────────────────────────────────────────────────────────────
// Entry point
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> Result<()> {
    let mut deep_link_id: Option<String> = None;
    match std::env::args().nth(1).as_deref() {
        Some("-V" | "--version") => {
            println!("vidi {}", update::current_version());
            return Ok(());
        }
        Some("-h" | "--help") => {
            println!(
                "vidi {}\nA terminal UI for YouTube, Twitch, Kick and PeerTube.\n\n\
                 Usage: vidi [URL_OR_ID] [OPTIONS]\n\n\
                 Arguments:\n  \
                 URL_OR_ID      Play a YouTube video right away (watch?v=, youtu.be,\n                 \
                 shorts/live/embed URLs, or a bare 11-char video id)\n\n\
                 Options:\n  \
                 -V, --version  Print version\n  \
                 -h, --help     Print this help\n\n\
                 Config lives in ~/.config/vidi; press ? in the app for keybindings.",
                update::current_version()
            );
            return Ok(());
        }
        Some(arg) => match youtube::video_id_from_arg(arg) {
            Some(id) => deep_link_id = Some(id),
            None => {
                eprintln!(
                    "vidi: '{arg}' is not a YouTube video URL or id\n\
                     expected watch?v=, youtu.be, shorts/live/embed URLs or an 11-char video id"
                );
                std::process::exit(2);
            }
        },
        None => {}
    }

    config::write_default_youtube_config().ok();
    config::write_default_twitch_config().ok();
    config::write_default_kick_config().ok();

    let cfg = config::load_config().unwrap_or_default();

    // Warn about missing external tools before grabbing the terminal.
    check_dependencies(&cfg);

    // Restore the terminal before printing a panic, otherwise the shell is
    // left in raw mode with no echo and the panic message is unreadable.
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture);
        default_panic(info);
    }));

    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(cfg);

    let saved = youtube::load_saved();
    for v in &saved.entries {
        app.saved_ids.insert(v.id.clone());
    }

    let recent = youtube::load_recent();
    for v in &recent.entries {
        app.watched_ids.insert(v.id.clone());
    }

    {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(30 * 60));
            loop {
                let dir = config::youtube_preview_cache_dir();
                let _ = tokio::task::spawn_blocking(move || {
                    preview::prune_thumbnail_cache(&dir);
                    player::prune_stale_mpv_files(&dir);
                })
                .await;
                ticker.tick().await;
            }
        });
    }

    if app.config.youtube.check_updates {
        let tx = app.tx.clone();
        tokio::spawn(async move {
            if let Some(tag) = update::newer_release().await {
                let _ = tx.send(app::AppEvent::UpdateAvailable(tag));
            }
        });
    }

    let deep_link = deep_link_id.map(|id| {
        let url = format!("https://www.youtube.com/watch?v={id}");
        models::Video {
            id: id.clone(),
            title: id,
            url,
            ..Default::default()
        }
    });

    let result = run_app(&mut terminal, &mut app, deep_link).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    if let Err(e) = result {
        eprintln!("Error: {}", e);
    }

    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Dependency check
// ─────────────────────────────────────────────────────────────────────────────

fn binary_exists(bin: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file())
}

/// Warn when yt-dlp predates the player clients vidi pins (see
/// [`player::YTDLP_CLIENTS`]). Older builds ignore unknown clients and fall back
/// to their own defaults, which is exactly the arrangement vidi stopped
/// trusting — so say so rather than letting playback fail mysteriously.
fn check_yt_dlp_version() {
    if !binary_exists("yt-dlp") {
        return;
    }
    let Ok(output) = std::process::Command::new("yt-dlp")
        .arg("--version")
        .output()
    else {
        return;
    };
    let Ok(stdout) = String::from_utf8(output.stdout) else {
        return;
    };
    let Some(version) = player::parse_ytdlp_version(&stdout) else {
        return;
    };
    if version >= player::MIN_YTDLP_VERSION {
        return;
    }
    let (min_major, min_minor, min_patch) = player::MIN_YTDLP_VERSION;
    eprintln!(
        "vidi: yt-dlp {}.{:02}.{:02} is older than {}.{:02}.{:02}.",
        version.0, version.1, version.2, min_major, min_minor, min_patch
    );
    eprintln!(
        "      vidi pins YouTube player clients that older yt-dlp builds ignore,\n\
         \x20     so playback and downloads may fail. Consider upgrading yt-dlp\n\
         \x20     (distro package, or `yt-dlp -U` for a standalone install)."
    );
}

/// Warn (to stderr) about missing external tools. Does not abort: the user may
/// only use a subset of features, or have a custom player configured.
fn check_dependencies(cfg: &config::Config) {
    use config::MenuPlatform;
    // (binary, why it's needed)
    let mut checks: Vec<(&str, &str)> = vec![(
        "yt-dlp",
        "YouTube/Twitch/Kick/PeerTube metadata and playback",
    )];
    if cfg.platform_enabled(MenuPlatform::Twitch) || cfg.platform_enabled(MenuPlatform::Kick) {
        checks.push(("streamlink", "Twitch/Kick live stream status and playback"));
    }
    // Honour the configured player binaries instead of assuming mpv.
    let player = cfg
        .youtube
        .player
        .split_whitespace()
        .next()
        .unwrap_or("mpv");
    if cfg.platform_enabled(MenuPlatform::Youtube) {
        checks.push((player, "video playback (PLAYER in vidi.conf)"));
    }
    let twitch_player = cfg.twitch.player.split_whitespace().next().unwrap_or("mpv");
    if cfg.platform_enabled(MenuPlatform::Twitch) && twitch_player != player {
        checks.push((twitch_player, "Twitch playback (PLAYER in twitch.conf)"));
    }
    let kick_player = cfg.kick.player.split_whitespace().next().unwrap_or("mpv");
    if cfg.platform_enabled(MenuPlatform::Kick)
        && kick_player != player
        && kick_player != twitch_player
    {
        checks.push((kick_player, "Kick playback (PLAYER in kick.conf)"));
    }

    let missing: Vec<(&str, &str)> = checks
        .into_iter()
        .filter(|(bin, _)| !binary_exists(bin))
        .collect();

    check_yt_dlp_version();

    if missing.is_empty() {
        return;
    }

    eprintln!("vidi: the following required tools were not found on your PATH:");
    for (bin, why) in &missing {
        eprintln!("  - {:<12} (needed for {})", bin, why);
    }
    eprintln!("Some features will not work until they are installed.");
    eprintln!("Starting in 2s… (Ctrl-C to abort)");
    std::thread::sleep(Duration::from_secs(2));
}

// ─────────────────────────────────────────────────────────────────────────────
// Main event loop
// ─────────────────────────────────────────────────────────────────────────────

async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    deep_link: Option<models::Video>,
) -> Result<()> {
    if let Some(video) = deep_link {
        app.dismiss_splash();
        events::play_video_directly(app, &video).await;
    }
    loop {
        if player::take_tui_suspended() {
            terminal.clear()?;
            // The restored screen has no kitty image on it any more.
            app.kitty_displayed = None;
        }

        // Time the draw so we can detect if it was unexpectedly slow.
        let draw_start = std::time::Instant::now();
        terminal.draw(|f| ui::render(f, app))?;
        let draw_slow = draw_start.elapsed() > Duration::from_millis(150);
        preview::kitty_update_display(app); // overlay kitty image AFTER ratatui draws

        // Drain async events first (non-blocking).
        // Track whether loading just cleared so we can discard buffered keypresses.
        let was_loading = app.loading.is_some();
        while let Ok(ev) = app.rx.try_recv() {
            events::handle_app_event(app, ev);
        }
        let loading_just_cleared = was_loading && app.loading.is_none();

        if app.should_quit {
            break;
        }

        // Discard any keyboard input buffered while the UI was busy (loading overlay
        // was shown, or the draw call itself was slow due to heavy rendering).
        if loading_just_cleared || draw_slow {
            while event::poll(Duration::ZERO)? {
                let _ = event::read();
            }
        } else if event::poll(Duration::from_millis(if app.splash_active() {
            40
        } else {
            100
        }))? {
            match event::read()? {
                Event::Key(key) => events::handle_key(app, key).await,
                Event::Mouse(m) => events::handle_mouse(app, m).await,
                _ => {}
            }
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}
