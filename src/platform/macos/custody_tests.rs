//! Defects are reproduced with a simulated clipboard and clock, and what
//! depends on macOS with private pasteboards. The user's clipboard is never
//! touched.

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::MutexGuard;
use std::time::Instant;

use anyhow::anyhow;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardItemDataProvider, NSPasteboardType,
};
use objc2_foundation::{NSArray, NSData, NSString};

use super::super::pasteboard::{self, Pasteboard};
use super::*;

const TEXT: &str = "public.utf8-plain-text";
const IMAGE: &str = "public.png";
/// Data of this kind in a fake can't be read, at once or after the deadline.
const UNREADABLE: &[u8] = b"<unreadable>";
const STALLED: &[u8] = b"<stalled>";

fn item(kind: &str, data: &[u8]) -> Items {
    vec![vec![(kind.to_owned(), data.to_vec())]]
}

fn text(text: &str) -> Items {
    item(TEXT, text.as_bytes())
}

fn image() -> Items {
    item(IMAGE, &[1, 2, 3])
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

type Event = Box<dyn FnOnce(&mut World) + Send>;

#[derive(Default)]
struct World {
    /// The simulated time, unless `started` makes it real.
    now: Duration,
    started: Option<Instant>,
    count: isize,
    items: Items,
    script: Vec<(Duration, Event)>,
    /// Happens in the middle of the next read.
    during_read: Option<Event>,
    /// Happens after this many more steps on the main thread.
    after_step: Option<(u32, Event)>,
    user_actions: u32,
    /// The next writes clear the clipboard and then fail.
    refusals: u32,
    unwritable: bool,
    main_thread_busy: bool,
}

impl World {
    fn write(&mut self, items: Items) {
        self.items = items;
        self.count += 1;
    }

    /// The user presses Cmd+C and the app reacts.
    fn user_copies(&mut self, items: Items) {
        self.user_actions += 1;
        self.write(items);
    }
}

/// A clipboard and a clock. Other apps act when the clock reaches their time.
#[derive(Clone, Default)]
struct Fake {
    world: Arc<Mutex<World>>,
    /// Locked during a step, like the main thread is busy with it.
    main_thread: Arc<Mutex<()>>,
}

impl Fake {
    fn holding(items: Items) -> Self {
        let fake = Self::default();
        fake.world().count = 40;
        fake.world().items = items;
        fake
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn at(self, time: u64, event: impl FnOnce(&mut World) + Send + 'static) -> Self {
        self.world().script.push((ms(time), Box::new(event)));
        self
    }

    /// An app replaces the content at `time`.
    fn writes_at(self, time: u64, items: Items) -> Self {
        self.at(time, |w| w.write(items))
    }

    fn user_copies_at(self, time: u64, items: Items) -> Self {
        self.at(time, |w| w.user_copies(items))
    }

    fn items(&self) -> Items {
        self.world().items.clone()
    }

    fn capture(&self, custody: &Custody) -> Result<Option<String>> {
        custody.capture(self, || Ok(()))
    }

    fn paste(&self, custody: &Custody, text: &str) -> Result<()> {
        custody.paste(self, text, || Ok(()))
    }
}

impl Board for Fake {
    fn now(&self) -> Duration {
        Platform::now(self)
    }

    fn count(&self) -> isize {
        self.world().count
    }

    fn user_actions(&self) -> u32 {
        self.world().user_actions
    }

    fn outline(&self) -> Result<Outline> {
        let world = self.world();
        let kinds = |item: &Vec<(String, _)>| item.iter().map(|(kind, _)| kind.clone()).collect();
        Ok(Outline {
            count: world.count,
            items: world.items.iter().map(kinds).collect(),
            asks: false,
        })
    }

    fn rehearse(&self, _items: &Items) -> Result<()> {
        if self.world().unwritable {
            bail!("not writable");
        }
        Ok(())
    }

    fn replace(&self, items: &Items, over: isize) -> Replaced {
        let mut world = self.world();
        if world.count != over {
            return Replaced::Changed;
        }
        if world.refusals > 0 {
            world.refusals -= 1;
            world.write(Items::new());
            return Replaced::Refused {
                count: world.count,
                error: anyhow!("refused"),
            };
        }
        world.write(items.clone());
        Replaced::Written(world.count)
    }
}

impl Platform for Fake {
    fn on_main<R: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Board) -> R + Send + 'static,
    ) -> Result<R> {
        if self.world().main_thread_busy {
            bail!("Quill was busy; try again");
        }
        let result = {
            let _busy = self.main_thread.lock().unwrap();
            work(self)
        };
        let mut world = self.world();
        match world.after_step.take() {
            Some((1, event)) => event(&mut world),
            Some((steps, event)) => world.after_step = Some((steps - 1, event)),
            None => {}
        }
        Ok(result)
    }

    fn read_all(&self, outline: &Outline) -> Result<Items> {
        let during = self.world().during_read.take();
        if let Some(event) = during {
            event(&mut self.world());
        }
        let items = self.items();
        if self.world().count != outline.count || items.iter().flatten().any(|d| d.1 == UNREADABLE)
        {
            bail!("unreadable");
        }
        if items.iter().flatten().any(|(_, data)| data == STALLED) {
            self.sleep(pasteboard::READ_TIMEOUT);
            bail!("not answering");
        }
        Ok(items)
    }

    fn read_text(&self, outline: &Outline) -> Result<String> {
        let items = self.read_all(outline)?;
        let found = items.iter().flatten().find(|(kind, _)| kind == TEXT);
        let (_, data) = found.ok_or_else(|| anyhow!("no text"))?;
        Ok(String::from_utf8(data.clone())?)
    }

    fn now(&self) -> Duration {
        let world = self.world();
        world.started.map_or(world.now, |started| started.elapsed())
    }

    fn sleep(&self, duration: Duration) {
        let mut world = self.world();
        if world.started.is_some() {
            drop(world);
            return std::thread::sleep(duration);
        }
        world.now += duration;
        while let Some(due) = (world.script.iter()).position(|(at, _)| *at <= world.now) {
            let (_, event) = world.script.remove(due);
            event(&mut world);
        }
    }
}

