//! Copying the selection and pasting text through the general pasteboard,
//! leaving the user's clipboard as it was, including images and files.
//!
//! `NSPasteboard.changeCount` goes up on every write by any app. It tells a
//! copy of the same text from no copy at all, and tells whether the content
//! about to be replaced is still ours.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::AnyThread;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString};

use super::keys::{self, Shortcut};
use super::{apps, main_thread};
use crate::core::clipboard::mute_default;

/// Longest wait for the app to react to Cmd+C. All of it is spent only when
/// nothing is selected.
const COPY_TIMEOUT: Duration = Duration::from_millis(250);
/// Apps clear the pasteboard first and add the text a moment later.
const CONTENT_TIMEOUT: Duration = Duration::from_millis(100);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Time the target app gets to read the pasted text.
const PASTE_RESTORE_DELAY: Duration = Duration::from_millis(500);

/// Asks clipboard managers not to record Quill's temporary content.
const TRANSIENT_TYPE: &str = "org.nspasteboard.TransientType";

/// Every item with the data of all its types.
type Items = Vec<Vec<(String, Vec<u8>)>>;

#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    count: isize,
    items: Items,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Content {
    count: isize,
    text: Option<String>,
    has_files: bool,
}

trait Clipboard {
    fn snapshot(&self) -> Result<Snapshot>;
    /// The content, or `None` while the change count is still `since`.
    fn changed_since(&self, since: isize) -> Result<Option<Content>>;
    /// Replace the content with `text` and return the new change count.
    fn write_text(&self, text: &str) -> Result<isize>;
    /// Put `items` back, unless something changed after `expected`.
    fn restore(&self, items: Items, expected: isize) -> Result<bool>;
}

trait Clock {
    fn now(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}

struct SystemClock(Instant);

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Text that `copy` puts on the clipboard, or `None` when it copies nothing.
fn capture_with(
    clipboard: &impl Clipboard,
    clock: &impl Clock,
    copy: impl FnOnce() -> Result<()>,
) -> Result<Option<String>> {
    let saved = clipboard.snapshot()?;
    copy()?;

    let copied_at = clock.now();
    let first = loop {
        if let Some(content) = clipboard.changed_since(saved.count)? {
            break content;
        }
        if clock.now() - copied_at >= COPY_TIMEOUT {
            return Ok(None);
        }
        clock.sleep(POLL_INTERVAL);
    };

    let changed_at = clock.now();
    let mut content = first;
    while content.text.is_none() && !content.has_files {
        if clock.now() - changed_at >= CONTENT_TIMEOUT {
            break;
        }
        clock.sleep(POLL_INTERVAL);
        if let Some(latest) = clipboard.changed_since(saved.count)? {
            content = latest;
        }
    }

    if !clipboard.restore(saved.items, content.count)? {
        tracing::debug!("clipboard changed again after the copy; not restoring it");
    }
    // A file copied in Finder also carries its name as text.
    if content.has_files {
        return Ok(None);
    }
    Ok(content
        .text
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty()))
}

/// The user's content while pasted text sits on the clipboard.
struct Pending {
    /// Change count of the pasted text.
    count: isize,
    items: Items,
}

/// Put `text` on the clipboard, and keep the user's content for
/// [`finish_paste`]. A second paste before the first was undone keeps the
/// user's content rather than the first pasted text.
fn begin_paste(
    clipboard: &impl Clipboard,
    pending: &Mutex<Option<Pending>>,
    text: &str,
) -> Result<isize> {
    let mut pending = pending.lock().unwrap();
    let current = clipboard.snapshot()?;
    let items = match pending.take() {
        Some(earlier) if earlier.count == current.count => earlier.items,
        _ => current.items,
    };
    let count = clipboard.write_text(text)?;
    *pending = Some(Pending { count, items });
    Ok(count)
}

/// Undo the [`begin_paste`] that returned `count`, unless a newer paste or
/// another app has replaced the content since.
fn finish_paste(
    clipboard: &impl Clipboard,
    pending: &Mutex<Option<Pending>>,
    count: isize,
) -> Result<()> {
    let mut pending = pending.lock().unwrap();
    if let Some(ours) = pending.take_if(|p| p.count == count) {
        clipboard.restore(ours.items, count)?;
    }
    Ok(())
}

