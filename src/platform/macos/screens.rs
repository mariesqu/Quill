//! Displays, the pointer and the reference scale (see `geometry`).

use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect};
use objc2_core_graphics::{
    kCGNullWindowID, kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID, CGEvent,
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
};
use objc2_foundation::NSRect;

use super::geometry::{display_for, Display, PointRect};
use super::{apps, main_thread};
use crate::platform::traits::ScreenRect;

/// `f32` bits. 1.0 until the overlay window reports its scale.
static REFERENCE_SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

pub fn set_reference_scale(scale: f32) {
    if scale.is_finite() && scale > 0.0 {
        REFERENCE_SCALE.store(scale.to_bits(), Ordering::Release);
    }
}

pub fn reference_scale() -> f32 {
    f32::from_bits(REFERENCE_SCALE.load(Ordering::Acquire))
}

pub fn to_screen(rect: PointRect) -> ScreenRect {
    rect.to_screen(f64::from(reference_scale()))
}

fn displays(mtm: MainThreadMarker) -> Vec<Display> {
    let screens = NSScreen::screens(mtm);
    // The first screen is the primary display: AppKit's origin.
    let Some(primary_height) = screens.iter().next().map(|s| s.frame().size.height) else {
        return Vec::new();
    };
    let convert = |r: NSRect| {
        PointRect::from_appkit(
            r.origin.x,
            r.origin.y,
            r.size.width,
            r.size.height,
            primary_height,
        )
    };
    screens
        .iter()
        .map(|screen| Display {
            frame: convert(screen.frame()),
            work_area: convert(screen.visibleFrame()),
        })
        .collect()
}

fn work_area_near(rect: Option<PointRect>) -> Result<Option<ScreenRect>> {
    main_thread::run(move |mtm| {
        let displays = displays(mtm);
        let display = match rect {
            Some(rect) => display_for(&displays, rect),
            None => displays.first(),
        };
        display.map(|d| to_screen(d.work_area))
    })
}

fn log_unavailable(result: Result<Option<ScreenRect>>) -> Option<ScreenRect> {
    result.unwrap_or_else(|e| {
        tracing::debug!("work area unavailable: {e:#}");
        None
    })
}

pub fn work_area_for_rect(rect: ScreenRect) -> Option<ScreenRect> {
    let rect = PointRect::from_screen(rect, f64::from(reference_scale()));
    log_unavailable(work_area_near(Some(rect)))
}

pub fn work_area_for_foreground() -> Option<ScreenRect> {
    let front = apps::frontmost_pid().unwrap_or_else(|e| {
        tracing::debug!("frontmost app unavailable: {e:#}");
        None
    });
    let window = front.and_then(front_window);
    log_unavailable(work_area_near(window))
}

pub fn cursor_position() -> Option<(i32, i32)> {
    let point = CGEvent::location(Some(&*CGEvent::new(None)?));
    let scale = f64::from(reference_scale());
    Some((
        (point.x * scale).round() as i32,
        (point.y * scale).round() as i32,
    ))
}

/// Frame of the app's frontmost normal window. The window server answers this
/// without a permission and without waiting for the app.
fn front_window(pid: apps::Pid) -> Option<PointRect> {
    let windows = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        kCGNullWindowID,
    )?;
    // SAFETY: CGWindowListCopyWindowInfo returns an array of dictionaries
    // with string keys and property-list values.
    let windows = unsafe { windows.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    windows.iter().find_map(|window| {
        // SAFETY: these are constant strings exported by Core Graphics.
        let (owner, layer, bounds) =
            unsafe { (kCGWindowOwnerPID, kCGWindowLayer, kCGWindowBounds) };
        let number = |key: &CFString| -> Option<i32> {
            let value: CFRetained<CFType> = window.get(key)?;
            value.downcast_ref::<CFNumber>()?.as_i32()
        };
        if number(owner)? != pid || number(layer)? != 0 {
            return None;
        }
        let value = window.get(bounds)?;
        let mut rect = CGRect::default();
        // SAFETY: `value` was checked to be a dictionary, and `rect` is a
        // valid destination for the duration of the call.
        let ok = unsafe {
            CGRectMakeWithDictionaryRepresentation(
                Some(value.downcast_ref::<CFDictionary>()?),
                &mut rect,
            )
        };
        ok.then(|| {
            PointRect::new(
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height,
            )
        })
    })
}
