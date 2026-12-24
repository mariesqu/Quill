//! What the tray icon needs on Linux: GTK, and the library for the icon.
//! Either may be missing, and so may the place where a desktop shows icons.

use std::cell::RefCell;
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use gtk::prelude::*;
use gtk::{gio, glib};
use tray_icon::TrayIcon;
use x11rb::protocol::xproto::ConnectionExt as _;

use super::x11::x11;

/// The names `libappindicator-sys` tries. It ends the process if it finds none.
const ICON_LIBRARIES: [&str; 4] = [
    "libayatana-appindicator3.so.1",
    "libappindicator3.so.1",
    "libayatana-appindicator3.so",
    "libappindicator3.so",
];

/// Longest wait for GTK, which only starts or runs something short.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

thread_local! {
    /// On the thread of GTK.
    static ICON: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

/// Quill's icon, as long as this exists.
pub struct Icon;

impl Icon {
    /// `build` runs on the thread of GTK. Fails, and does not end the process,
    /// if something is missing.
    pub fn new(build: impl FnOnce() -> Result<TrayIcon> + Send + 'static) -> Result<Self> {
        start()?;
        on_gtk(move || {
            let icon = build()?;
            ICON.set(Some(icon));
            anyhow::Ok(())
        })??;
        Ok(Self)
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        if let Err(e) = on_gtk(|| drop(ICON.take())) {
            tracing::debug!("the tray icon was not removed: {e:#}");
        }
    }
}

/// Start GTK on a thread of its own, once.
///
/// There it waits for its own events and costs nothing meanwhile; on the main
/// thread it would have to be asked again and again. `gtk::init` also keeps
/// GLib's main context for its thread, for good. The file dialog of `rfd` needs
/// somebody who runs that while the main thread waits for the answer.
fn start() -> Result<()> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    let started = STARTED.get_or_init(|| {
        let is_there = |name: &&str| {
            // SAFETY: a widespread library whose initialisers have no
            // requirements.
            let library = unsafe { libloading::Library::new(name) };
            // It stays loaded, because it is used right after this.
            library.map(std::mem::forget).is_ok()
        };
        if !ICON_LIBRARIES.iter().any(is_there) {
            return Err("the library libayatana-appindicator3 is not installed".into());
        }
        let (tx, has_started) = mpsc::channel();
        let thread = std::thread::Builder::new().name("quill-gtk".into());
        let run = move || {
            let started = gtk::init();
            let is_ready = started.is_ok();
            let _ = tx.send(started.map_err(|e| format!("GTK does not start: {e}")));
            if is_ready {
                gtk::main();
            }
        };
        thread.spawn(run).map_err(|e| e.to_string())?;
        let answer = has_started.recv_timeout(ANSWER_TIMEOUT);
        answer.unwrap_or_else(|_| Err("GTK does not answer".into()))
    });
    started.clone().map_err(anyhow::Error::msg)
}

/// Run `work` on the thread of GTK, which has to be there.
fn on_gtk<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> Result<R> {
    let (tx, done) = mpsc::channel();
    glib::idle_add_once(move || {
        let _ = tx.send(work());
    });
    done.recv_timeout(ANSWER_TIMEOUT)
        .context("GTK does not answer")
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
