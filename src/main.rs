#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod engine;
mod platform;
mod providers;
mod state;
mod ui;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use slint::ComponentHandle;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

use crate::core::config::load_config;
use crate::core::modes::load_modes;
use crate::engine::Engine;
use crate::platform::capture::Capture;
use crate::platform::caret::{CaretHookService, FocusEvent};
use crate::platform::context::Context as ContextImpl;
use crate::platform::hotkey::{self, HotkeyService};
use crate::platform::launch;
use crate::platform::replace::Replace;
use crate::platform::traits::{ContextProbe, TextCapture, TextReplace};
use crate::platform::tray::{TrayEvent, TrayMenu, TrayService, TRAY_ICON_PNG};
use crate::providers::{build_provider, Provider};
use crate::state::{AppState, UiCommand, UiEvent};
use crate::ui::{
    bridge, overlay_window, pencil_controller::PencilController, pencil_window, workspace_window,
};

fn main() -> Result<()> {
    init_tracing();
    tracing::info!("Quill boot");

    launch::check_desktop().inspect_err(|e| tracing::error!("{e}"))?;
    let Some(first_copy) = launch::first_copy(&quill_dir()) else {
        tracing::info!("Quill is running already; it was asked to show itself");
        return Ok(());
    };

    crate::platform::screen::enable_dpi_awareness();
    crate::platform::window::init_event_loop().context("prepare the event loop")?;

    // Build an explicit multi-thread tokio runtime. We cannot use
    // `#[tokio::main]` because Slint takes ownership of the main thread via
    // `window.run()` and cannot be moved to a tokio worker.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    let rt_handle = rt.handle().clone();

    let config = load_config();
    let (modes, chains) = load_modes(&config);

    // Bring the history SQLite schema up before any query can fire. Cheap
    // idempotent `CREATE TABLE IF NOT EXISTS` — safe on every boot. Failing
    // here is non-fatal (history features degrade gracefully); we warn and
    // flip the HISTORY_USABLE flag so every subsequent call short-circuits
    // early instead of re-opening, re-failing, and spamming the log.
    if config.history.enabled {
        if let Err(e) = crate::core::history::init_db() {
            tracing::warn!("history::init_db failed (history features disabled): {e}");
            crate::core::history::HISTORY_USABLE.store(false, std::sync::atomic::Ordering::Release);
        }
    } else {
        // History is opt-out via user.yaml. Disable the usability flag so
        // no stray call re-opens the DB unexpectedly.
        crate::core::history::HISTORY_USABLE.store(false, std::sync::atomic::Ordering::Release);
    }

    let state = Arc::new(Mutex::new(AppState::new()));
    // Clone for the bridge's command forwarder — callbacks need to sync
    // overlay TextInput edits into AppState before dispatching commands.
    let state_for_bridge = Arc::clone(&state);
    let (event_tx, event_rx) = mpsc::unbounded_channel::<UiEvent>();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<UiCommand>();

    let capture_impl: Arc<dyn TextCapture> = Arc::new(Capture);
    let replace_impl: Arc<dyn TextReplace> = Arc::new(Replace);
    let context_impl: Arc<dyn ContextProbe> = Arc::new(ContextImpl);
    let provider: Arc<dyn Provider> = build_provider(&config);

    let engine = Engine::new(
        config.clone(),
        modes.clone(),
        chains.clone(),
        state,
        event_tx,
        capture_impl,
        replace_impl,
        context_impl,
        provider,
    );

    // Build the windows. The native window does not exist until winit spins the
    // event loop and `show()` is called; visual treatment (the native shadow)
    // is applied lazily after the first show for each.
    //
    // The floating card: summoned by the hotkey next to the selected text,
    // frameless, always on top. Constructed but hidden at startup.
    let overlay = overlay_window::build()?;
    // The tabbed workspace (Write / History / Tutor / Compare / Settings).
    // Normal taskbar window, resizable, NOT always-on-top. Close button
    // hides to tray — the app only quits from the tray.
    let workspace = workspace_window::build()?;
    // Window icons are bound at Slint compile time via each Window's
    // `icon: @image-url(...)` declaration. Slint routes that to winit's
    // set_window_icon, which Windows reads for the taskbar entry of the
    // running process.
    // Slint globals are per-window, so seed + install MUST target both
    // windows. See `ui/bridge.rs` header for the full explanation.
    let card = bridge::seed_bridge(&workspace, &overlay, &config, &modes, &chains);
    let shortcuts = Rc::new(RefCell::new(new_shortcuts(
        engine.clone(),
        rt_handle.clone(),
    )?));
    bridge::install_command_forwarder(
        &workspace,
        &overlay,
        Arc::clone(&card),
        Arc::clone(&state_for_bridge),
        cmd_tx.clone(),
        &config,
        Rc::clone(&shortcuts),
    );
    if let Some(shortcut) = shortcuts.borrow().current() {
        tracing::info!("overlay hotkey registered: {shortcut}");
    }
    bridge::spawn_event_pump(&workspace, &overlay, card, event_rx, &rt_handle);
    {
        let workspace = workspace.as_weak();
        let engine = engine.clone();
        hotkey::on_lost(move |message| {
            summon_workspace(workspace.clone(), Some("settings".into()));
            warn(&engine, message);
        });
    }

    // "Open workspace" in the card's action menu, and "Open settings" when a
    // run failed.
    {
        let workspace = workspace.as_weak();
        overlay
            .global::<ui::CardBridge>()
            .on_open_workspace(move |tab| summon_workspace(workspace.clone(), Some(tab)));
    }

    // Pre-load history so the History tab is populated on first open.
    {
        let engine = engine.clone();
        rt_handle.spawn(async move {
            engine
                .handle_command(crate::state::UiCommand::LoadHistory { limit: 100 })
                .await;
        });
    }

    // Clipboard monitor — opt-in via `clipboard_monitor.enabled` in
    // user.yaml. Requires app restart to pick up runtime enable/disable
    // changes: we check the flag ONCE here at startup and only spawn the
    // monitor thread + drain task if enabled. Flipping the yaml value
    // later won't start a new monitor until the next boot.
    //
    // When enabled, we spawn a tokio task that drains the monitor's
    // channel and emits an informational toast each time fresh clipboard
    // text appears.
    if config.clipboard_monitor.enabled {
        let mut rx = crate::core::clipboard::start_clipboard_monitor();
        let engine_mon = engine.clone();
        rt_handle.spawn(async move {
            while let Some(text) = rx.recv().await {
                // Short preview so the toast doesn't wrap.
                let preview: String = text.chars().take(80).collect();
                let message = if preview.is_empty() {
                    "New clipboard text — press hotkey to transform".to_string()
                } else {
                    format!("New clipboard text: \"{preview}\" — press hotkey to transform")
                };
                engine_mon.emit(crate::state::UiEvent::Toast {
                    kind: crate::state::app_state::ToastKind::Info,
                    message,
                });
            }
        });
    }

    // Floating pencil indicator — appears next to the caret when the user
    // focuses an editable text control. Clicking it triggers the same flow
    // as the global hotkey.
    let pencil = pencil_window::build()?;
    let (caret_tx, caret_rx) = std::sync::mpsc::channel::<FocusEvent>();
    let _caret_service = CaretHookService::start(caret_tx).context("start caret hook service")?;
    // Without focus events the pencil can never appear, so don't start the
    // worker thread and timer that would poll for it.
    let (_pencil_controller, _pencil_proximity_timer) = if _caret_service.is_some() {
        (
            Some(PencilController::start(&pencil, caret_rx)),
            Some(pencil_window::install_proximity_toggle(&pencil)),
        )
    } else {
        tracing::info!("pencil indicator disabled: no caret tracking on this system yet");
        (None, None)
    };

    // Pencil click → trigger the same flow as the hotkey. We capture the
    // foreground window here on the Slint main thread BEFORE hopping to
    // tokio, because by the time the spawned future runs, the overlay may
    // already be in the middle of materializing (a race that caused the
    // snapshot taken inside `handle_hotkey` to point at the wrong window).
    {
        let engine = engine.clone();
        let rt_handle = rt_handle.clone();
        pencil.on_clicked(move || {
            let snapshot = crate::platform::focus::snapshot();
            let engine = engine.clone();
            rt_handle.spawn(async move {
                crate::engine::hotkey_flow::handle_hotkey_with_focus(engine, snapshot).await;
            });
        });
    }

    // Drain UiCommand → engine.handle_command on tokio worker tasks.
    // Each command runs concurrently; cancellation is handled inside the engine.
    {
        let engine = engine.clone();
        rt_handle.spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                let engine = engine.clone();
                tokio::spawn(async move {
                    engine.handle_command(cmd).await;
                });
            }
            tracing::debug!("UiCommand drain shutting down — channel closed");
        });
    }

    // Tray — TrayService wraps tray_icon::TrayIcon which is !Send, so we keep
    // it on the event-loop thread.
    // The `_tray` binding keeps the TrayService alive for the event-loop lifetime.
    //
    // macOS only accepts a status item once the app is running, so there the
    // tray is built by the first turn of the event loop.
    let _tray = Rc::new(RefCell::new(None));
    let tray_error = Rc::new(RefCell::new(None));
    {
        let slot = Rc::clone(&_tray);
        let tray_error = Rc::clone(&tray_error);
        let workspace = workspace.as_weak();
        let engine = engine.clone();
        let state = Arc::clone(&state_for_bridge);
        let build = move || build_tray(workspace, engine, state);
        if cfg!(target_os = "macos") {
            slint::Timer::single_shot(std::time::Duration::ZERO, move || match build() {
                Ok(tray) => *slot.borrow_mut() = Some(tray),
                // The tray holds the only Quit command, so don't run without.
                Err(e) => {
                    *tray_error.borrow_mut() = Some(e);
                    let _ = slint::quit_event_loop();
                }
            });
        } else if cfg!(target_os = "linux") {
            // Many desktops have no tray, and Quill works without one.
            match build() {
                Ok(tray) => *slot.borrow_mut() = Some(tray),
                Err(e) => tracing::warn!("no tray icon: {e:#}"),
            }
        } else {
            *slot.borrow_mut() = Some(build()?);
        }
    }

    // Opening Quill again shows the workspace.
    let second_starts = {
        let workspace = workspace.as_weak();
        first_copy.on_second(&rt_handle, move || {
            tracing::info!("Quill was started again");
            summon_workspace(workspace.clone(), None);
        })
    };

    // Both need the running event loop: macOS says only then how Quill was
    // started, and AppKit has its own handler for "opened again" until then.
    {
        let engine = engine.clone();
        let shortcuts = Rc::clone(&shortcuts);
        let workspace = workspace.as_weak();
        let is_usable = crate::core::config::config_is_usable(&config);
        let tray = Rc::clone(&_tray);
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            let again = workspace.clone();
            launch::on_reopen(move || {
                tracing::info!("Quill was opened again");
                summon_workspace(again.clone(), None);
            });

            let at_login = launch::started_at_login();
            let can_be_used = is_usable && shortcuts.borrow().current().is_some();
            let is_new = engine.welcome_is_due();
            let mut tab = workspace_window::tab_at_start(at_login, can_be_used, is_new);
            // Not about the tray: a panel may be starting together with Quill.
            let notice = launch::notice(true).filter(|_| !at_login);
            if notice.is_some() && is_usable {
                tab = Some("write");
            }
            tracing::info!(at_login, can_be_used, is_new, ?tab, "started");
            if let Some(tab) = tab {
                if can_be_used {
                    engine.emit(UiEvent::Ready);
                }
                summon_workspace(workspace.clone(), Some(tab.into()));
            }
            // After the window, because a hidden one shows no message.
            if let Some(message) = notice {
                warn(&engine, message);
            }
            if cfg!(target_os = "linux") {
                look_for_tray(tray, workspace, engine);
            }
        });
    }

    // Quill boots invisible, unless `tab_at_start` says otherwise.
    // A window materializes later when the user interacts — the overlay on
    // hotkey/pencil press, the workspace on a tray click. The bridge's event
    // pump and the tray summon path handle the actual `show()` call on
    // the Slint thread.
    //
    // CRITICAL: use `run_event_loop_until_quit` (NOT `window.run()` or
    // `run_event_loop`) — those exit as soon as the last visible window
    // closes, which with an invisible-on-startup window means immediately.
    // `run_event_loop_until_quit` only exits on explicit `quit_event_loop()`,
    // which we call from the tray's Quit menu item.
    //
    // The Slint event loop still processes tray_icon's hidden shell-notify
    // message window and the hotkey listener thread's tokio dispatches, so
    // every background subsystem stays alive.
    tracing::info!("Quill ready — entering Slint event loop (hidden, waiting for summon)");
    let ended = slint::run_event_loop_until_quit();
    second_starts.abort();
    // Before anything else is torn down: a paste may still have the user's
    // clipboard, and only this thread can put it back.
    crate::platform::replace::flush_clipboard();
    ended.context("Slint event loop returned an error")?;
    if let Some(e) = tray_error.take() {
        return Err(e);
    }

    // Shutdown order matters, and this is the SPECIFIC real bug we fix:
    //
    // `_pencil_controller` is a `PencilController` whose worker thread
    // blocks on `caret_rx.blocking_recv()`. That `rx` only sees `None`
    // (and thus the thread only exits) once EVERY sender is dropped. The
    // matching sender is held inside `_caret_service`'s hook thread local.
    // If `_pencil_controller` drops BEFORE `_caret_service`, its `Drop`
    // calls `thread.join()` on a worker still parked on `blocking_recv`
    // with a live sender — join blocks forever and main never returns.
    //
    // Natural drop order (reverse declaration) would run
    // `_pencil_controller` BEFORE `_caret_service`, so we explicitly drop
    // in the correct order here.
    //
    // We also drop the hotkey and `_pencil_proximity_timer` first so no
    // callback fires during teardown and touches a half-dead window weak.
    // Then tray, then the Slint windows (releasing every `slint::Weak` held by tokio
    // tasks), then the tokio runtime.
    //
    // Dropping the runtime stops async tasks at their next await, but waits
    // for blocking ones, such as a history save or a paste. A paste can take a
    // second or two; the clipboard is already back by then, see above.
    tracing::info!("Quill exit — explicit drop order to avoid caret/pencil join hang");
    shortcuts.borrow_mut().unregister();
    drop(_pencil_proximity_timer);
    drop(_caret_service);
    drop(_pencil_controller);
    drop(_tray.take());
    drop(overlay);
    drop(workspace);
    drop(pencil);
    drop(rt);
    Ok(())
}

