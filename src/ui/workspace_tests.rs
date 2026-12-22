//! The workspace as a user meets it, like `overlay_tests` for the card.

use std::time::Duration;

use slint::platform::Key;
use slint::{ComponentHandle, Model, ModelRc, SharedString};

use super::headless::*;
use super::overlay_tests::Ui;
use super::{AppBridge, CardPhase, Choice, WorkspaceBridge};
use crate::state::{Source, ToastKind, UiCommand, UiEvent};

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
        let mut ui = Self(Ui::new());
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
            assert_eq!(at, 0, "stop {} looks like stop {at}", seen.len());
            return seen.len();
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
    }
}
