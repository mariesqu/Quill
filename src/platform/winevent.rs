//! Windows backend of [`super::caret::CaretHookService`].
//!
//! Installs `SetWinEventHook` on a dedicated thread that runs a Windows
//! message pump, classifies the events and forwards them as `FocusEvent`s.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage,
    EVENT_OBJECT_FOCUS, EVENT_SYSTEM_FOREGROUND, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};

use super::caret::FocusEvent;

// ---------------------------------------------------------------------------
// Thread-local sender — allows the `extern "system"` hook proc to reach the
// channel without global mutable state visible across threads.
//
// SAFETY: Only the caret-hook thread writes to and reads from this cell.
// The hook proc is always invoked on the thread that owns the message pump
// (because we use WINEVENT_OUTOFCONTEXT), so there is no concurrent access.
// ---------------------------------------------------------------------------
thread_local! {
    static SENDER: std::cell::RefCell<Option<Sender<FocusEvent>>> =
        const { std::cell::RefCell::new(None) };
}

/// Body of the hook thread.
pub(super) fn run_hook_thread(sender: Sender<FocusEvent>, stop: Arc<AtomicBool>) -> Result<()> {
    // Install the sender into the thread-local so the hook proc can reach it.
    SENDER.with(|cell| {
        *cell.borrow_mut() = Some(sender);
    });

    unsafe {
        // Foreground + focus events only. We used to also install an
        // `EVENT_OBJECT_LOCATIONCHANGE` hook, but that event fires
        // thousands of times per second during normal use (every window
        // move, cursor blink, tooltip hover, mouse drag). The callback
        // already dropped the event without doing any work, so the net
        // effect was burning CPU thread-context-switching through
        // no-ops. Removing the registration entirely lets the OS stop
        // posting them to us at all. If per-pixel caret tracking is
        // needed later we'll reintroduce a debounced registration.
        let focus_hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_OBJECT_FOCUS,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if focus_hook.is_invalid() {
            return Err(anyhow!("SetWinEventHook(EVENT_OBJECT_FOCUS) failed"));
        }

        // Message pump — drives WinEvent dispatch (required for OUTOFCONTEXT
        // hooks) and exits when stop_flag is set by the owning thread.
        //
        // MsgWaitForMultipleObjectsEx blocks until either a message arrives
        // on the thread's input queue or the 50 ms timeout expires. This
        // replaces the previous `PeekMessage + 10ms sleep` spin, which
        // burned a visible fraction of a core while idle. The 50 ms
        // ceiling is how often we check `stop_flag`.
        let mut msg = MSG::default();
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            // Wait up to 50ms for input availability. Returning early is
            // fine — PeekMessageW below drains whatever arrived.
            let _ = MsgWaitForMultipleObjectsEx(None, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            // Drain any pending messages (may be zero on timeout).
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    let _ = UnhookWinEvent(focus_hook);
                    // Clear TLS sender here since we're bailing early.
                    SENDER.with(|cell| {
                        *cell.borrow_mut() = None;
                    });
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let _ = UnhookWinEvent(focus_hook);
    }

    // Clear the thread-local so no sender clone leaks after the thread exits.
    SENDER.with(|cell| {
        *cell.borrow_mut() = None;
    });

    Ok(())
}

/// WinEvent hook callback — invoked on the caret-hook thread by the message
/// pump for every event matching the installed hooks.
///
/// # Safety
///
/// `WINEVENT_OUTOFCONTEXT` guarantees this function runs on the thread that
/// called `SetWinEventHook` (the caret-hook thread), so `SENDER` access is
/// safe without any additional locking.
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread_id: u32,
    _time: u32,
) {
    SENDER.with(|cell| {
        let Some(tx) = cell.borrow().as_ref().cloned() else {
            return;
        };

        match event {
            EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_FOCUS => {
                // The downstream pencil controller re-queries UIA for the
                // current focused element + caret bounds, so we don't need
                // to carry rect/editability here — caret.rs is intentionally
                // a thin "something changed" signal.
                let _ = tx.send(FocusEvent::FocusChanged {
                    editable: false,
                    anchor: None,
                    app_hint: format!("hwnd={hwnd:?}"),
                });
            }
            // Any other event is noise — the LOCATIONCHANGE registration
            // was removed (see `run_hook_thread` above) so this arm only
            // fires if future hooks are added and should ignore events
            // they don't know about.
            _ => {}
        }
    });
}
