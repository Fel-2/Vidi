mod anim;
mod app;
mod chat;
mod config;
mod download;
mod events;
mod innertube;
mod kick;
mod models;
mod peertube;
mod player;
mod preview;
mod progress;
mod sponsorblock;
mod state_store;
mod stream_proxy;
mod subs_import;
mod twitch;
mod ui;
mod update;
mod youtube;

use anyhow::Result;
use crossterm::{
    event::{self, EnableMouseCapture, Event},
    execute,
    terminal::{enable_raw_mode, EnterAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::io::stdout;
use std::sync::OnceLock;
use std::time::Duration;

use app::App;

static MAIN_THREAD_ID: OnceLock<std::thread::ThreadId> = OnceLock::new();

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        player::restore_terminal();
    }
}

#[cfg(unix)]
fn install_signal_cleanup() {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return;
    };
    let Ok(mut int) = signal(SignalKind::interrupt()) else {
        return;
    };
    let Ok(mut hup) = signal(SignalKind::hangup()) else {
        return;
    };
    tokio::spawn(async move {
        let code = tokio::select! {
            _ = term.recv() => 143,
            _ = int.recv() => 130,
            _ = hup.recv() => 129,
        };
        player::terminate_active_children();
        player::restore_terminal();
        std::process::exit(code);
    });
}

#[cfg(not(unix))]
fn install_signal_cleanup() {}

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

    check_dependencies(&cfg).await;

    let _ = MAIN_THREAD_ID.set(std::thread::current().id());
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if MAIN_THREAD_ID.get() == Some(&std::thread::current().id()) {
            player::terminate_active_children();
            player::restore_terminal();
        }
        default_panic(info);
    }));

    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let _terminal_guard = TerminalGuard;
    install_signal_cleanup();

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(cfg);

    let saved = youtube::load_saved();
    for v in &saved.entries {
        app.saved_ids.insert(v.id.clone());
    }

    {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(30 * 60));
            loop {
                let cache_root = config::youtube_cache_dir();
                let preview_dir = config::youtube_preview_cache_dir();
                let _ = tokio::task::spawn_blocking(move || {
                    preview::prune_thumbnail_cache(&preview_dir);
                    player::prune_stale_mpv_files(&cache_root);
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
    drop(terminal);
    drop(_terminal_guard);

    if let Err(e) = result {
        eprintln!("Error: {}", e);
    }

    Ok(())
}

fn binary_exists(bin: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let path = dir.join(bin);
        let Ok(md) = std::fs::metadata(&path) else {
            return false;
        };
        if !md.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            md.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    })
}

async fn check_yt_dlp_version() {
    if !binary_exists("yt-dlp") {
        return;
    }
    let mut cmd = tokio::process::Command::new("yt-dlp");
    cmd.arg("--version");
    let Ok((status, stdout, _)) =
        player::run_command_with_timeout(cmd, Duration::from_secs(3)).await
    else {
        return;
    };
    if !status.success() {
        return;
    }
    let Ok(stdout) = String::from_utf8(stdout) else {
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

async fn check_dependencies(cfg: &config::Config) {
    use config::MenuPlatform;
    let mut checks: Vec<(&str, &str)> = vec![(
        "yt-dlp",
        "YouTube/Twitch/Kick/PeerTube metadata and playback",
    )];
    if cfg.platform_enabled(MenuPlatform::Twitch) || cfg.platform_enabled(MenuPlatform::Kick) {
        checks.push(("streamlink", "Twitch/Kick live stream status and playback"));
    }
    let player = cfg
        .youtube
        .player
        .split_whitespace()
        .next()
        .unwrap_or("mpv");
    if cfg.platform_enabled(MenuPlatform::Youtube) {
        checks.push((player, "video playback (PLAYER in vidi.conf)"));
        checks.push(("ffmpeg", "YouTube video and audio downloads"));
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

    check_yt_dlp_version().await;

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

async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    deep_link: Option<models::Video>,
) -> Result<()> {
    if let Some(video) = deep_link {
        app.dismiss_splash();
        events::play_video_directly(app, &video).await;
    }
    let mut dirty = true;
    loop {
        if player::take_tui_suspended() {
            terminal.clear()?;
            app.kitty_displayed = None;
            dirty = true;
        }

        if dirty {
            terminal.draw(|f| ui::render(f, app))?;
            preview::kitty_update_display(app);
            dirty = false;
        }

        while let Ok(ev) = app.rx.try_recv() {
            events::handle_app_event(app, ev);
            dirty = true;
        }

        if app.should_quit {
            break;
        }

        let splash = app.splash_active();
        let loading = app.loading.is_some();
        let timeout = if splash {
            Duration::from_millis(40)
        } else if loading {
            Duration::from_millis(80)
        } else {
            Duration::from_millis(200)
        };
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) => {
                    if key.kind != event::KeyEventKind::Release {
                        events::handle_key(app, key).await;
                    }
                    dirty = true;
                }
                Event::Mouse(m) => {
                    events::handle_mouse(app, m).await;
                    dirty = true;
                }
                Event::Resize(_, _) => {
                    terminal.clear()?;
                    app.kitty_displayed = None;
                    dirty = true;
                }
                _ => {}
            }
        }
        if splash || loading {
            dirty = true;
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}
