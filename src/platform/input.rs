//! Simulated copy / paste keystrokes. macOS uses `platform::macos::keys`
//! instead and compiles only the key sequence, for its tests.

#[cfg(not(target_os = "macos"))]
pub(crate) use system::{simulate_copy, simulate_paste};

/// One key event of a shortcut with Control.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    HoldControl,
    ClickLetter,
    ReleaseControl,
}

/// Press the letter while Control is held. Control is released even when the
/// letter fails: left held, it would turn everything typed into shortcuts.
fn with_control<E>(mut send: impl FnMut(Step) -> Result<(), E>) -> Result<(), E> {
    send(Step::HoldControl)?;
    let clicked = send(Step::ClickLetter);
    let released = send(Step::ReleaseControl);
    clicked.and(released)
}

/// The shared connection, or why there is none.
fn available<T>(connection: Option<&mut T>) -> Result<&mut T, String> {
    connection.ok_or_else(|| "Enigo not available on this platform".to_string())
}

#[cfg(not(target_os = "macos"))]
mod system {
    use std::sync::{LazyLock, Mutex};

    use enigo::{Direction, Key, Keyboard};

    use super::{available, with_control, Step};

    /// Process-wide cached `Enigo` instance shared by `simulate_copy`
    /// and `simulate_paste`. Creating a new `Enigo` opens an
    /// X11/Wayland/AppKit/Win32 connection; on Linux in particular this is
    /// non-trivial and wasteful to do on every hotkey press.
    ///
    /// Access is serialised through a `Mutex` so concurrent hotkey + paste-back
    /// sequences don't race. `Option` because construction can fail (e.g. a
    /// headless build environment); callers then get an error.
    static SHARED_ENIGO: LazyLock<Mutex<Option<enigo::Enigo>>> =
        LazyLock::new(|| Mutex::new(enigo::Enigo::new(&enigo::Settings::default()).ok()));

    fn send(e: &mut enigo::Enigo, letter: char, step: Step) -> Result<(), String> {
        match step {
            Step::HoldControl => e.key(Key::Control, Direction::Press),
            Step::ClickLetter => e.key(Key::Unicode(letter), Direction::Click),
            Step::ReleaseControl => e.key(Key::Control, Direction::Release),
        }
        .map_err(|e| e.to_string())
    }

    /// Fails only when no key can be sent at all. A single failed key shows
    /// up as an unchanged clipboard.
    pub(crate) fn simulate_copy() -> Result<(), String> {
        let mut guard = SHARED_ENIGO
            .lock()
            .map_err(|e| format!("Enigo mutex poisoned: {e}"))?;
        let e = available(guard.as_mut())?;
        with_control(|step| {
            let _ = send(e, 'c', step);
            Ok(())
        })
    }

    pub(crate) fn simulate_paste() -> Result<(), String> {
        let mut guard = SHARED_ENIGO
            .lock()
            .map_err(|e| format!("Enigo mutex poisoned: {e}"))?;
        let e = available(guard.as_mut())?;
        with_control(|step| send(e, 'v', step))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Step; 3] = [Step::HoldControl, Step::ClickLetter, Step::ReleaseControl];

    /// The steps sent when `failing` fails, and the result.
    fn run(failing: Option<Step>) -> (Vec<Step>, Result<(), String>) {
        let mut sent = Vec::new();
        let result = with_control(|step| {
            sent.push(step);
            if failing == Some(step) {
                return Err(format!("{step:?} failed"));
            }
            Ok(())
        });
        (sent, result)
    }

    #[test]
    fn control_is_released_even_when_the_letter_fails() {
        let failed = Err("ClickLetter failed".to_owned());
        assert_eq!(run(Some(Step::ClickLetter)), (ALL.to_vec(), failed));
    }

    #[test]
    fn a_shortcut_holds_clicks_and_releases() {
        assert_eq!(run(None), (ALL.to_vec(), Ok(())));
        assert!(run(Some(Step::ReleaseControl)).1.is_err());
        let failed = Err("HoldControl failed".to_owned());
        assert_eq!(
            run(Some(Step::HoldControl)),
            (vec![Step::HoldControl], failed)
        );
    }

    #[test]
    fn a_missing_keyboard_connection_is_an_error() {
        let error = available::<()>(None).unwrap_err();
        assert_eq!(error, "Enigo not available on this platform");
        assert!(available(Some(&mut ())).is_ok());
    }
}
