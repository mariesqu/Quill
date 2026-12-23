//! The opt-in clipboard monitor.
//!
//! It runs on a thread of its own, but every look at the pasteboard happens on
//! the main thread, and is only a look at the change count unless something was
//! copied. Text is then read as `pasteboard` describes, without `NSPasteboard`.
//!
//! Since macOS 15.4 the system may ask the user before an app reads what
//! another one has copied. The monitor never causes that question, which would
//! come with every copy: until Quill is always allowed to read, it only says
//! that there is new text, and not which.

use std::time::Duration;

use tokio::sync::mpsc::Sender;

use super::clipboard::General;
use super::custody::Platform;
use crate::core::clipboard::{is_muted, is_worth_reporting, POLL_INTERVAL_MS};

/// Send every newly copied text to `tx` until nobody listens any more. The text
/// is empty when macOS would have to ask the user first.
pub fn watch(tx: &Sender<String>) {
    let mut monitor = Monitor::default();
    while !tx.is_closed() {
        General.sleep(Duration::from_millis(POLL_INTERVAL_MS));
        if let Some(text) = monitor.look(&General, is_muted) {
            if tx.blocking_send(text).is_err() {
                return;
            }
        }
    }
}

#[derive(Default)]
struct Monitor {
    /// The change count at the last look.
    seen: Option<isize>,
}

impl Monitor {
    /// What the user has copied since the last look.
    fn look(&mut self, platform: &impl Platform, is_muted: fn() -> bool) -> Option<String> {
        let seen = self.seen;
        let look = platform.on_main(move |board| {
            let count = board.count();
            // Quill mutes the monitor whenever it writes or borrows.
            let is_new = seen.is_some_and(|seen| seen != count) && !is_muted();
            (count, is_new.then(|| board.outline()))
        });
        // The main thread may be busy; the next look finds the same.
        let (count, outline) = look.ok()?;
        self.seen = Some(count);
        let outline = match outline? {
            Ok(outline) => outline,
            Err(e) => {
                tracing::debug!("clipboard monitor: {e:#}");
                return None;
            }
        };
        if !outline.has_text() || outline.has_files() || outline.is_not_a_selection() {
            return None;
        }
        if outline.asks {
            return Some(String::new());
        }
        match platform.read_text(&outline) {
            Ok(text) => Some(text).filter(|text| is_worth_reporting(text)),
            Err(e) => {
                tracing::debug!("clipboard monitor: {e:#}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use anyhow::Result;

    use super::super::pasteboard::{Board, Items, Outline, Replaced};
    use super::*;

    const TEXT: &str = "public.utf8-plain-text";

    /// Notes what is asked of the clipboard.
    #[derive(Default)]
    struct Fake {
        outline: RefCell<Outline>,
        outlines: Cell<u32>,
        reads: Cell<u32>,
    }

    impl Fake {
        fn copy(&self, kinds: &[&str]) {
            let mut outline = self.outline.borrow_mut();
            outline.count += 1;
            outline.items = vec![kinds.iter().map(|kind| kind.to_string()).collect()];
        }

        fn asked(&self) -> (u32, u32) {
            (self.outlines.take(), self.reads.take())
        }
    }

    impl Board for Fake {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
        fn count(&self) -> isize {
            self.outline.borrow().count
        }
        fn user_actions(&self) -> u32 {
            0
        }
        fn outline(&self) -> Result<Outline> {
            self.outlines.set(self.outlines.get() + 1);
            Ok(self.outline.borrow().clone())
        }
        fn rehearse(&self, _: &Items) -> Result<()> {
            panic!("the monitor never writes")
        }
        fn replace(&self, _: &Items, _: isize) -> Replaced {
            panic!("the monitor never writes")
        }
    }

    impl Platform for Fake {
        fn on_main<R: Send + 'static>(
            &self,
            work: impl FnOnce(&dyn Board) -> R + Send + 'static,
        ) -> Result<R> {
            Ok(work(self))
        }
        fn read_all(&self, _: &Outline) -> Result<Items> {
            panic!("only text is read")
        }
        fn read_text(&self, _: &Outline) -> Result<String> {
            self.reads.set(self.reads.get() + 1);
            Ok("three copied words".into())
        }
        fn now(&self) -> Duration {
            Duration::ZERO
        }
        fn sleep(&self, _: Duration) {}
    }

    #[test]
    fn only_a_new_copy_of_text_is_read_and_reported_once() {
        let (board, mut monitor) = (Fake::default(), Monitor::default());
        board.copy(&[TEXT]);
        let mut look = |muted: fn() -> bool| monitor.look(&board, muted);
        assert_eq!(look(|| false), None, "it was there before");
        for _ in 0..5 {
            assert_eq!(look(|| false), None);
        }
        assert_eq!(board.asked(), (0, 0), "idle, only the count is compared");

        board.copy(&[TEXT]);
        assert_eq!(look(|| false).as_deref(), Some("three copied words"));
        assert_eq!(look(|| false), None);
        assert_eq!(board.asked(), (1, 1));

        // Quill's own writes, also when the muting has ended.
        board.copy(&[TEXT]);
        assert_eq!(look(|| true), None);
        assert_eq!(look(|| false), None);
        assert_eq!(board.asked(), (0, 0));

        for kinds in [
            &["public.png"][..],
            &[TEXT, "public.file-url"],
            &[TEXT, "org.nspasteboard.ConcealedType"],
            &[TEXT, "org.nspasteboard.TransientType"],
        ] {
            board.copy(kinds);
            assert_eq!(look(|| false), None);
            assert_eq!(board.asked(), (1, 0), "{kinds:?} is not read");
        }
    }

    #[test]
    fn macos_never_has_to_ask_because_of_the_monitor() {
        let (board, mut monitor) = (Fake::default(), Monitor::default());
        board.outline.borrow_mut().asks = true;
        assert_eq!(monitor.look(&board, || false), None);
        board.copy(&[TEXT]);
        let text = monitor.look(&board, || false);
        assert_eq!(text.as_deref(), Some(""), "new, and not what");
        assert_eq!(board.asked(), (1, 0));
    }
}
