//! The changes view of the card: which changes of a corrected text the user
//! keeps, and where each word of the view goes.
//!
//! Slint has no background or strike-through for a part of a text, so words
//! are placed here. Only the width of a word comes from the window.

use std::collections::HashMap;

use crate::core::diff::{self, graphemes, is_ideograph, Comparison, Piece};

/// Height of a line, as in the other views of the card.
pub const LINE: f32 = 24.0;
/// Between a marked word and the edge of its tint.
const PAD: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Same,
    Removed,
    Added,
    /// The user's own words, instead of a change.
    Undone,
}

/// Words that are drawn as one piece, within one line.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub x: f32,
    pub line: usize,
    pub width: f32,
    pub text: String,
    pub style: Style,
    pub change: Option<usize>,
    /// For the first piece of its change.
    pub first: Option<First>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct First {
    /// What a screen reader says for the change.
    pub label: String,
    /// The line of its last piece.
    pub last_line: usize,
}

#[derive(Debug)]
pub struct Review {
    comparison: Comparison,
    undone: Vec<bool>,
    /// The changes are shown, and not the clean text.
    pub marked: bool,
    /// The words that were measured. Undoing a change needs few new ones.
    widths: Widths,
}

/// By text, and whether it is bold.
type Widths = HashMap<(String, bool), f32>;

impl Review {
    /// `None` if the texts are better shown without a comparison.
    pub fn new(original: &str, result: &str) -> Option<Self> {
        // The view puts words from left to right.
        if original.chars().chain(result.chars()).any(is_right_to_left) {
            return None;
        }
        let comparison = diff::compare(original, result)?;
        Some(Self {
            undone: vec![false; comparison.changes()],
            marked: comparison.changes() > 0 && !comparison.is_large(),
            comparison,
            widths: Widths::new(),
        })
    }

    pub fn total(&self) -> usize {
        self.undone.len()
    }

    /// How many changes the text has now.
    pub fn accepted(&self) -> usize {
        self.undone.iter().filter(|undone| !**undone).count()
    }

    /// Undo a change, or make it again.
    pub fn toggle(&mut self, change: usize) {
        if let Some(undone) = self.undone.get_mut(change) {
            *undone = !*undone;
        }
    }

    /// The text the user sees: the result without the undone changes.
    pub fn text(&self) -> String {
        self.comparison.text(&self.undone)
    }

    /// Place the changes view in lines of this width. `measure` gives the
    /// width of a text, and whether to draw it bold.
    pub fn layout(&mut self, width: f32, measure: impl FnMut(&str, bool) -> f32) -> Vec<Mark> {
        let mut words = Words::default();
        for piece in self.comparison.pieces() {
            match piece.number {
                None => words.push(Style::Same, None, piece.new),
                Some(change) => words.push_change(change, piece, self.undone[change]),
            }
        }
        let mut lines = Lines {
            width,
            measure,
            widths: std::mem::take(&mut self.widths),
            marks: Vec::new(),
            line: 0,
            x: 0.0,
            span: None,
        };
        lines.fill(&words.words);
        self.widths = lines.widths;
        let mut marks = lines.marks;
        let mut last_lines = vec![0; self.total()];
        for mark in &marks {
            if let Some(change) = mark.change {
                last_lines[change] = mark.line;
            }
        }
        // The changes come in their order.
        let changes = self.comparison.pieces().filter(|p| p.number.is_some());
        let mut changes = changes.zip(last_lines).enumerate().peekable();
        for mark in &mut marks {
            let is_first = |c: &(usize, _)| Some(c.0) == mark.change;
            let change = changes.next_if(is_first);
            mark.first = change.map(|(_, (piece, last_line))| First {
                label: label(&piece),
                last_line,
            });
        }
        marks
    }
}

fn is_right_to_left(c: char) -> bool {
    matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefe}'
        | '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1efff}')
}

/// What a screen reader says for a change.
fn label(change: &Piece<'_>) -> String {
    let name = |text: &str| match text.trim() {
        "" if text.contains(['\n', '\r']) => "line break".to_string(),
        "" => "space".to_string(),
        words => words.to_string(),
    };
    match (change.old, change.new) {
        (old, "") => format!("Removed {}", name(old)),
        ("", new) => format!("Added {}", name(new)),
        (old, new) => format!("Removed {}, added {}", name(old), name(new)),
    }
}

// ── Words ─────────────────────────────────────────────────────────────────────

/// What is between a word and the one before it.
#[derive(Debug, Clone, PartialEq)]
enum Before {
    /// Nothing, and the line must not end here.
    Glued,
    /// Nothing, but the line may end here.
    Open,
    Space(String),
    /// So many line breaks, and the space the new line starts with.
    Lines(usize, String),
}

