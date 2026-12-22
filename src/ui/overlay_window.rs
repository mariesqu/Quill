//! Tier 1 — Ephemeral Overlay Window.
//!
//! Constructs the Slint `OverlayWindow`, applies the native drop shadow, and
//! exposes helpers to position / show / focus the window. Lives on the
//! Slint main thread like `pencil_window` and `workspace_window`.
//!
//! Near-caret positioning is handled by `bridge::position_overlay` using
//! the `anchor_rect` attached to `UiEvent::ShowOverlay` (captured via UIA
//! in `engine::hotkey_flow::handle_hotkey` before focus is stolen).

use std::sync::Once;

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::platform::window as native_window;
use crate::ui::OverlayWindow;

/// Guard so the native drop shadow attribute is written exactly once per
/// process lifetime — same pattern as `workspace_window::VISUAL_ONCE`.
static VISUAL_ONCE: Once = Once::new();

/// Build the overlay window. The native window is not created until the event
/// loop first spins and `show()` is called, so native shadow application is
/// deferred to `reapply_visual_treatment` after the first show.
pub fn build() -> Result<OverlayWindow> {
    OverlayWindow::new().context("OverlayWindow::new failed")
}

/// Re-apply the native drop shadow after the overlay has been shown for the
/// first time. No-op on subsequent calls (guarded by `Once`).
pub fn reapply_visual_treatment(window: &OverlayWindow) {
    VISUAL_ONCE.call_once(|| match native_window::enable_shadow(window.window()) {
        Ok(()) => tracing::debug!("overlay native shadow applied after first show"),
        Err(e) => tracing::warn!("overlay native shadow skipped (non-fatal): {e:#}"),
    });
}

/// Place the overlay at a given screen-physical position. Coordinates are
/// in the same space as `platform::traits::ScreenRect`.
pub fn set_position(window: &OverlayWindow, x: i32, y: i32) {
    window
        .window()
        .set_position(slint::PhysicalPosition::new(x, y));
}

/// Move input focus to the overlay's TextInput so the user can type
/// immediately without a prior mouse click. Invokes the Slint-side
/// `focus-text-input` callback which internally calls `text-input.focus()`.
///
/// MUST be called AFTER `show()` — the TextInput element does not exist
/// as a focusable target until the window is materialized.
pub fn focus_text_input(window: &OverlayWindow) {
    window.invoke_focus_text_input();
}
