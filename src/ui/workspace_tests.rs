//! The workspace as a user meets it, like `overlay_tests` for the card.

use std::time::Duration;

use slint::platform::Key;
use slint::{ComponentHandle, Model, ModelRc, SharedString};

use super::headless::*;
use super::overlay_tests::Ui;
use super::{AppBridge, CardPhase, Choice, WorkspaceBridge};
use crate::core::config::Config;
use crate::core::history::{HistoryEntry, HistoryRow};
use crate::state::{Form, Source, ToastKind, UiCommand, UiEvent};

/// The workspace on one of its tabs, visible, next to a hidden card.
struct Workspace(Ui);

impl std::ops::Deref for Workspace {
    type Target = Ui;
    fn deref(&self) -> &Ui {
        &self.0
    }
}
impl std::ops::DerefMut for Workspace {
    fn deref_mut(&mut self) -> &mut Ui {
        &mut self.0
    }
}

impl Workspace {
    fn on(tab: &str) -> Self {
        Self::with_config(tab, Config::default())
    }

    fn with_config(tab: &str, config: Config) -> Self {
        let mut ui = Self(Ui::with_config(config));
        ui.workspace.show().unwrap();
        ui.bridge().invoke_open_tab(tab.into());
        ui.look();
        ui.sent();
        ui
    }

    fn bridge(&self) -> WorkspaceBridge<'_> {
        self.workspace.global::<WorkspaceBridge>()
    }

    /// Drawing also builds what has just become visible.
    fn look(&self) -> Vec<u8> {
        self.look_at(960, 640)
    }

    fn look_at(&self, width: u32, height: u32) -> Vec<u8> {
        picture(&self.workspace, width, height).as_bytes().to_vec()
    }

    fn press(&self, key: impl Into<SharedString>) {
        press(&self.workspace, key);
    }

    fn command(&self, key: impl Into<SharedString>) {
        press_command(&self.workspace, key);
    }

    /// Move the keyboard on by this many controls.
    fn tab(&self, times: usize) {
        (0..times).for_each(|_| self.press(Key::Tab));
    }

    fn started(&self, mode: &str) {
        self.apply(UiEvent::StreamStart {
            mode: mode.into(),
            language: "auto".into(),
            in_workspace: true,
        });
    }

    fn compared(&self, a: &str, b: &str) {
        self.apply(UiEvent::ComparisonResult {
            mode_a: "rewrite".into(),
            result_a: a.into(),
            mode_b: "formal".into(),
            result_b: b.into(),
        });
        self.done_just_now(a);
    }
}

fn row(choices: &ModelRc<Choice>, id: &str) -> i32 {
    choices.iter().position(|c| c.id == id).unwrap() as i32
}

/// The side list: Write, History, Tutor, Compare, Voice, Settings.
const NAV: usize = 6;

// ── The window ──────────────────────────────────────────────────────────────

#[test]
fn escape_hides_the_window_and_closes_an_open_menu_first() {
    let mut ui = Workspace::on("write");
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["DismissWorkspace"]);
    ui.apply(UiEvent::DismissWorkspace);
    assert!(!ui.workspace.window().is_visible());

    ui.workspace.show().unwrap();
    let closed = ui.look();
    ui.tab(NAV + 2);
    let focused = ui.look();
    ui.press(Key::Return);
    assert!(ui.look() != focused, "the menu is open");
    ui.press(Key::Escape);
    assert!(ui.look() == focused, "only the menu closed");
    assert!(ui.sent().is_empty());
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["DismissWorkspace"]);
    assert!(closed != focused);
}

#[test]
fn the_side_list_works_with_the_mouse_and_the_keyboard() {
    let ui = Workspace::on("write");
    let tab = || String::from(ui.workspace.global::<AppBridge>().get_current_tab());
    drag(&ui.workspace, (60.0, 140.0), (60.0, 140.0));
    assert_eq!(tab(), "compare");
    ui.tab(3);
    ui.press(Key::Return);
    assert_eq!(tab(), "tutor");
}

/// Tab goes through every control and back to the first. Each one shows that
/// it has the keyboard, so no two of the pictures are the same.
fn count_stops(ui: &Workspace, size: (u32, u32)) -> usize {
    let mut seen = Vec::new();
    loop {
        ui.press(Key::Tab);
        let now = ui.look_at(size.0, size.1);
        if let Some(at) = seen.iter().position(|old| *old == now) {
            // A form stays scrolled to its end after the first round, so that
            // only its controls look the same again. One without a ring looks
            // like the stop before it, which makes the round too short.
            return seen.len() - at;
        }
        seen.push(now);
        assert!(seen.len() < 60);
    }
}

#[test]
fn the_keyboard_reaches_every_control_with_a_visible_ring() {
    for size in [(960, 640), (720, 480)] {
        // The text, both menus, Run, Copy and the result.
        let ui = Workspace::on("write");
        ui.bridge().set_text("text".into());
        ui.started("rewrite");
        ui.done("result");
        assert_eq!(count_stops(&ui, size), NAV + 6);

        // The text, three menus, Compare, and twice a result with its Copy.
        let ui = Workspace::on("compare");
        ui.bridge().set_text("text".into());
        ui.started("compare");
        ui.compared("a", "b");
        wait(Duration::from_secs(1));
        assert_eq!(count_stops(&ui, size), NAV + 9);

        // Search, the list, the favourite, both texts and three buttons.
        let ui = Workspace::on("history");
        ui.found(rows([2, 1]), false, false);
        ui.opened(2);
        assert_eq!(count_stops(&ui, size), NAV + 8);

        // Both texts and the three buttons that ask for one.
        let ui = Workspace::with_config("tutor", config());
        ui.done("answer");
        ui.bridge().set_last_entry(1);
        assert_eq!(count_stops(&ui, size), NAV + 5);

        // The box, the tone, both texts and Save.
        let ui = Workspace::on("voice");
        assert_eq!(count_stops(&ui, size), NAV + 5);

        // Provider, model, key, shortcut, both languages, theme and Save.
        let ui = Workspace::with_config("settings", config());
        assert_eq!(count_stops(&ui, size), NAV + 8);
    }
}

#[test]
fn nothing_runs_while_the_window_is_idle_or_hidden() {
    for tab in ["write", "history", "tutor", "compare", "voice", "settings"] {
        let ui = Workspace::on(tab);
        assert!(!is_busy(), "{tab}, idle");
        ui.apply(UiEvent::DismissWorkspace);
        ui.apply(UiEvent::Toast {
            kind: ToastKind::Info,
            message: "for the card".into(),
        });
        ui.started("rewrite");
        assert!(!is_busy(), "{tab}, hidden");
    }
}

#[test]
fn a_note_fades_and_a_problem_stays_until_it_is_closed() {
    let ui = Workspace::on("write");
    let shown = |ui: &Workspace| ui.bridge().get_toast().visible;
    for _ in 0..3 {
        ui.apply(UiEvent::Toast {
            kind: ToastKind::Info,
            message: "note".into(),
        });
        ui.look();
        wait(Duration::from_millis(4500));
        assert!(shown(&ui), "each one gets its full time");
    }
    wait(Duration::from_secs(2));
    assert!(!shown(&ui));
    ui.apply(UiEvent::Error {
        message: "problem".into(),
    });
    ui.look();
    wait(Duration::from_secs(60));
    assert!(shown(&ui));
    ui.bridge().invoke_dismiss_toast();
    assert!(!shown(&ui));
}

// ── Write ───────────────────────────────────────────────────────────────────

