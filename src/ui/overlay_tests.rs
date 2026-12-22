//! The floating card as a user meets it: engine events go in, keys and the
//! wheel act on it, and commands to the engine come out.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::platform::Key;
use slint::ComponentHandle;
use tokio::sync::mpsc;

use super::bridge::{self, SharedCard};
use super::headless::*;
use super::{AppBridge, CardBridge, CardPhase, OverlayWindow, WorkspaceWindow};
use crate::core::config::Config;
use crate::core::modes::load_modes;
use crate::state::{AppState, Suggestion, ToastKind, UiCommand, UiEvent};

pub(super) struct Ui {
    pub(super) overlay: OverlayWindow,
    pub(super) workspace: WorkspaceWindow,
    card: SharedCard,
    state: Arc<Mutex<AppState>>,
    commands: mpsc::UnboundedReceiver<UiCommand>,
}

impl Ui {
    pub(super) fn new() -> Self {
        Self::with_config(Config::default())
    }

    pub(super) fn with_config(config: Config) -> Self {
        init();
        let workspace = WorkspaceWindow::new().unwrap();
        let overlay = super::overlay_window::build().unwrap();
        let (modes, chains) = load_modes(&config);
        let card = bridge::seed_bridge(&workspace, &overlay, &config, &modes, &chains);
        let state = Arc::new(Mutex::new(AppState::new()));
        let (tx, commands) = mpsc::unbounded_channel();
        bridge::install_command_forwarder(
            &workspace,
            &overlay,
            card.clone(),
            state.clone(),
            tx,
            &config,
        );
        Self {
            overlay,
            workspace,
            card,
            state,
            commands,
        }
    }

    fn with_capture(text: &str) -> Self {
        let ui = Self::new();
        ui.capture(text);
        ui
    }

    fn with_result(text: &str) -> Self {
        let ui = Self::with_capture("the original");
        ui.start();
        ui.done(text);
        ui
    }

    pub(super) fn apply(&self, event: UiEvent) {
        bridge::apply_event_on_ui_thread(&self.workspace, &self.overlay, &self.card, event);
        settle();
    }

    pub(super) fn capture(&self, text: &str) {
        self.apply(UiEvent::ShowOverlay {
            text: text.into(),
            context: Default::default(),
            suggestion: Some(Suggestion {
                mode_id: "rewrite".into(),
            }),
            anchor_rect: None,
        });
    }

    pub(super) fn start(&self) {
        self.apply(UiEvent::StreamStart {
            mode: "rewrite".into(),
            language: "auto".into(),
            in_workspace: false,
        });
    }

    /// The answer arrives, and the user has had time to see it.
    pub(super) fn done(&self, text: &str) {
        self.done_just_now(text);
        wait(Duration::from_millis(400));
    }

    pub(super) fn done_just_now(&self, text: &str) {
        self.apply(UiEvent::StreamDone {
            full_text: text.into(),
            entry_id: None,
        });
    }

    pub(super) fn fail_just_now(&self) {
        self.apply(UiEvent::StreamError {
            message: "lost".into(),
        });
    }

    fn info(&self, message: &str) {
        self.apply(UiEvent::Toast {
            kind: ToastKind::Info,
            message: message.into(),
        });
    }

    fn press(&self, key: impl Into<slint::SharedString>) {
        press(&self.overlay, key);
    }

    fn command(&self, key: impl Into<slint::SharedString>) {
        press_command(&self.overlay, key);
    }

    pub(super) fn next_command(&mut self) -> UiCommand {
        self.commands.try_recv().expect("a command was sent")
    }

    /// What the event pump does with streamed text.
    pub(super) fn stream_text(&self, text: &str) {
        bridge::show_stream_text(&self.workspace, &self.overlay, text.into());
        settle();
    }

    pub(super) fn all_commands(&mut self) -> Vec<UiCommand> {
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }

    /// The commands sent since the last call, as text.
    pub(super) fn sent(&mut self) -> Vec<String> {
        let text = |command| match command {
            UiCommand::ExecuteMode { mode, language, .. } => format!("{mode} {language}"),
            UiCommand::ExecuteChain { chain_id, .. } => format!("chain {chain_id}"),
            other => format!("{other:?}"),
        };
        self.all_commands().into_iter().map(text).collect()
    }

