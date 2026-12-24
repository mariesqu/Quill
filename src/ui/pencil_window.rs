//! Floating pencil window. Constructs the Slint `PencilWindow` and
//! exposes helpers to position it and to toggle click-through at runtime.
//! The native styles (click-through, no-taskbar, no-activate) come from
//! `platform::window::set_pencil_styles`.
//!
//! The pencil lives on the Slint main thread. All methods must be called
//! from that thread (they ultimately touch `ComponentHandle`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use slint::{ComponentHandle, Timer, TimerMode};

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

/// How often to look at the pointer while the pencil is visible. A system-wide
/// event for its moves would come far more often. At this rate a click works
/// from the first moment on that the pointer is there, as far as a hand can tell.
const POINTER_INTERVAL: Duration = Duration::from_millis(33);
/// The pencil takes clicks when the pointer is this near to its middle.
const PROXIMITY_PX: i32 = 40;
/// From the corner of the pencil to its middle.
const PENCIL_HALF: i32 = 16;

/// Whether the pencil at `pencil`, its upper left corner, takes the clicks.
fn is_near(pencil: slint::PhysicalPosition, pointer: (i32, i32)) -> bool {
    let dx = pointer.0 - (pencil.x + PENCIL_HALF);
    let dy = pointer.1 - (pencil.y + PENCIL_HALF);
    dx * dx + dy * dy <= PROXIMITY_PX * PROXIMITY_PX
}

/// Let clicks pass through the pencil, except while the pointer is near.
///
/// Every `invoke_watch_pointer(true)` starts to look at the pointer, and
/// `invoke_watch_pointer(false)` ends it: while the pencil is hidden nothing
/// runs, and its window, which is still there, takes no clicks.
pub fn follow_pointer(window: &PencilWindow) {
    let weak = window.as_weak();
    follow_pointer_with(window, screen::cursor_position, move |click_through| {
        weak.upgrade().is_some_and(|window| {
            native_window::set_pencil_styles(window.window(), click_through).is_ok()
        })
    });
}

/// `pointer` is where it is, if that is known. `set_click_through` returns
/// whether it worked.
fn follow_pointer_with(
    window: &PencilWindow,
    pointer: impl Fn() -> Option<(i32, i32)> + 'static,
    set_click_through: impl Fn(bool) -> bool + 'static,
) {
    let is_click_through = Cell::new(true);
    let change = Rc::new(move |click_through: bool| {
        if click_through != is_click_through.get() && set_click_through(click_through) {
            is_click_through.set(click_through);
        }
    });
    let weak = window.as_weak();
    let change_near = Rc::clone(&change);
    let look = Rc::new(move || {
        if let (Some(window), Some(pointer)) = (weak.upgrade(), pointer()) {
            change_near(!is_near(window.window().position(), pointer));
        }
    });
    let timer = Timer::default();
    window.on_watch_pointer(move |on| {
        if !on {
            timer.stop();
            change(true);
        } else if !timer.running() {
            let look = Rc::clone(&look);
            timer.start(TimerMode::Repeated, POINTER_INTERVAL, move || look());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::headless;

    /// What the pencil has asked and told the system.
    #[derive(Default)]
    struct System {
        pointer: Cell<(i32, i32)>,
        looks: Cell<u32>,
        is_click_through: Cell<bool>,
    }

    fn pencil() -> (PencilWindow, Rc<System>) {
        headless::init();
        let window = build().unwrap();
        let system = Rc::new(System::default());
        system.is_click_through.set(true);
        let (asked, told) = (Rc::clone(&system), Rc::clone(&system));
        follow_pointer_with(
            &window,
            move || {
                asked.looks.set(asked.looks.get() + 1);
                Some(asked.pointer.get())
            },
            move |click_through| {
                told.is_click_through.set(click_through);
                true
            },
        );
        (window, system)
    }

    fn a_second() {
        for _ in 0..100 {
            headless::wait(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_pencil_takes_clicks_only_while_the_pointer_is_near() {
        let (window, system) = pencil();
        // Its window is at 0, 0 here, so its middle is at 16, 16.
        system.pointer.set((500, 500));
        window.invoke_watch_pointer(true);
        a_second();
        assert!(system.is_click_through.get());
        for (pointer, is_click_through) in [((56, 16), false), ((57, 16), true), ((16, -24), false)]
        {
            system.pointer.set(pointer);
            headless::wait(POINTER_INTERVAL);
            let now = system.is_click_through.get();
            assert_eq!(now, is_click_through, "{pointer:?}");
        }
    }

    #[test]
    fn nothing_runs_while_the_pencil_is_hidden() {
        let (window, system) = pencil();
        a_second();
        assert_eq!(system.looks.get(), 0);
        assert!(!headless::is_busy());

        window.invoke_watch_pointer(true);
        a_second();
        let looks = system.looks.get();
        assert!((20..=31).contains(&looks), "{looks} looks in a second");

        // Also when it goes while the pointer is on it.
        assert!(!system.is_click_through.get());
        window.invoke_watch_pointer(false);
        assert!(system.is_click_through.get(), "it takes clicks unseen");
        a_second();
        assert_eq!(system.looks.get(), looks);
        assert!(!headless::is_busy());
    }

    #[test]
    fn a_pencil_that_moves_keeps_looking_at_the_same_rate() {
        let (window, system) = pencil();
        for _ in 0..100 {
            // Faster than the timer.
            window.invoke_watch_pointer(true);
            headless::wait(Duration::from_millis(10));
        }
        assert!(system.looks.get() >= 20, "{}", system.looks.get());
    }
}
