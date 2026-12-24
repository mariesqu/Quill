//! What the floating card shows. Plain data, so it can be tested without a
//! window; `bridge` copies it to Slint after every change.

use std::collections::HashMap;

use crate::core::config::PinnedTranslate;
use crate::core::modes::{chains_list, modes_list, ChainConfig, ModeConfig};
use crate::platform::permission::SettingsPage;
use crate::platform::traits::ScreenRect;
use crate::state::{Source, ToastKind, UiCommand, UiEvent};
use crate::ui::review::Review;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The captured text, editable. Nothing runs until the user asks.
    Ready,
    Streaming,
    Finished,
    /// The captured text again, below the reason.
    Error,
}

/// One entry of the action menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    /// Unique in the menu.
    pub key: String,
    pub label: String,
    pub is_chain: bool,
    id: String,
    /// The language to write in, when it is not the one of the picker.
    language: Option<String>,
}

impl Action {
    fn mode(id: &str, label: String) -> Self {
        Self {
            key: format!("mode:{id}"),
            label,
            is_chain: false,
            id: id.into(),
            language: None,
        }
    }

    fn translate(code: &str) -> Self {
        Self {
            key: format!("translate:{code}"),
            label: format!("Translate to {}", language_name(code)),
            is_chain: false,
            id: "translate".into(),
            language: Some(code.into()),
        }
    }

    /// Whether the engine's `StreamStart` is a run of this action.
    fn is_run_of(&self, mode: &str, language: &str) -> bool {
        if self.is_chain {
            mode.strip_prefix("chain:") == Some(&self.id)
        } else {
            mode == self.id && self.language.as_deref().is_none_or(|l| l == language)
        }
    }

    fn command(&self, picked_language: &str, source: Source) -> UiCommand {
        let language = self.language.as_deref().unwrap_or(picked_language).into();
        if self.is_chain {
            UiCommand::ExecuteChain {
                chain_id: self.id.clone(),
                language,
                source,
            }
        } else {
            UiCommand::ExecuteMode {
                mode: self.id.clone(),
                language,
                source,
            }
        }
    }
}

/// A message inside the card.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub kind: ToastKind,
    pub title: String,
    pub detail: String,
    /// Where the user can solve it. The notice has a button for that.
    pub page: Option<SettingsPage>,
}

impl Notice {
    /// Only these may go away by themselves.
    pub fn fades(&self) -> bool {
        matches!(self.kind, ToastKind::Info | ToastKind::Success)
    }
}

#[derive(Debug)]
pub struct Card {
    modes: HashMap<String, ModeConfig>,
    chains: HashMap<String, ChainConfig>,
    pinned: PinnedTranslate,
    language: String,
    pub actions: Vec<Action>,
    /// `key` and `label` of the action to run, or the one that ran.
    pub action: (String, String),
    pub phase: Phase,
    /// One or two words next to the action name.
    pub status: String,
    pub notice: Option<Notice>,
    /// Counts the notices, so that one with the same text is still a new one.
    pub notice_id: i32,
    /// A run has only just ended. The main button and Escape did something
    /// else until then, so a press now was probably meant for that.
    pub settling: bool,
    /// The app the text came from.
    pub app: String,
    /// A Replace is on its way, so a second click must not paste again.
    replacing: bool,
    /// The run belongs to the workspace, and so do its events.
    in_workspace: bool,
    /// The text as it is in the other app.
    captured: String,
    /// The result of Fix Grammar next to its original.
    pub review: Option<Review>,
    pub place: Placement,
}

const FIRST_ACTION: &str = "rewrite";
/// Longer error messages go below a short title.
const TITLE_CHARS: usize = 120;
/// The rest of an even longer one is left out: some providers answer with a
/// whole web page.
const DETAIL_CHARS: usize = 400;

impl Card {
    pub fn new(
        modes: &HashMap<String, ModeConfig>,
        chains: &HashMap<String, ChainConfig>,
        pinned: &PinnedTranslate,
        language: &str,
    ) -> Self {
        let mut card = Self {
            modes: modes.clone(),
            chains: chains.clone(),
            pinned: pinned.clone(),
            language: language.into(),
            actions: Vec::new(),
            action: Default::default(),
            phase: Phase::Ready,
            status: String::new(),
            notice: None,
            notice_id: 0,
            settling: false,
            app: String::new(),
            replacing: false,
            in_workspace: false,
            captured: String::new(),
            review: None,
            place: Placement::default(),
        };
        card.list_actions();
        card.select_mode(FIRST_ACTION);
        card
    }