    fn shown(&self) -> String {
        self.overlay.get_shown_text().into()
    }

    fn bridge(&self) -> CardBridge<'_> {
        self.overlay.global::<CardBridge>()
    }
}

fn lines(n: usize) -> String {
    (1..=n)
        .map(|i| format!("Line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

// ── The text ────────────────────────────────────────────────────────────────

#[test]
fn a_new_capture_is_shown_after_the_text_was_edited() {
    let ui = Ui::new();
    ui.capture("");
    ui.press("x");
    assert_eq!(ui.shown(), "x");
    ui.capture("the second capture");
    assert_eq!(ui.shown(), "the second capture");
}

/// The first picture of a window also builds its text field, whose own text is
/// empty.
#[test]
fn the_first_capture_after_the_start_survives_the_first_picture() {
    let mut ui = Ui::new();
    ui.apply(UiEvent::ShowOverlay {
        text: "captured".into(),
        context: Default::default(),
        suggestion: None,
        anchor_rect: None,
    });
    let first = picture(&ui.overlay, 460, 212).as_bytes().to_vec();
    assert_eq!(ui.shown(), "captured");
    assert_eq!(
        ui.overlay.global::<AppBridge>().get_selected_text(),
        "captured"
    );
    ui.capture("captured");
    assert!(
        picture(&ui.overlay, 460, 212).as_bytes() == first,
        "it was not drawn"
    );
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["rewrite auto"]);
    assert_eq!(ui.state.lock().unwrap().selected_text, "captured");
}

#[test]
fn the_engine_gets_the_edited_text() {
    let mut ui = Ui::with_capture("");
    ui.press("H");
    ui.press("i");
    ui.press(Key::Return);
    ui.command(Key::Return);
    assert_eq!(ui.sent(), ["rewrite auto"]);
    assert_eq!(ui.state.lock().unwrap().selected_text, "Hi\n");
}

#[test]
fn the_result_takes_the_place_of_the_text() {
    let ui = Ui::with_capture("the original");
    assert_eq!(ui.shown(), "the original");
    ui.start();
    assert_eq!(ui.shown(), "");
    ui.stream_text("The re");
    assert_eq!(ui.shown(), "The re");
    ui.done("The result");
    assert_eq!(ui.shown(), "The result");
    ui.start();
    ui.apply(UiEvent::StreamError {
        message: "lost".into(),
    });
    assert_eq!(ui.shown(), "the original");
}

// ── Keyboard ────────────────────────────────────────────────────────────────

#[test]
fn enter_alone_goes_from_the_text_to_the_replacement() {
    let mut ui = Ui::with_capture("text");
    assert_eq!(ui.overlay.get_main_label(), "Rewrite");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["rewrite auto"]);

    ui.start();
    assert_eq!(ui.overlay.get_main_label(), "Stop");
    ui.done("result");
    assert_eq!(ui.overlay.get_main_label(), "Replace");
    ui.press(Key::Return);
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["ConfirmReplace"], "once, however often pressed");
}

#[test]
fn escape_stops_a_run_and_closes_otherwise() {
    let mut ui = Ui::with_capture("text");
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["Dismiss"]);

    ui.start();
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["CancelStream"]);
    ui.apply(UiEvent::StreamCancelled);
    assert_eq!(ui.bridge().get_status(), "Stopped");
    assert_eq!(ui.shown(), "text");

    ui.start();
    ui.done("result");
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["Dismiss"]);
}

/// Stop and Replace are the same button, and Escape cancels or closes. A press
/// that was meant for the running answer must not act on the finished one.
#[test]
fn a_press_meant_as_stop_does_nothing_when_the_answer_was_faster() {
    let mut ui = Ui::with_capture("text");
    let press_all = |ui: &Ui| {
        ui.press(Key::Return);
        ui.command(Key::Return);
        ui.press(Key::Escape);
        let (x, y) = (400.0, ui.overlay.get_card_height() - 30.0);
        drag(&ui.overlay, (x, y), (x, y));
    };
    ui.start();
    ui.done_just_now("result");
    press_all(&ui);
    assert!(ui.sent().is_empty(), "nothing is pasted, nothing closes");
    assert_eq!(ui.overlay.get_main_label(), "Replace", "it looks as usual");
    wait(Duration::from_millis(400));
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["ConfirmReplace"]);

    ui.start();
    ui.fail_just_now();
    press_all(&ui);
    assert!(ui.sent().is_empty(), "nothing runs again, nothing closes");
    wait(Duration::from_millis(400));
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["Dismiss"]);
}