// Capture.

#[test]
fn capture_returns_as_soon_as_the_copy_lands_and_restores() {
    let (board, custody) = (Fake::holding(text("old")), Custody::default());
    let board = board.writes_at(15, text(" new \n"));
    assert_eq!(board.capture(&custody).unwrap().as_deref(), Some(" new \n"));
    assert_eq!(Platform::now(&board), ms(15));
    assert_eq!(board.items(), text("old"));
}

#[test]
fn copying_the_text_already_on_the_clipboard_is_still_a_capture() {
    let (board, custody) = (Fake::holding(text("same")), Custody::default());
    let board = board.writes_at(10, text("same"));
    assert_eq!(board.capture(&custody).unwrap().as_deref(), Some("same"));
}

#[test]
fn a_selection_of_only_whitespace_is_none_and_is_undone() {
    let (board, custody) = (Fake::holding(text("old")), Custody::default());
    let board = board.writes_at(15, text(" \r\n"));
    assert_eq!(board.capture(&custody).unwrap(), None);
    assert_eq!(board.items(), text("old"));
}

#[test]
fn without_another_thread_the_caller_puts_the_clipboard_back() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    custody.tend_in_background(&board, || Err(std::io::Error::other("no threads left")));
    assert_eq!(board.items(), image());
    // The next operation asks for a thread again.
    board.paste(&custody, "result").unwrap();
    let started = AtomicBool::new(false);
    custody.tend_in_background(&board, || {
        started.store(true, Ordering::SeqCst);
        Ok(())
    });
    assert!(started.load(Ordering::SeqCst));
    assert_ne!(board.items(), image(), "that is up to the thread");
}

#[test]
fn no_copy_means_no_capture_and_an_untouched_clipboard() {
    let (board, custody) = (Fake::holding(text("old")), Custody::default());
    assert_eq!(board.capture(&custody).unwrap(), None);
    assert_eq!(Platform::now(&board), COPY_TIMEOUT);
    custody.tend(&board);
    assert_eq!(board.count(), 40);
    assert!(custody.ledger.lock().unwrap().held.is_none());
}

#[test]
fn images_and_an_empty_clipboard_are_put_back() {
    for before in [image(), Items::new()] {
        let (board, custody) = (Fake::holding(before.clone()), Custody::default());
        let board = board.writes_at(10, text("new"));
        assert_eq!(board.capture(&custody).unwrap().as_deref(), Some("new"));
        assert_eq!(board.items(), before);
    }
}

#[test]
fn text_added_after_the_clear_is_waited_for() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board
        .writes_at(10, Items::new())
        .at(30, |w| w.items = text("late"));
    assert_eq!(board.capture(&custody).unwrap().as_deref(), Some("late"));
    assert_eq!(Platform::now(&board), ms(30));
    assert_eq!(board.items(), image());
}

#[test]
fn text_announced_before_it_is_there_is_waited_for() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board
        .writes_at(10, item(TEXT, UNREADABLE))
        .at(30, |w| w.items = text("late"));
    assert_eq!(board.capture(&custody).unwrap().as_deref(), Some("late"));
    assert_eq!(board.items(), image());
}

#[test]
fn a_copy_without_text_is_undone_and_explained() {
    let file = ("public.file-url".to_owned(), b"file:///a.txt".to_vec());
    let files = vec![vec![file, (TEXT.to_owned(), b"a.txt".to_vec())]];
    for copied in [image(), files] {
        let (board, custody) = (Fake::holding(text("old")), Custody::default());
        let board = board.writes_at(10, copied);
        let error = board.capture(&custody).unwrap_err().to_string();
        assert_eq!(
            error,
            "files or an image are selected, and Quill works with text"
        );
        assert_eq!(board.items(), text("old"));
    }
}

// A copy that is late, repeated, or not ours.

#[test]
fn a_late_copy_does_not_replace_the_users_clipboard() {
    for late in [300, 1900] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        let board = board.writes_at(late, text("selection"));
        assert_eq!(board.capture(&custody).unwrap(), None);
        custody.tend(&board);
        assert_eq!(board.items(), image(), "copied after {late} ms");
        assert!(
            Platform::now(&board) <= LATE_COPY_WINDOW + ms(100),
            "unbounded wait"
        );
    }
}

#[test]
fn a_copy_long_after_the_capture_is_somebody_elses() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board.writes_at(2500, text("newer"));
    board.capture(&custody).unwrap();
    custody.tend(&board);
    board.sleep(ms(2000));
    assert_eq!(board.items(), text("newer"));
}

