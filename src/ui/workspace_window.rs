//! The workspace window.
//!
//! A standard app window with title bar + taskbar presence + resizable
//! frame. Unlike the floating card, this window lives on the taskbar and is
//! meant to stay open when the user wants to browse history, tune settings, or
//! review tutor output.
//!
//! Closing the window (OS close button, Alt+F4, Escape) HIDES it — the
//! app only truly quits from the tray's "Quit Quill" menu item. This
//! matches the overlay's model where the tray is the single source of
//! truth for process lifetime.
//!
//! Lives on the Slint main thread like every other window wrapper
//! (`overlay_window`, `pencil_window`).
//! Slint globals are allocated PER WINDOW, so `bridge.rs` seeds and
//! installs callbacks on the WorkspaceWindow's own `AppBridge` instance.

use std::sync::Once;

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::platform::window as native_window;
use crate::ui::{AppBridge, WorkspaceBridge, WorkspaceWindow};

/// Guard so the native drop shadow attribute is written exactly once per
/// process lifetime — same pattern as `overlay_window::VISUAL_ONCE`.
static VISUAL_ONCE: Once = Once::new();

/// Build the workspace window. The native window is not created until the event
/// loop first spins and `show()` is called, so native shadow application is
/// deferred to `reapply_visual_treatment` after the first show.
pub fn build() -> Result<WorkspaceWindow> {
    let window = WorkspaceWindow::new().context("WorkspaceWindow::new failed")?;
    native_window::install_hooks(window.window(), false);
    install_close_to_tray(&window);
    Ok(window)
}

/// Intercept the OS close event so the X button hides the window instead
/// of quitting the app. The tray's "Quit Quill" item is the only path
/// that terminates the process — this matches user expectation for an
/// always-available productivity tool.
fn install_close_to_tray(window: &WorkspaceWindow) {
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        // Explicit hide() in case the response variant below isn't
        // honored by older Slint backends; harmless duplication when
        // it is.
        if let Some(w) = weak.upgrade() {
            w.invoke_rest();
            let _ = w.hide();
        }
        slint::CloseRequestResponse::HideWindow
    });
}

/// Re-apply the native drop shadow after the workspace has been shown for
/// the first time. No-op on subsequent calls (guarded by `Once`).
pub fn reapply_visual_treatment(window: &WorkspaceWindow) {
    VISUAL_ONCE.call_once(|| match native_window::enable_shadow(window.window()) {
        Ok(()) => tracing::debug!("workspace native shadow applied after first show"),
        Err(e) => tracing::warn!("workspace native shadow skipped (non-fatal): {e:#}"),
    });
}

/// Raise the workspace to the top of the Z-order and give it foreground
/// focus. Called from the tray summon path after `show()` so clicking
/// "Open Workspace" while another app is focused actually surfaces it.
pub fn bring_to_front(window: &WorkspaceWindow) {
    // It may have been hidden since yesterday, and "Today" with it.
    if window.global::<AppBridge>().get_current_tab() == "history" {
        window.global::<WorkspaceBridge>().invoke_search();
    }
    if let Err(e) = native_window::bring_to_front(window.window(), native_window::Raise::Restore) {
        tracing::debug!("workspace bring_to_front: {e:#}");
    }
}
