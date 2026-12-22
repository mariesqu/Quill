//! The one owner of the user's clipboard content while Quill borrows the
//! clipboard: for a Cmd+C, or for the text of a Cmd+V.
//!
//! The content is saved completely, or the clipboard is not touched. From
//! then on [`Custody`] holds it until it is back, or until somebody else has
//! copied something newer.
//!
//! macOS does not say who wrote to the clipboard. New content is taken for
//! the copy Quill asked for only if the user has not pressed a key or a mouse
//! button since. Otherwise it is theirs, and stays.
//!
//! Every step that looks at the clipboard and acts on it runs as one closure
//! on the main thread, so that steps cannot interleave. Only the holder of the
//! turn changes what is held; [`Custody::close`] is the one exception.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};

use super::pasteboard::{temporary_text, Board, Items, Outline, Replaced};

/// Longest wait for the app to react to Cmd+C. All of it is spent only when
/// nothing is selected.
pub const COPY_TIMEOUT: Duration = Duration::from_millis(250);
/// Longest wait for content after an app has cleared the clipboard.
const CONTENT_TIMEOUT: Duration = Duration::from_millis(100);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// How long after Cmd+C a copy may still arrive and be undone.
pub const LATE_COPY_WINDOW: Duration = Duration::from_secs(2);
/// Time the target app gets to read the pasted text.
pub const PASTE_RESTORE_DELAY: Duration = Duration::from_millis(500);
/// How often [`Custody::tend`] looks while something is held.
const TEND_INTERVAL: Duration = Duration::from_millis(50);
/// Doubles with every failure, up to 64 times this.
const RETRY_DELAY: Duration = Duration::from_millis(50);
/// About 45 seconds. The content is kept even then, for the next operation.
const MAX_FAILURES: u32 = 20;
/// Longest wait for a clipboard that keeps changing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

/// The system around [`Custody`]; tests replace it.
pub trait Platform {
    /// Run `work` on the main thread. An error means it did not run.
    fn on_main<R: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Board) -> R + Send + 'static,
    ) -> Result<R>;
    /// May wait for another app, up to a deadline; never on the main thread.
    fn read_all(&self, outline: &Outline) -> Result<Items>;
    fn read_text(&self, outline: &Outline) -> Result<String>;
    fn now(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}

struct Held {
    /// The user's content.
    items: Items,
    /// Change count of what Quill knows to be on the clipboard.
    count: isize,
    /// When to put the content back. `None` while it is on the clipboard.
    due: Option<Duration>,
    /// Failed attempts of the current operation to put it back.
    failures: u32,
    copies: Option<ExpectedCopies>,
}

/// Quill has sent Cmd+C, and results may arrive until `until`.
struct ExpectedCopies {
    until: Duration,
    /// [`Board::user_actions`] when the operation started.
    actions: u32,
    /// How many of them have not arrived yet.
    missing: u32,
    /// The texts of those that have. An app may write one more than once.
    texts: Vec<String>,
    /// Since when the clipboard holds something new, but no text or file.
    changed_at: Option<Duration>,
}

/// What changed on the clipboard since [`Held::count`].
enum Change {
    None,
    /// Too early to say: apps clear the clipboard and add the text later.
    Filling,
    /// Newer content of the user or another app. It stays.
    Theirs,
    /// Probably a copy Quill asked for.
    Copy(Outline),
}

impl Held {
    fn look(&mut self, board: &dyn Board) -> Change {
        if board.count() == self.count {
            return Change::None;
        }
        // Read after the count, so that the key press behind a copy that has
        // been counted is always included.
        let actions = board.user_actions();
        let Some(copies) = self.copies.as_mut().filter(|c| c.actions == actions) else {
            return Change::Theirs;
        };
        let outline = board.outline();
        if let Ok(outline) = &outline {
            if outline.is_not_a_selection() {
                return Change::Theirs;
            }
            if outline.has_text() || outline.has_files() {
                return Change::Copy(outline.clone());
            }
        }
        let now = board.now();
        if now - *copies.changed_at.get_or_insert(now) < CONTENT_TIMEOUT {
            return Change::Filling;
        }
        match outline {
            Ok(outline) => Change::Copy(outline),
            Err(e) => {
                tracing::warn!("unknown new clipboard content stays: {e:#}");
                Change::Theirs
            }
        }
    }