#[test]
fn an_app_that_writes_its_copy_twice_is_undone_twice() {
    for (first, second) in [(10, 30), (10, 12), (300, 340)] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        let board = board
            .writes_at(first, text("selection"))
            .writes_at(second, text("selection"));
        board.capture(&custody).unwrap();
        custody.tend(&board);
        assert_eq!(board.items(), image(), "written at {first} and {second} ms");
    }
}

#[test]
fn other_content_copied_after_the_capture_stays() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board
        .writes_at(10, text("selection"))
        .writes_at(400, text("newer"));
    assert!(board.capture(&custody).unwrap().is_some());
    custody.tend(&board);
    assert_eq!(board.items(), text("newer"));
}

#[test]
fn a_copy_the_user_makes_is_never_overwritten() {
    // While Quill waits for its own copy, and in the time for late copies.
    for time in [100, 400, 1500] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        let board = board.user_copies_at(time, text("by hand"));
        let captured = board.capture(&custody);
        // What is lost is the capture, and not in silence.
        assert_eq!(captured.is_err(), time < 250, "{captured:?}");
        custody.tend(&board);
        assert_eq!(board.items(), text("by hand"), "copied after {time} ms");
    }
}

/// Nobody looks while the key goes down and up again.
#[test]
fn a_copy_the_user_makes_while_the_main_thread_is_busy_is_noticed_later() {
    for stall in [80, 200, 500] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        assert_eq!(board.capture(&custody).unwrap(), None);
        let board = board
            .at(260, |w| w.main_thread_busy = true)
            .at(270, |w| w.user_actions += 1)
            .at(290, |w| w.write(text("by hand")))
            .at(260 + stall, |w| w.main_thread_busy = false);
        custody.tend(&board);
        assert_eq!(board.items(), text("by hand"), "busy for {stall} ms");
    }
}

/// Any key or click counts, for example the Return key in a menu.
#[test]
fn anything_the_user_does_makes_later_content_theirs() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board
        .at(300, |w| w.user_actions += 1)
        .writes_at(900, text("from a menu"));
    board.capture(&custody).unwrap();
    custody.tend(&board);
    assert_eq!(board.items(), text("from a menu"));
}

/// Our Cmd+C would only add to the confusion then.
#[test]
fn an_action_of_the_user_before_our_shortcut_ends_the_capture() {
    let (board, custody) = (Fake::holding(text("old")), Custody::default());
    board.world().during_read = Some(Box::new(|w| w.user_actions += 1));
    let error = custody.capture(&board, || panic!("copied")).unwrap_err();
    assert!(error.to_string().contains("was pressed"), "{error:#}");
    assert_eq!((board.count(), board.items()), (40, text("old")));
}

/// A late copy lands between any two steps of the next operation, and the
/// operation's own copy, with the same or another text, follows.
#[test]
fn a_late_copy_during_the_next_operation_is_never_taken_for_the_users() {
    for step in 1..=11 {
        for own in [None, Some("late"), Some("other")] {
            let (board, custody) = (Fake::holding(image()), Custody::default());
            assert_eq!(board.capture(&custody).unwrap(), None);
            board.world().after_step = Some((step, Box::new(|w| w.write(text("late")))));
            let board = match own {
                Some(own) => board.writes_at(400, text(own)),
                None => board,
            };
            let _ = board.capture(&custody);
            custody.tend(&board);
            assert_eq!(board.items(), image(), "capture, step {step}, {own:?}");
        }

        let (board, custody) = (Fake::holding(image()), Custody::default());
        assert_eq!(board.capture(&custody).unwrap(), None);
        board.world().after_step = Some((step, Box::new(|w| w.write(text("late")))));
        board.paste(&custody, "result").unwrap();
        custody.tend(&board);
        assert_eq!(board.items(), image(), "paste, step {step}");
    }
}

/// The same with a copy of the user, which must survive at every step.
#[test]
fn a_copy_the_user_makes_during_an_operation_survives_at_every_step() {
    for step in 1..=11 {
        for paste in [false, true] {
            let (board, custody) = (Fake::holding(image()), Custody::default());
            let event: Event = Box::new(|w| w.user_copies(text("by hand")));
            board.world().after_step = Some((step, event));
            let _ = match paste {
                true => board.paste(&custody, "result"),
                false => board.capture(&custody).map(|_| ()),
            };
            custody.tend(&board);
            assert_eq!(board.items(), text("by hand"), "{paste}, step {step}");
        }
    }
}

#[test]
fn content_marked_as_no_selection_is_neither_captured_nor_overwritten() {
    for mark in [
        "com.apple.is-remote-clipboard",
        "org.nspasteboard.ConcealedType",
        "org.nspasteboard.TransientType",
        "org.nspasteboard.AutoGeneratedType",
    ] {
        let mut other = text("from another app");
        other[0].push((mark.to_owned(), Vec::new()));
        let (board, custody) = (Fake::holding(image()), Custody::default());
        let board = board.writes_at(100, other.clone());
        assert!(board.capture(&custody).is_err(), "{mark}");
        custody.tend(&board);
        assert_eq!(board.items(), other, "{mark}");
    }
}

// Content that cannot be saved.

