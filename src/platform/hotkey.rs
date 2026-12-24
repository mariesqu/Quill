//! The global shortcut, through the `global-hotkey` crate, or on Linux through
//! `platform::linux::shortcut`.
//!
//! Create the [`HotkeyService`] on the thread that runs the event loop: Windows
//! and macOS deliver the presses there. They go to the handler given to
//! [`on_press`].

#[cfg(not(target_os = "linux"))]
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
#[cfg(not(target_os = "linux"))]
use global_hotkey::GlobalHotKeyManager;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};

/// Call `handler` for every press of a registered shortcut. It is called from a
/// native callback or another thread, and nothing polls while Quill is idle.
/// Call this once, before the first shortcut is registered.
pub fn on_press(handler: impl Fn() + Send + Sync + 'static) {
    #[cfg(target_os = "linux")]
    super::linux::shortcut::on_press(handler);
    #[cfg(not(target_os = "linux"))]
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let pressed = is_pressed(&event);
        tracing::debug!(?event, pressed, "hotkey event received");
        if pressed {
            handler();
        }
    }));
}

/// Call `handler` with a message for the user when the shortcut has stopped to
/// work, as after a keyboard change on Linux. The other systems do not tell.
pub fn on_lost(_handler: impl Fn(String) + Send + Sync + 'static) {
    #[cfg(target_os = "linux")]
    super::linux::shortcut::on_lost(_handler);
}

/// A new manager per service, as each owns its hidden message window.
#[cfg(windows)]
fn manager() -> global_hotkey::Result<Arc<GlobalHotKeyManager>> {
    GlobalHotKeyManager::new().map(Arc::new)
}

/// One manager for all services: macOS refuses to install the same event
/// handler twice, so creating a second manager fails.
#[cfg(target_os = "macos")]
fn manager() -> global_hotkey::Result<Arc<GlobalHotKeyManager>> {
    use std::sync::{Mutex, Weak};

    static SHARED: Mutex<Weak<GlobalHotKeyManager>> = Mutex::new(Weak::new());
    let mut shared = SHARED.lock().unwrap();
    if let Some(manager) = shared.upgrade() {
        return Ok(manager);
    }
    let manager = Arc::new(GlobalHotKeyManager::new()?);
    *shared = Arc::downgrade(&manager);
    Ok(manager)
}

/// Takes key combinations from the system.
pub trait Registrar {
    fn register(&self, hotkey: HotKey) -> global_hotkey::Result<()>;
    fn unregister(&self, hotkey: HotKey) -> global_hotkey::Result<()>;
}

#[cfg(not(target_os = "linux"))]
impl Registrar for Arc<GlobalHotKeyManager> {
    fn register(&self, hotkey: HotKey) -> global_hotkey::Result<()> {
        GlobalHotKeyManager::register(self, hotkey)
    }
    fn unregister(&self, hotkey: HotKey) -> global_hotkey::Result<()> {
        GlobalHotKeyManager::unregister(self, hotkey)
    }
}

/// How to write a shortcut, for the user.
pub const FORMAT: &str = "Write it like Ctrl+Shift+Space.";

/// The one shortcut of Quill. A new one is taken before the old one is given
/// back, so that Quill never ends up without any.
pub struct HotkeyService {
    registrar: Box<dyn Registrar>,
    /// With its text, as the user wrote it.
    current: Option<(HotKey, String)>,
    /// Works already, but is not confirmed.
    next: Option<(HotKey, String)>,
}

impl HotkeyService {
    pub fn new() -> Result<Self> {
        #[cfg(target_os = "linux")]
        let registrar = super::linux::shortcut::registrar().context("watch for the shortcut")?;
        #[cfg(not(target_os = "linux"))]
        let registrar = Box::new(manager().context("create GlobalHotKeyManager")?);
        Ok(Self::with(registrar))
    }

    pub(crate) fn with(registrar: Box<dyn Registrar>) -> Self {
        Self {
            registrar,
            current: None,
            next: None,
        }
    }

