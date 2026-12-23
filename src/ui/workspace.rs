//! What the workspace window shows, kept in its `WorkspaceBridge`: `seed` fills
//! it at start, `apply` follows the engine, and `install` turns what the user
//! does into commands.
//!
//! Write and Compare work on a text of the workspace's own. A run belongs to
//! the window it was started in, so neither the card nor these tabs ever show
//! the answer of the other.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::json;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::sync::mpsc::UnboundedSender;

use crate::core::config::{Config, PersonaConfig, ThemeChoice};
use crate::core::modes::{modes_list, ModeConfig};
use crate::engine::HISTORY_PAGE;
use crate::state::{Form, Source, ToastKind, UiCommand, UiEvent};
use crate::ui::bridge::{toast_kind, SharedCard, SharedShortcuts};
use crate::ui::card::{self, Card};
use crate::ui::settings::{self, Settings, Values};
use crate::ui::{
    AppBridge, CardPhase, Choice, Compared, HistoryEntry, HistoryRow, Problems, SaveResult, Toast,
    WorkspaceBridge, WorkspaceWindow,
};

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
    b.set_tutor_on(config.tutor.enabled && config.history.enabled);
    if !config.history.enabled {
        b.set_tutor_note("It needs the history, which is turned off in user.yaml.".into());
    }
    show_voice(&b, &config.persona);
    b.set_history(ModelRc::new(VecModel::default()));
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