#[test]
fn a_clipboard_that_cannot_be_saved_is_not_touched() {
    let mut partly = text("readable");
    partly[0].push((IMAGE.to_owned(), UNREADABLE.to_vec()));
    for before in [partly, item(IMAGE, UNREADABLE), item(IMAGE, STALLED)] {
        let (board, custody) = (Fake::holding(before.clone()), Custody::default());
        let error = custody.capture(&board, || panic!("copied")).unwrap_err();
        assert!(format!("{error:#}").starts_with("your clipboard cannot be saved"));
        let error = custody.paste(&board, "result", || panic!("pasted"));
        let error = format!("{:#}", error.unwrap_err());
        assert!(error.starts_with("your clipboard cannot be saved"));

        custody.tend(&board);
        assert_eq!((board.count(), board.items()), (40, before));
    }
}

#[test]
fn a_clipboard_that_could_not_be_written_back_is_not_touched() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.world().unwritable = true;
    assert!(board.capture(&custody).is_err());
    assert!(board.paste(&custody, "result").is_err());
    assert_eq!((board.count(), board.items()), (40, image()));
}

#[test]
fn content_copied_while_the_clipboard_is_being_saved_is_what_comes_back() {
    let (board, custody) = (Fake::holding(text("old")), Custody::default());
    board.world().during_read = Some(Box::new(|w| w.write(text("newer"))));
    board.paste(&custody, "result").unwrap();
    custody.tend(&board);
    assert_eq!(board.items(), text("newer"));
}

// Paste, alone and mixed with other operations.

#[test]
fn pasting_puts_the_previous_content_back() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    assert_eq!(board.items(), temporary_text("result"));
    custody.tend(&board);
    assert_eq!(board.items(), image());
    assert!(
        Platform::now(&board) >= PASTE_RESTORE_DELAY
            && Platform::now(&board) <= PASTE_RESTORE_DELAY + TEND_INTERVAL
    );
}

#[test]
fn a_second_paste_keeps_the_users_content_not_the_first_paste() {
    let (board, custody) = (Fake::holding(text("mine")), Custody::default());
    board.paste(&custody, "one").unwrap();
    board.sleep(ms(300));
    board.paste(&custody, "two").unwrap();
    assert_eq!(board.items(), temporary_text("two"));
    custody.tend(&board);
    assert_eq!(board.items(), text("mine"));
}

#[test]
fn content_copied_after_the_paste_is_kept() {
    let (board, custody) = (Fake::holding(text("old")), Custody::default());
    let board = board.writes_at(100, text("newer"));
    board.paste(&custody, "result").unwrap();
    custody.tend(&board);
    assert_eq!(board.items(), text("newer"));
}

/// The thread of the paste must not interfere with what a capture has saved.
#[test]
fn a_tending_thread_does_not_drop_what_a_capture_has_just_saved() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    board.world().user_copies(text("newer"));
    board.world().started = Some(Instant::now());
    let threads = Arc::new(Mutex::new(Vec::new()));
    let (held, user, started) = (custody.clone(), board.clone(), Arc::clone(&threads));
    let captured = custody.capture(&board, move || {
        // Between the save and our Cmd+C: the other thread gets its chance.
        let (custody, board) = (held.clone(), user.clone());
        let tending = std::thread::spawn(move || custody.tend(&board));
        started.lock().unwrap().push(tending);
        std::thread::sleep(3 * TEND_INTERVAL);
        user.world().write(text("selection"));
        Ok(())
    });
    assert_eq!(captured.unwrap().as_deref(), Some("selection"));
    for thread in threads.lock().unwrap().drain(..) {
        thread.join().unwrap();
    }
    assert_eq!(board.items(), text("newer"));
}

#[test]
fn a_capture_during_a_pending_paste_keeps_the_users_clipboard() {
    for copied in [Some(10), Some(300), None] {
        let (mut board, custody) = (Fake::holding(image()), Custody::default());
        board.paste(&custody, "result").unwrap();
        if let Some(time) = copied {
            board = board.writes_at(time, text("selection"));
        }
        let expected = (copied == Some(10)).then_some("selection");
        assert_eq!(board.capture(&custody).unwrap().as_deref(), expected);
        custody.tend(&board);
        assert_eq!(board.items(), image(), "copied after {copied:?} ms");
    }
}

#[test]
fn a_late_copy_during_a_paste_is_undone_too() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board.writes_at(400, text("selection"));
    board.capture(&custody).unwrap();
    board.paste(&custody, "result").unwrap();
    custody.tend(&board);
    assert_eq!(board.items(), image());
}

// Failures midway.

#[test]
fn a_failed_copy_leaves_the_clipboard_alone() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    assert!(custody.capture(&board, || Err(anyhow!("no"))).is_err());
    custody.tend(&board);
    assert_eq!(board.count(), 40);
}

#[test]
fn a_failed_poll_after_the_copy_is_still_undone() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let board = board
        .at(20, |w| w.main_thread_busy = true)
        .writes_at(30, text("selection"))
        .at(600, |w| w.main_thread_busy = false);
    assert!(board.capture(&custody).is_err());
    custody.tend(&board);
    assert_eq!(board.items(), image());
}

#[test]
fn a_refused_restore_is_retried() {
    for refusals in [1, 5] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        board.paste(&custody, "result").unwrap();
        board.world().refusals = refusals;
        custody.tend(&board);
        assert_eq!(board.items(), image(), "after {refusals} refusals");
    }
}

