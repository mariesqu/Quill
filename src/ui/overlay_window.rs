//! The floating card's window.
//!
//! Constructs the Slint `OverlayWindow`, applies the native drop shadow, and
//! exposes helpers to position / show / focus the window. Lives on the
//! Slint main thread like `pencil_window` and `workspace_window`.
//!
//! `card::Placement` decides where it goes, from the `anchor_rect` attached to
//! `UiEvent::ShowOverlay`.

use std::sync::Once;

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::platform::{screen, window as native_window};
use crate::ui::{CardBridge, OverlayWindow};

/// Guard so the native drop shadow attribute is written exactly once per
/// process lifetime — same pattern as `workspace_window::VISUAL_ONCE`.
static VISUAL_ONCE: Once = Once::new();

/// Build the overlay window. The native window is not created until the event
/// loop first spins and `show()` is called, so native shadow application is
/// deferred to `reapply_visual_treatment` after the first show.
pub fn build() -> Result<OverlayWindow> {
    let window = OverlayWindow::new().context("OverlayWindow::new failed")?;
    native_window::install_hooks(window.window(), true);
    // macOS shapes the shadow after what is drawn. The shadow Quill asks
    // Windows for is that of a rectangle, and a Linux desktop may have no
    // transparency at all.
    window
        .global::<CardBridge>()
        .set_see_through(cfg!(target_os = "macos"));
    Ok(window)
}

/// Re-apply the native drop shadow after the overlay has been shown for the
/// first time. The shadow is applied only once (guarded by `Once`).
pub fn reapply_visual_treatment(window: &OverlayWindow) {
    screen::set_reference_scale(window.window().scale_factor());
    VISUAL_ONCE.call_once(|| match native_window::enable_shadow(window.window()) {
        Ok(()) => tracing::debug!("overlay native shadow applied after first show"),
        Err(e) => tracing::warn!("overlay native shadow skipped (non-fatal): {e:#}"),
    });
}

/// Place the overlay at a given screen position. Coordinates are
/// in the same space as `platform::traits::ScreenRect`.
pub fn set_position(window: &OverlayWindow, x: i32, y: i32) {
    window.window().set_position(screen::window_position(x, y));
}

/// Give the card the keyboard: its main button, or the text field when there
/// is no text yet. Call it after `show()`.
pub fn focus_text_input(window: &OverlayWindow) {
    if let Err(e) = native_window::focus_for_typing(window.window()) {
        tracing::warn!("overlay has no keyboard focus: {e:#}");
    }
    window.invoke_focus_text_input();
}
