//! Accessibility queries about the focused control: selected text, bounds,
//! editability. Backed by UI Automation on Windows and the Accessibility API on
//! macOS. Nothing on Linux: there `platform::capture` copies the selection.
//!
//! All functions are synchronous and may block on another process — call
//! them from a blocking thread.

use anyhow::Result;

use super::traits::ScreenRect;

/// What the pencil has to know about the focused control.
#[derive(Debug, Clone, Copy)]
pub struct FocusedControl {
    /// The selection if there is one, otherwise the whole control.
    pub rect: ScreenRect,
    /// A text field or document that takes input.
    pub editable: bool,
    /// Some text is selected. A plain caret does not count.
    pub has_selection: bool,
}

/// `None` if nothing is focused.
pub type CaretQuery = Result<Option<FocusedControl>>;

/// Read the selected text and its bounding rect.
///
/// Returns `Ok((None, None))` when the focused element doesn't expose its
/// text or nothing is selected — NOT an error. Returns `Err` only when the
/// accessibility service is unavailable or its permission is missing.
pub fn selected_text_and_bounds() -> Result<(Option<String>, Option<ScreenRect>)> {
    imp::selected_text_and_bounds()
}

/// Bounding rect of the focused element as a whole (not the caret).
pub fn focused_element_bounds() -> Option<ScreenRect> {
    imp::focused_element_bounds()
}

/// What the pencil follows: the control with the focus, and what is selected
/// there.
#[cfg(windows)]
pub use super::uia::FocusedText;

/// Only the pencil asks, and it is disabled here. On macOS, following the caret
/// would mean polling, and Slint's `show()` takes the key focus.
#[cfg(not(windows))]
pub struct FocusedText;

#[cfg(not(windows))]
impl FocusedText {
    /// `events` gets what [`FocusedText::follow`] is about.
    pub fn new(_events: std::sync::mpsc::Sender<super::caret::FocusEvent>) -> Self {
        Self
    }

    /// Is the focused control editable, and where is its selection? `None`
    /// means the accessibility service itself is unavailable, so nothing is
    /// known about the focused control.
    pub fn look(&mut self) -> Option<CaretQuery> {
        None
    }

    /// From now on, be told when the focus changes, and also the selection in
    /// the control of the last `look`. That may take a while, so use first what
    /// `look` has said.
    pub fn follow(&mut self) {}
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::platform::uia::Uia;

    pub fn selected_text_and_bounds() -> Result<(Option<String>, Option<ScreenRect>)> {
        Uia::with(|uia| {
            let text = uia.selected_text().ok().flatten();
            let anchor = uia.selection_bounds().ok().flatten();
            (text, anchor)
        })
    }

    pub fn focused_element_bounds() -> Option<ScreenRect> {
        Uia::with(|uia| uia.element_bounds().ok().flatten())
            .ok()
            .flatten()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use crate::platform::macos::{apps, ax, screens};
    use crate::platform::permission;

    pub fn selected_text_and_bounds() -> Result<(Option<String>, Option<ScreenRect>)> {
        permission::check()?;
        let Some(pid) = apps::frontmost_other_pid()? else {
            return Ok((None, None));
        };
        let (text, bounds) = ax::selected_text_and_bounds(pid);
        Ok((text, bounds.map(screens::to_screen)))
    }

    pub fn focused_element_bounds() -> Option<ScreenRect> {
        permission::check().ok()?;
        let pid = apps::frontmost_other_pid().ok().flatten()?;
        ax::focused_element_bounds(pid).map(screens::to_screen)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    pub fn selected_text_and_bounds() -> Result<(Option<String>, Option<ScreenRect>)> {
        Ok((None, None))
    }

    pub fn focused_element_bounds() -> Option<ScreenRect> {
        None
    }
}
