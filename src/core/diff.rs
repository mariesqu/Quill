//! Compares a text with its corrected version, word by word, so that each
//! change can be shown, kept or undone on its own.
//!
//! The two texts are cut into words, single punctuation marks and single white
//! space characters. What is common is found with Myers' algorithm; what is
//! left between it are the changes. Neighbouring words that changed together
//! are one change. A change replaces a piece of the one text by a piece of the
//! other, with all the white space in it, and what is around it is the same in
//! both. So however the user mixes them, the spacing at each place is that of
//! the original or that of the result.

use std::collections::HashMap;
use std::ops::Range;

/// Longer texts are not compared. In a release build the marks of 1,000 words
/// appeared after 20 ms, but those of 5,000 only after 400 ms, and nobody goes
/// through so many changes one by one.
const MAX_WORDS: usize = 2_000;
/// Nor are texts that differ in more places. The time grows with the length
/// times this number, and the memory with its square: 8 MB at most.
const MAX_EDITS: usize = 2_000;
/// Fewer changed words are worth marking even if they are the whole text.
const FEW_WORDS: usize = 10;

/// A piece of both texts, and whether it is a change.
#[derive(Debug, Clone, PartialEq)]
struct Part {
    old: Range<usize>,
    new: Range<usize>,
    is_change: bool,
}

#[derive(Debug, Clone)]
pub struct Comparison {
    old: String,
    new: String,
    parts: Vec<Part>,
    is_large: bool,
}

/// `number` counts the changes from 0. Other pieces are the same in both
/// texts, except for the kind of their line endings and for white space around
/// the whole text: a model does not keep these, and there is nothing to decide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece<'a> {
    pub number: Option<usize>,
    pub old: &'a str,
    pub new: &'a str,
}

impl Comparison {
    pub fn pieces(&self) -> impl Iterator<Item = Piece<'_>> {
        let mut changes = 0..;
        self.parts.iter().map(move |part| Piece {
            number: if part.is_change { changes.next() } else { None },
            old: &self.old[part.old.clone()],
            new: &self.new[part.new.clone()],
        })
    }

    /// How many changes there are.
    pub fn changes(&self) -> usize {
        self.parts.iter().filter(|p| p.is_change).count()
    }

    /// Whether so much changed that the marks are harder to read than the
    /// result: more than a quarter of the words.
    pub fn is_large(&self) -> bool {
        self.is_large
    }

    /// The text without the changes that are `undone`. With all of them undone
    /// it is exactly the original, and with none exactly the result. Without
    /// any change it is the original.
    pub fn text(&self, undone: &[bool]) -> String {
        let is_undone = |number: usize| undone.get(number).copied().unwrap_or(false);
        let changes = self.changes();
        if (0..changes).all(is_undone) {
            return self.old.clone();
        }
        let piece = |p: Piece<'_>| match p.number {
            Some(number) if is_undone(number) => p.old.to_string(),
            _ => p.new.to_string(),
        };
        self.pieces().map(piece).collect()
    }
}

/// Compare a text with its corrected version. `None` if the marks would take
/// too long or say nothing: see the limits above, and when two thirds of the
/// words changed.
pub fn compare(old: &str, new: &str) -> Option<Comparison> {
    let (old_words, new_words) = (inner(old), inner(new));
    let a = tokens(old, old_words.clone())?;
    let b = tokens(new, new_words.clone())?;
    let changes = changes(old, new, &a, &b)?;

    let words = |tokens: &[Token]| tokens.iter().filter(|t| t.is_word()).count();
    let count = |side: fn(&Change) -> &Range<usize>, tokens: &[Token]| -> usize {
        changes
            .iter()
            .map(|c| words(&tokens[side(c).clone()]))
            .sum()
    };
    let changed = count(|c| &c.old, &a).max(count(|c| &c.new, &b));
    let all = words(&a);
    if changed > FEW_WORDS && 3 * changed > 2 * all {
        return None;
    }

    let mut parts = Vec::with_capacity(2 * changes.len() + 3);
    let mut add = |old: Range<usize>, new: Range<usize>, is_change| {
        if !old.is_empty() || !new.is_empty() {
            parts.push(Part {
                old,
                new,
                is_change,
            });
        }
    };
    add(0..old_words.start, 0..new_words.start, false);
    let (mut old_end, mut new_end) = (old_words.start, new_words.start);
    let at = |tokens: &[Token], i: usize, end: usize| tokens.get(i).map_or(end, |t| t.at.start);
    for change in &changes {
        let old = at(&a, change.old.start, old_words.end)..at(&a, change.old.end, old_words.end);
        let new = at(&b, change.new.start, new_words.end)..at(&b, change.new.end, new_words.end);
        add(old_end..old.start, new_end..new.start, false);
        (old_end, new_end) = (old.end, new.end);
        add(old, new, true);
    }
    add(old_end..old_words.end, new_end..new_words.end, false);
    add(old_words.end..old.len(), new_words.end..new.len(), false);
    Some(Comparison {
        old: old.into(),
        new: new.into(),
        parts,
        is_large: changed > FEW_WORDS && 4 * changed > all,
    })
}

