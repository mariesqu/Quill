#![allow(unused_imports)] // pub use re-exports used by tests and cross-module consumers
//! Everything OS-specific lives here. Code outside this module calls the
//! OS-neutral functions below and never names a native API or handle type.
//! What a system cannot do answers `None` or an error for the user; it never
//! pretends an operation succeeded.

pub mod capture;
pub mod caret;
pub mod context;
#[cfg(windows)]
pub mod dwm_shadow;
pub mod focus;
pub mod hotkey;
#[cfg(any(windows, test))]
mod input;
pub mod launch;
#[cfg(target_os = "linux")]
mod linux;
// Its decisions need no Linux, so they are tested everywhere.
#[cfg(all(test, not(target_os = "linux")))]
#[path = "linux/rules.rs"]
#[allow(dead_code)] // the messages
mod linux_rules;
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
#[cfg(windows)]
mod uia_handler;
pub mod window;
#[cfg(windows)]
mod winevent;

pub use traits::{
    CaptureResult, CaptureSource, ContextProbe, ScreenRect, TextCapture, TextReplace,
};

#[cfg(windows)]
use std::sync::atomic::AtomicU64;

/// Paste-back generation counter. Incremented on every `paste_text` call
/// (BEFORE spawning the delayed-restore thread); each restore thread
/// captures the current generation and only restores if it still matches
/// when the 500 ms delay elapses. Two pastes within the delay window
/// cause the first's snapshot to be stale — it skips the restore and
/// leaves the second paste's state on the clipboard. macOS compares the
/// pasteboard's change count instead, and Linux knows the owner.
#[cfg(windows)]
pub(crate) static PASTE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The clipboard monitor of macOS; see `core::clipboard`, which has the one of
/// the other systems.
#[cfg(target_os = "macos")]
pub fn watch_clipboard(tx: &tokio::sync::mpsc::Sender<String>) {
    macos::monitor::watch(tx);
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