#[test]
fn stopping_a_run_and_closing_the_card_needs_no_pause() {
    let mut ui = Ui::with_capture("text");
    ui.start();
    ui.press(Key::Escape);
    ui.apply(UiEvent::StreamCancelled);
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), ["CancelStream", "Dismiss"]);
    ui.start();
    ui.done_just_now("result");
    ui.capture("the next text");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["rewrite auto"], "a new capture works at once");
}

#[test]
fn the_ring_around_the_text_is_for_the_keyboard_only() {
    let ui = Ui::with_result("result");
    let tab_to_text = |ui: &Ui| {
        (0..8).any(|_| {
            ui.press(Key::Tab);
            ui.overlay.get_reader_ring()
        })
    };
    assert!(tab_to_text(&ui), "Tab reaches the text");
    ui.press(Key::Tab);
    assert!(!ui.overlay.get_reader_ring());
    ui.press(Key::Tab);
    drag(&ui.overlay, (30.0, 60.0), (30.0, 60.0));
    assert!(!ui.overlay.get_reader_ring(), "clicked, not tabbed to");
    assert!(tab_to_text(&ui), "and again with Tab");
}

#[test]
fn a_language_change_leaves_a_working_action() {
    let mut ui = Ui::new();
    let language = |ui: &Ui, code: &str| ui.apply(UiEvent::LanguageChanged { code: code.into() });
    let choose = |ui: &Ui, id: &str| ui.bridge().invoke_select(id.into());
    language(&ui, "de");
    ui.capture("text");
    choose(&ui, "translate:de");
    language(&ui, "ja");
    assert_eq!(ui.overlay.get_main_label(), "Translate to Japanese");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["translate ja"]);

    // Try again repeats what the user sees, not something else.
    ui.apply(UiEvent::StreamStart {
        mode: "translate".into(),
        language: "ja".into(),
        in_workspace: false,
    });
    ui.done("result");
    language(&ui, "auto");
    assert_eq!(ui.bridge().get_action_label(), "Translate to Japanese");
    assert!(ui.bridge().get_action_row() >= 0);
    ui.command("r");
    assert_eq!(ui.sent(), ["translate ja"]);

    ui.capture("the next text");
    let rows = slint::Model::row_count(&ui.bridge().get_actions());
    assert_eq!(rows, 11, "the old language is gone");
}

#[test]
fn an_action_that_does_not_exist_is_reported() {
    let mut ui = Ui::with_capture("text");
    ui.bridge().invoke_run("translate:xx".into());
    settle();
    assert!(ui.sent().is_empty());
    assert!(ui.bridge().get_notice().title.contains("Choose"));
}

#[test]
fn command_r_tries_again_after_a_result_or_an_error() {
    let mut ui = Ui::with_result("result");
    ui.command("r");
    assert_eq!(ui.sent(), ["rewrite auto"]);

    ui.start();
    ui.command("r");
    assert!(ui.sent().is_empty(), "already running");

    ui.fail_just_now();
    wait(Duration::from_millis(400));
    assert_eq!(ui.overlay.get_main_label(), "Try again");
    ui.command("r");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["rewrite auto", "rewrite auto"]);
}

#[test]
fn command_c_copies_the_result_or_the_selected_text() {
    let ui = Ui::with_result("The first line\nThe second");
    ui.command("c");
    assert_eq!(clipboard(), "The first line\nThe second");
    assert_eq!(ui.bridge().get_status(), "Copied");
    wait(Duration::from_secs(3));
    assert_eq!(ui.bridge().get_status(), "");

    drag(&ui.overlay, (16.0, 60.0), (440.0, 60.0));
    ui.command("c");
    assert_eq!(clipboard(), "The first line");
    // Moving on with Tab ends the selection.
    ui.press(Key::Tab);
    ui.command("c");
    assert_eq!(clipboard(), "The first line\nThe second");
}

