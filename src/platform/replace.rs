/// Paste `text` into the currently focused application.
/// Sets the clipboard to `text`, simulates Ctrl/Cmd+V, then restores the clipboard.
///
/// While this runs, the in-process clipboard monitor is silenced via
/// `mute_default()` so that it doesn't pick up our paste-back as a "new
/// clipboard event" and loop it back to the user. The default window is
/// derived from the monitor's poll interval and covers the full
/// write → paste → 500 ms delayed restore sequence.
///
/// Two pastes in quick succession (< 500 ms) are now race-safe: the
/// first's delayed-restore thread sees PASTE_GENERATION has advanced
/// past its snapshot and skips the restore, leaving the second paste's
/// state intact. Before this, both threads would race to set the
/// clipboard and one might win with stale data.
#[cfg(not(target_os = "macos"))]
pub fn paste_text(text: &str) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use crate::core::clipboard::mute_default;
    use crate::platform::input::simulate_paste;
    use crate::platform::PASTE_GENERATION;

    mute_default();

    // Bump the generation BEFORE spawning the restore thread so any
    // still-pending older threads see a newer value and skip their restore.
    let my_gen = PASTE_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;

    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("Clipboard error: {e}"))?;

    let saved = clipboard.get_text().ok();

    clipboard
        .set_text(text)
        .map_err(|e| format!("Failed to set clipboard: {e}"))?;

    // Small delay to let the clipboard update propagate
    std::thread::sleep(Duration::from_millis(30));

    simulate_paste().map_err(|e| format!("Paste simulation failed: {e}"))?;

    // Restore the previous clipboard after a short delay, but ONLY if:
    //   - our generation is still the latest (no newer paste has fired)
    //   - the clipboard still matches what we pasted (user didn't copy
    //     something new in the meantime)
    //   - we had a non-None `saved` (we never write empty back over a
    //     non-text clipboard like an image).
    let pasted = text.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        if PASTE_GENERATION.load(Ordering::Acquire) != my_gen {
            // A newer paste has run — leave its state on the clipboard.
            return;
        }
        if let Ok(mut cb) = arboard::Clipboard::new() {
            match (cb.get_text().ok(), saved) {
                (Some(current), Some(prev)) if current == pasted => {
                    let _ = cb.set_text(prev);
                }
                _ => {}
            }
        }
    });

    Ok(())
}

/// Paste `text` with Cmd+V into the app that `platform::focus::restore`
/// brought back, then restore the clipboard with everything it held.
///
/// Fails without touching anything when the Accessibility permission is
/// missing, no app was restored since the last paste, that app is not in
/// front, or the clipboard holds something that cannot be saved.
///
/// Prefer [`restore_and_paste`]: here two requests at the same time can take
/// each other's target.
#[cfg(target_os = "macos")]
pub fn paste_text(text: &str) -> Result<(), String> {
    use crate::platform::macos::{apps, clipboard};

    // Taken first, so that a refused paste cannot leave it to the next one.
    let target = apps::take_paste_target();
    crate::platform::permission::request()
        .and_then(|()| clipboard::paste_text(text, target?))
        .map_err(|e| format!("{e:#}"))
}

/// Time for the target to give the keyboard back to its text field.
const FOCUS_SETTLE_DELAY: std::time::Duration = std::time::Duration::from_millis(60);

/// Bring back the app the request was made for and paste `text` into it and
/// no other. Blocks for up to about two seconds; call it on a blocking thread.
///
/// On macOS this fails without a target, or when the target does not come to
/// the front. Elsewhere it is [`crate::platform::focus::restore`], a short
/// wait and [`paste_text`], and a failed restore is only logged.
#[allow(dead_code)] // the engine is going to call it instead of the two steps
pub fn restore_and_paste(text: &str, target: Option<FocusSnapshot>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use crate::platform::macos::{apps, clipboard};

        let paste = || {
            let target = target
                .and_then(crate::platform::focus::target_pid)
                .ok_or_else(apps::unknown_target)?;
            crate::platform::permission::request()?;
            apps::bring_to_front(target)?;
            std::thread::sleep(FOCUS_SETTLE_DELAY);
            clipboard::paste_text(text, target)
        };
        paste().map_err(|e: anyhow::Error| format!("{e:#}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(target) = target {
            if let Err(e) = crate::platform::focus::restore(target) {
                tracing::warn!("{e:#}");
            }
        }
        std::thread::sleep(FOCUS_SETTLE_DELAY);
        paste_text(text)
    }
}

/// Put the user's clipboard back now instead of half a second after a paste,
/// and refuse later captures and pastes. Call it on the main thread when the
/// event loop has ended. Does nothing on other systems.
#[allow(dead_code)] // main.rs is going to call it when Quill quits
pub fn flush_clipboard() {
    #[cfg(target_os = "macos")]
    if let Err(e) = crate::platform::macos::clipboard::close() {
        tracing::error!("the clipboard was not put back: {e:#}");
    }
}

// ---------------------------------------------------------------------------
// Trait implementation
// ---------------------------------------------------------------------------

use async_trait::async_trait;

use super::traits::TextReplace;
use crate::state::FocusSnapshot;

/// Production implementation of `TextReplace`. Wraps the existing `paste_text`
/// function.
#[derive(Default)]
pub struct Replace;

#[async_trait]
impl TextReplace for Replace {
    async fn paste(&self, text: &str) -> anyhow::Result<()> {
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || paste_text(&text))
            .await
            .map_err(|e| anyhow::anyhow!("paste task join error: {e}"))?
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}