    /// Take the shortcut `spec` next to the current one, until `finish`. An
    /// error is for the user, and changes nothing.
    pub fn prepare(&mut self, spec: &str) -> Result<(), String> {
        self.finish(false);
        let hotkey = parse_hotkey_spec(spec).map_err(|_| FORMAT.to_string())?;
        if self.current.as_ref().is_some_and(|(old, _)| *old == hotkey) {
            return Ok(());
        }
        self.registrar.register(hotkey).map_err(|e| {
            tracing::warn!("register `{spec}`: {e}");
            refusal(&e)
        })?;
        self.next = Some((hotkey, spec.trim().to_owned()));
        Ok(())
    }

    /// Change to the shortcut that was prepared, or forget it.
    pub fn finish(&mut self, keep: bool) {
        let Some(next) = self.next.take() else {
            return;
        };
        let unused = if keep {
            self.current.replace(next)
        } else {
            Some(next)
        };
        self.release(unused);
    }

    /// Change to the shortcut `spec`. If that fails, the old one stays.
    pub fn register(&mut self, spec: &str) -> Result<(), String> {
        self.prepare(spec)?;
        self.finish(true);
        Ok(())
    }

    /// Give every shortcut back.
    pub fn unregister(&mut self) {
        self.finish(false);
        let current = self.current.take();
        self.release(current);
    }

    fn release(&self, hotkey: Option<(HotKey, String)>) {
        if let Some((hotkey, spec)) = hotkey {
            if let Err(e) = self.registrar.unregister(hotkey) {
                tracing::warn!("release `{spec}`: {e}");
            }
        }
    }

    /// The shortcut that works, if any.
    pub fn current(&self) -> Option<&str> {
        self.current.as_ref().map(|(_, spec)| spec.as_str())
    }
}

/// Why the system did not accept a shortcut, for the user. Windows and X11 say
/// when somebody has it. macOS gives no reason, and mostly not even an error.
pub(super) fn refusal(error: &global_hotkey::Error) -> String {
    let why = match error {
        global_hotkey::Error::AlreadyRegistered(_) => "Another app uses it.",
        // Comes from `linux::shortcut`, with what to do.
        global_hotkey::Error::FailedToRegister(why) if cfg!(target_os = "linux") => {
            return why.clone();
        }
        _ if cfg!(target_os = "macos") => {
            "macOS does not accept it, maybe because another app uses it."
        }
        _ => "This system does not accept it.",
    };
    format!("{why} Choose another one.")
}

/// The shared manager may outlive this service, so it can't be left to
/// release the hotkey.
#[cfg(target_os = "macos")]
impl Drop for HotkeyService {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// A keyboard for tests, on which other apps can have shortcuts.
#[cfg(test)]
pub(crate) mod testing {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[derive(Clone, Default)]
    pub(crate) struct Keyboard {
        taken: Rc<RefCell<Vec<HotKey>>>,
        ours: Rc<RefCell<Vec<HotKey>>>,
    }

    impl Keyboard {
        /// Another app has this shortcut.
        pub(crate) fn take(&self, spec: &str) {
            let hotkey = parse_hotkey_spec(spec).unwrap();
            self.taken.borrow_mut().push(hotkey);
        }

        /// Whether exactly these open Quill.
        pub(crate) fn has(&self, specs: &[&str]) -> bool {
            let specs = specs.iter().map(|spec| parse_hotkey_spec(spec).unwrap());
            *self.ours.borrow() == specs.collect::<Vec<_>>()
        }
    }