/// Where Quill keeps everything of this user.
fn quill_dir() -> std::path::PathBuf {
    dirs::home_dir().unwrap_or_default().join(".quill")
}

// ── Tracing ───────────────────────────────────────────────────────────────────

fn init_tracing() {
    // Always write logs to ~/.quill/quill.log.YYYY-MM-DD so release builds
    // (which have no console because of `windows_subsystem = "windows"`)
    // still leave a diagnostic trail. Uses the `daily` rolling appender:
    // every local-day boundary the appender closes the current file and
    // opens a fresh one with today's date suffix. This prevents the
    // single-file `never` appender from growing unbounded over long-running
    // sessions.
    //
    // Writes remain synchronous — `RollingFileAppender` implements
    // `MakeWriter` directly, so each log line flushes before returning and
    // the file looks live to an external tailer.
    let log_dir = quill_dir();
    let _ = std::fs::create_dir_all(&log_dir);

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("quill=debug"));

    let file_appender = tracing_appender::rolling::daily(&log_dir, "quill.log");

    // Log retention — cheap one-shot on every boot. List any
    // `quill.log.*` files in ~/.quill, sort lexicographically (the
    // `YYYY-MM-DD` suffix sorts correctly as text), and delete anything
    // older than the most recent 30. Failures are non-fatal.
    if let Ok(entries) = std::fs::read_dir(&log_dir) {
        let mut logs: Vec<std::path::PathBuf> = entries
            .filter_map(|e| e.ok().map(|d| d.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("quill.log."))
                    .unwrap_or(false)
            })
            .collect();
        logs.sort();
        let keep = 30;
        if logs.len() > keep {
            for old in logs.iter().take(logs.len() - keep) {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(file_appender)
        .with_ansi(false)
        .init();

    eprintln!(
        "quill: logging to {}/quill.log.<YYYY-MM-DD>",
        log_dir.display()
    );
}

// ── Hotkey ────────────────────────────────────────────────────────────────────

/// The service for the global shortcut, whose presses capture the selection.
/// The workspace registers the one in the settings with it.
///
/// Call this on the thread of the Slint event loop. On Windows, `global-hotkey`
/// makes a hidden window, and its messages are only dispatched while the thread
/// that made it pumps them. macOS has the same rule.
fn new_shortcuts(engine: Engine, rt: tokio::runtime::Handle) -> Result<HotkeyService> {
    // There is one shortcut, or for a moment two while a new one is saved, so
    // every press is for the card.
    hotkey::on_press(move || {
        let engine = engine.clone();
        rt.spawn(async move {
            crate::engine::hotkey_flow::handle_hotkey(engine).await;
        });
    });
    HotkeyService::new().context("HotkeyService::new")
}

// ── Summon ────────────────────────────────────────────────────────────────────

/// Bring the workspace on-screen from anywhere, optionally
/// switching its active tab. Safe to call from any thread — the actual
/// work is posted onto the Slint event loop.
fn summon_workspace(
    workspace_weak: slint::Weak<ui::WorkspaceWindow>,
    focus_tab: Option<slint::SharedString>,
) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = workspace_weak.upgrade() else {
            return;
        };
        if let Some(tab) = focus_tab {
            window.global::<ui::AppBridge>().set_current_tab(tab);
        }
        let _ = window.show();
        crate::ui::workspace_window::reapply_visual_treatment(&window);
        crate::ui::workspace_window::bring_to_front(&window);
    });
}