#[test]
fn copy_gives_the_result_while_the_original_is_shown() {
    let ui = Ui::with_result("result");
    // Backwards from the main button: Copy, Try again, …, Show original.
    for _ in 0..8 {
        ui.press(Key::Backtab);
        if ui.overlay.get_original_focused() {
            break;
        }
    }
    ui.press(Key::Space);
    assert_eq!(ui.shown(), "the original");
    ui.command("c");
    assert_eq!(clipboard(), "result");
    ui.press(Key::Space);
    assert_eq!(ui.shown(), "result");
}

#[test]
fn every_action_can_be_chosen_with_the_keyboard() {
    let mut ui = Ui::with_capture("text");
    ui.command("k");
    assert!(ui.overlay.get_menu_shown());
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    assert!(!ui.overlay.get_menu_shown());
    assert_eq!(ui.sent(), ["translate en"]);
    assert_eq!(ui.overlay.get_main_label(), "Translate to English");
    assert!(ui.overlay.get_main_focused());

    // The last row is not an action.
    let asked = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let tab = asked.clone();
    ui.bridge()
        .on_open_workspace(move |t| *tab.borrow_mut() = t.into());
    ui.command("k");
    ui.press(Key::End);
    ui.press(Key::Return);
    assert_eq!(*asked.borrow(), "write");
    assert!(ui.sent().is_empty());

    ui.command("k");
    ui.press(Key::End);
    ui.press(Key::UpArrow);
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["chain rewrite_then_shorter"]);

    ui.command("k");
    ui.press(Key::Escape);
    assert!(!ui.overlay.get_menu_shown());
    assert!(ui.sent().is_empty(), "Esc closed only the menu");
}

#[test]
fn without_a_text_there_is_nothing_to_run() {
    let mut ui = Ui::with_result("an earlier result");
    assert!(ui.overlay.get_main_focused());
    ui.capture("");
    assert!(!ui.overlay.get_main_focused(), "the text field has it");
    ui.command(Key::Return);
    ui.command("k");
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    assert!(ui.sent().is_empty());
    assert_eq!(
        ui.overlay.get_main_label(),
        "Translate to English",
        "the choice is kept"
    );
    ui.press("a");
    ui.command(Key::Return);
    assert_eq!(ui.sent(), ["translate en"]);
}

#[test]
fn advice_is_copied_and_never_replaces_the_text() {
    let mut ui = Ui::with_capture("text");
    ui.apply(UiEvent::StreamStart {
        mode: "coach".into(),
        language: "auto".into(),
        in_workspace: false,
    });
    ui.done("Lead with the request.");
    assert_eq!(ui.overlay.get_main_label(), "Copy");
    ui.press(Key::Return);
    assert_eq!(clipboard(), "Lead with the request.");
    assert!(ui.sent().is_empty());
}

// ── Messages ────────────────────────────────────────────────────────────────

#[test]
fn an_error_stays_until_it_is_dismissed_and_an_info_fades() {
    let ui = Ui::with_capture("text");
    ui.apply(UiEvent::Error {
        message: "no permission".into(),
    });
    let height = ui.overlay.get_card_height();
    wait(Duration::from_secs(3600));
    assert!(ui.bridge().get_notice().visible);
    ui.bridge().invoke_dismiss_notice();
    settle();
    assert!(!ui.bridge().get_notice().visible);
    assert!(
        ui.overlay.get_card_height() < height,
        "it had its own space"
    );

    ui.apply(UiEvent::Toast {
        kind: ToastKind::Info,
        message: "new clipboard text".into(),
    });
    assert!(ui.bridge().get_notice().visible);
    wait(Duration::from_secs(10));
    assert!(!ui.bridge().get_notice().visible);
}

#[test]
fn every_fading_message_gets_its_full_time() {
    let ui = Ui::with_capture("text");
    for message in ["one", "two", "two"] {
        ui.info(message);
        wait(Duration::from_millis(4500));
        assert!(ui.bridge().get_notice().visible, "{message}");
    }
    wait(Duration::from_millis(2000));
    assert!(!ui.bridge().get_notice().visible);
    wait(Duration::from_secs(60));
    ui.info("later");
    assert!(ui.bridge().get_notice().visible);
}

#[test]
fn a_long_message_wraps() {
    let ui = Ui::with_capture("text");
    let height_for = |message: &str| {
        ui.apply(UiEvent::Error {
            message: message.into(),
        });
        ui.overlay.get_card_height()
    };
    let one_line = height_for("short");
    let more = height_for(&"a longer message ".repeat(6));
    assert!(more > one_line + 15.0, "{one_line} {more}");
}

