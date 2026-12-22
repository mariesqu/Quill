//! Which app is in front, and giving the front back to another app.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSRunningApplication, NSWorkspace,
};
use objc2_foundation::{NSObjectProtocol, NSString};

use super::{ax, main_thread};

pub type Pid = i32;

/// Longest wait for the target app to come to the front.
const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(1000);
/// Ask a second way when the first request had no effect by then.
const ACTIVATION_RETRY: Duration = Duration::from_millis(200);
const ACTIVATION_POLL: Duration = Duration::from_millis(10);

/// App the next paste is meant for, set by [`restore`]. The engine logs a
/// failed restore and pastes anyway; the paste checks this and refuses.
static PASTE_TARGET: Mutex<Option<Pid>> = Mutex::new(None);

fn frontmost(_mtm: MainThreadMarker) -> Option<Retained<NSRunningApplication>> {
    NSWorkspace::sharedWorkspace().frontmostApplication()
}

pub fn frontmost_pid() -> Result<Option<Pid>> {
    main_thread::run(|mtm| frontmost(mtm).map(|app| app.processIdentifier()))
}

/// The frontmost app unless it is Quill, whose own controls must never be
/// queried or typed into.
pub fn frontmost_other_pid() -> Result<Option<Pid>> {
    Ok(frontmost_pid()?.filter(|pid| !is_self(*pid)))
}

fn is_self(pid: Pid) -> bool {
    u32::try_from(pid) == Ok(std::process::id())
}

pub fn frontmost_name() -> Result<String> {
    main_thread::run(|mtm| {
        frontmost(mtm)
            .and_then(|app| app.localizedName())
            .map(|name| name.to_string())
            .unwrap_or_default()
    })
}

/// Bring `pid` to the front and return once it is there.
pub fn restore(pid: Pid) -> Result<()> {
    *PASTE_TARGET.lock().unwrap() = Some(pid);

    let name = main_thread::run(move |mtm| request_activation(mtm, pid))??;
    let started = Instant::now();
    let mut retried = false;
    while !main_thread::run(move |mtm| is_front(mtm, pid))?? {
        let waited = started.elapsed();
        if waited >= ACTIVATION_TIMEOUT {
            bail!("{name} did not come back to the front");
        }
        if !retried && waited >= ACTIVATION_RETRY {
            retried = true;
            ax::raise_app(pid);
        }
        std::thread::sleep(ACTIVATION_POLL);
    }
    Ok(())
}

/// Fails once the app has quit.
fn is_front(mtm: MainThreadMarker, pid: Pid) -> Result<bool> {
    running(pid)?;
    Ok(frontmost(mtm).is_some_and(|app| app.processIdentifier() == pid))
}

fn running(pid: Pid) -> Result<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .filter(|app| !app.isTerminated())
        .ok_or_else(|| anyhow!("the app you were using has quit"))
}

fn request_activation(mtm: MainThreadMarker, pid: Pid) -> Result<String> {
    let app = running(pid)?;
    let name = app
        .localizedName()
        .unwrap_or_else(|| NSString::from_str("The previous app"));
    if frontmost(mtm).is_none_or(|front| front.processIdentifier() != pid) {
        let quill = NSApplication::sharedApplication(mtm);
        // macOS 14 made activation cooperative: the active app yields first.
        if quill.isActive() && quill.respondsToSelector(objc2::sel!(yieldActivationToApplication:))
        {
            quill.yieldActivationToApplication(&app);
        }
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
    Ok(name.to_string())
}

/// Take the app the coming paste is meant for, after checking it is in front.
/// Without a remembered app, the target is whatever is in front, except Quill.
pub fn take_paste_target() -> Result<Pid> {
    let wanted = PASTE_TARGET.lock().unwrap().take();
    check_paste_target(wanted, frontmost_pid()?, std::process::id() as Pid)
}

/// Pure decision behind [`take_paste_target`].
pub fn check_paste_target(wanted: Option<Pid>, front: Option<Pid>, own: Pid) -> Result<Pid> {
    match (wanted, front) {
        (_, None) => bail!("no app is in front, so nothing was pasted"),
        (_, Some(front)) if front == own => {
            bail!("Quill itself is in front, so there is no app to paste into")
        }
        (Some(wanted), Some(front)) if front != wanted => {
            bail!("the original app is not in front, so nothing was pasted")
        }
        (_, Some(front)) => Ok(front),
    }
}

/// Fails if `target` is no longer in front. Runs on the main thread together
/// with the keystroke, so nothing else can happen in between.
pub fn ensure_still_front(mtm: MainThreadMarker, target: Pid) -> Result<()> {
    let front = frontmost(mtm).map(|app| app.processIdentifier());
    check_paste_target(Some(target), front, std::process::id() as Pid).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::check_paste_target;

    const QUILL: i32 = 1;

    #[test]
    fn pastes_only_into_the_remembered_app() {
        assert_eq!(check_paste_target(Some(7), Some(7), QUILL).unwrap(), 7);
        assert!(check_paste_target(Some(7), Some(8), QUILL).is_err());
        assert!(check_paste_target(Some(7), None, QUILL).is_err());
    }

    #[test]
    fn without_a_remembered_app_any_front_app_but_quill_is_accepted() {
        assert_eq!(check_paste_target(None, Some(8), QUILL).unwrap(), 8);
        assert!(check_paste_target(None, Some(QUILL), QUILL).is_err());
        assert!(check_paste_target(Some(QUILL), Some(QUILL), QUILL).is_err());
    }
}
