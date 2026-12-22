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

/// App the next paste is meant for, set by [`restore`], for callers that do
/// not carry the target with the paste. They may paste even though the restore
/// failed; the paste then finds another app in front and refuses.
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

/// Bring `pid` to the front for the coming [`take_paste_target`].
pub fn restore(pid: Pid) -> Result<()> {
    *PASTE_TARGET.lock().unwrap() = Some(pid);
    bring_to_front(pid)
}

/// Bring `pid` to the front and return once it is there.
pub fn bring_to_front(pid: Pid) -> Result<()> {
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

/// Take the app the coming paste is meant for. It serves one paste only: a
/// later one without a new [`restore`] is refused, never guessed.
pub fn take_paste_target() -> Result<Pid> {
    PASTE_TARGET
        .lock()
        .unwrap()
        .take()
        .ok_or_else(unknown_target)
}

pub fn unknown_target() -> anyhow::Error {
    anyhow!("Quill does not know which app this text belongs to, so nothing was pasted")
}

/// Fails unless `target` is in front.
pub fn check_in_front(target: Pid) -> Result<()> {
    check_paste_target(target, frontmost_pid()?, std::process::id() as Pid)
}

/// Pure decision behind [`check_in_front`].
pub fn check_paste_target(wanted: Pid, front: Option<Pid>, own: Pid) -> Result<()> {
    match front {
        None => bail!("no app is in front, so nothing was pasted"),
        Some(front) if front == own => {
            bail!("Quill itself is in front, so there is no app to paste into")
        }
        Some(front) if front != wanted => {
            bail!("the original app is not in front, so nothing was pasted")
        }
        Some(_) => Ok(()),
    }
}

/// Fails if `target` is no longer in front.
///
/// The main run loop updates the frontmost app, so this is the state of its
/// last turn, not of this moment, and the user can switch apps right after
/// the check as well. The keystroke is therefore posted to the target process
/// and not to whatever is in front.
pub fn ensure_still_front(mtm: MainThreadMarker, target: Pid) -> Result<()> {
    let front = frontmost(mtm).map(|app| app.processIdentifier());
    check_paste_target(target, front, std::process::id() as Pid)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::{check_paste_target, take_paste_target, PASTE_TARGET};

    /// The remembered target is global.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    const QUILL: i32 = 1;

    #[test]
    fn pastes_only_into_the_remembered_app() {
        assert!(check_paste_target(7, Some(7), QUILL).is_ok());
        for front in [Some(8), Some(QUILL), None] {
            assert!(check_paste_target(7, front, QUILL).is_err());
        }
        assert!(check_paste_target(QUILL, Some(QUILL), QUILL).is_err());
    }

    #[test]
    fn a_target_serves_one_paste_and_is_never_guessed() {
        let _guard = ONE_AT_A_TIME.lock().unwrap();
        *PASTE_TARGET.lock().unwrap() = Some(7);
        assert_eq!(take_paste_target().unwrap(), 7);
        let error = take_paste_target().unwrap_err().to_string();
        assert!(error.contains("does not know which app"), "{error}");
    }

    /// A failed restore still names the app, so the paste after it checks
    /// for that app instead of refusing with a wrong reason.
    #[test]
    fn a_failed_restore_leaves_its_target_to_the_paste() {
        let _guard = ONE_AT_A_TIME.lock().unwrap();
        assert!(super::restore(7).is_err(), "no event loop in tests");
        assert_eq!(take_paste_target().unwrap(), 7);
    }
}
