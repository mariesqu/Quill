//! The one owner of the user's clipboard content while Quill borrows the
//! clipboard: for a Cmd+C, or for the text of a Cmd+V.
//!
//! The content is saved completely, or the clipboard is not touched. From
//! then on [`Custody`] holds it until it is back, or until somebody else has
//! copied something newer. Every step that looks at the clipboard and acts on
//! it runs as one closure on the main thread, so steps cannot interleave.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::pasteboard::{temporary_text, Board, Items, Outline, Replaced, SharedItems};

/// Longest wait for the app to react to Cmd+C. All of it is spent only when
/// nothing is selected.
pub const COPY_TIMEOUT: Duration = Duration::from_millis(250);
/// Longest wait for content after an app has cleared the clipboard.
const CONTENT_TIMEOUT: Duration = Duration::from_millis(100);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// How long after Cmd+C a copy may still arrive and be undone.
pub const LATE_COPY_WINDOW: Duration = Duration::from_secs(2);
/// Often enough to notice a Cmd+C typed by the user, about 70 ms long.
const LATE_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Time the target app gets to read the pasted text.
pub const PASTE_RESTORE_DELAY: Duration = Duration::from_millis(500);
/// Doubles with every failure, up to 64 times this.
const RETRY_DELAY: Duration = Duration::from_millis(50);
/// About 45 seconds. The content is kept even then, for the next operation.
const MAX_RETRIES: u32 = 20;
/// How often the clipboard may change while it is being saved.
const SAVE_ATTEMPTS: u32 = 3;

/// Tells whether the user may have copied something since our Cmd+C.
pub type UserCopied = Box<dyn FnMut() -> bool + Send>;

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
    items: SharedItems,
    /// Change count when Quill last looked. The user's content may be put
    /// back only over content with this count, or over a copy Quill asked for.
    count: isize,
    /// Whether Quill's content is on the clipboard, rather than the user's.
    replaced: bool,
    /// When to put the content back, if `replaced`.
    restore_at: Duration,
    failures: u32,
    copy: Option<ExpectedCopy>,
}

/// Quill has sent Cmd+C, and the result may arrive until `until`.
struct ExpectedCopy {
    until: Duration,
    /// The copied text, once known. An app may write it more than once.
    text: Option<String>,
    user_copied: UserCopied,
    /// `user_copied` was true once.
    overruled: bool,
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
    /// Probably the copy Quill asked for.
    Copy(Outline),
}

/// What [`Custody::undo`] found.
struct Undone {
    text: Result<Option<String>>,
    /// The content changed again, so nothing was undone yet.
    changed_again: bool,
}

#[derive(Default)]
struct Ledger {
    held: Option<Held>,
    /// A thread runs [`Custody::tend`].
    tended: bool,
    /// Quill is quitting: nothing may be written any more.
    closed: bool,
}

