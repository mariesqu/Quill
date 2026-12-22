//! Runs Slint windows in a test without a display: Slint's software renderer
//! draws them into memory, and the clipboard is a string.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, PlatformError};
use slint::{Rgb8Pixel, SharedPixelBuffer};

thread_local! {
    /// The window created last on this thread.
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    static CLIPBOARD: RefCell<String> = const { RefCell::new(String::new()) };
    static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        WINDOW.set(Some(window.clone()));
        Ok(window)
    }

    fn duration_since_start(&self) -> Duration {
        NOW.get()
    }

    fn set_clipboard_text(&self, text: &str, _: Clipboard) {
        CLIPBOARD.set(text.into());
    }

    fn clipboard_text(&self, _: Clipboard) -> Option<String> {
        Some(clipboard())
    }
}

/// Call before creating a window. Each test has its own thread, and with it
/// its own platform.
pub fn init() {
    static FONTS: std::sync::Once = std::sync::Once::new();
    FONTS.call_once(super::fonts::add_han_font);
    let _ = slint::platform::set_platform(Box::new(Headless));
}

pub fn clipboard() -> String {
    CLIPBOARD.with_borrow(|text| text.clone())
}

/// Let timers and change handlers run, as the event loop does.
pub fn wait(time: Duration) {
    NOW.set(NOW.get() + time);
    // A change handler may trigger the next one.
    for _ in 0..4 {
        slint::platform::update_timers_and_animations();
    }
}

pub fn settle() {
    wait(Duration::from_millis(16));
}

fn key_event(window: &slint::Window, text: &slint::SharedString, down: bool) {
    let text = text.clone();
    window.dispatch_event(if down {
        WindowEvent::KeyPressed { text }
    } else {
        WindowEvent::KeyReleased { text }
    });
}

pub fn press(component: &impl ComponentHandle, key: impl Into<slint::SharedString>) {
    let key = key.into();
    key_event(component.window(), &key, true);
    key_event(component.window(), &key, false);
    settle();
}

/// Press a key while the command key is down: Cmd on macOS, Ctrl elsewhere.
pub fn press_command(component: &impl ComponentHandle, key: impl Into<slint::SharedString>) {
    // Slint swaps the two on macOS.
    let command = slint::platform::Key::Control.into();
    key_event(component.window(), &command, true);
    press(component, key);
    key_event(component.window(), &command, false);
}

pub fn scroll(component: &impl ComponentHandle, x: f32, y: f32, delta_y: f32) {
    component
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(x, y),
            delta_x: 0.0,
            delta_y,
        });
    settle();
}

/// Drag with the left button, as when selecting text.
pub fn drag(component: &impl ComponentHandle, from: (f32, f32), to: (f32, f32)) {
    let window = component.window();
    let button = PointerEventButton::Left;
    let at = |(x, y)| LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position: at(from) });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at(from),
        button,
    });
    window.dispatch_event(WindowEvent::PointerMoved { position: at(to) });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at(to),
        button,
    });
    settle();
}

/// Draw the window created last on this thread.
pub fn picture(width: u32, height: u32) -> SharedPixelBuffer<Rgb8Pixel> {
    let window = WINDOW.with_borrow(|w| w.clone().expect("a window was created"));
    window.set_size(PhysicalSize::new(width, height));
    window.request_redraw();
    settle();
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    window.draw_if_needed(|renderer| {
        renderer.render(buffer.make_mut_slice(), width as usize);
    });
    buffer
}