struct Word {
    text: String,
    before: Before,
    /// Words of one span have one tint.
    span: usize,
    style: Style,
    change: Option<usize>,
}

#[derive(Default)]
struct Words {
    words: Vec<Word>,
    spans: usize,
    breaks: usize,
    space: String,
    /// The last character, if nothing followed it yet.
    last: Option<String>,
}

impl Words {
    fn push(&mut self, style: Style, change: Option<usize>, text: &str) {
        self.spans += 1;
        for grapheme in graphemes(text) {
            if is_line_break(grapheme) {
                self.breaks += 1;
                self.space.clear();
                self.last = None;
                continue;
            }
            if grapheme.chars().all(char::is_whitespace) {
                self.space
                    .push_str(if grapheme == "\t" { "    " } else { grapheme });
                self.last = None;
                continue;
            }
            let before = match self.last.as_deref() {
                None if self.breaks > 0 || self.words.is_empty() => {
                    Before::Lines(self.breaks, std::mem::take(&mut self.space))
                }
                None => Before::Space(std::mem::take(&mut self.space)),
                Some(last) if may_break(last, grapheme) => Before::Open,
                Some(_) => Before::Glued,
            };
            self.breaks = 0;
            self.last = Some(grapheme.into());
            match self.words.last_mut() {
                Some(word) if before == Before::Glued && word.span == self.spans => {
                    word.text.push_str(grapheme);
                }
                _ => self.words.push(Word {
                    text: grapheme.into(),
                    before,
                    span: self.spans,
                    style,
                    change,
                }),
            }
        }
    }

    fn push_change(&mut self, change: usize, piece: Piece<'_>, undone: bool) {
        let Piece { old, new, .. } = piece;
        // White space is marked only where nothing else shows the change.
        let is_space = old.trim() == new.trim();
        let is_break = line_breaks(old) != line_breaks(new);
        let visible = |text: &str| {
            let (start, end) = outer_space(text);
            let words = text.trim();
            let mut shown = String::new();
            let mark = |shown: &mut String, space: &str| {
                for grapheme in graphemes(space) {
                    if is_line_break(grapheme) {
                        shown.push_str(if is_break { "↵" } else { "" });
                    } else if is_space {
                        shown.push(match grapheme {
                            " " => '␣',
                            "\t" => '⇥',
                            _ => '°',
                        });
                    }
                }
            };
            mark(&mut shown, start);
            shown.push_str(words);
            mark(&mut shown, end);
            shown
        };
        // The space around the words, from the text that is chosen if it has any.
        let (chosen, other) = if undone { (old, new) } else { (new, old) };
        let (start, end) = if chosen.trim().is_empty() && !other.trim().is_empty() {
            outer_space(other)
        } else {
            outer_space(chosen)
        };
        self.push(Style::Same, None, start);
        if undone {
            let own = visible(old);
            let own = if own.is_empty() { "(not added)" } else { &own };
            self.push(Style::Undone, Some(change), own);
        } else {
            let (removed, added) = (visible(old), visible(new));
            self.push(Style::Removed, Some(change), &removed);
            if !removed.is_empty() && !added.is_empty() {
                self.push(Style::Same, None, " ");
            }
            self.push(Style::Added, Some(change), &added);
        }
        self.push(Style::Same, None, end);
    }
}

fn is_line_break(grapheme: &str) -> bool {
    matches!(grapheme, "\n" | "\r" | "\r\n")
}

fn line_breaks(text: &str) -> usize {
    graphemes(text).filter(|g| is_line_break(g)).count()
}

/// The white space before and after the words. After, if there are none.
fn outer_space(text: &str) -> (&str, &str) {
    let end = text.trim_end().len();
    let start = end - text.trim().len();
    (&text[..start], &text[end..])
}

/// Whether a line may end between these two characters.
fn may_break(a: &str, b: &str) -> bool {
    const OPENING: &str = "([{「『（【〈《“‘«¿¡";
    const SMALL: &str = "ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮー々ヽヾゝゞ";
    let (Some(a), Some(b)) = (a.chars().next(), b.chars().next()) else {
        return false;
    };
    if is_ideograph(a) || is_ideograph(b) || "、。，．！？；：」』）】〉》".contains(a)
    {
        let starts_line = b.is_alphanumeric() || OPENING.contains(b);
        return starts_line && !SMALL.contains(b) && !OPENING.contains(a);
    }
    matches!(a, '-' | '\u{2010}' | '–' | '—' | '/') && b.is_alphabetic()
}

// ── Lines ─────────────────────────────────────────────────────────────────────

struct Lines<F> {
    width: f32,
    measure: F,
    widths: Widths,
    marks: Vec<Mark>,
    line: usize,
    x: f32,
    /// The span of the last mark, if it is on this line.
    span: Option<usize>,
}

