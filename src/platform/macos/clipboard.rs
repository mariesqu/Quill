//! Copying the selection and pasting text through the general pasteboard,
//! leaving the user's clipboard as it was, including images and files.
//! `custody` keeps the user's content meanwhile; `pasteboard` does the I/O.
//!
//! What cannot be kept: macOS does not tell whether content was limited to
//! this device, so what Quill puts back always is; and the change count goes
//! up, so a password manager that clears "its" clipboard later may think that
//! something else was copied. Types that mark passwords are kept.

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Result;
use objc2_app_kit::NSPasteboard;

use super::custody::{Custody, Platform, LATE_COPY_WINDOW};
use super::keys::{self, Shortcut};
use super::pasteboard::{self, Board, Items, Outline, Pasteboard};
use super::{apps, main_thread};
use crate::core::clipboard::{mute_for, DEFAULT_MUTE_MS};

static CUSTODY: LazyLock<Custody> = LazyLock::new(Custody::default);

/// Copy the selection of the frontmost app with Cmd+C. `None` when nothing is
/// selected; an error when it is not text, or when the clipboard cannot be
/// borrowed safely.
pub fn capture_selection() -> Result<Option<String>> {
    let Some(target) = apps::frontmost_other_pid()? else {
        return Ok(None);
    };
    // Also a copy that arrives late must not look like one of the user.
    mute_for(LATE_COPY_WINDOW.as_millis() as u64 + DEFAULT_MUTE_MS);
    let captured = CUSTODY.capture(&General, move || keys::post(Shortcut::Copy, target));
    tend();
    captured
}

/// Paste `text` into the app `target`, which must be in front.
pub fn paste_text(text: &str, target: apps::Pid) -> Result<()> {
    // Before touching the clipboard: is there a right place to paste?
    apps::check_in_front(target)?;
    keys::wait_for_modifiers_released();
    let pasted = CUSTODY.paste(&General, text, move || keys::post(Shortcut::Paste, target));
    tend();
    pasted
}

/// Put the user's content back now and never write to the clipboard again.
pub fn close() -> Result<()> {
    CUSTODY.close(&General)
}

/// Finish in the background what the last operation left to do.
fn tend() {
    CUSTODY.tend_in_background(&General, || {
        let thread = std::thread::Builder::new().name("quill-clipboard-tend".into());
        thread.spawn(|| CUSTODY.tend(&General)).map(|_| ())
    });
}

/// The system clipboard and clock.
pub(super) struct General;

impl Platform for General {
    fn on_main<R: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Board) -> R + Send + 'static,
    ) -> Result<R> {
        main_thread::run(|_| work(&Pasteboard(NSPasteboard::generalPasteboard())))
    }

    fn read_all(&self, outline: &Outline) -> Result<Items> {
        pasteboard::read_all(&pasteboard::general_name(), outline)
    }

    fn read_text(&self, outline: &Outline) -> Result<String> {
        pasteboard::read_text(&pasteboard::general_name(), outline)
    }

    fn now(&self) -> Duration {
        pasteboard::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}
