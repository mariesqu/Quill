//! Linux backend for the facades in `platform`, for X11 sessions.
//!
//! [`x11`] has one connection for everything that only asks or sends. The
//! clipboard and the shortcut wait for events, so each has a connection and a
//! thread of its own. No other program is started.
//!
//! On Wayland an app cannot see a shortcut, read a selection or paste. Quill
//! says so there, and its windows still work.

pub(super) mod apps;
pub(super) mod clipboard;
mod keys;
pub(super) mod rules;
pub(super) mod screens;
mod server;
pub(super) mod session;
pub(super) mod shortcut;
pub(super) mod tray;
pub(super) mod windows;
mod x11;
