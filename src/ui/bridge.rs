//! Rust ↔ Slint bridge — event pump and command forwarder.
//!
//! ## Per-window globals
//! Slint globals (`AppBridge`, `CardBridge`, `WorkspaceBridge`) are allocated
//! PER WINDOW, not shared across the app: every window constructs its own
//! independent `SharedGlobals` instance — see
//! `i-slint-compiler/generator/rust.rs:1645`. So values must be written to, and
//! callbacks registered on, the window that uses them.
//!
//! ## Windows
//! - **Overlay**: the floating card, summoned by the hotkey next to the
//!   selected text. What it shows is decided in `card`; `Overlay` copies that
//!   to the `CardBridge` after every change.
//! - **Workspace**: a normal window for everything that needs more room. What
//!   it shows is decided in `workspace`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use tokio::sync::mpsc;

use crate::core::config::ThemeChoice;
use crate::platform::hotkey::HotkeyService;
use crate::platform::traits::ScreenRect;
use crate::platform::{screen, window as native_window};
use crate::state::{AppState, Form, UiCommand, UiEvent};
use crate::ui::card::{self, Card, Phase, Placement};
use crate::ui::event_pump::{self, Work};
use crate::ui::review::{Review, Style, LINE};
use crate::ui::{
    workspace, workspace_window, AppBridge, CardBridge, OverlayWindow, WorkspaceWindow,
};

// ── Seed ──────────────────────────────────────────────────────────────────────

/// Seed every window's `AppBridge` with the engine's modes/chains/settings.
/// Called once at startup before any window is shown. Returns the state of the
/// floating card for the other two functions here.
pub fn seed_bridge(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    config: &crate::core::config::Config,
    modes: &std::collections::HashMap<String, crate::core::modes::ModeConfig>,
    chains: &std::collections::HashMap<String, crate::core::modes::ChainConfig>,
) -> SharedCard {
    show_theme(workspace, overlay, config.ui.theme);
    workspace::seed(workspace, config, modes);

    let hints = card::key_hints(cfg!(target_os = "macos"));
    let bridge = overlay.global::<CardBridge>();
    bridge.set_hints(crate::ui::KeyHints {
        enter: hints.enter.into(),
        run: hints.run.into(),
        escape: hints.escape.into(),
        copy: hints.copy.into(),
        retry: hints.retry.into(),
        view: hints.view.into(),
        next: hints.next.into(),
    });
    bridge.set_marks(ModelRc::new(VecModel::default()));
    bridge.on_describe(|text, app| card::describe(&text, &app).into());
    let card = Card::new(
        modes,
        chains,
        &config.ui.overlay.pinned_translate,
        &config.language,
    );
    show_actions(workspace, overlay, &card);
    show_card(overlay, &card);
    Arc::new(Mutex::new(card))
}

/// Both windows change in the same turn of the event loop.
fn show_theme(workspace: &WorkspaceWindow, overlay: &OverlayWindow, theme: ThemeChoice) {
    let choice = match theme {
        ThemeChoice::System => crate::ui::ThemeChoice::System,
        ThemeChoice::Light => crate::ui::ThemeChoice::Light,
        ThemeChoice::Dark => crate::ui::ThemeChoice::Dark,
    };
    overlay.global::<crate::ui::Theme>().set_choice(choice);
    workspace_window::set_theme(workspace, choice);
}

// ── The card ──────────────────────────────────────────────────────────────────

pub type SharedShortcuts = Rc<RefCell<HotkeyService>>;

/// Only used on the UI thread. The mutex lets the event pump carry it there.
pub type SharedCard = Arc<Mutex<Card>>;

fn show_actions(workspace: &WorkspaceWindow, overlay: &OverlayWindow, card: &Card) {
    let first_chain = card.actions.iter().position(|a| a.is_chain);
    let actions: Vec<crate::ui::Choice> = card
        .actions
        .iter()
        .enumerate()
        .map(|(row, action)| crate::ui::Choice {
            id: action.key.as_str().into(),
            label: action.label.as_str().into(),
            starts_group: Some(row) == first_chain,
        })
        .collect();
    let model = slint::ModelRc::new(slint::VecModel::from(actions));
    overlay.global::<CardBridge>().set_actions(model.clone());
    workspace::show_actions(workspace, model);
}