#[test]
fn a_capture_whose_restore_is_refused_still_returns_the_text() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.world().refusals = 1;
    let board = board.writes_at(10, text("selection"));
    assert_eq!(
        board.capture(&custody).unwrap().as_deref(),
        Some("selection")
    );
    custody.tend(&board);
    assert_eq!(board.items(), image());
}

#[test]
fn a_refused_second_paste_puts_the_users_content_back() {
    // The write of "two" fails, alone or together with the first restore.
    for refusals in [1, 2] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        board.paste(&custody, "one").unwrap();
        board.world().refusals = refusals;
        assert!(board.paste(&custody, "two").is_err());
        custody.tend(&board);
        assert_eq!(board.items(), image(), "after {refusals} refusals");
    }
}

#[test]
fn a_paste_without_its_keystroke_is_undone_at_once() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    let error = custody.paste(&board, "result", || bail!("wrong app"));
    assert_eq!(error.unwrap_err().to_string(), "wrong app");
    assert_eq!(
        (Platform::now(&board), board.items()),
        (Duration::ZERO, image())
    );
}

#[test]
fn content_that_could_not_be_put_back_for_long_returns_with_the_next_operation() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    board.world().refusals = u32::MAX;
    assert!(custody.needs_tending());
    custody.tend(&board);
    assert!(
        Platform::now(&board) < ms(60_000),
        "the retries are bounded"
    );
    board.world().refusals = 0;
    board.sleep(ms(10_000));
    board.capture(&custody).unwrap();
    assert!(custody.needs_tending());
    assert_eq!(board.items(), image());
}

#[test]
fn a_new_paste_has_all_its_retries() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "one").unwrap();
    board.world().refusals = u32::MAX;
    custody.tend(&board);
    // "two" begins while the next attempt for "one" is still to come.
    board.world().refusals = 0;
    board.paste(&custody, "two").unwrap();
    board.world().refusals = 5;
    custody.tend(&board);
    assert_eq!(board.items(), image());
}

// Quitting.

#[test]
fn closing_puts_a_pending_paste_back_and_ends_all_writing() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    board.world().refusals = 1;
    custody.close(&board).unwrap();
    assert_eq!(
        (Platform::now(&board), board.items()),
        (Duration::ZERO, image())
    );

    let count = board.count();
    custody.tend(&board);
    assert!(board.paste(&custody, "again").is_err());
    assert!(board.capture(&custody).is_err());
    assert_eq!(board.count(), count);
}

#[test]
fn closing_undoes_a_copy_that_has_just_arrived() {
    for copied in [text("selection"), Items::new()] {
        let (board, custody) = (Fake::holding(image()), Custody::default());
        board.capture(&custody).unwrap();
        board.world().write(copied);
        custody.close(&board).unwrap();
        assert_eq!(board.items(), image());
    }
}

#[test]
fn closing_keeps_newer_content_and_does_nothing_without_reason() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    custody.close(&board).unwrap();
    assert_eq!(board.count(), 40);

    let custody = Custody::default();
    board.paste(&custody, "result").unwrap();
    board.world().write(text("newer"));
    custody.close(&board).unwrap();
    assert_eq!(board.items(), text("newer"));
}

/// A worker that has the turn may be waiting for the main thread, which is
/// the one that closes.
#[test]
fn closing_does_not_wait_for_a_running_operation() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    let _turn = custody.turn.lock().unwrap();
    custody.close(&board).unwrap();
    assert_eq!(board.items(), image());
}

/// AppKit announces the end, and the event loop may return as well.
#[test]
fn closing_twice_is_harmless_and_retries_what_failed() {
    let (board, custody) = (Fake::holding(image()), Custody::default());
    board.paste(&custody, "result").unwrap();
    board.world().refusals = 3;
    assert!(custody.close(&board).is_err());
    custody.close(&board).unwrap();
    assert_eq!(board.items(), image());
    board.world().write(text("newer"));
    custody.close(&board).unwrap();
    assert_eq!(board.items(), text("newer"));
}

// Real threads and random times.

/// Small, reproducible and good enough to vary the times.
struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % end
    }

    fn pause(&mut self, end: u64) {
        std::thread::sleep(ms(self.below(end)));
    }
}

