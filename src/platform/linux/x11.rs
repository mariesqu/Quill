//! The connection for questions and requests, from any thread.

use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::res::{self, ConnectionExt as _};
use x11rb::protocol::xkb::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, GetPropertyReply, MapState,
    Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use super::rules::{Area, Client};

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW,
        _NET_CURRENT_DESKTOP,
        _NET_WM_PID,
        _NET_WORKAREA,
    }
}

pub struct X11 {
    pub conn: RustConnection,
    pub root: Window,
    pub screen: usize,
    pub atoms: Atoms,
    pub has_xkb: bool,
    /// The bits of a window id that a client chooses itself.
    own_bits: u32,
}

/// Fails if there is no X server.
pub fn x11() -> Result<&'static X11> {
    static X: OnceLock<X11> = OnceLock::new();
    static CONNECTING: Mutex<()> = Mutex::new(());
    if X.get().is_none() {
        let _one_at_a_time = CONNECTING.lock().unwrap();
        if X.get().is_none() {
            let _ = X.set(X11::connect()?);
        }
    }
    let x = X.get().context("it was set above")?;
    // Every client is told about a changed keyboard, and nobody listens here.
    while x.conn.poll_for_event()?.is_some() {}
    Ok(x)
}

impl X11 {
    fn connect() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("connect to the X server")?;
        let root = conn.setup().roots[screen].root;
        let own_bits = conn.setup().resource_id_mask;
        let atoms = Atoms::new(&conn)?.reply()?;
        // Asking for the version switches an extension on.
        conn.xtest_get_version(2, 2)?.reply().context("XTEST")?;
        if let Ok(request) = conn.res_query_version(1, 2) {
            let _ = request.reply();
        }
        let has_xkb = match conn.xkb_use_extension(1, 0) {
            Ok(request) => request.reply().is_ok_and(|reply| reply.supported),
            Err(_) => false,
        };
        Ok(Self {
            conn,
            root,
            screen,
            atoms,
            has_xkb,
            own_bits,
        })
    }

    fn property(&self, window: Window, name: Atom, kind: AtomEnum) -> Result<GetPropertyReply> {
        const ENOUGH: u32 = 1 << 16;
        let request = self
            .conn
            .get_property(false, window, name, kind, 0, ENOUGH)?;
        Ok(request.reply()?)
    }

    /// Empty if there is no such property.
    pub fn numbers(&self, window: Window, name: Atom, kind: AtomEnum) -> Result<Vec<u32>> {
        let reply = self.property(window, name, kind)?;
        let values = reply.value32().map(Iterator::collect);
        Ok(values.unwrap_or_default())
    }

    /// The window the user works with. `None` too if the window manager does
    /// not tell.
    pub fn active_window(&self) -> Result<Option<Window>> {
        let property = self.atoms._NET_ACTIVE_WINDOW;
        let active = self.numbers(self.root, property, AtomEnum::WINDOW)?;
        let Some(window) = active.first().copied().filter(|window| *window != 0) else {
            return Ok(None);
        };
        // Some window managers, such as Openbox, still name the last window
        // after it was closed. Its number may already belong to a hidden
        // window of a new app, so it is not enough that it exists.
        Ok(self.is_visible(window)?.then_some(window))
    }

    pub fn client_of(&self, window: Window) -> Client {
        Client {
            base: window & !self.own_bits,
            pid: self.pid_of(window),
        }
    }

    /// The X server knows the process of every local app. The property is only
    /// what the app says, and in a sandbox that is another number.
    fn pid_of(&self, window: Window) -> Option<u32> {
        let mask = res::ClientIdMask::LOCAL_CLIENT_PID;
        let spec = res::ClientIdSpec {
            client: window,
            mask,
        };
        let known = || {
            let request = self.conn.res_query_client_ids(&[spec]).ok()?;
            let ids = request.reply().ok()?.ids.into_iter();
            ids.filter(|id| id.spec.mask == mask)
                .find_map(|id| id.value.first().copied())
        };
        let told = || {
            let property = self.atoms._NET_WM_PID;
            let pid = self.numbers(window, property, AtomEnum::CARDINAL).ok()?;
            pid.first().copied()
        };
        known().or_else(told).filter(|pid| *pid != 0)
    }

    /// The name and the class of the app. They do not depend on what it shows,
    /// as the title does.
    pub fn names(&self, window: Window) -> Vec<String> {
        let reply = self.property(window, AtomEnum::WM_CLASS.into(), AtomEnum::STRING);
        let bytes = reply.map(|reply| reply.value).unwrap_or_default();
        bytes
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect()
    }

    pub fn exists(&self, window: Window) -> Result<bool> {
        Ok(self.conn.get_window_attributes(window)?.reply().is_ok())
    }

    pub fn is_visible(&self, window: Window) -> Result<bool> {
        let attributes = self.conn.get_window_attributes(window)?.reply();
        Ok(attributes.is_ok_and(|a| a.map_state == MapState::VIEWABLE))
    }

    /// Ask the window manager to bring `window` to the front. As a "pager":
    /// from an app that is not in front itself, the wish is often ignored.
    pub fn activate(&self, window: Window) -> Result<()> {
        const FROM_A_PAGER: u32 = 2;
        let kind = self.atoms._NET_ACTIVE_WINDOW;
        let request = ClientMessageEvent::new(32, window, kind, [FROM_A_PAGER, 0, 0, 0, 0]);
        let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
        self.conn.send_event(false, self.root, mask, request)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Whether key presses go to the app of `window`.
    pub fn has_keyboard(&self, window: Window) -> Result<bool> {
        const NOWHERE: u32 = 0;
        const AT_THE_POINTER: u32 = 1;
        let mut focus = self.conn.get_input_focus()?.reply()?.focus;
        if matches!(focus, NOWHERE | AT_THE_POINTER) {
            return Ok(false);
        }
        if self.client_of(focus).is_same(&self.client_of(window)) {
            return Ok(true);
        }
        // A part of the window that belongs to another process.
        while focus != window && focus != self.root && focus != NOWHERE {
            let Ok(tree) = self.conn.query_tree(focus)?.reply() else {
                return Ok(false);
            };
            focus = tree.parent;
        }
        Ok(focus == window)
    }

    /// Where `window` is on the desktop.
    pub fn area_of(&self, window: Window) -> Result<Area> {
        let size = self.conn.get_geometry(window)?.reply()?;
        let at = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)?
            .reply()?;
        Ok(area(at.dst_x, at.dst_y, size.width, size.height))
    }
}

pub fn area(x: i16, y: i16, width: u16, height: u16) -> Area {
    Area {
        left: x.into(),
        top: y.into(),
        right: i32::from(x) + i32::from(width),
        bottom: i32::from(y) + i32::from(height),
    }
}
