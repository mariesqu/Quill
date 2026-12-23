//! Accessibility (AXUIElement) queries about the frontmost app.
//!
//! No crate in the lock file binds these functions, so the few that are
//! needed are declared here from `HIServices/AXUIElement.h`, `AXValue.h`.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFRange, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize, Type,
};

use super::apps::Pid;
use super::geometry::PointRect;

/// How long one query may wait for the other app. The system default is 6 s.
const MESSAGING_TIMEOUT_SECONDS: f32 = 0.25;

type AXError = i32;
const AX_SUCCESS: AXError = 0;

/// Values of `AXValueType`.
const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;
const AX_VALUE_CGRECT: u32 = 3;
const AX_VALUE_CFRANGE: u32 = 4;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: &'static CFString;

    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: Option<&CFDictionary>) -> u8;
    fn AXUIElementCreateApplication(pid: Pid) -> Option<NonNull<CFType>>;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: &CFType, seconds: f32) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: &CFType,
        attribute: &CFString,
        value: *mut *const CFType,
    ) -> AXError;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: &CFType,
        attribute: &CFString,
        parameter: &CFType,
        value: *mut *const CFType,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: &CFType,
        attribute: &CFString,
        value: &CFType,
    ) -> AXError;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: &CFType, value_type: u32, out: *mut c_void) -> u8;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFGetTypeID(value: &CFType) -> usize;
}

/// The answer of this moment: nothing here keeps it, so a permission that was
/// given a second ago counts for the next shortcut.
pub fn is_trusted() -> bool {
    // SAFETY: takes no arguments and may be called from any thread.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Show the system's question for the permission, which also puts Quill into
/// the list of its page. Does nothing after the first call of the process.
/// Returns whether the user is being asked now.
pub fn ask_once() -> bool {
    static ASKED: AtomicBool = AtomicBool::new(false);
    if ASKED.swap(true, Ordering::AcqRel) {
        return false;
    }
    // SAFETY: a constant string exported by the framework.
    let key = unsafe { kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[CFBoolean::new(true)]);
    // SAFETY: the options dictionary has the documented key and value types.
    unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) == 0 }
}

/// An `AXUIElementRef`.
struct Element(CFRetained<CFType>);

impl Element {
    /// Callers never pass Quill's own pid: queries about the calling process
    /// run its AppKit code on the calling thread.
    fn application(pid: Pid) -> Option<Self> {
        // SAFETY: any pid is accepted; the result follows the create rule.
        let element = unsafe { CFRetained::from_raw(AXUIElementCreateApplication(pid)?) };
        let element = Self(element);
        element.limit_wait();
        Some(element)
    }

    /// The timeout belongs to one element, so every element needs its own.
    fn limit_wait(&self) {
        // SAFETY: `self.0` is an AXUIElement.
        unsafe { AXUIElementSetMessagingTimeout(&self.0, MESSAGING_TIMEOUT_SECONDS) };
    }

    fn attribute(&self, name: &str) -> Option<CFRetained<CFType>> {
        let mut value = ptr::null();
        // SAFETY: `self.0` is an AXUIElement and `value` is a valid out pointer.
        let error = unsafe {
            AXUIElementCopyAttributeValue(&self.0, &CFString::from_str(name), &mut value)
        };
        // SAFETY: `value` was filled in by the call above.
        unsafe { copied(error, value) }
    }

    fn attribute_for(&self, name: &str, parameter: &CFType) -> Option<CFRetained<CFType>> {
        let mut value = ptr::null();
        // SAFETY: as in `attribute`; `parameter` is a valid CF object.
        let error = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                &self.0,
                &CFString::from_str(name),
                parameter,
                &mut value,
            )
        };
        // SAFETY: `value` was filled in by the call above.
        unsafe { copied(error, value) }
    }

    fn focused(&self) -> Option<Element> {
        let value = self.attribute("AXFocusedUIElement")?;
        // SAFETY: both calls only read type information.
        let is_element = unsafe { CFGetTypeID(&value) == AXUIElementGetTypeID() };
        is_element.then(|| {
            let element = Element(value);
            element.limit_wait();
            element
        })
    }

    fn selected_text(&self) -> Option<String> {
        selection_in(&*self.attribute("AXSelectedText")?)
    }

    fn selection_bounds(&self) -> Option<PointRect> {
        let range = self.attribute("AXSelectedTextRange")?;
        let length = unpack(
            &range,
            AX_VALUE_CFRANGE,
            CFRange {
                location: 0,
                length: 0,
            },
        )?
        .length;
        if length <= 0 {
            return None;
        }
        let bounds = self.attribute_for("AXBoundsForRange", &range)?;
        usable(unpack(&bounds, AX_VALUE_CGRECT, CGRect::default())?)
    }

    fn bounds(&self) -> Option<PointRect> {
        let origin = self.attribute("AXPosition")?;
        let size = self.attribute("AXSize")?;
        usable(CGRect::new(
            unpack(&origin, AX_VALUE_CGPOINT, CGPoint::default())?,
            unpack(&size, AX_VALUE_CGSIZE, CGSize::default())?,
        ))
    }
}

