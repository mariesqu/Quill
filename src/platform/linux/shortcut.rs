//! The global shortcut, as a passive grab of the X server.
//!
//! The `global-hotkey` crate only provides the types here. Its Linux part
//! crashes without an X server, looks for presses 20 times a second, and does
//! not notice that another app has the shortcut: the error arrives later, at
//! whoever handles the errors of Xlib.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::Error;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{
    ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, ModMask, Window,
    WindowClass,
};
use x11rb::protocol::{ErrorKind, Event};
use x11rb::rust_connection::RustConnection;

use super::keys::{read_keys, SHORTCUT_KEY};
use super::rules::{
    find_key_with, is_kept_by_the_server, shortcut_failed, shortcut_retry, Key, Session,
    KEPT_BY_THE_SERVER, NO_SHORTCUT,
};
use super::session;
use super::x11::x11;
use crate::platform::hotkey::{refusal, Registrar};

type Handler = Box<dyn Fn() + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Call `handler` for every press of a registered shortcut. Only the first
/// handler counts.
pub fn on_press(handler: impl Fn() + Send + Sync + 'static) {
    let _ = HANDLER.set(Box::new(handler));
}

static LOST: OnceLock<Box<dyn Fn(String) + Send + Sync>> = OnceLock::new();

/// Call `handler` with a message for the user when a keyboard change has taken
/// the shortcut away. Only the first handler counts.
pub fn on_lost(handler: impl Fn(String) + Send + Sync + 'static) {
    let _ = LOST.set(Box::new(handler));
}

/// Outside X11 every shortcut is refused, with the reason.
pub fn registrar() -> Result<Box<dyn Registrar>> {
    if session::current() != Session::X11 {
        return Ok(Box::new(Refuse));
    }
    Ok(Box::new(Grabs::new()?))
}

struct Refuse;

impl Registrar for Refuse {
    fn register(&self, _: HotKey) -> global_hotkey::Result<()> {
        Err(Error::FailedToRegister(NO_SHORTCUT.into()))
    }
    fn unregister(&self, _: HotKey) -> global_hotkey::Result<()> {
        Ok(())
    }
}

struct Grab {
    hotkey: HotKey,
    /// `None` while another app has it, after a keyboard change.
    keycode: Option<u8>,
    /// How often it could not be taken since then.
    failures: u32,
}

struct Shared {
    conn: RustConnection,
    root: Window,
    /// Only to tell the thread to end.
    window: Window,
    grabs: Mutex<Vec<Grab>>,
}

struct Grabs(Arc<Shared>);

impl Grabs {
    fn new() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("connect to the X server")?;
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id()?;
        let class = WindowClass::INPUT_ONLY;
        let values = CreateWindowAux::new();
        conn.create_window(0, window, root, 0, 0, 1, 1, 0, class, 0, &values)?
            .check()?;
        let shared = Arc::new(Shared {
            conn,
            root,
            window,
            grabs: Mutex::default(),
        });
        let for_thread = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name("quill-shortcut".into());
        thread.spawn(move || {
            if let Err(e) = for_thread.listen() {
                tracing::error!("the shortcut no longer works: {e:#}");
            }
        })?;
        Ok(Self(shared))
    }
}

impl Drop for Grabs {
    /// The connection closes with its last user, and with it every grab ends.
    fn drop(&mut self) {
        let Shared { conn, window, .. } = &*self.0;
        let stop = ClientMessageEvent::new(32, *window, x11rb::NONE, [0u32; 5]);
        let _ = conn.send_event(false, *window, EventMask::NO_EVENT, stop);
        let _ = conn.flush();
    }
}

impl Registrar for Grabs {
    fn register(&self, hotkey: HotKey) -> global_hotkey::Result<()> {
        let mut grabs = self.0.grabs.lock().unwrap();
        let keycode = keycode(hotkey)?;
        self.0.grab(hotkey, keycode)?;
        tracing::debug!(%hotkey, keycode, "shortcut reserved");
        grabs.push(Grab {
            hotkey,
            keycode: Some(keycode),
            failures: 0,
        });
        Ok(())
    }

    fn unregister(&self, hotkey: HotKey) -> global_hotkey::Result<()> {
        let mut grabs = self.0.grabs.lock().unwrap();
        if let Some(at) = grabs.iter().position(|grab| grab.hotkey == hotkey) {
            let grab = grabs.swap_remove(at);
            self.0
                .release(&grab)
                .map_err(|e| failed(&format!("{e:#}")))?;
        }
        Ok(())
    }
}

fn failed(why: &str) -> Error {
    tracing::warn!("shortcut: {why}");
    Error::FailedToRegister("The desktop did not accept it. Choose another one.".into())
}

