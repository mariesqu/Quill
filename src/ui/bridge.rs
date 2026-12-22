//! Rust ↔ Slint bridge — event pump and command forwarder.
//!
//! ## Per-window globals
//! Slint globals (`AppBridge`, `CardBridge`) are allocated PER WINDOW, not
//! shared across the app: every window constructs its own independent
//! `SharedGlobals` instance — see `i-slint-compiler/generator/rust.rs:1645`.
//! So every state write must hit EVERY `AppBridge` instance (the event pump
//! does this via `apply_to_all`), and every callback must be registered on
//! the windows that can fire it (`install_on_*`).
//!
//! ## Windows
//! - **Overlay**: the floating card, summoned by the hotkey next to the
//!   selected text. What it shows is decided in `card`; `Overlay` copies that
//!   to the `CardBridge` after every change.
//! - **Workspace**: persistent tabbed window — Write, History, Tutor,
//!   Compare, Settings.

use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, Model};
use tokio::sync::mpsc;

use crate::platform::traits::ScreenRect;
use crate::platform::{screen, window as native_window};
use crate::state::{AppState, Source, UiCommand, UiEvent};
use crate::ui::card::{self, Card, Phase, Placement};
use crate::ui::event_pump::{self, Work};
use crate::ui::{AppBridge, CardBridge, OverlayWindow, WorkspaceWindow};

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
    use crate::core::modes::{chains_list, modes_list};

    // Build the model vectors FRESH for each window. Slint's VecModel::from
    // consumes its input, so we cannot share one Vec between two AppBridges.
    let modes_list_cache = modes_list(modes);
    let chains_list_cache = chains_list(chains);

    let seed_one = |bridge: &AppBridge<'_>| {
        let mode_models: Vec<crate::ui::ModeInfo> = modes_list_cache
            .iter()
            .map(|m| crate::ui::ModeInfo {
                id: m.id.clone().into(),
                label: m.label.clone().into(),
                icon: m.icon.clone().into(),
            })
            .collect();
        bridge.set_modes(slint::ModelRc::new(slint::VecModel::from(mode_models)));

        let chain_models: Vec<crate::ui::ChainInfo> = chains_list_cache
            .iter()
            .map(|c| crate::ui::ChainInfo {
                id: c.id.clone().into(),
                label: c.label.clone().into(),
                icon: c.icon.clone().into(),
                description: c.description.clone().into(),
            })
            .collect();
        bridge.set_chains(slint::ModelRc::new(slint::VecModel::from(chain_models)));

        bridge.set_settings_provider(config.provider.clone().into());
        bridge.set_settings_api_key(config.api_key.clone().unwrap_or_default().into());
        bridge.set_settings_model(config.model.clone().into());
        bridge.set_settings_hotkey(config.hotkey.clone().unwrap_or_default().into());

        bridge.set_persona_enabled(config.persona.enabled);
        bridge.set_persona_tone(config.persona.tone.clone().into());
        bridge.set_persona_style(config.persona.style.clone().into());
        bridge.set_persona_avoid(config.persona.avoid.clone().into());

        // Seed active-language from the saved config so the picker and
        // every bridge mirror in sync from boot.
        bridge.set_active_language(config.language.clone().into());
    };

    seed_one(&workspace.global::<AppBridge>());
    seed_one(&overlay.global::<AppBridge>());

    let hints = card::key_hints(cfg!(target_os = "macos"));
    let bridge = overlay.global::<CardBridge>();
    bridge.set_hints(crate::ui::KeyHints {
        enter: hints.enter.into(),
        run: hints.run.into(),
        escape: hints.escape.into(),
        copy: hints.copy.into(),
        retry: hints.retry.into(),
    });
    bridge.on_describe(|text, app| card::describe(&text, &app).into());
    let card = Card::new(
        modes,
        chains,
        &config.ui.overlay.pinned_translate,
        &config.language,
    );
    show_actions(overlay, &card);
    show_card(overlay, &card);
    Arc::new(Mutex::new(card))
}

// ── The card ──────────────────────────────────────────────────────────────────

/// Only used on the UI thread. The mutex lets the event pump carry it there.
pub type SharedCard = Arc<Mutex<Card>>;

fn show_actions(overlay: &OverlayWindow, card: &Card) {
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
    overlay.global::<CardBridge>().set_actions(model);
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
            id: card.notice_id,
        },
        None => crate::ui::CardNotice::default(),
    });
    b.set_settling(card.settling);
    b.set_max_height(card.place.max_height());
}

