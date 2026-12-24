//! Ctrl+C and Ctrl+V through the XTEST extension.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ModMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;

use super::rules::{any_down, find_key, press_while_held, Key, KeysFailed};
use super::session::plain;
use super::x11::{x11, X11};

/// A tap is released in 40 to 100 ms.
const RELEASE_TIMEOUT: Duration = Duration::from_millis(1500);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

const CONTROL: u32 = 0xffe3;
const SHIFT: u32 = 0xffe1;

/// The key that opened Quill last. Until it is up, the X server sends every
/// key press to Quill and none to the app.
pub static SHORTCUT_KEY: AtomicU8 = AtomicU8::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Copy,
    Paste,
    /// Ctrl+Shift+V. Ctrl+V means something else in a terminal.
    PasteInTerminal,
}

impl Shortcut {
    /// The letter, and its key on nearly every PC keyboard. That one is for
    /// layouts without the letter: many apps look at the place then.
    fn letter(self) -> (char, u8) {
        match self {
            Shortcut::Copy => ('c', 54),
            Shortcut::Paste | Shortcut::PasteInTerminal => ('v', 55),
        }
    }
}

/// The keys of the keyboard as it is now.
pub fn read_keys(x: &X11) -> Result<Vec<Key>> {
    if !x.has_xkb {
        return read_core_keys(x);
    }
    let wanted = xkb::MapPart::KEY_SYMS;
    let in_part = xkb::MapPart::from(0u16);
    let none = xkb::VMod::from(0u16);
    let map = x.conn.xkb_get_map(
        core_keyboard(),
        wanted,
        in_part,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        none,
        0,
        0,
        0,
        0,
        0,
        0,
    )?;
    let map = map.reply()?;
    let first = map.first_key_sym;
    let keys = map.map.syms_rtrn.unwrap_or_default();
    let keys = keys.into_iter().zip(first..=u8::MAX).map(|(key, code)| {
        let layouts = usize::from(key.group_info & 0x0f);
        let width = usize::from(key.width).max(1);
        let groups = key.syms.chunks(width).take(layouts);
        Key {
            code,
            groups: groups.map(<[u32]>::to_vec).collect(),
        }
    });
    Ok(keys.collect())
}

/// Without the XKB extension, only the first layout and two symbols are used.
fn read_core_keys(x: &X11) -> Result<Vec<Key>> {
    let setup = x.conn.setup();
    let (first, last) = (setup.min_keycode, setup.max_keycode);
    let map = x.conn.get_keyboard_mapping(first, last - first + 1)?;
    let map = map.reply()?;
    let per_key = usize::from(map.keysyms_per_keycode).max(1);
    let keys = map.keysyms.chunks(per_key).zip(first..=last);
    let keys = keys.map(|(symbols, code)| Key {
        code,
        groups: symbols.chunks(2).take(1).map(<[u32]>::to_vec).collect(),
    });
    Ok(keys.collect())
}

fn core_keyboard() -> xkb::DeviceSpec {
    u16::from(xkb::ID::USE_CORE_KBD)
}

/// Wait until neither a modifier nor the key of the shortcut is held: they
/// would turn Ctrl+C into something else.
pub fn wait_until_released() -> Result<()> {
    let x = x11()?;
    let mut keys = x.conn.get_modifier_mapping()?.reply()?.keycodes;
    keys.push(SHORTCUT_KEY.load(Ordering::Acquire));
    let started = Instant::now();
    while any_down(&x.conn.query_keymap()?.reply()?.keys, keys.iter().copied()) {
        if started.elapsed() >= RELEASE_TIMEOUT {
            return Err(plain(
                "a key is still held down. Let go of all keys and try again",
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

/// What to press, and in which layout.
struct Plan {
    held: Vec<u8>,
    letter: u8,
    /// The layout to change to for this, and the one to change back to.
    switched: Option<(xkb::Group, xkb::Group)>,
}

fn plan(x: &X11, shortcut: Shortcut) -> Result<Plan> {
    let keys = read_keys(x)?;
    let (active, locked) = if x.has_xkb {
        let state = x.conn.xkb_get_state(core_keyboard())?.reply()?;
        let active = usize::from(u8::from(state.group));
        (active, Some(state.locked_group))
    } else {
        (0, None)
    };
    let modifier = |symbol| {
        let found = find_key(&keys, symbol, active);
        found
            .map(|(code, _)| code)
            .with_context(|| format!("the keyboard has no key {symbol:#x}"))
    };
    let (letter, usual) = shortcut.letter();
    let (letter, layout) = find_key(&keys, letter.into(), active).unwrap_or_else(|| {
        tracing::info!("no layout has the letter; using the usual place of its key");
        (usual, None)
    });
    let mut held = vec![modifier(CONTROL)?];
    if shortcut == Shortcut::PasteInTerminal {
        held.push(modifier(SHIFT)?);
    }
    // With a Russian layout, for one, no key types a "c". Then the layout is
    // changed for this one key press: its event says which one was active.
    let switched = layout.map(|layout| xkb::Group::from(layout as u8));
    Ok(Plan {
        held,
        letter,
        switched: switched.zip(locked),
    })
}

/// Send the shortcut to the window that has the keyboard.
pub fn send(shortcut: Shortcut) -> Result<(), KeysFailed<anyhow::Error>> {
    let x = x11().map_err(KeysFailed::before_any)?;
    let plan = plan(x, shortcut).map_err(KeysFailed::before_any)?;
    if let Some((layout, _)) = plan.switched {
        lock_layout(x, layout).map_err(KeysFailed::before_any)?;
    }
    let pressed = press_while_held(&plan.held, plan.letter, |code, down| {
        send_event(x, code, down)
    });
    let is_back = plan.switched.map_or(Ok(()), |(_, old)| lock_layout(x, old));
    pressed?;
    is_back.map_err(|error| KeysFailed {
        error,
        any_pressed: true,
    })
}

fn lock_layout(x: &X11, layout: xkb::Group) -> Result<()> {
    let none = ModMask::from(0u16);
    let request =
        x.conn
            .xkb_latch_lock_state(core_keyboard(), none, none, true, layout, none, false, 0)?;
    Ok(request.check()?)
}

fn send_event(x: &X11, code: u8, down: bool) -> Result<()> {
    let kind = if down {
        KEY_PRESS_EVENT
    } else {
        KEY_RELEASE_EVENT
    };
    let request = x.conn.xtest_fake_input(kind, code, 0, x.root, 0, 0, 0)?;
    Ok(request.check()?)
}
