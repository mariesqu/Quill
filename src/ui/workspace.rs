//! What the workspace window shows, kept in its `WorkspaceBridge`: `seed` fills
//! it at start, `apply` follows the engine, and `install` turns what the user
//! does into commands.
//!
//! Write and Compare work on a text of the workspace's own. A run belongs to
//! the window it was started in, so neither the card nor these tabs ever show
//! the answer of the other.

use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::sync::mpsc::UnboundedSender;

use crate::core::config::Config;
use crate::core::modes::{modes_list, ModeConfig};
use crate::state::{Source, ToastKind, UiCommand, UiEvent};
use crate::ui::bridge::{toast_kind, SharedCard};
use crate::ui::card;
use crate::ui::{AppBridge, CardPhase, Choice, Compared, Toast, WorkspaceBridge, WorkspaceWindow};

/// The languages of the pickers.
const LANGUAGES: [&str; 7] = ["en", "fr", "es", "de", "ja", "pt", "zh"];

fn choice(id: &str, label: &str) -> Choice {
    Choice {
        id: id.into(),
        label: label.into(),
        starts_group: false,
    }
}

fn row_of(choices: &ModelRc<Choice>, id: &str) -> Option<i32> {
    choices
        .iter()
        .position(|c| c.id == id)
        .map(|row| row as i32)
}

fn id_at(choices: &ModelRc<Choice>, row: i32) -> SharedString {
    let choice = usize::try_from(row)
        .ok()
        .and_then(|row| choices.row_data(row));
    choice.map(|c| c.id).unwrap_or_default()
}

/// The languages to choose from, with `code` among them, and its row.
fn languages(first: Option<Choice>, code: &str) -> (ModelRc<Choice>, i32) {
    let mut list: Vec<Choice> = first.into_iter().collect();
    let named = |code: &str| choice(code, &card::language_name(code));
    list.extend(LANGUAGES.map(named));
    if !list.iter().any(|c| c.id == code) {
        list.push(named(code));
    }
    let list = ModelRc::new(VecModel::from(list));
    let row = row_of(&list, code).unwrap_or(0);
    (list, row)
}

pub(super) fn seed(
    window: &WorkspaceWindow,
    config: &Config,
    modes: &std::collections::HashMap<String, ModeConfig>,
) {
    let b = window.global::<WorkspaceBridge>();
    b.set_run_hint(card::key_hints(cfg!(target_os = "macos")).run.into());
    b.on_describe(|text| card::describe(&text, "").into());

    let modes: Vec<Choice> = modes_list(modes)
        .iter()
        .map(|m| choice(&m.id, &m.label))
        .collect();
    let modes = ModelRc::new(VecModel::from(modes));
    b.set_mode_a_row(row_of(&modes, "rewrite").unwrap_or(0));
    b.set_mode_b_row(row_of(&modes, "formal").unwrap_or(1));
    b.set_modes(modes);
    show_language(&b, &config.language);
}

fn show_language(b: &WorkspaceBridge<'_>, code: &str) {
    let code = if code.is_empty() { "auto" } else { code };
    let (list, row) = languages(Some(choice("auto", "Same language")), code);
    b.set_languages(list);
    b.set_language_row(row);
}

/// The actions of the card, for Write. Keeps the chosen one if it is still
/// there.
pub(super) fn show_actions(window: &WorkspaceWindow, actions: ModelRc<Choice>) {
    let b = window.global::<WorkspaceBridge>();
    let chosen = id_at(&b.get_actions(), b.get_action_row());
    let row = row_of(&actions, &chosen).or_else(|| {
        let translate = |c: &Choice| c.id.starts_with("translate:");
        let last = actions.iter().filter(translate).last()?;
        row_of(&actions, &last.id).filter(|_| chosen.starts_with("translate:"))
    });
    b.set_actions(actions);
    b.set_action_row(row.unwrap_or(0));
}

// ── Events ────────────────────────────────────────────────────────────────────

/// Show streamed text if it belongs to Write. Returns whether it does not
/// belong to the workspace at all.
pub(super) fn show_text(window: &WorkspaceWindow, text: &SharedString) -> bool {
    let b = window.global::<WorkspaceBridge>();
    if b.get_write_phase() == CardPhase::Streaming {
        b.set_write_result(text.clone());
        return false;
    }
    b.get_compare_phase() != CardPhase::Streaming
}

/// End the run of the workspace, if there is one. Text that has arrived stays.
fn end_run(b: &WorkspaceBridge<'_>, phase: CardPhase, status: &str, error: &str) {
    if b.get_write_phase() == CardPhase::Streaming {
        b.set_write_phase(phase);
        b.set_write_status(status.into());
        b.set_write_error(error.into());
    }
    if b.get_compare_phase() == CardPhase::Streaming {
        b.set_compare_phase(phase);
        b.set_compare_status(status.into());
        b.set_compare_error(error.into());
    }
}

pub(super) fn toast(window: &WorkspaceWindow, kind: ToastKind, message: &str) {
    // Nobody sees it in a hidden window, where its timer would run for nothing.
    // The card shows the same message.
    if window.window().is_visible() {
        let b = window.global::<WorkspaceBridge>();
        b.set_toast(Toast {
            id: b.get_toast().id.wrapping_add(1),
            visible: true,
            kind: toast_kind(kind),
            message: card::shorten(message).into(),
        });
    }
}

