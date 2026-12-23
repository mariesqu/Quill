//! Native operations on Quill's own windows.
//!
//! Every function needs the native window, which winit creates lazily: call
//! them only after the event loop has spun and `show()` has been called. They
//! return `Err` before that, and on systems without a backend.

use anyhow::Result;
use slint::Window;

/// How [`bring_to_front`] shows the window before raising it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raise {
    /// Show it at its current size.
    Show,
    /// Also unminimize it.
    Restore,
}

/// Give a frameless window the native drop shadow.
pub fn enable_shadow(window: &Window) -> Result<()> {
    imp::enable_shadow(window)
}

/// Raise the window to the top of the Z-order and give it foreground focus.
pub fn bring_to_front(window: &Window, raise: Raise) -> Result<()> {
    imp::bring_to_front(window, raise)
}

/// Give a window that was just shown the keyboard. Windows does this as part
/// of `show()`; on macOS the app has to be activated too.
pub fn focus_for_typing(_window: &Window) -> Result<()> {
    #[cfg(target_os = "macos")]
    imp::bring_to_front(_window, Raise::Show)?;
    Ok(())
}

/// Prepare the event loop. Call once, before creating any window. Only macOS
/// needs it: Quill has no Dock icon there.
pub fn init_event_loop() -> Result<()> {
    #[cfg(target_os = "macos")]
    imp::init_event_loop()?;
    Ok(())
}

/// Follow a new window's native events. Only macOS needs it: to give the
/// focus back when Quill's last window closes and, for the overlay
/// (`is_reference`), to keep `platform::screen`'s scale current.
pub fn install_hooks(_window: &Window, _is_reference: bool) {
    #[cfg(target_os = "macos")]
    imp::install_hooks(_window, _is_reference);
}

/// Start moving a frameless window with the mouse button currently held.
pub fn begin_drag(window: &Window) -> Result<()> {
    imp::begin_drag(window)
}

/// Apply the pencil's native styles: never activated, absent from the
/// taskbar, and — with `click_through` — transparent to the mouse. Only
/// Windows has a pencil so far.
pub fn set_pencil_styles(window: &Window, click_through: bool) -> Result<()> {
    #[cfg(windows)]
    return imp::set_pencil_styles(window, click_through);
    #[cfg(not(windows))]
    {
        let _ = (window, click_through);
        anyhow::bail!(
            "the pencil window style is not supported on {} yet",
            std::env::consts::OS
        )
    }
}

#[cfg(windows)]
mod imp {
    use anyhow::{anyhow, Context, Result};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::Window;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetWindowLongPtrW, PostMessageW, SetForegroundWindow, SetWindowLongPtrW,
        ShowWindow, GWL_EXSTYLE, SW_RESTORE, SW_SHOW, WM_SYSCOMMAND, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    use super::Raise;
    use crate::platform::dwm_shadow;

    /// Extract the native Win32 HWND. Returns an error before the event loop
    /// has spun and `show()` has been called (winit creates the HWND lazily).
    fn hwnd_of(window: &Window) -> Result<HWND> {
        // `slint::Window::window_handle()` returns a `slint::WindowHandle` (not a Result).
        // `slint::WindowHandle` implements `HasWindowHandle` from raw-window-handle 0.6.
        // `HasWindowHandle::window_handle()` returns `Result<WindowHandle<'_>, HandleError>`.
        let slint_handle = window.window_handle();
        let rw_handle = slint_handle
            .window_handle()
            .context("window has no raw window handle (not yet shown)")?;
        match rw_handle.as_raw() {
            RawWindowHandle::Win32(h) => Ok(HWND(h.hwnd.get() as *mut _)),
            other => Err(anyhow!("expected Win32 handle, got {:?}", other)),
        }
    }

    pub fn enable_shadow(window: &Window) -> Result<()> {
        dwm_shadow::enable(hwnd_of(window)?)
    }

    pub fn bring_to_front(window: &Window, raise: Raise) -> Result<()> {
        let hwnd = hwnd_of(window)?;
        let show_cmd = match raise {
            Raise::Show => SW_SHOW,
            Raise::Restore => SW_RESTORE,
        };
        unsafe {
            let _ = ShowWindow(hwnd, show_cmd);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(())
    }

    /// Win32 SC_MOVE trick (0xF012 = SC_MOVE | HTCAPTION): release the mouse
    /// capture, then ask the window manager to run its own move loop.
    pub fn begin_drag(window: &Window) -> Result<()> {
        let hwnd = hwnd_of(window)?;
        unsafe {
            let _ = ReleaseCapture();
            let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(0xF012), LPARAM(0));
        }
        Ok(())
    }

    /// `click_through=true` adds `WS_EX_TRANSPARENT`; `false` removes it so
    /// the pencil can receive clicks.
    pub fn set_pencil_styles(window: &Window, click_through: bool) -> Result<()> {
        let hwnd = hwnd_of(window)?;
        unsafe {
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let base = current | WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
            let new = if click_through {
                base | WS_EX_TRANSPARENT.0
            } else {
                base & !WS_EX_TRANSPARENT.0
            };
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
use crate::platform::macos::windows as imp;

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use anyhow::Result;
    use slint::Window;

    use super::Raise;
    use crate::platform::unsupported;

    pub fn enable_shadow(_window: &Window) -> Result<()> {
        Err(unsupported("the native window shadow"))
    }

    pub fn bring_to_front(_window: &Window, _raise: Raise) -> Result<()> {
        Err(unsupported("bringing a window to the front"))
    }

    pub fn begin_drag(_window: &Window) -> Result<()> {
        Err(unsupported("dragging a frameless window"))
    }
}