/// Copy the state of the card to its window. Setting a property to the value
/// it has costs nothing.
fn show_card(overlay: &OverlayWindow, card: &Card) {
    let b = overlay.global::<CardBridge>();
    b.set_phase(match card.phase {
        Phase::Ready => crate::ui::CardPhase::Ready,
        Phase::Streaming => crate::ui::CardPhase::Streaming,
        Phase::Finished => crate::ui::CardPhase::Finished,
        Phase::Error => crate::ui::CardPhase::Error,
    });
    b.set_action_id(card.action.0.as_str().into());
    b.set_action_label(card.action.1.as_str().into());
    b.set_action_row(card.action_row().map_or(-1, |row| row as i32));
    b.set_is_advice(card.is_advice());
    b.set_status(card.status.as_str().into());
    b.set_app(card.app.as_str().into());
    b.set_notice(match &card.notice {
        Some(notice) => crate::ui::CardNotice {
            visible: true,
            kind: toast_kind(notice.kind),
            title: notice.title.as_str().into(),
            detail: notice.detail.as_str().into(),
            fades: notice.fades(),
            has_page: notice.page.is_some(),
            id: card.notice_id,
        },
        None => crate::ui::CardNotice::default(),
    });
    let changes = card.review.as_ref().map_or(0, Review::total);
    let accepted = card.review.as_ref().map_or(0, Review::accepted);
    b.set_compared(card.review.is_some());
    b.set_changes(changes as i32);
    b.set_any_undone(accepted < changes);
    b.set_marked(card.review.as_ref().is_some_and(|r| r.marked));
    let [count, short] = card.change_count();
    b.set_change_count(count.into());
    b.set_short_count(short.into());
    b.set_main_label(card.main_label().into());
    b.set_settling(card.settling);
    b.set_max_height(card.place.max_height());
}

/// Show what the user chose of a correction. Call it after every change of
/// that, and before `show_card`.
fn show_review(overlay: &OverlayWindow, card: &mut Card) {
    let Some(review) = &mut card.review else {
        return;
    };
    // The clean text, and what Copy takes.
    let app = overlay.global::<AppBridge>();
    app.set_last_result(review.text().into());
    if !review.marked {
        return;
    }
    let measure = |text: &str, bold: bool| {
        overlay.set_measured_text(text.into());
        overlay.set_measured_bold(bold);
        overlay.get_measured_width()
    };
    let marks = review.layout(overlay.get_text_width(), measure);
    let b = overlay.global::<CardBridge>();
    let lines = marks.last().map_or(0, |mark| mark.line + 1);
    b.set_marks_height(lines as f32 * LINE);
    let marks = marks.into_iter().map(|mark| crate::ui::Mark {
        x: mark.x,
        y: mark.line as f32 * LINE,
        width: mark.width,
        text: mark.text.into(),
        style: match mark.style {
            Style::Same => crate::ui::MarkStyle::Same,
            Style::Removed => crate::ui::MarkStyle::Removed,
            Style::Added => crate::ui::MarkStyle::Added,
            Style::Undone => crate::ui::MarkStyle::Undone,
        },
        change: mark.change.map_or(-1, |change| change as i32),
        is_first: mark.first.is_some(),
        end: mark
            .first
            .as_ref()
            .map_or(0.0, |f| (f.last_line + 1) as f32 * LINE),
        label: mark.first.map(|f| f.label).unwrap_or_default().into(),
    });
    // Undoing one change moves only what follows it.
    let model = b.get_marks();
    let shown = model.as_any().downcast_ref::<VecModel<crate::ui::Mark>>();
    let shown = shown.expect("the list is made in `seed_bridge`");
    let mut count = 0;
    for mark in marks {
        match shown.row_data(count) {
            Some(old) if old == mark => {}
            Some(_) => shown.set_row_data(count, mark),
            None => shown.push(mark),
        }
        count += 1;
    }
    while shown.row_count() > count {
        shown.remove(shown.row_count() - 1);
    }
}

pub(super) fn toast_kind(kind: crate::state::ToastKind) -> crate::ui::ToastKind {
    use crate::state::ToastKind::*;
    match kind {
        Info => crate::ui::ToastKind::Info,
        Success => crate::ui::ToastKind::Success,
        Warning => crate::ui::ToastKind::Warning,
        Error => crate::ui::ToastKind::Error,
    }
}