/// Run `scenario` with many seeds, by default few of them. The main thread of
/// each run is blocked now and then.
fn at_random(scenario: fn(&Fake, &Custody, &mut Random) -> Items) {
    let runs = std::env::var("QUILL_TEST_RUNS").ok();
    let runs = runs.map_or(40, |runs| runs.parse().unwrap());
    let next = AtomicU64::new(1);
    let failures = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..40 {
            scope.spawn(|| loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed > runs {
                    return;
                }
                let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
                let (board, custody) = (Fake::holding(image()), Custody::default());
                board.world().started = Some(Instant::now());
                let done = AtomicBool::new(false);
                let mut stalls = Random(random.below(u64::MAX) | 1);
                let expected = std::thread::scope(|scope| {
                    scope.spawn(|| {
                        while !done.load(Ordering::Relaxed) {
                            stalls.pause(400);
                            let _busy = board.main_thread.lock().unwrap();
                            stalls.pause(150);
                        }
                    });
                    let expected = scenario(&board, &custody, &mut random);
                    custody.tend(&board);
                    done.store(true, Ordering::Relaxed);
                    expected
                });
                if board.items() != expected {
                    failures.lock().unwrap().push(seed);
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    println!("{runs} runs, lost content in {}", failures.len());
    assert!(
        failures.is_empty(),
        "the content was lost with {failures:?}"
    );
}

/// Cmd+C in an app that copies `copied` after `latency`, sometimes twice.
fn capture_from(board: &Fake, custody: &Custody, copied: &'static str, latency: u64) {
    let app = board.clone();
    let _ = custody.capture(board, move || {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(ms(latency));
            app.world().write(text(copied));
            if latency.is_multiple_of(3) {
                std::thread::sleep(ms(latency % 40));
                app.world().write(text(copied));
            }
        });
        Ok(())
    });
}

#[test]
fn overlapping_captures_and_pastes_return_the_content() {
    at_random(|board, custody, random| {
        std::thread::scope(|scope| {
            for operation in 0..4 {
                let mut random = Random(random.below(u64::MAX) | 1);
                scope.spawn(move || {
                    random.pause(500);
                    if operation % 2 == 0 {
                        let copied = ["first", "second"][operation / 2];
                        capture_from(board, custody, copied, random.below(700));
                    } else {
                        let _ = board.paste(custody, "result");
                    }
                });
            }
        });
        image()
    });
}

#[test]
fn a_users_copy_between_a_paste_and_a_capture_survives() {
    at_random(|board, custody, random| {
        board.paste(custody, "result").unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| custody.tend(board));
            random.pause(700);
            // The key press first, and the app reacts to it.
            board.world().user_actions += 1;
            random.pause(60);
            board.world().write(text("newer"));
            random.pause(100);
            capture_from(board, custody, "selection", random.below(1700));
        });
        text("newer")
    });
}

/// An app handles Cmd+C in the order of the key presses, so the user's copy
/// comes after ours.
#[test]
fn a_users_copy_at_any_time_after_our_shortcut_survives() {
    at_random(|board, custody, random| {
        let (delay, latency) = (random.below(1800), random.below(60));
        // Without a selection only the user's copy arrives.
        let selected = random.below(2) == 0;
        let newer = ["newer", "selection"][random.below(2) as usize];
        let app = board.clone();
        let _ = custody.capture(board, move || {
            let app = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(ms(latency));
                if selected {
                    app.world().write(text("selection"));
                }
                std::thread::sleep(ms(delay));
                app.world().user_actions += 1;
                std::thread::sleep(ms(latency));
                app.world().write(text(newer));
            });
            Ok(())
        });
        custody.tend(board);
        std::thread::sleep(ms(500));
        text(newer)
    });
}

#[test]
fn late_copies_at_any_time_are_undone() {
    at_random(|board, custody, random| {
        capture_from(board, custody, "first", 250 + random.below(1400));
        for _ in 0..2 {
            random.pause(400);
            if random.below(2) == 0 {
                let _ = board.paste(custody, "result");
            } else {
                capture_from(board, custody, "second", 250 + random.below(1400));
            }
        }
        image()
    });
}

// Private pasteboards.

/// AppKit in a test process has no main thread to run on.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Without what the person at this computer is typing.
struct Idle(Pasteboard);

impl Board for Idle {
    fn now(&self) -> Duration {
        self.0.now()
    }

    fn count(&self) -> isize {
        self.0.count()
    }

    fn user_actions(&self) -> u32 {
        0
    }

    fn outline(&self) -> Result<Outline> {
        self.0.outline()
    }

    fn rehearse(&self, items: &Items) -> Result<()> {
        self.0.rehearse(items)
    }

    fn replace(&self, items: &Items, over: isize) -> Replaced {
        self.0.replace(items, over)
    }
}

/// A private pasteboard, used by the thread of the test only.
struct Private {
    board: Retained<NSPasteboard>,
    /// The longest time the main thread would have been busy.
    longest_step: Arc<Mutex<Duration>>,
    _alone: MutexGuard<'static, ()>,
}

impl Private {
    fn new() -> Self {
        // A failed test must not fail the others.
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        Self {
            board: NSPasteboard::pasteboardWithUniqueName(),
            longest_step: Arc::default(),
            _alone,
        }
    }

    fn name(&self) -> String {
        self.board.name().to_string()
    }

    fn pasteboard(&self) -> Pasteboard {
        Pasteboard(self.board.clone())
    }

    fn write(&self, items: &Items) {
        let outcome = self.pasteboard().replace(items, self.pasteboard().count());
        assert!(matches!(outcome, Replaced::Written(_)), "{outcome:?}");
    }

    fn outline(&self) -> Outline {
        self.pasteboard().outline().unwrap()
    }

    fn items(&self) -> Items {
        self.read_all(&self.outline()).unwrap()
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        // SAFETY: takes and returns nothing.
        let () = unsafe { msg_send![&*self.board, releaseGlobally] };
    }
}

