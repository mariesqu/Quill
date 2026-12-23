//! Focus & caret tracking service.
//!
//! On Windows a dedicated thread installs a WinEvent hook (see
//! `platform::winevent`) and forwards `FocusEvent`s along a
//! `std::sync::mpsc::Sender`. The caller decides what to do with them —
//! currently the floating pencil indicator controller
//! (`ui::pencil_controller`). Other systems have no backend yet:
//! [`CaretHookService::start`] returns `Ok(None)` and spawns nothing.
//!
//! Uses `std::sync::mpsc` (not tokio) because the consumer needs
//! `recv_timeout` for periodic selection-state polling, and neither the
//! producer nor the consumer is running inside a tokio runtime.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use anyhow::Result;

use super::traits::ScreenRect;

/// Events produced by the caret hook service and forwarded to consumers.
///
/// The hook emits raw structural focus events (control gained/lost focus).
/// The consumer (`ui::pencil_controller`) enriches these via UIA to decide
/// whether the focused control is editable and where the caret rect is
/// on-screen.
///
/// `editable`, `anchor`, and `app_hint` on `FocusChanged` are populated
/// by the hook but not all are destructured by the current controller —
/// we keep them so future consumers (e.g. a caret-tracker) can enrich
/// without reshaping this enum.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum FocusEvent {
    /// A new control gained focus.
    ///
    /// - `editable`: best-effort hint from the hook; the controller also
    ///   re-verifies via `Uia::is_editable_text` before showing the pencil.
    /// - `anchor`: bounding rect of the focused control, when available.
    /// - `app_hint`: opaque string for diagnostics — currently `"hwnd=0x…"`.
    FocusChanged {
        editable: bool,
        anchor: Option<ScreenRect>,
        app_hint: String,
    },
    /// Focus moved to a control that cannot be interrogated (e.g. an elevated
    /// window that blocks UIA cross-process queries).
    FocusLost,
}

/// Handle to the background focus-event thread.
///
/// Dropping this value calls [`CaretHookService::stop`] automatically,
/// ensuring the hook thread exits cleanly before control returns to the
/// caller.
#[cfg_attr(not(windows), allow(dead_code))] // never constructed without a backend
pub struct CaretHookService {
    stop_flag: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CaretHookService {
    /// Spawn the hook thread. Events flow on `sender` until `stop()` is
    /// called or the service is dropped.
    ///
    /// Returns `Ok(None)` when this system has no focus-event backend. The
    /// sender is dropped in that case, so its receiver disconnects.
    ///
    /// On Windows the thread installs ONE WinEvent hook:
    /// - `EVENT_SYSTEM_FOREGROUND..EVENT_OBJECT_FOCUS` for focus changes.
    ///
    /// The hook uses `WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS` so
    /// the callback runs on this thread (no DLL injection) and self-events
    /// from Quill are suppressed.
    #[cfg(windows)]
    pub fn start(sender: Sender<FocusEvent>) -> Result<Option<Self>> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_clone = Arc::clone(&stop_flag);

        let thread = std::thread::Builder::new()
            .name("quill-caret-hook".into())
            .spawn(move || {
                if let Err(e) = super::winevent::run_hook_thread(sender, stop_flag_clone) {
                    tracing::error!("caret hook thread exited with error: {e:#}");
                }
            })
            .map_err(|e| anyhow::anyhow!("spawn caret hook thread: {e}"))?;

        Ok(Some(Self {
            stop_flag,
            thread: Some(thread),
        }))
    }

    /// No focus-event backend on this system yet — see the Windows variant.
    #[cfg(not(windows))]
    pub fn start(_sender: Sender<FocusEvent>) -> Result<Option<Self>> {
        Ok(None)
    }

    /// Signal the hook thread to stop and wait for it to exit.
    ///
    /// Safe to call multiple times; subsequent calls are no-ops.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CaretHookService {
    fn drop(&mut self) {
        self.stop();
    }
}