    /// Every mode, with the translations by language instead of the plain
    /// "Translate", then every chain.
    fn list_actions(&mut self) {
        let mut languages: Vec<&str> = Vec::new();
        for code in [&self.pinned.a, &self.pinned.b, &self.language] {
            if !code.is_empty() && code != "auto" && !languages.contains(&code.as_str()) {
                languages.push(code);
            }
        }
        let mut actions = Vec::new();
        for mode in modes_list(&self.modes) {
            if mode.id == "translate" && !languages.is_empty() {
                actions.extend(languages.iter().map(|code| Action::translate(code)));
            } else {
                actions.push(Action::mode(&mode.id, mode.label));
            }
        }
        // Coach gives advice instead of a text, so it follows the others.
        if let Some(i) = actions.iter().position(|a| a.id == "coach") {
            let coach = actions.remove(i);
            let is_built_in = |a: &Action| {
                ["shorter", "formal", "fix_grammar", "expand", "translate"].contains(&a.id.as_str())
            };
            let after = actions.iter().rposition(is_built_in);
            actions.insert(after.map_or(i, |last| last + 1), coach);
        }
        actions.extend(chains_list(&self.chains).into_iter().map(|c| Action {
            key: format!("chain:{}", c.id),
            label: c.label,
            is_chain: true,
            id: c.id,
            language: None,
        }));
        // The result on screen came from this action, and Try again must
        // repeat it, even if it is no longer offered for the next text.
        if let Some(row) = self.action_row().filter(|_| self.phase != Phase::Ready) {
            let current = self.actions[row].clone();
            if !actions.contains(&current) {
                actions.insert(row.min(actions.len()), current);
            }
        }
        self.actions = actions;
        // Without a run there is nothing to repeat, so choose the closest one.
        if self.action_row().is_none() && self.phase == Phase::Ready {
            let translate = format!("translate:{}", self.language);
            if self.action.0.starts_with("translate:") {
                self.select_mode("translate");
                self.select(&translate);
            } else {
                self.select_mode(FIRST_ACTION);
            }
        }
    }

    fn set_action(&mut self, action: &Action) {
        self.action = (action.key.clone(), action.label.clone());
    }

    /// Select the first action that runs `mode`.
    fn select_mode(&mut self, mode: &str) {
        let found = self.actions.iter().find(|a| a.id == mode && !a.is_chain);
        if let Some(action) = found.or(self.actions.first()).cloned() {
            self.set_action(&action);
        }
    }

    /// Row of the current action.
    pub fn action_row(&self) -> Option<usize> {
        self.actions.iter().position(|a| a.key == self.action.0)
    }

    /// Make the action with `key` the current one, without running it.
    pub fn select(&mut self, key: &str) {
        if let Some(action) = self.actions.iter().find(|a| a.key == key).cloned() {
            self.set_action(&action);
        }
    }

    /// The command that runs the action with `key`, which becomes the
    /// current one. Says so if there is no such action.
    pub fn run(&mut self, key: &str) -> Option<UiCommand> {
        let Some(action) = self.actions.iter().find(|a| a.key == key).cloned() else {
            self.notify(ToastKind::Warning, "Choose an action from the list first.");
            return None;
        };
        self.set_action(&action);
        Some(action.command(&self.language, Source::Card))
    }

    /// The command that runs the action with `key` on a text of the workspace.
    /// The card itself does not change.
    pub fn command_for(&self, key: &str, text: String) -> Option<UiCommand> {
        let action = self.actions.iter().find(|a| a.key == key)?;
        Some(action.command(&self.language, Source::Workspace { text }))
    }

    /// What to call a finished run of `mode` in `language`.
    pub fn name_of(&self, mode: &str, language: &str) -> String {
        if mode == "translate" && !["", "auto"].contains(&language) {
            return Action::translate(language).label;
        }
        let run = self.actions.iter().find(|a| a.is_run_of(mode, language));
        run.map_or_else(
            || capitalised(&mode.trim_start_matches("chain:").replace('_', " ")),
            |a| a.label.clone(),
        )
    }

    /// What the main button of a finished run does, once per result.
    pub fn start_replace(&mut self) -> Option<UiCommand> {
        if self.phase != Phase::Finished || std::mem::replace(&mut self.replacing, true) {
            return None;
        }
        Some(if self.keeps_the_text() {
            UiCommand::Dismiss
        } else {
            UiCommand::ConfirmReplace {
                chosen: self.review.as_ref().map(Review::text),
            }
        })
    }

    /// Compare the result of a finished run. Only of a correction: every other
    /// action writes a new text, where marks say nothing.
    pub fn compare(&mut self, original: &str, result: &str) {
        let is_correction = self.action.0 == "mode:fix_grammar";
        self.review = is_correction
            .then(|| Review::new(original, result))
            .flatten();
    }

    /// No change is left, and the other app has this text already.
    fn keeps_the_text(&self) -> bool {
        let is_kept = |r: &Review| r.accepted() == 0 && r.text() == self.captured;
        self.review.as_ref().is_some_and(is_kept)
    }

