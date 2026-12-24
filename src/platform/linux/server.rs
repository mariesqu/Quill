//! The clipboard of an X11 session, on a thread of its own.
//!
//! X11 has no clipboard of its own: the app that copied something owns the
//! "selection" CLIPBOARD and answers everybody who asks for its content. When
//! Quill borrows the clipboard, for a Ctrl+C or for the text of a Ctrl+V, the
//! old owner loses it and forgets the content. So Quill reads all of it first,
//! and becomes the owner with that content afterwards. It then answers until
//! somebody copies something new, or until Quill ends.
//!
//! Only this thread changes anything, one capture or paste after the other, and
//! it answers other apps while it waits. Taking the clipboard always names the
//! time of the content that is to be replaced: the X server ignores the request
//! if somebody has copied since. So a newer copy is never overwritten.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xinput::{ConnectionExt as _, EventMask as InputMask, XIEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window,
    WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use super::rules::{self, Client, Copied, Copy, Paste, Worth};
use super::session::plain;
use super::x11::x11;

// A capture takes no longer than on macOS, however slow the app is.

/// Longest wait for the app to react to Ctrl+C. All of it is spent only when
/// nothing is selected.
const COPY_TIMEOUT: Duration = Duration::from_millis(250);
/// Longest time to read what the app has copied, from the Ctrl+C on.
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// How long after Ctrl+C a copy may still arrive and be undone.
pub const LATE_COPY_WINDOW: Duration = Duration::from_secs(2);
/// Longest wait for one answer of the owner of a selection.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest time to save the clipboard before a capture, when a user waits for
/// the card, and before a paste.
const SAVE_FOR_CAPTURE: Duration = Duration::from_secs(1);
const SAVE_FOR_PASTE: Duration = Duration::from_secs(3);
/// The same for all its spare picture formats.
const SPARE_TIMEOUT: Duration = Duration::from_millis(500);
/// Longest wait to put a text on a clipboard that keeps changing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// An app that has not fetched the next part of a long text by then is gone.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for a clipboard manager to take over when Quill ends.
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(1);
/// Clipboard managers read a new content at once. A text is only pasted after
/// this time without a request, so that they are not taken for the target.
const MANAGERS_QUIET: Duration = Duration::from_millis(15);

/// Most that is saved or read. Four uncompressed 4K pictures.
const MAX_BYTES: usize = 128 << 20;
/// Longer content is sent in parts, as X11 demands.
const MAX_PART: usize = 256 << 10;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        CLIPBOARD_MANAGER,
        INCR,
        MULTIPLE,
        ATOM_PAIR,
        SAVE_TARGETS,
        TARGETS,
        TEXT,
        TIMESTAMP,
        UTF8_STRING,
        TEXT_PLAIN: b"text/plain",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        // Clipboard managers do not keep what has this.
        PASSWORD_HINT: b"x-kde-passwordManagerHint",
        QUILL_CLOCK,
        QUILL_0,
        QUILL_1,
        QUILL_2,
        QUILL_3,
    }
}

/// One format of a content.
struct Format {
    target: Atom,
    kind: Atom,
    /// 8, 16 or 32.
    bits: u8,
    data: Vec<u8>,
}

/// In all its formats. None if the clipboard was empty.
type Content = Rc<Vec<Format>>;

/// What Quill has on the clipboard now.
#[derive(Clone)]
struct Serving {
    content: Content,
    since: Timestamp,
}

/// A long content on its way to an app.
struct Transfer {
    to: Window,
    reader: Client,
    property: Atom,
    content: Content,
    format: usize,
    sent: usize,
    last: Instant,
}

/// A new content of another app.
#[derive(Clone, Copy)]
struct Change {
    owner: Window,
    time: Timestamp,
}

/// The user's content, and up to when it may replace the current one.
struct Saved {
    content: Content,
    time: Timestamp,
    /// [`Server::changes`] when it was read.
    changes: u64,
}

/// Quill has sent Ctrl+C, and results may arrive until `until`.
struct ExpectedCopy {
    until: Instant,
    target: Client,
    content: Content,
    changes: u64,
}

/// Quill is about to end, so a paste must not wait any longer.
pub static IS_CLOSING: AtomicBool = AtomicBool::new(false);

/// Quill's text is on the clipboard instead of the user's content.
struct Lent {
    content: Content,
    target: Client,
    /// When the target has asked for the text last.
    asked: Option<Instant>,
    /// Since when nobody waits for the target any more, so that the content can
    /// come back.
    done: Option<Instant>,
}

enum Answer {
    Data(Format),
    Refused,
    /// No answer in time, or too much.
    Failed,
}

