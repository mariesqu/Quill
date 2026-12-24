//! Which window the user works with, and giving the front back to it.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use x11rb::protocol::xproto::Window;

use super::rules::{self, Session};
use super::session::{self, plain};
use super::x11::{x11, X11};
use crate::state::FocusSnapshot;

/// Longest wait for the window manager to bring a window to the front.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest wait for a new window of Quill to appear.
const SHOW_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// The active window, unless it is one of Quill.
pub fn active_other_window() -> Result<Option<Window>> {
    let x = x11()?;
    let window = x.active_window()?;
    Ok(window.filter(|window| x.client_of(*window).pid != Some(std::process::id())))
}

pub fn snapshot() -> Result<Option<FocusSnapshot>> {
    if session::current() != Session::X11 {
        return Ok(None);
    }
    let x = x11()?;
    Ok(active_other_window()?.map(|window| FocusSnapshot {
        window: rules::pack(window, x.client_of(window).pid),
    }))
}

/// The window `target` stands for, if it is still the same one.
pub fn window_of(target: Option<FocusSnapshot>) -> Result<Window> {
    let (window, pid) = target.map_or((0, None), |target| rules::unpack(target.window));
    if window == 0 {
        return Err(plain(
            "Quill does not know which app this text belongs to, so nothing was pasted",
        ));
    }
    let x = x11()?;
    let is_same = || pid.is_none() || x.client_of(window).pid == pid;
    if !x.exists(window)? || !is_same() {
        return Err(gone());
    }
    Ok(window)
}

pub fn gone() -> anyhow::Error {
    plain("the window you were using is closed. Press Copy and paste the text yourself")
}

fn is_in_front(x: &X11, window: Window) -> Result<bool> {
    Ok(x.active_window()? == Some(window) && x.has_keyboard(window)?)
}

/// Bring `window` to the front and return once it gets the keyboard.
pub fn bring_to_front(window: Window) -> Result<()> {
    let x = x11()?;
    if x.active_window()? != Some(window) {
        x.activate(window)?;
    }
    let started = Instant::now();
    while !is_in_front(x, window)? {
        if !x.exists(window)? {
            return Err(gone());
        }
        if started.elapsed() >= ACTIVATION_TIMEOUT {
            return Err(plain(
                "the window you were using did not come back to the front. \
                 Click it, then try again",
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

/// Fails if key presses would go to another window than `window` now.
pub fn check_in_front(window: Window) -> Result<()> {
    if !is_in_front(x11()?, window)? {
        return Err(plain(
            "another window came to the front meanwhile. Try again",
        ));
    }
    Ok(())
}

/// Bring a window of Quill to the front as soon as it is there: showing it is
/// only a request to the window manager.
pub fn raise_when_visible(window: Window) -> Result<()> {
    let raise = move || -> Result<()> {
        let x = x11()?;
        let started = Instant::now();
        while !x.is_visible(window)? {
            if started.elapsed() >= SHOW_TIMEOUT || !x.exists(window)? {
                bail!("the window did not appear");
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        x.activate(window)
    };
    let thread = std::thread::Builder::new().name("quill-raise".into());
    thread.spawn(move || {
        if let Err(e) = raise() {
            tracing::debug!("not raised: {e:#}");
        }
    })?;
    Ok(())
}

/// The name of the program in /proc, which has at most 15 characters.
fn process_name(pid: u32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(name.trim().to_owned()).filter(|name| !name.is_empty())
}

/// All names of the app of `window`.
fn names(x: &X11, window: Window) -> Vec<String> {
    let mut names = x.names(window);
    names.extend(x.client_of(window).pid.and_then(process_name));
    names
}

/// Whether Ctrl+C would stop a program in `window`.
pub fn is_terminal(window: Window) -> Result<bool> {
    let names = names(x11()?, window);
    Ok(rules::is_terminal(names.iter().map(String::as_str)))
}

/// The name of the app the user works with. Empty if it is not known.
pub fn active_name() -> Result<String> {
    if session::current() != Session::X11 {
        return Ok(String::new());
    }
    let x = x11()?;
    let Some(window) = x.active_window()? else {
        return Ok(String::new());
    };
    // The second one is the class: "Firefox", not "Navigator".
    let names = names(x, window);
    let name = names.get(1).or(names.first()).cloned();
    Ok(name.unwrap_or_default())
}