pub(super) fn apply(window: &WorkspaceWindow, event: &UiEvent) {
    let b = window.global::<WorkspaceBridge>();
    match event {
        UiEvent::StreamStart {
            mode,
            in_workspace: true,
            ..
        } if mode == "compare" => {
            end_run(&b, CardPhase::Ready, "", "");
            b.set_compare_phase(CardPhase::Streaming);
            b.set_compare_status("Comparing…".into());
            b.set_compare_error("".into());
            b.set_compared_a(Compared::default());
            b.set_compared_b(Compared::default());
        }
        UiEvent::StreamStart {
            mode,
            in_workspace: true,
            ..
        } => {
            // Also for the next step of a chain, which starts a new text.
            end_run(&b, CardPhase::Ready, "", "");
            b.set_write_phase(CardPhase::Streaming);
            b.set_write_status(format!("{}…", card::activity(mode)).into());
            b.set_write_error("".into());
            b.set_write_result("".into());
        }
        UiEvent::ShowOverlay { text, .. } => {
            end_run(&b, CardPhase::Ready, "Stopped", "");
            // What the user typed is theirs; a captured text makes way for the
            // next one.
            let app = window.global::<AppBridge>();
            let untouched = b.get_text() == app.get_selected_text();
            if !text.is_empty() && (untouched || b.get_text().trim().is_empty()) {
                b.set_text(text.into());
                b.set_write_result("".into());
                b.set_write_status("".into());
                b.set_write_error("".into());
            }
        }
        UiEvent::StreamStart { .. } | UiEvent::DismissOverlay | UiEvent::StreamCancelled => {
            end_run(&b, CardPhase::Ready, "Stopped", "");
        }
        UiEvent::ChainProgress { step, total, mode }
            if b.get_write_phase() == CardPhase::Streaming =>
        {
            let status = format!("{} ({step} of {total})…", card::activity(mode));
            b.set_write_status(status.into());
        }
        UiEvent::StreamDone { full_text, .. }
            if b.get_write_phase() == CardPhase::Streaming && full_text.trim().is_empty() =>
        {
            end_run(
                &b,
                CardPhase::Error,
                "",
                "The model returned an empty answer.",
            );
        }
        UiEvent::StreamDone { full_text, .. } => {
            if b.get_write_phase() == CardPhase::Streaming {
                b.set_write_result(full_text.into());
            }
            end_run(&b, CardPhase::Finished, "", "");
        }
        UiEvent::StreamError { message } => {
            end_run(&b, CardPhase::Error, "", &card::shorten(message));
        }
        UiEvent::ComparisonResult {
            mode_a,
            result_a,
            mode_b,
            result_b,
        } => {
            let modes = b.get_modes();
            let side = |mode: &str, text: &str| Compared {
                name: modes
                    .iter()
                    .find(|m| m.id == mode)
                    .map_or_else(|| mode.into(), |m| m.label),
                text: text.trim().into(),
            };
            b.set_compared_a(side(mode_a, result_a));
            b.set_compared_b(side(mode_b, result_b));
        }
        UiEvent::LanguageChanged { code } => show_language(&b, code),
        UiEvent::Error { message } => toast(window, ToastKind::Error, message),
        UiEvent::Toast { kind, message } => toast(window, *kind, message),
        _ => {}
    }
}

// ── Commands ──────────────────────────────────────────────────────────────────

pub(super) fn install(window: &WorkspaceWindow, card: SharedCard, tx: UnboundedSender<UiCommand>) {
    let bridge = window.global::<WorkspaceBridge>();

    /// Register a callback that gets the bridge and may return a command.
    macro_rules! on {
        ($register:ident, |$b:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = window.as_weak();
            let tx = tx.clone();
            bridge.$register(move |$($arg),*| {
                let Some(window) = weak.upgrade() else {
                    return;
                };
                let $b = window.global::<WorkspaceBridge>();
                let command: Option<UiCommand> = $body;
                if let Some(command) = command {
                    let _ = tx.send(command);
                }
            });
        }};
    }

    on!(on_choose_action, |b, row| {
        b.set_action_row(row);
        None
    });
    on!(on_choose_language, |b, row| {
        let code = id_at(&b.get_languages(), row).into();
        Some(UiCommand::SetLanguage { code })
    });
    let card = Rc::new(card);
    on!(on_write, |b| {
        let action = id_at(&b.get_actions(), b.get_action_row());
        let text = b.get_text().into();
        card.lock().unwrap().command_for(&action, text)
    });
    on!(on_compare, |b| {
        let mode = |row| id_at(&b.get_modes(), row).into();
        Some(UiCommand::CompareModes {
            mode_a: mode(b.get_mode_a_row()),
            mode_b: mode(b.get_mode_b_row()),
            language: id_at(&b.get_languages(), b.get_language_row()).into(),
            source: Source::Workspace {
                text: b.get_text().into(),
            },
        })
    });
    on!(on_stop, |_b| Some(UiCommand::CancelStream));
    on!(on_close, |_b| Some(UiCommand::DismissWorkspace));
    on!(on_copied, |_b| {
        // The clipboard monitor must not offer Quill's own text.
        crate::core::clipboard::mute_default();
        None
    });
    on!(on_dismiss_toast, |b| {
        b.set_toast(Toast::default());
        None
    });

    let weak = window.as_weak();
    bridge.on_open_tab(move |tab| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let app = window.global::<AppBridge>();
        if tab == "history" {
            app.invoke_load_history();
        }
        app.set_current_tab(tab);
    });
}