impl<F: FnMut(&str, bool) -> f32> Lines<F> {
    fn fill(&mut self, words: &[Word]) {
        let is_start = |w: &Word| w.before != Before::Glued;
        let mut rest = words;
        while !rest.is_empty() {
            let end = rest[1..].iter().position(is_start);
            let (group, after) = rest.split_at(end.map_or(rest.len(), |end| end + 1));
            rest = after;
            let mut group_width = 0.0;
            for word in group {
                group_width += self.width_of(&word.text, word.style) + padding(word.style);
            }
            let mut space = match &group[0].before {
                Before::Lines(count, indent) => {
                    if *count > 0 {
                        self.new_line();
                        self.line += count - 1;
                    }
                    indent.as_str()
                }
                Before::Space(space) => space,
                Before::Open | Before::Glued => "",
            };
            let end = self.x + self.width_of_space(space) + group_width;
            if self.x > 0.0 && end > self.width {
                self.new_line();
                space = "";
            }
            for word in group {
                let width = self.width_of(&word.text, word.style) + padding(word.style);
                if self.x + self.width_of_space(space) + width <= self.width {
                    self.place(word, &word.text, space);
                } else if width <= self.width {
                    self.new_line();
                    self.place(word, &word.text, "");
                } else {
                    // Longer than a line, so it ends anywhere.
                    for grapheme in graphemes(&word.text) {
                        let width = self.width_of(grapheme, word.style) + padding(word.style);
                        if self.x > 0.0 && self.x + width > self.width {
                            self.new_line();
                        }
                        self.place(word, grapheme, "");
                    }
                }
                space = "";
            }
        }
    }

    fn new_line(&mut self) {
        self.line += 1;
        self.x = 0.0;
        self.span = None;
    }

    /// Put `text`, a part of `word`, behind what is on the line.
    fn place(&mut self, word: &Word, text: &str, space: &str) {
        let space_width = self.width_of_space(space);
        let width = self.width_of(text, word.style);
        match self.marks.last_mut() {
            Some(mark) if self.span == Some(word.span) => {
                mark.text.push_str(space);
                mark.text.push_str(text);
                mark.width += space_width + width;
                self.x += space_width + width;
            }
            _ => {
                let width = width + padding(word.style);
                self.marks.push(Mark {
                    x: self.x + space_width,
                    line: self.line,
                    width,
                    text: text.into(),
                    style: word.style,
                    change: word.change,
                    first: None,
                });
                self.x += space_width + width;
                self.span = Some(word.span);
            }
        }
    }

    fn width_of(&mut self, text: &str, style: Style) -> f32 {
        let key = (text.to_string(), style == Style::Added);
        if let Some(width) = self.widths.get(&key) {
            return *width;
        }
        let width = (self.measure)(&key.0, key.1);
        self.widths.insert(key, width);
        width
    }

    /// A text field ignores the space at the end of a line, so it is measured
    /// between two letters.
    fn width_of_space(&mut self, space: &str) -> f32 {
        if space.is_empty() {
            return 0.0;
        }
        self.width_of(&format!("n{space}n"), Style::Same) - self.width_of("nn", Style::Same)
    }
}