/// Show the card without a hotkey capture — used by the tray's "Open Quill"
/// item when the user just wants a scratch prompt.
///
/// Implementation: clear `state.focus_target` (a stale window from a prior
/// hotkey fires Replace into the wrong app) and emit a ShowOverlay event
/// with empty text and no anchor. The event pump's existing ShowOverlay
/// handler centers the overlay, shows it, and broadcasts the clean state
/// into both windows' AppBridges (not just the overlay's own).
fn summon_overlay(engine: Engine, state: Arc<Mutex<AppState>>) {
    // Align with the hotkey-summon path: wipe the previous capture's
    // per-session state entirely before showing a blank scratch overlay.
    // `reset_session` clears selected_text, stream buffer, last_result,
    // etc. We then also clear the stale focus target and mark the overlay
    // visible.
    if let Ok(mut s) = state.lock() {
        s.reset_session();
        s.focus_target = None;
    }
    engine.emit(UiEvent::ShowOverlay {
        text: String::new(),
        context: crate::platform::context::AppContext::default(),
        suggestion: None,
        anchor_rect: None,
    });
}

// ── Tray ──────────────────────────────────────────────────────────────────────

/// Say how to reach and quit Quill on a Linux desktop that shows no icon for it.
/// A panel may still be starting, so keep looking for a while, and take the
/// message back when it comes.
fn look_for_tray(
    tray: Rc<RefCell<Option<TrayService>>>,
    workspace: slint::Weak<ui::WorkspaceWindow>,
    engine: Engine,
) {
    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
    // Every look asks the desktop, which wakes up other programs too.
    const LATER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
    let started = std::time::Instant::now();
    let mut told = None;
    let mut is_decided = false;
    let timer = Rc::new(slint::Timer::default());
    let running = Rc::clone(&timer);
    let look = move || {
        if tray.borrow().as_ref().is_some_and(TrayService::is_shown) {
            tracing::info!("the tray icon is shown");
            crate::platform::window::enable_quit_shortcut(false);
            if let Some(message) = told.take() {
                take_back(&workspace, message);
                // The other half of it may still be true.
                if let Some(message) = launch::notice(true) {
                    warn(&engine, message);
                }
            }
            running.stop();
            return;
        }
        let waited = started.elapsed();
        if let Some(tells) = launch::tells_no_tray(waited).filter(|_| !is_decided) {
            is_decided = true;
            running.set_interval(LATER_INTERVAL);
            tracing::info!(tells, "this desktop has no tray");
            crate::platform::window::enable_quit_shortcut(true);
            if let Some(message) = launch::notice(false).filter(|_| tells) {
                summon_workspace(workspace.clone(), None);
                warn(&engine, message.clone());
                told = Some(message);
            }
        }
        // Without an icon, a panel would not help.
        if is_decided && (waited >= launch::TRAY_LOOK_AGAIN || tray.borrow().is_none()) {
            running.stop();
        }
    };
    timer.start(slint::TimerMode::Repeated, INTERVAL, look);
}

