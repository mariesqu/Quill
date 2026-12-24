//! Remember which window had the foreground, and give it back later.

use anyhow::Result;

use crate::state::FocusSnapshot;

/// Snapshot the current foreground window. `None` if it is not known, or if
/// Quill itself is in front on macOS and Linux. Cheap; callable from any thread.
pub fn snapshot() -> Option<FocusSnapshot> {
    imp::snapshot()
}

/// Whether a window of Quill has the foreground. Only the pencil asks, which no
/// other system than Windows has.
pub fn is_quill_in_front() -> bool {
    #[cfg(windows)]
    return imp::is_quill_in_front();
    #[cfg(not(windows))]
    false
}

/// Restore foreground to a previously snapshotted window. Called right before
/// `Replace`'s Ctrl+V simulation so the paste lands in the original app.
///
/// `Err` means the original window may not have the foreground, so the paste
/// may land elsewhere. On macOS and Linux the next paste then refuses to run.
///
/// May block for up to a second there, so call it from a blocking thread;
/// `replace::restore_and_paste` does this and the paste in one call.
#[allow(dead_code)] // except on Windows only the smoke tests use it
pub fn restore(snapshot: FocusSnapshot) -> Result<()> {
    imp::restore(snapshot)
}

#[cfg(target_os = "macos")]
pub(super) use imp::target_pid;

#[cfg(windows)]
mod imp {
    use anyhow::{bail, Result};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
        SetForegroundWindow, ShowWindow, SW_RESTORE,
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

    pub fn is_quill_in_front() -> bool {
        let mut pid = 0;
        // SAFETY: without a window, the number stays 0.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
        pid == std::process::id()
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
                bail!("the original window (HWND {:p}) no longer exists", hwnd.0);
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

/// The snapshot holds a process id: macOS activates apps, and an app keeps
/// track of its own focused window.
#[cfg(target_os = "macos")]
mod imp {
    use anyhow::{anyhow, Result};

    use crate::platform::macos::apps;
    use crate::state::FocusSnapshot;

    pub fn snapshot() -> Option<FocusSnapshot> {
        let pid = apps::frontmost_other_pid().unwrap_or_else(|e| {
            tracing::debug!("frontmost app unavailable: {e:#}");
            None
        })?;
        Some(FocusSnapshot {
            window: pid as isize,
        })
    }

    /// The app `snapshot` stands for.
    pub fn target_pid(snapshot: FocusSnapshot) -> Option<apps::Pid> {
        i32::try_from(snapshot.window).ok().filter(|pid| *pid > 0)
    }

    pub fn restore(snapshot: FocusSnapshot) -> Result<()> {
        let pid = target_pid(snapshot).ok_or_else(|| anyhow!("no app to return to"))?;
        apps::bring_to_front(pid)
    }
}

/// The snapshot holds an X11 window and its process.
#[cfg(target_os = "linux")]
mod imp {
    use anyhow::Result;

    use crate::platform::linux::apps;
    use crate::state::FocusSnapshot;

    pub fn snapshot() -> Option<FocusSnapshot> {
        apps::snapshot().unwrap_or_else(|e| {
            tracing::debug!("active window unavailable: {e:#}");
            None
        })
    }

    pub fn restore(snapshot: FocusSnapshot) -> Result<()> {
        apps::bring_to_front(apps::window_of(Some(snapshot))?)
    }
}
