//! Tells when the user may have moved to another control or selected something
//! else.
//!
//! On Windows a dedicated thread installs WinEvent hooks (see
//! `platform::winevent`) and forwards `FocusEvent`s along a
//! `std::sync::mpsc::Sender`. The floating pencil (`ui::pencil_controller`)
//! follows them. Other systems have no backend yet:
//! [`CaretHookService::start`] returns `Ok(None)` and spawns nothing.
//!
//! Many apps send no event for a selection. What helps there is [`last_input`]:
//! without a key or the mouse nobody selects anything.

use std::sync::mpsc::Sender;

use anyhow::Result;

/// Only a sign that something has changed: whoever gets it asks UI Automation
/// for the state now (`platform::selection`).
#[cfg_attr(not(windows), allow(dead_code))] // only Windows has a backend
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusEvent {
    /// Another window or control has the focus.
    FocusChanged,
    /// The selection may be another one, or somewhere else on the screen.
    SelectionChanged,
}

/// A number that is another one after every input of the user, a move of the
/// mouse included. `None` if it is not known, as on every system without a
/// backend. Asking costs nearly nothing.
///
/// Never compare which one is larger: it starts again at 0 after 49 days.
pub fn last_input() -> Option<u32> {
    #[cfg(windows)]
    return super::winevent::last_input();
    #[cfg(not(windows))]
    None
}

/// Handle to the background event thread. Dropping it ends the thread.
#[cfg_attr(not(windows), allow(dead_code))] // never constructed without a backend
pub struct CaretHookService {
    #[cfg(windows)]
    hook: super::winevent::HookThread,
}

impl CaretHookService {
    /// Spawn the hook thread. Events flow on `sender` until `stop()` is
    /// called or the service is dropped. Between two events the thread sleeps.
    ///
    /// Returns `Ok(None)` when this system has no backend.
    #[cfg(windows)]
    pub fn start(sender: Sender<FocusEvent>) -> Result<Option<Self>> {
        let hook = super::winevent::HookThread::start(sender)?;
        Ok(Some(Self { hook }))
    }

    /// No backend on this system yet — see the Windows variant.
    #[cfg(not(windows))]
    pub fn start(_sender: Sender<FocusEvent>) -> Result<Option<Self>> {
        Ok(None)
    }

    /// End the hook thread and wait for that.
    ///
    /// Safe to call multiple times; subsequent calls are no-ops.
    pub fn stop(&mut self) {
        #[cfg(windows)]
        self.hook.stop();
    }
}

impl Drop for CaretHookService {
    fn drop(&mut self) {
        self.stop();
    }
}
