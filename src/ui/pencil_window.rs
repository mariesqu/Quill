//! Floating pencil window. Constructs the Slint `PencilWindow` and
//! exposes helpers to position it and to toggle click-through at runtime.
//! The native styles (click-through, no-taskbar, no-activate) come from
//! `platform::window::set_pencil_styles`.
//!
//! The pencil lives on the Slint main thread. All methods must be called
//! from that thread (they ultimately touch `ComponentHandle`).

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::platform::{screen, window as native_window};
use crate::ui::PencilWindow;

/// Build the pencil window.
///
/// Note: the native window is NOT available until the event loop has spun at least
/// once and `show()` has been called. Therefore this function:
///   1. Constructs the Slint window (no show yet)
///   2. Returns the window handle — styles are applied lazily on first show
///      by `pencil_controller::apply_cmd` via `STYLES_APPLIED` thread-local.
///
/// After this function returns, the caller must NOT call `show()` — the
/// `PencilController` will call it after confirming an editable focus.
pub fn build() -> Result<PencilWindow> {
    let window = PencilWindow::new().context("PencilWindow::new failed")?;
    window.set_is_visible(false);
    Ok(window)
}

/// Set the pencil's screen position. `x` / `y` are in physical pixels
/// (the same coordinate space as `platform::traits::ScreenRect`).
pub fn set_position(window: &PencilWindow, x: i32, y: i32) {
    window
        .window()
        .set_position(slint::PhysicalPosition::new(x, y));
}

/// Install a 30 Hz `slint::Timer` that polls the mouse cursor position and
/// toggles click-through off when within `PROXIMITY_PX` of the pencil center.
/// Returns the timer so the caller can keep it alive (dropping it stops the
/// polling).
pub fn install_proximity_toggle(window: &PencilWindow) -> slint::Timer {
    use slint::{Timer, TimerMode};
    use std::cell::Cell;
    use std::rc::Rc;

    const PROXIMITY_PX: i32 = 40;
    const PENCIL_HALF_WIDTH: i32 = 16;
    const PENCIL_HALF_HEIGHT: i32 = 16;

    let weak = window.as_weak();
    let was_click_through: Rc<Cell<bool>> = Rc::new(Cell::new(true));

    let timer = Timer::default();
    timer.start(
        TimerMode::Repeated,
        std::time::Duration::from_millis(33),
        move || {
            let Some(window) = weak.upgrade() else {
                return;
            };

            // Skip all proximity work when the pencil is hidden — there's
            // no UI to toggle click-through on, and polling the cursor
            // and restyling every 33ms while the user is away from any
            // editable control was pure overhead.
            if !window.get_is_visible() {
                return;
            }

            // Read the pencil position.
            let pos = window.window().position();
            let pencil_center = (pos.x + PENCIL_HALF_WIDTH, pos.y + PENCIL_HALF_HEIGHT);

            // Read the cursor position.
            let Some((cursor_x, cursor_y)) = screen::cursor_position() else {
                return;
            };

            let dx = cursor_x - pencil_center.0;
            let dy = cursor_y - pencil_center.1;
            let within = (dx * dx + dy * dy) <= (PROXIMITY_PX * PROXIMITY_PX);

            let should_click_through = !within;
            if should_click_through != was_click_through.get() {
                // Toggled — re-apply styles.
                if native_window::set_pencil_styles(window.window(), should_click_through).is_ok() {
                    was_click_through.set(should_click_through);
                }
            }
        },
    );
    timer
}