#[test]
fn a_failed_replace_brings_the_result_back() {
    let mut ui = Ui::with_result("result");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["ConfirmReplace"]);
    ui.apply(UiEvent::DismissOverlay);
    ui.apply(UiEvent::ReplaceFailed {
        result: "result".into(),
        message: "the app has quit".into(),
    });
    assert_eq!(ui.bridge().get_phase(), CardPhase::Finished);
    assert_eq!(ui.shown(), "result");
    assert_eq!(ui.bridge().get_notice().detail, "The app has quit");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["ConfirmReplace"]);
}

// ── Size and scrolling ──────────────────────────────────────────────────────

#[test]
fn a_long_answer_scrolls_inside_a_card_of_limited_height() {
    let ui = Ui::with_capture("text");
    let short = ui.overlay.get_card_height();
    ui.start();
    ui.done(&lines(200));
    assert_eq!(ui.overlay.get_card_height(), 560.0);
    let hidden = 200.0 * 24.0 - (560.0 - 116.0);
    assert!((ui.overlay.get_scroll_range() - hidden).abs() < 2.0);
    ui.capture("text");
    assert_eq!(ui.overlay.get_card_height(), short);
    assert_eq!(ui.overlay.get_scroll_position(), 0.0);
}

#[test]
fn the_window_is_resized_at_most_four_times_for_the_longest_answer() {
    let ui = Ui::with_capture("text");
    ui.start();
    let mut heights = vec![ui.overlay.get_card_height()];
    for n in 1..200 {
        ui.stream_text(&lines(n));
        heights.push(ui.overlay.get_card_height());
    }
    ui.done(&lines(200));
    heights.push(ui.overlay.get_card_height());
    heights.dedup();
    assert!(heights.is_sorted(), "{heights:?}");
    assert!(heights.len() <= 5, "{heights:?}");
}

#[test]
fn the_card_follows_the_text_until_the_user_scrolls_up() {
    let ui = Ui::with_capture("text");
    let at_end = || (ui.overlay.get_scroll_range() - ui.overlay.get_scroll_position()).abs() < 1.0;
    ui.start();
    ui.stream_text(&lines(50));
    assert!(ui.overlay.get_scroll_range() > 0.0);
    assert!(at_end());

    scroll(&ui.overlay, 200.0, 200.0, 100.0);
    assert!(!at_end());
    let position = ui.overlay.get_scroll_position();
    ui.stream_text(&lines(80));
    assert_eq!(ui.overlay.get_scroll_position(), position);

    scroll(&ui.overlay, 200.0, 200.0, -10_000.0);
    ui.stream_text(&lines(90));
    assert!(at_end(), "following again");

    ui.press(Key::PageUp);
    assert!(!at_end(), "the keyboard scrolls too");
}

#[test]
fn reading_text_has_24px_lines() {
    let ui = Ui::with_capture(&lines(10));
    assert_eq!(ui.overlay.get_card_height(), 116.0 + 240.0);
    ui.capture(&["今日は良い天気です。"; 10].join("\n"));
    assert_eq!(ui.overlay.get_card_height(), 116.0 + 240.0);
}

// ── Looks ───────────────────────────────────────────────────────────────────

/// A missing glyph looks the same for every character. Only macOS is sure to
/// have fonts for these.
#[cfg(target_os = "macos")]
#[test]
fn characters_of_other_scripts_are_drawn() {
    let ui = Ui::new();
    let picture_of = |text: &str| {
        ui.capture(text);
        picture(&ui.overlay, 460, 212).as_bytes().to_vec()
    };
    for (script, a, b) in [
        ("kana", "あ", "の"),
        ("kanji", "語", "気"),
        ("Simplified Chinese", "确", "认"),
        ("Traditional Chinese", "體", "灣"),
        ("Hangul", "한", "글"),
    ] {
        assert!(picture_of(a) != picture_of(b), "no glyphs for {script}");
    }
}