    fn accepted_and_total(&self) -> Option<(usize, usize)> {
        self.review.as_ref().map(|r| (r.accepted(), r.total()))
    }

    /// The name of the main button of a finished run.
    pub fn main_label(&self) -> String {
        match self.accepted_and_total() {
            _ if self.is_advice() => "Copy".into(),
            _ if self.keeps_the_text() => "Keep my text".into(),
            None | Some((0, _)) => "Replace".into(),
            Some((accepted, total)) if accepted == total => "Accept all and replace".into(),
            Some((accepted, _)) => format!("Accept {accepted} and replace"),
        }
    }

    /// How many changes there are, and the same for less room.
    pub fn change_count(&self) -> [String; 2] {
        let text = match self.accepted_and_total() {
            None => String::new(),
            Some((_, 0)) => "No changes".into(),
            Some((1, 1)) => "1 change".into(),
            Some((accepted, total)) if accepted == total => format!("{total} changes"),
            Some((accepted, total)) => {
                let short = format!("{accepted} of {total}");
                let unit = if total == 1 { "change" } else { "changes" };
                return [format!("{short} {unit}"), short];
            }
        };
        [text.clone(), text]
    }

    /// Advice is to be read, not pasted over the text it is about.
    pub fn is_advice(&self) -> bool {
        self.action.0 == "mode:coach"
    }

    /// Follow what the engine reports. Returns whether the card changed.
    pub fn apply(&mut self, event: &UiEvent) -> bool {
        match event {
            UiEvent::StreamStart { in_workspace, .. } => {
                self.in_workspace = *in_workspace;
                self.review = None;
            }
            UiEvent::ShowOverlay { text, .. } => {
                self.in_workspace = false;
                self.review = None;
                self.captured = text.clone();
            }
            _ => {}
        }
        match event {
            // Quill does one thing at a time, so the card is closed for it.
            UiEvent::StreamStart { .. } if self.in_workspace => {
                self.phase = Phase::Ready;
                self.status.clear();
                self.notice = None;
            }
            UiEvent::ChainProgress { .. }
            | UiEvent::StreamDone { .. }
            | UiEvent::StreamError { .. }
            | UiEvent::StreamCancelled
                if self.in_workspace =>
            {
                return false;
            }
            UiEvent::ShowOverlay {
                context,
                suggestion,
                ..
            } => {
                self.phase = Phase::Ready;
                self.settling = false;
                self.status.clear();
                self.notice = None;
                self.replacing = false;
                self.list_actions();
                self.app = app_name(&context.app);
                self.select_mode(suggestion.as_ref().map_or(FIRST_ACTION, |s| &s.mode_id));
            }
            UiEvent::DismissOverlay => {
                self.status.clear();
                self.notice = None;
                if self.phase == Phase::Streaming {
                    self.phase = Phase::Ready;
                }
            }
            UiEvent::StreamStart { mode, language, .. } => {
                let current = |a: &&Action| a.key == self.action.0;
                let is_run = |a: &&Action| a.is_run_of(mode, language);
                let mut candidates = self.actions.iter().filter(current);
                let action = candidates
                    .find(is_run)
                    .or_else(|| self.actions.iter().find(is_run))
                    .cloned();
                if let Some(action) = action {
                    self.set_action(&action);
                }
                self.phase = Phase::Streaming;
                self.settling = false;
                self.status = format!("{}…", activity(mode));
                self.notice = None;
                self.replacing = false;
            }
            UiEvent::ChainProgress { step, total, mode } => {
                self.status = format!("{} ({step} of {total})…", activity(mode));
            }
            UiEvent::StreamDone { full_text, .. } if full_text.trim().is_empty() => {
                self.fail("The model returned an empty answer.");
            }
            UiEvent::StreamDone { .. } => {
                self.settling = self.phase == Phase::Streaming;
                self.phase = Phase::Finished;
                self.status.clear();
            }
            UiEvent::StreamError { message } => self.fail(message),
            UiEvent::StreamCancelled => {
                self.phase = Phase::Ready;
                self.status = "Stopped".into();
            }
            UiEvent::ReplaceFailed {
                message,
                page,
                is_unsure,
                ..
            } => {
                self.phase = Phase::Finished;
                self.replacing = false;
                self.show_notice(Notice {
                    kind: if *is_unsure {
                        ToastKind::Warning
                    } else {
                        ToastKind::Error
                    },
                    title: crate::engine::replace_title(*is_unsure).into(),
                    detail: capitalised(message),
                    page: *page,
                });
            }
            UiEvent::PermissionMissing { message, page } => self.show_notice(Notice {
                kind: ToastKind::Error,
                title: "Quill needs your permission".into(),
                detail: format!("{message}. Then try again."),
                page: Some(*page),
            }),
            UiEvent::SettingsChanged { pinned } => {
                self.pinned = pinned.clone();
                self.list_actions();
            }
            UiEvent::Error { message } => self.notify(ToastKind::Error, message),
            UiEvent::Toast { kind, message } => self.notify(*kind, message),
            UiEvent::LanguageChanged { code } => {
                self.language = code.clone();
                self.list_actions();
            }
            _ => return false,
        }
        true
    }