/// Copy the selection of the frontmost app with Cmd+C.
pub fn capture_selection() -> Result<Option<String>> {
    let Some(target) = apps::frontmost_other_pid()? else {
        return Ok(None);
    };
    mute_default();
    capture_with(&General, &SystemClock(Instant::now()), || {
        keys::post(Shortcut::Copy, target)
    })
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// Paste `text` into the app `platform::focus` restored.
pub fn paste_text(text: &str) -> Result<()> {
    // Before touching the clipboard: is there a right place to paste?
    let target = apps::take_paste_target()?;
    keys::wait_for_modifiers_released();
    mute_default();

    let count = begin_paste(&General, &PENDING, text)?;
    if let Err(e) = keys::post(Shortcut::Paste, target) {
        finish_paste(&General, &PENDING, count)?;
        return Err(e);
    }
    std::thread::spawn(move || {
        std::thread::sleep(PASTE_RESTORE_DELAY);
        if let Err(e) = finish_paste(&General, &PENDING, count) {
            tracing::warn!("could not restore the clipboard after pasting: {e:#}");
        }
    });
    Ok(())
}

/// The system clipboard, used on the main thread.
struct General;

impl Clipboard for General {
    fn snapshot(&self) -> Result<Snapshot> {
        main_thread::run(|_| snapshot_of(&NSPasteboard::generalPasteboard()))
    }

    fn changed_since(&self, since: isize) -> Result<Option<Content>> {
        main_thread::run(move |_| content_of(&NSPasteboard::generalPasteboard(), since))
    }

    fn write_text(&self, text: &str) -> Result<isize> {
        let text = text.to_owned();
        main_thread::run(move |_| write_text_to(&NSPasteboard::generalPasteboard(), &text))?
    }

    fn restore(&self, items: Items, expected: isize) -> Result<bool> {
        main_thread::run(move |_| restore_to(&NSPasteboard::generalPasteboard(), items, expected))?
    }
}

fn snapshot_of(board: &NSPasteboard) -> Snapshot {
    let count = board.changeCount();
    let items = board
        .pasteboardItems()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    item.types()
                        .iter()
                        .filter_map(|kind| {
                            let data = item.dataForType(&kind)?;
                            Some((kind.to_string(), data.to_vec()))
                        })
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default();
    Snapshot { count, items }
}

fn content_of(board: &NSPasteboard, since: isize) -> Option<Content> {
    let count = board.changeCount();
    if count == since {
        return None;
    }
    // SAFETY: constant strings exported by AppKit.
    let (string, file) = unsafe { (NSPasteboardTypeString, NSPasteboardTypeFileURL) };
    let has_files = board
        .types()
        .is_some_and(|types| types.iter().any(|kind| *kind == *file));
    Some(Content {
        count,
        text: board.stringForType(string).map(|text| text.to_string()),
        has_files,
    })
}

fn write_items(board: &NSPasteboard, items: Items) -> Result<isize> {
    let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .into_iter()
        .filter(|types| !types.is_empty())
        .map(|types| {
            let item = NSPasteboardItem::init(NSPasteboardItem::alloc());
            for (kind, data) in types {
                item.setData_forType(&NSData::with_bytes(&data), &NSString::from_str(&kind));
            }
            ProtocolObject::from_retained(item)
        })
        .collect();
    board.clearContents();
    if !items.is_empty() && !board.writeObjects(&NSArray::from_retained_slice(&items)) {
        bail!("the system refused to write to the clipboard");
    }
    Ok(board.changeCount())
}

fn write_text_to(board: &NSPasteboard, text: &str) -> Result<isize> {
    // SAFETY: a constant string exported by AppKit.
    let string = unsafe { NSPasteboardTypeString };
    write_items(
        board,
        vec![vec![
            (string.to_string(), text.as_bytes().to_vec()),
            (TRANSIENT_TYPE.to_owned(), Vec::new()),
        ]],
    )
}

fn restore_to(board: &NSPasteboard, items: Items, expected: isize) -> Result<bool> {
    if board.changeCount() != expected {
        return Ok(false);
    }
    write_items(board, items)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use anyhow::anyhow;

    use super::*;

    fn text_items(text: &str) -> Items {
        vec![vec![("text".into(), text.as_bytes().to_vec())]]
    }

    fn image_items() -> Items {
        vec![vec![("public.png".into(), vec![1, 2, 3])]]
    }

    /// Clipboard whose content follows a script of (time, items) writes.
    #[derive(Default)]
    struct Fake {
        now: Cell<Duration>,
        count: Cell<isize>,
        items: RefCell<Items>,
        script: RefCell<Vec<(u64, bool, Items)>>,
    }

    impl Fake {
        fn holding(items: Items) -> Self {
            let fake = Fake::default();
            fake.count.set(40);
            *fake.items.borrow_mut() = items;
            fake
        }

        /// At `ms`, another app clears the clipboard and writes `items`.
        fn then_at(self, ms: u64, items: Items) -> Self {
            self.script.borrow_mut().push((ms, true, items));
            self
        }

        /// At `ms`, the same app adds `items` without a new change count.
        fn then_filled_at(self, ms: u64, items: Items) -> Self {
            self.script.borrow_mut().push((ms, false, items));
            self
        }

        fn write(&self, items: Items) -> isize {
            *self.items.borrow_mut() = items;
            self.count.set(self.count.get() + 1);
            self.count.get()
        }

        fn capture(&self) -> Option<String> {
            capture_with(self, self, || Ok(())).unwrap()
        }

        fn elapsed_ms(&self) -> u128 {
            self.now.get().as_millis()
        }
    }

    impl Clock for Fake {
        fn now(&self) -> Duration {
            self.now.get()
        }

        fn sleep(&self, duration: Duration) {
            self.now.set(self.now.get() + duration);
            let now = self.now.get();
            let due = |at: &u64| Duration::from_millis(*at) <= now;
            while self.script.borrow().first().is_some_and(|(at, ..)| due(at)) {
                let (_, is_new, items) = self.script.borrow_mut().remove(0);
                if is_new {
                    self.write(items);
                } else {
                    *self.items.borrow_mut() = items;
                }
            }
        }
    }

    impl Clipboard for Fake {
        fn snapshot(&self) -> Result<Snapshot> {
            Ok(Snapshot {
                count: self.count.get(),
                items: self.items.borrow().clone(),
            })
        }

        fn changed_since(&self, since: isize) -> Result<Option<Content>> {
            if self.count.get() == since {
                return Ok(None);
            }
            let items = self.items.borrow();
            let find = |kind: &str| items.iter().flatten().find(|(k, _)| k == kind);
            Ok(Some(Content {
                count: self.count.get(),
                text: find("text").map(|(_, d)| String::from_utf8(d.clone()).unwrap()),
                has_files: find("file").is_some(),
            }))
        }

        fn write_text(&self, text: &str) -> Result<isize> {
            Ok(self.write(text_items(text)))
        }

        fn restore(&self, items: Items, expected: isize) -> Result<bool> {
            if self.count.get() != expected {
                return Ok(false);
            }
            self.write(items);
            Ok(true)
        }
    }

    #[test]
    fn capture_returns_as_soon_as_the_copy_lands_and_restores() {
        let board = Fake::holding(text_items("old")).then_at(15, text_items(" new \n"));
        assert_eq!(board.capture().as_deref(), Some("new"));
        assert_eq!(board.elapsed_ms(), 15);
        assert_eq!(*board.items.borrow(), text_items("old"));
    }

    #[test]
    fn copying_the_text_already_on_the_clipboard_is_still_a_capture() {
        let board = Fake::holding(text_items("same")).then_at(10, text_items("same"));
        assert_eq!(board.capture().as_deref(), Some("same"));
    }

    #[test]
    fn no_copy_means_no_capture_and_an_untouched_clipboard() {
        let board = Fake::holding(text_items("old"));
        assert_eq!(board.capture(), None);
        assert_eq!(board.count.get(), 40);
        assert_eq!(board.elapsed_ms(), COPY_TIMEOUT.as_millis());
    }

    #[test]
    fn images_and_an_empty_clipboard_are_put_back() {
        for before in [image_items(), Items::new()] {
            let board = Fake::holding(before.clone()).then_at(10, text_items("new"));
            assert_eq!(board.capture().as_deref(), Some("new"));
            assert_eq!(*board.items.borrow(), before);
        }
    }

    #[test]
    fn text_added_after_the_clear_is_waited_for() {
        let board = Fake::holding(image_items())
            .then_at(10, Items::new())
            .then_filled_at(30, text_items("late"));
        assert_eq!(board.capture().as_deref(), Some("late"));
        assert_eq!(board.elapsed_ms(), 30);
        assert_eq!(*board.items.borrow(), image_items());
    }

    #[test]
    fn a_copy_without_text_is_undone_and_captures_nothing() {
        let files = vec![vec![
            ("file".into(), b"file:///a.txt".to_vec()),
            ("text".into(), b"a.txt".to_vec()),
        ]];
        for copied in [image_items(), files] {
            let board = Fake::holding(text_items("old")).then_at(10, copied);
            assert_eq!(board.capture(), None);
            assert_eq!(*board.items.borrow(), text_items("old"));
        }
    }

    #[test]
    fn a_failed_copy_leaves_the_clipboard_alone() {
        let board = Fake::holding(image_items());
        assert!(capture_with(&board, &board, || Err(anyhow!("no"))).is_err());
        assert_eq!(board.count.get(), 40);
    }

    #[test]
    fn pasting_puts_the_previous_content_back() {
        let board = Fake::holding(image_items());
        let pending = Mutex::new(None);
        let count = begin_paste(&board, &pending, "result").unwrap();
        assert_eq!(*board.items.borrow(), text_items("result"));
        finish_paste(&board, &pending, count).unwrap();
        assert_eq!(*board.items.borrow(), image_items());
    }

    #[test]
    fn a_second_paste_keeps_the_users_content_not_the_first_paste() {
        let board = Fake::holding(text_items("mine"));
        let pending = Mutex::new(None);
        let first = begin_paste(&board, &pending, "one").unwrap();
        let second = begin_paste(&board, &pending, "two").unwrap();
        finish_paste(&board, &pending, first).unwrap();
        assert_eq!(*board.items.borrow(), text_items("two"));
        finish_paste(&board, &pending, second).unwrap();
        assert_eq!(*board.items.borrow(), text_items("mine"));
    }

    #[test]
    fn content_copied_after_the_paste_is_kept() {
        let board = Fake::holding(text_items("old"));
        let pending = Mutex::new(None);
        let count = begin_paste(&board, &pending, "result").unwrap();
        board.write(text_items("newer"));
        finish_paste(&board, &pending, count).unwrap();
        assert_eq!(*board.items.borrow(), text_items("newer"));
    }

    /// Uses a private pasteboard, never the user's clipboard.
    #[test]
    fn a_real_pasteboard_round_trips_all_types_of_all_items() {
        let board = NSPasteboard::pasteboardWithUniqueName();
        let items: Items = vec![
            vec![
                ("public.png".into(), vec![0, 159, 146, 150]),
                ("public.utf8-plain-text".into(), b"caption".to_vec()),
            ],
            vec![("public.utf8-plain-text".into(), "zweite é".into())],
        ];
        write_items(&board, items.clone()).unwrap();
        let saved = snapshot_of(&board);
        assert_eq!(saved.items, items);

        let ours = write_text_to(&board, "result").unwrap();
        assert_eq!(content_of(&board, ours), None);
        let content = content_of(&board, saved.count).unwrap();
        assert_eq!(content.text.as_deref(), Some("result"));
        assert!(!content.has_files);

        assert!(!restore_to(&board, saved.items.clone(), ours - 1).unwrap());
        assert!(restore_to(&board, saved.items, ours).unwrap());
        assert_eq!(snapshot_of(&board).items, items);
    }
}
