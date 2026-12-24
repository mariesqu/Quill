//! Quill's own windows.

use std::cell::Cell;

use anyhow::{anyhow, Context, Result};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::event::{ElementState, KeyEvent, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, KeyCode, PhysicalKey};
use slint::winit_030::winit::window::WindowId;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::Window;

use super::apps;
use crate::platform::window::Raise;

/// `None` on Wayland.
fn x11_window(window: &Window) -> Result<Option<u32>> {
    let handle = window.window_handle();
    let handle = handle
        .window_handle()
        .context("window has no raw window handle (not yet shown)")?;
    Ok(match handle.as_raw() {
        RawWindowHandle::Xlib(handle) => Some(handle.window as u32),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    })
}

pub fn enable_shadow(_window: &Window) -> Result<()> {
    Err(anyhow!("on Linux the desktop decides about shadows"))
}

/// Also brings a minimized window back.
pub fn bring_to_front(window: &Window, _raise: Raise) -> Result<()> {
    if let Some(window) = x11_window(window)? {
        return apps::raise_when_visible(window);
    }
    // Wayland may only mark the window in the task bar.
    window.with_winit_window(|w| w.focus_window());
    Ok(())
}

pub fn begin_drag(window: &Window) -> Result<()> {
    window
        .with_winit_window(|w| w.drag_window())
        .ok_or_else(|| anyhow!("the window does not exist yet"))?
        .context("drag the window")?;
    DRAGGED.set(id_of(window));
    Ok(())
}

thread_local! {
    /// The window that is dragged, until Slint has seen the button release.
    static DRAGGED: Cell<Option<WindowId>> = const { Cell::new(None) };
    static CONTROL_HELD: Cell<bool> = const { Cell::new(false) };
    static HAS_QUIT_SHORTCUT: Cell<bool> = const { Cell::new(false) };
}

/// Without a tray there is no menu to quit from, so Ctrl+Q does it.
pub fn enable_quit_shortcut(on: bool) {
    HAS_QUIT_SHORTCUT.set(on);
}

fn id_of(window: &Window) -> Option<WindowId> {
    window.with_winit_window(|w| w.id())
}

/// Whether `window` was dragged. It is no longer after this.
fn take_drag(window: &Window) -> bool {
    let is_this = DRAGGED.get().is_some_and(|id| id_of(window) == Some(id));
    if is_this {
        DRAGGED.set(None);
    }
    is_this
}

/// The window manager keeps the release that ends a drag to itself, which
/// leaves the title area pressed. Release it on the next sign of the pointer,
/// outside the window so that nothing is clicked.
fn finish_drag(window: &Window) {
    if take_drag(window) {
        let release = slint::platform::WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(-1.0, -1.0),
            button: slint::platform::PointerEventButton::Left,
        };
        if let Err(e) = window.dispatch_event_with_result(release) {
            tracing::debug!("release after drag: {e}");
        }
    }
}

/// Q, or the key in its place on a layout without Latin letters.
fn is_q(event: &KeyEvent) -> bool {
    match &event.logical_key {
        Key::Character(typed) if typed.is_ascii() => typed.eq_ignore_ascii_case("q"),
        _ => event.physical_key == PhysicalKey::Code(KeyCode::KeyQ),
    }
}

/// End drags, and quit with Ctrl+Q if that was enabled.
pub fn install_hooks(window: &Window) {
    window.on_winit_window_event(|window, event| {
        match event {
            WindowEvent::MouseInput { .. } => {
                take_drag(window);
            }
            WindowEvent::CursorMoved { .. } => finish_drag(window),
            WindowEvent::ModifiersChanged(held) => CONTROL_HELD.set(held.state().control_key()),
            WindowEvent::KeyboardInput { event, .. }
                if HAS_QUIT_SHORTCUT.get()
                    && CONTROL_HELD.get()
                    && event.state == ElementState::Pressed
                    && is_q(event) =>
            {
                tracing::info!("Ctrl+Q");
                let _ = slint::quit_event_loop();
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        EventResult::Propagate
    });
}
