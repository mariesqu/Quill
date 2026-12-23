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
use slint::winit_030::{winit::window::Theme as TitleBar, WinitWindowAccessor};
use slint::ComponentHandle;

use crate::platform::window as native_window;
use crate::ui::{AppBridge, Theme, ThemeChoice, WorkspaceBridge, WorkspaceWindow};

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

/// The tab to open when Quill starts, or `None` to stay in the background.
///
/// A start by hand must not look as if nothing had happened, at least as long
/// as the user has not been told how to use Quill. One at login is silent.
pub fn tab_at_start(at_login: bool, can_be_used: bool, is_new: bool) -> Option<&'static str> {
    match (at_login, can_be_used) {
        (true, _) => None,
        (false, false) => Some("settings"),
        (false, true) => is_new.then_some("write"),
    }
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

/// Follow the theme, now or as soon as the window exists. Its contents need
/// only the property; the system draws the title bar.
pub fn set_theme(window: &WorkspaceWindow, choice: ThemeChoice) {
    let theme = window.global::<Theme>();
    let was_fixed = theme.get_choice() != ThemeChoice::System;
    theme.set_choice(choice);
    if was_fixed || choice != ThemeChoice::System {
        show_title_bar(window);
    }
}

fn show_title_bar(window: &WorkspaceWindow) {
    let title_bar = match window.global::<Theme>().get_choice() {
        ThemeChoice::System => None,
        ThemeChoice::Light => Some(TitleBar::Light),
        ThemeChoice::Dark => Some(TitleBar::Dark),
    };
    let set = |w: &slint::winit_030::winit::window::Window| w.set_theme(title_bar);
    window.window().with_winit_window(set);
}

/// Call after showing the workspace. The native drop shadow is applied only
/// once (guarded by `Once`).
pub fn reapply_visual_treatment(window: &WorkspaceWindow) {
    // The first `show()` has only just made the window. One that follows the
    // system needs nothing.
    if window.global::<Theme>().get_choice() != ThemeChoice::System {
        show_title_bar(window);
    }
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

#[cfg(test)]
mod tests {
    use super::tab_at_start;

    #[test]
    fn quill_opens_a_window_only_when_the_user_has_to_see_something() {
        for is_new in [true, false] {
            assert_eq!(tab_at_start(false, false, is_new), Some("settings"));
            for can_be_used in [true, false] {
                assert_eq!(tab_at_start(true, can_be_used, is_new), None);
            }
        }
        assert_eq!(tab_at_start(false, true, true), Some("write"));
        assert_eq!(tab_at_start(false, true, false), None);
    }
}