impl Platform for Private {
    fn on_main<R: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Board) -> R + Send + 'static,
    ) -> Result<R> {
        let started = Instant::now();
        let result = work(&Idle(self.pasteboard()));
        let mut longest = self.longest_step.lock().unwrap();
        *longest = longest.max(started.elapsed());
        Ok(result)
    }

    fn read_all(&self, outline: &Outline) -> Result<Items> {
        pasteboard::read_all(&self.name(), outline)
    }

    fn read_text(&self, outline: &Outline) -> Result<String> {
        pasteboard::read_text(&self.name(), outline)
    }

    fn now(&self) -> Duration {
        pasteboard::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[test]
fn a_real_pasteboard_returns_all_types_of_all_items_after_a_paste() {
    let private = Private::new();
    let concealed = "org.nspasteboard.ConcealedType".to_owned();
    let before: Items = vec![
        vec![
            (IMAGE.into(), vec![0, 159, 146, 150]),
            (TEXT.into(), b"caption".to_vec()),
        ],
        vec![(TEXT.into(), "zweite é".into()), (concealed, Vec::new())],
    ];
    private.write(&before);

    let custody = Custody::default();
    custody.paste(&private, "result", || Ok(())).unwrap();
    assert_eq!(private.items(), temporary_text("result"));
    assert_eq!(private.read_text(&private.outline()).unwrap(), "result");
    custody.tend(&private);
    assert_eq!(private.items(), before);
}

#[test]
fn a_real_pasteboard_captures_text_and_returns_an_empty_clipboard() {
    let private = Private::new();
    let custody = Custody::default();
    let name = private.name();
    let captured = custody.capture(&private, move || {
        let board = NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
        let board = Pasteboard(board);
        board.replace(&text(" first\r\n"), board.count());
        Ok(())
    });
    assert_eq!(captured.unwrap().as_deref(), Some(" first\r\n"));
    assert_eq!(private.items(), Items::new());
}

/// AppKit lists UTF-8 as well, which is not there to be read.
#[test]
fn text_that_exists_only_as_utf16_is_read_and_saved() {
    let utf16 = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let private = Private::new();
    let before = vec![vec![("public.utf16-plain-text".to_owned(), utf16("héy"))]];
    private.write(&before);
    let outline = private.outline();
    assert!(outline.items[0].iter().any(|kind| kind == TEXT));
    assert_eq!(private.read_text(&outline).unwrap(), "héy");
    assert_eq!(private.items(), before);
}

#[test]
fn a_type_the_system_rejects_is_noticed_before_anything_is_cleared() {
    let private = Private::new();
    private.write(&text("old"));
    let board = private.pasteboard();
    let (count, bad) = (board.count(), item("not a type", b"x"));
    assert!(board.rehearse(&bad).is_err());
    assert!(matches!(board.replace(&bad, count), Replaced::Refused { count: c, .. } if c == count));
    assert_eq!(private.items(), text("old"));
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "QuillTestDataProvider"]
    struct NeverProvides;

    unsafe impl NSObjectProtocol for NeverProvides {}

    unsafe impl NSPasteboardItemDataProvider for NeverProvides {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(&self, _: Option<&NSPasteboard>, _: &NSPasteboardItem, _: &NSPasteboardType) {}
    }
);

const PROVIDER_VAR: &str = "QUILL_TEST_STALLED_PROVIDER";

/// Not a test of its own: the helper process of [`StalledApp`]. It promises an
/// image and then never answers.
#[test]
fn stalled_provider_process() {
    let Ok(name) = std::env::var(PROVIDER_VAR) else {
        return;
    };
    let board = NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
    let item = NSPasteboardItem::init(NSPasteboardItem::alloc());
    item.setData_forType(&NSData::with_bytes(b"caption"), &NSString::from_str(TEXT));
    // SAFETY: plain `init` of an NSObject subclass without fields.
    let provider: Retained<NeverProvides> = unsafe { msg_send![NeverProvides::alloc(), init] };
    let promised = NSArray::from_retained_slice(&[NSString::from_str(IMAGE)]);
    item.setDataProvider_forTypes(ProtocolObject::from_ref(&*provider), &promised);
    board.clearContents();
    let item = ProtocolObject::from_retained(item);
    assert!(board.writeObjects(&NSArray::from_retained_slice(&[item])));
    std::thread::sleep(Duration::from_secs(60));
}

/// Another app that has hung after a copy.
struct StalledApp(Child);

impl StalledApp {
    fn copies_to(private: &Private) -> Self {
        let name = "platform::macos::custody::tests::stalled_provider_process";
        let child = Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact"])
            .env(PROVIDER_VAR, private.name())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let app = Self(child);
        let started = Instant::now();
        // While the helper is writing, the system may contradict itself, which
        // is an error and only means "not yet" here.
        while private
            .pasteboard()
            .outline()
            .map_or(true, |o| o.is_empty())
        {
            assert!(started.elapsed() < Duration::from_secs(20), "no helper");
            std::thread::sleep(ms(5));
        }
        app
    }

