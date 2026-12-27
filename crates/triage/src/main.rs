use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use triage::{
    CloseSessionOutcome, LocalSessionApp, SessionView, session_size_from_terminal,
    styled_rows_match_visible_text,
};
use triage_core::judge::SessionJudgePolicy;
use triage_core::session::{
    InputControllerKind, SessionSize, StyledRow, TerminalColor, TerminalCursor, TerminalStyle,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod chat_ui;

const SIDEBAR_COLS: u16 = 28;
const UI_EVENT_POLL: Duration = Duration::from_millis(8);
fn main() -> Result<()> {
    let startup_mode = StartupMode::from_args(std::env::args_os().skip(1))?;
    if startup_mode == StartupMode::Help {
        println!("{}", StartupMode::HELP);
        return Ok(());
    }

    if let StartupMode::Pair {
        socket_path,
        device_code,
    } = startup_mode
    {
        run_pair(socket_path, device_code)?;
        return Ok(());
    }

    if let StartupMode::ClientReload {
        socket_path: _socket_path,
    } = &startup_mode
    {
        #[cfg(any(unix, windows))]
        {
            println!("Sending ReloadClientAssets command to triaged daemon...");
            notify_daemon_reload(_socket_path.clone(), true)?;
            return Ok(());
        }
        #[cfg(not(any(unix, windows)))]
        {
            bail!("Client asset reloading is not supported on this platform.");
        }
    }

    if let StartupMode::ClientUpgrade {
        socket_path: _socket_path,
        src,
    } = &startup_mode
    {
        if !src.exists() || !src.is_dir() {
            bail!(
                "Source directory does not exist or is not a directory: {}",
                src.display()
            );
        }

        let dest = triaged::http::default_override_dir()
            .context("failed to resolve web override directory")?;

        println!(
            "Upgrading web client assets from {} to {}...",
            src.display(),
            dest.display()
        );

        copy_dir_all(src, &dest).context("failed to copy client assets")?;
        println!("Assets successfully copied.");

        #[cfg(any(unix, windows))]
        {
            println!("Notifying triaged daemon to reload web cache...");
            notify_daemon_reload(_socket_path.clone(), false)?;
        }
        return Ok(());
    }

    let size = initial_session_size()?;
    let mut app = start_app(size, startup_mode).context("starting local session")?;
    let mut terminal = match TerminalSession::enter().context("starting terminal UI") {
        Ok(terminal) => terminal,
        Err(error) => {
            let _ = app.shutdown();
            return Err(error);
        }
    };

    let result = run(&mut terminal.terminal, &mut app);
    let shutdown_result = app.shutdown();
    terminal.restore()?;

    result?;
    shutdown_result.context("shutting down local session")?;
    Ok(())
}

fn copy_dir_all(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> io::Result<()> {
    std::fs::create_dir_all(&dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir_all(entry.path(), dst.as_ref().join(entry.file_name()))?;
        } else {
            std::fs::copy(entry.path(), dst.as_ref().join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn run_pair(socket_path: Option<PathBuf>, device_code: Option<String>) -> Result<()> {
    let path = socket_path.unwrap_or_else(triaged::ipc::default_socket_path);
    let endpoint = triaged::ipc::display_endpoint(&path);

    let code = match device_code {
        Some(code) if !code.trim().is_empty() => code.trim().to_string(),
        _ => {
            use std::io::{IsTerminal, Write};
            if !io::stdin().is_terminal() {
                bail!(
                    "Device code is required in non-interactive environments; usage: triage pair <device-code>"
                );
            }
            print!("Enter device code from Triage client: ");
            io::stdout().flush().context("flushing stdout")?;
            let mut input = String::new();
            io::stdin()
                .read_line(&mut input)
                .context("reading device code from stdin")?;
            let trimmed = input.trim();
            if trimmed.is_empty() {
                bail!("Device code is required; usage: triage pair [device-code]");
            }
            trimmed.to_string()
        }
    };

    let client = triaged::ipc::IpcClient::new(&path);
    let pin_info = client.approve_pairing_device_code(&code).with_context(|| {
        format!(
            "failed to approve pairing device code with daemon at {endpoint}. Is the daemon running as your user?"
        )
    })?;

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let remaining_secs = pin_info.expires_at.saturating_sub(now_unix);
    let mins = remaining_secs / 60;
    let secs = remaining_secs % 60;

    println!("\x1b[1;32mDevice code approved.\x1b[0m");
    println!();
    println!("  Pairing PIN: \x1b[1;36m{}\x1b[0m", pin_info.pin);
    if remaining_secs > 0 {
        println!("  Expires in:  {mins}m {secs:02}s");
    }
    println!();
    println!("Enter this PIN in the Triage client that displayed the device code.");

    Ok(())
}

#[cfg(any(unix, windows))]
fn start_app(size: SessionSize, startup_mode: StartupMode) -> Result<LocalSessionApp> {
    match startup_mode {
        StartupMode::Daemon { socket_path } => LocalSessionApp::connect(&socket_path, size)
            .with_context(|| {
                format!(
                    "connecting to the Triage daemon at {}; start triaged or pass --embedded for development mode",
                    triaged::ipc::display_endpoint(&socket_path)
                )
            }),
        StartupMode::Embedded => {
            tracing::warn!("starting embedded local session manager");
            LocalSessionApp::start(size)
        }
        StartupMode::Pair { .. } => unreachable!("pair mode exits before startup"),
        StartupMode::Help => unreachable!("help mode exits before startup"),
        StartupMode::ClientReload { .. } | StartupMode::ClientUpgrade { .. } => {
            unreachable!("client subcommands exit before starting app")
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn start_app(size: SessionSize, startup_mode: StartupMode) -> Result<LocalSessionApp> {
    match startup_mode {
        StartupMode::Daemon { .. } => {
            bail!(
                "daemon socket mode requires the local IPC transport, which is unavailable on this platform; pass --embedded for development mode"
            )
        }
        StartupMode::Embedded => LocalSessionApp::start(size),
        StartupMode::Pair { .. } => unreachable!("pair mode exits before startup"),
        StartupMode::Help => unreachable!("help mode exits before startup"),
        StartupMode::ClientReload { .. } | StartupMode::ClientUpgrade { .. } => {
            unreachable!("client subcommands exit before starting app")
        }
    }
}

/// Tell a running daemon to reload its in-memory web-asset cache.
///
/// `required` controls failure handling and matches the two call sites: `client
/// reload` is an explicit request, so a failure is a hard error with an "is the
/// daemon running?" hint; `client upgrade` notifies best-effort after copying
/// assets, so a failure is a benign note (the daemon picks up the new assets when
/// it next starts). This attempts the connect on both platforms rather than
/// pre-checking the path, because on Windows the endpoint is a named pipe with no
/// filesystem entry to stat — the connect itself is the only honest liveness test.
#[cfg(any(unix, windows))]
fn notify_daemon_reload(socket_path: Option<PathBuf>, required: bool) -> Result<()> {
    let path = socket_path.unwrap_or_else(triaged::ipc::default_socket_path);
    let endpoint = triaged::ipc::display_endpoint(&path);
    let client = triaged::ipc::IpcClient::new(path);
    match client.reload_client_assets() {
        Ok(()) => {
            println!("Successfully reloaded the daemon web-asset cache at {endpoint}.");
            Ok(())
        }
        Err(error) if required => Err(error.context(format!(
            "failed to reach the Triage daemon at {endpoint}. Is the daemon running?"
        ))),
        Err(error) => {
            println!(
                "Daemon at {endpoint} not reachable ({error}); new assets will load when it next starts."
            );
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StartupMode {
    Daemon {
        socket_path: PathBuf,
    },
    Embedded,
    Pair {
        socket_path: Option<PathBuf>,
        device_code: Option<String>,
    },
    ClientReload {
        socket_path: Option<PathBuf>,
    },
    ClientUpgrade {
        socket_path: Option<PathBuf>,
        src: PathBuf,
    },
    Help,
}

impl StartupMode {
    const HELP: &'static str = "\
usage: triage [--socket <path>] [--embedded] [pair [device-code]] [client reload] [client upgrade --src <dir>]

Options:
  pair [device-code] Approve a client pairing device code and display the pairing PIN
  client reload      Reload in-memory web asset cache inside running daemon
  client upgrade     Upgrade web client assets from a source directory
  --src <dir>        Source directory for web client upgrade (required for client upgrade)
  --socket <path>    Connect to a daemon control socket at <path>
                     (Unix domain socket on Unix, named pipe on Windows)
  --embedded         Run an isolated in-process session manager
  -h, --help         Print this help text

By default triage connects to the running daemon (Unix domain socket on Unix,
named pipe on Windows). Use --embedded for an isolated in-process session
manager when no daemon is running.";

    fn from_args(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut mode = None;
        let mut socket_path = None;
        let mut src_path = None;
        let mut args = args.into_iter().peekable();

        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("pair") | Some("--pair") => {
                    let device_code = if let Some(next) = args.peek() {
                        if let Some(s) = next.to_str() {
                            if !s.starts_with('-') {
                                let code = s.to_string();
                                args.next();
                                Some(code)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if mode
                        .replace(StartupMode::Pair {
                            socket_path: None,
                            device_code,
                        })
                        .is_some()
                    {
                        bail!("cannot combine multiple modes; pass --help for usage");
                    }
                }
                Some("client") => {
                    let Some(subcmd) = args.next() else {
                        bail!(
                            "client requires a subcommand (reload or upgrade); pass --help for usage"
                        );
                    };
                    match subcmd.to_str() {
                        Some("reload") => {
                            if mode
                                .replace(StartupMode::ClientReload { socket_path: None })
                                .is_some()
                            {
                                bail!("cannot combine multiple modes; pass --help for usage");
                            }
                        }
                        Some("upgrade") => {
                            if mode
                                .replace(StartupMode::ClientUpgrade {
                                    socket_path: None,
                                    src: PathBuf::new(),
                                })
                                .is_some()
                            {
                                bail!("cannot combine multiple modes; pass --help for usage");
                            }
                        }
                        Some(other) => {
                            bail!("unknown client subcommand {other}; reload or upgrade")
                        }
                        None => bail!("unexpected non-UTF-8 client subcommand"),
                    }
                }
                Some("--src") => {
                    let Some(val) = args.next() else {
                        bail!("--src option requires a source directory path");
                    };
                    src_path = Some(PathBuf::from(val));
                }
                Some("--embedded") => {
                    if mode.replace(StartupMode::Embedded).is_some() {
                        bail!("cannot combine multiple modes; pass --help for usage");
                    }
                }
                Some("--socket") => {
                    if socket_path.is_some() {
                        bail!("--socket can only be passed once; pass --help for usage");
                    }
                    let Some(path) = args.next() else {
                        bail!("--socket requires a path; pass --help for usage");
                    };
                    socket_path = Some(PathBuf::from(path));
                }
                Some("--help") | Some("-h") => return Ok(StartupMode::Help),
                Some(flag) if flag.starts_with('-') => {
                    bail!("unknown option {flag}; pass --help for usage")
                }
                Some(value) => bail!("unexpected argument {value}; pass --help for usage"),
                None => bail!(
                    "unexpected non-UTF-8 argument {}; pass socket paths with --socket or pass --help for usage",
                    display_os_str(&arg)
                ),
            }
        }

        if mode == Some(StartupMode::Embedded) && socket_path.is_some() {
            bail!("--embedded cannot be combined with --socket; pass --help for usage");
        }

        match mode {
            Some(StartupMode::Pair { device_code, .. }) => Ok(StartupMode::Pair {
                socket_path,
                device_code,
            }),
            Some(StartupMode::ClientReload { .. }) => Ok(StartupMode::ClientReload { socket_path }),
            Some(StartupMode::ClientUpgrade { .. }) => {
                let Some(src) = src_path else {
                    bail!("client upgrade requires a source directory via --src <path>");
                };
                Ok(StartupMode::ClientUpgrade { socket_path, src })
            }
            Some(other) => {
                if socket_path.is_some() && other == StartupMode::Embedded {
                    bail!("--embedded cannot be combined with --socket; pass --help for usage");
                }
                Ok(other)
            }
            None => {
                if let Some(socket_path) = socket_path {
                    Ok(StartupMode::Daemon { socket_path })
                } else {
                    Ok(default_startup_mode())
                }
            }
        }
    }
}

#[cfg(any(unix, windows))]
fn default_startup_mode() -> StartupMode {
    StartupMode::Daemon {
        socket_path: triaged::ipc::default_socket_path(),
    }
}

#[cfg(not(any(unix, windows)))]
fn default_startup_mode() -> StartupMode {
    StartupMode::Embedded
}

fn display_os_str(value: &OsStr) -> String {
    value.to_string_lossy().into_owned()
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>, app: &mut LocalSessionApp) -> Result<()> {
    let mut sidebar_visible = true;
    let mut pending_confirmation = None;
    let mut terminal_area = Rect::default();
    let mut sidebar_content_width_px = usize::from(SIDEBAR_COLS.saturating_sub(1));
    let mut selection = None;
    let mut needs_draw = true;
    let mut sidebar_scroll_offset = 0usize;
    let mut last_sidebar_scroll_tick = Instant::now();
    let mut settings: Option<SettingsOverlay> = None;
    let mut paste_decoder = BracketedPasteKeyDecoder::default();
    let mut pending_events = VecDeque::new();
    let mut chat_ui = chat_ui::ChatUiState::new();

    loop {
        // Cheap non-blocking drain of the background poller's channel; the
        // blocking IPC round-trip happens on the poller thread.
        needs_draw |= app.refresh_update_status();
        needs_draw |= app.refresh_rail_metadata();
        needs_draw |= chat_ui.maybe_poll(app);

        if sidebar_visible
            && selected_sidebar_context_overflows(app, sidebar_content_width_px)
            && last_sidebar_scroll_tick.elapsed() >= Duration::from_millis(250)
        {
            sidebar_scroll_offset = sidebar_scroll_offset.saturating_add(1);
            last_sidebar_scroll_tick = Instant::now();
            needs_draw = true;
        }

        needs_draw |= app.drain_events();
        if needs_draw {
            if !chat_ui.open && terminal_area.height > 0 {
                app.ensure_selected_styled_rows(usize::from(terminal_area.height));
            }
            terminal.draw(|frame| {
                let layout = draw(
                    frame,
                    app,
                    &DrawState {
                        sidebar_visible,
                        pending_confirmation,
                        selection,
                        sidebar_scroll_offset,
                        settings,
                        chat_ui: &chat_ui,
                    },
                );
                terminal_area = layout.terminal_area;
                if layout.sidebar_content_width > 0 {
                    sidebar_content_width_px = layout.sidebar_content_width;
                }
            })?;
            needs_draw = false;
        }

        let next_event = if let Some(ev) = pending_events.pop_front() {
            ev
        } else if !event::poll(UI_EVENT_POLL)? {
            pending_events.extend(paste_decoder.flush_expired(Instant::now()));
            let Some(ev) = pending_events.pop_front() else {
                continue;
            };
            ev
        } else {
            let raw = event::read()?;
            if matches!(raw, Event::Key(key) if key.kind != KeyEventKind::Press) {
                continue;
            }
            if cfg!(windows) {
                pending_events.extend(paste_decoder.push(raw, Instant::now()));
                let Some(ev) = pending_events.pop_front() else {
                    continue;
                };
                ev
            } else {
                raw
            }
        };

        // The `Event::Mouse` arm's inner `if` can't become a match guard (it
        // uses `?`), so this newer-clippy collapse suggestion doesn't apply.
        #[allow(clippy::collapsible_match)]
        match next_event {
            Event::Key(key) if key.kind != KeyEventKind::Press => {}
            Event::Key(key) if should_exit(key) => {
                needs_draw = true;
                if app.exits_by_shutting_down_sessions() {
                    if pending_confirmation == Some(Confirmation::Exit) {
                        return Ok(());
                    }
                    pending_confirmation = Some(Confirmation::Exit);
                    continue;
                }
                return Ok(());
            }
            // Placed after the exit arm so Ctrl-Q still works, and before every
            // other arm so no keystroke reaches the PTY behind the overlay.
            Event::Key(key) if settings.is_some() => {
                needs_draw = true;
                match settings_key(key) {
                    SettingsAction::None => {}
                    SettingsAction::Close => settings = None,
                    SettingsAction::Policy(policy) => {
                        app.set_selected_judge_policy(policy);
                        settings = Some(SettingsOverlay {
                            judge: app.selected_judge_policy(),
                        });
                    }
                }
            }
            Event::Key(key) if chat_ui.open => {
                needs_draw = true;
                pending_confirmation = None;
                #[cfg(windows)]
                if chat_ui.focus == chat_ui::ChatFocus::Composer && is_explicit_paste_chord(key) {
                    if let Some(text) = read_windows_clipboard() {
                        chat_ui.handle_paste(&text);
                    }
                    continue;
                }
                match chat_ui.handle_key(key, app) {
                    chat_ui::ChatKeyOutcome::Consumed => {}
                    chat_ui::ChatKeyOutcome::CloseChat
                    | chat_ui::ChatKeyOutcome::JumpToSession(_) => {
                        sidebar_scroll_offset = 0;
                        last_sidebar_scroll_tick = Instant::now();
                    }
                }
            }
            Event::Key(key) => match key_to_command(key) {
                Some(AppCommand::New) => {
                    needs_draw = true;
                    sidebar_scroll_offset = 0;
                    last_sidebar_scroll_tick = Instant::now();
                    pending_confirmation = None;
                    selection = None;
                    app.create_session(current_session_size(sidebar_visible)?);
                }
                Some(AppCommand::Close) => {
                    needs_draw = true;
                    if pending_confirmation != Some(Confirmation::CloseSession) {
                        pending_confirmation = Some(Confirmation::CloseSession);
                        continue;
                    }
                    pending_confirmation = None;
                    selection = None;
                    match app.close_selected_session() {
                        CloseSessionOutcome::ClosedLastSession => return Ok(()),
                        CloseSessionOutcome::Closed => {
                            sidebar_scroll_offset = 0;
                            last_sidebar_scroll_tick = Instant::now();
                        }
                        CloseSessionOutcome::NotClosed => {}
                    }
                }
                Some(AppCommand::Next) => {
                    needs_draw = true;
                    sidebar_scroll_offset = 0;
                    last_sidebar_scroll_tick = Instant::now();
                    pending_confirmation = None;
                    selection = None;
                    app.select_next_session();
                }
                Some(AppCommand::Previous) => {
                    needs_draw = true;
                    sidebar_scroll_offset = 0;
                    last_sidebar_scroll_tick = Instant::now();
                    pending_confirmation = None;
                    selection = None;
                    app.select_previous_session();
                }
                Some(AppCommand::ToggleSidebar) => {
                    needs_draw = true;
                    pending_confirmation = None;
                    selection = None;
                    sidebar_visible = !sidebar_visible;
                    app.resize(current_session_size(sidebar_visible)?);
                }
                Some(AppCommand::OpenSettings) => {
                    needs_draw = true;
                    pending_confirmation = None;
                    selection = None;
                    // Read the policy once here, on open, rather than per frame:
                    // it is a blocking round trip to the daemon.
                    settings = Some(SettingsOverlay {
                        judge: app.selected_judge_policy(),
                    });
                }
                Some(AppCommand::ToggleChat) => {
                    needs_draw = true;
                    pending_confirmation = None;
                    selection = None;
                    chat_ui.open_chat(app);
                }
                Some(AppCommand::ScrollUp) => {
                    needs_draw = true;
                    pending_confirmation = None;
                    selection = None;
                    app.scroll_selected(terminal_page_scroll_lines(terminal_area));
                }
                Some(AppCommand::ScrollDown) => {
                    needs_draw = true;
                    pending_confirmation = None;
                    selection = None;
                    app.scroll_selected(-terminal_page_scroll_lines(terminal_area));
                }
                None => {
                    needs_draw = true;
                    pending_confirmation = None;
                    if copy_selection_on_control_c(
                        key,
                        app.view(),
                        terminal_area,
                        &mut selection,
                        terminal.backend_mut(),
                    )? {
                        continue;
                    }
                    selection = None;
                    #[cfg(windows)]
                    if is_explicit_paste_chord(key) {
                        if let Some(text) = read_windows_clipboard() {
                            needs_draw = true;
                            pending_confirmation = None;
                            app.refresh_selected_snapshot();
                            app.write_input(paste_input(
                                &text,
                                app.view().snapshot.bracketed_paste_enabled,
                            ));
                        }
                        continue;
                    }
                    if let Some(bytes) = key_to_input(key) {
                        app.write_input(bytes);
                    }
                }
            },
            Event::Resize(cols, rows) => {
                needs_draw = true;
                pending_confirmation = None;
                selection = None;
                app.resize(session_size_from_app_terminal(rows, cols, sidebar_visible));
            }
            // Forward pastes into the chat composer when the chat overlay is active;
            // drop clicks and pastes targeting the underlying PTY while overlays are open.
            Event::Paste(text) if settings.is_none() && chat_ui.open => {
                if chat_ui.handle_paste(&text) {
                    needs_draw = true;
                }
            }
            Event::Paste(_) | Event::Mouse(_) if settings.is_some() || chat_ui.open => {}
            Event::Paste(text) => {
                needs_draw = true;
                pending_confirmation = None;
                selection = None;
                app.refresh_selected_snapshot();
                app.write_input(paste_input(
                    &text,
                    app.view().snapshot.bracketed_paste_enabled,
                ));
            }
            Event::Mouse(mouse) => {
                if handle_mouse_event(
                    mouse,
                    terminal_area,
                    app,
                    &mut selection,
                    terminal.backend_mut(),
                )? {
                    needs_draw = true;
                    pending_confirmation = None;
                }
            }
            _ => {}
        }
    }
}

struct DrawLayout {
    terminal_area: Rect,
    sidebar_content_width: usize,
}

struct DrawState<'a> {
    sidebar_visible: bool,
    pending_confirmation: Option<Confirmation>,
    selection: Option<TerminalSelection>,
    sidebar_scroll_offset: usize,
    settings: Option<SettingsOverlay>,
    chat_ui: &'a chat_ui::ChatUiState,
}

fn draw(
    frame: &mut ratatui::Frame<'_>,
    app: &LocalSessionApp,
    state: &DrawState<'_>,
) -> DrawLayout {
    // An optional one-row update banner sits above the content; the status line
    // stays pinned to the bottom.
    // Two fixed-size constraint arrays avoid a per-frame `Vec` allocation in
    // this hot redraw path.
    let show_banner = app.update_available();
    let (content_area, status_area) = if show_banner {
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(frame.area());
        draw_update_banner(frame, root[0], app);
        (root[1], root[2])
    } else {
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(frame.area());
        (root[0], root[1])
    };

    let (terminal_area, rendered_sidebar_width) = if state.sidebar_visible {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(SIDEBAR_COLS), Constraint::Min(20)])
            .split(content_area);
        draw_sidebar(
            frame,
            body[0],
            app,
            state.sidebar_scroll_offset,
            state.chat_ui,
        );
        if state.chat_ui.open {
            state.chat_ui.draw_chat(frame, body[1]);
        } else {
            draw_terminal(frame, body[1], app.view(), state.selection);
        }
        (body[1], sidebar_content_width(body[0]))
    } else {
        if state.chat_ui.open {
            state.chat_ui.draw_chat(frame, content_area);
        } else {
            draw_terminal(frame, content_area, app.view(), state.selection);
        }
        (content_area, 0)
    };

    // Drawn last so it sits above the terminal pane.
    if let Some(settings) = state.settings {
        draw_settings(frame, terminal_area, app, settings);
    }

    draw_status(
        frame,
        status_area,
        app.view(),
        app.last_error(),
        state.pending_confirmation,
        state.chat_ui.unread_totals(),
    );
    DrawLayout {
        terminal_area,
        sidebar_content_width: rendered_sidebar_width,
    }
}

/// What a keystroke did to the settings overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsAction {
    /// Consumed, nothing to do.
    None,
    /// Close the overlay.
    Close,
    /// Apply a policy: `Some` pins the session on or off, `None` clears the
    /// override so it follows the configured default. Mirrors the three-state
    /// `set_session_judge_policy` shape used everywhere else.
    Policy(Option<bool>),
}

/// Routes a keystroke inside the settings overlay.
///
/// Every key is consumed while the overlay is open, including ones with no
/// meaning here. That is the point: a keystroke must never fall through to the
/// PTY while a modal is up, or typing `q` at the settings screen would land in
/// the shell behind it.
fn settings_key(key: KeyEvent) -> SettingsAction {
    match key.code {
        KeyCode::Esc | KeyCode::F(5) => SettingsAction::Close,
        KeyCode::Char('q') | KeyCode::Char('Q') => SettingsAction::Close,
        KeyCode::Char('y') | KeyCode::Char('Y') => SettingsAction::Policy(Some(true)),
        KeyCode::Char('n') | KeyCode::Char('N') => SettingsAction::Policy(Some(false)),
        KeyCode::Char('r') | KeyCode::Char('R') => SettingsAction::Policy(None),
        _ => SettingsAction::None,
    }
}

/// Centers a fixed-size box inside `area`, shrinking to fit a small terminal.
fn centered_overlay(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

/// Draws the per-session settings overlay over the terminal pane.
fn draw_settings(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &LocalSessionApp,
    overlay: SettingsOverlay,
) {
    const WIDTH: u16 = 62;
    const HEIGHT: u16 = 11;
    let popup = centered_overlay(area, WIDTH, HEIGHT);

    // Clear first: without it the terminal contents behind the popup bleed
    // through wherever our own spans don't paint a cell.
    frame.render_widget(Clear, popup);

    let view = app.view();
    let card = sidebar_card_fields(view, app.selected_judge_policy());
    let session_id = view.session_id.as_str();
    let session_label = if card.title_compact == session_id {
        session_id.to_string()
    } else {
        format!("{} ({session_id})", card.title_compact)
    };
    let state_style = match overlay.judge {
        Some(policy) if policy.effective => Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD),
        Some(_) => Style::default().fg(Color::Yellow),
        None => Style::default().fg(Color::DarkGray),
    };
    let state_text = overlay.judge_label();

    let body = vec![
        Line::from(vec![
            Span::styled("Session  ", Style::default().fg(Color::DarkGray)),
            Span::raw(session_label),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("Auto-approve agent tool calls  "),
            Span::styled(state_text, state_style),
        ]),
        Line::from(""),
        Line::from(vec![Span::styled(
            "  y  turn on for this session",
            Style::default().fg(Color::Gray),
        )]),
        Line::from(vec![Span::styled(
            "  n  turn off for this session",
            Style::default().fg(Color::Gray),
        )]),
        Line::from(vec![Span::styled(
            "  r  follow the configured default",
            Style::default().fg(Color::Gray),
        )]),
        Line::from(""),
        Line::from(vec![Span::styled(
            "  Esc  close",
            Style::default().fg(Color::DarkGray),
        )]),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Settings ")
        .title_style(Style::default().add_modifier(Modifier::BOLD));
    frame.render_widget(Paragraph::new(body).block(block), popup);
}

/// A single-row "update available" banner. Read-only for now: it names the
/// newer version and where to get it. The in-app update action arrives in a
/// later phase.
fn draw_update_banner(frame: &mut ratatui::Frame<'_>, area: Rect, app: &LocalSessionApp) {
    let text = format!(
        "⬆ Update available: Triage {latest} (you have {current}) — github.com/hyeons-lab/triage/releases",
        latest = app.latest_version().unwrap_or("a newer version"),
        current = app.server_version(),
    );
    let banner = Paragraph::new(text).style(
        Style::default()
            .fg(Color::Black)
            .bg(Color::Green)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_widget(banner, area);
}

fn draw_sidebar(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    app: &LocalSessionApp,
    scroll_offset: usize,
    chat_ui: &chat_ui::ChatUiState,
) {
    let content_width = sidebar_content_width(area);
    let (unread, mentions) = chat_ui.unread_totals();
    let show_chat_summary = area.height >= 8 && (!chat_ui.channels.is_empty() || unread > 0);
    let (sessions_area, chat_footer_area) = if show_chat_summary {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(4)])
            .split(area);
        (split[0], Some(split[1]))
    } else {
        (area, None)
    };

    let rows = sidebar_visible_rows(
        app.session_entries(),
        app.selected_index(),
        content_width,
        scroll_offset,
        usize::from(sessions_area.height),
    );

    frame.render_widget(
        Paragraph::new(rows).block(Block::default().borders(Borders::RIGHT)),
        sessions_area,
    );

    if let Some(footer) = chat_footer_area {
        let summary_line = if mentions > 0 {
            format!("Chat (F6): {unread} unread @{mentions}")
        } else if unread > 0 {
            format!("Chat (F6): {unread} unread")
        } else {
            format!("Chat (F6): {} ch", chat_ui.channels.len())
        };
        let mut footer_lines = vec![Line::from(Span::styled(
            truncate_to_width(summary_line, content_width),
            Style::default()
                .fg(if unread > 0 {
                    Color::Yellow
                } else {
                    Color::Cyan
                })
                .add_modifier(Modifier::BOLD),
        ))];
        for ch in chat_ui.channels.iter().take(2) {
            let name = crate::chat_ui::sanitize_terminal_text(&ch.channel.name);
            let badge = if ch.channel.unread_count > 0 {
                format!(" ({})", ch.channel.unread_count)
            } else {
                String::new()
            };
            let prefix = if ch.channel.kind == triage_core::chat::ChannelKind::Direct {
                if name.starts_with('@') { "" } else { "@" }
            } else {
                "#"
            };
            footer_lines.push(Line::from(truncate_to_width(
                format!("  {prefix}{name}{badge}"),
                content_width,
            )));
        }
        frame.render_widget(
            Paragraph::new(footer_lines)
                .block(Block::default().borders(Borders::TOP | Borders::RIGHT)),
            footer,
        );
    }
}

fn sidebar_visible_rows<'a>(
    sessions: impl Iterator<Item = (&'a SessionView, Option<SessionJudgePolicy>)>,
    selected: usize,
    width: usize,
    scroll_offset: usize,
    visible_height: usize,
) -> Vec<Line<'static>> {
    if visible_height == 0 {
        return Vec::new();
    }

    let mut selected_start = 0usize;
    let mut selected_end = 0usize;
    let rows = sessions.enumerate().fold(
        Vec::<Line<'static>>::new(),
        |mut rows, (index, (view, judge_policy))| {
            let start = rows.len();
            rows.extend(session_sidebar_rows(
                index,
                selected,
                view,
                judge_policy,
                width,
                scroll_offset,
            ));
            if index == selected {
                selected_start = start;
                selected_end = rows.len();
            }
            rows
        },
    );

    let start = sidebar_viewport_start(rows.len(), selected_start, selected_end, visible_height);
    rows.into_iter().skip(start).take(visible_height).collect()
}

fn sidebar_viewport_start(
    total_rows: usize,
    selected_start: usize,
    selected_end: usize,
    visible_height: usize,
) -> usize {
    if visible_height == 0 || total_rows <= visible_height {
        return 0;
    }

    let max_start = total_rows - visible_height;
    if selected_end.saturating_sub(selected_start) >= visible_height {
        return selected_start.min(max_start);
    }
    selected_end.saturating_sub(visible_height).min(max_start)
}

fn sidebar_content_width(area: Rect) -> usize {
    usize::from(area.width.saturating_sub(1))
}

struct SidebarActivity {
    prefix: &'static str,
    text: String,
    style: Style,
}

struct SidebarCardFields {
    title_compact: String,
    title_full: String,
    suffix: String,
    meta: Option<String>,
    activity: Option<SidebarActivity>,
}

fn is_windows_drive_designator(part: &str) -> bool {
    part.len() == 2 && part.as_bytes()[1] == b':' && part.as_bytes()[0].is_ascii_alphabetic()
}

fn split_cross_platform_path(path: &Path) -> Vec<String> {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .or_else(|| raw.strip_prefix(r"\\.\"))
        .unwrap_or(&raw);
    stripped
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn cross_platform_path_leaf(path: &Path) -> Option<String> {
    let parts = split_cross_platform_path(path);
    let leaf = parts.last()?;
    // Ignore bare Windows drive designators like `C:` that carry no folder name.
    if is_windows_drive_designator(leaf) {
        return None;
    }
    Some(leaf.clone())
}

fn is_uninformative_cwd(path: &Path) -> bool {
    let parts = split_cross_platform_path(path);
    let Some(leaf) = cross_platform_path_leaf(path) else {
        return true;
    };
    let is_windows_system_tree = parts
        .first()
        .is_some_and(|first| is_windows_drive_designator(first))
        && parts
            .get(1)
            .is_some_and(|second| second.eq_ignore_ascii_case("windows"));
    let lower_leaf = leaf.to_ascii_lowercase();
    is_windows_system_tree
        && matches!(
            lower_leaf.as_str(),
            "windows" | "system32" | "syswow64" | "sysnative"
        )
}

fn meaningful_cwd_leaf(path: &Path) -> Option<String> {
    if is_uninformative_cwd(path) {
        None
    } else {
        cross_platform_path_leaf(path)
    }
}

fn collapse_single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_default_branch(branch: &str) -> bool {
    matches!(branch, "main" | "master")
}

fn sidebar_card_fields(
    view: &SessionView,
    judge_policy: Option<SessionJudgePolicy>,
) -> SidebarCardFields {
    let context = view.snapshot.context.as_ref();
    let repo_name = context
        .and_then(|c| {
            c.repository_root
                .as_deref()
                .or(c.worktree_root.as_deref())
                .and_then(cross_platform_path_leaf)
        })
        .filter(|s| !s.is_empty());
    let worktree_name = context
        .and_then(|c| c.distinct_worktree_root())
        .and_then(cross_platform_path_leaf)
        .filter(|s| !s.is_empty());
    let branch_full = context
        .and_then(|c| c.branch.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let branch_short = branch_full.map(|b| b.rsplit('/').next().unwrap_or(b));
    let cwd_leaf = view
        .snapshot
        .current_working_directory
        .as_deref()
        .and_then(meaningful_cwd_leaf);
    let custom_label = view
        .custom_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut used_branch_in_title = false;
    let (title_compact, title_full) = if let Some(label) = custom_label {
        (label.to_string(), label.to_string())
    } else if let Some(wt) = worktree_name.as_deref() {
        (wt.to_string(), wt.to_string())
    } else if let (Some(full), Some(short)) = (branch_full, branch_short)
        && (!is_default_branch(full) || repo_name.is_none())
    {
        used_branch_in_title = true;
        (short.to_string(), full.to_string())
    } else if let Some(repo) = repo_name.as_deref() {
        (repo.to_string(), repo.to_string())
    } else if let Some(dir) = cwd_leaf.as_deref() {
        (dir.to_string(), dir.to_string())
    } else if let Some(agent) = view.snapshot.agent.as_ref() {
        let badge = agent_badge_text(agent);
        (badge.clone(), badge)
    } else {
        let id = view.session_id.as_str().to_string();
        (id.clone(), id)
    };

    let mut suffix = String::new();
    if view.snapshot.pending_approval {
        suffix.push_str(" [!]");
    }
    if view.snapshot.exited {
        suffix.push_str(" [exit]");
    }
    // Use plain ASCII badges (never emoji that degrade to `*` on console fonts)
    // and omit them on default un-overridden plain shells.
    if let Some(policy) = judge_policy
        && (policy.explicit.is_some() || view.snapshot.agent.is_some())
    {
        suffix.push_str(if policy.effective {
            " [auto]"
        } else {
            " [ask]"
        });
    }

    let mut meta_parts = Vec::new();
    if let Some(agent) = &view.snapshot.agent {
        let badge = agent_badge_text(agent);
        if !badge.eq_ignore_ascii_case(&title_full) {
            meta_parts.push(badge);
        }
    } else if view
        .lease
        .holder
        .as_ref()
        .is_some_and(|holder| holder.kind == InputControllerKind::Agent)
    {
        meta_parts.push("agent".to_string());
    }

    if context.is_some() {
        if let Some(repo) = repo_name.as_deref()
            && !repo.eq_ignore_ascii_case(&title_full)
        {
            meta_parts.push(repo.to_string());
        }
        if let Some(short) = branch_short
            && !used_branch_in_title
            && !short.eq_ignore_ascii_case(&title_full)
        {
            meta_parts.push(short.to_string());
        }
    } else if let Some(dir) = cwd_leaf.as_deref()
        && !dir.eq_ignore_ascii_case(&title_full)
    {
        meta_parts.push(dir.to_string());
    }

    let meta = (!meta_parts.is_empty()).then(|| meta_parts.join(" · "));

    let activity = if view.snapshot.pending_approval {
        let reason = view
            .snapshot
            .pending_approval_reason
            .as_deref()
            .map(collapse_single_line)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "approval needed".to_string());
        Some(SidebarActivity {
            prefix: "  ! ",
            text: reason,
            style: Style::default().fg(Color::Yellow),
        })
    } else {
        view.snapshot
            .snippet
            .as_deref()
            .map(collapse_single_line)
            .filter(|s| !s.is_empty())
            .map(|text| SidebarActivity {
                prefix: "  ",
                text,
                style: Style::default().fg(Color::Gray),
            })
    };

    SidebarCardFields {
        title_compact,
        title_full,
        suffix,
        meta,
        activity,
    }
}

fn format_sidebar_row(
    prefix: &str,
    value: &str,
    suffix: &str,
    width: usize,
    selected: bool,
    scroll_offset: usize,
) -> String {
    let chrome_width = UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(suffix);
    if chrome_width >= width {
        return truncate_to_width(format!("{prefix}{value}{suffix}"), width);
    }
    let value_budget = width - chrome_width;
    let rendered_value = if selected {
        scrolling_value(value, value_budget, scroll_offset)
    } else {
        compact_value(value, value_budget)
    };
    truncate_to_width(format!("{prefix}{rendered_value}{suffix}"), width)
}

fn session_sidebar_rows(
    index: usize,
    selected: usize,
    view: &SessionView,
    judge_policy: Option<SessionJudgePolicy>,
    width: usize,
    scroll_offset: usize,
) -> Vec<Line<'static>> {
    let is_selected = index == selected;
    let marker = if is_selected { "> " } else { "  " };
    let title_style = if is_selected {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else if view.snapshot.pending_approval {
        Style::default()
            .fg(Color::LightRed)
            .add_modifier(Modifier::BOLD)
    } else if view.snapshot.exited {
        Style::default().fg(Color::DarkGray)
    } else {
        Style::default()
    };

    let card = sidebar_card_fields(view, judge_policy);
    let title_source = if is_selected {
        &card.title_full
    } else {
        &card.title_compact
    };
    let title_line = format_sidebar_row(
        marker,
        title_source,
        &card.suffix,
        width,
        is_selected,
        scroll_offset,
    );

    let mut rows = vec![Line::from(Span::styled(title_line, title_style))];
    if let Some(meta) = card.meta {
        let meta_style = if is_selected {
            Style::default().fg(Color::Gray)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let meta_line = format_sidebar_row("  ", &meta, "", width, is_selected, scroll_offset);
        rows.push(Line::from(Span::styled(meta_line, meta_style)));
    }
    if let Some(activity) = card.activity {
        let activity_line = format_sidebar_row(
            activity.prefix,
            &activity.text,
            "",
            width,
            is_selected,
            scroll_offset,
        );
        rows.push(Line::from(Span::styled(activity_line, activity.style)));
    }
    rows.push(Line::from(""));
    rows
}

/// Sidebar badge for the observed foreground agent: kind plus a short
/// conversation id, or `(recent)` when only the kind is known (restore
/// falls back to the agent's most-recent conversation).
fn agent_badge_text(agent: &triage_core::agent::AgentAttachment) -> String {
    let kind = agent.kind.primary_binary();
    match agent.conversation_id.as_deref() {
        Some(id) if !id.is_empty() => {
            format!("{kind} {}", id.chars().take(8).collect::<String>())
        }
        _ => format!("{kind} (recent)"),
    }
}

/// Collects the longest leading run of `value` whose terminal display width
/// fits within `budget` cells.
fn take_prefix_width(value: &str, budget: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in value.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        out.push(ch);
    }
    out
}

/// Like [`take_prefix_width`] but keeps the trailing run instead.
fn take_suffix_width(value: &str, budget: usize) -> String {
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0;
    for ch in value.chars().rev() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        tail.push(ch);
    }
    tail.into_iter().rev().collect()
}

fn truncate_to_width(value: String, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(value.as_str()) <= width {
        return value;
    }
    if width == 1 {
        return "~".to_string();
    }

    let mut truncated = take_prefix_width(&value, width - 1);
    truncated.push('~');
    truncated
}

fn compact_value(value: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(value) <= width {
        return value.to_string();
    }
    if width <= 3 {
        return take_prefix_width(value, width);
    }

    let budget = width - 1;
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;
    let head = take_prefix_width(value, head_budget);
    let tail = take_suffix_width(value, tail_budget);
    format!("{head}~{tail}")
}

fn scrolling_value(value: &str, width: usize, offset: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(value) <= width {
        return value.to_string();
    }

    let mut cycle: Vec<char> = value.chars().collect();
    cycle.extend([' ', ' ', ' ']);
    let len = cycle.len();
    let mut idx = offset % len;
    // Advance past leading zero-width combining marks so column 0 is never orphaned.
    for _ in 0..len {
        if UnicodeWidthChar::width(cycle[idx]).unwrap_or(0) > 0 {
            break;
        }
        idx = (idx + 1) % len;
    }

    let mut out = String::new();
    let mut used = 0;
    loop {
        let ch = cycle[idx];
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
        idx = (idx + 1) % len;
        if used == width && UnicodeWidthChar::width(cycle[idx]).unwrap_or(0) > 0 {
            break;
        }
    }
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

fn selected_sidebar_context_overflows(app: &LocalSessionApp, width: usize) -> bool {
    session_sidebar_overflows(app.view(), app.selected_judge_policy(), width)
}

fn session_sidebar_overflows(
    view: &SessionView,
    judge_policy: Option<SessionJudgePolicy>,
    width: usize,
) -> bool {
    let card = sidebar_card_fields(view, judge_policy);
    let row_scrolls = |prefix: &str, value: &str, suffix: &str| {
        let chrome = UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(suffix);
        width > chrome && UnicodeWidthStr::width(value) > (width - chrome)
    };
    let title_overflows = row_scrolls("> ", &card.title_full, &card.suffix);
    let meta_overflows = card
        .meta
        .as_deref()
        .is_some_and(|meta| row_scrolls("  ", meta, ""));
    let activity_overflows = card
        .activity
        .as_ref()
        .is_some_and(|act| row_scrolls(act.prefix, &act.text, ""));
    title_overflows || meta_overflows || activity_overflows
}

fn draw_terminal(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    view: &SessionView,
    selection: Option<TerminalSelection>,
) {
    let visible_height = usize::from(area.height);
    let start = view
        .snapshot
        .visible_rows
        .len()
        .saturating_sub(visible_height)
        .saturating_sub(view.scroll_offset);
    let end = start
        .saturating_add(visible_height)
        .min(view.snapshot.visible_rows.len());
    let render_cols = terminal_render_cols(area);
    let selection = selection
        .filter(|selection| selection.is_active())
        .map(|selection| selection.to_visible_range(start));
    let rows = if let Some(selection) = selection {
        if let Some(styled_rows) = styled_rows_for_visible_range(&view.snapshot, start, end) {
            styled_selected_rows_to_lines(styled_rows, render_cols, start, selection)
        } else {
            selected_rows_to_lines(
                &view.snapshot.visible_rows[start..end],
                render_cols,
                start,
                selection,
            )
        }
    } else if let Some(styled_rows) = styled_rows_for_visible_range(&view.snapshot, start, end) {
        styled_rows_to_lines(styled_rows, render_cols)
    } else {
        view.snapshot.visible_rows[start..end]
            .iter()
            .map(|row| Line::from(row.as_str()))
            .collect::<Vec<_>>()
    };

    frame.render_widget(Paragraph::new(rows), area);
    if let Some(position) = terminal_cursor_position(area, start, &view.snapshot.cursor) {
        frame.set_cursor_position(position);
    }
}

fn terminal_render_cols(area: Rect) -> usize {
    usize::from(area.width)
}

fn terminal_cursor_position(
    area: Rect,
    start_row: usize,
    cursor: &TerminalCursor,
) -> Option<Position> {
    if !cursor.visible || cursor.row < start_row {
        return None;
    }

    let inner_width = usize::from(area.width);
    let inner_height = usize::from(area.height);
    let row = cursor.row - start_row;
    if cursor.col >= inner_width || row >= inner_height {
        return None;
    }

    Some(Position::new(
        area.x + u16::try_from(cursor.col).ok()?,
        area.y + u16::try_from(row).ok()?,
    ))
}

fn terminal_page_scroll_lines(area: Rect) -> isize {
    isize::try_from(area.height.saturating_sub(1).max(1)).unwrap_or(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TerminalSelection {
    start: TerminalPoint,
    end: TerminalPoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TerminalPoint {
    col: usize,
    row: usize,
}

impl TerminalSelection {
    fn new(point: TerminalPoint) -> Self {
        Self {
            start: point,
            end: point,
        }
    }

    fn update(&mut self, point: TerminalPoint) {
        self.end = point;
    }

    fn is_active(self) -> bool {
        self.start != self.end
    }

    fn to_visible_range(self, first_visible_row: usize) -> VisibleSelection {
        let (start, end) = ordered_terminal_points(self.start, self.end);
        VisibleSelection {
            start: TerminalPoint {
                col: start.col,
                row: first_visible_row + start.row,
            },
            end: TerminalPoint {
                col: end.col,
                row: first_visible_row + end.row,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VisibleSelection {
    start: TerminalPoint,
    end: TerminalPoint,
}

fn handle_mouse_event(
    mouse: MouseEvent,
    terminal_area: Rect,
    app: &mut LocalSessionApp,
    selection: &mut Option<TerminalSelection>,
    output: &mut CrosstermBackend<Stdout>,
) -> Result<bool> {
    match mouse.kind {
        MouseEventKind::ScrollUp
            if terminal_area_contains(terminal_area, mouse.column, mouse.row) =>
        {
            *selection = None;
            app.scroll_selected(3);
            Ok(true)
        }
        MouseEventKind::ScrollDown
            if terminal_area_contains(terminal_area, mouse.column, mouse.row) =>
        {
            *selection = None;
            app.scroll_selected(-3);
            Ok(true)
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if !terminal_area_contains(terminal_area, mouse.column, mouse.row) {
                return Ok(false);
            }
            let Some(point) = terminal_point_from_mouse(terminal_area, mouse) else {
                return Ok(false);
            };
            *selection = Some(TerminalSelection::new(point));
            Ok(true)
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if selection.is_none()
                && !terminal_area_contains(terminal_area, mouse.column, mouse.row)
            {
                return Ok(false);
            }
            let Some(point) = terminal_point_from_mouse(terminal_area, mouse) else {
                return Ok(false);
            };
            if let Some(selection) = selection {
                selection.update(point);
            } else {
                *selection = Some(TerminalSelection::new(point));
            }
            Ok(true)
        }
        MouseEventKind::Up(MouseButton::Left) => {
            let Some(mut selected) = *selection else {
                return Ok(false);
            };
            if let Some(point) = terminal_point_from_mouse(terminal_area, mouse) {
                selected.update(point);
                *selection = Some(selected);
            }
            if !selected.is_active() {
                *selection = None;
                return Ok(true);
            }
            let text = selected_text(app.view(), terminal_area, selected);
            if !text.trim().is_empty() {
                write_osc52_clipboard(output, &text)?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn terminal_area_contains(area: Rect, col: u16, row: u16) -> bool {
    col >= area.x
        && row >= area.y
        && col < area.x.saturating_add(area.width)
        && row < area.y.saturating_add(area.height)
}

fn terminal_point_from_mouse(area: Rect, mouse: MouseEvent) -> Option<TerminalPoint> {
    if area.width == 0 || area.height == 0 {
        return None;
    }

    let max_col = area.x.saturating_add(area.width.saturating_sub(1));
    let max_row = area.y.saturating_add(area.height.saturating_sub(1));
    let col = mouse.column.clamp(area.x, max_col).saturating_sub(area.x);
    let row = mouse.row.clamp(area.y, max_row).saturating_sub(area.y);

    Some(TerminalPoint {
        col: usize::from(col),
        row: usize::from(row),
    })
}

fn selected_text(view: &SessionView, area: Rect, selection: TerminalSelection) -> String {
    let visible_height = usize::from(area.height);
    let first_visible_row = view
        .snapshot
        .visible_rows
        .len()
        .saturating_sub(visible_height)
        .saturating_sub(view.scroll_offset);
    let selection = selection.to_visible_range(first_visible_row);

    view.snapshot
        .visible_rows
        .iter()
        .enumerate()
        .skip(selection.start.row)
        .take(selection.end.row.saturating_sub(selection.start.row) + 1)
        .filter_map(|(row_index, row)| selected_row_text(row, row_index, selection))
        .collect::<Vec<_>>()
        .join("\n")
}

fn copy_selection_on_control_c(
    key: KeyEvent,
    view: &SessionView,
    area: Rect,
    selection: &mut Option<TerminalSelection>,
    output: &mut CrosstermBackend<Stdout>,
) -> Result<bool> {
    if !is_control_c(key) {
        return Ok(false);
    }

    let Some(selected) = *selection else {
        return Ok(false);
    };
    if !selected.is_active() {
        *selection = None;
        return Ok(false);
    }

    let text = selected_text(view, area, selected);
    if !text.trim().is_empty() {
        write_osc52_clipboard(output, &text)?;
    }
    *selection = None;
    Ok(true)
}

fn styled_rows_for_visible_range(
    snapshot: &triage_core::session::SessionSnapshot,
    start: usize,
    end: usize,
) -> Option<&[StyledRow]> {
    let styled_start = snapshot.styled_rows_start;
    let styled_end = styled_start.checked_add(snapshot.styled_rows.len())?;
    if start < styled_start || end > styled_end {
        return None;
    }

    let styled_rows = &snapshot.styled_rows[start - styled_start..end - styled_start];
    let visible_rows = snapshot.visible_rows.get(start..end)?;
    styled_rows_match_visible_text(styled_rows, visible_rows).then_some(styled_rows)
}

fn selected_rows_to_lines(
    rows: &[String],
    cols: usize,
    first_visible_row: usize,
    selection: VisibleSelection,
) -> Vec<Line<'static>> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let visible_row_index = first_visible_row + index;
            selected_row_to_line(row, cols, visible_row_index, selection)
        })
        .collect()
}

fn selected_row_to_line(
    row: &str,
    cols: usize,
    row_index: usize,
    selection: VisibleSelection,
) -> Line<'static> {
    let Some((start, end)) = selected_row_bounds(row, row_index, selection) else {
        return Line::from(row.to_string());
    };

    let padded = pad_to_cols(row, cols);
    let before = slice_chars(&padded, 0, start);
    let selected = slice_chars(&padded, start, end);
    let after = slice_chars(&padded, end, padded.chars().count());
    Line::from(vec![
        Span::raw(before),
        Span::styled(selected, Style::default().add_modifier(Modifier::REVERSED)),
        Span::raw(after),
    ])
}

fn selected_row_text(row: &str, row_index: usize, selection: VisibleSelection) -> Option<String> {
    if row_index < selection.start.row || row_index > selection.end.row {
        return None;
    }
    let Some((start, end)) = selected_row_bounds(row, row_index, selection) else {
        return (selection.start.row != selection.end.row).then(String::new);
    };
    Some(slice_chars(row, start, end.min(row.chars().count())))
}

fn selected_row_bounds(
    row: &str,
    row_index: usize,
    selection: VisibleSelection,
) -> Option<(usize, usize)> {
    selected_row_bounds_for_width(row.chars().count(), row_index, selection)
}

fn selected_row_bounds_for_width(
    row_width: usize,
    row_index: usize,
    selection: VisibleSelection,
) -> Option<(usize, usize)> {
    if row_index < selection.start.row || row_index > selection.end.row {
        return None;
    }

    let start = if row_index == selection.start.row {
        selection.start.col
    } else {
        0
    };
    let end = if row_index == selection.end.row {
        selection.end.col.saturating_add(1)
    } else {
        row_width
    };

    if start >= end {
        None
    } else {
        Some((start, end))
    }
}

fn ordered_terminal_points(
    start: TerminalPoint,
    end: TerminalPoint,
) -> (TerminalPoint, TerminalPoint) {
    if (end.row, end.col) < (start.row, start.col) {
        (end, start)
    } else {
        (start, end)
    }
}

fn pad_to_cols(row: &str, cols: usize) -> String {
    let width = row.chars().count();
    if width >= cols {
        row.to_string()
    } else {
        format!("{row}{}", " ".repeat(cols - width))
    }
}

fn slice_chars(value: &str, start: usize, end: usize) -> String {
    value
        .chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn write_osc52_clipboard(output: &mut CrosstermBackend<Stdout>, text: &str) -> Result<()> {
    use std::io::Write;

    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    write!(
        output,
        "\x1b]52;c;{}\x07",
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    )
    .context("writing terminal clipboard selection")?;
    output
        .flush()
        .context("flushing terminal clipboard selection")
}

fn styled_rows_to_lines(rows: &[StyledRow], cols: usize) -> Vec<Line<'static>> {
    rows.iter()
        .map(|row| styled_row_to_line(row, cols))
        .collect()
}

fn styled_selected_rows_to_lines(
    rows: &[StyledRow],
    cols: usize,
    first_visible_row: usize,
    selection: VisibleSelection,
) -> Vec<Line<'static>> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let visible_row_index = first_visible_row + index;
            styled_selected_row_to_line(row, cols, visible_row_index, selection)
        })
        .collect()
}

fn trailing_cell_style(row: &StyledRow) -> Style {
    row.spans
        .last()
        .filter(|span| span.style.background.is_some() || span.style.reverse)
        .map(|span| ratatui_style(&span.style))
        .unwrap_or_default()
}

fn styled_row_to_line(row: &StyledRow, cols: usize) -> Line<'static> {
    let mut width = 0;
    let mut spans = row
        .spans
        .iter()
        .map(|span| {
            width += span.text.chars().count();
            Span::styled(span.text.clone(), ratatui_style(&span.style))
        })
        .collect::<Vec<_>>();
    if let Some(last_span) = row.spans.last()
        && (last_span.style.background.is_some() || last_span.style.reverse)
        && width < cols
    {
        spans.push(Span::styled(
            " ".repeat(cols - width),
            ratatui_style(&last_span.style),
        ));
    }
    Line::from(spans)
}

fn styled_selected_row_to_line(
    row: &StyledRow,
    cols: usize,
    row_index: usize,
    selection: VisibleSelection,
) -> Line<'static> {
    let row_width = row.spans.iter().map(|span| span.text.chars().count()).sum();
    let Some((start, end)) = selected_row_bounds_for_width(row_width, row_index, selection) else {
        return styled_row_to_line(row, cols);
    };

    let mut spans = Vec::new();
    let mut offset = 0;
    for span in &row.spans {
        let style = ratatui_style(&span.style);
        push_selected_styled_segments(&mut spans, &span.text, style, offset, start, end);
        offset += span.text.chars().count();
    }

    if offset < cols {
        push_selected_styled_segments(
            &mut spans,
            &" ".repeat(cols - offset),
            trailing_cell_style(row),
            offset,
            start,
            end,
        );
    }

    Line::from(spans)
}

fn push_selected_styled_segments(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    style: Style,
    offset: usize,
    selection_start: usize,
    selection_end: usize,
) {
    let width = text.chars().count();
    if width == 0 {
        return;
    }
    let segment_start = offset;
    let segment_end = offset + width;
    let selected_start = selection_start.clamp(segment_start, segment_end) - segment_start;
    let selected_end = selection_end.clamp(segment_start, segment_end) - segment_start;

    if selected_start > 0 {
        spans.push(Span::styled(slice_chars(text, 0, selected_start), style));
    }
    if selected_start < selected_end {
        spans.push(Span::styled(
            slice_chars(text, selected_start, selected_end),
            style.add_modifier(Modifier::REVERSED),
        ));
    }
    if selected_end < width {
        spans.push(Span::styled(slice_chars(text, selected_end, width), style));
    }
}

fn ratatui_style(style: &TerminalStyle) -> Style {
    let mut output = Style::default();
    if let Some(color) = style.foreground {
        output = output.fg(ratatui_color(color));
    }
    if let Some(color) = style.background {
        output = output.bg(ratatui_color(color));
    }
    if style.bold {
        output = output.add_modifier(Modifier::BOLD);
    }
    if style.dim {
        output = output.add_modifier(Modifier::DIM);
    }
    if style.italic {
        output = output.add_modifier(Modifier::ITALIC);
    }
    if style.underline {
        output = output.add_modifier(Modifier::UNDERLINED);
    }
    if style.reverse {
        output = output.add_modifier(Modifier::REVERSED);
    }
    output
}

fn ratatui_color(color: TerminalColor) -> Color {
    Color::Rgb(color.red, color.green, color.blue)
}

fn draw_status(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    view: &SessionView,
    last_error: Option<&str>,
    pending_confirmation: Option<Confirmation>,
    chat_totals: (u32, u32),
) {
    let (unread, mentions) = chat_totals;
    let chat_hint = if mentions > 0 {
        format!("F6 chat({unread} @{mentions})")
    } else if unread > 0 {
        format!("F6 chat({unread})")
    } else {
        "F6 chat".to_string()
    };
    let status = if let Some(error) = last_error {
        Line::from(vec![
            Span::styled("error ", Style::default().fg(Color::Red)),
            Span::raw(error),
        ])
    } else if let Some(confirmation) = pending_confirmation {
        Line::from(Span::styled(
            confirmation.message(),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(format!(
            "seq {}  bytes {}  PgUp/PgDn scroll  Ctrl-N new  Ctrl-W close  F2 tabs  F3/F4 switch  F5 settings  {chat_hint}  Ctrl-Q exit",
            view.snapshot.output_seq, view.snapshot.bytes_logged
        ))
    };
    frame.render_widget(Paragraph::new(status), area);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirmation {
    CloseSession,
    Exit,
}

impl Confirmation {
    fn message(self) -> &'static str {
        match self {
            Confirmation::CloseSession => "press Ctrl-W again to close this terminal",
            Confirmation::Exit => "press Ctrl-Q again to exit and close all embedded terminals",
        }
    }
}

/// Per-session settings overlay.
///
/// Holds the policy it last read rather than querying every frame: reading it is
/// a blocking IPC round trip, and the draw path runs on every keystroke. The
/// value is refreshed when the overlay opens and after each toggle, which are
/// the only moments it can change from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SettingsOverlay {
    /// `None` when the daemon reported no policy: an older daemon, a backend
    /// with no judge, or judging switched off entirely. Rendered as
    /// "unavailable", never as "off".
    judge: Option<SessionJudgePolicy>,
}

impl SettingsOverlay {
    /// How the judge state reads on screen.
    ///
    /// Distinguishes a pinned session from one following the default, because
    /// `r` and `n` are different actions: a session following the default keeps
    /// tracking it if it changes, a pinned one does not. Collapsing both to
    /// "off" would make the two keys look interchangeable.
    fn judge_label(self) -> &'static str {
        match self.judge {
            Some(SessionJudgePolicy {
                explicit: Some(true),
                ..
            }) => "on for this session",
            Some(SessionJudgePolicy {
                explicit: Some(false),
                ..
            }) => "off for this session",
            Some(SessionJudgePolicy {
                explicit: None,
                effective: true,
            }) => "on (following the default)",
            Some(SessionJudgePolicy {
                explicit: None,
                effective: false,
            }) => "off (following the default)",
            None => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppCommand {
    New,
    Close,
    Next,
    Previous,
    ToggleSidebar,
    ScrollUp,
    ScrollDown,
    OpenSettings,
    ToggleChat,
}

fn key_to_command(key: KeyEvent) -> Option<AppCommand> {
    match key.code {
        KeyCode::Char('n') | KeyCode::Char('N')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            Some(AppCommand::New)
        }
        KeyCode::Char('w') | KeyCode::Char('W')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            Some(AppCommand::Close)
        }
        KeyCode::Down | KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
            Some(AppCommand::Next)
        }
        KeyCode::Up | KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
            Some(AppCommand::Previous)
        }
        KeyCode::F(2) => Some(AppCommand::ToggleSidebar),
        KeyCode::F(3) => Some(AppCommand::Next),
        KeyCode::F(4) => Some(AppCommand::Previous),
        // F5 rather than a `keybindings.settings` entry: the TUI reads none of
        // `[keybindings]` today (every binding here is hardcoded), so adding a
        // config key would be another setting that parses and does nothing.
        KeyCode::F(5) => Some(AppCommand::OpenSettings),
        KeyCode::F(6) => Some(AppCommand::ToggleChat),
        KeyCode::PageUp => Some(AppCommand::ScrollUp),
        KeyCode::PageDown => Some(AppCommand::ScrollDown),
        _ => None,
    }
}

fn should_exit(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q'))
}

fn is_control_c(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
}

fn key_to_input(key: KeyEvent) -> Option<Vec<u8>> {
    match key.code {
        KeyCode::Char(character) if key.modifiers.contains(KeyModifiers::CONTROL) => {
            control_byte(character).map(|byte| vec![byte])
        }
        KeyCode::Char(character) => Some(character.to_string().into_bytes()),
        KeyCode::Enter => Some(b"\r".to_vec()),
        KeyCode::Backspace => Some(vec![0x7f]),
        KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => Some(b"\x1b[Z".to_vec()),
        KeyCode::BackTab => Some(b"\x1b[Z".to_vec()),
        KeyCode::Tab => Some(b"\t".to_vec()),
        KeyCode::Left => Some(b"\x1b[D".to_vec()),
        KeyCode::Right => Some(b"\x1b[C".to_vec()),
        KeyCode::Up => Some(b"\x1b[A".to_vec()),
        KeyCode::Down => Some(b"\x1b[B".to_vec()),
        KeyCode::Home => Some(b"\x1b[H".to_vec()),
        KeyCode::End => Some(b"\x1b[F".to_vec()),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        KeyCode::Esc => Some(b"\x1b".to_vec()),
        _ => None,
    }
}

fn paste_input(text: &str, bracketed_paste_enabled: bool) -> Vec<u8> {
    if !bracketed_paste_enabled {
        return text.as_bytes().to_vec();
    }

    let sanitized = text.replace("\x1b[201~", "");
    let mut bytes = Vec::with_capacity(b"\x1b[200~".len() + sanitized.len() + b"\x1b[201~".len());
    bytes.extend_from_slice(b"\x1b[200~");
    bytes.extend_from_slice(sanitized.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    bytes
}

const BRACKETED_PASTE_START_TAIL: [char; 5] = ['[', '2', '0', '0', '~'];
const BRACKETED_PASTE_END_TAIL: [char; 5] = ['[', '2', '0', '1', '~'];
const BRACKETED_PASTE_PREFIX_TIMEOUT: Duration = Duration::from_millis(20);
const BRACKETED_PASTE_BODY_TIMEOUT: Duration = Duration::from_secs(2);

/// Reconstructs `Event::Paste` on Windows where `crossterm` delivers
/// terminal-synthesized `\x1b[200~...\x1b[201~` bracketed pastes as
/// individual `Event::Key` records instead of `Event::Paste`.
#[derive(Debug, Default)]
struct BracketedPasteKeyDecoder {
    state: BracketedPasteState,
}

#[derive(Debug, Default)]
enum BracketedPasteState {
    #[default]
    Idle,
    MatchingStart {
        matched: Vec<KeyEvent>,
        started_at: Instant,
    },
    InPaste {
        buffer: String,
        end_matched_len: usize,
        last_activity: Instant,
    },
}

impl BracketedPasteKeyDecoder {
    fn push(&mut self, event: Event, now: Instant) -> Vec<Event> {
        let Event::Key(key) = event else {
            return match std::mem::take(&mut self.state) {
                BracketedPasteState::Idle => vec![event],
                BracketedPasteState::MatchingStart { matched, .. } => {
                    let mut out: Vec<Event> = matched.into_iter().map(Event::Key).collect();
                    out.push(event);
                    out
                }
                in_paste @ BracketedPasteState::InPaste { .. } => {
                    self.state = in_paste;
                    vec![event]
                }
            };
        };

        match std::mem::take(&mut self.state) {
            BracketedPasteState::Idle => {
                if is_plain_escape_key(key) {
                    self.state = BracketedPasteState::MatchingStart {
                        matched: vec![key],
                        started_at: now,
                    };
                    Vec::new()
                } else {
                    vec![Event::Key(key)]
                }
            }
            BracketedPasteState::MatchingStart {
                mut matched,
                started_at,
            } => {
                let tail_idx = matched.len().saturating_sub(1);
                if matches_bracketed_marker_char(key, BRACKETED_PASTE_START_TAIL[tail_idx]) {
                    matched.push(key);
                    if tail_idx + 1 == BRACKETED_PASTE_START_TAIL.len() {
                        self.state = BracketedPasteState::InPaste {
                            buffer: String::new(),
                            end_matched_len: 0,
                            last_activity: now,
                        };
                    } else {
                        self.state = BracketedPasteState::MatchingStart {
                            matched,
                            started_at,
                        };
                    }
                    Vec::new()
                } else {
                    let mut out: Vec<Event> = matched.into_iter().map(Event::Key).collect();
                    out.extend(self.push(Event::Key(key), now));
                    out
                }
            }
            BracketedPasteState::InPaste {
                mut buffer,
                mut end_matched_len,
                ..
            } => {
                if end_matched_len == 0 {
                    if is_plain_escape_key(key) {
                        end_matched_len = 1;
                    } else {
                        append_pasted_key(&mut buffer, key);
                    }
                    self.state = BracketedPasteState::InPaste {
                        buffer,
                        end_matched_len,
                        last_activity: now,
                    };
                    return Vec::new();
                }

                let tail_idx = end_matched_len - 1;
                if matches_bracketed_marker_char(key, BRACKETED_PASTE_END_TAIL[tail_idx]) {
                    end_matched_len += 1;
                    if end_matched_len > BRACKETED_PASTE_END_TAIL.len() {
                        return vec![Event::Paste(buffer)];
                    }
                    self.state = BracketedPasteState::InPaste {
                        buffer,
                        end_matched_len,
                        last_activity: now,
                    };
                    return Vec::new();
                }

                append_partial_end_marker(&mut buffer, tail_idx);
                if is_plain_escape_key(key) {
                    end_matched_len = 1;
                } else {
                    end_matched_len = 0;
                    append_pasted_key(&mut buffer, key);
                }
                self.state = BracketedPasteState::InPaste {
                    buffer,
                    end_matched_len,
                    last_activity: now,
                };
                Vec::new()
            }
        }
    }

    fn flush_expired(&mut self, now: Instant) -> Vec<Event> {
        match std::mem::take(&mut self.state) {
            BracketedPasteState::Idle => Vec::new(),
            BracketedPasteState::MatchingStart {
                matched,
                started_at,
            } => {
                if now.duration_since(started_at) >= BRACKETED_PASTE_PREFIX_TIMEOUT {
                    matched.into_iter().map(Event::Key).collect()
                } else {
                    self.state = BracketedPasteState::MatchingStart {
                        matched,
                        started_at,
                    };
                    Vec::new()
                }
            }
            BracketedPasteState::InPaste {
                mut buffer,
                end_matched_len,
                last_activity,
            } => {
                if now.duration_since(last_activity) >= BRACKETED_PASTE_BODY_TIMEOUT {
                    if end_matched_len > 0 {
                        append_partial_end_marker(&mut buffer, end_matched_len - 1);
                    }
                    vec![Event::Paste(buffer)]
                } else {
                    self.state = BracketedPasteState::InPaste {
                        buffer,
                        end_matched_len,
                        last_activity,
                    };
                    Vec::new()
                }
            }
        }
    }
}

fn is_plain_escape_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Esc
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn matches_bracketed_marker_char(key: KeyEvent, expected: char) -> bool {
    matches!(key.code, KeyCode::Char(c) if c == expected)
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn append_partial_end_marker(buffer: &mut String, matched_tail_count: usize) {
    buffer.push('\x1b');
    for ch in BRACKETED_PASTE_END_TAIL.iter().take(matched_tail_count) {
        buffer.push(*ch);
    }
}

fn append_pasted_key(buffer: &mut String, key: KeyEvent) {
    match key.code {
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::ALT) =>
        {
            buffer.push(c);
        }
        KeyCode::Enter => buffer.push('\n'),
        KeyCode::Tab => buffer.push('\t'),
        _ => {}
    }
}

#[cfg(any(windows, test))]
fn is_explicit_paste_chord(key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    !alt && ((matches!(key.code, KeyCode::Insert) && shift && !ctrl)
        || (matches!(key.code, KeyCode::Char('v' | 'V')) && ctrl && shift))
}

#[cfg(windows)]
fn read_windows_clipboard() -> Option<String> {
    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); \
             $text = Get-Clipboard -Raw; \
             if ($null -ne $text) { [Console]::Out.Write($text) }",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let normalized = text.replace("\r\n", "\n");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn control_byte(character: char) -> Option<u8> {
    let upper = character.to_ascii_uppercase();
    if upper.is_ascii_alphabetic() {
        Some((upper as u8) - b'A' + 1)
    } else {
        None
    }
}

fn initial_session_size() -> Result<SessionSize> {
    current_session_size(true)
}

fn current_session_size(sidebar_visible: bool) -> Result<SessionSize> {
    let (cols, rows) = crossterm::terminal::size()?;
    Ok(session_size_from_app_terminal(rows, cols, sidebar_visible))
}

fn session_size_from_app_terminal(rows: u16, cols: u16, sidebar_visible: bool) -> SessionSize {
    let horizontal_chrome = if sidebar_visible { SIDEBAR_COLS } else { 0 };
    session_size_from_terminal(
        rows.saturating_sub(1),
        cols.saturating_sub(horizontal_chrome),
    )
}

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    restored: bool,
}

impl TerminalSession {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;

        Ok(Self {
            terminal,
            restored: false,
        })
    }

    fn restore(&mut self) -> Result<()> {
        if self.restored {
            return Ok(());
        }

        disable_raw_mode()?;
        execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        )?;
        self.terminal.show_cursor()?;
        self.restored = true;
        Ok(())
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use triage_core::session::{StyledSpan, TerminalStyle};

    #[test]
    fn truncate_to_width_measures_terminal_cell_width() {
        // ASCII: one cell per char, behaves like the char-count path.
        assert_eq!(truncate_to_width("abcdef".to_string(), 4), "abc~");
        assert_eq!(truncate_to_width("abc".to_string(), 4), "abc");

        // Wide CJK glyphs occupy two cells each, so four of them already
        // exceed a 5-cell budget and must be truncated.
        let cjk = "字字字字";
        assert!(UnicodeWidthStr::width(cjk) > 5);
        let truncated = truncate_to_width(cjk.to_string(), 5);
        assert!(UnicodeWidthStr::width(truncated.as_str()) <= 5);
        assert_eq!(truncated, "字字~");
    }

    #[test]
    fn compact_value_keeps_head_and_tail_within_cell_width() {
        assert_eq!(compact_value("abcdefghij", 7), "abc~hij");

        let wide = "字字字字字字";
        let compacted = compact_value(wide, 7);
        assert!(UnicodeWidthStr::width(compacted.as_str()) <= 7);
        assert!(compacted.contains('~'));
    }

    #[test]
    fn meaningful_cwd_leaf_filters_roots_and_windows_system_dirs() {
        assert_eq!(meaningful_cwd_leaf(Path::new("/")), None);
        assert_eq!(meaningful_cwd_leaf(Path::new(r"C:\")), None);
        assert_eq!(meaningful_cwd_leaf(Path::new(r"C:\Windows\System32")), None);
        assert_eq!(meaningful_cwd_leaf(Path::new(r"C:\Windows\SysWOW64")), None);
        assert_eq!(
            meaningful_cwd_leaf(Path::new("/home/dev/notes")).as_deref(),
            Some("notes")
        );
        assert_eq!(
            meaningful_cwd_leaf(Path::new(r"C:\Users\dev\notes")).as_deref(),
            Some("notes")
        );
    }

    #[test]
    fn printable_keys_are_forwarded_to_session() {
        assert_eq!(
            key_to_input(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(b"q".to_vec())
        );
        assert_eq!(
            key_to_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            key_to_input(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(b"\x1b".to_vec())
        );
        assert_eq!(
            key_to_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Some(b"\t".to_vec())
        );
    }

    #[test]
    fn shift_tab_is_forwarded_as_reverse_tab() {
        assert_eq!(
            key_to_input(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            key_to_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)),
            Some(b"\x1b[Z".to_vec())
        );
    }

    #[test]
    fn local_exit_uses_control_q() {
        assert!(!should_exit(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE
        )));
        assert!(should_exit(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        )));
        assert!(!should_exit(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        )));
    }

    #[test]
    fn control_c_is_detected_for_selection_copy() {
        assert!(is_control_c(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(is_control_c(KeyEvent::new(
            KeyCode::Char('C'),
            KeyModifiers::CONTROL,
        )));
        assert!(!is_control_c(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::NONE,
        )));
    }

    #[test]
    fn f5_opens_the_settings_overlay() {
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            Some(AppCommand::OpenSettings)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE)),
            Some(AppCommand::ToggleChat)
        );
    }

    #[test]
    fn settings_keys_map_to_their_actions() {
        let press = |code| settings_key(KeyEvent::new(code, KeyModifiers::NONE));
        assert_eq!(press(KeyCode::Esc), SettingsAction::Close);
        assert_eq!(press(KeyCode::F(5)), SettingsAction::Close);
        assert_eq!(press(KeyCode::Char('q')), SettingsAction::Close);
        assert_eq!(
            press(KeyCode::Char('y')),
            SettingsAction::Policy(Some(true))
        );
        assert_eq!(
            press(KeyCode::Char('Y')),
            SettingsAction::Policy(Some(true))
        );
        assert_eq!(
            press(KeyCode::Char('n')),
            SettingsAction::Policy(Some(false))
        );
        // Follow-default is distinct from off: it clears the override rather
        // than pinning the session to `false`.
        assert_eq!(press(KeyCode::Char('r')), SettingsAction::Policy(None));
    }

    #[test]
    fn the_settings_overlay_swallows_every_other_key() {
        // The safety property: while the overlay is up, nothing reaches the PTY.
        // A key with no meaning here must be consumed, not passed through.
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('z'),
            KeyCode::Enter,
            KeyCode::Backspace,
            KeyCode::Tab,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::F(2),
            KeyCode::F(3),
        ] {
            assert_eq!(
                settings_key(KeyEvent::new(code, KeyModifiers::NONE)),
                SettingsAction::None,
                "{code:?} must be consumed by the overlay"
            );
        }
    }

    #[test]
    fn the_overlay_is_centered_and_shrinks_to_fit() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 40,
        };
        let popup = centered_overlay(area, 62, 11);
        assert_eq!(popup.width, 62);
        assert_eq!(popup.height, 11);
        assert_eq!(popup.x, 19);
        assert_eq!(popup.y, 14);

        // A terminal smaller than the overlay must clamp rather than produce a
        // rect that runs off the screen (ratatui panics on out-of-bounds areas).
        let tiny = Rect {
            x: 0,
            y: 0,
            width: 20,
            height: 5,
        };
        let clamped = centered_overlay(tiny, 62, 11);
        assert_eq!(clamped.width, 20);
        assert_eq!(clamped.height, 5);
        assert_eq!(clamped.x, 0);
        assert_eq!(clamped.y, 0);
    }

    #[test]
    fn reserved_control_keys_become_app_commands() {
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            Some(AppCommand::New)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL)),
            Some(AppCommand::Close)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)),
            Some(AppCommand::Next)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)),
            Some(AppCommand::Previous)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(
                KeyCode::Down,
                KeyModifiers::CONTROL | KeyModifiers::ALT
            )),
            Some(AppCommand::Next)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(
                KeyCode::Up,
                KeyModifiers::CONTROL | KeyModifiers::ALT
            )),
            Some(AppCommand::Previous)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)),
            Some(AppCommand::ToggleSidebar)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE)),
            Some(AppCommand::Next)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)),
            Some(AppCommand::Previous)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)),
            Some(AppCommand::ScrollUp)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
            Some(AppCommand::ScrollDown)
        );
        assert_eq!(
            key_to_command(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            None
        );
    }

    #[test]
    fn paste_input_preserves_raw_text_without_bracketed_paste_mode() {
        assert_eq!(
            paste_input("echo one\necho two", false),
            b"echo one\necho two"
        );
    }

    #[test]
    fn paste_input_preserves_bracketed_paste_boundaries_when_enabled() {
        assert_eq!(
            paste_input("echo one\necho two", true),
            b"\x1b[200~echo one\necho two\x1b[201~"
        );
    }

    #[test]
    fn paste_input_strips_embedded_bracketed_paste_end_marker() {
        assert_eq!(
            paste_input("safe\x1b[201~still pasted", true),
            b"\x1b[200~safestill pasted\x1b[201~"
        );
    }

    #[test]
    fn bracketed_paste_decoder_reconstructs_windows_key_stream() {
        let mut decoder = BracketedPasteKeyDecoder::default();
        let now = Instant::now();
        let sequence = [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('~'), KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('~'), KeyModifiers::SHIFT),
        ];

        let mut emitted = Vec::new();
        for key in sequence {
            emitted.extend(decoder.push(Event::Key(key), now));
        }

        assert_eq!(emitted, vec![Event::Paste("tok\nen".to_string())]);
    }

    #[test]
    fn bracketed_paste_decoder_flushes_plain_escape_and_mismatched_sequences() {
        let mut decoder = BracketedPasteKeyDecoder::default();
        let start = Instant::now();

        assert!(
            decoder
                .push(
                    Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                    start
                )
                .is_empty()
        );
        assert!(
            decoder
                .flush_expired(start + Duration::from_millis(5))
                .is_empty()
        );
        assert_eq!(
            decoder.flush_expired(start + BRACKETED_PASTE_PREFIX_TIMEOUT),
            vec![Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))]
        );

        let mismatch_events = [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT),
        ];
        let mut out = Vec::new();
        for key in mismatch_events {
            out.extend(decoder.push(Event::Key(key), start));
        }
        assert_eq!(
            out,
            mismatch_events
                .into_iter()
                .map(Event::Key)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn explicit_paste_chords_match_ctrl_shift_v_and_shift_insert_only() {
        assert!(is_explicit_paste_chord(KeyEvent::new(
            KeyCode::Char('V'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
        assert!(is_explicit_paste_chord(KeyEvent::new(
            KeyCode::Insert,
            KeyModifiers::SHIFT
        )));
        assert!(!is_explicit_paste_chord(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_explicit_paste_chord(KeyEvent::new(
            KeyCode::Char('V'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT
        )));
    }

    #[test]
    fn session_size_matches_terminal_pane_inner_area() {
        let size = session_size_from_app_terminal(24, 100, true);

        assert_eq!(size.rows, 23);
        assert_eq!(size.cols, 72);
    }

    #[test]
    fn session_size_expands_when_sidebar_is_hidden() {
        let size = session_size_from_app_terminal(24, 100, false);

        assert_eq!(size.rows, 23);
        assert_eq!(size.cols, 100);
    }

    #[test]
    fn sidebar_rows_include_git_session_context() {
        let mut view = sidebar_test_view("session-1");
        view.snapshot.current_working_directory = Some(PathBuf::from("/workspace/triage/crates"));
        view.snapshot.context = Some(triage_core::session::SessionContext {
            repository_root: Some(PathBuf::from("/workspace/triage")),
            worktree_root: Some(PathBuf::from(
                "/workspace/triage/worktrees/websocket-session-api",
            )),
            branch: Some("feat/session-context".to_string()),
        });

        let rows = session_sidebar_rows(
            0,
            1,
            &view,
            None,
            usize::from(SIDEBAR_COLS.saturating_sub(1)),
            0,
        );

        assert_eq!(rows[0].spans[0].content.as_ref(), "  websocket-session-api");
        assert_eq!(
            rows[1].spans[0].content.as_ref(),
            "  triage · session-context"
        );
        assert!(rows[2].spans.is_empty());
        let rendered = rows
            .iter()
            .map(|r| {
                r.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered.contains("session-1"));
        assert!(!rendered.contains("running"));
        assert!(!rendered.contains("80x24"));
        assert!(!rendered.contains("observer"));
        assert!(!rendered.contains("interactive"));
    }

    #[test]
    fn sidebar_rows_include_agent_badge() {
        let mut view = sidebar_test_view("session-1");
        view.snapshot.current_working_directory = Some(PathBuf::from("/workspace/my-project"));
        view.snapshot.agent = Some(triage_core::agent::AgentAttachment {
            kind: triage_core::agent::AgentKind::Claude,
            conversation_id: Some("abc12345ef".to_string()),
            transcript_path: None,
            exe_path: None,
            last_seen_ms: 1,
        });

        let rows = session_sidebar_rows(0, 1, &view, None, 40, 0);

        assert_eq!(rows[0].spans[0].content.as_ref(), "  my-project");
        assert_eq!(rows[1].spans[0].content.as_ref(), "  claude abc12345");
    }

    #[test]
    fn sidebar_rows_suppress_windows_system32_boilerplate() {
        let mut view = sidebar_test_view("session-23");
        view.snapshot.current_working_directory = Some(PathBuf::from(r"C:\Windows\System32"));
        view.snapshot.snippet = Some("Tail daemon logs".to_string());

        let rows = session_sidebar_rows(0, 0, &view, None, 30, 0);

        let rendered = rows
            .iter()
            .map(|r| {
                r.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered.to_ascii_lowercase().contains("system32"));
        assert!(!rendered.contains("running"));
        assert!(!rendered.contains("80x24"));
        assert_eq!(rows[0].spans[0].content.as_ref(), "> session-23");
        assert_eq!(rows[1].spans[0].content.as_ref(), "  Tail daemon logs");
    }

    #[test]
    fn sidebar_rows_prefer_custom_label_and_surface_approval_or_exit() {
        let mut view = sidebar_test_view("session-7");
        view.custom_label = Some("api server".to_string());
        view.snapshot.context = Some(triage_core::session::SessionContext {
            repository_root: Some(PathBuf::from("/workspace/triage")),
            worktree_root: Some(PathBuf::from("/workspace/triage")),
            branch: Some("main".to_string()),
        });
        view.snapshot.pending_approval = true;
        view.snapshot.pending_approval_reason = Some("Run cargo test? [y/N]".to_string());

        let rows = session_sidebar_rows(0, 1, &view, None, 32, 0);
        assert_eq!(rows[0].spans[0].content.as_ref(), "  api server [!]");
        assert_eq!(rows[1].spans[0].content.as_ref(), "  triage · main");
        assert_eq!(
            rows[2].spans[0].content.as_ref(),
            "  ! Run cargo test? [y/N]"
        );

        view.snapshot.pending_approval = false;
        view.snapshot.exited = true;
        let exited_rows = session_sidebar_rows(0, 1, &view, None, 32, 0);
        assert_eq!(
            exited_rows[0].spans[0].content.as_ref(),
            "  api server [exit]"
        );
    }

    #[test]
    fn sidebar_rows_mark_kind_only_agent_as_recent() {
        assert_eq!(
            agent_badge_text(&triage_core::agent::AgentAttachment {
                kind: triage_core::agent::AgentKind::Muse,
                conversation_id: None,
                transcript_path: None,
                exe_path: None,
                last_seen_ms: 1,
            }),
            "muse (recent)"
        );
    }

    #[test]
    fn agent_badge_text_covers_every_kind_with_id_recent_and_empty_legs() {
        for kind in triage_core::agent::AgentKind::all() {
            let name = kind.primary_binary();
            let with_id = triage_core::agent::AgentAttachment {
                kind,
                conversation_id: Some("abc12345ef".to_string()),
                transcript_path: None,
                exe_path: None,
                last_seen_ms: 1,
            };
            assert_eq!(agent_badge_text(&with_id), format!("{name} abc12345"));
            let kind_only = triage_core::agent::AgentAttachment {
                conversation_id: None,
                ..with_id.clone()
            };
            assert_eq!(agent_badge_text(&kind_only), format!("{name} (recent)"));
            // An empty id degrades to the most-recent fallback like the
            // Flutter badge, never a trailing space.
            let empty_id = triage_core::agent::AgentAttachment {
                conversation_id: Some(String::new()),
                ..with_id.clone()
            };
            assert_eq!(agent_badge_text(&empty_id), format!("{name} (recent)"));
        }
    }

    #[test]
    fn selected_sidebar_context_scrolls_overflowing_branch_text() {
        let mut view = sidebar_test_view("session-1");
        view.snapshot.current_working_directory = Some(PathBuf::from("/workspace/triage"));
        view.snapshot.context = Some(triage_core::session::SessionContext {
            repository_root: Some(PathBuf::from("/workspace/triage")),
            worktree_root: Some(PathBuf::from("/workspace/triage")),
            branch: Some("feat/very-long-session-context-label".to_string()),
        });

        let first = session_sidebar_rows(0, 0, &view, None, 20, 0);
        let later = session_sidebar_rows(0, 0, &view, None, 20, 5);

        assert_ne!(first[0].spans[0].content, later[0].spans[0].content);
        assert!(first[0].spans[0].content.starts_with("> "));
        assert_eq!(first[0].width(), 20);
        assert_eq!(later[0].width(), 20);
    }

    #[test]
    fn selected_sidebar_context_overflows_when_worktree_name_overflows() {
        let mut view = sidebar_test_view("session-1");
        view.snapshot.current_working_directory = Some(PathBuf::from(
            "/workspace/triage/worktrees/websocket-session-api",
        ));
        view.snapshot.context = Some(triage_core::session::SessionContext {
            repository_root: Some(PathBuf::from("/workspace/triage")),
            worktree_root: Some(PathBuf::from(
                "/workspace/triage/worktrees/very-long-websocket-session-api",
            )),
            branch: Some("feat/ws".to_string()),
        });

        assert!(session_sidebar_overflows(&view, None, 20));
    }

    #[test]
    fn sidebar_visible_rows_keep_selected_session_in_view() {
        let sessions = (1..=4)
            .map(|index| sidebar_test_view(&format!("session-{index}")))
            .collect::<Vec<_>>();

        let rows = sidebar_visible_rows(sessions.iter().map(|s| (s, None)), 3, 20, 0, 3);

        assert_eq!(rows.len(), 3);
        assert!(rows[0].spans.is_empty());
        assert_eq!(rows[1].spans[0].content.as_ref(), "> session-4");
        assert!(rows[2].spans.is_empty());
    }

    #[test]
    fn sidebar_renders_ascii_judge_badges_without_default_shell_noise() {
        let plain = sidebar_test_view("session-1");
        let auto_policy = Some(SessionJudgePolicy {
            explicit: Some(true),
            effective: true,
        });
        let manual_policy = Some(SessionJudgePolicy {
            explicit: Some(false),
            effective: false,
        });
        let inherited_auto = Some(SessionJudgePolicy {
            explicit: None,
            effective: true,
        });

        let auto_rows = session_sidebar_rows(0, 0, &plain, auto_policy, 30, 0);
        assert!(auto_rows[0].spans[0].content.contains("[auto]"));

        let manual_rows = session_sidebar_rows(0, 0, &plain, manual_policy, 30, 0);
        assert!(manual_rows[0].spans[0].content.contains("[ask]"));

        let inherited_plain = session_sidebar_rows(0, 0, &plain, inherited_auto, 30, 0);
        assert!(!inherited_plain[0].spans[0].content.contains("[auto]"));
        assert!(!inherited_plain[0].spans[0].content.contains("*"));

        let mut agent_view = sidebar_test_view("session-2");
        agent_view.snapshot.agent = Some(triage_core::agent::AgentAttachment {
            kind: triage_core::agent::AgentKind::Claude,
            conversation_id: None,
            transcript_path: None,
            exe_path: None,
            last_seen_ms: 1,
        });
        let inherited_agent = session_sidebar_rows(0, 0, &agent_view, inherited_auto, 30, 0);
        assert!(inherited_agent[0].spans[0].content.contains("[auto]"));
    }

    #[test]
    fn sidebar_viewport_start_keeps_selected_group_visible_when_pane_has_slack() {
        assert_eq!(sidebar_viewport_start(20, 15, 20, 6), 14);
    }

    #[test]
    fn sidebar_viewport_start_anchors_oversized_selected_group_at_top() {
        assert_eq!(sidebar_viewport_start(20, 8, 16, 5), 8);
    }

    #[test]
    fn terminal_selection_extracts_only_visible_terminal_text() {
        let view = SessionView {
            session_id: triage_core::session::SessionId::new("session-1").expect("session id"),
            snapshot: triage_core::session::SessionSnapshot {
                output_seq: 0,
                bytes_logged: 0,
                size: SessionSize::default(),
                visible_rows: vec![
                    "ignored".to_string(),
                    "alpha beta".to_string(),
                    "gamma delta".to_string(),
                ],
                styled_rows_start: 0,
                styled_rows: Vec::new(),
                cursor: triage_core::session::TerminalCursor {
                    row: 0,
                    col: 0,
                    visible: false,
                },
                current_working_directory: None,
                context: None,
                bracketed_paste_enabled: false,
                exited: false,
                raw_output: Vec::new(),
                raw_output_start: 0,
                raw_output_prefix: Vec::new(),
                snippet: None,
                snippet_detail: None,
                agent: None,
                parent_session_id: None,
                outlive_parent: false,
                pending_approval: false,
                pending_approval_reason: None,
                exited_live: false,
            },
            lease: triage_core::session::InputLeaseState::default(),
            last_completed: None,
            scroll_offset: 0,
            custom_label: None,
        };
        let area = Rect {
            x: 28,
            y: 0,
            width: 20,
            height: 2,
        };
        let selection = TerminalSelection {
            start: TerminalPoint { col: 2, row: 0 },
            end: TerminalPoint { col: 4, row: 1 },
        };

        assert_eq!(selected_text(&view, area, selection), "pha beta\ngamma");
    }

    #[test]
    fn terminal_selection_preserves_selected_trailing_spaces() {
        let view = SessionView {
            session_id: triage_core::session::SessionId::new("session-1").expect("session id"),
            snapshot: triage_core::session::SessionSnapshot {
                output_seq: 0,
                bytes_logged: 0,
                size: SessionSize::default(),
                visible_rows: vec!["cmd   ".to_string(), "next".to_string()],
                styled_rows_start: 0,
                styled_rows: Vec::new(),
                cursor: triage_core::session::TerminalCursor {
                    row: 0,
                    col: 0,
                    visible: false,
                },
                current_working_directory: None,
                context: None,
                bracketed_paste_enabled: false,
                exited: false,
                raw_output: Vec::new(),
                raw_output_start: 0,
                raw_output_prefix: Vec::new(),
                snippet: None,
                snippet_detail: None,
                agent: None,
                parent_session_id: None,
                outlive_parent: false,
                pending_approval: false,
                pending_approval_reason: None,
                exited_live: false,
            },
            lease: triage_core::session::InputLeaseState::default(),
            last_completed: None,
            scroll_offset: 0,
            custom_label: None,
        };
        let area = Rect {
            x: SIDEBAR_COLS,
            y: 0,
            width: 20,
            height: 2,
        };
        let selection = TerminalSelection {
            start: TerminalPoint { col: 0, row: 0 },
            end: TerminalPoint { col: 1, row: 1 },
        };

        assert_eq!(selected_text(&view, area, selection), "cmd   \nne");
    }

    #[test]
    fn terminal_selection_preserves_empty_middle_lines() {
        let view = SessionView {
            session_id: triage_core::session::SessionId::new("session-1").expect("session id"),
            snapshot: triage_core::session::SessionSnapshot {
                output_seq: 0,
                bytes_logged: 0,
                size: SessionSize::default(),
                visible_rows: vec!["first".to_string(), String::new(), "third".to_string()],
                styled_rows_start: 0,
                styled_rows: Vec::new(),
                cursor: triage_core::session::TerminalCursor {
                    row: 0,
                    col: 0,
                    visible: false,
                },
                current_working_directory: None,
                context: None,
                bracketed_paste_enabled: false,
                exited: false,
                raw_output: Vec::new(),
                raw_output_start: 0,
                raw_output_prefix: Vec::new(),
                snippet: None,
                snippet_detail: None,
                agent: None,
                parent_session_id: None,
                outlive_parent: false,
                pending_approval: false,
                pending_approval_reason: None,
                exited_live: false,
            },
            lease: triage_core::session::InputLeaseState::default(),
            last_completed: None,
            scroll_offset: 0,
            custom_label: None,
        };
        let area = Rect {
            x: SIDEBAR_COLS,
            y: 0,
            width: 20,
            height: 3,
        };
        let selection = TerminalSelection {
            start: TerminalPoint { col: 0, row: 0 },
            end: TerminalPoint { col: 4, row: 2 },
        };

        assert_eq!(selected_text(&view, area, selection), "first\n\nthird");
    }

    #[test]
    fn terminal_selection_middle_rows_stop_at_row_text() {
        let row_index = 1;
        let selection = VisibleSelection {
            start: TerminalPoint { col: 2, row: 0 },
            end: TerminalPoint { col: 8, row: 2 },
        };

        assert_eq!(
            selected_row_bounds("abc", row_index, selection),
            Some((0, 3))
        );
    }

    #[test]
    fn terminal_selection_is_active_only_after_dragging() {
        let mut selection = TerminalSelection::new(TerminalPoint { col: 4, row: 2 });

        assert!(!selection.is_active());

        selection.update(TerminalPoint { col: 4, row: 2 });
        assert!(!selection.is_active());

        selection.update(TerminalPoint { col: 5, row: 2 });
        assert!(selection.is_active());
    }

    #[test]
    fn terminal_point_clamps_to_terminal_pane() {
        let area = Rect {
            x: 28,
            y: 1,
            width: 10,
            height: 4,
        };
        let point = terminal_point_from_mouse(
            area,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 3,
                row: 99,
                modifiers: KeyModifiers::NONE,
            },
        )
        .expect("terminal point");

        assert_eq!(point, TerminalPoint { col: 0, row: 3 });
    }

    #[test]
    fn terminal_render_cols_expands_to_terminal_pane_width() {
        let area = Rect::new(0, 0, 102, 24);

        assert_eq!(terminal_render_cols(area), 102);
    }

    #[test]
    fn terminal_render_cols_uses_terminal_pane_width_when_snapshot_is_wider() {
        let area = Rect::new(0, 0, 72, 24);

        assert_eq!(terminal_render_cols(area), 72);
    }

    #[test]
    fn styled_row_pads_trailing_background_to_session_width() {
        let row = StyledRow {
            spans: vec![StyledSpan {
                text: "input".to_string(),
                style: TerminalStyle {
                    background: Some(TerminalColor {
                        red: 10,
                        green: 20,
                        blue: 30,
                    }),
                    ..TerminalStyle::default()
                },
            }],
        };

        let line = styled_row_to_line(&row, 8);

        assert_eq!(line.width(), 8);
        // The trailing background must be carried by explicit spans only, never
        // by a line-wide base style: a line-wide background bleeds onto leading
        // cells whose own style has no background (regression seen as a grey
        // wash over Claude Code's input box).
        assert!(line.style.bg.is_none());
        assert_eq!(line.spans.len(), 2);
        assert!(line.spans[0].style.bg.is_some());
        assert_eq!(line.spans[1].content.as_ref(), "   ");
        assert!(line.spans[1].style.bg.is_some());
    }

    #[test]
    fn styled_selected_row_pads_trailing_background_without_line_style() {
        let row = StyledRow {
            spans: vec![StyledSpan {
                text: "input".to_string(),
                style: TerminalStyle {
                    background: Some(TerminalColor {
                        red: 10,
                        green: 20,
                        blue: 30,
                    }),
                    ..TerminalStyle::default()
                },
            }],
        };

        let line = styled_selected_row_to_line(
            &row,
            8,
            0,
            VisibleSelection {
                start: TerminalPoint { col: 1, row: 0 },
                end: TerminalPoint { col: 3, row: 0 },
            },
        );

        assert_eq!(line.width(), 8);
        assert!(line.style.bg.is_none());
        assert_eq!(
            line.spans.last().expect("trailing span").content.as_ref(),
            "   "
        );
        assert!(line.spans.last().expect("trailing span").style.bg.is_some());
    }

    #[test]
    fn styled_rows_preserve_blank_rows() {
        let rows = vec![
            StyledRow {
                spans: vec![StyledSpan {
                    text: "top".to_string(),
                    style: TerminalStyle::default(),
                }],
            },
            StyledRow { spans: Vec::new() },
            StyledRow {
                spans: vec![StyledSpan {
                    text: "bottom".to_string(),
                    style: TerminalStyle::default(),
                }],
            },
        ];

        let lines = styled_rows_to_lines(&rows, 8);

        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].spans[0].content.as_ref(), "top");
        assert!(lines[1].spans.is_empty());
        assert_eq!(lines[2].spans[0].content.as_ref(), "bottom");
    }

    #[test]
    fn styled_selection_preserves_span_colors() {
        let red = TerminalColor {
            red: 200,
            green: 10,
            blue: 10,
        };
        let blue = TerminalColor {
            red: 10,
            green: 40,
            blue: 220,
        };
        let row = StyledRow {
            spans: vec![
                StyledSpan {
                    text: "red".to_string(),
                    style: TerminalStyle {
                        foreground: Some(red),
                        background: Some(TerminalColor {
                            red: 20,
                            green: 20,
                            blue: 20,
                        }),
                        ..TerminalStyle::default()
                    },
                },
                StyledSpan {
                    text: "green".to_string(),
                    style: TerminalStyle {
                        foreground: Some(blue),
                        ..TerminalStyle::default()
                    },
                },
            ],
        };

        let line = styled_selected_row_to_line(
            &row,
            8,
            0,
            VisibleSelection {
                start: TerminalPoint { col: 1, row: 0 },
                end: TerminalPoint { col: 4, row: 0 },
            },
        );

        assert_eq!(line.spans[0].content.as_ref(), "r");
        assert_eq!(line.spans[1].content.as_ref(), "ed");
        assert_eq!(line.spans[2].content.as_ref(), "gr");
        assert_eq!(line.spans[3].content.as_ref(), "een");
        assert_eq!(line.spans[1].style.fg, Some(ratatui_color(red)));
        assert!(line.spans[1].style.bg.is_some());
        assert_eq!(line.spans[2].style.fg, Some(ratatui_color(blue)));
        assert!(
            line.spans[1]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            line.spans[2]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn styled_rows_are_selected_from_full_snapshot_range() {
        let snapshot = triage_core::session::SessionSnapshot {
            output_seq: 0,
            bytes_logged: 0,
            size: SessionSize::default(),
            visible_rows: vec![
                "history".to_string(),
                "visible-1".to_string(),
                "visible-2".to_string(),
            ],
            styled_rows_start: 0,
            styled_rows: vec![
                StyledRow {
                    spans: vec![StyledSpan {
                        text: "history".to_string(),
                        style: TerminalStyle::default(),
                    }],
                },
                StyledRow {
                    spans: vec![StyledSpan {
                        text: "visible-1".to_string(),
                        style: TerminalStyle::default(),
                    }],
                },
                StyledRow {
                    spans: vec![StyledSpan {
                        text: "visible-2".to_string(),
                        style: TerminalStyle::default(),
                    }],
                },
            ],
            cursor: TerminalCursor {
                row: 2,
                col: 0,
                visible: true,
            },
            current_working_directory: None,
            context: None,
            bracketed_paste_enabled: false,
            exited: false,
            raw_output: Vec::new(),
            raw_output_start: 0,
            raw_output_prefix: Vec::new(),
            snippet: None,
            snippet_detail: None,
            agent: None,
            parent_session_id: None,
            outlive_parent: false,
            pending_approval: false,
            pending_approval_reason: None,
            exited_live: false,
        };

        assert!(styled_rows_for_visible_range(&snapshot, 0, 2).is_some());
        assert!(styled_rows_for_visible_range(&snapshot, 1, 3).is_some());
    }

    #[test]
    fn stale_styled_rows_are_rejected_when_text_no_longer_matches_visible_rows() {
        let snapshot = triage_core::session::SessionSnapshot {
            output_seq: 0,
            bytes_logged: 0,
            size: SessionSize::default(),
            visible_rows: vec!["".to_string()],
            styled_rows_start: 0,
            styled_rows: vec![StyledRow {
                spans: vec![StyledSpan {
                    text: "submitted prompt".to_string(),
                    style: TerminalStyle::default(),
                }],
            }],
            cursor: TerminalCursor {
                row: 0,
                col: 0,
                visible: true,
            },
            current_working_directory: None,
            context: None,
            bracketed_paste_enabled: false,
            exited: false,
            raw_output: Vec::new(),
            raw_output_start: 0,
            raw_output_prefix: Vec::new(),
            snippet: None,
            snippet_detail: None,
            agent: None,
            parent_session_id: None,
            outlive_parent: false,
            pending_approval: false,
            pending_approval_reason: None,
            exited_live: false,
        };

        assert!(styled_rows_for_visible_range(&snapshot, 0, 1).is_none());
    }

    #[test]
    fn terminal_cursor_position_maps_visible_screen_to_terminal_area() {
        let area = Rect::new(10, 5, 82, 24);
        let cursor = TerminalCursor {
            row: 20,
            col: 7,
            visible: true,
        };

        assert_eq!(
            terminal_cursor_position(area, 3, &cursor),
            Some(Position::new(17, 22))
        );
    }

    #[test]
    fn dim_terminal_style_maps_to_ratatui_modifier() {
        let style = ratatui_style(&TerminalStyle {
            dim: true,
            ..TerminalStyle::default()
        });

        assert!(style.add_modifier.contains(Modifier::DIM));
    }

    fn sidebar_test_view(session_id: &str) -> SessionView {
        SessionView {
            session_id: triage_core::session::SessionId::new(session_id).expect("session id"),
            snapshot: triage_core::session::SessionSnapshot {
                output_seq: 0,
                bytes_logged: 0,
                size: SessionSize::default(),
                visible_rows: Vec::new(),
                styled_rows_start: 0,
                styled_rows: Vec::new(),
                cursor: TerminalCursor {
                    row: 0,
                    col: 0,
                    visible: false,
                },
                current_working_directory: None,
                context: None,
                bracketed_paste_enabled: false,
                exited: false,
                raw_output: Vec::new(),
                raw_output_start: 0,
                raw_output_prefix: Vec::new(),
                snippet: None,
                snippet_detail: None,
                agent: None,
                parent_session_id: None,
                outlive_parent: false,
                pending_approval: false,
                pending_approval_reason: None,
                exited_live: false,
            },
            lease: triage_core::session::InputLeaseState::default(),
            last_completed: None,
            scroll_offset: 0,
            custom_label: None,
        }
    }

    #[test]
    fn terminal_cursor_position_hides_out_of_view_cursor() {
        let area = Rect::new(0, 0, 82, 24);
        let cursor = TerminalCursor {
            row: 2,
            col: 7,
            visible: true,
        };

        assert_eq!(terminal_cursor_position(area, 3, &cursor), None);
    }

    #[test]
    fn startup_mode_defaults_to_daemon_socket() {
        let startup_mode = StartupMode::from_args(Vec::<OsString>::new()).expect("startup mode");

        // Wherever the daemon's local IPC transport exists (Unix + Windows), a
        // bare `triage` defaults to attaching to the running daemon.
        #[cfg(any(unix, windows))]
        assert!(matches!(startup_mode, StartupMode::Daemon { .. }));
        #[cfg(not(any(unix, windows)))]
        assert_eq!(startup_mode, StartupMode::Embedded);
    }

    #[test]
    fn startup_mode_accepts_explicit_socket() {
        assert_eq!(
            StartupMode::from_args([
                OsString::from("--socket"),
                OsString::from("/tmp/triage.sock")
            ])
            .expect("startup mode"),
            StartupMode::Daemon {
                socket_path: PathBuf::from("/tmp/triage.sock")
            }
        );
    }

    #[test]
    fn startup_mode_accepts_explicit_embedded_mode() {
        assert_eq!(
            StartupMode::from_args([OsString::from("--embedded")]).expect("startup mode"),
            StartupMode::Embedded
        );
    }

    #[test]
    fn startup_mode_rejects_ambiguous_mode() {
        let error = StartupMode::from_args([
            OsString::from("--embedded"),
            OsString::from("--socket"),
            OsString::from("/tmp/triage.sock"),
        ])
        .expect_err("ambiguous mode should fail");

        assert!(error.to_string().contains("--embedded cannot be combined"));
    }

    #[test]
    fn startup_mode_rejects_reverse_ambiguous_mode() {
        let error = StartupMode::from_args([
            OsString::from("--socket"),
            OsString::from("/tmp/triage.sock"),
            OsString::from("--embedded"),
        ])
        .expect_err("ambiguous mode should fail");

        assert!(error.to_string().contains("--embedded cannot be combined"));
    }

    #[test]
    fn startup_mode_accepts_help() {
        assert_eq!(
            StartupMode::from_args([OsString::from("--help")]).expect("startup mode"),
            StartupMode::Help
        );
        assert_eq!(
            StartupMode::from_args([OsString::from("-h")]).expect("startup mode"),
            StartupMode::Help
        );
    }

    #[test]
    fn startup_mode_accepts_pair_without_args() {
        assert_eq!(
            StartupMode::from_args([OsString::from("pair")]).expect("startup mode"),
            StartupMode::Pair {
                socket_path: None,
                device_code: None,
            }
        );
    }

    #[test]
    fn startup_mode_accepts_pair_with_device_code() {
        assert_eq!(
            StartupMode::from_args([OsString::from("pair"), OsString::from("ABCD-EFGH"),])
                .expect("startup mode"),
            StartupMode::Pair {
                socket_path: None,
                device_code: Some("ABCD-EFGH".to_string()),
            }
        );
    }

    #[test]
    fn startup_mode_accepts_pair_with_socket_and_device_code() {
        assert_eq!(
            StartupMode::from_args([
                OsString::from("--socket"),
                OsString::from("/tmp/custom.sock"),
                OsString::from("pair"),
                OsString::from("WXYZ-1234"),
            ])
            .expect("startup mode"),
            StartupMode::Pair {
                socket_path: Some(PathBuf::from("/tmp/custom.sock")),
                device_code: Some("WXYZ-1234".to_string()),
            }
        );
    }

    #[test]
    fn startup_mode_rejects_pair_combined_with_embedded() {
        let error = StartupMode::from_args([OsString::from("pair"), OsString::from("--embedded")])
            .expect_err("ambiguous mode should fail");

        assert!(error.to_string().contains("cannot combine multiple modes"));
    }

    #[test]
    fn run_pair_fails_when_device_code_missing_in_non_interactive_env() {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            let err = run_pair(None, None)
                .expect_err("should reject missing device code when non-interactive");
            assert!(
                err.to_string()
                    .contains("Device code is required in non-interactive environments")
            );
        }
    }

    #[test]
    fn sidebar_scrolls_wide_cjk_title_and_keeps_suffix_intact() {
        let mut view = sidebar_test_view("session-1");
        view.custom_label = Some("日本語のとても長いブランチ名テスト".to_string());
        view.snapshot.pending_approval = true;
        view.snapshot.pending_approval_reason = Some("confirm".to_string());

        let width = 26usize;
        assert!(session_sidebar_overflows(&view, None, width));
        let mut rendered_titles = Vec::new();
        for offset in 0..8 {
            let rows = session_sidebar_rows(0, 0, &view, None, width, offset);
            let title_text = rows[0].spans[0].content.as_ref().to_string();
            assert!(UnicodeWidthStr::width(title_text.as_str()) <= width);
            assert!(title_text.ends_with(" [!]"));
            rendered_titles.push(title_text);
        }
        assert!(rendered_titles.windows(2).any(|w| w[0] != w[1]));
    }

    #[test]
    fn sidebar_suppresses_windows_verbatim_system_paths_and_keeps_unix_windows_repo() {
        assert_eq!(meaningful_cwd_leaf(Path::new(r"\\?\C:\Windows")), None);
        assert_eq!(
            meaningful_cwd_leaf(Path::new(r"\\?\C:\Windows\System32")),
            None
        );
        assert_eq!(
            meaningful_cwd_leaf(Path::new(r"C:\Windows\Sysnative")),
            None
        );
        assert_eq!(
            meaningful_cwd_leaf(Path::new("/home/dev/windows")),
            Some("windows".to_string())
        );

        let view = sidebar_test_view("session-1");
        assert!(!session_sidebar_overflows(&view, None, 2));
    }

    #[test]
    fn draw_sidebar_and_status_render_chat_hints_and_badges() {
        let mut chat_ui = chat_ui::ChatUiState::new();
        chat_ui.channels = vec![
            chat_ui::ChatChannelSummary {
                channel: triage_core::chat::ChatChannel {
                    id: triage_core::chat::ChannelId::default(),
                    name: "general".to_string(),
                    kind: triage_core::chat::ChannelKind::Public,
                    topic: None,
                    repo_root: None,
                    member_ids: Vec::new(),
                    last_message_id: 2,
                    last_activity_ms: 100,
                    unread_count: 3,
                    unread_mention_count: 1,
                    archived: false,
                },
            },
            chat_ui::ChatChannelSummary {
                channel: triage_core::chat::ChatChannel {
                    id: triage_core::chat::ChannelId::new("dm-human-s1").unwrap(),
                    name: "@backend, @human".to_string(),
                    kind: triage_core::chat::ChannelKind::Direct,
                    topic: None,
                    repo_root: None,
                    member_ids: Vec::new(),
                    last_message_id: 1,
                    last_activity_ms: 90,
                    unread_count: 0,
                    unread_mention_count: 0,
                    archived: false,
                },
            },
        ];

        let view = triage::SessionView {
            session_id: triage_core::session::SessionId::new("s1").unwrap(),
            snapshot: triage_core::session::SessionSnapshot {
                output_seq: 1,
                bytes_logged: 42,
                size: triage_core::session::SessionSize::default(),
                visible_rows: vec!["ready".to_string()],
                styled_rows_start: 0,
                styled_rows: Vec::new(),
                cursor: triage_core::session::TerminalCursor {
                    row: 0,
                    col: 0,
                    visible: true,
                },
                current_working_directory: None,
                context: None,
                bracketed_paste_enabled: false,
                exited: false,
                raw_output: Vec::new(),
                raw_output_start: 0,
                raw_output_prefix: Vec::new(),
                snippet: None,
                snippet_detail: None,
                agent: None,
                parent_session_id: None,
                outlive_parent: false,
                pending_approval: false,
                pending_approval_reason: None,
                exited_live: false,
            },
            lease: triage_core::session::InputLeaseState::default(),
            last_completed: None,
            scroll_offset: 0,
            custom_label: None,
        };
        let backend = ratatui::backend::TestBackend::new(120, 4);
        let mut term = ratatui::Terminal::new(backend).unwrap();

        // Mentions + unreads in status bar, draw_sidebar footer (height >= 8 vs < 8),
        // and draw() switching between terminal and ChatUiState.
        struct StubDrawApi(SessionView);
        impl triage_core::session::SessionApi for StubDrawApi {
            fn list_sessions(&self) -> Result<Vec<triage_core::session::SessionId>> {
                Ok(vec![self.0.session_id.clone()])
            }
            fn start_session(
                &self,
                _request: triage_core::session::StartSessionRequest,
            ) -> Result<triage_core::session::SessionId> {
                Ok(self.0.session_id.clone())
            }
            fn attach_session(
                &self,
                _request: triage_core::session::AttachSessionRequest,
            ) -> Result<triage_core::session::AttachSessionResponse> {
                Ok(triage_core::session::AttachSessionResponse {
                    snapshot: self.0.snapshot.clone(),
                    lease: triage_core::session::InputLeaseState::default(),
                })
            }
            fn subscribe_session_events(
                &self,
                _session_id: triage_core::session::SessionId,
            ) -> Result<triage_core::session::SessionEventReceiver> {
                let (_tx, rx) = std::sync::mpsc::channel();
                Ok(rx)
            }
            fn acquire_input_lease(
                &self,
                request: triage_core::session::InputLeaseRequest,
            ) -> Result<triage_core::session::LeaseChange> {
                Ok(triage_core::session::LeaseChange {
                    generation: 1,
                    previous: None,
                    current: Some(triage_core::session::InputLeaseHolder {
                        client_id: request.client_id,
                        kind: request.kind,
                    }),
                    action: triage_core::session::LeaseChangeAction::Acquired,
                })
            }
            fn release_input_lease(
                &self,
                _session_id: triage_core::session::SessionId,
                _client_id: triage_core::session::ClientId,
            ) -> Result<triage_core::session::LeaseChange> {
                Ok(triage_core::session::LeaseChange {
                    generation: 1,
                    previous: None,
                    current: None,
                    action: triage_core::session::LeaseChangeAction::Released,
                })
            }
            fn write_input(&self, _request: triage_core::session::WriteInputRequest) -> Result<()> {
                Ok(())
            }
            fn resize_session(
                &self,
                _request: triage_core::session::ResizeSessionRequest,
            ) -> Result<triage_core::session::SessionSnapshot> {
                Ok(self.0.snapshot.clone())
            }
            fn snapshot_session(
                &self,
                _session_id: triage_core::session::SessionId,
            ) -> Result<triage_core::session::SessionSnapshot> {
                Ok(self.0.snapshot.clone())
            }
            fn styled_rows(
                &self,
                _request: triage_core::session::StyledRowsRequest,
            ) -> Result<triage_core::session::StyledRowsResponse> {
                unreachable!()
            }
            fn shutdown_session(
                &self,
                _session_id: triage_core::session::SessionId,
            ) -> Result<triage_core::session::CompletedSession> {
                unreachable!()
            }
        }

        let app = LocalSessionApp::start_with_api(
            Box::new(StubDrawApi(view.clone())),
            SessionSize::default(),
            false,
        )
        .unwrap();

        let buf_text = |term: &ratatui::Terminal<ratatui::backend::TestBackend>| -> String {
            term.backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect()
        };

        // draw_status renders unread/mention summary.
        term.draw(|f| {
            draw_status(f, f.area(), &view, None, None, chat_ui.unread_totals());
        })
        .unwrap();
        assert!(buf_text(&term).contains("F6 chat(3 @1)"));

        // draw_sidebar renders chat footer at height >= 8 and hides it at height < 8.
        let mut sb_tall =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(28, 12)).unwrap();
        sb_tall
            .draw(|f| draw_sidebar(f, f.area(), &app, 0, &chat_ui))
            .unwrap();
        let sb_tall_text = buf_text(&sb_tall);
        assert!(sb_tall_text.contains("Chat (F6): 3 unread @1"));
        assert!(sb_tall_text.contains("#general (3)"));
        assert!(sb_tall_text.contains("@backend, @human"));
        assert!(!sb_tall_text.contains("@@"));

        // draw_sidebar strips control/escape bytes from channel names.
        let mut dirty_chat_ui = crate::chat_ui::ChatUiState::new();
        dirty_chat_ui.channels = vec![crate::chat_ui::ChatChannelSummary {
            channel: triage_core::chat::ChatChannel {
                id: triage_core::chat::ChannelId::new("ops").unwrap(),
                name: "ops\x1b[2J\x07".to_string(),
                kind: triage_core::chat::ChannelKind::Public,
                topic: None,
                repo_root: None,
                member_ids: vec!["human".to_string()],
                last_message_id: 0,
                last_activity_ms: 0,
                unread_count: 1,
                unread_mention_count: 0,
                archived: false,
            },
        }];
        let mut sb_sanitized =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(28, 12)).unwrap();
        sb_sanitized
            .draw(|f| draw_sidebar(f, f.area(), &app, 0, &dirty_chat_ui))
            .unwrap();
        for cell in sb_sanitized.backend().buffer().content() {
            assert!(
                !cell.symbol().chars().any(char::is_control),
                "sidebar cell leaked control char: {:?}",
                cell.symbol()
            );
        }
        assert!(buf_text(&sb_sanitized).contains("#ops[2J (1)"));

        let mut sb_height7 =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(28, 7)).unwrap();
        sb_height7
            .draw(|f| draw_sidebar(f, f.area(), &app, 0, &chat_ui))
            .unwrap();
        assert!(!buf_text(&sb_height7).contains("Chat (F6):"));

        let mut sb_short =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(28, 6)).unwrap();
        sb_short
            .draw(|f| draw_sidebar(f, f.area(), &app, 0, &chat_ui))
            .unwrap();
        assert!(!buf_text(&sb_short).contains("Chat (F6):"));

        // draw() switches main pane from terminal to ChatUiState when chat_ui.open is true.
        let wide_backend = ratatui::backend::TestBackend::new(130, 24);
        let mut wide_term = ratatui::Terminal::new(wide_backend).unwrap();
        let closed_state = DrawState {
            sidebar_visible: true,
            pending_confirmation: None,
            selection: None,
            sidebar_scroll_offset: 0,
            settings: None,
            chat_ui: &chat_ui,
        };
        wide_term
            .draw(|f| {
                draw(f, &app, &closed_state);
            })
            .unwrap();
        let closed_text = buf_text(&wide_term);
        assert!(closed_text.contains("ready"));
        assert!(closed_text.contains("F6 chat(3 @1)"));
        assert!(!closed_text.contains("CHANNELS & DMs"));

        chat_ui.open = true;
        let open_state = DrawState {
            sidebar_visible: true,
            pending_confirmation: None,
            selection: None,
            sidebar_scroll_offset: 0,
            settings: None,
            chat_ui: &chat_ui,
        };
        wide_term
            .draw(|f| {
                draw(f, &app, &open_state);
            })
            .unwrap();
        let chat_text = buf_text(&wide_term);
        assert!(chat_text.contains("CHANNELS & DMs"));
        assert!(chat_text.contains("#general"));
        assert!(chat_text.contains("@backend, @human"));
        assert!(!chat_text.contains("#@backend"));
        assert!(!chat_text.contains("@@"));

        let no_sidebar_state = DrawState {
            sidebar_visible: false,
            pending_confirmation: None,
            selection: None,
            sidebar_scroll_offset: 0,
            settings: None,
            chat_ui: &chat_ui,
        };
        wide_term
            .draw(|f| {
                draw(f, &app, &no_sidebar_state);
            })
            .unwrap();
        assert!(buf_text(&wide_term).contains("CHANNELS & DMs"));
    }
}