#[test]
fn write_follows_the_captured_text_until_the_user_types() {
    let ui = Workspace::on("write");
    ui.capture("first");
    assert_eq!(ui.bridge().get_text(), "first");
    ui.tab(NAV + 1);
    ui.press("!");
    let typed = ui.bridge().get_text();
    assert_ne!(typed, "first");
    ui.capture("second");
    assert_eq!(ui.bridge().get_text(), typed, "nobody's draft is lost");

    // Emptied by hand: the field still shows what comes next.
    let before = ui.look();
    ui.command("a");
    ui.press(Key::Backspace);
    assert_eq!(ui.bridge().get_text(), "");
    ui.capture("third");
    assert_eq!(ui.bridge().get_text(), "third");
    assert!(ui.look() != before);
    ui.press("?");
    assert!(
        ui.bridge().get_text().contains("third"),
        "it is in the field"
    );
}

#[test]
fn a_run_in_write_uses_its_text_and_shows_its_answer_there_only() {
    let mut ui = Workspace::on("write");
    ui.capture("captured");
    ui.bridge().set_text("typed".into());
    ui.bridge()
        .set_action_row(row(&ui.bridge().get_actions(), "chain:fix_then_formal"));
    ui.command(Key::Return);
    let command = ui.next_command();
    let UiCommand::ExecuteChain {
        chain_id, source, ..
    } = command
    else {
        panic!("{command:?}");
    };
    assert_eq!(chain_id, "fix_then_formal");
    let text = "typed".to_string();
    assert_eq!(source, Source::Workspace { text });

    assert!(ui.overlay.window().is_visible());
    ui.started("chain:fix_then_formal");
    assert!(!ui.overlay.window().is_visible(), "one thing at a time");
    ui.apply(UiEvent::ChainProgress {
        step: 1,
        total: 2,
        mode: "fix_grammar".into(),
    });
    assert_eq!(ui.bridge().get_write_status(), "Correcting (1 of 2)…");
    ui.stream_text("The an");
    assert_eq!(ui.bridge().get_write_result(), "The an");
    ui.done("The answer");
    assert_eq!(ui.bridge().get_write_result(), "The answer");
    assert_eq!(ui.bridge().get_write_phase(), CardPhase::Finished);
    let card = ui.overlay.global::<AppBridge>();
    assert_eq!(card.get_last_result(), "");
    assert_eq!(card.get_stream_buffer(), "");
}

#[test]
fn a_run_of_the_card_leaves_write_alone() {
    let ui = Workspace::on("write");
    ui.started("rewrite");
    ui.done("mine");
    ui.bridge().set_text("typed".into());
    ui.capture("captured");
    ui.start();
    ui.stream_text("The card's");
    ui.done("The card's answer");
    ui.fail_just_now();
    assert_eq!(ui.bridge().get_write_result(), "mine");
    assert_eq!(ui.bridge().get_write_error(), "");
    assert_eq!(ui.bridge().get_compare_error(), "");
}

#[test]
fn a_run_in_write_that_ends_early_says_so_and_keeps_its_text() {
    let ui = Workspace::on("write");
    for (event, status, error) in [
        (UiEvent::StreamCancelled, "Stopped", ""),
        (
            UiEvent::StreamError {
                message: "lost".into(),
            },
            "",
            "lost",
        ),
    ] {
        ui.started("rewrite");
        ui.stream_text("partial");
        ui.apply(event);
        assert_eq!(ui.bridge().get_write_status(), status);
        assert_eq!(ui.bridge().get_write_error(), error);
        assert_eq!(ui.bridge().get_write_result(), "partial");
        assert!(!ui.bridge().get_toast().visible, "said once is enough");
    }
    ui.apply(UiEvent::StreamError {
        message: "x".repeat(5000),
    });
    assert_eq!(ui.bridge().get_write_error(), "lost", "nothing was running");
    ui.started("rewrite");
    assert_eq!(ui.bridge().get_write_error(), "");
    ui.apply(UiEvent::StreamError {
        message: "a web page ".repeat(500),
    });
    assert_eq!(ui.bridge().get_write_error().chars().count(), 401);
    ui.started("rewrite");
    ui.capture("a new text");
    assert_ne!(ui.bridge().get_write_phase(), CardPhase::Streaming);
}

#[test]
fn the_result_is_copied_whole() {
    let ui = Workspace::on("write");
    let long = "A line of the answer.\n".repeat(80);
    ui.bridge().set_text("text".into());
    ui.started("rewrite");
    ui.done(&long);
    ui.tab(NAV + 5);
    ui.press(Key::Return);
    assert_eq!(clipboard(), long);
    // The next stop is the text itself, which scrolls with the keyboard.
    ui.tab(1);
    wait(Duration::from_secs(3));
    let end = ui.look();
    ui.press(Key::Home);
    assert!(ui.look() != end);
    ui.press(Key::End);
    assert!(ui.look() == end);
}

// ── Compare ─────────────────────────────────────────────────────────────────

#[test]
fn the_modes_to_compare_come_from_menus() {
    let mut ui = Workspace::on("compare");
    ui.command(Key::Return);
    assert!(ui.sent().is_empty(), "there is no text yet");
    ui.bridge().set_text("text".into());
    let modes = ui.bridge().get_modes();
    let first = ui.bridge().get_mode_a_row();
    assert_eq!(modes.row_data(first as usize).unwrap().id, "rewrite");

    ui.tab(NAV + 2);
    ui.press(Key::Return);
    ui.look();
    ui.press(Key::DownArrow);
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    ui.command(Key::Return);
    let command = ui.next_command();
    let UiCommand::CompareModes {
        mode_a,
        mode_b,
        language,
        source,
    } = command
    else {
        panic!("{command:?}");
    };
    assert_eq!(
        (&*mode_a, &*mode_b, &*language),
        ("coach", "formal", "auto")
    );
    let text = "text".to_string();
    assert_eq!(source, Source::Workspace { text });
}

#[test]
fn a_comparison_shows_that_it_runs_and_can_be_stopped() {
    let mut ui = Workspace::on("compare");
    ui.bridge().set_text("text".into());
    ui.started("compare");
    ui.compared("old a", "old b");
    assert_eq!(ui.bridge().get_compared_a().name, "Rewrite");
    assert_eq!(ui.bridge().get_compared_b().text, "old b");

    ui.started("compare");
    assert_eq!(ui.bridge().get_compare_phase(), CardPhase::Streaming);
    assert_eq!(ui.bridge().get_compare_status(), "Comparing…");
    assert_eq!(
        ui.bridge().get_compared_a().text,
        "",
        "nothing old is shown"
    );
    assert_eq!(ui.bridge().get_compared_b().text, "");
    ui.command(Key::Return);
    assert_eq!(ui.sent(), ["CancelStream"]);
    ui.apply(UiEvent::StreamCancelled);
    assert_eq!(ui.bridge().get_compare_status(), "Stopped");

    // Stop became Compare just before it was pressed.
    ui.command(Key::Return);
    assert!(ui.sent().is_empty());
    wait(Duration::from_millis(400));
    ui.command(Key::Return);
    assert_eq!(ui.sent().len(), 1);
}

#[test]
fn a_failed_comparison_says_why_in_the_tab() {
    let ui = Workspace::on("compare");
    ui.started("compare");
    let running = ui.look();
    ui.fail_just_now();
    assert_eq!(ui.bridge().get_compare_error(), "lost");
    assert_eq!(ui.bridge().get_write_error(), "");
    assert!(!ui.bridge().get_toast().visible);
    assert!(ui.look() != running);
    ui.started("compare");
    assert_eq!(ui.bridge().get_compare_error(), "");
}