    /// Put the user's content back over the content with count `over`. `false`
    /// if that has changed: the next look decides about the newer content.
    fn put_back(&mut self, board: &dyn Board, over: isize) -> bool {
        match board.replace(&self.items, over) {
            Replaced::Written(count) => {
                self.count = count;
                self.due = None;
                self.failures = 0;
                if let Some(copies) = &mut self.copies {
                    copies.changed_at = None;
                }
            }
            Replaced::Changed => return false,
            Replaced::Refused { count, error } => {
                tracing::warn!("could not put the clipboard back yet: {error:#}");
                self.count = count;
                self.due = Some(board.now() + RETRY_DELAY * (1 << self.failures.min(6)));
                self.failures += 1;
            }
        }
        true
    }
}

/// What the holder of the turn has to do next.
enum Next {
    /// Nothing is held: what is on the clipboard is the user's.
    Save,
    /// The content is held, and nothing unknown is on the clipboard.
    Ready,
    /// Look again in a moment.
    Wait,
    /// Read the text of this copy, then undo it.
    Undo(Outline),
}

#[derive(Default)]
struct Ledger {
    held: Option<Held>,
    /// A thread runs [`Custody::tend`].
    tended: bool,
    /// Quill is quitting: nothing may be written any more.
    closed: bool,
}

impl Ledger {
    /// Do everything that is due and needs no reading.
    fn review(&mut self, board: &dyn Board) -> Next {
        let Some(held) = &mut self.held else {
            return Next::Save;
        };
        match held.look(board) {
            Change::Theirs => {
                tracing::debug!("newer clipboard content stays");
                self.held = None;
                return Next::Save;
            }
            Change::Copy(outline) => return Next::Undo(outline),
            Change::Filling => return Next::Wait,
            Change::None => {}
        }
        if held.due.is_some_and(|due| due <= board.now()) {
            held.put_back(board, held.count);
            return Next::Wait;
        }
        held.copies.take_if(|copies| copies.until <= board.now());
        if held.copies.is_none() && held.due.is_none() {
            self.held = None;
            return Next::Save;
        }
        Next::Ready
    }

    /// Undo the copy with count `over` and this `text`, unless it turns out to
    /// be somebody else's. `false` if the content has changed again.
    fn undo(&mut self, board: &dyn Board, over: isize, text: Option<String>) -> bool {
        let Some(held) = &mut self.held else {
            return true;
        };
        if board.count() != over {
            return false;
        }
        let actions = board.user_actions();
        let known = |copies: &ExpectedCopies| copies.texts.iter().any(|t| Some(t) == text.as_ref());
        let ours = |copies: &ExpectedCopies| {
            copies.actions == actions && (copies.missing > 0 || known(copies))
        };
        if !held.copies.as_ref().is_some_and(ours) {
            tracing::debug!("newer clipboard content stays");
            self.held = None;
            return true;
        }
        if !held.put_back(board, over) {
            return false;
        }
        if let Some(copies) = held.copies.as_mut().filter(|copies| !known(copies)) {
            copies.missing -= 1;
            copies.texts.extend(text);
        }
        true
    }

    /// Put the content back at once and refuse everything from now on.
    fn close(&mut self, board: &dyn Board) -> Result<()> {
        self.closed = true;
        for _ in 0..3 {
            let Some(held) = &mut self.held else {
                return Ok(());
            };
            let over = match held.look(board) {
                Change::None if held.due.is_some() => held.count,
                Change::Filling => board.count(),
                // Nothing may be read here, so a second write of a known text
                // can't be told from newer content, and stays.
                Change::Copy(outline) if held.copies.as_ref().is_some_and(|c| c.missing > 0) => {
                    outline.count
                }
                _ => {
                    self.held = None;
                    return Ok(());
                }
            };
            held.put_back(board, over);
        }
        ensure!(
            self.held.as_ref().is_none_or(|held| held.due.is_none()),
            "the system refused to write to the clipboard"
        );
        self.held = None;
        Ok(())
    }
}

/// See the module documentation. Clones share the same state.
#[derive(Clone, Default)]
pub struct Custody {
    /// Locked for a whole capture, paste or restore, by workers only. The
    /// main thread must never wait for it: its owner waits for the main thread.
    turn: Arc<Mutex<()>>,
    /// Never locked across a call to the main thread.
    ledger: Arc<Mutex<Ledger>>,
}