    fn fail(&mut self, message: &str) {
        self.settling = self.phase == Phase::Streaming;
        self.phase = Phase::Error;
        self.status.clear();
        self.notify(ToastKind::Error, message);
        if let Some(notice) = &mut self.notice {
            if !notice.detail.is_empty() {
                notice.detail.push('\n');
            }
            notice.detail.push_str("Your text has not been changed.");
        }
    }

    fn notify(&mut self, kind: ToastKind, message: &str) {
        let notice = if message.chars().count() <= TITLE_CHARS {
            Notice {
                kind,
                title: message.into(),
                detail: String::new(),
                page: None,
            }
        } else {
            let title = match kind {
                ToastKind::Error => "Something went wrong",
                ToastKind::Warning => "Please check",
                ToastKind::Info | ToastKind::Success => "Note",
            };
            Notice {
                kind,
                title: title.into(),
                detail: shorten(message),
                page: None,
            }
        };
        // Something that fades must not hide something that has to stay.
        if notice.fades() && self.notice.as_ref().is_some_and(|n| !n.fades()) {
            return;
        }
        self.show_notice(notice);
    }

    fn show_notice(&mut self, notice: Notice) {
        self.notice = Some(notice);
        self.notice_id = self.notice_id.wrapping_add(1);
    }
}

pub(super) fn shorten(message: &str) -> String {
    let mut short: String = message.chars().take(DETAIL_CHARS).collect();
    if short.len() < message.len() {
        short.push('…');
    }
    short
}

/// What a running mode is doing.
pub(super) fn activity(mode: &str) -> &'static str {
    match mode {
        "rewrite" | "formal" => "Rewriting",
        "translate" => "Translating",
        "shorter" => "Shortening",
        "fix_grammar" => "Correcting",
        "expand" => "Expanding",
        "coach" => "Reading",
        "compare" => "Comparing",
        _ => "Working",
    }
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// `AppContext::app` is lower case.
fn app_name(app: &str) -> String {
    let words: Vec<String> = app.split_whitespace().map(capitalised).collect();
    words.join(" ")
}

pub(super) fn language_name(code: &str) -> String {
    let name = match code.to_ascii_lowercase().as_str() {
        "ar" => "Arabic",
        "de" => "German",
        "en" => "English",
        "es" => "Spanish",
        "fr" => "French",
        "it" => "Italian",
        "ja" => "Japanese",
        "ko" => "Korean",
        "nl" => "Dutch",
        "pl" => "Polish",
        "pt" => "Portuguese",
        "ru" => "Russian",
        "tr" => "Turkish",
        "uk" => "Ukrainian",
        "zh" => "Chinese",
        // A code this list lacks, or a name the user wrote.
        _ if code.len() > 3 && !code.contains('-') => return capitalised(code),
        _ => return code.to_uppercase(),
    };
    name.into()
}

/// The line below the captured text: how much there is, and from where.
pub fn describe(text: &str, app: &str) -> String {
    let count = |n: usize, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    // Chinese and Japanese do not put spaces between words.
    let is_cjk = |c: char| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}');
    let size = if text.trim().is_empty() {
        return String::new();
    } else if text.chars().any(is_cjk) {
        count(
            text.chars().filter(|c| !c.is_whitespace()).count(),
            "character",
        )
    } else {
        count(text.split_whitespace().count(), "word")
    };
    if app.is_empty() {
        size
    } else {
        format!("{size} from {app}")
    }
}

/// Labels of the shortcuts, as each system writes them.
#[derive(Debug, PartialEq)]
pub struct KeyHints {
    pub enter: &'static str,
    /// Enter while the text field has the keyboard.
    pub run: &'static str,
    pub escape: &'static str,
    pub copy: &'static str,
    pub retry: &'static str,
    /// Changes or clean text.
    pub view: &'static str,
    /// The next change.
    pub next: &'static str,
}

pub fn key_hints(macos: bool) -> KeyHints {
    if macos {
        KeyHints {
            enter: "↩",
            run: "⌘↩",
            escape: "esc",
            copy: "⌘C",
            retry: "⌘R",
            view: "⌘D",
            next: "⌥↓",
        }
    } else {
        KeyHints {
            enter: "Enter",
            run: "Ctrl+Enter",
            escape: "Esc",
            copy: "Ctrl+C",
            retry: "Ctrl+R",
            view: "Ctrl+D",
            next: "Alt+Down",
        }
    }
}

// ── Placement ─────────────────────────────────────────────────────────────────