/// The text without the white space around it.
fn inner(text: &str) -> Range<usize> {
    let start = text.len() - text.trim_start().len();
    start..start + text.trim().len()
}

// ── Words ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    LineBreak,
    Space,
    Word,
    /// Written without spaces, but at least a run of these is one word.
    Katakana,
    /// Written without spaces, so every character is a token of its own.
    Ideograph,
    Punctuation,
}

struct Token {
    at: Range<usize>,
    kind: Kind,
}

impl Token {
    fn is_word(&self) -> bool {
        matches!(self.kind, Kind::Word | Kind::Katakana | Kind::Ideograph)
    }
}

/// Of Chinese and Japanese, which have no spaces between words. Lines may be
/// broken anywhere in them.
pub fn is_ideograph(c: char) -> bool {
    matches!(c,
        '\u{3005}'..='\u{3007}' | '\u{3041}'..='\u{309f}' | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}')
        || is_katakana(c)
}

fn is_katakana(c: char) -> bool {
    matches!(c, '\u{30a1}'..='\u{30fa}' | '\u{30fc}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}'
        | '\u{ff66}'..='\u{ff9f}')
}

fn kind(grapheme: &str) -> Kind {
    match grapheme.chars().next() {
        _ if matches!(grapheme, "\n" | "\r" | "\r\n") => Kind::LineBreak,
        // With an accent on it, a space is something to see.
        Some(c) if c.is_whitespace() && grapheme.len() == c.len_utf8() => Kind::Space,
        Some(c) if is_katakana(c) => Kind::Katakana,
        Some(c) if is_ideograph(c) => Kind::Ideograph,
        Some(c) if c.is_alphanumeric() || c == '_' => Kind::Word,
        _ => Kind::Punctuation,
    }
}

/// `None` if there are too many.
fn tokens(text: &str, range: Range<usize>) -> Option<Vec<Token>> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut graphemes = graphemes(&text[range.clone()]).peekable();
    let mut start = range.start;
    // What the last word ends with, if it can go on.
    let mut last = "";
    while let Some(grapheme) = graphemes.next() {
        let end = start + grapheme.len();
        let this = kind(grapheme);
        let next = graphemes.peek().copied().unwrap_or_default();
        let is_inside = match grapheme {
            "'" | "’" | "-" | "\u{2010}" | "\u{2011}" | "." => kind(next) == Kind::Word,
            "," => is_digit(last) && is_digit(next),
            _ => false,
        };
        match tokens.last_mut() {
            Some(word)
                if !last.is_empty()
                    && (word.kind == this || word.kind == Kind::Word && is_inside) =>
            {
                word.at.end = end;
            }
            _ => tokens.push(Token {
                at: start..end,
                kind: this,
            }),
        }
        let goes_on = matches!(this, Kind::Word | Kind::Katakana) || is_inside;
        last = if goes_on && tokens.last().is_some_and(Token::is_word) {
            grapheme
        } else {
            ""
        };
        // About two tokens per word: itself and a space.
        if tokens.len() > 5 * MAX_WORDS / 2 {
            return None;
        }
        start = end;
    }
    Some(tokens)
}

fn is_digit(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit())
}