/// Decide where the card for a new text goes: next to `anchor`, or in the
/// middle of the screen the user is working on.
fn choose_place(overlay: &OverlayWindow, card: &mut Card, anchor: Option<ScreenRect>) {
    let work = match anchor {
        Some(rect) => screen::work_area_for_rect(rect),
        None => screen::work_area_for_foreground(),
    };
    let scale = screen::units_per_logical_pixel(overlay.window().scale_factor());
    card.place = Placement::new(anchor, work, scale);
}

/// Move the window to where it belongs at its current height. Works before
/// `show()` too, so that the window appears in the right spot at once.
fn place_card(overlay: &OverlayWindow, card: &Card) {
    let (width, height) = (overlay.get_card_width(), overlay.get_card_height());
    let window_height = overlay.get_window_height();
    let place = &card.place;
    let to = if place.is_moved() {
        let at = overlay.window().position();
        let (right, bottom) = (at.x + 1, at.y + 1);
        screen::work_area_for_rect(ScreenRect {
            left: at.x,
            top: at.y,
            right,
            bottom,
        })
        .and_then(|work| place.pushed_into(work, (at.x, at.y), width, window_height))
    } else {
        // Without a known work area any position would be a guess, so the
        // window system chooses.
        place.position(width, height, window_height)
    };
    if let Some((x, y)) = to {
        crate::ui::overlay_window::set_position(overlay, x, y);
    }
}

/// Show the window and give it the keyboard. Returns whether that worked.
fn open_card(overlay: &OverlayWindow, card: &Card) -> bool {
    place_card(overlay, card);
    if let Err(err) = overlay.show() {
        // Swallowing this silently made the "why did the hotkey do nothing?"
        // class of bugs invisible.
        tracing::warn!("overlay.show() failed: {err}");
        return false;
    }
    crate::ui::overlay_window::reapply_visual_treatment(overlay);
    crate::ui::overlay_window::focus_text_input(overlay);
    // Closing the menu, for one, may have changed the height.
    place_card(overlay, card);
    true
}

// ── Event pump ────────────────────────────────────────────────────────────────

/// Spawn a tokio task that drains `rx` and mirrors each `UiEvent` into
/// every window's `AppBridge` via `slint::invoke_from_event_loop`. Streamed
/// text is merged to one update per frame; see `event_pump`.
pub fn spawn_event_pump(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    card: SharedCard,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    rt: &tokio::runtime::Handle,
) {
    let weak_workspace = workspace.as_weak();
    let weak_overlay = overlay.as_weak();
    rt.spawn(async move {
        event_pump::run(rx, |work| {
            let weak_workspace = weak_workspace.clone();
            let weak_overlay = weak_overlay.clone();
            let card = Arc::clone(&card);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(workspace) = weak_workspace.upgrade() else {
                    return;
                };
                let Some(overlay) = weak_overlay.upgrade() else {
                    return;
                };
                match work {
                    Work::Event(event) => {
                        apply_event_on_ui_thread(&workspace, &overlay, &card, event)
                    }
                    Work::Text(update) => {
                        if let Some(text) = update.take() {
                            show_stream_text(&workspace, &overlay, text);
                        }
                    }
                }
            });
        })
        .await;
        tracing::debug!("UiEvent pump shutting down — channel closed");
    });
}

/// Show the streamed text in the window its run belongs to.
///
/// That includes a hidden one, so that it is current whenever it is opened. It
/// costs only a shared pointer and a comparison: Slint lays out and paints
/// text when the window is drawn. The only hook for "about to be drawn" is a
/// rendering notifier, which turns off Skia's partial rendering.
pub(super) fn show_stream_text(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    text: slint::SharedString,
) {
    if workspace::show_text(workspace, &text) {
        overlay.global::<AppBridge>().set_stream_buffer(text);
    }
}