    impl Registrar for Keyboard {
        fn register(&self, hotkey: HotKey) -> global_hotkey::Result<()> {
            if self.taken.borrow().contains(&hotkey) || self.ours.borrow().contains(&hotkey) {
                return Err(global_hotkey::Error::AlreadyRegistered(hotkey));
            }
            self.ours.borrow_mut().push(hotkey);
            Ok(())
        }
        fn unregister(&self, hotkey: HotKey) -> global_hotkey::Result<()> {
            self.ours.borrow_mut().retain(|ours| *ours != hotkey);
            Ok(())
        }
    }
}

/// Parse a spec like `"Ctrl+Shift+Space"` into a `HotKey`.
///
/// Accepted modifier tokens (case-insensitive): `ctrl`, `control`, `shift`,
/// `alt`, `option`, `opt`, `meta`, `super`, `win`, `windows`, `cmd`, `command`.
/// On macOS `ctrl` is the Control key, never Command.
/// Accepted key tokens: `Space`, `Enter/Return`, `Tab`, `Esc/Escape`,
/// `Backspace`, `Delete/Del`, `Home`, `End`, `PageUp/PageDown`,
/// arrow keys, function keys `F1..F12`, letters `A..Z`, digits `0..9`.
pub fn parse_hotkey_spec(spec: &str) -> Result<HotKey> {
    let mut modifiers = Modifiers::empty();
    let mut key: Option<Code> = None;

    for token in spec.split(['+', '-']).map(str::trim) {
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers.insert(Modifiers::CONTROL),
            "shift" => modifiers.insert(Modifiers::SHIFT),
            "alt" | "option" | "opt" => modifiers.insert(Modifiers::ALT),
            "meta" | "super" | "win" | "windows" | "cmd" | "command" => {
                modifiers.insert(Modifiers::META)
            }
            other => {
                key =
                    Some(parse_key_token(other).ok_or_else(|| {
                        anyhow!("unknown key token `{token}` in hotkey `{spec}`")
                    })?);
            }
        }
    }

    let key = key.ok_or_else(|| anyhow!("hotkey `{spec}` has no key — only modifiers"))?;
    Ok(HotKey::new(Some(modifiers), key))
}