/// Close `message`, if it is still there.
fn take_back(workspace: &slint::Weak<ui::WorkspaceWindow>, message: String) {
    tracing::info!("the message is taken back");
    let _ = workspace.upgrade_in_event_loop(move |window| {
        let bridge = window.global::<ui::WorkspaceBridge>();
        if bridge.get_toast().message == message.as_str() {
            bridge.invoke_dismiss_toast();
        }
    });
}

/// A message in the window that stays until the user closes it.
fn warn(engine: &Engine, message: String) {
    tracing::info!("told the user: {message}");
    let kind = crate::state::ToastKind::Warning;
    engine.emit(UiEvent::Toast { kind, message });
}

/// Build the tray icon and connect its events. `tray_icon::TrayIcon` (held
/// inside `TrayService`) is `!Send` and must stay on the event-loop thread;
/// dropping it removes the icon.
fn build_tray(
    workspace: slint::Weak<ui::WorkspaceWindow>,
    engine: Engine,
    state: Arc<Mutex<AppState>>,
) -> Result<TrayService> {
    TrayService::on_event(move |event| {
        tracing::debug!(?event, "tray event received");
        match event {
            // Left-click the tray icon → open the workspace, the most
            // productive surface.
            TrayEvent::IconClicked => summon_workspace(workspace.clone(), None),
            TrayEvent::MenuItem(TrayMenu::Quit) => {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
            }
            TrayEvent::MenuItem(TrayMenu::Show) => {
                summon_overlay(engine.clone(), Arc::clone(&state));
            }
            TrayEvent::MenuItem(TrayMenu::Workspace) => {
                summon_workspace(workspace.clone(), Some("write".into()));
            }
            TrayEvent::MenuItem(TrayMenu::Settings) => {
                summon_workspace(workspace.clone(), Some("settings".into()));
            }
        }
    });
    let service = TrayService::new(TRAY_ICON_PNG).context("TrayService::new")?;
    tracing::info!("tray icon created");
    Ok(service)
}
