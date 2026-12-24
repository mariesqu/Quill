//! Ctrl+C and Ctrl+V through the XTEST extension.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ModMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;

use super::rules::{any_down, find_key, Key};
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

/// Send the shortcut to the window that has the keyboard.
pub fn send(shortcut: Shortcut) -> Result<()> {
    let x = x11()?;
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
    let switched = layout.zip(locked);
    if let Some((layout, _)) = switched {
        lock_layout(x, xkb::Group::from(layout as u8))?;
    }
    let pressed = press_while_held(&held, letter, |code, down| send_event(x, code, down));
    if let Some((_, before)) = switched {
        lock_layout(x, before)?;
    }
    pressed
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

/// Press `letter` while `held` are down. They are released even when a key
/// fails: left held, they would turn everything typed into shortcuts.
fn press_while_held(
    held: &[u8],
    letter: u8,
    mut send: impl FnMut(u8, bool) -> Result<()>,
) -> Result<()> {
    let mut result = Ok(());
    let mut down = Vec::new();
    for code in held.iter().chain([&letter]) {
        result = send(*code, true);
        if result.is_err() {
            break;
        }
        down.push(*code);
    }
    for code in down.into_iter().rev() {
        result = result.and(send(code, false));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_that_went_down_comes_up_again() {
        let run = |failing: Option<u8>| {
            let mut sent = Vec::new();
            let result = press_while_held(&[37, 50], 55, |code, down| {
                if failing == Some(code) && down {
                    anyhow::bail!("refused");
                }
                sent.push((code, down));
                Ok(())
            });
            (sent, result.is_ok())
        };
        let (d, u) = (true, false);
        let all = vec![(37, d), (50, d), (55, d), (55, u), (50, u), (37, u)];
        assert_eq!(run(None), (all, true));
        let no_letter = vec![(37, d), (50, d), (50, u), (37, u)];
        assert_eq!(run(Some(55)), (no_letter, false));
        assert_eq!(run(Some(37)), (vec![], false));
    }
}