#[test]
fn both_results_of_a_comparison_scroll() {
    let ui = Workspace::on("compare");
    let long = (1..200).map(|i| format!("Line {i}\n")).collect::<String>();
    ui.started("compare");
    ui.compared(&long, &long);
    for size in [(960, 640), (720, 480)] {
        for x in [size.0 as f32 * 0.4, size.0 as f32 * 0.8] {
            let before = ui.look_at(size.0, size.1);
            scroll(&ui.workspace, x, size.1 as f32 - 60.0, -200.0);
            assert!(ui.look_at(size.0, size.1) != before, "{size:?} {x}");
        }
    }
}

#[test]
fn the_language_is_shared_and_follows_every_change() {
    let mut ui = Workspace::on("write");
    let b = ui.bridge();
    b.invoke_choose_language(row(&b.get_languages(), "ja"));
    assert_eq!(ui.sent(), [r#"SetLanguage { code: "ja" }"#]);
    for (code, label) in [
        ("ja", "Japanese"),
        ("tr", "Turkish"),
        ("auto", "Same language"),
    ] {
        ui.apply(UiEvent::LanguageChanged { code: code.into() });
        let b = ui.bridge();
        let shown = b.get_languages().row_data(b.get_language_row() as usize);
        assert_eq!(shown.unwrap().label, label);
    }
    // The card offers a translation into it, and so does Write.
    ui.apply(UiEvent::LanguageChanged { code: "ja".into() });
    let b = ui.bridge();
    b.set_action_row(row(&b.get_actions(), "translate:ja"));
    ui.apply(UiEvent::LanguageChanged { code: "de".into() });
    let b = ui.bridge();
    let action = b.get_actions().row_data(b.get_action_row() as usize);
    assert_eq!(action.unwrap().id, "translate:de");
}

// ── History ─────────────────────────────────────────────────────────────────

/// The entries with these ids, newest first.
fn rows(ids: impl IntoIterator<Item = i64>) -> Vec<HistoryRow> {
    let row = |id| HistoryRow {
        id,
        when: "Today, 14:32".into(),
        mode: "translate".into(),
        language: "fr".into(),
        preview: format!("Preview {id}"),
        favorited: false,
    };
    ids.into_iter().map(row).collect()
}

impl Workspace {
    fn found(&self, rows: Vec<HistoryRow>, more: bool, append: bool) {
        self.apply(UiEvent::HistoryPage { rows, more, append });
        self.look();
    }

    fn opened(&self, id: i64) {
        self.opened_with(id, &format!("Original {id}"), &format!("Result {id}"));
    }

    fn opened_with(&self, id: i64, original: &str, result: &str) {
        let entry = HistoryEntry {
            id,
            timestamp: String::new(),
            app_hint: None,
            mode: None,
            language: None,
            persona_tone: None,
            original_text: original.into(),
            output_text: result.into(),
            word_count_before: None,
            word_count_after: None,
            tutor_explanation: None,
            favorited: false,
        };
        let entry = Ok(Box::new(entry));
        self.apply(UiEvent::HistoryEntryOpened { id, entry });
    }

    /// The searches sent since the last call.
    fn searches(&mut self) -> Vec<(String, usize)> {
        let mut last = 0;
        let mut out = Vec::new();
        for command in self.all_commands() {
            if let UiCommand::SearchHistory {
                request,
                query,
                limit,
            } = command
            {
                assert!(request > last, "every search counts up");
                last = request;
                out.push((query, limit));
            }
        }
        out
    }
}

const SEARCH: usize = NAV + 1;
const LIST: usize = SEARCH + 1;

#[test]
fn opening_history_reads_it_and_shows_the_newest_entry() {
    let mut ui = Workspace::on("write");
    // Read at start, while another tab is open: nothing else happens.
    ui.found(rows([3, 2, 1]), false, false);
    assert!(ui.sent().is_empty());
    ui.bridge().invoke_open_tab("history".into());
    assert_eq!(ui.searches(), [(String::new(), 100)]);
    ui.found(rows([4, 3, 2, 1]), false, false);
    assert_eq!(ui.sent(), ["OpenHistoryEntry { entry_id: 4 }"]);
    ui.opened(4);
    let entry = ui.bridge().get_entry();
    assert_eq!(entry.name, "Translate to French");
    assert_eq!(
        (&*entry.result, &*entry.original),
        ("Result 4", "Original 4")
    );

    // A new entry goes on top; the one on the right stays.
    ui.apply(UiEvent::StreamDone {
        full_text: "x".into(),
        entry_id: Some(5),
    });
    assert_eq!(ui.searches().len(), 1);
    ui.found(rows([5, 4, 3, 2, 1]), false, false);
    assert!(ui.sent().is_empty());
    assert_eq!(ui.bridge().get_history_row(), 1);
    assert_eq!(ui.bridge().get_entry().id, 4);
}

#[test]
fn choosing_an_entry_never_changes_its_favourite() {
    let mut ui = Workspace::on("history");
    ui.found(rows([3, 2, 1]), false, false);
    ui.opened(3);
    ui.sent();
    let second = (260.0, 56.0 + 78.0 + 30.0);
    drag(&ui.workspace, second, second);
    assert_eq!(ui.sent(), ["OpenHistoryEntry { entry_id: 2 }"]);
    ui.press(Key::DownArrow);
    assert_eq!(ui.sent(), ["OpenHistoryEntry { entry_id: 1 }"]);
    // An answer that comes late does not replace a newer choice.
    ui.opened(2);
    assert_eq!(ui.bridge().get_entry().id, 3);
    ui.opened(1);
    assert_eq!(ui.bridge().get_entry().result, "Result 1");

    ui.bridge().invoke_toggle_favourite();
    assert_eq!(ui.sent(), ["ToggleFavorite { entry_id: 1 }"]);
    assert!(!ui.bridge().get_entry().favourite, "not before it is saved");
    let before = ui.look();
    ui.apply(UiEvent::HistoryEntryUpdated {
        id: 1,
        favorited: true,
    });
    assert!(ui.bridge().get_entry().favourite);
    let list = ui.bridge().get_history();
    let marked: Vec<bool> = list.iter().map(|r| r.favourite).collect();
    assert_eq!(marked, [false, false, true]);
    assert!(ui.look() != before);
}

#[test]
fn a_search_waits_for_a_pause_in_typing() {
    let mut ui = Workspace::on("history");
    ui.found(rows([3, 2, 1]), false, false);
    ui.sent();
    ui.tab(SEARCH);
    for letter in ["1", "0", "0", "%"] {
        ui.press(letter);
        wait(Duration::from_millis(100));
    }
    assert!(ui.searches().is_empty());
    wait(Duration::from_millis(100));
    assert_eq!(ui.searches(), [("100%".to_string(), 100)]);
    wait(Duration::from_secs(5));
    assert!(ui.searches().is_empty(), "once");

    ui.found(Vec::new(), false, false);
    assert_eq!(ui.bridge().get_searched(), "100%");
    assert_eq!(
        ui.bridge().get_entry().id,
        0,
        "nothing is left on the right"
    );
    // The field still follows its value after the user typed in it.
    ui.bridge().set_query("".into());
    ui.press("z");
    assert_eq!(ui.bridge().get_query(), "z");
}

#[test]
fn an_empty_history_no_match_and_an_error_look_different() {
    let ui = Workspace::on("history");
    ui.found(Vec::new(), false, false);
    let empty = ui.look();
    ui.bridge().set_query("xyz".into());
    ui.bridge().invoke_search();
    ui.found(Vec::new(), false, false);
    let no_match = ui.look();
    ui.apply(UiEvent::HistoryFailed {
        message: "History is turned off in user.yaml.".into(),
    });
    let failed = ui.look();
    assert!(empty != no_match && no_match != failed && failed != empty);
    let error = ui.bridge().get_history_error();
    assert_eq!(error, "History is turned off in user.yaml.");
    ui.found(rows([1]), false, false);
    assert_eq!(ui.bridge().get_history_error(), "");

    ui.apply(UiEvent::HistoryEntryOpened {
        id: 1,
        entry: Err("It was deleted.".into()),
    });
    assert_eq!(ui.bridge().get_entry_error(), "It was deleted.");
}

#[test]
fn older_entries_are_added_when_the_list_is_scrolled_to_its_end() {
    let mut ui = Workspace::on("history");
    ui.found(rows((101..=200).rev()), true, false);
    ui.opened(200);
    assert_eq!(ui.sent(), ["OpenHistoryEntry { entry_id: 200 }"]);
    scroll(&ui.workspace, 260.0, 300.0, -500.0);
    ui.look();
    assert!(ui.sent().is_empty(), "far from the end");
    scroll(&ui.workspace, 260.0, 300.0, -100_000.0);
    ui.look();
    settle();
    assert_eq!(ui.sent(), ["MoreHistory"]);
    ui.found(rows((1..=100).rev()), false, true);
    assert_eq!(ui.bridge().get_history().row_count(), 200);
    assert_eq!(ui.bridge().get_entry().id, 200, "the choice stays");

    // A reload shows as much as before, and another search the first page.
    ui.bridge().invoke_search();
    assert_eq!(ui.searches(), [(String::new(), 200)]);
    ui.bridge().set_query("x".into());
    ui.bridge().invoke_search();
    assert_eq!(ui.searches(), [("x".to_string(), 100)]);
}

#[test]
fn scrolling_asks_again_for_a_page_that_could_not_be_read() {
    let mut ui = Workspace::on("history");
    ui.found(rows((101..=200).rev()), true, false);
    ui.opened(200);
    scroll(&ui.workspace, 260.0, 300.0, -100_000.0);
    ui.look();
    settle();
    ui.sent();
    // At the very end the list cannot move, and just above it, it can.
    for distance in [-50.0, 50.0] {
        let message = "database is locked".to_string();
        ui.apply(UiEvent::HistoryPageFailed { message });
        ui.look();
        settle();
        assert_eq!(ui.bridge().get_toast().message, "database is locked");
        assert_eq!(ui.bridge().get_history().row_count(), 100);
        assert!(ui.sent().is_empty(), "not by itself");
        scroll(&ui.workspace, 260.0, 300.0, distance);
        ui.look();
        settle();
        assert_eq!(ui.sent(), ["MoreHistory"], "{distance}");
    }
    ui.found(rows((1..=100).rev()), false, true);
    assert_eq!(ui.bridge().get_history().row_count(), 200);
}

#[test]
fn the_list_works_with_the_keyboard_and_builds_only_what_it_shows() {
    let mut ui = Workspace::on("history");
    ui.found(rows((1..=10_000).rev()), false, false);
    ui.opened(10_000);
    ui.sent();
    ui.tab(LIST);
    ui.press(Key::DownArrow);
    let near_top = ui.look();
    let start = std::time::Instant::now();
    ui.press(Key::End);
    assert!(ui.look() != near_top, "the last entry is scrolled to");
    // Building 10,000 rows would take seconds.
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    ui.press(Key::DownArrow);
    ui.press(Key::Home);
    assert_eq!(
        ui.sent(),
        [9_999, 1, 1, 10_000].map(|id| format!("OpenHistoryEntry {{ entry_id: {id} }}"))
    );
}

#[test]
fn an_entry_can_be_copied_and_explained() {
    let mut ui = Workspace::with_config("history", config());
    ui.found(rows([2, 1]), false, false);
    ui.opened(2);
    ui.look();
    ui.sent();
    // The list, the favourite, both texts, Explain, Export, Copy.
    ui.tab(LIST + 6);
    ui.press(Key::Return);
    assert_eq!(clipboard(), "Result 2");
    ui.bridge().invoke_explain();
    assert_eq!(ui.sent(), ["RequestTutorExplain { entry_id: 2 }"]);
    let tab = ui.workspace.global::<AppBridge>().get_current_tab();
    assert_eq!(tab, "tutor");
}

#[test]
fn hiding_the_window_ends_its_cursor_and_its_notes() {
    let mut ui = Workspace::on("history");
    ui.tab(SEARCH);
    assert!(is_busy(), "the cursor blinks");
    ui.apply(UiEvent::Toast {
        kind: ToastKind::Success,
        message: "Exported".into(),
    });
    ui.look();
    ui.apply(UiEvent::DismissWorkspace);
    settle();
    assert!(!is_busy());

    // Shown again, maybe on another day.
    ui.sent();
    ui.workspace.show().unwrap();
    super::workspace_window::bring_to_front(&ui.workspace);
    assert_eq!(ui.searches().len(), 1);
}

// ── Settings ────────────────────────────────────────────────────────────────

/// As it is loaded for a user who has set up OpenRouter.
fn config() -> Config {
    let mut config = Config {
        api_key: Some("sk-secret-1234".into()),
        ..Config::default()
    };
    config.tutor.enabled = true;
    config
}

impl Workspace {
    /// The updates of the one save that was sent.
    fn saving(&mut self, form: Form) -> serde_json::Value {
        let mut commands = self.all_commands();
        assert_eq!(commands.len(), 1, "{commands:?}");
        match commands.remove(0) {
            UiCommand::SaveConfig { form: f, updates } if f == form => updates,
            other => panic!("expected a save, got {other:?}"),
        }
    }

    fn answered(&self, form: Form, error: Option<&str>) {
        let error = error.map(Into::into);
        self.apply(UiEvent::ConfigSaved { form, error });
        self.look();
    }

    fn choose_provider(&self, id: &str) {
        let row = row(&self.bridge().get_providers(), id);
        self.bridge().invoke_choose_provider(row);
        self.look();
    }
}

#[test]
fn settings_are_changed_with_the_keyboard_and_saved() {
    let mut ui = Workspace::with_config("settings", config());
    assert_eq!(ui.bridge().get_model(), "google/gemma-3-27b-it");
    ui.tab(NAV + 2);
    ui.command("a");
    ui.press("m");
    assert_eq!(ui.bridge().get_model(), "m");
    ui.bridge().invoke_save_settings();
    let updates = ui.saving(Form::Settings);
    assert_eq!(updates, serde_json::json!({ "model": "m" }));
    assert_eq!(ui.bridge().get_settings_saved().text, "", "not yet");
    ui.answered(Form::Settings, None);
    let result = ui.bridge().get_settings_saved();
    assert_eq!(result.text, "Saved.");
    assert!(!result.failed && !ui.bridge().get_toast().visible);

    // The field follows what is set after the user typed in it.
    ui.choose_provider("openai");
    ui.press("n");
    assert_eq!(
        ui.bridge().get_model(),
        "n",
        "nothing of the old text is left"
    );
    ui.choose_provider("openrouter");
    assert_eq!(ui.bridge().get_model(), "m");
}

#[test]
fn a_saved_theme_changes_both_windows_at_once() {
    use super::ThemeChoice;
    let is_dark = |ui: &Ui| {
        let card = ui.overlay.global::<super::Theme>().get_dark();
        (ui.workspace.global::<super::Theme>().get_dark(), card)
    };
    let mut ui = Workspace::with_config("settings", config());
    let light = ui.look();
    assert_eq!(is_dark(&ui), (false, false), "as the system");
    ui.tab(NAV + 7);
    ui.press(Key::Return);
    ui.look();
    ui.press(Key::End);
    ui.press(Key::Return);
    assert_eq!(is_dark(&ui), (false, false), "not saved yet");
    ui.bridge().invoke_save_settings();
    let updates = ui.saving(Form::Settings);
    assert_eq!(updates, serde_json::json!({ "ui": { "theme": "dark" } }));
    ui.answered(Form::Settings, Some("disk full"));
    assert_eq!(is_dark(&ui), (false, false), "it is not in the file");

    ui.bridge().invoke_save_settings();
    ui.answered(Form::Settings, None);
    assert_eq!(is_dark(&ui), (true, true));
    assert_eq!(ui.bridge().get_settings_saved().text, "Saved.");
    assert!(ui.look() != light);

    // Back to the system, which is still followed.
    ui.bridge().set_theme_row(0);
    ui.bridge().invoke_save_settings();
    ui.answered(Form::Settings, None);
    let choice = ui.overlay.global::<super::Theme>().get_choice();
    assert_eq!(
        (choice, is_dark(&ui)),
        (ThemeChoice::System, (false, false))
    );
}

#[test]
fn what_is_changed_while_settings_are_saved_stays_and_is_not_saved() {
    use super::ThemeChoice;
    let mut ui = Workspace::with_config("settings", config());
    let shown_theme = |ui: &Ui| {
        let card = ui.overlay.global::<super::Theme>().get_choice();
        (ui.workspace.global::<super::Theme>().get_choice(), card)
    };
    let theme = |ui: &Workspace, id: &str| {
        let row = row(&ui.bridge().get_themes(), id);
        ui.bridge().set_theme_row(row);
    };
    ui.bridge().set_model("sent".into());
    ui.bridge().set_api_key("key 1".into());
    theme(&ui, "dark");
    ui.bridge().invoke_save_settings();
    let updates = ui.saving(Form::Settings);
    assert_eq!(
        (&updates["model"], &updates["ui"]["theme"]),
        (&"sent".into(), &"dark".into())
    );

    ui.bridge().set_model("edited".into());
    theme(&ui, "light");
    ui.bridge().invoke_save_settings();
    assert!(ui.sent().is_empty(), "one at a time");
    let result = ui.bridge().get_settings_saved();
    assert!(result.failed && result.text.contains("still running"));

    ui.answered(Form::Settings, None);
    let both = (ThemeChoice::Dark, ThemeChoice::Dark);
    assert_eq!(shown_theme(&ui), both, "the one in user.yaml");
    let result = ui.bridge().get_settings_saved();
    assert!(result.text.ends_with("since then is not saved yet."));
    assert_eq!(ui.bridge().get_model(), "edited");
    assert_eq!(ui.bridge().get_api_key(), "", "that one is saved");
    ui.bridge().invoke_save_settings();
    let expected = serde_json::json!({ "model": "edited", "ui": { "theme": "light" } });
    assert_eq!(ui.saving(Form::Settings), expected);

    // Refused: nothing of it counts as saved, and nothing is lost.
    ui.bridge().set_model("newer".into());
    ui.answered(Form::Settings, Some("disk full"));
    assert!(ui.bridge().get_settings_saved().failed);
    assert_eq!(shown_theme(&ui), both);
    ui.bridge().set_model("edited".into());
    ui.bridge().invoke_save_settings();
    assert_eq!(ui.saving(Form::Settings), expected);
    ui.answered(Form::Settings, None);
    assert_eq!(shown_theme(&ui).0, ThemeChoice::Light);
    assert!(!ui.bridge().get_settings_saved().text.contains("since then"));
}

#[test]
fn choosing_a_provider_keeps_the_problem_of_the_shortcut() {
    let mut ui = Workspace::with_config("settings", config());
    ui.bridge().set_shortcut("A".into());
    ui.bridge().set_model("".into());
    ui.bridge().invoke_save_settings();
    assert!(ui.sent().is_empty());
    let shortcut = ui.bridge().get_problems().shortcut;
    assert_ne!(shortcut, "");
    ui.choose_provider("generic");
    let problems = ui.bridge().get_problems();
    assert_eq!((problems.model, problems.shortcut), ("".into(), shortcut));
}

#[test]
fn a_saved_key_is_offered_only_for_its_server() {
    let mut config = config();
    config.provider = "generic".into();
    config.base_url = Some("https://a.example/v1".into());
    let mut ui = Workspace::with_config("settings", config);
    assert!(ui.bridge().get_has_key());
    ui.bridge().set_server("https://a.example/v2".into());
    ui.bridge().invoke_server_edited();
    assert!(ui.bridge().get_has_key(), "the same server");
    ui.tab(NAV + 2); // the server
    ui.command("a");
    ui.press("h");
    assert_eq!(ui.bridge().get_server(), "h");
    assert!(!ui.bridge().get_has_key());
    ui.bridge().set_server("https://b.example/v1".into());
    ui.bridge().invoke_save_settings();
    assert!(ui.sent().is_empty());
    assert_ne!(ui.bridge().get_problems().api_key, "");
}

/// No window is ever drawn in another theme than the chosen one.
#[test]
fn both_windows_start_in_the_chosen_theme() {
    use crate::core::config::ThemeChoice;
    for (theme, dark) in [(ThemeChoice::Dark, true), (ThemeChoice::Light, false)] {
        let mut config = config();
        config.ui.theme = theme;
        let ui = Ui::with_config(config);
        let corner = |image: slint::SharedPixelBuffer<slint::Rgb8Pixel>| {
            image.as_slice()[5 * image.width() as usize + 5].r < 0x80
        };
        ui.capture("text");
        assert_eq!(corner(picture(&ui.overlay, 460, 212)), dark, "{theme:?}");
        ui.workspace.show().unwrap();
        assert_eq!(corner(picture(&ui.workspace, 960, 640)), dark, "{theme:?}");
    }
}

#[test]
fn a_failed_save_says_why_and_can_be_repeated() {
    let mut ui = Workspace::with_config("settings", config());
    ui.bridge().set_model("m".into());
    ui.bridge().invoke_save_settings();
    ui.saving(Form::Settings);
    ui.answered(Form::Settings, Some("disk full"));
    let result = ui.bridge().get_settings_saved();
    assert!(result.failed);
    assert_eq!(result.text, "Not saved: disk full");
    assert_eq!(
        ui.bridge().get_model(),
        "m",
        "what was typed is still there"
    );
    ui.bridge().invoke_save_settings();
    assert_eq!(
        ui.saving(Form::Settings),
        serde_json::json!({ "model": "m" })
    );
}

#[test]
fn problems_are_shown_next_to_their_fields_and_nothing_is_saved() {
    let mut ui = Workspace::with_config("settings", config());
    let fine = ui.look();
    ui.bridge().set_shortcut("A".into());
    ui.bridge().set_model("".into());
    ui.bridge().invoke_save_settings();
    assert!(ui.sent().is_empty());
    let problems = ui.bridge().get_problems();
    assert_eq!(problems.model, "Enter the name of a model.");
    assert_ne!(problems.shortcut, "");
    assert_eq!((&*problems.server, &*problems.api_key), ("", ""));
    assert!(ui.bridge().get_settings_saved().failed);
    assert!(ui.look() != fine);
    // Typing takes the mark away.
    ui.tab(NAV + 2);
    ui.press("m");
    assert_eq!(ui.bridge().get_problems().model, "");
    assert_ne!(ui.bridge().get_problems().shortcut, "");
    assert_eq!(ui.bridge().get_settings_saved().text, "");
}

#[test]
fn the_key_is_hidden_where_it_is_not_needed_and_never_shown() {
    let mut ui = Workspace::with_config("settings", config());
    assert!(ui.bridge().get_needs_key() && ui.bridge().get_has_key());
    assert_eq!(ui.bridge().get_api_key(), "", "the window does not get it");
    for (provider, needs_key, needs_server) in [
        ("openai", true, false),
        ("ollama", false, true),
        ("claude-cli", false, false),
        ("generic", true, true),
    ] {
        ui.choose_provider(provider);
        let b = ui.bridge();
        assert_eq!(b.get_needs_key(), needs_key, "{provider}");
        assert_eq!(b.get_needs_server(), needs_server, "{provider}");
    }

    // What is typed is masked: other letters look the same.
    ui.choose_provider("openai");
    let look_of = |key: &str| {
        ui.bridge().set_api_key(key.into());
        ui.look()
    };
    assert!(look_of("aaaa") == look_of("WXYZ"));
    assert!(look_of("aaaa") != look_of("aa"));
    // It cannot be copied out of the field either.
    ui.tab(NAV + 3);
    ui.command("a");
    ui.command("c");
    assert_eq!(clipboard(), "");

    ui.bridge().set_model("gpt".into());
    ui.bridge().invoke_save_settings();
    let updates = ui.saving(Form::Settings);
    assert_eq!(updates["api_key"], "aa");
    assert_eq!(updates["provider"], "openai");
    ui.answered(Form::Settings, None);
    assert_eq!(ui.bridge().get_api_key(), "", "forgotten once it is saved");
    assert!(ui.bridge().get_has_key());
}

/// The updates in the file, as the user sees them.
fn hotkey(updates: &serde_json::Value) -> &str {
    updates["hotkey"].as_str().unwrap_or_default()
}

#[test]
fn a_saved_shortcut_works_at_once() {
    let mut ui = Workspace::with_config("settings", config());
    assert!(ui.keyboard.has(&["Ctrl+Shift+Space"]));
    ui.bridge().set_shortcut("Alt+Q".into());
    ui.bridge().invoke_save_settings();
    assert_eq!(hotkey(&ui.saving(Form::Settings)), "Alt+Q");
    ui.answered(Form::Settings, Some("disk full"));
    assert!(ui.keyboard.has(&["Ctrl+Shift+Space"]), "as in the file");

    ui.bridge().invoke_save_settings();
    ui.saving(Form::Settings);
    ui.answered(Form::Settings, None);
    assert!(ui.keyboard.has(&["Alt+Q"]));
    assert_eq!(ui.bridge().get_settings_saved().text, "Saved.");
    // The default one again.
    ui.bridge().set_shortcut("".into());
    ui.bridge().invoke_save_settings();
    ui.saving(Form::Settings);
    ui.answered(Form::Settings, None);
    assert!(ui.keyboard.has(&["Ctrl+Shift+Space"]));
}

#[test]
fn a_shortcut_of_another_app_is_not_saved_and_the_old_one_stays() {
    let mut ui = Workspace::with_config("settings", config());
    ui.keyboard.take("Alt+Q");
    ui.bridge().set_shortcut("Alt+Q".into());
    ui.bridge().set_model("m".into());
    ui.bridge().invoke_save_settings();
    assert!(ui.sent().is_empty());
    let problem = ui.bridge().get_problems().shortcut;
    assert_eq!(problem, "Another app uses it. Choose another one.");
    assert!(ui.bridge().get_settings_saved().failed);
    assert!(ui.keyboard.has(&["Ctrl+Shift+Space"]));

    // Nothing is taken for a form that is not saved.
    ui.bridge().set_shortcut("Alt+W".into());
    ui.bridge().set_model("".into());
    ui.bridge().invoke_save_settings();
    assert!(ui.keyboard.has(&["Ctrl+Shift+Space"]));
}

#[test]
fn a_shortcut_that_is_taken_at_the_start_is_shown_and_blocks_nothing_else() {
    let keyboard = crate::platform::hotkey::testing::Keyboard::default();
    keyboard.take("Ctrl+Shift+Space");
    let mut ui = Workspace(Ui::with_keyboard(config(), keyboard));
    let problem = ui.bridge().get_problems().shortcut;
    assert_eq!(problem, "Another app uses it. Choose another one.");
    ui.apply(UiEvent::Ready);
    assert_eq!(ui.bridge().get_ready(), "", "it is not");
    assert!(ui.sent().is_empty(), "and the user has not been told");

    ui.bridge().set_model("m".into());
    ui.bridge().invoke_save_settings();
    ui.saving(Form::Settings);
    ui.answered(Form::Settings, None);
    assert_eq!(ui.bridge().get_settings_saved().text, "Saved.");
    assert_eq!(ui.bridge().get_problems().shortcut, problem);
}

#[test]
fn the_user_is_told_that_quill_is_ready_and_which_keys_to_press() {
    let mut ui = Workspace::with_config("settings", config());
    ui.bridge().set_shortcut("Alt+Q".into());
    ui.bridge().invoke_save_settings();
    ui.saving(Form::Settings);
    ui.answered(Form::Settings, None);
    let before = ui.look();
    ui.apply(UiEvent::Ready);
    let text = ui.bridge().get_ready();
    assert!(text.contains("press Alt+Q."), "{text}");
    assert_eq!(ui.sent(), ["Welcomed"]);
    assert!(ui.look() != before);
    wait(Duration::from_secs(600));
    assert_eq!(ui.bridge().get_ready(), text, "it stays");
    assert!(!is_busy());
    ui.look_at(720, 480);
    // On every tab, until the shortcut is used.
    ui.bridge().invoke_open_tab("write".into());
    ui.capture("text");
    assert_eq!(ui.bridge().get_ready(), "");
}

#[test]
fn saved_translations_are_in_both_windows_at_once() {
    let ui = Workspace::with_config("write", config());
    let pinned = crate::core::config::PinnedTranslate {
        a: "ja".into(),
        b: "de".into(),
    };
    ui.apply(UiEvent::SettingsChanged { pinned });
    let ids = |choices: ModelRc<Choice>| -> Vec<SharedString> {
        let translate = |c: &Choice| c.id.starts_with("translate:");
        choices.iter().filter(translate).map(|c| c.id).collect()
    };
    let card = ui.overlay.global::<super::CardBridge>();
    for shown in [ids(ui.bridge().get_actions()), ids(card.get_actions())] {
        assert_eq!(shown, ["translate:ja", "translate:de"]);
    }
}

// ── Voice ───────────────────────────────────────────────────────────────────

#[test]
fn the_voice_is_edited_and_saved() {
    let mut ui = Workspace::on("voice");
    ui.tab(NAV + 1);
    ui.press(Key::Space);
    assert!(ui.bridge().get_voice_on());
    ui.tab(2);
    ui.press("S");
    ui.press(Key::Return);
    ui.press("T");
    ui.bridge()
        .set_tone_row(row(&ui.bridge().get_tones(), "warm"));
    ui.bridge().invoke_save_voice();
    let persona = serde_json::json!({
        "enabled": true, "tone": "warm", "style": "S\nT", "avoid": "",
    });
    assert_eq!(ui.saving(Form::Voice)["persona"], persona);
    ui.answered(Form::Voice, None);
    let result = ui.bridge().get_voice_saved();
    assert_eq!(result.text, "Saved.");
    ui.press("U");
    ui.look();
    assert_eq!(ui.bridge().get_voice_saved().text, "", "changed since");

    // Edited while it is being saved.
    ui.bridge().invoke_save_voice();
    assert_eq!(ui.saving(Form::Voice)["persona"]["style"], "S\nTU");
    ui.press("V");
    ui.look();
    ui.bridge().invoke_save_voice();
    assert!(ui.sent().is_empty(), "one at a time");
    assert!(ui.bridge().get_voice_saved().failed);
    ui.answered(Form::Voice, None);
    let text = ui.bridge().get_voice_saved().text;
    assert!(text.ends_with("since then is not saved yet."), "{text}");
    assert_eq!(ui.bridge().get_voice_style(), "S\nTUV");

    let before = ui.look();
    ui.bridge().set_voice_style("set later".into());
    assert!(ui.look() != before, "the field still follows its value");
    ui.answered(Form::Voice, Some("disk full"));
    let result = ui.bridge().get_voice_saved();
    assert_eq!(
        (&*result.text, result.failed),
        ("Not saved: disk full", true)
    );
}

// ── Tutor ───────────────────────────────────────────────────────────────────

#[test]
fn the_tutor_says_that_it_works_and_can_be_stopped() {
    let mut ui = Workspace::with_config("history", config());
    ui.found(rows([7]), false, false);
    ui.opened(7);
    ui.sent();
    ui.bridge().invoke_explain();
    assert_eq!(ui.sent(), ["RequestTutorExplain { entry_id: 7 }"]);
    assert!(ui.bridge().get_explaining());
    ui.apply(UiEvent::TutorExplanation {
        entry_id: 7,
        text: "Because.".into(),
    });
    assert!(!ui.bridge().get_explaining());
    assert_eq!(ui.bridge().get_explanation(), "Because.");
    let about = "Translate to French. Today, 14:32";
    assert_eq!(ui.bridge().get_explained(), about);

    ui.bridge().invoke_teach("weekly".into());
    assert_eq!(ui.sent(), [r#"GenerateLesson { period: "weekly" }"#]);
    assert!(ui.bridge().get_teaching());
    ui.bridge().invoke_stop();
    assert_eq!(ui.sent(), ["CancelStream"]);
    assert!(!ui.bridge().get_teaching());

    ui.bridge().invoke_teach("daily".into());
    ui.apply(UiEvent::Error {
        message: "network down".into(),
    });
    assert!(!ui.bridge().get_teaching());
    assert_eq!(ui.bridge().get_toast().message, "network down");

    // Without anyone asking, after an answer.
    ui.answered_as(Some(8));
    ui.apply(UiEvent::TutorExplanation {
        entry_id: 8,
        text: "By itself.".into(),
    });
    assert_eq!(ui.bridge().get_explained(), "The last answer");
}

impl Workspace {
    /// An answer arrives, which is this entry of the history.
    fn answered_as(&self, entry_id: Option<i64>) {
        let full_text = "answer".into();
        self.apply(UiEvent::StreamDone {
            full_text,
            entry_id,
        });
    }

    fn explained(&self, entry_id: i64) -> (String, String) {
        self.apply(UiEvent::TutorExplanation {
            entry_id,
            text: format!("About {entry_id}."),
        });
        let b = self.bridge();
        (b.get_explained().into(), b.get_explanation().into())
    }
}

#[test]
fn the_last_answer_is_never_an_older_one() {
    let mut ui = Workspace::with_config("tutor", config());
    ui.answered_as(Some(7));
    ui.bridge().invoke_explain_last();
    assert_eq!(ui.sent(), ["RequestTutorExplain { entry_id: 7 }"]);
    ui.explained(7);
    // This one could not be saved.
    ui.answered_as(None);
    assert_eq!(ui.bridge().get_last_entry(), 0, "the button is off");
    ui.bridge().invoke_explain_last();
    assert!(ui.sent().is_empty() && !ui.bridge().get_explaining());
}

#[test]
fn an_explanation_is_shown_under_its_own_entry() {
    let ui = Workspace::with_config("history", config());
    let pair = |about: &str, text: &str| (about.to_string(), text.to_string());
    let seven = "Translate to French. Today, 14:32";
    ui.found(rows([7]), false, false);
    ui.opened(7);
    ui.answered_as(Some(8));
    assert_eq!(ui.explained(8), pair("The last answer", "About 8."));
    // It is not the last one any more.
    ui.answered_as(Some(9));
    assert_eq!(ui.bridge().get_explained(), "An earlier answer");

    // One that was on its way when the user asked for another entry.
    ui.bridge().invoke_explain();
    assert_eq!(ui.explained(9), pair(seven, ""));
    assert!(ui.bridge().get_explaining(), "still waiting");
    assert_eq!(ui.explained(7), pair(seven, "About 7."));
    // Without anyone asking.
    assert_eq!(ui.explained(9), pair("The last answer", "About 9."));
    assert_eq!(ui.explained(7), pair(seven, "About 7."));

    // A new run ends the request; what follows is named after its entry.
    ui.bridge().invoke_explain();
    ui.start();
    assert_eq!(ui.bridge().get_explained(), "");
    ui.answered_as(Some(10));
    assert_eq!(ui.explained(10), pair("The last answer", "About 10."));
}

#[test]
fn a_tutor_that_is_off_can_be_turned_on() {
    let mut ui = Workspace::on("history");
    ui.found(rows([7]), false, false);
    ui.opened(7);
    ui.sent();
    ui.bridge().invoke_explain();
    let tab = ui.workspace.global::<AppBridge>().get_current_tab();
    assert_eq!(tab, "tutor", "it says there that it is off");
    assert!(ui.sent().is_empty() && !ui.bridge().get_explaining());
    ui.bridge().invoke_turn_tutor_on();
    let updates = ui.saving(Form::Tutor);
    assert_eq!(updates, serde_json::json!({ "tutor": { "enabled": true } }));
    ui.answered(Form::Tutor, None);
    assert!(ui.bridge().get_tutor_on());
    ui.bridge().invoke_teach("daily".into());
    assert_eq!(ui.sent(), [r#"GenerateLesson { period: "daily" }"#]);
}

#[test]
fn long_explanations_and_lessons_scroll() {
    let ui = Workspace::with_config("tutor", config());
    let long = (1..200).map(|i| format!("Line {i}\n")).collect::<String>();
    ui.apply(UiEvent::TutorExplanation {
        entry_id: 1,
        text: long.clone(),
    });
    ui.apply(UiEvent::TutorLesson {
        period: "daily".into(),
        text: long,
    });
    for y in [160.0, 420.0] {
        let before = ui.look_at(720, 480);
        scroll(&ui.workspace, 400.0, y, -200.0);
        assert!(ui.look_at(720, 480) != before, "{y}");
    }
}

/// Everything on these tabs is within the window, or can be scrolled to.
#[test]
fn a_form_scrolls_to_the_field_that_has_the_keyboard() {
    let ui = Workspace::with_config("settings", config());
    ui.choose_provider("generic");
    let top = ui.look_at(720, 480);
    ui.tab(NAV + 6); // the first translation
    let bottom = ui.look_at(720, 480);
    let changed = |a: &[u8], b: &[u8]| {
        // The heading stays, the form below it moves.
        let form = 60 * 720 * 3..200 * 720 * 3;
        a[form.clone()] != b[form]
    };
    assert!(changed(&top, &bottom));
}

/// How long the window is busy or waits with 10,000 entries. The work of the
/// engine is included, the pause before a search is not.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_history() {
    use crate::core::history::{get_by_id, search, test_store};
    let db = test_store::open();
    db.fill(10_000);
    let ui = Workspace::on("history");
    let ms = |since: std::time::Instant| since.elapsed().as_secs_f64() * 1000.0;
    for query in ["", "r", "r9", "r9999", "friday", "nowhere", "ÉTÉ"] {
        let mut times: Vec<[f64; 3]> = (0..11)
            .map(|_| {
                ui.found(Vec::new(), false, false);
                let start = std::time::Instant::now();
                let page = search(query, None, 100, &|| true).unwrap();
                let found = ms(start);
                let first = page.rows.first().map(|r| r.id);
                ui.apply(UiEvent::HistoryPage {
                    rows: page.rows,
                    more: page.next.is_some(),
                    append: false,
                });
                if let Some(id) = first {
                    let entry = Ok(Box::new(get_by_id(id).unwrap().unwrap()));
                    ui.apply(UiEvent::HistoryEntryOpened { id, entry });
                }
                let shown = ms(start);
                ui.look();
                [found, shown, ms(start)]
            })
            .collect();
        times.sort_by(|a, b| a[2].total_cmp(&b[2]));
        let [found, shown, drawn] = times[5];
        println!(
            "{query:?}: found {found:.1} ms, in the window {shown:.1} ms, drawn {drawn:.1} ms"
        );
    }
}

/// Writes a picture of every tab to the directory in QUILL_PICTURES, drawn by
/// Slint's software renderer.
#[test]
#[ignore = "for looking at, not a check"]
fn pictures() {
    let dir = std::path::PathBuf::from(std::env::var_os("QUILL_PICTURES").unwrap());
    let result = "I wanted to check in about the venue. We were hoping to confirm the booking by Friday, but the deposit invoice hasn’t arrived yet. Could you send it again when you get a chance?\n今日は良い天気ですね。会議は三時に始まります。";
    let source = "i wanted to check in about the venue. We was hoping too confirm the booking by friday but the deposit invoice still didnt arrive, could you send it again when you get a chance?";
    for dark in [false, true] {
        let save = |ui: &Workspace, name: &str| {
            ui.workspace.global::<super::Theme>().set_dark(dark);
            for (width, height) in [(960, 640), (720, 480)] {
                let image = picture(&ui.workspace, width, height);
                let appearance = if dark { "dark" } else { "light" };
                let name = format!("{name}-{appearance}-{width}.png");
                save_picture(&image, &dir.join(name));
            }
        };
        let ui = Workspace::on("write");
        save(&ui, "write-empty");
        ui.bridge().set_text(source.into());
        ui.started("rewrite");
        ui.stream_text(&result[..100]);
        save(&ui, "write-running");
        ui.done(result);
        save(&ui, "write");
        ui.tab(NAV + 2);
        ui.press(Key::Return);
        save(&ui, "write-menu");
        ui.press(Key::Escape);
        ui.started("rewrite");
        ui.fail_just_now();
        save(&ui, "write-error");

        let ui = Workspace::on("compare");
        save(&ui, "compare-empty");
        ui.bridge().set_text(source.into());
        ui.started("compare");
        save(&ui, "compare-running");
        ui.compared(&format!("{result}\n\n").repeat(4), result);
        wait(Duration::from_secs(1));
        save(&ui, "compare");
        ui.started("compare");
        ui.fail_just_now();
        save(&ui, "compare-error");

        let ui = Workspace::on("history");
        ui.found(Vec::new(), false, false);
        save(&ui, "history-empty");
        let entry = |id, when: &str, mode: &str, language: &str, preview: &str| HistoryRow {
            id,
            when: when.into(),
            mode: mode.into(),
            language: language.into(),
            preview: preview.into(),
            favorited: id == 4,
        };
        let first = "I wanted to check in about the venue. We were hoping to confirm the booking by Friday, but the deposit invoice hasn’t arrived yet.";
        let list = vec![
            entry(6, "Today, 14:32", "rewrite", "auto", first),
            entry(5, "Today, 11:08", "translate", "fr", "Bonjour Claire, voici le calendrier révisé pour les travaux du hall. Merci de me dire si cela vous convient."),
            entry(4, "Today, 09:47", "shorter", "auto", "The lift is out of service until Thursday. Please use the east stairs."),
            entry(3, "Yesterday, 17:20", "chain:fix_then_formal", "auto", "Thank you for your patience while we reviewed your application. We are pleased to invite you."),
            entry(2, "Yesterday, 10:55", "translate", "ja", "今日は良い天気ですね。会議は三時に始まります。資料は明日までに送ってください。よろしくお願いします。"),
            entry(1, "Mon 9 March, 16:12", "translate", "en", "The new booking system replaces three spreadsheets and one shared calendar."),
        ];
        ui.found(list.clone(), false, false);
        ui.opened_with(6, source, result);
        ui.apply(UiEvent::HistoryEntryUpdated {
            id: 6,
            favorited: true,
        });
        save(&ui, "history");
        ui.opened_with(
            6,
            &format!("{source} ").repeat(6),
            &format!("{result}\n\n").repeat(5),
        );
        ui.tab(LIST);
        save(&ui, "history-long");
        ui.tab(5);
        ui.press(Key::Return);
        save(&ui, "history-export");
        ui.press(Key::Escape);
        ui.bridge().set_query("100%_".into());
        ui.bridge().invoke_search();
        ui.found(Vec::new(), false, false);
        save(&ui, "history-no-match");
        ui.apply(UiEvent::HistoryFailed {
            message: "unable to open database file".into(),
        });
        save(&ui, "history-error");
        ui.found(list, false, false);
        ui.opened_with(6, source, result);
        ui.apply(UiEvent::Toast {
            kind: ToastKind::Success,
            message: "Exported to /Users/dana/Documents/quill-history.md".into(),
        });
        save(&ui, "history-toast");

        let ui = Workspace::on("tutor");
        save(&ui, "tutor-off");
        let ui = Workspace::with_config("tutor", config());
        ui.bridge().set_last_entry(1);
        save(&ui, "tutor-empty");
        ui.bridge().invoke_explain_last();
        save(&ui, "tutor-running");
        let why = "“We was” became “we were”, because the verb follows a plural subject.\n\n今日のヒント:短い文は読みやすいです。";
        ui.apply(UiEvent::TutorExplanation {
            entry_id: 1,
            text: why.into(),
        });
        ui.apply(UiEvent::TutorLesson {
            period: "daily".into(),
            text: format!("{why}\n\n").repeat(4),
        });
        save(&ui, "tutor");

        let ui = Workspace::on("voice");
        save(&ui, "voice-empty");
        ui.bridge().set_voice_on(true);
        ui.bridge().set_voice_style(
            "Short, direct sentences. British spelling.\n短い文が好きです。".into(),
        );
        ui.bridge().set_voice_avoid("leverage, circle back".into());
        ui.look();
        ui.bridge().invoke_save_voice();
        ui.answered(Form::Voice, None);
        save(&ui, "voice");

        let ui = Workspace::with_config("settings", config());
        save(&ui, "settings");
        ui.bridge().set_model("日本語モデル".into());
        ui.bridge().set_shortcut("Ctrl+Alt+Q".into());
        ui.bridge().invoke_save_settings();
        ui.answered(Form::Settings, None);
        save(&ui, "settings-saved");
        ui.apply(UiEvent::Ready);
        save(&ui, "settings-ready");
        ui.choose_provider("generic");
        ui.bridge().set_server("localhost".into());
        ui.bridge().set_shortcut("A".into());
        ui.bridge().invoke_save_settings();
        settle();
        save(&ui, "settings-problems");
        ui.choose_provider("ollama");
        ui.tab(NAV + 6);
        save(&ui, "settings-ollama");
    }
}
