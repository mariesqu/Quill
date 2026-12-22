//! Remember which window had the foreground, and give it back later.

use anyhow::Result;

use crate::state::FocusSnapshot;

/// Snapshot the current foreground window, or `None` if this system has no
/// backend for it yet. Cheap; callable from any thread.
pub fn snapshot() -> Option<FocusSnapshot> {
    imp::snapshot()
}

/// Restore foreground to a previously snapshotted window. Called right before
/// `Replace`'s Ctrl+V simulation so the paste lands in the original app.
///
/// `Err` means the original window may not have the foreground, so the paste
/// may land elsewhere.
pub fn restore(snapshot: FocusSnapshot) -> Result<()> {
    imp::restore(snapshot)
}

#[cfg(windows)]
mod imp {
    use anyhow::{bail, Result};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, IsWindow, SetForegroundWindow, ShowWindow,
        SW_RESTORE,
    };

    use crate::state::FocusSnapshot;

    /// The HWND is stored as `isize` because HWND itself is `*mut c_void`
    /// and therefore not thread-safe; `restore` casts it back only at the
    /// moment it calls Win32.
    pub fn snapshot() -> Option<FocusSnapshot> {
        let hwnd = unsafe { GetForegroundWindow() };
        Some(FocusSnapshot {
            window: hwnd.0 as isize,
        })
    }

    /// Windows' `SetForegroundWindow` is gated by UIPI: it only succeeds when
    /// the calling process is already foreground OR was granted permission via
    /// `AllowSetForegroundWindow`. In our case the overlay just had foreground
    /// (the user clicked Replace), so we satisfy rule 1 and the call works.
    /// If it still fails we fall back to `BringWindowToTop` which at least
    /// raises the Z-order.
    pub fn restore(snapshot: FocusSnapshot) -> Result<()> {
        let hwnd = HWND(snapshot.window as *mut _);
        unsafe {
            if !IsWindow(hwnd).as_bool() {
                bail!(
                    "restore_foreground_window: stale HWND {:p} — window no longer exists",
                    hwnd.0
                );
            }
            // Unminimize in case the user minimized the target after the
            // hotkey fired but before clicking Replace.
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = BringWindowToTop(hwnd);
            if !SetForegroundWindow(hwnd).as_bool() {
                bail!(
                    "SetForegroundWindow({:p}) returned false — paste may land on wrong window",
                    hwnd.0
                );
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn snapshot() -> Option<FocusSnapshot> {
        None
    }

    pub fn restore(_snapshot: FocusSnapshot) -> Result<()> {
        Err(crate::platform::unsupported(
            "restoring the previous window",
        ))
    }
}