pub(super) fn apply(window: &WorkspaceWindow, card: &Card, event: &UiEvent) {
    let b = window.global::<WorkspaceBridge>();
    // The engine ends a tutor request with one of these, or because of them.
    if let UiEvent::StreamStart { .. }
    | UiEvent::DismissOverlay
    | UiEvent::Error { .. }
    | UiEvent::Toast {
        kind: ToastKind::Warning,
        ..
    } = event
    {
        if b.get_explaining() && b.get_explanation().is_empty() {
            b.set_explained("".into()); // nothing will be shown below it
        }
        b.set_explaining(false);
        b.set_teaching(false);
    }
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
        UiEvent::ConfigSaved { form, error } => {
            let error = card::shorten(error.as_deref().unwrap_or_default()).into();
            match form {
                Form::Settings => b.invoke_settings_answered(error),
                Form::Voice => b.invoke_voice_answered(error),
                Form::Tutor if error.is_empty() => b.set_tutor_on(true),
                Form::Tutor => {
                    let message = format!("The tutor could not be turned on: {error}");
                    toast(window, ToastKind::Error, &message);
                }
            }
        }
        UiEvent::TutorExplanation { entry_id, text } => {
            let is_awaited = i64::from(b.get_explained_entry()) == *entry_id;
            if b.get_explaining() && !is_awaited {
                return; // the user has asked for another one since
            }
            if !is_awaited || b.get_explained().is_empty() {
                b.set_explained(describe_entry(&b, *entry_id));
                b.set_explained_entry(*entry_id as i32);
            }
            b.set_explaining(false);
            b.set_explanation(text.trim().into());
        }
        UiEvent::TutorLesson { text, .. } => {
            b.set_teaching(false);
            b.set_lesson(text.trim().into());
        }
        UiEvent::ShowOverlay { text, .. } => {
            b.set_ready("".into()); // the user has found the shortcut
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
        UiEvent::StreamDone {
            full_text,
            entry_id,
        } => {
            // The tab reads the history when it is opened. If it is open, the
            // new entry goes on top of what it shows.
            // Without an entry, it could not be saved and there is nothing to
            // explain, least of all an older one.
            let last = entry_id.map_or(0, |id| id as i32);
            if b.get_explained() == LAST_ANSWER && b.get_explained_entry() != last {
                b.set_explained(EARLIER_ANSWER.into());
            }
            b.set_last_entry(last);
            let is_open = window.global::<AppBridge>().get_current_tab() == "history";
            if entry_id.is_some() && is_open {
                b.invoke_search();
            }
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
        UiEvent::HistoryPage { rows, more, append } => {
            let rows: Vec<_> = rows.iter().map(|r| history_row(card, r)).collect();
            show_history(window, rows, *more, *append);
        }
        UiEvent::HistoryPageFailed { message } => {
            // Scrolling on asks again.
            b.set_history_has_more(true);
            toast(window, ToastKind::Error, message);
        }
        UiEvent::HistoryFailed { message } => {
            show_history(window, Vec::new(), false, false);
            b.set_history_error(card::shorten(message).into());
        }
        UiEvent::HistoryEntryOpened { id, entry } => {
            // Another one may have been chosen since.
            let row = usize::try_from(b.get_history_row()).ok();
            let Some(row) = row.and_then(|row| b.get_history().row_data(row)) else {
                return;
            };
            if i64::from(row.id) != *id {
                return;
            }
            b.set_entry_error(entry.as_ref().err().cloned().unwrap_or_default().into());
            b.set_entry(entry.as_ref().map_or_else(
                |_| HistoryEntry::default(),
                |e| HistoryEntry {
                    id: row.id,
                    name: row.name,
                    when: row.when,
                    favourite: e.favorited,
                    result: e.output_text.as_str().into(),
                    original: e.original_text.as_str().into(),
                },
            ));
        }
        UiEvent::HistoryEntryUpdated { id, favorited } => {
            let history = b.get_history();
            let row = history.iter().position(|r| i64::from(r.id) == *id);
            if let Some((row, mut entry)) = row.and_then(|i| Some((i, history.row_data(i)?))) {
                entry.favourite = *favorited;
                history.set_row_data(row, entry);
            }
            let mut entry = b.get_entry();
            if i64::from(entry.id) == *id {
                entry.favourite = *favorited;
                b.set_entry(entry);
            }
        }
        UiEvent::LanguageChanged { code } => show_language(&b, code),
        UiEvent::Ready => b.invoke_show_ready(),
        UiEvent::Error { message } | UiEvent::PermissionMissing { message, .. } => {
            toast(window, ToastKind::Error, message)
        }
        UiEvent::Toast { kind, message } => toast(window, *kind, message),
        _ => {}
    }
}

// ── History ───────────────────────────────────────────────────────────────────

fn history_row(card: &Card, row: &crate::core::history::HistoryRow) -> HistoryRow {
    HistoryRow {
        // Slint's integers have 32 bits, enough for two billion entries.
        id: row.id as i32,
        name: card.name_of(&row.mode, &row.language).into(),
        when: row.when.as_str().into(),
        preview: row.preview.as_str().into(),
        favourite: row.favorited,
    }
}

fn show_history(window: &WorkspaceWindow, rows: Vec<HistoryRow>, more: bool, append: bool) {
    let b = window.global::<WorkspaceBridge>();
    let model = b.get_history();
    let list = model.as_any().downcast_ref::<VecModel<HistoryRow>>();
    let list = list.expect("the list is made in `seed`");
    b.set_history_has_more(more);
    b.set_history_loaded(true);
    b.set_history_error("".into());
    if append {
        list.extend(rows);
        return;
    }
    let chosen = usize::try_from(b.get_history_row()).ok();
    let chosen = chosen.and_then(|row| list.row_data(row)).map(|r| r.id);
    let kept = rows.iter().position(|r| Some(r.id) == chosen);
    let is_empty = rows.is_empty();
    list.set_vec(rows);
    b.set_history_row(kept.map_or(-1, |row| row as i32));
    if kept.is_some() && b.get_entry().id == chosen.unwrap_or(0) {
        return; // it is still on the right
    }
    b.set_entry_error("".into());
    if is_empty {
        b.set_entry(HistoryEntry::default());
    } else if window.global::<AppBridge>().get_current_tab() == "history" {
        b.invoke_open_entry(kept.unwrap_or(0) as i32);
    }
}

/// Ask where to write the export `what`, one of the choices in history.slint.
fn export(what: &str, entry: i32) -> Option<UiCommand> {
    let (scope, format) = what.split_once('-')?;
    let is_entry = scope == "entry";
    let kind = match format {
        "json" => "JSON",
        "csv" => "CSV",
        _ => "Markdown",
    };
    let name = if is_entry {
        "quill-entry"
    } else {
        "quill-history"
    };
    let path = rfd::FileDialog::new()
        .set_file_name(format!("{name}.{format}"))
        .add_filter(kind, &[format])
        .save_file()?;
    Some(UiCommand::ExportHistory {
        entry_id: is_entry.then_some(i64::from(entry)),
        format: format.into(),
        path,
    })
}

// ── Tutor and Voice ───────────────────────────────────────────────────────────

const LAST_ANSWER: &str = "The last answer";
const EARLIER_ANSWER: &str = "An earlier answer";

/// What to call an entry above its explanation.
fn describe_entry(b: &WorkspaceBridge<'_>, id: i64) -> SharedString {
    if i64::from(b.get_last_entry()) == id {
        return LAST_ANSWER.into();
    }
    let history = b.get_history();
    let entry = history.iter().find(|entry| i64::from(entry.id) == id);
    entry.map_or_else(
        || EARLIER_ANSWER.into(),
        |entry| format!("{}. {}", entry.name, entry.when).into(),
    )
}

fn explain(b: &WorkspaceBridge<'_>, entry: i32, about: &str) -> Option<UiCommand> {
    if !b.get_tutor_on() || entry == 0 {
        return None; // the tab says so, and how to change it
    }
    b.set_explained_entry(entry);
    b.set_explaining(true);
    b.set_explained(about.into());
    b.set_explanation("".into());
    let entry_id = entry.into();
    Some(UiCommand::RequestTutorExplain { entry_id })
}

fn show_voice(b: &WorkspaceBridge<'_>, persona: &PersonaConfig) {
    let mut tones = vec![
        choice("natural", "Natural"),
        choice("casual", "Casual"),
        choice("professional", "Professional"),
        choice("witty", "Witty"),
        choice("direct", "Direct"),
        choice("warm", "Warm"),
    ];
    if !tones.iter().any(|t| t.id == persona.tone.as_str()) {
        tones.push(choice(&persona.tone, &persona.tone));
    }
    let tones = ModelRc::new(VecModel::from(tones));
    b.set_tone_row(row_of(&tones, &persona.tone).unwrap_or(0));
    b.set_tones(tones);
    b.set_voice_on(persona.enabled);
    b.set_voice_style(persona.style.as_str().into());
    b.set_voice_avoid(persona.avoid.as_str().into());
}

fn voice(b: &WorkspaceBridge<'_>) -> PersonaConfig {
    PersonaConfig {
        enabled: b.get_voice_on(),
        tone: id_at(&b.get_tones(), b.get_tone_row()).into(),
        style: b.get_voice_style().into(),
        avoid: b.get_voice_avoid().into(),
    }
}

// ── Settings ──────────────────────────────────────────────────────────────────

/// `is_current` is whether the form still has the values that were sent.
fn saved(is_current: bool) -> SaveResult {
    let text = if is_current {
        "Saved."
    } else {
        "Saved. What you have changed since then is not saved yet."
    };
    SaveResult {
        text: text.into(),
        failed: false,
    }
}

fn not_saved(why: &str) -> SaveResult {
    SaveResult {
        text: format!("Not saved: {why}").into(),
        failed: true,
    }
}

const STILL_SAVING: &str = "the last save is still running. Try again in a moment.";

/// Show what is saved.
fn show_settings(b: &WorkspaceBridge<'_>, settings: &Settings) {
    let values = settings.values();
    let providers: Vec<_> = settings::PROVIDERS
        .iter()
        .map(|(id, name)| choice(id, name))
        .collect();
    let providers = ModelRc::new(VecModel::from(providers));
    let row = row_of(&providers, &values.provider).unwrap_or(0);
    b.set_providers(providers);
    choose_provider(b, settings, row);
    b.set_shortcut(values.shortcut.into());
    let [a, second] = &values.translate;
    let (list, row) = languages(None, a);
    b.set_translations_a(list);
    b.set_translate_a_row(row);
    let (list, row) = languages(None, second);
    b.set_translations_b(list);
    b.set_translate_b_row(row);
    let themes = ThemeChoice::ALL.map(|theme| {
        let label = match theme {
            ThemeChoice::System => "Same as system",
            ThemeChoice::Light => "Light",
            ThemeChoice::Dark => "Dark",
        };
        choice(theme.id(), label)
    });
    let themes = ModelRc::new(VecModel::from(themes.to_vec()));
    b.set_theme_row(row_of(&themes, values.theme.id()).unwrap_or(0));
    b.set_themes(themes);
}

/// The theme that is in user.yaml. The menu may have another one by now.
pub(super) fn saved_theme(window: &WorkspaceWindow) -> ThemeChoice {
    ThemeChoice::from_id(&window.global::<WorkspaceBridge>().get_saved_theme())
}

fn choose_provider(b: &WorkspaceBridge<'_>, settings: &Settings, row: i32) {
    let provider = id_at(&b.get_providers(), row);
    b.set_provider_row(row);
    b.set_needs_key(settings::needs_key(&provider));
    b.set_needs_server(settings::needs_server(&provider));
    b.set_model_example(settings::model_example(&provider).into());
    b.set_model(settings.model_of(&provider).into());
    b.set_server(settings.server_of(&provider).into());
    b.set_api_key("".into());
    b.set_has_key(settings.has_key_for(&values(b)));
    // Nothing else belongs to the provider.
    let shortcut = b.get_problems().shortcut;
    b.set_problems(Problems {
        shortcut,
        ..Problems::default()
    });
}

fn show_problems(b: &WorkspaceBridge<'_>, problems: &settings::Problems) {
    b.set_problems(Problems {
        model: problems.model.as_str().into(),
        server: problems.server.as_str().into(),
        api_key: problems.api_key.as_str().into(),
        shortcut: problems.shortcut.as_str().into(),
    });
}

/// What is in the form.
fn values(b: &WorkspaceBridge<'_>) -> Values {
    Values {
        provider: id_at(&b.get_providers(), b.get_provider_row()).into(),
        model: b.get_model().into(),
        server: b.get_server().into(),
        shortcut: b.get_shortcut().into(),
        translate: [
            id_at(&b.get_translations_a(), b.get_translate_a_row()).into(),
            id_at(&b.get_translations_b(), b.get_translate_b_row()).into(),
        ],
        theme: ThemeChoice::from_id(&id_at(&b.get_themes(), b.get_theme_row())),
        api_key: b.get_api_key().into(),
    }
}

// ── Commands ──────────────────────────────────────────────────────────────────

pub(super) fn install(
    window: &WorkspaceWindow,
    card: SharedCard,
    tx: UnboundedSender<UiCommand>,
    config: &Config,
    shortcuts: SharedShortcuts,
) {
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
    let request = Cell::new(0);
    on!(on_search, |b| {
        // The same search again is a reload: it keeps what was scrolled to.
        let is_reload = b.get_query() == b.get_searched();
        let shown = b.get_history().row_count();
        let limit = if is_reload { shown } else { 0 }.max(HISTORY_PAGE);
        b.set_searched(b.get_query());
        b.set_history_has_more(false);
        request.set(request.get() + 1);
        Some(UiCommand::SearchHistory {
            request: request.get(),
            query: b.get_query().into(),
            limit,
        })
    });
    on!(on_more_history, |b| {
        b.set_history_has_more(false);
        Some(UiCommand::MoreHistory)
    });
    on!(on_open_entry, |b, row| {
        b.set_history_row(row);
        let entry = usize::try_from(row).ok();
        let entry = entry.and_then(|row| b.get_history().row_data(row));
        entry.map(|e| UiCommand::OpenHistoryEntry {
            entry_id: e.id.into(),
        })
    });
    on!(on_toggle_favourite, |b| {
        let entry_id = b.get_entry().id.into();
        Some(UiCommand::ToggleFavorite { entry_id })
    });
    on!(on_export, |b, what| export(&what, b.get_entry().id));
    on!(on_explain, |b| {
        b.invoke_open_tab("tutor".into());
        let entry = b.get_entry();
        explain(&b, entry.id, &format!("{}. {}", entry.name, entry.when))
    });
    on!(on_explain_last, |b| explain(
        &b,
        b.get_last_entry(),
        LAST_ANSWER
    ));
    on!(on_teach, |b, period| {
        b.set_teaching(true);
        b.set_lesson("".into());
        let period = period.into();
        Some(UiCommand::GenerateLesson { period })
    });
    on!(on_turn_tutor_on, |_b| Some(UiCommand::SaveConfig {
        form: Form::Tutor,
        updates: json!({ "tutor": { "enabled": true } }),
    }));
    on!(on_stop, |b| {
        b.set_explaining(false);
        b.set_teaching(false);
        Some(UiCommand::CancelStream)
    });

    // An answer is about the values that were sent, whatever the form has by
    // then. Commands may overtake each other, so there is one save at a time.

    // ── Voice ──
    let sent = Rc::new(RefCell::new(None));
    let to_send = sent.clone();
    on!(on_save_voice, |b| {
        let mut sent = to_send.borrow_mut();
        if sent.is_some() {
            b.set_voice_saved(not_saved(STILL_SAVING));
            return;
        }
        let voice = json!(voice(&b));
        *sent = Some(voice.clone());
        Some(UiCommand::SaveConfig {
            form: Form::Voice,
            updates: json!({ "persona": voice }),
        })
    });
    on!(on_voice_answered, |b, error| {
        let sent = sent.take();
        if !error.is_empty() {
            b.set_voice_saved(not_saved(&error));
        } else if let Some(sent) = sent {
            b.set_voice_saved(saved(json!(voice(&b)) == sent));
        }
        None
    });

    // ── Settings ──
    let settings = Rc::new(RefCell::new(Settings::new(config)));
    show_settings(&bridge, &settings.borrow());
    let taken = shortcuts.borrow_mut().register(config.shortcut());
    if let Err(shortcut) = taken {
        bridge.set_problems(Problems {
            shortcut: shortcut.into(),
            ..Problems::default()
        });
    }
    let form = settings.clone();
    on!(on_choose_provider, |b, row| {
        choose_provider(&b, &form.borrow(), row);
        None
    });
    let form = settings.clone();
    on!(on_server_edited, |b| {
        b.set_has_key(form.borrow().has_key_for(&values(&b)));
        None
    });
    let sent = Rc::new(RefCell::new(None));
    let (form, to_send) = (settings.clone(), sent.clone());
    let keys = shortcuts.clone();
    on!(on_save_settings, |b| {
        if to_send.borrow().is_some() {
            b.set_settings_saved(not_saved(STILL_SAVING));
            return;
        }
        let values = values(&b);
        let mut problems = form.borrow().check(&values);
        let mut is_wrong = problems != settings::Problems::default();
        if !is_wrong {
            // Before it is saved, so that a shortcut that does not work is
            // never saved. One that was saved before does not keep the user
            // from saving something else.
            let (shortcut, is_new) = form.borrow().shortcut_of(&values);
            if let Err(problem) = keys.borrow_mut().prepare(&shortcut) {
                problems.shortcut = problem;
                is_wrong = is_new;
            }
        }
        show_problems(&b, &problems);
        if is_wrong {
            b.set_settings_saved(not_saved("check the marked fields."));
            return;
        }
        let updates = form.borrow().updates(&values);
        *to_send.borrow_mut() = Some(values);
        if updates.is_none() {
            b.invoke_settings_answered("".into());
        }
        updates.map(|updates| UiCommand::SaveConfig {
            form: Form::Settings,
            updates,
        })
    });
    let keys = shortcuts.clone();
    on!(on_settings_answered, |b, error| {
        let sent: Option<Values> = sent.take();
        keys.borrow_mut().finish(error.is_empty());
        if !error.is_empty() {
            b.set_settings_saved(not_saved(&error));
        } else if let Some(sent) = sent {
            settings.borrow_mut().was_saved(&sent);
            b.set_saved_theme(sent.theme.id().into());
            let now = values(&b);
            if now == sent {
                show_settings(&b, &settings.borrow());
            } else {
                // Everything that was edited meanwhile stays.
                if now.api_key == sent.api_key {
                    b.set_api_key("".into());
                }
                b.set_has_key(settings.borrow().has_key_for(&now));
            }
            b.set_settings_saved(saved(now == sent));
        }
        None
    });
    on!(on_show_ready, |b| {
        // Without a shortcut that works, Quill is not ready.
        let text = shortcuts.borrow().current().map(|shortcut| {
            format!(
                "Select text in any app, then press {shortcut}. Closing this window leaves \
                 Quill running. Open Quill again to bring it back."
            )
        });
        b.set_ready(text.as_deref().unwrap_or_default().into());
        text.map(|_| UiCommand::Welcomed)
    });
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
            window.global::<WorkspaceBridge>().invoke_search();
        }
        app.set_current_tab(tab);
    });
}
