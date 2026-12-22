//! Simulated copy / paste keystrokes.

pub(crate) use imp::{ensure_supported, simulate_copy, simulate_paste};

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::{LazyLock, Mutex};

    use enigo::{Direction, Key, Keyboard};

    /// Process-wide cached `Enigo` instance shared by `simulate_copy`
    /// and `simulate_paste`. Creating a new `Enigo` opens an
    /// X11/Wayland/AppKit/Win32 connection; on Linux in particular this is
    /// non-trivial and wasteful to do on every hotkey press.
    ///
    /// Access is serialised through a `Mutex` so concurrent hotkey + paste-back
    /// sequences don't race. `Option` because construction can fail (e.g. a
    /// headless build environment); callers simply no-op on `None`.
    static SHARED_ENIGO: LazyLock<Mutex<Option<enigo::Enigo>>> =
        LazyLock::new(|| Mutex::new(enigo::Enigo::new(&enigo::Settings::default()).ok()));

    /// Lets callers fail before they touch the clipboard on systems where
    /// the keystroke could never follow.
    pub(crate) fn ensure_supported() -> Result<(), String> {
        Ok(())
    }

    /// Best effort: key errors are ignored so the modifier release always runs.
    /// A copy that had no effect shows up as an unchanged clipboard.
    pub(crate) fn simulate_copy() -> Result<(), String> {
        if let Ok(mut guard) = SHARED_ENIGO.lock() {
            if let Some(e) = guard.as_mut() {
                let _ = e.key(Key::Control, Direction::Press);
                let _ = e.key(Key::Unicode('c'), Direction::Click);
                let _ = e.key(Key::Control, Direction::Release);
            }
        }
        Ok(())
    }

    pub(crate) fn simulate_paste() -> Result<(), String> {
        let mut guard = SHARED_ENIGO
            .lock()
            .map_err(|e| format!("Enigo mutex poisoned: {e}"))?;
        let e = guard
            .as_mut()
            .ok_or_else(|| "Enigo not available on this platform".to_string())?;
        e.key(Key::Control, Direction::Press)
            .map_err(|e| e.to_string())?;
        e.key(Key::Unicode('v'), Direction::Click)
            .map_err(|e| e.to_string())?;
        e.key(Key::Control, Direction::Release)
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// enigo is not a dependency on macOS (see `Cargo.toml`). Until macOS has its
/// own backend, every call fails.
#[cfg(target_os = "macos")]
mod imp {
    pub(crate) fn ensure_supported() -> Result<(), String> {
        Err(crate::platform::unsupported("simulated copy/paste").to_string())
    }

    pub(crate) fn simulate_copy() -> Result<(), String> {
        ensure_supported()
    }

    pub(crate) fn simulate_paste() -> Result<(), String> {
        ensure_supported()
    }
}
