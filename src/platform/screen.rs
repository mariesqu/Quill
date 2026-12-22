//! Screen geometry.
//!
//! [`ScreenRect`] units are physical pixels on Windows. macOS has no global
//! pixel space, so there they are points times the overlay window's scale.
//! Convert window sizes with [`units_per_logical_pixel`] and positions with
//! [`window_position`].

use super::traits::ScreenRect;

/// Work area (screen minus taskbar/docks) of the monitor nearest to `rect`.
/// `None` when this system has no backend for it yet.
pub fn work_area_for_rect(rect: ScreenRect) -> Option<ScreenRect> {
    imp::work_area_for_rect(rect)
}

/// Work area of the monitor under the foreground window, falling back to the
/// primary monitor. `None` when this system has no backend for it yet.
pub fn work_area_for_foreground() -> Option<ScreenRect> {
    imp::work_area_for_foreground()
}

/// Mouse cursor position, or `None` if it can't be read.
pub fn cursor_position() -> Option<(i32, i32)> {
    imp::cursor_position()
}

/// Report the overlay window's scale factor. Only macOS uses it.
pub fn set_reference_scale(_scale: f32) {
    #[cfg(target_os = "macos")]
    imp::set_reference_scale(_scale);
}

/// `ScreenRect` units per logical pixel of a window with `window_scale`.
pub fn units_per_logical_pixel(window_scale: f32) -> f32 {
    #[cfg(target_os = "macos")]
    {
        let _ = window_scale;
        imp::reference_scale()
    }
    #[cfg(not(target_os = "macos"))]
    window_scale
}

/// The position to give a Slint window for a point in `ScreenRect` units.
pub fn window_position(x: i32, y: i32) -> slint::WindowPosition {
    #[cfg(target_os = "macos")]
    {
        // Logical, because winit divides a physical position by the scale of
        // the display the window is on now, not the one it moves to.
        let scale = imp::reference_scale();
        slint::LogicalPosition::new(x as f32 / scale, y as f32 / scale).into()
    }
    #[cfg(not(target_os = "macos"))]
    slint::PhysicalPosition::new(x, y).into()
}

/// Opt the process into per-monitor DPI. Only Windows needs the opt-in; it is
/// a no-op elsewhere. Call before creating any window.
pub fn enable_dpi_awareness() {
    #[cfg(windows)]
    imp::enable_dpi_awareness();
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR,
        MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowRect, SM_CXSCREEN,
        SM_CYSCREEN,
    };

    use super::ScreenRect;

    pub fn work_area_for_rect(rect: ScreenRect) -> Option<ScreenRect> {
        let rect = RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        let hmon = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
        Some(work_area(hmon))
    }

    pub fn work_area_for_foreground() -> Option<ScreenRect> {
        let hmon = unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                let pt = POINT { x: 0, y: 0 };
                MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY)
            } else {
                // Prefer the window's containing monitor; if the window rect
                // is invalid, fall back to MonitorFromWindow's own logic.
                let mut wr = RECT::default();
                if GetWindowRect(hwnd, &mut wr).is_ok() {
                    let center = POINT {
                        x: (wr.left + wr.right) / 2,
                        y: (wr.top + wr.bottom) / 2,
                    };
                    MonitorFromPoint(center, MONITOR_DEFAULTTOPRIMARY)
                } else {
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY)
                }
            }
        };
        Some(work_area(hmon))
    }

    /// `rcWork` of `hmon`, or the whole primary screen if the query fails.
    fn work_area(hmon: HMONITOR) -> ScreenRect {
        unsafe {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                ScreenRect {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                }
            } else {
                ScreenRect {
                    left: 0,
                    top: 0,
                    right: GetSystemMetrics(SM_CXSCREEN).max(1),
                    bottom: GetSystemMetrics(SM_CYSCREEN).max(1),
                }
            }
        }
    }

    pub fn cursor_position() -> Option<(i32, i32)> {
        let mut cursor = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut cursor) }.ok()?;
        Some((cursor.x, cursor.y))
    }

    pub fn enable_dpi_awareness() {
        unsafe {
            if let Err(e) =
                SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            {
                tracing::warn!("SetProcessDpiAwarenessContext failed: {e}");
            }
        }
    }
}

#[cfg(target_os = "macos")]
use crate::platform::macos::screens as imp;

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::ScreenRect;

    pub fn work_area_for_rect(_rect: ScreenRect) -> Option<ScreenRect> {
        None
    }

    pub fn work_area_for_foreground() -> Option<ScreenRect> {
        None
    }

    pub fn cursor_position() -> Option<(i32, i32)> {
        None
    }
}