fn toast_kind(kind: crate::state::ToastKind) -> crate::ui::ToastKind {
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

/// Show the streamed text in both windows.
///
/// Hidden windows are included so they are current whenever they are opened. It
/// costs them only a shared pointer and a comparison: Slint lays out and paints
/// text when the window is drawn. The only hook for "about to be drawn" is a
/// rendering notifier, which turns off Skia's partial rendering.
fn show_stream_text(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    text: slint::SharedString,
) {
    workspace
        .global::<AppBridge>()
        .set_stream_buffer(text.clone());
    overlay.global::<AppBridge>().set_stream_buffer(text);
}

pub(super) fn apply_event_on_ui_thread(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    card: &Mutex<Card>,
    event: UiEvent,
) {
    let mut card = card.lock().unwrap();
    let actions = card.actions.clone();
    card.apply(&event);
    if card.actions != actions {
        show_actions(overlay, &card);
    }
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
            apply_to_all(workspace, overlay, |b| {
                b.set_selected_text(text.clone().into());
                b.set_stream_buffer("".into());
                b.set_last_result("".into());
                b.set_is_streaming(false);
                b.set_is_done(false);
            });
            workspace
                .global::<AppBridge>()
                .set_toast(crate::ui::Toast::default());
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
            // Clear any in-flight streaming state so the workspace doesn't
            // linger with a half-filled buffer after the overlay disappears.
            apply_to_all(workspace, overlay, |b| {
                b.set_is_streaming(false);
                b.set_is_done(false);
                b.set_stream_buffer("".into());
            });
        }
        UiEvent::DismissWorkspace => {
            let _ = workspace.hide();
        }
        UiEvent::StreamStart { .. } => {
            // Do NOT write active-language back here — the picker's value
            // IS the authoritative choice that fed this stream. Writing the
            // resolved language back (especially after "auto" → concrete
            // code resolution) clobbers the user's "Auto" selection and
            // makes the picker jump unexpectedly.
            apply_to_all(workspace, overlay, |b| {
                b.set_is_streaming(true);
                b.set_is_done(false);
                b.set_stream_buffer("".into());
            });
        }
        // The pump turns chunks into `Work::Text`.
        UiEvent::StreamChunk { .. } => {}
        UiEvent::StreamDone {
            full_text,
            entry_id,
        } => {
            // Clamp to i32 (Slint int) — history ids are i64 in Rust but
            // never exceed i32::MAX in practice. Zero means "no entry"
            // (history disabled or save failed); the Tutor EXPLAIN handler
            // falls back to AppState.last_entry_id in that case.
            let eid_i32 = entry_id.unwrap_or(0).min(i32::MAX as i64) as i32;
            apply_to_all(workspace, overlay, |b| {
                b.set_stream_buffer(full_text.clone().into());
                b.set_last_result(full_text.clone().into());
                b.set_is_streaming(false);
                b.set_is_done(true);
                b.set_last_entry_id(eid_i32);
            });
        }
        UiEvent::StreamError { message } => {
            apply_to_all(workspace, overlay, |b| {
                b.set_is_streaming(false);
                b.set_is_done(false);
                b.set_toast(crate::ui::Toast {
                    kind: crate::ui::ToastKind::Error,
                    message: message.clone().into(),
                    visible: true,
                });
            });
        }
        // Only the card shows it.
        UiEvent::ChainProgress { .. } => {}
        UiEvent::ComparisonResult {
            mode_a,
            result_a,
            mode_b,
            result_b,
        } => {
            apply_to_all(workspace, overlay, |b| {
                b.set_compare_mode_a(mode_a.clone().into());
                b.set_compare_result_a(result_a.clone().into());
                b.set_compare_mode_b(mode_b.clone().into());
                b.set_compare_result_b(result_b.clone().into());
            });
        }
        UiEvent::TutorExplanation { entry_id: _, text } => {
            apply_to_all(workspace, overlay, |b| {
                b.set_last_tutor_explanation(text.clone().into());
            });
        }
        UiEvent::TutorLesson { period: _, text } => {
            apply_to_all(workspace, overlay, |b| {
                b.set_last_tutor_lesson(text.clone().into());
            });
        }
        UiEvent::Error { message } => {
            apply_to_all(workspace, overlay, |b| {
                b.set_toast(crate::ui::Toast {
                    kind: crate::ui::ToastKind::Error,
                    message: message.clone().into(),
                    visible: true,
                });
            });
        }
        UiEvent::HistoryPage { rows, append, .. } => {
            let b = workspace.global::<AppBridge>();
            let mut models: Vec<_> = b.get_history().iter().filter(|_| append).collect();
            models.extend(rows.into_iter().map(|r| crate::ui::HistoryEntry {
                id: r.id as i32,
                timestamp: r.when.into(),
                mode: r.mode.into(),
                output: r.preview.into(),
                favorited: r.favorited,
            }));
            b.set_history(slint::ModelRc::new(slint::VecModel::from(models)));
        }
        UiEvent::HistoryFailed { message } => {
            let kind = crate::ui::ToastKind::Error;
            workspace.global::<AppBridge>().set_toast(crate::ui::Toast {
                kind,
                message: message.into(),
                visible: true,
            });
        }
        // The tab does not ask for it yet.
        UiEvent::HistoryEntryOpened { .. } => {}
        UiEvent::HistoryEntryUpdated { id, favorited } => {
            let b = workspace.global::<AppBridge>();
            let model = b.get_history();
            if let Some(vec_model) = model
                .as_any()
                .downcast_ref::<slint::VecModel<crate::ui::HistoryEntry>>()
            {
                for i in 0..vec_model.row_count() {
                    if let Some(entry) = vec_model.row_data(i) {
                        if entry.id == id as i32 {
                            let mut updated = entry.clone();
                            updated.favorited = favorited;
                            vec_model.set_row_data(i, updated);
                            break;
                        }
                    }
                }
            }
        }
        UiEvent::LanguageChanged { code } => {
            // Broadcast so every window's language picker stays in sync.
            apply_to_all(workspace, overlay, |b| {
                b.set_active_language(code.clone().into());
            });
        }
        UiEvent::Toast { kind, message } => {
            apply_to_all(workspace, overlay, |b| {
                b.set_toast(crate::ui::Toast {
                    kind: toast_kind(kind),
                    message: message.clone().into(),
                    visible: true,
                });
            });
        }
        UiEvent::ReplaceFailed { result, message } => {
            // Undo what DismissOverlay cleared: the result is still there.
            apply_to_all(workspace, overlay, |b| {
                b.set_stream_buffer(result.clone().into());
                b.set_last_result(result.clone().into());
                b.set_is_done(true);
                b.set_toast(crate::ui::Toast {
                    kind: crate::ui::ToastKind::Error,
                    message: format!("Your text was not replaced: {message}").into(),
                    visible: true,
                });
            });
            show_card(overlay, &card);
            open_card(overlay, &card);
            // Replace has just put the user's app in front, and a window that
            // is merely shown may stay behind it.
            let window = overlay.window();
            if let Err(e) = native_window::bring_to_front(window, native_window::Raise::Show) {
                tracing::debug!("overlay bring_to_front: {e:#}");
            }
        }
        UiEvent::StreamCancelled => {
            apply_to_all(workspace, overlay, |b| {
                b.set_is_streaming(false);
                b.set_is_done(false);
                b.set_stream_buffer("".into());
                b.set_toast(crate::ui::Toast {
                    kind: crate::ui::ToastKind::Info,
                    message: "Cancelled".into(),
                    visible: true,
                });
            });
        }
    }
    show_card(overlay, &card);
}

