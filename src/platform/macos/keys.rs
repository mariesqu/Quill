//! Cmd+C and Cmd+V as Core Graphics events.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use objc2::MainThreadMarker;
use objc2_core_foundation::{CFData, CFRetained, CFString, CFType};
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
};

use super::{apps, main_thread};

/// Same bounds as the Windows backend: a tap is released in 40–100 ms.
const MODIFIER_WAIT_TIMEOUT: Duration = Duration::from_millis(300);
const MODIFIER_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Copy,
    Paste,
}

impl Shortcut {
    /// The letter, and its key on an ANSI (US QWERTY) keyboard.
    fn key(self) -> (char, u16) {
        match self {
            Shortcut::Copy => ('c', 8),
            Shortcut::Paste => ('v', 9),
        }
    }
}

/// Key that types `letter`. `typed_by` gives the character of a key on the
/// current layout. Layouts without the letter keep the ANSI position.
fn resolve_keycode(letter: char, ansi: u16, typed_by: impl Fn(u16) -> Option<char>) -> u16 {
    let types_letter = |key: &u16| typed_by(*key).is_some_and(|c| c.eq_ignore_ascii_case(&letter));
    if types_letter(&ansi) {
        return ansi;
    }
    (0..128).find(types_letter).unwrap_or(ansi)
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    // Declared here because the binding needs another crate feature.
    fn CGEventPostToPid(pid: apps::Pid, event: Option<&CGEvent>);
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: &'static CFString;

    fn TISCopyCurrentKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
    fn TISGetInputSourceProperty(source: &CFType, key: &CFString) -> *const CFData;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        key: u16,
        action: u16,
        modifiers: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        capacity: usize,
        length: *mut usize,
        output: *mut u16,
    ) -> i32;
}

/// `kUCKeyActionDown`.
const KEY_ACTION_DOWN: u16 = 0;
/// `kUCKeyTranslateNoDeadKeysMask`.
const NO_DEAD_KEYS: u32 = 1;
/// `cmdKey >> 8`: some layouts switch to QWERTY while Command is held.
const COMMAND_HELD: u32 = 1;

/// The key for `letter` on the current layout. Text Input Source functions
/// abort the process off the main thread, hence the marker.
fn current_keycode(_mtm: MainThreadMarker, letter: char, ansi: u16) -> u16 {
    // SAFETY: called on the main thread; the result follows the create rule.
    let source =
        unsafe { TISCopyCurrentKeyboardLayoutInputSource().map(|s| CFRetained::from_raw(s)) };
    let Some(source) = source else {
        return ansi;
    };
    // SAFETY: `source` is an input source and stays alive below, and with it
    // the data it owns; a layout without Unicode data answers null.
    let layout =
        unsafe { TISGetInputSourceProperty(&source, kTISPropertyUnicodeKeyLayoutData).as_ref() };
    let Some(layout) = layout else {
        return ansi;
    };
    // SAFETY: no arguments, called on the main thread.
    let keyboard_type = u32::from(unsafe { LMGetKbdType() });
    resolve_keycode(letter, ansi, |key| {
        let mut dead_keys = 0u32;
        let mut length = 0usize;
        let mut output = [0u16; 4];
        // SAFETY: `layout` holds a UCKeyboardLayout, `output` has the stated
        // capacity, and the other pointers are valid for the call.
        let status = unsafe {
            UCKeyTranslate(
                layout.byte_ptr().cast(),
                key,
                KEY_ACTION_DOWN,
                COMMAND_HELD,
                keyboard_type,
                NO_DEAD_KEYS,
                &mut dead_keys,
                output.len(),
                &mut length,
                output.as_mut_ptr(),
            )
        };
        match (status, length) {
            (0, 1) => char::from_u32(u32::from(output[0])),
            _ => None,
        }
    })
}

/// Notices when the user copies something, by keyboard or mouse. Reads the
/// hardware state, which Quill's own events are not part of.
pub struct CopyWatch {
    /// Keys that copy or cut together with Command.
    keys: [u16; 2],
    clicks: u32,
}

const HARDWARE: CGEventSourceStateID = CGEventSourceStateID::HIDSystemState;

