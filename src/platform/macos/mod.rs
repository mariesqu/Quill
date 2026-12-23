//! macOS backend for the facades in `platform`.
//!
//! AppKit and Text Input Source calls run on the main thread, through
//! [`main_thread::run`] when the caller is a worker. Accessibility calls
//! about other apps are plain C functions that wait for the other process, so
//! they stay on the calling worker thread.

pub(super) mod apps;
pub(super) mod ax;
pub(super) mod clipboard;
mod custody;
pub(super) mod geometry;
pub(super) mod keys;
pub(super) mod launch;
pub(super) mod main_thread;
pub(super) mod monitor;
mod pasteboard;
pub(super) mod screens;
pub(super) mod system_settings;
mod termination;
pub(super) mod windows;