pub(super) fn apply_event_on_ui_thread(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    card: &Mutex<Card>,
    event: UiEvent,
) {
    let mut card = card.lock().unwrap();
    let actions = card.actions.clone();
    // Nobody sees a message in a hidden card. It would be gone when the card
    // opens, and until then its timer would run for nothing.
    let is_message = matches!(
        event,
        UiEvent::Error { .. } | UiEvent::Toast { .. } | UiEvent::PermissionMissing { .. }
    );
    if !is_message || overlay.window().is_visible() {
        card.apply(&event);
    }
    if card.actions != actions {
        show_actions(workspace, overlay, &card);
    }
    workspace::apply(workspace, &card, &event);
    let app = overlay.global::<AppBridge>();
    match event {
        UiEvent::ShowOverlay {
            text,
            context,
            anchor_rect,
            ..
        } => {
            // Length-only — see rationale in hotkey_flow.rs (logs may be
            // shared for support; captured text can be sensitive).
            tracing::debug!(
                text_len = text.len(),
                ?anchor_rect,
                "apply_event: ShowOverlay — positioning, showing, and mirroring state"
            );
            choose_place(overlay, &mut card, anchor_rect);
            // Everything is set before show(), so that the first picture of
            // the window already has its text and size.
            app.set_selected_text(text.clone().into());
            app.set_stream_buffer("".into());
            app.set_last_result("".into());
            // So that Write can tell a captured text from a typed one.
            let captured = workspace.global::<AppBridge>();
            captured.set_selected_text(text.into());
            show_card(overlay, &card);
            if open_card(overlay, &card) {
                tracing::debug!(app = %context.app, "ShowOverlay applied");
            }
        }
        UiEvent::DismissOverlay => {
            // Only the card — the workspace is a long-lived window
            // with its own close logic; users expect Replace/Esc on the
            // overlay to leave the workspace alone.
            let _ = overlay.hide();
            app.set_stream_buffer("".into());
        }
        UiEvent::DismissWorkspace => {
            workspace.invoke_rest();
            let _ = workspace.hide();
        }
        UiEvent::StreamStart { in_workspace, .. } => {
            app.set_stream_buffer("".into());
            if in_workspace {
                // Quill does one thing at a time, and the result is not for
                // the app the card was opened over.
                let _ = overlay.hide();
            }
        }
        UiEvent::StreamDone { full_text, .. } => {
            if card.phase == Phase::Finished {
                // The text field was locked since the run began.
                card.compare(&app.get_selected_text(), &full_text);
                app.set_last_result(full_text.into());
                show_review(overlay, &mut card);
            }
        }
        UiEvent::StreamCancelled => app.set_stream_buffer("".into()),
        UiEvent::ConfigSaved {
            form: Form::Settings,
            error: None,
        } => show_theme(workspace, overlay, workspace::saved_theme(workspace)),
        UiEvent::ReplaceFailed { result, .. } => {
            // Undo what DismissOverlay cleared: the result is still there.
            app.set_last_result(result.into());
            show_card(overlay, &card);
            open_card(overlay, &card);
            // Replace has just put the user's app in front, and a window that
            // is merely shown may stay behind it.
            let window = overlay.window();
            if let Err(e) = native_window::bring_to_front(window, native_window::Raise::Show) {
                tracing::debug!("overlay bring_to_front: {e:#}");
            }
        }
        // The card has shown it already, or it is for the workspace only.
        UiEvent::StreamChunk { .. }
        | UiEvent::StreamError { .. }
        | UiEvent::ChainProgress { .. }
        | UiEvent::ComparisonResult { .. }
        | UiEvent::LanguageChanged { .. }
        | UiEvent::TutorExplanation { .. }
        | UiEvent::TutorLesson { .. }
        | UiEvent::ConfigSaved { .. }
        | UiEvent::SettingsChanged { .. }
        | UiEvent::PermissionMissing { .. }
        | UiEvent::Ready
        | UiEvent::HistoryPage { .. }
        | UiEvent::HistoryPageFailed { .. }
        | UiEvent::HistoryFailed { .. }
        | UiEvent::HistoryEntryOpened { .. }
        | UiEvent::HistoryEntryUpdated { .. }
        | UiEvent::Error { .. }
        | UiEvent::Toast { .. } => {}
    }
    show_card(overlay, &card);
}

// ── Command forwarder ─────────────────────────────────────────────────────────