/// Contrast of two colours, as WCAG defines it.
fn contrast(a: slint::Color, b: slint::Color) -> f64 {
    let luminance = |c: slint::Color| {
        let linear = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn every_pair_of_colours_is_legible_in_both_appearances() {
    let ui = Ui::new();
    let t = ui.overlay.global::<super::Theme>();
    // The numbers are those of the design: light, then dark.
    for (dark, column) in [(false, 0), (true, 1)] {
        t.set_dark(dark);
        for (name, front, back, expected) in [
            ("text", t.get_text(), t.get_window(), [15.97, 13.82]),
            ("inset", t.get_text(), t.get_inset(), [14.40, 12.27]),
            ("selected", t.get_text(), t.get_selection(), [13.55, 9.46]),
            (
                "secondary",
                t.get_text_secondary(),
                t.get_window(),
                [6.96, 7.92],
            ),
            (
                "secondary on inset",
                t.get_text_secondary(),
                t.get_inset(),
                [6.27, 7.03],
            ),
            ("button", t.get_on_amber(), t.get_amber(), [8.72, 8.72]),
            ("added", t.get_added(), t.get_added_tint(), [7.13, 8.73]),
            (
                "removed",
                t.get_removed(),
                t.get_removed_tint(),
                [6.64, 7.81],
            ),
            ("error", t.get_error(), t.get_error_tint(), [6.48, 7.58]),
            (
                "text on error",
                t.get_text(),
                t.get_error_tint(),
                [13.84, 11.75],
            ),
            ("mark", t.get_mark(), t.get_window(), [5.10, 8.27]),
            (
                "mark on selected",
                t.get_mark(),
                t.get_selection(),
                [4.32, 5.66],
            ),
            ("edge", t.get_edge(), t.get_window(), [4.05, 4.18]),
        ] {
            let measured = contrast(front, back);
            assert!(
                (measured - expected[column]).abs() < 0.02,
                "{name}, dark {dark}: {measured:.2}"
            );
        }
    }
}

/// Writes a picture of every state to the directory in QUILL_PICTURES.
#[test]
#[ignore = "for looking at, not a check"]
fn pictures() {
    let dir = std::path::PathBuf::from(std::env::var_os("QUILL_PICTURES").unwrap());
    let source = "i wanted to check in about the venue. We was hoping too confirm the booking by friday but the deposit invoice still didnt arrive, could you send it again when you get a chance?";
    let result = "I wanted to check in about the venue. We were hoping to confirm the booking by Friday, but the deposit invoice hasn’t arrived yet. Could you send it again when you get a chance?";
    for dark in [false, true] {
        let ui = Ui::new();
        ui.overlay.global::<super::Theme>().set_dark(dark);
        let save = |name: &str| {
            settle();
            let height = ui.overlay.get_window_height().round() as u32;
            let image = picture(&ui.overlay, 460, height);
            let name = format!("{name}-{}.png", if dark { "dark" } else { "light" });
            save_picture(&image, &dir.join(name));
        };
        ui.apply(UiEvent::ShowOverlay {
            text: source.into(),
            context: crate::platform::context::AppContext {
                app: "mail".into(),
                ..Default::default()
            },
            suggestion: None,
            anchor_rect: None,
        });
        save("ready");
        ui.apply(UiEvent::Error {
            message: "System Settings > Privacy & Security > Accessibility: turn on Quill, so that it can read and replace text".into(),
        });
        save("permission");
        ui.start();
        ui.stream_text(&result[..102]);
        save("streaming");
        ui.done(result);
        save("finished");
        ui.command("k");
        save("menu");
        ui.press(Key::Escape);
        ui.apply(UiEvent::ReplaceFailed {
            result: result.into(),
            message: "the app you were using has quit".into(),
        });
        save("replace-failed");
        ui.start();
        ui.apply(UiEvent::StreamError {
            message: "The answer was cut off: the connection was lost.".into(),
        });
        save("error");
        ui.start();
        ui.done(&format!("{result}\n\n").repeat(8));
        save("long");
        // As on Windows and Linux, where the window is a plain rectangle.
        ui.bridge().set_see_through(false);
        ui.command("k");
        save("rectangle-menu");
        ui.press(Key::Escape);
        ui.bridge().set_see_through(true);
        ui.capture("");
        save("empty");
        ui.capture("今日は良い天気ですね。会議は三時に始まります。\n我们希望在星期五之前确认预订,但押金发票还没有到。\n오늘은 날씨가 좋네요. Mixed Latin 日本語 text.");
        save("cjk");
    }
}