fn parse_key_token(token: &str) -> Option<Code> {
    let upper = token.to_ascii_uppercase();
    match upper.as_str() {
        "SPACE" => Some(Code::Space),
        "ENTER" | "RETURN" => Some(Code::Enter),
        "TAB" => Some(Code::Tab),
        "ESC" | "ESCAPE" => Some(Code::Escape),
        "BACKSPACE" => Some(Code::Backspace),
        "DELETE" | "DEL" => Some(Code::Delete),
        "HOME" => Some(Code::Home),
        "END" => Some(Code::End),
        "PAGEUP" => Some(Code::PageUp),
        "PAGEDOWN" => Some(Code::PageDown),
        "UP" => Some(Code::ArrowUp),
        "DOWN" => Some(Code::ArrowDown),
        "LEFT" => Some(Code::ArrowLeft),
        "RIGHT" => Some(Code::ArrowRight),
        s if s.len() == 1 && s.chars().next().unwrap().is_ascii_alphabetic() => {
            match s.chars().next().unwrap() {
                'A' => Some(Code::KeyA),
                'B' => Some(Code::KeyB),
                'C' => Some(Code::KeyC),
                'D' => Some(Code::KeyD),
                'E' => Some(Code::KeyE),
                'F' => Some(Code::KeyF),
                'G' => Some(Code::KeyG),
                'H' => Some(Code::KeyH),
                'I' => Some(Code::KeyI),
                'J' => Some(Code::KeyJ),
                'K' => Some(Code::KeyK),
                'L' => Some(Code::KeyL),
                'M' => Some(Code::KeyM),
                'N' => Some(Code::KeyN),
                'O' => Some(Code::KeyO),
                'P' => Some(Code::KeyP),
                'Q' => Some(Code::KeyQ),
                'R' => Some(Code::KeyR),
                'S' => Some(Code::KeyS),
                'T' => Some(Code::KeyT),
                'U' => Some(Code::KeyU),
                'V' => Some(Code::KeyV),
                'W' => Some(Code::KeyW),
                'X' => Some(Code::KeyX),
                'Y' => Some(Code::KeyY),
                'Z' => Some(Code::KeyZ),
                _ => None,
            }
        }
        s if s.len() == 1 && s.chars().next().unwrap().is_ascii_digit() => {
            match s.chars().next().unwrap() {
                '0' => Some(Code::Digit0),
                '1' => Some(Code::Digit1),
                '2' => Some(Code::Digit2),
                '3' => Some(Code::Digit3),
                '4' => Some(Code::Digit4),
                '5' => Some(Code::Digit5),
                '6' => Some(Code::Digit6),
                '7' => Some(Code::Digit7),
                '8' => Some(Code::Digit8),
                '9' => Some(Code::Digit9),
                _ => None,
            }
        }
        s if s.starts_with('F') && s.len() >= 2 => {
            let n: u8 = s[1..].parse().ok()?;
            match n {
                1 => Some(Code::F1),
                2 => Some(Code::F2),
                3 => Some(Code::F3),
                4 => Some(Code::F4),
                5 => Some(Code::F5),
                6 => Some(Code::F6),
                7 => Some(Code::F7),
                8 => Some(Code::F8),
                9 => Some(Code::F9),
                10 => Some(Code::F10),
                11 => Some(Code::F11),
                12 => Some(Code::F12),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Convenience: returns true if the event is a real press (not a key-up).
#[allow(dead_code)] // Linux has no such events
pub fn is_pressed(event: &GlobalHotKeyEvent) -> bool {
    matches!(event.state, HotKeyState::Pressed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_shortcut_is_taken_before_the_old_one_is_given_back() {
        let keyboard = testing::Keyboard::default();
        let mut service = HotkeyService::with(Box::new(keyboard.clone()));
        service.register("Ctrl+Shift+Space").unwrap();
        keyboard.take("Alt+Q");
        let error = service.register("Alt+Q").unwrap_err();
        assert_eq!(error, "Another app uses it. Choose another one.");
        assert_eq!(service.register("Alt+").unwrap_err(), FORMAT);
        assert!(keyboard.has(&["Ctrl+Shift+Space"]));
        assert_eq!(service.current(), Some("Ctrl+Shift+Space"));

        for (keep, left) in [(false, "Ctrl+Shift+Space"), (true, "Alt+W")] {
            service.prepare("Alt+W").unwrap();
            assert!(keyboard.has(&["Ctrl+Shift+Space", "Alt+W"]));
            service.finish(keep);
            assert!(keyboard.has(&[left]));
            assert_eq!(service.current(), Some(left));
        }
        service.register("alt+w").expect("it has that one already");
        service.unregister();
        assert!(keyboard.has(&[]));
        assert_eq!(service.current(), None);
    }

    #[test]
    fn parses_ctrl_shift_space() {
        let h = parse_hotkey_spec("Ctrl+Shift+Space").unwrap();
        assert!(h.matches(Modifiers::CONTROL | Modifiers::SHIFT, Code::Space));
    }

    #[test]
    fn parses_lowercase_alt_f12() {
        let h = parse_hotkey_spec("alt+f12").unwrap();
        assert!(h.matches(Modifiers::ALT, Code::F12));
    }

    #[test]
    fn parses_mac_modifier_names() {
        for spec in ["cmd+shift+space", "Command+Shift+Space"] {
            let h = parse_hotkey_spec(spec).unwrap();
            // `HotKey` stores META as SUPER.
            assert!(h.matches(Modifiers::SUPER | Modifiers::SHIFT, Code::Space));
        }
        for spec in ["option+f12", "Opt+F12"] {
            let h = parse_hotkey_spec(spec).unwrap();
            assert!(h.matches(Modifiers::ALT, Code::F12));
        }
    }

    #[test]
    fn rejects_spec_with_no_key() {
        assert!(parse_hotkey_spec("Ctrl+Shift").is_err());
    }

    #[test]
    fn rejects_unknown_token() {
        assert!(parse_hotkey_spec("Ctrl+Banana").is_err());
    }
}