    fn quit(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for StalledApp {
    fn drop(&mut self) {
        self.quit();
    }
}

#[test]
fn a_hung_app_blocks_neither_quill_nor_the_clipboard() {
    let private = Private::new();
    let _app = StalledApp::copies_to(&private);
    let before = private.outline();
    let custody = Custody::default();

    let started = Instant::now();
    let error = custody.paste(&private, "result", || panic!("pasted"));
    let error = format!("{:#}", error.unwrap_err());
    assert!(error.ends_with("is not answering"), "{error}");
    assert!(started.elapsed() < ms(600), "{:?}", started.elapsed());

    let error = custody.capture(&private, || panic!("copied")).unwrap_err();
    assert!(error.to_string().contains("cannot be saved"), "{error:#}");
    assert_eq!(private.outline(), before, "the clipboard was touched");

    // The abandoned reads are still stuck; what is copied next works again.
    private.write(&text("next"));
    custody.paste(&private, "result", || Ok(())).unwrap();
    custody.tend(&private);
    assert_eq!(private.items(), text("next"));
    let longest = *private.longest_step.lock().unwrap();
    assert!(
        longest < ms(100),
        "the main thread was blocked: {longest:?}"
    );
}

/// Every hung app blocks one thread, and none of them blocks another read.
#[test]
fn many_hung_apps_do_not_disable_later_reads() {
    let private = Private::new();
    let mut apps = Vec::new();
    for _ in 0..6 {
        apps.push(StalledApp::copies_to(&private));
        let error = private.read_all(&private.outline()).unwrap_err();
        assert!(error.to_string().contains("not answering"), "{error:#}");
        private.write(&Items::new());
    }
    private.write(&text("fine"));
    assert_eq!(private.items(), text("fine"));
}

/// The second attempt would hang as well, so it does not even start.
#[test]
fn content_that_is_stuck_is_not_read_twice() {
    let private = Private::new();
    let mut app = StalledApp::copies_to(&private);
    let outline = private.outline();
    assert!(private.read_all(&outline).is_err());
    let started = Instant::now();
    assert!(private.read_all(&outline).is_err());
    assert!(started.elapsed() < ms(100));
    // Once the app has ended, the same content can be read again.
    app.quit();
    std::thread::sleep(ms(100));
    assert_eq!(private.read_all(&outline).unwrap(), item(TEXT, b"caption"));
}

/// The app has quit without delivering, so no app could paste the image.
#[test]
fn a_type_with_no_data_behind_it_does_not_block_a_paste() {
    let private = Private::new();
    StalledApp::copies_to(&private).quit();
    let listed = private.outline().items;
    assert!(listed[0].iter().any(|kind| kind == IMAGE), "{listed:?}");
    let custody = Custody::default();
    custody.paste(&private, "result", || Ok(())).unwrap();
    custody.tend(&private);
    assert_eq!(private.items(), item(TEXT, b"caption"));
}

#[test]
fn data_that_follows_its_declaration_is_waited_for() {
    let private = Private::new();
    let kinds = NSArray::from_retained_slice(&[NSString::from_str(TEXT)]);
    // SAFETY: no owner, so nothing is promised.
    unsafe { private.board.declareTypes_owner(&kinds, None) };
    let (name, outline) = (private.name(), private.outline());
    let reading = std::thread::spawn(move || pasteboard::read_all(&name, &outline));
    std::thread::sleep(ms(40));
    let later = NSString::from_str("later");
    assert!(private
        .board
        .setString_forType(&later, &NSString::from_str(TEXT)));
    assert_eq!(reading.join().unwrap().unwrap(), text("later"));
}

/// The app does answer, but only macOS knows whether Quill may see it.
#[test]
fn when_macos_asks_about_access_the_message_says_so() {
    let private = Private::new();
    let mut app = StalledApp::copies_to(&private);
    let mut outline = private.outline();
    outline.asks = true;
    let place = "System Settings > Privacy & Security > Paste from Other Apps";
    let ask = |outline: &Outline| {
        let started = Instant::now();
        let error = private.read_all(outline).unwrap_err().to_string();
        assert!(started.elapsed() < ms(600));
        error
    };
    // The app hangs, or macOS waits for the user's answer.
    let error = ask(&outline);
    assert!(
        error.contains("the app it was copied from hangs"),
        "{error}"
    );
    assert!(
        error.contains("macOS is asking") && error.ends_with(place),
        "{error}"
    );
    // Refused: nothing at all can be read.
    app.quit();
    std::thread::sleep(ms(100));
    for item in &mut outline.items {
        item.retain(|kind| kind != TEXT);
    }
    let error = ask(&outline);
    assert!(error.starts_with(place), "{error}");
}

/// "Might ask" is what macOS reports for an app that never caused an alert.
/// AppKit lists UTF-8 for text that is only there as UTF-16, so one type has
/// no data here.
#[test]
fn readable_content_is_saved_although_macos_might_ask() {
    let private = Private::new();
    let utf16 = "héy".encode_utf16().flat_map(u16::to_le_bytes).collect();
    private.write(&vec![vec![("public.utf16-plain-text".to_owned(), utf16)]]);
    let mut outline = private.outline();
    outline.asks = true;
    assert!(!private.read_all(&outline).unwrap().is_empty());
}

/// Nothing else was copied: a key went down before our own copy arrived.
#[test]
fn a_key_press_is_not_reported_as_another_copy() {
    let (board, custody) = (Fake::holding(text("older")), Custody::default());
    let board = board
        .at(5, |w| w.user_actions += 1)
        .writes_at(15, text("selection"));
    let error = board.capture(&custody).unwrap_err().to_string();
    assert!(error.contains("Quill left it alone"), "{error}");
    assert!(!error.contains("copied"), "{error}");
}

#[test]
fn newer_content_survives_an_expensive_write() {
    let private = Private::new();
    private.write(&text("old"));
    let (large, over) = (item(IMAGE, &vec![7; 200 << 20]), private.outline().count);
    let name = private.name();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(ms(5));
        pasteboard::testing::write_elsewhere(&name, TEXT, b"newer");
    });
    let outcome = private.pasteboard().replace(&large, over);
    writer.join().unwrap();
    assert_eq!(private.items(), text("newer"), "{outcome:?}");
}