fn padding(style: Style) -> f32 {
    if style == Style::Same {
        0.0
    } else {
        2.0 * PAD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character is 10 wide, an ideograph 20.
    fn measure(text: &str, _bold: bool) -> f32 {
        let wide = |c| if is_ideograph(c) { 20.0 } else { 10.0 };
        text.chars().map(wide).sum()
    }

    fn lines(review: &mut Review, width: f32) -> Vec<String> {
        let marks = review.layout(width, measure);
        let mut lines = vec![String::new(); marks.last().map_or(0, |m| m.line + 1)];
        for (i, mark) in marks.iter().enumerate() {
            let end = mark.x + mark.width;
            assert!(
                end <= width || graphemes(&mark.text).count() == 1,
                "{mark:?}"
            );
            let line = &mut lines[mark.line];
            let before = i.checked_sub(1).map(|i| &marks[i]);
            let start = before
                .filter(|m| m.line == mark.line)
                .map_or(0.0, |m| m.x + m.width);
            assert!(mark.x >= start - 0.01, "{mark:?} is over the one before");
            let gap = ((mark.x - start) / 10.0).round() as usize;
            line.push_str(&" ".repeat(gap));
            line.push_str(&match mark.style {
                Style::Same => mark.text.clone(),
                Style::Removed => format!("[-{}]", mark.text),
                Style::Added => format!("[+{}]", mark.text),
                Style::Undone => format!("[={}]", mark.text),
            });
        }
        lines
    }

    fn view(old: &str, new: &str) -> String {
        lines(&mut Review::new(old, new).unwrap(), 100_000.0).join("\n")
    }

    #[test]
    fn changes_are_drawn_with_the_space_around_them() {
        for (old, new, expected) in [
            ("we was here", "we were here", "we [-was] [+were] here"),
            ("if the the book", "if the book", "if the [-the] book"),
            ("one three", "one two three", "one [+two] three"),
            ("yes but no", "yes, but no", "yes[+,] but no"),
            ("a  b", "a b", "a [-␣]b"),
            ("a b", "a\nb", "a[-␣] [+↵]\nb"),
            ("a\nb", "a b", "a[-↵] [+␣] b"),
            ("a\r\n\r\nb is", "a\n\nb are", "a\n\nb [-is] [+are]"),
            ("a\nc", "a\nb\nc", "a\n[+b↵]\nc"),
        ] {
            assert_eq!(view(old, new), expected, "{old:?} {new:?}");
        }
    }

    #[test]
    fn an_undone_change_shows_the_users_own_words() {
        let mut review = Review::new("we was at the the end", "Yes, we were at the end").unwrap();
        assert_eq!((review.total(), review.accepted()), (3, 3));
        for change in 0..3 {
            review.toggle(change);
        }
        let shown = lines(&mut review, 100_000.0);
        assert_eq!(shown, ["[=(not added)] we [=was] at the [=the] end"]);
        assert_eq!(review.text(), "we was at the the end");
        review.toggle(1);
        assert_eq!(review.accepted(), 1);
        assert_eq!(review.text(), "we were at the the end");
        review.toggle(99);
        assert_eq!(review.accepted(), 1);
    }

    #[test]
    fn lines_break_as_in_normal_text() {
        let mut review = Review::new("one two, three four", "one two, three four").unwrap();
        assert_eq!(lines(&mut review, 90.0), ["one two,", "three", "four"]);
        // The comma stays with the marked word, and so does the bracket.
        let mut review = Review::new("say (yess), or no", "say (yes), or no").unwrap();
        assert_eq!(
            lines(&mut review, 150.0),
            ["say ([-yess]", "[+yes]), or no"]
        );
        let mut review = Review::new("今日「学校」へ、", "今日「学校」へ、").unwrap();
        assert_eq!(lines(&mut review, 60.0), ["今日", "「学校」", "へ、"]);
        // Longer than a line, and never within a character.
        let family = "👨‍👩‍👧".repeat(5);
        let mut review = Review::new(&family, &family).unwrap();
        for line in lines(&mut review, 120.0) {
            assert_eq!(line.replace("👨‍👩‍👧", ""), "");
        }
    }

    #[test]
    fn nothing_is_lost_or_overlaps_at_any_width() {
        let old = "The workshop were held in the old-fashioned library , wich has recieved over 400 visitors.\n\n日本語わ難しいです。 Supercalifragilisticexpialidocious end";
        let new = "The workshop was held in the old-fashioned library, which has received over 400 visitors.\n\n日本語は難しいです。 Supercalifragilisticexpialidocious, the end";
        let mut review = Review::new(old, new).unwrap();
        review.toggle(1);
        let words = |lines: Vec<String>| lines.concat().replace(' ', "");
        // A span that goes on in the next line has two marks there.
        let plain = |lines: Vec<String>| words(lines).replace(['[', ']', '-', '+', '='], "");
        let whole = plain(lines(&mut review, 100_000.0));
        for width in (60..900).step_by(7) {
            assert_eq!(plain(lines(&mut review, width as f32)), whole, "{width}");
        }
    }

    #[test]
    fn a_screen_reader_hears_every_change_once() {
        let old = "we was going home yesterday the the end a  b";
        let new = "we were not going back home yesterday the end a b";
        let mut review = Review::new(old, new).unwrap();
        for width in [120.0, 1_000.0] {
            let marks = review.layout(width, measure);
            let labels: Vec<_> = marks
                .iter()
                .filter_map(|m| m.first.as_ref())
                .map(|f| &f.label)
                .collect();
            assert_eq!(
                labels,
                [
                    "Removed was, added were not",
                    "Added back",
                    "Removed the",
                    "Removed space"
                ]
            );
        }
    }

    #[test]
    fn some_texts_are_shown_without_a_comparison() {
        assert!(Review::new("שלום עולם", "שלום, עולם").is_none());
        let same = Review::new("fine\n", "fine").unwrap();
        assert_eq!((same.total(), same.marked), (0, false));
        assert_eq!(same.text(), "fine\n");
        let old = (0..60).map(|i| format!("w{i} ")).collect::<String>();
        let new = old.replace("5", "x").replace("7", "y");
        assert!(!Review::new(&old, &new).unwrap().marked, "a large rewrite");
    }
}