/// Gap between the captured text and the card, and between the card and the
/// edges of the screen when it is as high as it can be. Logical pixels.
const GAP: f32 = 8.0;
/// Height of the card at which long texts start to scroll. Logical pixels.
const MAX_HEIGHT: f32 = 560.0;

/// Where the card goes. It never covers the captured text if it can be
/// avoided, and keeps to the side it was opened on while its height changes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Placement {
    anchor: Option<ScreenRect>,
    work: Option<ScreenRect>,
    /// The card was opened above the captured text, so it grows upwards.
    above: bool,
    /// Units of `ScreenRect` per logical pixel.
    scale: f32,
    /// The user moved the card.
    moved: bool,
}

impl Placement {
    pub fn new(anchor: Option<ScreenRect>, work: Option<ScreenRect>, scale: f32) -> Self {
        let mut place = Self {
            anchor,
            work,
            above: false,
            scale: scale.max(0.1),
            moved: false,
        };
        if let (Some(anchor), Some(work)) = (anchor, work) {
            let needed = place.units(place.max_height() + GAP);
            let below = work.bottom - anchor.bottom;
            place.above = below < needed && anchor.top - work.top > below;
        }
        place
    }

    fn units(&self, logical: f32) -> i32 {
        (logical * self.scale).round() as i32
    }

    /// Tallest card that fits on this screen, in logical pixels.
    pub fn max_height(&self) -> f32 {
        match self.work {
            Some(work) => MAX_HEIGHT.min(work.height() as f32 / self.scale - 2.0 * GAP),
            None => MAX_HEIGHT,
        }
    }

    /// After the user dragged the card, its position is theirs.
    pub fn moved_by_user(&mut self) {
        self.moved = true;
    }

    pub fn is_moved(&self) -> bool {
        self.moved
    }

    /// Where to push a window at `at` so that it fits into `work`, or `None`
    /// when it already does.
    pub fn pushed_into(
        &self,
        work: ScreenRect,
        at: (i32, i32),
        width: f32,
        height: f32,
    ) -> Option<(i32, i32)> {
        let to = (
            at.0.min(work.right - self.units(width)).max(work.left),
            at.1.min(work.bottom - self.units(height)).max(work.top),
        );
        (to != at).then_some(to)
    }