fn keycode(hotkey: HotKey) -> global_hotkey::Result<u8> {
    let keys = x11().and_then(read_keys);
    let keys = keys.map_err(|e| failed(&format!("{e:#}")))?;
    let symbol = symbol(hotkey.key);
    let code = symbol.and_then(|symbol| find_key_with(&keys, symbol));
    let missing = "Your keyboard has no such key. Choose another one.";
    let code = code.ok_or_else(|| Error::FailedToRegister(missing.into()))?;
    let [control, alt, shift] =
        [Modifiers::CONTROL, Modifiers::ALT, Modifiers::SHIFT].map(|m| hotkey.mods.contains(m));
    let is_kept = |key: &Key| key.code == code && is_kept_by_the_server(key, control, alt, shift);
    if keys.iter().any(is_kept) {
        return Err(Error::FailedToRegister(KEPT_BY_THE_SERVER.into()));
    }
    Ok(code)
}

/// Caps Lock and Num Lock count as modifiers, and must not matter.
fn combinations(hotkey: HotKey) -> [ModMask; 4] {
    let wanted = modifiers(hotkey.mods);
    let caps = ModMask::LOCK;
    // On nearly every keyboard map.
    let num = ModMask::M2;
    [wanted, wanted | caps, wanted | num, wanted | caps | num]
}

impl Shared {
    fn grab(&self, hotkey: HotKey, keycode: u8) -> global_hotkey::Result<()> {
        for modifiers in combinations(hotkey) {
            let mode = GrabMode::ASYNC;
            let answer = self
                .conn
                .grab_key(false, self.root, modifiers, keycode, mode, mode)
                .map_err(ReplyError::from)
                .and_then(|request| request.check());
            let error = match answer {
                Ok(()) => continue,
                Err(ReplyError::X11Error(e)) if e.error_kind == ErrorKind::Access => {
                    Error::AlreadyRegistered(hotkey)
                }
                Err(e) => failed(&e.to_string()),
            };
            // Another app has it, at least with one of the locks.
            for modifiers in combinations(hotkey) {
                let _ = self.conn.ungrab_key(keycode, self.root, modifiers);
            }
            let _ = self.conn.flush();
            return Err(error);
        }
        Ok(())
    }

    fn release(&self, grab: &Grab) -> Result<()> {
        let Some(keycode) = grab.keycode else {
            return Ok(());
        };
        for modifiers in combinations(grab.hotkey) {
            let request = self.conn.ungrab_key(keycode, self.root, modifiers)?;
            request.check()?;
        }
        Ok(())
    }

    fn listen(&self) -> Result<()> {
        let mut released = None;
        loop {
            let Some(event) = self.next_event()? else {
                self.grab_again(false);
                continue;
            };
            match event {
                Event::KeyPress(e) => {
                    let held = only_modifiers(u16::from(e.state));
                    let is_ours = self.grabs.lock().unwrap().iter().any(|grab| {
                        grab.keycode == Some(e.detail) && combinations(grab.hotkey).contains(&held)
                    });
                    let is_repeat = is_repeat(released, (e.detail, e.time));
                    if !is_repeat {
                        tracing::debug!(keycode = e.detail, ?held, is_ours, "shortcut pressed");
                    }
                    if is_ours && !is_repeat {
                        SHORTCUT_KEY.store(e.detail, Ordering::Release);
                        if let Some(handler) = HANDLER.get() {
                            handler();
                        }
                    }
                }
                Event::KeyRelease(e) => released = Some((e.detail, e.time)),
                // Another keyboard or layout may have the key elsewhere.
                Event::MappingNotify(_) => self.grab_again(true),
                Event::ClientMessage(e) if e.window == self.window => return Ok(()),
                _ => {}
            }
        }
    }