impl CopyWatch {
    fn start(mtm: MainThreadMarker) -> Self {
        Self {
            keys: [current_keycode(mtm, 'c', 8), current_keycode(mtm, 'x', 7)],
            clicks: Self::clicks(),
        }
    }

    fn clicks() -> u32 {
        [CGEventType::LeftMouseDown, CGEventType::RightMouseDown]
            .into_iter()
            .map(|kind| CGEventSource::counter_for_event_type(HARDWARE, kind))
            .fold(0, u32::wrapping_add)
    }

    /// Whether the user is pressing Cmd+C or Cmd+X, or has clicked anywhere
    /// since the start: any click may be on a "Copy" button.
    pub fn user_copied(&mut self) -> bool {
        Self::clicks() != self.clicks
            || (CGEventSource::flags_state(HARDWARE).contains(CGEventFlags::MaskCommand)
                && self
                    .keys
                    .iter()
                    .any(|key| CGEventSource::key_state(HARDWARE, *key)))
    }
}

/// Send the shortcut to `target`, or fail if it is no longer in front.
pub fn post(shortcut: Shortcut, target: apps::Pid) -> Result<CopyWatch> {
    main_thread::run(move |mtm| {
        let (letter, ansi) = shortcut.key();
        let key = current_keycode(mtm, letter, ansi);
        // A private source and explicit flags: keys the user still holds
        // must not turn Cmd+C into Cmd+Shift+C.
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        let event = |down| {
            let event = CGEvent::new_keyboard_event(source.as_deref(), key, down)
                .ok_or_else(|| anyhow!("could not create a keyboard event"))?;
            CGEvent::set_flags(Some(&event), CGEventFlags::MaskCommand);
            Ok::<_, anyhow::Error>(event)
        };
        let (down, up) = (event(true)?, event(false)?);
        let watch = CopyWatch::start(mtm);
        apps::ensure_still_front(mtm, target)?;
        for event in [&down, &up] {
            // SAFETY: `event` is a valid event, and any pid is accepted.
            unsafe { CGEventPostToPid(target, Some(event)) };
        }
        Ok(watch)
    })?
}

/// Block until no modifier is physically held, or the timeout has passed.
pub fn wait_for_modifiers_released() {
    let modifiers = CGEventFlags::MaskCommand
        | CGEventFlags::MaskShift
        | CGEventFlags::MaskControl
        | CGEventFlags::MaskAlternate;
    let deadline = Instant::now() + MODIFIER_WAIT_TIMEOUT;
    while CGEventSource::flags_state(HARDWARE).intersects(modifiers) && Instant::now() < deadline {
        std::thread::sleep(MODIFIER_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_keycode;

    fn layout(keys: &'static [(u16, char)]) -> impl Fn(u16) -> Option<char> {
        move |key| keys.iter().find(|(k, _)| *k == key).map(|(_, c)| *c)
    }

    #[test]
    fn qwerty_keeps_the_ansi_position() {
        let qwerty = layout(&[(8, 'c'), (9, 'v')]);
        assert_eq!(resolve_keycode('c', 8, &qwerty), 8);
        assert_eq!(resolve_keycode('v', 9, &qwerty), 9);
    }

    #[test]
    fn dvorak_uses_the_key_that_types_the_letter() {
        // On Dvorak the ANSI C key types J and the ANSI V key types K.
        let dvorak = layout(&[(8, 'j'), (9, 'k'), (34, 'c'), (47, 'v')]);
        assert_eq!(resolve_keycode('c', 8, &dvorak), 34);
        assert_eq!(resolve_keycode('v', 9, &dvorak), 47);
    }

    #[test]
    fn layouts_without_the_letter_fall_back_to_the_ansi_position() {
        let cyrillic = layout(&[(8, 'с'), (9, 'м')]);
        assert_eq!(resolve_keycode('c', 8, &cyrillic), 8);
        assert_eq!(resolve_keycode('v', 9, |_| None), 9);
    }

    #[test]
    fn the_ansi_key_wins_over_a_duplicate_and_case_is_ignored() {
        let duplicate = layout(&[(3, 'c'), (8, 'C')]);
        assert_eq!(resolve_keycode('c', 8, &duplicate), 8);
    }
}