    /// Top left corner for a card of this size in logical pixels. `window` is
    /// the height including the open menu, which may cover the captured text.
    /// `None` leaves the card where it is.
    pub fn position(&self, width: f32, height: f32, window: f32) -> Option<(i32, i32)> {
        let work = self.work.filter(|_| !self.moved)?;
        let (w, h, gap) = (self.units(width), self.units(height), self.units(GAP));
        let (x, y) = match self.anchor {
            Some(anchor) if self.above => (anchor.left, anchor.top - gap - h),
            Some(anchor) => (anchor.left, anchor.bottom + gap),
            // Centred for the tallest card, so that it only grows downwards.
            None => (
                work.left + (work.width() - w) / 2,
                work.top + (work.height() - self.units(self.max_height())) / 2,
            ),
        };
        Some((
            x.min(work.right - w).max(work.left),
            y.min(work.bottom - self.units(window)).max(work.top),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::Config;
    use crate::core::modes::load_modes;
    use crate::platform::context::AppContext;
    use crate::state::Suggestion;

    fn card_for(language: &str) -> Card {
        let (modes, chains) = load_modes(&Config::default());
        Card::new(&modes, &chains, &PinnedTranslate::default(), language)
    }
    fn card() -> Card {
        card_for("auto")
    }
    fn labels(card: &Card) -> Vec<&str> {
        card.actions.iter().map(|a| a.label.as_str()).collect()
    }
    fn show(mode: Option<&str>) -> UiEvent {
        UiEvent::ShowOverlay {
            text: "text".into(),
            context: AppContext {
                app: "microsoft word".into(),
                ..Default::default()
            },
            suggestion: mode.map(|m| Suggestion { mode_id: m.into() }),
            anchor_rect: None,
        }
    }
    fn start(mode: &str, language: &str) -> UiEvent {
        UiEvent::StreamStart {
            mode: mode.into(),
            language: language.into(),
            in_workspace: false,
        }
    }
    fn done(text: &str) -> UiEvent {
        UiEvent::StreamDone {
            full_text: text.into(),
            entry_id: None,
        }
    }
    fn finished() -> Card {
        let mut c = card();
        for event in [show(None), start("rewrite", "auto"), done("result")] {
            assert!(c.apply(&event));
        }
        c
    }
    fn error(message: &str) -> UiEvent {
        UiEvent::Error {
            message: message.into(),
        }
    }
    fn toast(kind: ToastKind) -> UiEvent {
        UiEvent::Toast {
            kind,
            message: format!("{kind:?}"),
        }
    }
    fn title(card: &Card) -> &str {
        card.notice.as_ref().map_or("", |n| &n.title)
    }

    #[test]
    fn the_menu_holds_every_mode_translation_and_chain() {
        assert_eq!(
            labels(&card()),
            [
                "Rewrite",
                "Translate to English",
                "Translate to French",
                "Shorter",
                "Formal",
                "Fix Grammar",
                "Expand",
                "Coach",
                "Fix → Formal",
                "Fix → Translate",
                "Polish → Short",
            ]
        );
        let c = card();
        let first_chain = c.actions.iter().position(|a| a.is_chain);
        assert_eq!(first_chain, Some(8));
    }

    #[test]
    fn the_picked_language_is_offered_next_to_the_pinned_ones() {
        assert!(labels(&card_for("ja")).contains(&"Translate to Japanese"));
        assert_eq!(card_for("fr").actions.len(), card().actions.len());

        let mut c = card();
        c.apply(&UiEvent::LanguageChanged { code: "de".into() });
        assert!(labels(&c).contains(&"Translate to German"));
    }

    #[test]
    fn saved_translations_are_offered_at_once_and_a_result_keeps_its_action() {
        let pinned = |a: &str, b: &str| UiEvent::SettingsChanged {
            pinned: PinnedTranslate {
                a: a.into(),
                b: b.into(),
            },
        };
        let mut c = card();
        c.apply(&pinned("ja", "de"));
        let offered = labels(&c);
        assert!(offered.contains(&"Translate to Japanese"));
        assert!(offered.contains(&"Translate to German"));
        assert!(!offered.contains(&"Translate to French"));

        c.run("translate:de");
        c.apply(&start("translate", "de"));
        c.apply(&pinned("ja", "es"));
        c.apply(&done("Hallo"));
        assert_eq!((c.phase, &*c.action.0), (Phase::Finished, "translate:de"));
        assert!(c.run("translate:de").is_some(), "Try again repeats it");
        c.apply(&show(None));
        assert!(!labels(&c).contains(&"Translate to German"));
    }

    #[test]
    fn running_an_action_uses_its_own_language_or_the_picked_one() {
        let mut c = card_for("de");
        let UiCommand::ExecuteMode { mode, language, .. } = c.run("translate:fr").unwrap() else {
            panic!("expected a mode");
        };
        assert_eq!((mode.as_str(), language.as_str()), ("translate", "fr"));
        assert_eq!(c.action.1, "Translate to French");

        let UiCommand::ExecuteMode { mode, language, .. } = c.run("mode:shorter").unwrap() else {
            panic!("expected a mode");
        };
        assert_eq!((mode.as_str(), language.as_str()), ("shorter", "de"));

        let UiCommand::ExecuteChain {
            chain_id, language, ..
        } = c.run("chain:fix_then_formal").unwrap()
        else {
            panic!("expected a chain");
        };
        assert_eq!(
            (chain_id.as_str(), language.as_str()),
            ("fix_then_formal", "de")
        );
        assert!(c.run("mode:unknown").is_none());
        assert_eq!(c.action.0, "chain:fix_then_formal");
    }

    #[test]
    fn a_capture_preselects_the_suggestion_and_forgets_the_last_one() {
        let mut c = finished();
        c.apply(&error("old"));
        c.apply(&show(Some("shorter")));
        assert_eq!(c.phase, Phase::Ready);
        assert_eq!(c.action.1, "Shorter");
        assert_eq!(c.notice, None);
        assert_eq!(c.app, "Microsoft Word");

        c.apply(&show(Some("translate")));
        assert_eq!(c.action.0, "translate:en");
        c.apply(&show(None));
        assert_eq!(c.action.1, "Rewrite");
    }

    #[test]
    fn a_run_goes_from_streaming_to_finished() {
        let mut c = card();
        c.run("translate:fr");
        c.apply(&start("translate", "fr"));
        assert_eq!(c.phase, Phase::Streaming);
        assert_eq!(c.status, "Translating…");
        assert_eq!(c.action.0, "translate:fr");
        c.apply(&done("Bonjour"));
        assert_eq!((c.phase, c.status.as_str()), (Phase::Finished, ""));
    }

    #[test]
    fn a_run_in_the_workspace_is_none_of_the_cards_business() {
        let mut c = finished();
        c.apply(&UiEvent::StreamStart {
            mode: "formal".into(),
            language: "auto".into(),
            in_workspace: true,
        });
        let replace = c.start_replace();
        assert!(replace.is_none(), "that result is not for the other app");
        for event in [
            done("elsewhere"),
            UiEvent::StreamCancelled,
            UiEvent::StreamError {
                message: "lost".into(),
            },
        ] {
            assert!(!c.apply(&event));
            assert_eq!((c.phase, &c.notice), (Phase::Ready, &None));
        }
        assert_eq!(c.action.1, "Rewrite");
        c.apply(&show(None));
        c.apply(&start("formal", "auto"));
        assert_eq!((c.phase, c.action.1.as_str()), (Phase::Streaming, "Formal"));
    }

    #[test]
    fn runs_in_history_have_the_names_of_the_menu() {
        let c = card();
        for (mode, language, name) in [
            ("rewrite", "auto", "Rewrite"),
            ("translate", "fr", "Translate to French"),
            ("translate", "ja", "Translate to Japanese"),
            ("translate", "auto", "Translate"),
            ("chain:fix_then_formal", "auto", "Fix → Formal"),
            ("chain:my_old_chain", "", "My old chain"),
            ("", "", ""),
        ] {
            assert_eq!(c.name_of(mode, language), name, "{mode} {language}");
        }
    }

    #[test]
    fn a_chain_tells_which_step_it_is_at() {
        let mut c = card();
        c.apply(&start("chain:fix_then_formal", "auto"));
        c.apply(&UiEvent::ChainProgress {
            step: 1,
            total: 2,
            mode: "fix_grammar".into(),
        });
        assert_eq!(c.status, "Correcting (1 of 2)…");
        assert_eq!(c.action.1, "Fix → Formal");
    }

    #[test]
    fn a_failed_run_shows_the_reason_and_says_the_text_is_safe() {
        let mut c = card();
        c.apply(&start("rewrite", "auto"));
        c.apply(&UiEvent::StreamError {
            message: "The connection was lost".into(),
        });
        assert_eq!(c.phase, Phase::Error);
        let notice = c.notice.clone().unwrap();
        assert_eq!(notice.title, "The connection was lost");
        assert_eq!(notice.detail, "Your text has not been changed.");
        assert!(!notice.fades());

        c.apply(&start("rewrite", "auto"));
        assert_eq!(c.notice, None, "a new run replaces the message");
        c.apply(&done(" \n"));
        assert_eq!(c.phase, Phase::Error);
        assert_eq!(title(&c), "The model returned an empty answer.");
    }

    #[test]
    fn a_long_message_goes_below_a_short_title() {
        let mut c = card();
        let long = "word ".repeat(60);
        c.apply(&UiEvent::StreamError {
            message: long.clone(),
        });
        let notice = c.notice.clone().unwrap();
        assert_eq!(notice.title, "Something went wrong");
        assert!(notice.detail.starts_with(&long));
        assert!(notice.detail.ends_with("Your text has not been changed."));

        c.apply(&error(&"é".repeat(5000)));
        assert_eq!(c.notice.unwrap().detail, "é".repeat(400) + "…");
    }

    #[test]
    fn only_messages_that_need_no_action_fade_and_none_hides_an_error() {
        let mut c = card();
        for (kind, fades) in [
            (ToastKind::Info, true),
            (ToastKind::Success, true),
            (ToastKind::Warning, false),
            (ToastKind::Error, false),
        ] {
            c.apply(&toast(kind));
            assert_eq!(c.notice.as_ref().unwrap().fades(), fades, "{kind:?}");
        }
        c.apply(&toast(ToastKind::Info));
        assert_eq!(title(&c), "Error");
        c.apply(&error("newer"));
        assert_eq!(title(&c), "newer");
        assert_eq!(c.phase, Phase::Ready, "a message does not end the capture");
    }

    #[test]
    fn stopping_returns_to_the_text() {
        let mut c = card();
        c.apply(&start("rewrite", "auto"));
        c.apply(&UiEvent::StreamCancelled);
        assert_eq!((c.phase, c.status.as_str()), (Phase::Ready, "Stopped"));
    }

    #[test]
    fn replace_is_sent_once_and_again_only_after_it_failed() {
        let mut c = card();
        assert!(c.start_replace().is_none(), "there is no result yet");
        let mut c2 = finished();
        assert!(c2.start_replace().is_some());
        assert!(c2.start_replace().is_none());

        c2.apply(&UiEvent::DismissOverlay);
        c2.apply(&UiEvent::ReplaceFailed {
            result: "result".into(),
            message: "the app has quit".into(),
            page: None,
            is_unsure: false,
        });
        assert_eq!(c2.phase, Phase::Finished);
        let notice = c2.notice.clone().unwrap();
        assert_eq!(notice.title, "Your text was not replaced");
        assert_eq!(notice.detail, "The app has quit");
        assert!(!notice.fades());
        assert!(c2.start_replace().is_some());

        c2.apply(&UiEvent::ReplaceFailed {
            result: "result".into(),
            message: "the app has not taken the text yet".into(),
            page: None,
            is_unsure: true,
        });
        let notice = c2.notice.clone().unwrap();
        assert_eq!(notice.title, "Check your text", "it may still arrive");
        assert!(!notice.fades());
    }

    #[test]
    fn coach_is_advice() {
        let mut c = card();
        assert!(!c.is_advice());
        c.run("mode:coach");
        assert!(c.is_advice());
    }

    #[test]
    fn events_for_the_workspace_leave_the_card_alone() {
        let mut c = finished();
        assert!(!c.apply(&UiEvent::DismissWorkspace));
        assert!(!c.apply(&UiEvent::HistoryFailed {
            message: "gone".into()
        }));
    }

    #[test]
    fn the_source_line_counts_words_or_characters() {
        assert_eq!(describe("one two  three", "Mail"), "3 words from Mail");
        assert_eq!(describe("one", ""), "1 word");
        assert_eq!(describe(" \n", "Mail"), "");
        assert_eq!(
            describe("今日は 良い天気", "Notes"),
            "7 characters from Notes"
        );
    }

    #[test]
    fn hints_use_the_names_of_the_platform() {
        assert_eq!(key_hints(true).copy, "⌘C");
        assert_eq!(key_hints(false).copy, "Ctrl+C");
        assert_eq!(key_hints(false).enter, "Enter");
    }

    // ── Placement ───────────────────────────────────────────────────────────

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> ScreenRect {
        ScreenRect {
            left,
            top,
            right,
            bottom,
        }
    }
    const WORK: ScreenRect = ScreenRect {
        left: 0,
        top: 25,
        right: 1920,
        bottom: 1055,
    };

    #[test]
    fn the_card_opens_below_the_text_and_grows_down() {
        let place = Placement::new(Some(rect(300, 100, 700, 140)), Some(WORK), 1.0);
        assert_eq!(place.position(460.0, 200.0, 200.0), Some((300, 148)));
        assert_eq!(place.position(460.0, 560.0, 560.0), Some((300, 148)));
    }

    #[test]
    fn near_the_bottom_it_sits_above_the_text_and_grows_up() {
        let place = Placement::new(Some(rect(300, 900, 700, 940)), Some(WORK), 1.0);
        assert_eq!(place.position(460.0, 200.0, 200.0), Some((300, 692)));
        assert_eq!(place.position(460.0, 560.0, 560.0), Some((300, 332)));
    }

    #[test]
    fn the_open_menu_moves_the_card_only_as_far_as_needed() {
        let place = Placement::new(Some(rect(300, 900, 700, 940)), Some(WORK), 1.0);
        assert_eq!(place.position(460.0, 200.0, 300.0), Some((300, 692)));
        assert_eq!(place.position(460.0, 200.0, 460.0), Some((300, 595)));
    }

    #[test]
    fn it_stays_on_the_screen_at_any_scale() {
        for scale in [1.0, 1.5, 2.0] {
            for anchor in [
                None,
                Some(rect(-50, 30, 10, 50)),
                Some(rect(1900, 500, 1910, 520)),
                Some(rect(1900, 1040, 1910, 1054)),
                // Selected text that fills the screen.
                Some(rect(0, 25, 1920, 1055)),
            ] {
                let place = Placement::new(anchor, Some(WORK), scale);
                let max = place.max_height();
                for height in [200.0, max] {
                    let (x, y) = place.position(460.0, height, height).unwrap();
                    let (right, bottom) = (
                        x + (460.0 * scale) as i32,
                        y + (height * scale).round() as i32,
                    );
                    assert!(
                        x >= WORK.left && y >= WORK.top,
                        "{anchor:?} {scale} {x} {y}"
                    );
                    assert!(right <= WORK.right, "{anchor:?} {scale} {right}");
                    assert!(bottom <= WORK.bottom, "{anchor:?} {scale} {bottom}");
                }
            }
        }
    }

    #[test]
    fn a_low_screen_limits_the_height() {
        let place = Placement::new(None, Some(rect(0, 0, 1000, 400)), 1.0);
        assert_eq!(place.max_height(), 384.0);
        assert_eq!(Placement::new(None, None, 1.0).max_height(), MAX_HEIGHT);
    }

    #[test]
    fn without_a_text_position_it_is_centred_and_does_not_jump() {
        let place = Placement::new(None, Some(WORK), 1.0);
        let (x, y) = place.position(460.0, 200.0, 200.0).unwrap();
        assert_eq!((x, y), (730, 260));
        assert_eq!(place.position(460.0, 560.0, 560.0), Some((x, y)));
    }

    #[test]
    fn a_card_the_user_moved_stays_there() {
        let mut place = Placement::new(None, Some(WORK), 1.0);
        place.moved_by_user();
        assert_eq!(place.position(460.0, 300.0, 300.0), None);
        assert_eq!(place.pushed_into(WORK, (900, 300), 460.0, 560.0), None);
        assert_eq!(
            place.pushed_into(WORK, (900, 800), 460.0, 560.0),
            Some((900, 495))
        );
        assert_eq!(
            Placement::new(None, None, 1.0).position(1.0, 1.0, 1.0),
            None
        );
    }
}
