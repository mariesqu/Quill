//! Accessibility queries about the focused control: selected text, bounds,
//! editability. Backed by UI Automation on Windows; no backend elsewhere yet.
//!
//! All functions are synchronous and may block on another process — call
//! them from a blocking thread.

use anyhow::Result;

use super::traits::ScreenRect;

/// `(rect, editable, is_caret)` for the focused control, or `None` if nothing
/// is focused. `is_caret` is `true` when `rect` is the caret/selection rect
/// and `false` when it is the whole element's bounding rect.
pub type CaretQuery = Result<Option<(ScreenRect, bool, bool)>>;

/// Read the selected text and its bounding rect.
///
/// Returns `Ok((None, None))` when the focused element doesn't expose its
/// text or nothing is selected — NOT an error. Returns `Err` only when the
/// accessibility service is unavailable.
pub fn selected_text_and_bounds() -> Result<(Option<String>, Option<ScreenRect>)> {
    imp::selected_text_and_bounds()
}

/// Bounding rect of the focused element as a whole (not the caret).
pub fn focused_element_bounds() -> Option<ScreenRect> {
    imp::focused_element_bounds()
}

/// Combined lookup for the pencil: is the focused control editable, and
/// where is its caret? `None` means the accessibility service itself is
/// unavailable, so nothing is known about the focused control.
pub fn editable_caret_or_element_bounds() -> Option<CaretQuery> {
    imp::editable_caret_or_element_bounds()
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

    pub fn editable_caret_or_element_bounds() -> Option<CaretQuery> {
        // Uia::with lazily initialises COM + IUIAutomation on the calling
        // thread's first call.
        Uia::with(|uia| uia.editable_caret_or_element_bounds()).ok()
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn selected_text_and_bounds() -> Result<(Option<String>, Option<ScreenRect>)> {
        Err(crate::platform::unsupported("reading the selection"))
    }

    pub fn focused_element_bounds() -> Option<ScreenRect> {
        None
    }

    pub fn editable_caret_or_element_bounds() -> Option<CaretQuery> {
        None
    }
}