pub struct Server {
    conn: RustConnection,
    root: Window,
    window: Window,
    atoms: Atoms,
    wake: UnixStream,
    max_part: usize,
    /// The devices of XTEST, which Quill's own key presses come from. `None` if
    /// the X server does not tell about key presses.
    test_devices: Option<Vec<u16>>,

    // What has arrived.
    answers: Vec<SelectionNotifyEvent>,
    /// Properties of `window` that were written.
    written: Vec<(Atom, Timestamp)>,
    changes: u64,
    last_change: Option<Change>,
    /// The user has pressed a key or a mouse button.
    user_acted: bool,
    /// Who has read data of the clipboard while it had Quill's text.
    readers: Vec<Client>,

    serving: Option<Serving>,
    transfers: Vec<Transfer>,
    expected: Option<ExpectedCopy>,
    lent: Option<Lent>,
    next_property: usize,
    is_closed: bool,
}

pub type Work = Box<dyn FnOnce(&mut Server) + Send>;

impl Server {
    pub fn new(wake: UnixStream) -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("connect to the X server")?;
        let screen = &conn.setup().roots[screen];
        let (root, visual) = (screen.root, screen.root_visual);
        let atoms = Atoms::new(&conn)?.reply()?;
        let window = conn.generate_id()?;
        let values = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        let class = WindowClass::INPUT_OUTPUT;
        conn.create_window(0, window, root, 0, 0, 1, 1, 0, class, visual, &values)?
            .check()?;
        conn.xfixes_query_version(5, 0)?.reply().context("XFIXES")?;
        let every_change = SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE;
        conn.xfixes_select_selection_input(window, atoms.CLIPBOARD, every_change)?
            .check()?;
        let test_devices = test_devices(&conn).unwrap_or_else(|e| {
            tracing::info!("late copies cannot be undone: {e:#}");
            None
        });
        wake.set_nonblocking(true)?;
        let max_part = (conn.maximum_request_bytes() / 4).min(MAX_PART) & !3;
        Ok(Self {
            conn,
            root,
            window,
            atoms,
            wake,
            max_part,
            test_devices,
            answers: Vec::new(),
            written: Vec::new(),
            changes: 0,
            last_change: None,
            user_acted: false,
            readers: Vec::new(),
            serving: None,
            transfers: Vec::new(),
            expected: None,
            lent: None,
            next_property: 0,
            is_closed: false,
        })
    }

    /// Work until [`Server::close`].
    pub fn run(mut self, work: &Receiver<Work>) -> Result<()> {
        while !self.is_closed {
            while let Ok(work) = work.try_recv() {
                work(&mut self);
            }
            self.receive_all()?;
            let next = self.tend()?;
            self.wait(next)?;
        }
        Ok(())
    }

    // ── Waiting ───────────────────────────────────────────────────────────

    /// Until something arrives, or `until`.
    fn wait(&mut self, until: Option<Instant>) -> Result<()> {
        // Waiting for a reply may have brought an event along.
        if let Some(event) = self.conn.poll_for_event()? {
            return self.handle(event);
        }
        self.conn.flush()?;
        if self.is_closed {
            return Ok(());
        }
        let left = until.map(|until| {
            // Rounded up, so that it is over when this returns.
            let left = until.saturating_duration_since(Instant::now()) + Duration::from_millis(1);
            Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            }
        });
        let mut sources = [
            PollFd::new(self.conn.stream(), PollFlags::IN),
            PollFd::new(&self.wake, PollFlags::IN),
        ];
        match poll(&mut sources, left.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e).context("wait for the X server"),
        }
        // Only a sign that there is work.
        while matches!(self.wake.read(&mut [0; 64]), Ok(n) if n > 0) {}
        Ok(())
    }

    fn receive_all(&mut self) -> Result<()> {
        while let Some(event) = self.conn.poll_for_event()? {
            self.handle(event)?;
        }
        Ok(())
    }

    /// Answer other apps until `look` finds something. `None` when the time is
    /// over.
    fn wait_for<T>(
        &mut self,
        timeout: Duration,
        mut look: impl FnMut(&mut Self) -> Option<T>,
    ) -> Result<Option<T>> {
        let until = Instant::now() + timeout;
        loop {
            self.receive_all()?;
            if let Some(found) = look(self) {
                return Ok(Some(found));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            self.wait(Some(until))?;
        }
    }

    fn handle(&mut self, event: Event) -> Result<()> {
        match event {
            Event::SelectionRequest(request) => self.answer(&request)?,
            Event::SelectionNotify(answer) => self.answers.push(answer),
            Event::PropertyNotify(e) if e.window == self.window => {
                if e.state == Property::NEW_VALUE {
                    self.written.push((e.atom, e.time));
                }
            }
            Event::PropertyNotify(e) if e.state == Property::DELETE => {
                self.send_part(e.window, e.atom)?;
            }
            Event::XfixesSelectionNotify(e) if e.owner != self.window => {
                // Quill may have become the owner since.
                if self.owner(self.atoms.CLIPBOARD)? != self.window {
                    self.serving = None;
                    if self.lent.take().is_some() {
                        tracing::debug!("newer clipboard content stays");
                    }
                }
                self.changes += 1;
                self.last_change = Some(Change {
                    owner: e.owner,
                    time: e.selection_timestamp,
                });
            }
            Event::XinputRawKeyPress(e) => self.saw_input(e.sourceid),
            Event::XinputRawButtonPress(e) => self.saw_input(e.sourceid),
            // An app that has asked for something is gone.
            Event::Error(e) => tracing::debug!("X11: {e:?}"),
            _ => {}
        }
        Ok(())
    }

    fn saw_input(&mut self, device: u16) {
        let is_quill = |devices: &Vec<u16>| devices.contains(&device);
        self.user_acted |= !self.test_devices.as_ref().is_some_and(is_quill);
    }

    /// Be told when any key or mouse button is pressed, or no longer. Which one
    /// is never looked at.
    fn watch_user(&mut self, on: bool) -> Result<()> {
        self.user_acted = false;
        if self.test_devices.is_none() {
            return Ok(());
        }
        const ALL_MASTER_DEVICES: u16 = 1;
        let mask = if on {
            XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_BUTTON_PRESS
        } else {
            XIEventMask::from(0u32)
        };
        let wanted = InputMask {
            deviceid: ALL_MASTER_DEVICES,
            mask: vec![mask],
        };
        self.conn
            .xinput_xi_select_events(self.root, &[wanted])?
            .check()?;
        Ok(())
    }

    /// Do what is due, and return when there is something to do next.
    fn tend(&mut self) -> Result<Option<Instant>> {
        let now = Instant::now();
        let is_alive = |t: &Transfer| now.duration_since(t.last) < TRANSFER_TIMEOUT;
        self.transfers.retain(is_alive);

        if let Some(expected) = &self.expected {
            let change = self
                .last_change
                .filter(|change| self.changes > expected.changes && change.owner != NONE);
            if let Some(change) = change {
                self.undo_late_copy(change)?;
            } else if now >= expected.until {
                self.expect_nothing()?;
            }
        }
        if let Some((asked, done)) = self.lent.as_ref().and_then(|l| Some((l.asked, l.done?))) {
            let since_done = now.duration_since(done);
            // It has not asked at all, and nobody waits for it any more.
            let since_asked = asked.map_or(Duration::MAX, |asked| now.duration_since(asked));
            // A long text that is still on its way arrives in any case.
            match rules::restore_in(since_asked, since_done) {
                Some(wait) => return Ok(Some(now + wait)),
                None => self.give_back()?,
            }
        }
        let late = self.expected.as_ref().map(|expected| expected.until);
        let stalled = self.transfers.iter().map(|t| t.last + TRANSFER_TIMEOUT);
        Ok(stalled.chain(late).min())
    }

    fn undo_late_copy(&mut self, change: Change) -> Result<()> {
        let Some(expected) = &mut self.expected else {
            return Ok(());
        };
        // Without word from the X server, the user may have done anything.
        let user_acted = self.user_acted || self.test_devices.is_none();
        let owner = x11()?.client_of(change.owner);
        expected.changes = self.changes;
        let content = Rc::clone(&expected.content);
        match rules::whose_copy(&owner, &expected.target, user_acted) {
            Copy::Ours => {
                tracing::debug!("undoing a late copy");
                self.put_back(content, change.time)?;
            }
            Copy::Theirs => {
                tracing::debug!("newer clipboard content stays");
                self.expect_nothing()?;
            }
        }
        Ok(())
    }

    fn expect_nothing(&mut self) -> Result<()> {
        if self.expected.take().is_some() {
            self.watch_user(false)?;
        }
        Ok(())
    }

    // ── Owning the clipboard ──────────────────────────────────────────────

    fn owner(&self, selection: Atom) -> Result<Window> {
        Ok(self.conn.get_selection_owner(selection)?.reply()?.owner)
    }

    /// The time of the X server.
    fn clock(&mut self) -> Result<Timestamp> {
        let clock = self.atoms.QUILL_CLOCK;
        self.written.retain(|(property, _)| *property != clock);
        let text = AtomEnum::STRING;
        self.conn
            .change_property8(PropMode::APPEND, self.window, clock, text, &[])?;
        let time = self.wait_for(ANSWER_TIMEOUT, |server| {
            let mut written = server.written.iter();
            written.find(|(p, _)| *p == clock).map(|(_, time)| *time)
        })?;
        time.context("the X server does not tell the time")
    }

    /// Put `content` on the clipboard, unless somebody has copied something
    /// after `time`. Returns whether it is there.
    fn own(&mut self, content: Content, time: Timestamp) -> Result<bool> {
        let clipboard = self.atoms.CLIPBOARD;
        self.conn
            .set_selection_owner(self.window, clipboard, time)?
            .check()?;
        if self.owner(clipboard)? != self.window {
            return Ok(false);
        }
        self.serving = Some(Serving {
            content,
            since: time,
        });
        Ok(true)
    }

    /// Like [`Server::own`], for the content of the user.
    fn put_back(&mut self, content: Content, time: Timestamp) -> Result<bool> {
        let was_empty = content.is_empty();
        let is_back = self.own(content, time)?;
        tracing::debug!(is_back, was_empty, "the old clipboard content");
        if !is_back {
            tracing::debug!("newer clipboard content stays");
        } else if was_empty {
            let clipboard = self.atoms.CLIPBOARD;
            self.conn
                .set_selection_owner(NONE, clipboard, time)?
                .check()?;
            self.serving = None;
        }
        Ok(is_back)
    }

    /// Replace Quill's own text by the content of the user, if it is still on
    /// the clipboard.
    fn give_back(&mut self) -> Result<()> {
        self.receive_all()?;
        let Some(lent) = self.lent.take() else {
            return Ok(());
        };
        let since = self.serving.as_ref().map(|serving| serving.since);
        if let Some(since) = since {
            // A new time, so that others notice the new content.
            self.put_back(lent.content, since.wrapping_add(1).max(1))?;
        }
        Ok(())
    }

    /// Read everything that is on the clipboard.
    fn save(&mut self, timeout: Duration) -> Result<Saved> {
        let until = Instant::now() + timeout;
        while Instant::now() < until {
            let time = self.clock()?;
            let changes = self.changes;
            let saved = |content| Saved {
                content,
                time,
                changes,
            };
            let owner = self.owner(self.atoms.CLIPBOARD)?;
            if owner == NONE {
                return Ok(saved(Content::default()));
            }
            if owner == self.window {
                let lent = self.lent.as_ref().map(|lent| &lent.content);
                let own = self.serving.as_ref().map(|serving| &serving.content);
                return Ok(saved(lent.or(own).cloned().unwrap_or_default()));
            }
            let content = self.read_everything(until)?;
            self.receive_all()?;
            if self.changes != changes {
                continue;
            }
            let content = content.ok_or_else(|| {
                plain("your clipboard cannot be saved, so Quill did not use it. Copy something else, then try again")
            })?;
            return Ok(saved(Rc::new(content)));
        }
        Err(plain(
            "another app keeps using the clipboard. Try again in a moment",
        ))
    }

    /// `None` if the owner does not give all of it. Only spare picture formats
    /// may be missing.
    fn read_everything(&mut self, until: Instant) -> Result<Option<Vec<Format>>> {
        let spare_until = until.min(Instant::now() + SPARE_TIMEOUT);
        let clipboard = self.atoms.CLIPBOARD;
        let Some(offered) = self.offered(clipboard, until)? else {
            return Ok(None);
        };
        let names = self.names(&offered)?;
        let (mut formats, mut bytes) = (Vec::new(), 0);
        let wanted = rules::formats_to_save(&names);
        let has_any = !wanted.is_empty();
        for (at, worth) in wanted {
            let until = match worth {
                Worth::Main => until,
                Worth::Spare => spare_until,
            };
            match self.fetch(clipboard, offered[at], MAX_BYTES - bytes, until)? {
                Answer::Data(format) => {
                    bytes += format.data.len();
                    formats.push(format);
                }
                Answer::Refused => {}
                Answer::Failed => {
                    tracing::info!("clipboard format not read: {}", names[at]);
                    if worth == Worth::Main {
                        return Ok(None);
                    }
                }
            }
        }
        Ok((!formats.is_empty() || !has_any).then_some(formats))
    }

    // ── Reading ───────────────────────────────────────────────────────────

    /// The formats of a selection. `None` if its owner does not answer.
    fn offered(&mut self, selection: Atom, until: Instant) -> Result<Option<Vec<Atom>>> {
        Ok(
            match self.fetch(selection, self.atoms.TARGETS, 1 << 16, until)? {
                Answer::Data(list) if list.bits == 32 => {
                    let (atoms, _) = list.data.as_chunks::<4>();
                    Some(atoms.iter().map(|a| Atom::from_ne_bytes(*a)).collect())
                }
                // It is an old app then, which knows only text.
                Answer::Data(_) | Answer::Refused => {
                    Some(vec![self.atoms.UTF8_STRING, AtomEnum::STRING.into()])
                }
                Answer::Failed => None,
            },
        )
    }

    fn names(&self, atoms: &[Atom]) -> Result<Vec<String>> {
        let requests: Result<Vec<_>, _> = atoms
            .iter()
            .map(|atom| self.conn.get_atom_name(*atom))
            .collect();
        let names = requests?.into_iter().map(|request| {
            let name = request.reply().map(|reply| reply.name).unwrap_or_default();
            String::from_utf8_lossy(&name).into_owned()
        });
        Ok(names.collect())
    }

    /// One format of a selection, with at most `max` bytes.
    fn fetch(
        &mut self,
        selection: Atom,
        target: Atom,
        max: usize,
        until: Instant,
    ) -> Result<Answer> {
        let left = || {
            let left = until.saturating_duration_since(Instant::now());
            left.min(ANSWER_TIMEOUT)
        };
        // Another one each time, so that an answer that comes too late is not
        // taken for the next one.
        let atoms = &self.atoms;
        let own = [atoms.QUILL_0, atoms.QUILL_1, atoms.QUILL_2, atoms.QUILL_3];
        self.next_property = (self.next_property + 1) % own.len();
        let property = own[self.next_property];
        let time = self.clock()?;
        self.conn.delete_property(self.window, property)?;
        self.answers.clear();
        self.conn
            .convert_selection(self.window, selection, target, property, time)?;
        let answer = self.wait_for(left(), |server| {
            let is_mine = |a: &&SelectionNotifyEvent| {
                a.selection == selection
                    && a.target == target
                    && (a.property == property || a.property == NONE)
            };
            server.answers.iter().find(is_mine).copied()
        })?;
        match answer {
            None => return Ok(Answer::Failed),
            Some(answer) if answer.property == NONE => return Ok(Answer::Refused),
            Some(_) => {}
        }
        self.written.retain(|(p, _)| *p != property);
        let first = self.take_property(property)?;
        if first.kind != self.atoms.INCR {
            let is_small = first.data.len() <= max;
            let first = Format { target, ..first };
            return Ok(if is_small {
                Answer::Data(first)
            } else {
                Answer::Failed
            });
        }
        // It comes in parts, the next one each time the last one is deleted.
        let mut whole: Option<Format> = None;
        loop {
            let has_part = self.wait_for(left(), |server| {
                let at = server.written.iter().position(|(p, _)| *p == property)?;
                server.written.remove(at);
                Some(())
            })?;
            if has_part.is_none() {
                return Ok(Answer::Failed);
            }
            let part = self.take_property(property)?;
            if part.data.is_empty() {
                let empty = Format { target, ..part };
                return Ok(Answer::Data(whole.unwrap_or(empty)));
            }
            match &mut whole {
                Some(whole) => whole.data.extend(part.data),
                None => whole = Some(Format { target, ..part }),
            }
            if whole.as_ref().is_some_and(|whole| whole.data.len() > max) {
                return Ok(Answer::Failed);
            }
        }
    }

    /// Read and delete a property of the own window.
    fn take_property(&self, property: Atom) -> Result<Format> {
        let any = AtomEnum::ANY;
        let request = self
            .conn
            .get_property(true, self.window, property, any, 0, u32::MAX)?;
        let reply = request.reply()?;
        Ok(Format {
            target: NONE,
            kind: reply.type_,
            bits: reply.format,
            data: reply.value,
        })
    }

    /// The text of a selection. An error for the user if it is something else,
    /// `None` if it is blank.
    fn text_of(&mut self, selection: Atom, until: Instant) -> Result<Option<String>> {
        let Some(offered) = self.offered(selection, until)? else {
            return Err(plain("the app did not answer. Try again"));
        };
        let names = self.names(&offered)?;
        let at = match rules::what_was_copied(&names) {
            Copied::Text(at) => at,
            Copied::Files => return Err(plain("files are selected, and Quill works with text")),
            Copied::Image => return Err(plain("an image is selected, and Quill works with text")),
            Copied::Nothing => return Ok(None),
        };
        match self.fetch(selection, offered[at], MAX_BYTES, until)? {
            Answer::Data(format) => {
                let text = rules::decode(&names[at], &format.data);
                Ok(Some(text).filter(|text| !text.trim().is_empty()))
            }
            Answer::Refused => Ok(None),
            Answer::Failed => Err(plain("the app did not answer. Try again")),
        }
    }

    /// The text that is selected in the terminal `target`. It is in the
    /// selection PRIMARY then, unless another app has taken that since.
    ///
    /// Only for terminals. Other apps may still have an older text there: the
    /// word that was selected with the mouse before "Select All", for one.
    pub fn selected_in_terminal(&mut self, target: Window) -> Result<Option<String>> {
        let primary = AtomEnum::PRIMARY.into();
        let owner = self.owner(primary)?;
        if owner == NONE {
            return Ok(None);
        }
        let x = x11()?;
        if !x.client_of(owner).is_same(&x.client_of(target)) {
            tracing::debug!("PRIMARY belongs to another app");
            return Ok(None);
        }
        self.text_of(primary, Instant::now() + READ_TIMEOUT)
    }

    /// The text that `copy` makes the app of `target` copy, or `None` if it
    /// copies nothing.
    pub fn capture(
        &mut self,
        target: Window,
        copy: impl FnOnce() -> Result<()>,
    ) -> Result<Option<String>> {
        self.give_back()?;
        self.expect_nothing()?;
        let target = x11()?.client_of(target);
        let saved = self.save(SAVE_FOR_CAPTURE)?;
        self.watch_user(true)?;
        let sent = copy();
        // Also after an error: the keys may have arrived.
        self.expected = Some(ExpectedCopy {
            until: Instant::now() + LATE_COPY_WINDOW,
            target,
            content: Rc::clone(&saved.content),
            changes: saved.changes,
        });
        sent?;

        let until = Instant::now() + READ_TIMEOUT;
        let mut seen = saved.changes;
        while Instant::now() < until {
            let change = self.wait_for(COPY_TIMEOUT, |server| {
                let change = server.last_change.filter(|change| change.owner != NONE);
                change.filter(|_| server.changes > seen)
            })?;
            let Some(change) = change else {
                tracing::debug!("the app has copied nothing");
                return Ok(None);
            };
            seen = self.changes;
            let owner = x11()?.client_of(change.owner);
            tracing::debug!(?owner, ?target, user_acted = self.user_acted, "a copy");
            if !owner.is_same(&target) {
                self.expect_nothing()?;
                return Err(plain(
                    "another app used the clipboard at the same moment. Try again",
                ));
            }
            let text = self.text_of(self.atoms.CLIPBOARD, until);
            self.receive_all()?;
            if self.changes != seen {
                continue; // the app has written again
            }
            if rules::whose_copy(&owner, &target, self.user_acted) == Copy::Ours {
                self.put_back(saved.content, change.time)?;
                if let Some(expected) = &mut self.expected {
                    expected.changes = seen;
                }
            } else {
                tracing::debug!("the user was busy, so the copy stays");
                self.expect_nothing()?;
            }
            return text;
        }
        Err(plain(
            "another app keeps using the clipboard. Try again in a moment",
        ))
    }

    // ── Pasting ───────────────────────────────────────────────────────────

    /// Put `text` on the clipboard, run `paste`, and return when the app of
    /// `target` has fetched the text.
    pub fn paste(
        &mut self,
        text: &str,
        target: Window,
        paste: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.expect_nothing()?;
        let target = x11()?.client_of(target);
        let text: Content = Rc::new(self.formats_of(text));
        let started = Instant::now();
        let saved = loop {
            let saved = self.save(SAVE_FOR_PASTE)?;
            if self.own(Rc::clone(&text), saved.time)? {
                break saved;
            }
            if started.elapsed() >= BUSY_TIMEOUT {
                return Err(plain(
                    "another app keeps using the clipboard. Try again in a moment",
                ));
            }
        };
        self.lent = Some(Lent {
            content: saved.content,
            target,
            asked: None,
            done: None,
        });
        // Not endlessly: some managers ask again and again.
        for _ in 0..10 {
            let count = self.readers.len();
            let more = |server: &mut Self| (server.readers.len() != count).then_some(());
            if self.wait_for(MANAGERS_QUIET, more)?.is_none() {
                break;
            }
        }
        self.readers.clear();
        if let Err(e) = paste() {
            self.give_back()?;
            return Err(e);
        }

        // When the target has taken the last part of a long text so far.
        let last_part = |server: &Self| {
            let to_target = server
                .transfers
                .iter()
                .filter(|t| t.reader.is_same(&target));
            to_target.map(|transfer| transfer.last).max()
        };
        let result = |server: &Self| {
            let is_reading = last_part(server).is_some();
            rules::paste_result(&server.readers, &target, std::process::id(), is_reading)
        };
        let started = Instant::now();
        while let Some(left) = rules::paste_wait(
            started.elapsed(),
            last_part(self).map(|last| last.elapsed()),
        ) {
            let is_over = self.wait_for(left, |server| {
                let is_over = result(server) == Paste::Taken
                    || server.lent.is_none()
                    || IS_CLOSING.load(Ordering::Acquire);
                is_over.then_some(())
            })?;
            if is_over.is_some() {
                break;
            }
        }
        let result = result(self);
        tracing::debug!(?result, readers = ?self.readers, "paste");
        let is_lost = self.lent.is_none();
        if let Some(lent) = &mut self.lent {
            // The rest is done by `tend`.
            lent.done = Some(Instant::now());
        }
        match result {
            Paste::Taken => Ok(()),
            _ if is_lost => Err(plain(
                "another app used the clipboard at the same moment. \
                 Check your text before you try again",
            )),
            Paste::Unfinished => Err(plain(
                "the app is slow and has not taken all of the text yet. \
                 Check your text before you try again",
            )),
            Paste::Unknown => {
                tracing::info!("somebody has read the pasted text, but not the app itself");
                Ok(())
            }
            Paste::Ignored => Err(plain(
                "the app did not take the text. Click into its text and try again, \
                 or press Copy and paste it yourself",
            )),
        }
    }

    fn formats_of(&self, text: &str) -> Vec<Format> {
        let atoms = &self.atoms;
        let format = |target, kind, data: &[u8]| Format {
            target,
            kind,
            bits: 8,
            data: data.to_vec(),
        };
        let utf8 = atoms.UTF8_STRING;
        let mut formats: Vec<_> = [
            (utf8, utf8),
            (atoms.TEXT_PLAIN_UTF8, atoms.TEXT_PLAIN_UTF8),
            (atoms.TEXT_PLAIN, atoms.TEXT_PLAIN),
            (atoms.TEXT, utf8),
        ]
        .into_iter()
        .map(|(target, kind)| format(target, kind, text.as_bytes()))
        .collect();
        // Only what Latin-1 can say. A wrong text would be worse than none.
        let latin1: Option<Vec<u8>> = text.chars().map(|c| u8::try_from(c).ok()).collect();
        if let Some(latin1) = latin1 {
            let string = AtomEnum::STRING.into();
            formats.push(format(string, string, &latin1));
        }
        formats.push(format(atoms.PASSWORD_HINT, utf8, b"secret"));
        formats
    }

    // ── Answering ─────────────────────────────────────────────────────────

    fn answer(&mut self, request: &SelectionRequestEvent) -> Result<()> {
        // Apps from before 1993 leave the property empty.
        let property = match request.property {
            NONE => request.target,
            property => property,
        };
        let to = request.requestor;
        let serving = self.serving.clone();
        let serving = serving.filter(|_| request.selection == self.atoms.CLIPBOARD);
        let is_done = match serving {
            None => false,
            Some(serving) if request.target == self.atoms.MULTIPLE => {
                self.write_multiple(&serving, to, property)?
            }
            Some(serving) => self.write(&serving, to, request.target, property)?,
        };
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: to,
            selection: request.selection,
            target: request.target,
            property: if is_done { property } else { NONE },
        };
        self.conn
            .send_event(false, to, EventMask::NO_EVENT, answer)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Several formats at once: the property has pairs of format and property.
    fn write_multiple(&mut self, serving: &Serving, to: Window, property: Atom) -> Result<bool> {
        let any = AtomEnum::ANY;
        let request = self
            .conn
            .get_property(false, to, property, any, 0, 1 << 16)?;
        let Ok(reply) = request.reply() else {
            return Ok(false);
        };
        let Some(pairs) = reply.value32() else {
            return Ok(false);
        };
        let mut pairs: Vec<u32> = pairs.collect();
        for pair in pairs.as_chunks_mut::<2>().0 {
            let [target, property] = *pair;
            let is_allowed = target != self.atoms.MULTIPLE && property != NONE;
            if !is_allowed || !self.write(serving, to, target, property)? {
                pair[1] = NONE;
            }
        }
        let kind = self.atoms.ATOM_PAIR;
        self.conn
            .change_property32(PropMode::REPLACE, to, property, kind, &pairs)?;
        Ok(true)
    }

    /// Write one format to the window that has asked. Returns whether there is
    /// such a format.
    fn write(
        &mut self,
        serving: &Serving,
        to: Window,
        target: Atom,
        property: Atom,
    ) -> Result<bool> {
        let atoms = &self.atoms;
        let replace = PropMode::REPLACE;
        if target == atoms.TARGETS {
            let mut all = vec![atoms.TARGETS, atoms.MULTIPLE, atoms.TIMESTAMP];
            all.extend(serving.content.iter().map(|format| format.target));
            let kind = AtomEnum::ATOM;
            self.conn
                .change_property32(replace, to, property, kind, &all)?;
            return Ok(true);
        }
        if target == atoms.TIMESTAMP {
            let kind = AtomEnum::INTEGER;
            self.conn
                .change_property32(replace, to, property, kind, &[serving.since])?;
            return Ok(true);
        }
        let position = |format: &Format| format.target == target;
        let Some(at) = serving.content.iter().position(position) else {
            return Ok(false);
        };
        let format = &serving.content[at];
        if format.data.len() <= self.max_part {
            self.write_data(to, property, format, &format.data)?;
            if target != atoms.PASSWORD_HINT {
                self.was_read_by(to)?;
            }
            return Ok(true);
        }
        // Too long for one answer. The app deletes the property when it is
        // ready for the next part, and Quill has to be told about that.
        let events = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        self.conn.change_window_attributes(to, &events)?;
        let length = u32::try_from(format.data.len()).unwrap_or(u32::MAX);
        let kind = atoms.INCR;
        self.conn
            .change_property32(replace, to, property, kind, &[length])?;
        self.transfers
            .retain(|t| (t.to, t.property) != (to, property));
        let reader = x11()?.client_of(to);
        self.transfers.push(Transfer {
            to,
            reader,
            property,
            content: Rc::clone(&serving.content),
            format: at,
            sent: 0,
            last: Instant::now(),
        });
        Ok(true)
    }

    fn was_read_by(&mut self, window: Window) -> Result<()> {
        let Some(lent) = &mut self.lent else {
            return Ok(());
        };
        let reader = x11()?.client_of(window);
        if reader.is_same(&lent.target) {
            lent.asked = Some(Instant::now());
        }
        // A manager may ask again and again.
        if !self.readers.contains(&reader) {
            self.readers.push(reader);
        }
        Ok(())
    }

    fn write_data(&self, to: Window, property: Atom, format: &Format, data: &[u8]) -> Result<()> {
        // An empty content may come without a format.
        let bits = format.bits.max(8);
        let length = (data.len() / usize::from(bits / 8)) as u32;
        let replace = PropMode::REPLACE;
        self.conn
            .change_property(replace, to, property, format.kind, bits, length, data)?;
        Ok(())
    }

    /// The app has taken the last part of a long content. An empty one ends it.
    fn send_part(&mut self, to: Window, property: Atom) -> Result<()> {
        let is_this = |t: &Transfer| (t.to, t.property) == (to, property);
        let Some(at) = self.transfers.iter().position(is_this) else {
            return Ok(());
        };
        let (content, format, sent) = {
            let transfer = &self.transfers[at];
            let content = Rc::clone(&transfer.content);
            (content, transfer.format, transfer.sent)
        };
        let format = &content[format];
        let end = (sent + self.max_part).min(format.data.len());
        self.write_data(to, property, format, &format.data[sent..end])?;
        if sent == end {
            self.transfers.swap_remove(at);
            self.was_read_by(to)?;
        } else {
            self.transfers[at].sent = end;
            self.transfers[at].last = Instant::now();
        }
        self.conn.flush()?;
        Ok(())
    }

    // ── The end ───────────────────────────────────────────────────────────

    /// Put the user's content back and end the thread. When Quill ends, what it
    /// has on the clipboard would be gone, so a clipboard manager gets it, if
    /// there is one.
    pub fn close(&mut self) -> Result<()> {
        let result = self.hand_over();
        self.is_closed = true;
        result
    }

    fn hand_over(&mut self) -> Result<()> {
        self.give_back()?;
        let manager = self.atoms.CLIPBOARD_MANAGER;
        if self.serving.is_none() {
            return Ok(());
        }
        if self.owner(manager)? == NONE {
            tracing::info!("no clipboard manager keeps the clipboard");
            return Ok(());
        }
        let (target, property) = (self.atoms.SAVE_TARGETS, self.atoms.QUILL_0);
        self.conn.delete_property(self.window, property)?;
        self.answers.clear();
        self.conn
            .convert_selection(self.window, manager, target, property, CURRENT_TIME)?;
        let is_kept = self.wait_for(HANDOVER_TIMEOUT, |server| {
            let mut answers = server.answers.iter();
            answers.find(|a| a.selection == manager).map(|_| ())
        })?;
        tracing::info!(is_kept = is_kept.is_some(), "clipboard handed over");
        Ok(())
    }
}

/// `None` if the X server is too old to tell about key presses.
fn test_devices(conn: &RustConnection) -> Result<Option<Vec<u16>>> {
    const ALL_DEVICES: u16 = 0;
    let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
    if version.major_version < 2 {
        return Ok(None);
    }
    let devices = conn.xinput_xi_query_device(ALL_DEVICES)?.reply()?.infos;
    let is_test = |name: &[u8]| String::from_utf8_lossy(name).contains("XTEST");
    let devices = devices.into_iter().filter(|device| is_test(&device.name));
    Ok(Some(devices.map(|device| device.deviceid).collect()))
}
