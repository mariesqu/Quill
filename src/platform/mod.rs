#![allow(unused_imports)] // pub use re-exports used by tests and cross-module consumers
//! Everything OS-specific lives here. Code outside this module calls the
//! OS-neutral functions below and never names a native API or handle type.
//! A system without a backend answers `None` or a "not supported" error;
//! it never pretends an operation succeeded.

pub mod capture;
pub mod caret;
pub mod context;
#[cfg(windows)]
pub mod dwm_shadow;
pub mod focus;
pub mod hotkey;
#[cfg(any(not(target_os = "macos"), test))]
mod input;
pub mod launch;
#[cfg(target_os = "macos")]
mod macos;
pub mod permission;
pub mod replace;
pub mod screen;
pub mod selection;
pub mod traits;
pub mod tray;
#[cfg(windows)]
pub mod uia;
pub mod window;
#[cfg(windows)]
mod winevent;

pub use traits::{
    CaptureResult, CaptureSource, ContextProbe, ScreenRect, TextCapture, TextReplace,
};

#[cfg(not(target_os = "macos"))]
use std::sync::atomic::AtomicU64;

/// Paste-back generation counter. Incremented on every `paste_text` call
/// (BEFORE spawning the delayed-restore thread); each restore thread
/// captures the current generation and only restores if it still matches
/// when the 500 ms delay elapses. Two pastes within the delay window
/// cause the first's snapshot to be stale — it skips the restore and
/// leaves the second paste's state on the clipboard. macOS compares the
/// pasteboard's change count instead.
#[cfg(not(target_os = "macos"))]
pub(crate) static PASTE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The clipboard monitor of macOS; see `core::clipboard`, which has the one of
/// the other systems.
#[cfg(target_os = "macos")]
pub fn watch_clipboard(tx: &tokio::sync::mpsc::Sender<String>) {
    macos::monitor::watch(tx);
}

/// Error returned by operations that have no backend on this system yet.
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn unsupported(operation: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{operation} is not supported on {} yet",
        std::env::consts::OS
    )
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
mod tests {
    use super::*;

    #[test]
    fn selection_queries_report_missing_backend() {
        let err = selection::selected_text_and_bounds().unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "reading the selection is not supported on {} yet",
                std::env::consts::OS
            )
        );
        assert!(selection::focused_element_bounds().is_none());
        assert!(selection::editable_caret_or_element_bounds().is_none());
    }

    #[test]
    fn focus_and_screen_queries_report_missing_backend() {
        assert!(focus::snapshot().is_none());
        assert!(focus::restore(crate::state::FocusSnapshot::default()).is_err());

        let rect = ScreenRect {
            left: 0,
            top: 0,
            right: 10,
            bottom: 10,
        };
        assert!(screen::work_area_for_rect(rect).is_none());
        assert!(screen::work_area_for_foreground().is_none());
        assert!(screen::cursor_position().is_none());
    }
}

#[cfg(all(test, not(windows)))]
mod caret_tests {
    use super::*;

    #[test]
    fn caret_service_is_inert_and_disconnects_its_receiver() {
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(caret::CaretHookService::start(tx).unwrap().is_none());
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }
}