/// Apply the same mutation to every window's `AppBridge` instance.
/// The closure is invoked once per window — so every `set_*` call inside
/// hits both the workspace and the overlay.
fn apply_to_all(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    mut f: impl FnMut(&AppBridge<'_>),
) {
    f(&workspace.global::<AppBridge>());
    f(&overlay.global::<AppBridge>());
}

// ── Command forwarder ─────────────────────────────────────────────────────────

/// Register Slint callbacks on the overlay and workspace `AppBridge`
/// instances so that user clicks dispatch `UiCommand`s to the engine.
/// `state` is used to sync overlay TextInput edits into
/// `AppState.selected_text` before dispatching text-dependent commands.
pub fn install_command_forwarder(
    workspace: &WorkspaceWindow,
    overlay: &OverlayWindow,
    card: SharedCard,
    state: Arc<Mutex<AppState>>,
    tx: mpsc::UnboundedSender<UiCommand>,
    config: &crate::core::config::Config,
) {
    // Snapshot the hotkey values at startup so the Save Settings handler
    // can detect whether the user actually changed them. Previously the
    // restart toast fired on EVERY save (including no-op saves from
    // unrelated fields), training users to ignore it.
    let original_hotkey = config.hotkey.clone().unwrap_or_default();
    install_on_workspace(workspace, tx.clone(), original_hotkey);
    install_on_overlay(overlay, card, state, tx);
}

fn install_on_workspace(
    window: &WorkspaceWindow,
    tx: mpsc::UnboundedSender<UiCommand>,
    original_hotkey: String,
) {
    // Workspace doesn't have an editable free-text input in the Write tab
    // (only read-only preview of the captured selection) — the overlay is
    // the single place the user can type a free-text prompt. So no
    // AppState text sync is needed before dispatching commands from here.
    let bridge = window.global::<AppBridge>();

    let tx_em = tx.clone();
    bridge.on_execute_mode(move |mode, lang| {
        let _ = tx_em.send(UiCommand::ExecuteMode {
            mode: mode.to_string(),
            language: lang.to_string(),
            source: Source::Card,
        });
    });

    let tx_ec = tx.clone();
    bridge.on_execute_chain(move |chain_id, lang| {
        let _ = tx_ec.send(UiCommand::ExecuteChain {
            chain_id: chain_id.to_string(),
            language: lang.to_string(),
            source: Source::Card,
        });
    });

    let tx_sl = tx.clone();
    bridge.on_set_language(move |code| {
        // Route through the engine so the change is persisted to
        // user.yaml AND broadcast to both windows via
        // UiEvent::LanguageChanged.
        let _ = tx_sl.send(UiCommand::SetLanguage {
            code: code.to_string(),
        });
    });

    let tx_cr = tx.clone();
    bridge.on_confirm_replace(move || {
        let _ = tx_cr.send(UiCommand::ConfirmReplace);
    });

    let tx_dm = tx.clone();
    bridge.on_dismiss(move || {
        // Workspace dismiss targets ONLY the workspace — `UiCommand::Dismiss`
        // would hide the overlay (and cancel any running stream), which is
        // not what the user asked for when they hit Esc / X on the workspace.
        // The engine handler for `DismissWorkspace` emits
        // `UiEvent::DismissWorkspace`, which the event pump translates into
        // `workspace.hide()` only.
        let _ = tx_dm.send(UiCommand::DismissWorkspace);
    });

    let tx_lh = tx.clone();
    let request = std::cell::Cell::new(0);
    bridge.on_load_history(move || {
        request.set(request.get() + 1);
        let _ = tx_lh.send(UiCommand::SearchHistory {
            request: request.get(),
            query: String::new(),
            limit: crate::engine::HISTORY_PAGE,
        });
    });

    let tx_tf = tx.clone();
    bridge.on_toggle_favorite(move |id| {
        let _ = tx_tf.send(UiCommand::ToggleFavorite {
            entry_id: id as i64,
        });
    });

    let tx_eh = tx.clone();
    bridge.on_export_history(move |format| {
        let format = format.to_string();
        let (default_ext, filter_name, filter_exts): (&str, &str, &[&str]) = match format.as_str() {
            "json" => ("json", "JSON", &["json"]),
            "csv" => ("csv", "CSV", &["csv"]),
            "md" => ("md", "Markdown", &["md"]),
            _ => ("txt", "All", &["*"]),
        };
        let default_name = format!("quill-history.{default_ext}");
        let picked = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter(filter_name, filter_exts)
            .save_file();
        if let Some(path) = picked {
            let _ = tx_eh.send(UiCommand::ExportHistory {
                entry_id: None,
                format,
                path,
            });
        }
    });

    let window_weak = window.as_weak();
    bridge.on_switch_tab(move |tab| {
        if let Some(w) = window_weak.upgrade() {
            let bridge = w.global::<AppBridge>();
            bridge.set_current_tab(tab.clone());
            if tab == "history" {
                bridge.invoke_load_history();
            }
        }
    });

    let tx_rc = tx.clone();
    let window_weak_rc = window.as_weak();
    bridge.on_run_compare(move |a, b| {
        // Read the user's currently-selected language from the workspace's
        // AppBridge (the Language picker mirrors into AppBridge.active-
        // language). Hardcoding "auto" was a bug — it ignored the picker
        // and forced the model to detect input language every time, even
        // when the user had explicitly selected a target.
        let language = window_weak_rc
            .upgrade()
            .map(|w| w.global::<AppBridge>().get_active_language().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "auto".to_string());
        let _ = tx_rc.send(UiCommand::CompareModes {
            mode_a: a.to_string(),
            mode_b: b.to_string(),
            language,
            source: Source::Card,
        });
    });

    let tx_rte = tx.clone();
    bridge.on_request_tutor_explain(move |eid| {
        let _ = tx_rte.send(UiCommand::RequestTutorExplain {
            entry_id: eid as i64,
        });
    });

    let tx_gl = tx.clone();
    bridge.on_generate_lesson(move |period| {
        let _ = tx_gl.send(UiCommand::GenerateLesson {
            period: period.to_string(),
        });
    });

    let window_weak_ss = window.as_weak();
    let tx_ss = tx.clone();
    let tx_err = tx.clone();
    bridge.on_save_settings(move || {
        let Some(w) = window_weak_ss.upgrade() else {
            return;
        };
        let b = w.global::<AppBridge>();
        let hotkey = b.get_settings_hotkey().to_string();

        // Validate hotkey specs BEFORE persisting — an unparseable spec
        // would be saved, then on next boot `HotkeyService::register`
        // would fail and the hotkey would silently not work. Empty is
        // allowed — it means "disable this binding".
        if let Err(e) = validate_hotkey_opt(&hotkey) {
            let msg = format!("Invalid hotkey: {e}");
            tracing::warn!("{msg}");
            // Surface to the UI via the dedicated `EmitError` command
            // so the user sees an error toast (not just a log line).
            let _ = tx_err.send(UiCommand::EmitError { message: msg });
            return;
        }

        let updates = serde_json::json!({
            "provider":       b.get_settings_provider().as_str(),
            "api_key":        b.get_settings_api_key().as_str(),
            "model":          b.get_settings_model().as_str(),
            "hotkey":         hotkey.clone(),
        });
        let _ = tx_ss.send(UiCommand::SaveConfig { updates });

        // R2-32 / R3-6: hotkey changes don't take effect at runtime — the
        // HotkeyService was built at startup and there's no live re-
        // registration path. Nudge the user ONLY when the saved hotkey
        // actually differs from what the current process booted with.
        // Firing on every save (even no-op saves from unrelated fields)
        // trained users to ignore the toast.
        if hotkey != original_hotkey {
            let _ = tx_ss.send(UiCommand::EmitInfo {
                message: "Restart Quill for hotkey change to take effect".into(),
            });
        }
    });

    // ── Voice / Persona save handler ────────────────────────────────────
    // Mirrors the settings save flow: read AppBridge.persona-* properties,
    // pack them into a JSON merge patch, route through UiCommand::SaveConfig
    // so save_user_config can merge into user.yaml under the config write
    // lock. Engine::inner.config is cached at boot, so changes take effect
    // on next launch — same as provider/model/hotkey.
    let window_weak_vs = window.as_weak();
    let tx_vs = tx.clone();
    bridge.on_save_persona(move || {
        let Some(w) = window_weak_vs.upgrade() else {
            return;
        };
        let b = w.global::<AppBridge>();
        let updates = serde_json::json!({
            "persona": {
                "enabled": b.get_persona_enabled(),
                "tone":    b.get_persona_tone().as_str(),
                "style":   b.get_persona_style().as_str(),
                "avoid":   b.get_persona_avoid().as_str(),
            }
        });
        let _ = tx_vs.send(UiCommand::SaveConfig { updates });
        let _ = tx_vs.send(UiCommand::EmitInfo {
            message: "Voice saved — restart Quill to apply".into(),
        });
    });
}

/// Validate an optional hotkey spec. An empty string is "unset" (disables
/// the binding) — accepted. Anything else must round-trip through
/// `parse_hotkey_spec` so the user isn't left with a silently-broken
/// hotkey on next boot.
fn validate_hotkey_opt(spec: &str) -> Result<(), String> {
    if spec.trim().is_empty() {
        return Ok(());
    }
    crate::platform::hotkey::parse_hotkey_spec(spec)
        .map(|_| ())
        .map_err(|e| e.to_string())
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
        if card.start_replace() {
            let _ = tx_replace.send(UiCommand::ConfirmReplace);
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