/// Register the callbacks of both windows, so that user clicks dispatch
/// `UiCommand`s to the engine. `state` is used to sync overlay TextInput edits into
/// `AppState.selected_text` before dispatching text-dependent commands.
/// `shortcuts` takes the shortcut in `config` now, and every one that is saved.
pub fn install_command_forwarder(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    card: SharedCard,
    state: Arc<Mutex<AppState>>,
    tx: mpsc::UnboundedSender<UiCommand>,
    config: &crate::core::config::Config,
    shortcuts: SharedShortcuts,
) {
    workspace::install(workspace, Arc::clone(&card), tx.clone(), config, shortcuts);
    install_on_overlay(overlay, card, state, tx);
}

fn install_on_overlay(
    window: &OverlayWindow,
    card: SharedCard,
    state: Arc<Mutex<AppState>>,
    tx: mpsc::UnboundedSender<UiCommand>,
) {
    let bridge = window.global::<CardBridge>();

    /// Register a callback that gets the window and the card, and whose
    /// changes to the card are shown. The card is taken only while an event
    /// is applied, which ends with the same steps.
    macro_rules! on {
        ($register:ident, |$window:ident, $card:ident $(, $arg:ident)*| $body:block) => {{
            let weak = window.as_weak();
            let shared = Arc::clone(&card);
            bridge.$register(move |$($arg),*| {
                let Some($window) = weak.upgrade() else {
                    return;
                };
                #[allow(unused_mut)] // not every callback changes the card
                let Ok(mut $card) = shared.try_lock() else {
                    return;
                };
                $body
                show_card(&$window, &$card);
            });
        }};
    }

    let tx_run = tx.clone();
    on!(on_run, |w, card, id| {
        // The text field only changes the window's copy of the text. The
        // engine works on the one in `AppState`.
        let text = w.global::<AppBridge>().get_selected_text().to_string();
        state.lock().unwrap().selected_text = text;
        if let Some(command) = card.run(&id) {
            let _ = tx_run.send(command);
        }
    });
    on!(on_select, |w, card, id| {
        card.select(&id);
    });
    let tx_replace = tx.clone();
    on!(on_replace, |w, card| {
        if let Some(command) = card.start_replace() {
            let _ = tx_replace.send(command);
        }
    });
    on!(on_toggle_change, |w, card, change| {
        if let (Some(review), Ok(change)) = (&mut card.review, usize::try_from(change)) {
            review.toggle(change);
            show_review(&w, &mut card);
        }
    });
    on!(on_show_marks, |w, card, marked| {
        if let Some(review) = card.review.as_mut().filter(|r| r.total() > 0) {
            review.marked = marked;
            show_review(&w, &mut card);
        }
    });
    on!(on_copied, |w, card| {
        // The clipboard monitor must not offer Quill's own text.
        crate::core::clipboard::mute_default();
        card.status = "Copied".into();
    });
    on!(on_dismiss_notice, |w, card| {
        card.notice = None;
    });
    let tx_page = tx.clone();
    on!(on_open_page, |w, card| {
        if let Some(page) = card.notice.as_ref().and_then(|notice| notice.page) {
            // The card stays above every other window, so it goes away, unless
            // there is something in it.
            let is_empty = w.global::<AppBridge>().get_selected_text().is_empty();
            if card.phase == Phase::Ready && is_empty {
                let _ = tx_page.send(UiCommand::Dismiss);
            }
            let _ = tx_page.send(UiCommand::OpenSettingsPage { page });
        }
    });
    on!(on_settled, |w, card| {
        card.settling = false;
    });
    on!(on_status_shown, |w, card| {
        card.status.clear();
    });
    on!(on_resized, |w, card| {
        place_card(&w, &card);
    });
    let weak = window.as_weak();
    let shared = Arc::clone(&card);
    bridge.on_drag(move || {
        let Some(w) = weak.upgrade() else {
            return;
        };
        // The window is frameless, so there is no title bar to drag. This may
        // handle events, so the card must not be locked.
        match native_window::begin_drag(w.window()) {
            Ok(()) => shared.lock().unwrap().place.moved_by_user(),
            Err(e) => tracing::debug!("overlay drag unavailable: {e:#}"),
        }
    });

    let tx_cancel = tx.clone();
    bridge.on_cancel(move || {
        let _ = tx_cancel.send(UiCommand::CancelStream);
    });
    bridge.on_close(move || {
        let _ = tx.send(UiCommand::Dismiss);
    });
}