impl Custody {
    /// Work on the ledger and the clipboard at once, unless Quill is quitting.
    fn step<R: Send + 'static>(
        &self,
        platform: &impl Platform,
        work: impl FnOnce(&mut Ledger, &dyn Board) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let ledger = Arc::clone(&self.ledger);
        platform.on_main(move |board| {
            let mut ledger = ledger.lock().unwrap();
            ensure!(!ledger.closed, "Quill is quitting");
            work(&mut ledger, board)
        })?
    }

    fn review(&self, platform: &impl Platform) -> Result<Next> {
        self.step(platform, |l, board| Ok(l.review(board)))
    }

    /// Read the text of the copy in `outline`, then undo the copy. `None` if
    /// the content has changed again, so that it has to be reviewed again.
    fn undo(
        &self,
        platform: &impl Platform,
        outline: &Outline,
    ) -> Result<Option<Result<Option<String>>>> {
        let (started, count) = (platform.now(), outline.count);
        let text = loop {
            if !outline.has_text() {
                break Ok(None);
            }
            match platform.read_text(outline) {
                Ok(text) => break Ok(Some(text)),
                // Some apps announce the text before they add it.
                Err(_) if platform.now() - started < CONTENT_TIMEOUT => {
                    platform.sleep(POLL_INTERVAL);
                }
                Err(e) => break Err(e),
            }
        };
        let known = text.as_ref().ok().cloned().flatten();
        let undone = self.step(platform, move |l, board| Ok(l.undo(board, count, known)))?;
        Ok(undone.then_some(text))
    }

    /// Make sure the content on the clipboard is saved, or fail without
    /// having touched it.
    fn hold(&self, platform: &impl Platform) -> Result<()> {
        let started = platform.now();
        while platform.now() - started < BUSY_TIMEOUT {
            match self.review(platform)? {
                Next::Ready => return Ok(()),
                Next::Wait => platform.sleep(POLL_INTERVAL),
                Next::Undo(outline) => {
                    self.undo(platform, &outline)?;
                }
                Next::Save => {
                    let outline = self.step(platform, |_, board| board.outline())?;
                    let count = outline.count;
                    let items = match platform.read_all(&outline) {
                        Ok(items) => items,
                        // Replaced while it was being read.
                        Err(_) if platform.on_main(move |b| b.count() != count)? => continue,
                        Err(e) => return Err(e),
                    };
                    let saved = self.step(platform, move |l, board| {
                        board.rehearse(&items)?;
                        let unchanged = board.count() == count;
                        l.held = unchanged.then_some(Held {
                            items,
                            count,
                            due: None,
                            failures: 0,
                            copies: None,
                        });
                        Ok(unchanged)
                    })?;
                    if saved {
                        return Ok(());
                    }
                }
            }
        }
        bail!("another app keeps using it")
    }

    /// Hold the content and run `work` in one step with a check that nothing
    /// has changed since.
    fn borrow<R: Send + 'static>(
        &self,
        platform: &impl Platform,
        work: impl Fn(&mut Held, &dyn Board) -> Result<Option<R>> + Send + Sync + 'static,
    ) -> Result<R> {
        if let Some(held) = &mut self.ledger.lock().unwrap().held {
            held.failures = 0;
        }
        let work = Arc::new(work);
        let started = platform.now();
        while platform.now() - started < BUSY_TIMEOUT {
            self.hold(platform)
                .context("your clipboard cannot be saved, so Quill did not use it")?;
            let work = Arc::clone(&work);
            let done = self.step(platform, move |l, board| match &mut l.held {
                Some(held) if held.count == board.count() => work(held, board),
                _ => Ok(None),
            })?;
            if let Some(done) = done {
                return Ok(done);
            }
            platform.sleep(POLL_INTERVAL);
        }
        bail!("another app keeps using the clipboard")
    }

    /// The text that `copy` puts on the clipboard, or `None` when it copies
    /// nothing but whitespace. `copy` runs on the main thread. Call [`Custody::tend`]
    /// afterwards, also after an error.
    pub fn capture(
        &self,
        platform: &impl Platform,
        copy: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> Result<Option<String>> {
        let _turn = self.turn.lock().unwrap();
        // From here on, so that a Cmd+C of the user just before ours counts.
        let actions = platform.on_main(|board| board.user_actions())?;
        self.borrow(platform, move |held, board| {
            ensure!(
                board.user_actions() == actions,
                "a key or mouse button was pressed meanwhile; try again"
            );
            copy()?;
            let earlier = held.copies.take();
            held.copies = Some(ExpectedCopies {
                until: board.now() + LATE_COPY_WINDOW,
                actions,
                missing: earlier.as_ref().map_or(0, |copies| copies.missing) + 1,
                texts: earlier.map_or_else(Vec::new, |copies| copies.texts),
                changed_at: None,
            });
            Ok(Some(()))
        })?;
        let copied_at = platform.now();

        loop {
            let waited = platform.now() - copied_at;
            match self.review(platform)? {
                Next::Undo(outline) => {
                    let Some(text) = self.undo(platform, &outline)? else {
                        continue;
                    };
                    if outline.has_files() || !(outline.has_text() || outline.is_empty()) {
                        bail!("files or an image are selected, and Quill works with text");
                    }
                    return text.map(|text| text.filter(|text| !text.trim().is_empty()));
                }
                Next::Save => bail!("the clipboard changed while a key or button was pressed or another app used it, \
                     so Quill left it alone; try again"),
                Next::Ready if waited >= COPY_TIMEOUT => return Ok(None),
                _ if waited >= BUSY_TIMEOUT => bail!("another app keeps using the clipboard"),
                Next::Ready | Next::Wait => platform.sleep(POLL_INTERVAL),
            }
        }
    }

    /// Put `text` on the clipboard and run `paste` on the main thread. Call
    /// [`Custody::tend`] afterwards, also after an error.
    pub fn paste(
        &self,
        platform: &impl Platform,
        text: &str,
        paste: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> Result<()> {
        let _turn = self.turn.lock().unwrap();
        let text = temporary_text(text);
        self.borrow(platform, move |held, board| {
            board.rehearse(&text)?;
            match board.replace(&text, held.count) {
                Replaced::Written(count) => {
                    held.count = count;
                    held.due = Some(board.now() + PASTE_RESTORE_DELAY);
                    if let Err(e) = paste() {
                        // Nobody is going to read the text.
                        held.put_back(board, count);
                        return Err(e);
                    }
                    Ok(Some(()))
                }
                Replaced::Changed => Ok(None),
                Replaced::Refused { count, error } => {
                    held.put_back(board, count);
                    Err(error)
                }
            }
        })
    }

    /// Finish in the background what the last operation left to do. `start`
    /// runs [`Custody::tend`] on a new thread. If there can be none, the caller
    /// does the work itself, which may take seconds: the user's clipboard
    /// matters more.
    pub fn tend_in_background(
        &self,
        platform: &impl Platform,
        start: impl FnOnce() -> std::io::Result<()>,
    ) {
        if self.needs_tending() {
            if let Err(e) = start() {
                tracing::warn!("no thread to put the clipboard back: {e}");
                self.tend(platform);
            }
        }
    }

    /// `true` if the caller has to see to it that [`Custody::tend`] runs.
    fn needs_tending(&self) -> bool {
        let mut ledger = self.ledger.lock().unwrap();
        ledger.held.is_some() && !std::mem::replace(&mut ledger.tended, true)
    }

    /// Stay until nothing is held any more: undo late copies, put the content
    /// back when it is time, and retry what failed.
    pub fn tend(&self, platform: &impl Platform) {
        loop {
            platform.sleep(TEND_INTERVAL);
            let _turn = self.turn.lock().unwrap();
            let outcome = self.review(platform).and_then(|next| match next {
                Next::Undo(outline) => self.undo(platform, &outline).map(|_| ()),
                _ => Ok(()),
            });
            if let Err(e) = outcome {
                tracing::warn!("{e:#}");
            }
            let mut ledger = self.ledger.lock().unwrap();
            let failures = ledger.held.as_ref().map(|held| held.failures);
            if failures.is_some_and(|failures| failures >= MAX_FAILURES) {
                tracing::error!("giving up on putting the clipboard back until its next use");
            }
            if ledger.closed || failures.is_none_or(|failures| failures >= MAX_FAILURES) {
                ledger.tended = false;
                return;
            }
        }
    }

    /// Put the user's content back now, for good. Does not wait for a running
    /// capture or paste, which can't write anything afterwards. May be called
    /// again, and then retries what failed.
    pub fn close(&self, platform: &impl Platform) -> Result<()> {
        let ledger = Arc::clone(&self.ledger);
        platform.on_main(move |board| ledger.lock().unwrap().close(board))?
    }
}

#[cfg(test)]
#[path = "custody_tests.rs"]
mod tests;