/// The text with its outer whitespace. Only whitespace counts as nothing.
fn selection_in(value: &CFType) -> Option<String> {
    let text = value.downcast_ref::<CFString>()?.to_string();
    (!text.trim().is_empty()).then_some(text)
}

/// Take ownership of the result of a "copy" function.
///
/// # Safety
///
/// `value` must be null or a CF object the caller owns.
unsafe fn copied(error: AXError, value: *const CFType) -> Option<CFRetained<CFType>> {
    let value = NonNull::new(value.cast_mut())?;
    // SAFETY: guaranteed by the caller. Wrapped before the error check so
    // that the object is released either way.
    let value = unsafe { CFRetained::from_raw(value) };
    (error == AX_SUCCESS).then_some(value)
}

/// Read the struct inside an `AXValue`. `T` must be the type `kind` names.
fn unpack<T: Copy>(value: &CFType, kind: u32, mut out: T) -> Option<T> {
    // SAFETY: the type check makes `value` an AXValue; AXValueGetValue writes
    // only when the value holds `kind`, whose layout is `T`.
    let ok = unsafe {
        CFGetTypeID(value) == AXValueGetTypeID()
            && AXValueGetValue(value, kind, ptr::from_mut(&mut out).cast()) != 0
    };
    ok.then_some(out)
}

/// Some apps answer an empty rect when they don't know the position.
fn usable(rect: CGRect) -> Option<PointRect> {
    (rect.size.height > 0.0 && rect.size.width >= 0.0).then(|| {
        PointRect::new(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        )
    })
}

/// Selected text of the app's focused element, and where it is on screen.
pub fn selected_text_and_bounds(pid: Pid) -> (Option<String>, Option<PointRect>) {
    let Some(focused) = Element::application(pid).and_then(|app| app.focused()) else {
        return (None, None);
    };
    match focused.selected_text() {
        Some(text) => (Some(text), focused.selection_bounds()),
        None => (None, None),
    }
}

pub fn focused_element_bounds(pid: Pid) -> Option<PointRect> {
    Element::application(pid)?.focused()?.bounds()
}

/// Ask the app itself to come to the front.
pub fn raise_app(pid: Pid) {
    if !is_trusted() {
        return;
    }
    if let Some(app) = Element::application(pid) {
        // SAFETY: `app.0` is an AXUIElement; AXFrontmost takes a boolean.
        unsafe {
            AXUIElementSetAttributeValue(
                &app.0,
                &CFString::from_str("AXFrontmost"),
                CFBoolean::new(true).as_ref(),
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" {
        fn AXValueCreate(kind: u32, value: *const c_void) -> Option<NonNull<CFType>>;
    }

    fn pack<T>(kind: u32, value: &T) -> CFRetained<CFType> {
        // SAFETY: callers pass the struct `kind` names; create rule.
        unsafe {
            CFRetained::from_raw(AXValueCreate(kind, ptr::from_ref(value).cast()).expect("value"))
        }
    }

    #[test]
    fn accessibility_values_unpack_only_as_their_own_type() {
        let rect = CGRect::new(CGPoint::new(-10.0, 20.0), CGSize::new(30.0, 40.0));
        let packed = pack(AX_VALUE_CGRECT, &rect);
        assert_eq!(
            unpack(&packed, AX_VALUE_CGRECT, CGRect::default()),
            Some(rect)
        );
        assert_eq!(unpack(&packed, AX_VALUE_CGPOINT, CGPoint::default()), None);

        let empty = CFRange {
            location: 0,
            length: 0,
        };
        let selection = CFRange {
            location: 5,
            length: 7,
        };
        let packed = pack(AX_VALUE_CFRANGE, &selection);
        assert_eq!(unpack(&packed, AX_VALUE_CFRANGE, empty), Some(selection));

        let text = CFString::from_str("not a value");
        assert_eq!(unpack(&text, AX_VALUE_CFRANGE, empty), None);
    }

    #[test]
    fn a_selection_keeps_its_outer_whitespace() {
        let read = |text: &str| selection_in(CFString::from_str(text).as_ref());
        for text in ["word ", "\tline\r\n", "\u{a0}a\n\n"] {
            assert_eq!(read(text).as_deref(), Some(text));
        }
        assert_eq!(read(" \r\n\t"), None);
        assert_eq!(selection_in(CFBoolean::new(true).as_ref()), None);
    }

    #[test]
    fn empty_rects_are_not_a_position() {
        let at = |w, h| usable(CGRect::new(CGPoint::new(0.0, 900.0), CGSize::new(w, h)));
        assert_eq!(at(0.0, 0.0), None);
        assert!(at(0.0, 16.0).is_some(), "a caret has no width");
    }

    /// launchd has no user interface, with or without the permission.
    #[test]
    fn an_app_that_answers_nothing_has_no_selection() {
        assert_eq!(selected_text_and_bounds(1), (None, None));
        assert_eq!(focused_element_bounds(1), None);
    }
}