/// The characters as a reader counts them: with their accents, and an emoji
/// with everything that belongs to it.
pub fn graphemes(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let mut chars = rest.char_indices();
        let (_, first) = chars.next()?;
        let mut last = first;
        let mut is_flag = is_regional(first);
        let end = chars.find(|(_, c)| {
            let joins = match *c {
                '\n' => first == '\r' && last == '\r',
                _ if first.is_control() || c.is_whitespace() => false,
                c if extends(c) => true,
                c if is_regional(c) => std::mem::take(&mut is_flag) && last == first,
                c => last == '\u{200d}' && !c.is_alphanumeric() && !c.is_ascii(),
            };
            last = *c;
            !joins
        });
        let (grapheme, after) = rest.split_at(end.map_or(rest.len(), |(at, _)| at));
        rest = after;
        Some(grapheme)
    })
}

/// Half of a flag.
fn is_regional(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

/// Whether this belongs to the character before it.
fn extends(c: char) -> bool {
    if c < '\u{300}' {
        return c == '\u{ad}'; // a soft hyphen
    }
    match c {
        // The marks of half-width katakana, skin tones, and what is between the first and the last consonant of
        // a Korean syllable written in single letters.
        '\u{ff9e}'
        | '\u{ff9f}'
        | '\u{1f3fb}'..='\u{1f3ff}'
        | '\u{1160}'..='\u{11ff}'
        | '\u{d7b0}'..='\u{d7ff}' => true,
        // Vowel signs of Thai, Lao, Burmese and Khmer, which have no spaces
        // between words either. In other scripts they are always inside one.
        '\u{e33}'
        | '\u{eb3}'
        | '\u{102b}'..='\u{103e}'
        | '\u{1056}'..='\u{1059}'
        | '\u{1062}'..='\u{1064}'
        | '\u{1067}'..='\u{106d}'
        | '\u{1083}'..='\u{108d}'
        | '\u{108f}'
        | '\u{109a}'..='\u{109c}'
        | '\u{17b6}'..='\u{17d3}' => true,
        // Glyphs that a font defines for itself.
        '\u{e000}'..='\u{f8ff}' => false,
        // The standard library escapes what cannot stand alone: marks that
        // combine, joiners and other characters that cannot be seen.
        c => !c.is_whitespace() && c.escape_debug().len() > 1,
    }
}

// ── Changes ───────────────────────────────────────────────────────────────────

/// Tokens of the original that others in the result take the place of.
#[derive(Debug, Clone)]
struct Change {
    old: Range<usize>,
    new: Range<usize>,
}

fn changes(old: &str, new: &str, a: &[Token], b: &[Token]) -> Option<Vec<Change>> {
    // Numbers are faster to compare.
    let mut ids = HashMap::new();
    let mut number = |text: &str, tokens: &[Token]| -> Vec<usize> {
        let id = |t: &Token| {
            let word = match t.kind {
                // The same one, whatever the system writes for it.
                Kind::LineBreak => "\n",
                _ => &text[t.at.clone()],
            };
            let next = ids.len();
            *ids.entry(word.to_string()).or_insert(next)
        };
        tokens.iter().map(id).collect()
    };
    let (x, y) = (number(old, a), number(new, b));
    let mut changes = edits(&x, &y)?;

    // Where a repeated word was removed or added, the last one of them is
    // marked, and with a word the space behind it.
    for i in 0..changes.len() {
        let end = changes.get(i + 1).map_or(x.len(), |next| next.old.start);
        let change = &mut changes[i];
        let (range, ids) = match (change.old.is_empty(), change.new.is_empty()) {
            (false, true) => (change.old.clone(), &x),
            (true, false) => (change.new.clone(), &y),
            _ => continue,
        };
        let room = end - change.old.end;
        let is_same = |i: &usize| ids[range.start + i] == ids[range.end + i];
        let by = (0..room).take_while(is_same).count();
        for side in [&mut change.old, &mut change.new] {
            *side = side.start + by..side.end + by;
        }
    }

    // Words next to each other are one change.
    let mut merged: Vec<Change> = Vec::with_capacity(changes.len());
    for change in changes {
        match merged.last_mut() {
            Some(last)
                if a[last.old.end..change.old.start]
                    .iter()
                    .all(|t| t.kind == Kind::Space) =>
            {
                last.old.end = change.old.end;
                last.new.end = change.new.end;
            }
            _ => merged.push(change),
        }
    }
    Some(merged)
}

/// The smallest set of tokens to remove and to add, with Myers' algorithm: in
/// round `d` it finds how far `d` of them lead on each diagonal. `None` if
/// that takes more than `MAX_EDITS`.
fn edits(x: &[usize], y: &[usize]) -> Option<Vec<Change>> {
    let start = x.iter().zip(y).take_while(|(x, y)| x == y).count();
    let (x, y) = (&x[start..], &y[start..]);
    let same_end = x.iter().rev().zip(y.iter().rev());
    let end = same_end.take_while(|(x, y)| x == y).count();
    let (x, y) = (&x[..x.len() - end], &y[..y.len() - end]);

    let limit = MAX_EDITS.min(x.len() + y.len()) as isize;
    // How far into `x` each diagonal leads. Diagonal `k` is where `x` is `k`
    // tokens ahead of `y`.
    let mut furthest = vec![0; 2 * limit as usize + 3];
    let at = |k: isize| (k + limit + 1) as usize;
    // What each round found, on the diagonals from `-d` to `d` it looked at.
    let mut rounds: Vec<Vec<u32>> = Vec::new();
    let last = (0..=limit).find(|&d| {
        for k in (-d..=d).step_by(2) {
            let (before, after) = (furthest[at(k - 1)], furthest[at(k + 1)]);
            let adds = k == -d || (k != d && before < after);
            let mut i = if d == 0 || adds { after } else { before + 1 };
            while i < x.len() && y.get((i as isize - k) as usize) == Some(&x[i]) {
                i += 1;
            }
            furthest[at(k)] = i;
            if i >= x.len() && i as isize - k >= y.len() as isize {
                return true;
            }
        }
        let round = (-d..=d).step_by(2).map(|k| furthest[at(k)] as u32);
        rounds.push(round.collect());
        false
    })?;

    // Follow the way back.
    let mut changes: Vec<Change> = Vec::new();
    let mut k = x.len() as isize - y.len() as isize;
    for d in (1..=last).rev() {
        let round = &rounds[d as usize - 1];
        let reached = |k: isize| round[((k + d - 1) / 2) as usize] as usize;
        let adds = k == -d || (k != d && reached(k - 1) < reached(k + 1));
        k += if adds { 1 } else { -1 };
        let i = start + reached(k);
        let j = (i as isize - k) as usize;
        let edit = Change {
            old: i..i + usize::from(!adds),
            new: j..j + usize::from(adds),
        };
        match changes.last_mut() {
            Some(next) if edit.old.end == next.old.start && edit.new.end == next.new.start => {
                next.old.start = edit.old.start;
                next.new.start = edit.new.start;
            }
            _ => changes.push(edit),
        }
    }
    changes.reverse();
    Some(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces, with the changes as `[old|new]`.
    fn marked(old: &str, new: &str) -> String {
        let comparison = compare(old, new).expect("worth comparing");
        let piece = |p: Piece<'_>| match p.number {
            Some(_) => format!("[{}|{}]", p.old, p.new),
            None => p.new.to_string(),
        };
        comparison.pieces().map(piece).collect()
    }

    fn check(cases: &[(&str, &str, &str)]) {
        for (old, new, expected) in cases {
            assert_eq!(marked(old, new), *expected, "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn the_text_of_the_design_has_its_six_changes() {
        let old = "The workshop were held in the old library, which has recieved over 400 visitors since it’s reopening. Participants learned how to repair bindings, and each of them have taken home a restored book. We hope to run it again in spring, if the the funding allow it.";
        let new = "The workshop was held in the old library, which has received over 400 visitors since its reopening. Participants learned how to repair bindings, and each of them has taken home a restored book. We hope to run it again in spring, if the funding allows it.";
        assert_eq!(marked(old, new), "The workshop [were|was] held in the old library, which has [recieved|received] over 400 visitors since [it’s|its] reopening. Participants learned how to repair bindings, and each of them [have|has] taken home a restored book. We hope to run it again in spring, if the [the |]funding [allow|allows] it.");
    }

    #[test]
    fn words_punctuation_and_spaces_are_changes_of_their_own() {
        check(&[
            ("the same", "the same", "the same"),
            ("yes but no", "yes, but no", "yes[|,] but no"),
            (
                "it works , mostly",
                "it works, mostly",
                "it works[ |], mostly",
            ),
            ("two  spaces", "two spaces", "two [ |]spaces"),
            ("I didnt go", "I didn't go", "I [didnt|didn't] go"),
            (
                "a well known one",
                "a well-known one",
                "a [well known|well-known] one",
            ),
            (
                "costs 1000 now",
                "costs 1,000 now",
                "costs [1000|1,000] now",
            ),
            (
                "an end.Next one",
                "an end. Next one",
                "an [end.Next|end. Next] one",
            ),
            ("one three", "one two three", "one [|two ]three"),
            ("one two", "one", "one[ two|]"),
            ("one", "one two", "one[| two]"),
            ("so so good", "so good", "so [so |]good"),
        ]);
    }

    #[test]
    fn words_next_to_each_other_change_together() {
        check(&[
            // Neither half makes sense without the other.
            (
                "it did arrive, could you",
                "it did arrived. Could you",
                "it did [arrive, could|arrived. Could] you",
            ),
            (
                "it have now replied us and left",
                "it has already replied to us and left",
                "it [have now|has already] replied [|to ]us and left",
            ),
            (
                "one bad\nbad two",
                "one good\ngood two",
                "one [bad|good]\n[bad|good] two",
            ),
        ]);
    }

    #[test]
    fn texts_without_spaces_are_compared_by_character() {
        check(&[
            (
                "昨日わ学校え行きました。",
                "昨日は学校へ行きました。",
                "昨日[わ|は]学校[え|へ]行きました。",
            ),
            (
                "新しいコンピュータを買った",
                "新しいコンピューターを買った",
                "新しい[コンピュータ|コンピューター]を買った",
            ),
            (
                "我门希望确认预定",
                "我们希望确认预订",
                "我[门|们]希望确认预[定|订]",
            ),
            (
                "오늘은 날시가 좋네요",
                "오늘은 날씨가 좋네요",
                "오늘은 [날시가|날씨가] 좋네요",
            ),
        ]);
    }

    #[test]
    fn what_a_reader_sees_as_one_character_stays_whole() {
        check(&[
            ("it is ok 👍", "it is ok 👍🏽", "it is ok [👍|👍🏽]"),
            ("we 👩‍👩‍👧 go", "we 👩‍👩‍👦 go", "we [👩‍👩‍👧|👩‍👩‍👦] go"),
            ("to 🇫🇷🇩🇪 now", "to 🇫🇷🇮🇹 now", "to 🇫🇷[🇩🇪|🇮🇹] now"),
            // One with an accent of its own, one with a combining one.
            (
                "un caf\u{e9} noir",
                "un cafe\u{301} noir",
                "un [caf\u{e9}|cafe\u{301}] noir",
            ),
        ]);
        let all: Vec<_> = graphemes("e\u{301}🇫🇷🇩🇪👨‍👩‍👧x\r\n\u{301}か\u{3099}ที่กำ1️⃣").collect();
        assert_eq!(
            all,
            [
                "e\u{301}",
                "🇫🇷",
                "🇩🇪",
                "👨‍👩‍👧",
                "x",
                "\r\n",
                "\u{301}",
                "か\u{3099}",
                "ที่",
                "กำ",
                "1️⃣"
            ]
        );
    }

    /// `extends` relies on how the standard library escapes characters.
    #[test]
    fn everything_that_unicode_calls_combining_belongs_to_the_character_before() {
        let extend = regex::Regex::new(r"^\p{Grapheme_Cluster_Break=Extend}$").unwrap();
        for c in char::MIN..=char::MAX {
            if extend.is_match(c.encode_utf8(&mut [0; 4])) {
                assert!(extends(c), "{c:?} {:x}", c as u32);
            }
        }
        for c in "aé 한あ漢ア、。！ー1️👍→“”‘’…—🇫\u{3000}\u{a0}\u{f8ff}".chars()
        {
            assert_eq!(extends(c), c == '\u{fe0f}', "{c:?}");
        }
    }

    #[test]
    fn line_endings_and_outer_space_are_kept_but_are_no_changes() {
        let old = " \tone\r\ntwo is\r\n";
        let same = compare(old, "one\ntwo is").unwrap();
        assert_eq!((same.changes(), same.text(&[])), (0, old.into()));

        let new = "one\ntwo are";
        let c = compare(old, new).unwrap();
        assert_eq!(c.changes(), 1);
        assert_eq!(c.text(&[false]), new);
        assert_eq!(c.text(&[true]), old);
        // Another number of them is one.
        assert_eq!(marked("a\r\nb", "a\n\nb"), "a\n[|\n]b");
        assert_eq!(marked("a\nb", "a b"), "a[\n| ]b");
    }

    #[test]
    fn a_large_change_is_told_apart_and_a_new_text_is_not_compared() {
        let count = |n: usize| (0..n).map(|i| format!("w{i} ")).collect::<String>();
        let old = count(100);
        let change = |n: usize| {
            let word = |(i, w): (usize, &str)| {
                let is_other = i * n % 100 < n;
                if is_other {
                    "other ".into()
                } else {
                    format!("{w} ")
                }
            };
            old.split_whitespace()
                .enumerate()
                .map(word)
                .collect::<String>()
        };
        for (changed, large) in [
            (20, Some(false)),
            (30, Some(true)),
            (60, Some(true)),
            (70, None),
        ] {
            let c = compare(&old, &change(changed));
            assert_eq!(c.map(|c| c.is_large()), large, "{changed}");
        }
        // In a short text the marks are always easy to read.
        let short = compare("we was hapy", "We were happy.").unwrap();
        assert!(!short.is_large());
        assert_eq!(compare("", "").unwrap().changes(), 0);
    }

    #[test]
    fn long_texts_have_a_limit() {
        let text = |n: usize| (0..n).map(|i| format!("w{i} ")).collect::<String>();
        let old = text(MAX_WORDS);
        assert_eq!(
            compare(&old, &old.replace("w77 ", "x ")).unwrap().changes(),
            1
        );
        assert!(compare(&text(2 * MAX_WORDS), &old).is_none());
        assert!(compare(&old, &text(2 * MAX_WORDS)).is_none());
        // Too many different places.
        let other = (1..=6).fold(old.clone(), |text, digit| {
            text.replace(&format!("{digit} "), &format!("x{digit} "))
        });
        assert!(compare(&old, &other).is_none());
    }

    /// Numbers that look random, and are the same in every run.
    struct Random(u64);
    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
        fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[self.below(from.len())]
        }
        fn text(&mut self, from: &[&str], n: usize) -> Vec<String> {
            (0..n).map(|_| self.pick(from).to_string()).collect()
        }
        /// Remove, add and replace some of `pieces`.
        fn edited(&mut self, pieces: &[String], from: &[&str]) -> Vec<String> {
            let often = 2 + self.below(12);
            let mut out = Vec::new();
            for piece in pieces {
                match self.below(often) {
                    0 => match self.below(3) {
                        0 => {}
                        1 => out.push(self.pick(from).to_string()),
                        _ => out.extend([piece.clone(), self.pick(from).to_string()]),
                    },
                    _ => out.push(piece.clone()),
                }
            }
            out
        }
    }

    #[test]
    fn accepting_all_gives_the_result_and_undoing_all_the_original() {
        const ANY: &[&str] = &[
            "a",
            "The",
            "word",
            "it’s",
            "didn't",
            "1,000",
            "3.5",
            "well-known",
            " ",
            " ",
            " ",
            "  ",
            "\t",
            "\u{a0}",
            "\u{3000}",
            "\n",
            "\r\n",
            "\r",
            "\n\n",
            ",",
            ".",
            "…",
            "?!",
            "“",
            "”",
            "(",
            "👍",
            "👍🏽",
            "👨‍👩‍👧",
            "🇫🇷",
            "🇫",
            "1️⃣",
            "e\u{301}",
            "\u{301}",
            "\u{200d}",
            "\u{ad}",
            "\u{feff}",
            "é",
            "日本",
            "は",
            "カタカナ",
            "。",
            "你好",
            "안녕",
            "ที่",
            "नमस्ते",
            "שלום",
            "مرحبا",
            "𝒳",
            "\0",
            "ß",
        ];
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut compared = 0;
        for _ in 0..20_000 {
            let n = random.below(40);
            let old = random.text(ANY, n);
            let new = random.edited(&old, ANY).concat();
            let old = old.concat();
            let Some(c) = compare(&old, &new) else {
                continue;
            };
            compared += 1;
            let sides = |side: fn(Piece<'_>) -> String| c.pieces().map(side).collect::<String>();
            assert_eq!(sides(|p| p.old.into()), old);
            assert_eq!(sides(|p| p.new.into()), new);
            let changes = c.changes();
            assert_eq!(c.text(&vec![true; changes]), old);
            if changes > 0 {
                assert_eq!(c.text(&vec![false; changes]), new);
            } else {
                assert_eq!(
                    old.split_whitespace().collect::<String>(),
                    new.split_whitespace().collect::<String>()
                );
            }
            for p in c.pieces().filter(|p| p.number.is_some()) {
                assert_ne!(p.old, p.new);
            }
        }
        assert!(compared > 15_000, "{compared}");
    }

    /// Whatever is chosen, two neighbours in the text are neighbours in the
    /// original or in the result as well. So no space is doubled or lost, and
    /// none comes before a comma.
    #[test]
    fn every_mix_of_choices_keeps_the_spacing() {
        const WORDS: &[&str] = &[
            "the", "a", "book", "was", "were", "it's", "good", "and", "I", "日本", "は",
        ];
        let mut random = Random(42);
        let text = |random: &mut Random, words: Vec<String>| {
            let mut text = String::new();
            for (i, word) in words.iter().enumerate() {
                if i > 0 {
                    text.push_str(random.pick(&[" ", " ", " ", " ", ", ", ". ", "\n"]));
                }
                text.push_str(word);
            }
            text
        };
        let pairs = |text: &str| -> Vec<(String, String)> {
            let all: Vec<_> = tokens(text, 0..text.len()).unwrap();
            let all: Vec<_> = all.iter().map(|t| text[t.at.clone()].to_string()).collect();
            all.windows(2)
                .map(|w| (w[0].clone(), w[1].clone()))
                .collect()
        };
        let mut mixed = 0;
        for _ in 0..5_000 {
            let n = 2 + random.below(25);
            let words = random.text(WORDS, n);
            let new = random.edited(&words, WORDS);
            let (old, new) = (text(&mut random, words), text(&mut random, new));
            let Some(c) = compare(&old, &new) else {
                continue;
            };
            let undone: Vec<bool> = (0..c.changes()).map(|_| random.below(2) == 0).collect();
            let chosen = c.text(&undone);
            let known = [pairs(&old), pairs(&new)].concat();
            for pair in pairs(&chosen) {
                assert!(
                    known.contains(&pair),
                    "{pair:?}\n{old:?}\n{new:?}\n{chosen:?}"
                );
            }
            mixed += usize::from(chosen != old && chosen != new);
        }
        assert!(mixed > 1_000, "{mixed}");
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn measure() {
        for words in [100, 1_000, 2_000, 5_000] {
            for (name, every) in [("few changes", 20), ("many changes", 4)] {
                let word = |i: usize| format!("word{} ", i * 7919 % 1500);
                let old: String = (0..words).map(word).collect();
                let edited = |i| {
                    if i % every == 0 {
                        format!("new{i} ")
                    } else {
                        word(i)
                    }
                };
                let new: String = (0..words).map(edited).collect();
                let mut times: Vec<_> = (0..21)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        let c = compare(&old, &new);
                        (start.elapsed(), c.map(|c| c.changes()))
                    })
                    .collect();
                times.sort();
                println!("{words} words, {name}: {:?}, {:?}", times[10], times[20].0);
            }
        }
    }
}