impl Held {
    fn look(&mut self, board: &dyn Board, now: Duration) -> Change {
        let changed = board.count() != self.count;
        if let Some(copy) = &mut self.copy {
            // After reading the count, so that a copy already counted cannot
            // be one the user makes after this check.
            copy.overruled |= (copy.user_copied)();
        }
        if !changed {
            return Change::None;
        }
        let Some(copy) = self.copy.as_mut().filter(|copy| !copy.overruled) else {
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
        if now - *copy.changed_at.get_or_insert(now) < CONTENT_TIMEOUT {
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

    /// Put the user's content back over the content with count `over`.
    fn put_back(&mut self, board: &dyn Board, now: Duration, over: isize) -> Result<()> {
        if board.count() != over {
            return Ok(()); // the next look decides about the newer content
        }
        match board.replace(&self.items) {
            Replaced::Written(count) => {
                self.count = count;
                self.replaced = false;
                self.failures = 0;
                if let Some(copy) = &mut self.copy {
                    copy.changed_at = None;
                }
                Ok(())
            }
            Replaced::Lost => {
                // Whoever wrote just now decides; `count` no longer matches.
                self.count = over;
                self.replaced = true;
                self.copy = None;
                Ok(())
            }
            Replaced::Refused { count, error } => {
                self.count = count;
                self.replaced = true;
                self.restore_at = now + RETRY_DELAY * (1 << self.failures.min(6));
                self.failures += 1;
                Err(error).context("could not put your clipboard back yet")
            }
        }
    }
}

impl Ledger {
    /// Nothing of the user's is missing and no late copy is expected.
    fn drop_if_done(&mut self, now: Duration) {
        if let Some(held) = &mut self.held {
            held.copy.take_if(|copy| copy.until <= now);
            if held.copy.is_none() && !held.replaced {
                self.held = None;
            }
        }
    }

    /// First half of [`Custody::settle`]: do all that needs no reading.
    fn review(&mut self, board: &dyn Board, now: Duration) -> Result<Option<Outline>> {
        let Some(held) = self.held.as_mut().filter(|_| !self.closed) else {
            return Ok(None);
        };
        let outcome = match held.look(board, now) {
            Change::Theirs => {
                tracing::debug!("newer clipboard content stays");
                self.held = None;
                return Ok(None);
            }
            Change::Copy(outline) => return Ok(Some(outline)),
            Change::Filling => return Ok(None),
            Change::None if held.replaced && now >= held.restore_at => {
                held.put_back(board, now, held.count)
            }
            Change::None => Ok(()),
        };
        self.drop_if_done(now);
        outcome.map(|()| None)
    }

    /// Second half: undo the copy with count `over` and this `text`, unless
    /// it turns out to be somebody else's. `true` if it changed again.
    fn undo_copy(
        &mut self,
        board: &dyn Board,
        now: Duration,
        over: isize,
        text: Option<String>,
    ) -> Result<bool> {
        let Some(held) = self.held.as_mut().filter(|_| !self.closed) else {
            return Ok(false);
        };
        if let Change::Theirs = held.look(board, now) {
            self.held = None;
            return Ok(false);
        }
        let Some(copy) = &mut held.copy else {
            return Ok(false);
        };
        if board.count() != over {
            copy.text = copy.text.take().or(text);
            return Ok(true);
        }
        match (&copy.text, text) {
            // The app wrote its copy a second time.
            (Some(known), Some(text)) if *known == text => {}
            (Some(_), _) => {
                tracing::debug!("the clipboard changed again after the copy");
                self.held = None;
                return Ok(false);
            }
            (None, Some(text)) => copy.text = Some(text),
            // Without a text, a second write could not be recognised.
            (None, None) => held.copy = None,
        }
        let outcome = held.put_back(board, now, over);
        self.drop_if_done(now);
        outcome.map(|()| false)
    }

    /// Replace the clipboard content with `text`. `false` if the content
    /// changed since it was saved.
    fn lend(&mut self, board: &dyn Board, now: Duration, text: &Items) -> Result<bool> {
        if self.closed {
            bail!("Quill is quitting");
        }
        let Some(held) = self.held.as_mut().filter(|h| h.count == board.count()) else {
            return Ok(false);
        };
        match board.replace(text) {
            Replaced::Written(count) => {
                held.count = count;
                held.replaced = true;
                held.restore_at = now + PASTE_RESTORE_DELAY;
                Ok(true)
            }
            Replaced::Lost => {
                self.held = None;
                Ok(false)
            }
            Replaced::Refused { count, error } => {
                if count != held.count {
                    held.count = count;
                    held.replaced = true;
                }
                if let Err(e) = held.put_back(board, now, count) {
                    tracing::warn!("{e:#}");
                }
                Err(error)
            }
        }
    }

    /// Put the content back at once and refuse everything from now on.
    fn close(&mut self, board: &dyn Board, now: Duration) -> Result<()> {
        self.closed = true;
        let Some(mut held) = self.held.take() else {
            return Ok(());
        };
        let over = match held.look(board, now) {
            Change::None if held.replaced => held.count,
            // Nothing may be read here. A second write of a known text can't
            // be told from newer content, so that stays.
            Change::Copy(outline) if held.copy.as_ref().is_some_and(|c| c.text.is_none()) => {
                outline.count
            }
            Change::Filling => board.count(),
            _ => return Ok(()),
        };
        held.put_back(board, now, over)
            .or_else(|_| held.put_back(board, now, held.count))
            .or_else(|_| held.put_back(board, now, held.count))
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
    fn step<R: Send + 'static>(
        &self,
        platform: &impl Platform,
        work: impl FnOnce(&mut Ledger, &dyn Board) -> R + Send + 'static,
    ) -> Result<R> {
        let ledger = Arc::clone(&self.ledger);
        platform.on_main(move |board| work(&mut ledger.lock().unwrap(), board))
    }

    /// Deal with everything that is due: a late copy, a restore, a retry.
    fn settle(&self, platform: &impl Platform) -> Result<()> {
        let now = platform.now();
        let Some(outline) = self.step(platform, move |l, board| l.review(board, now))?? else {
            return Ok(());
        };
        self.undo(platform, &outline);
        Ok(())
    }

    /// Read the text of the copy in `outline`, then undo the copy. What fails
    /// is logged, and tried again by [`Custody::settle`].
    fn undo(&self, platform: &impl Platform, outline: &Outline) -> Undone {
        let started = platform.now();
        let text = loop {
            if !outline.has_text() {
                break Ok(None);
            }
            match platform.read_text(outline) {
                Ok(text) => break Ok(Some(text.trim().to_owned())),
                // Some apps announce the text before they add it.
                Err(_) if platform.now() - started < CONTENT_TIMEOUT => {
                    platform.sleep(POLL_INTERVAL);
                }
                Err(e) => break Err(e),
            }
        };
        let known = text.as_ref().ok().cloned().flatten();
        let (now, count) = (platform.now(), outline.count);
        let changed_again = self
            .step(platform, move |l, board| {
                l.undo_copy(board, now, count, known)
            })
            .and_then(|outcome| outcome)
            .unwrap_or_else(|e| {
                tracing::warn!("{e:#}");
                false
            });
        Undone {
            text,
            changed_again,
        }
    }

    /// Settle until it is clear whose content is on the clipboard.
    fn settle_fully(&self, platform: &impl Platform) -> Result<()> {
        let started = platform.now();
        loop {
            if let Err(e) = self.settle(platform) {
                tracing::warn!("{e:#}");
            }
            let clear = self.step(platform, |l, board| {
                l.held.as_ref().is_none_or(|h| h.count == board.count())
            })?;
            if clear {
                return Ok(());
            }
            if platform.now() - started > 2 * CONTENT_TIMEOUT {
                bail!("another app is using it");
            }
            platform.sleep(POLL_INTERVAL);
        }
    }

    /// Make sure the content on the clipboard is saved, or fail without
    /// having touched it.
    fn hold(&self, platform: &impl Platform) -> Result<()> {
        self.settle_fully(platform)?;
        for _ in 0..SAVE_ATTEMPTS {
            let outline = self.step(platform, |l, board| {
                if l.closed {
                    bail!("Quill is quitting");
                }
                // Content saved for an earlier operation is still the user's.
                if l.held.as_ref().is_some_and(|h| h.count == board.count()) {
                    return Ok(None);
                }
                board.outline().map(Some)
            })??;
            let Some(outline) = outline else {
                return Ok(());
            };
            let count = outline.count;
            let items = match platform.read_all(&outline) {
                Ok(items) => Arc::new(items),
                // Replaced while it was being read.
                Err(_) if platform.on_main(move |board| board.count() != count)? => continue,
                Err(e) => return Err(e),
            };
            let saved: Result<bool> = self.step(platform, move |l, board| {
                if board.count() != count {
                    return Ok(false);
                }
                board.rehearse(&items)?;
                l.held = Some(Held {
                    items,
                    count,
                    replaced: false,
                    restore_at: Duration::ZERO,
                    failures: 0,
                    copy: None,
                });
                Ok(true)
            })?;
            if saved? {
                return Ok(());
            }
        }
        bail!("it keeps changing")
    }

    /// The text that `copy` puts on the clipboard, or `None` when it copies
    /// none. Call [`Custody::tend`] afterwards, also after an error.
    pub fn capture(
        &self,
        platform: &impl Platform,
        copy: impl FnOnce() -> Result<UserCopied>,
    ) -> Result<Option<String>> {
        let _turn = self.turn.lock().unwrap();
        self.hold(platform)
            .context("your clipboard cannot be saved, so the selection was not copied")?;
        let user_copied = copy()?;
        let copied_at = platform.now();
        if let Some(held) = &mut self.ledger.lock().unwrap().held {
            held.copy = Some(ExpectedCopy {
                until: copied_at + LATE_COPY_WINDOW,
                text: None,
                user_copied,
                overruled: false,
                changed_at: None,
            });
        }

        let mut captured = None;
        loop {
            let now = platform.now();
            let waited = now - copied_at;
            let change = self.step(platform, move |l, board| {
                let change = match &mut l.held {
                    Some(held) => held.look(board, now),
                    None => Change::Theirs,
                };
                if let Change::Theirs = change {
                    l.held = None;
                }
                change
            })?;
            match change {
                Change::None if waited >= COPY_TIMEOUT => return Ok(None),
                _ if waited >= 4 * COPY_TIMEOUT => return Ok(captured),
                Change::None | Change::Filling => platform.sleep(POLL_INTERVAL),
                Change::Theirs => return Ok(captured),
                Change::Copy(outline) => {
                    let undone = self.undo(platform, &outline);
                    // A file copied in Finder also carries its name as text.
                    let text = undone
                        .text
                        .map(|text| text.filter(|text| !text.is_empty() && !outline.has_files()));
                    if undone.changed_again {
                        captured = captured.or(text.ok().flatten());
                        continue;
                    }
                    return captured.map_or(text, |text| Ok(Some(text)));
                }
            }
        }
    }

    /// Put `text` on the clipboard and run `paste`. Call [`Custody::tend`]
    /// afterwards, also after an error.
    pub fn paste(
        &self,
        platform: &impl Platform,
        text: &str,
        paste: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let _turn = self.turn.lock().unwrap();
        let text = Arc::new(temporary_text(text));
        let rehearsed = Arc::clone(&text);
        platform.on_main(move |board| board.rehearse(&rehearsed))??;

        let mut lent = false;
        for _ in 0..SAVE_ATTEMPTS {
            self.hold(platform).context(
                "nothing was pasted, because your clipboard cannot be saved; \
                 use Copy and paste the text yourself",
            )?;
            let (now, text) = (platform.now(), Arc::clone(&text));
            lent = self.step(platform, move |l, board| l.lend(board, now, &text))??;
            if lent {
                break;
            }
        }
        if !lent {
            bail!("nothing was pasted, because another app keeps using the clipboard");
        }

        let pasted = paste();
        // Without a paste nobody has to read the text: put back at once.
        let delay = match &pasted {
            Ok(()) => PASTE_RESTORE_DELAY,
            Err(_) => Duration::ZERO,
        };
        if let Some(held) = &mut self.ledger.lock().unwrap().held {
            held.restore_at = platform.now() + delay;
        }
        if pasted.is_err() {
            if let Err(e) = self.settle(platform) {
                tracing::warn!("{e:#}");
            }
        }
        pasted
    }

    /// `true` if the caller has to start a thread for [`Custody::tend`].
    pub fn needs_tending(&self) -> bool {
        let mut ledger = self.ledger.lock().unwrap();
        ledger.held.is_some() && !std::mem::replace(&mut ledger.tended, true)
    }

    /// Stay until nothing is held any more: undo late copies, put the content
    /// back when it is time, and retry what failed.
    pub fn tend(&self, platform: &impl Platform) {
        while let Some(wait) = self.next(platform.now()) {
            // Short, because a capture may begin while this thread sleeps.
            platform.sleep(wait.min(LATE_POLL_INTERVAL));
            if wait > LATE_POLL_INTERVAL {
                continue;
            }
            let _turn = self.turn.lock().unwrap();
            if let Err(e) = self.settle(platform) {
                tracing::warn!("{e:#}");
            }
        }
    }

    /// When [`Custody::settle`] has to run next, or `None` to stop tending.
    fn next(&self, now: Duration) -> Option<Duration> {
        let mut ledger = self.ledger.lock().unwrap();
        ledger.drop_if_done(now);
        let wait = match &ledger.held {
            Some(held) if !ledger.closed && held.failures < MAX_RETRIES => Some(match held.copy {
                Some(_) => LATE_POLL_INTERVAL,
                None => held.restore_at.saturating_sub(now).max(POLL_INTERVAL),
            }),
            Some(_) if !ledger.closed => {
                tracing::error!("giving up on putting the clipboard back until its next use");
                None
            }
            _ => None,
        };
        ledger.tended = wait.is_some();
        wait
    }

    /// Put the user's content back now, for good. Does not wait for a running
    /// capture or paste, which can't write anything afterwards.
    pub fn close(&self, platform: &impl Platform) -> Result<()> {
        let now = platform.now();
        self.step(platform, move |l, board| l.close(board, now))?
    }
}

#[cfg(test)]
#[path = "custody_tests.rs"]
mod tests;
