//! Quill's own windows and its place among other apps.

use std::cell::Cell;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSView, NSWindow, NSWindowCollectionBehavior};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::event_loop::EventLoop;
use slint::winit_030::winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::Window;

use super::{launch, main_thread, screens, termination};
use crate::platform::window::Raise;

/// Select Slint's backend with no Dock icon, and without taking the focus
/// from the user's app at launch. Must run before any window is created.
pub fn init_event_loop() -> Result<()> {
    // Before the event loop exists, so that it is asked first.
    launch::watch_start();
    let mut builder = EventLoop::with_user_event();
    builder
        .with_activation_policy(ActivationPolicy::Accessory)
        .with_activate_ignoring_other_apps(false);
    let backend = i_slint_backend_winit::Backend::builder()
        .with_event_loop_builder(builder)
        // See `i-slint-backend-winit` in Cargo.toml.
        .with_default_menu_bar(false)
        .build()
        .context("create the winit backend")?;
    slint::platform::set_platform(Box::new(backend)).context("select the winit backend")?;
    main_thread::mark_event_loop();
    termination::before_termination(crate::platform::replace::flush_clipboard);
    Ok(())
}

fn main_thread_marker() -> Result<MainThreadMarker> {
    MainThreadMarker::new().ok_or_else(|| anyhow!("windows can only be used on the main thread"))
}

fn ns_window(_mtm: MainThreadMarker, window: &Window) -> Result<Retained<NSWindow>> {
    let handle = window.window_handle();
    let handle = handle
        .window_handle()
        .context("window has no raw window handle (not yet shown)")?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(anyhow!("expected an AppKit handle"));
    };
    // SAFETY: winit's handle points to the window's live NSView; this runs on
    // the main thread and `window` outlives the borrow.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    view.window()
        .ok_or_else(|| anyhow!("the view has no window"))
}

pub fn enable_shadow(window: &Window) -> Result<()> {
    let window = ns_window(main_thread_marker()?, window)?;
    window.setHasShadow(true);
    window.invalidateShadow();
    Ok(())
}

pub fn bring_to_front(window: &Window, raise: Raise) -> Result<()> {
    let mtm = main_thread_marker()?;
    let window = ns_window(mtm, window)?;
    match raise {
        // Follow the user to the current Space instead of switching to the
        // one where the window was last shown, also over a full-screen app.
        Raise::Show => window.setCollectionBehavior(
            window.collectionBehavior()
                | NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        ),
        Raise::Restore if window.isMiniaturized() => window.deminiaturize(None),
        Raise::Restore => {}
    }
    let app = NSApplication::sharedApplication(mtm);
    app.unhideWithoutActivation();
    // Its replacement, `activate`, exists only since macOS 14.
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    window.makeKeyAndOrderFront(None);
    Ok(())
}

pub fn begin_drag(window: &Window) -> Result<()> {
    window
        .with_winit_window(|w| w.drag_window())
        .ok_or_else(|| anyhow!("the window does not exist yet"))?
        .context("drag the window")?;
    DRAGGED.set(true);
    Ok(())
}

thread_local! {
    /// A drag started and Slint has not seen the button release yet.
    static DRAGGED: Cell<bool> = const { Cell::new(false) };
}

/// AppKit may keep the release that ends a drag to itself, which leaves the
/// title area pressed. Release it on the next sign of the pointer, outside
/// the window so that nothing is clicked.
fn finish_drag(window: &Window) {
    if DRAGGED.take() {
        let release = slint::platform::WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(-1.0, -1.0),
            button: slint::platform::PointerEventButton::Left,
        };
        if let Err(e) = window.dispatch_event_with_result(release) {
            tracing::debug!("release after drag: {e}");
        }
    }
}

/// Keep the reference scale equal to this window's scale, when `is_reference`,
/// end drags, and give the focus back when Quill's last window closes.
pub fn install_hooks(window: &Window, is_reference: bool) {
    window.on_winit_window_event(move |window, event| {
        match event {
            WindowEvent::ScaleFactorChanged { scale_factor, .. } if is_reference => {
                screens::set_reference_scale(*scale_factor as f32);
            }
            WindowEvent::MouseInput { .. } => DRAGGED.set(false),
            WindowEvent::CursorMoved { .. } => finish_drag(window),
            // Later, because another Quill window may be about to open.
            WindowEvent::Focused(false) => {
                slint::Timer::single_shot(Duration::ZERO, return_focus_if_no_window);
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

/// macOS keeps an app active after its last window closed, so typing would go
/// nowhere. Hiding the app reactivates the one used before.
fn return_focus_if_no_window() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let in_use = app
        .windows()
        .iter()
        .any(|w| w.isMiniaturized() || (w.isVisible() && w.canBecomeKeyWindow()));
    if app.isActive() && !in_use {
        app.hide(None);
    }
}
