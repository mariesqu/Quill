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
    /// The windows created on this thread, in that order.
    static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(Vec::new()) };
    static CLIPBOARD: RefCell<String> = const { RefCell::new(String::new()) };
    static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        WINDOWS.with_borrow_mut(|all| all.push(window.clone()));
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

/// Draw a window at this size with Slint's software renderer. The app uses
/// Skia, which may draw some things differently.
pub fn picture(
    component: &impl ComponentHandle,
    width: u32,
    height: u32,
) -> SharedPixelBuffer<Rgb8Pixel> {
    let is_it = |w: &&Rc<MinimalSoftwareWindow>| std::ptr::eq(w.window(), component.window());
    let window = WINDOWS.with_borrow(|all| all.iter().find(is_it).cloned());
    let window = window.expect("the window was created on this thread");
    window.set_size(PhysicalSize::new(width, height));
    window.request_redraw();
    settle();
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    window.draw_if_needed(|renderer| {
        renderer.render(buffer.make_mut_slice(), width as usize);
    });
    buffer
}

pub fn save_picture(image: &SharedPixelBuffer<Rgb8Pixel>, path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut png = png::Encoder::new(file, image.width(), image.height());
    png.set_color(png::ColorType::Rgb);
    let mut writer = png.write_header().unwrap();
    writer.write_image_data(image.as_bytes()).unwrap();
}

/// Whether a timer or an animation is running in this thread's windows.
pub fn is_busy() -> bool {
    slint::platform::duration_until_next_timer_update().is_some()
        || WINDOWS.with_borrow(|all| all.iter().any(|w| w.has_active_animations()))
}