    /// `None` when it is time to try again for a shortcut that was lost.
    fn next_event(&self) -> Result<Option<Event>> {
        let grabs = self.grabs.lock().unwrap();
        let lost = grabs.iter().filter(|grab| grab.keycode.is_none());
        let retry = lost.map(|grab| shortcut_retry(grab.failures)).min();
        drop(grabs);
        let Some(retry) = retry else {
            return Ok(Some(self.conn.wait_for_event()?));
        };
        let until = Instant::now() + retry;
        loop {
            if let Some(event) = self.conn.poll_for_event()? {
                return Ok(Some(event));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.conn.flush()?;
            let left = Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            };
            let mut source = [PollFd::new(self.conn.stream(), PollFlags::IN)];
            match poll(&mut source, Some(&left)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn grab_again(&self, keyboard_has_changed: bool) {
        let mut messages = Vec::new();
        for grab in self.grabs.lock().unwrap().iter_mut() {
            let found = keycode(grab.hotkey);
            if grab.keycode.is_some() && found.as_ref().ok() == grab.keycode.as_ref() {
                continue;
            }
            // The old key types something else now.
            let _ = self.release(grab);
            grab.keycode = None;
            let taken = found.and_then(|code| self.grab(grab.hotkey, code).map(|()| code));
            match taken {
                Ok(code) => {
                    tracing::info!(code, "the shortcut has moved with the keyboard");
                    grab.keycode = Some(code);
                    grab.failures = 0;
                }
                Err(e) => {
                    let (failures, tells) = shortcut_failed(grab.failures, keyboard_has_changed);
                    grab.failures = failures;
                    if tells {
                        messages.push(refusal(&e));
                    }
                }
            }
        }
        for why in messages {
            tracing::warn!("the shortcut is lost: {why}");
            if let Some(handler) = LOST.get() {
                handler(format!(
                    "The shortcut does not work on this keyboard. {why}"
                ));
            }
        }
    }
}

/// A held key repeats: it is released and pressed again at the same moment,
/// which no finger can do. Both are a key and the time in milliseconds.
fn is_repeat(released: Option<(u8, u32)>, pressed: (u8, u32)) -> bool {
    released.is_some_and(|(key, at)| key == pressed.0 && pressed.1.wrapping_sub(at) < 2)
}

/// Without the mouse buttons and the layout, which an event also has.
fn only_modifiers(state: u16) -> ModMask {
    ModMask::from(state & 0xff)
}

fn modifiers(modifiers: Modifiers) -> ModMask {
    let mut mask = ModMask::from(0u16);
    for (wanted, bit) in [
        (Modifiers::SHIFT, ModMask::SHIFT),
        (Modifiers::CONTROL, ModMask::CONTROL),
        (Modifiers::ALT, ModMask::M1),
        (Modifiers::SUPER | Modifiers::META, ModMask::M4),
    ] {
        if modifiers.intersects(wanted) {
            mask |= bit;
        }
    }
    mask
}

/// The X11 symbol of each key that `parse_hotkey_spec` knows.
fn symbol(key: Code) -> Option<u32> {
    let name = key.to_string();
    if let Some(letter) = name.strip_prefix("Key") {
        return letter.chars().next().map(|c| c.to_ascii_lowercase().into());
    }
    if let Some(digit) = name.strip_prefix("Digit") {
        return digit.chars().next().map(u32::from);
    }
    if let Some(number) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return Some(0xffbd + number);
    }
    Some(match key {
        Code::Space => 0x20,
        Code::Enter => 0xff0d,
        Code::Tab => 0xff09,
        Code::Escape => 0xff1b,
        Code::Backspace => 0xff08,
        Code::Delete => 0xffff,
        Code::Home => 0xff50,
        Code::End => 0xff57,
        Code::PageUp => 0xff55,
        Code::PageDown => 0xff56,
        Code::ArrowLeft => 0xff51,
        Code::ArrowUp => 0xff52,
        Code::ArrowRight => 0xff53,
        Code::ArrowDown => 0xff54,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::hotkey::parse_hotkey_spec;

    #[test]
    fn every_key_of_a_shortcut_has_a_symbol() {
        for (spec, expected) in [
            ("Ctrl+Shift+Space", 0x20),
            ("Alt+Q", 0x71),
            ("Ctrl+7", 0x37),
            ("Ctrl+F1", 0xffbe),
            ("Ctrl+F12", 0xffc9),
            ("Super+PageDown", 0xff56),
        ] {
            let hotkey = parse_hotkey_spec(spec).unwrap();
            assert_eq!(symbol(hotkey.key), Some(expected), "{spec}");
        }
        for name in [
            "Enter",
            "Tab",
            "Esc",
            "Backspace",
            "Del",
            "Home",
            "End",
            "PageUp",
            "Up",
            "Down",
            "Left",
            "Right",
        ] {
            let hotkey = parse_hotkey_spec(&format!("Ctrl+{name}")).unwrap();
            assert!(symbol(hotkey.key).is_some(), "{name}");
        }
    }

    #[test]
    fn a_held_key_counts_once() {
        assert!(!is_repeat(None, (65, 1000)));
        assert!(is_repeat(Some((65, 1000)), (65, 1000)));
        assert!(!is_repeat(Some((65, 1000)), (65, 1030)), "a second tap");
        assert!(!is_repeat(Some((66, 1000)), (65, 1000)), "another key");
        assert!(is_repeat(Some((65, u32::MAX)), (65, 0)), "after 49 days");
    }

    #[test]
    fn locks_do_not_matter_and_modifiers_do() {
        let hotkey = parse_hotkey_spec("Ctrl+Shift+Space").unwrap();
        let wanted = ModMask::CONTROL | ModMask::SHIFT;
        let all = combinations(hotkey);
        assert!(all.contains(&wanted));
        assert!(all.contains(&(wanted | ModMask::LOCK | ModMask::M2)));
        assert!(!all.contains(&ModMask::CONTROL));
        // The second layout, with a mouse button down.
        let state = u16::from(wanted) | 1 << 13 | 1 << 8;
        assert_eq!(only_modifiers(state), wanted);
    }
}
