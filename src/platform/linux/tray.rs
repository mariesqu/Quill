//! What the tray icon needs on Linux: GTK, and the library for the icon.
//! Either may be missing, and so may the place where a desktop shows icons.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use gtk::gio;
use gtk::prelude::*;
use x11rb::protocol::xproto::ConnectionExt as _;

use super::x11::x11;

/// How often GTK gets a turn. It answers the desktop when the menu opens.
const PUMP_INTERVAL: Duration = Duration::from_millis(50);

/// The names `libappindicator-sys` tries. It ends the process if it finds none.
const ICON_LIBRARIES: [&str; 4] = [
    "libayatana-appindicator3.so.1",
    "libappindicator3.so.1",
    "libayatana-appindicator3.so",
    "libappindicator3.so",
];

/// Get GTK ready on this thread, which has to be the main one, and give it a
/// turn regularly as long as the result exists. Fails, and does not end the
/// process, if something is missing.
pub fn start() -> Result<slint::Timer> {
    let is_there = |name: &&str| {
        // SAFETY: a widespread library whose initialisers have no requirements.
        let library = unsafe { libloading::Library::new(name) };
        // It stays loaded, because it is used right after this.
        library.map(std::mem::forget).is_ok()
    };
    if !ICON_LIBRARIES.iter().any(is_there) {
        bail!("the library libayatana-appindicator3 is not installed");
    }
    gtk::init().context("GTK does not start")?;
    let pump = slint::Timer::default();
    pump.start(slint::TimerMode::Repeated, PUMP_INTERVAL, || {
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
    });
    Ok(pump)
}

/// Whether this desktop shows tray icons at all.
pub fn has_place() -> bool {
    let is_there = |answer: Result<bool>| {
        answer.unwrap_or_else(|e| {
            tracing::debug!("the desktop did not say whether it has a tray: {e:#}");
            false
        })
    };
    is_there(has_modern_place()) || is_there(has_old_place())
}

/// KDE, and others with an extension. Answers in a moment or not at all.
fn has_modern_place() -> Result<bool> {
    // Without a running message bus, GIO would start a program to get one.
    let is_running = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
        || dirs::runtime_dir().is_some_and(|dir| dir.join("bus").exists());
    if !is_running {
        return Ok(false);
    }
    const TIMEOUT_MS: i32 = 500;
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let answer = bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&("org.kde.StatusNotifierWatcher",).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        TIMEOUT_MS,
        gio::Cancellable::NONE,
    )?;
    Ok(answer.child_value(0).get::<bool>().unwrap_or(false))
}

/// Panels of the older kind own a selection of the X server.
fn has_old_place() -> Result<bool> {
    let x = x11()?;
    let name = format!("_NET_SYSTEM_TRAY_S{}", x.screen);
    let selection = x.conn.intern_atom(false, name.as_bytes())?.reply()?.atom;
    let owner = x.conn.get_selection_owner(selection)?.reply()?.owner;
    Ok(owner != x11rb::NONE)
}
