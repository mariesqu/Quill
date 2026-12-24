//! Windows backend of [`super::caret::CaretHookService`].
//!
//! Installs `SetWinEventHook` on a dedicated thread that runs a Windows
//! message pump, classifies the events and forwards them as `FocusEvent`s.

use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, TranslateMessage,
    EVENT_OBJECT_CONTENTSCROLLED, EVENT_OBJECT_FOCUS, EVENT_OBJECT_TEXTSELECTIONCHANGED,
    EVENT_SYSTEM_CAPTUREEND, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_SCROLLINGEND, MSG, PM_NOREMOVE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};

use super::caret::FocusEvent;

/// The events to be told about, as the first and the last of a range. Every
/// event in a range wakes the thread up, so they are narrow: between the first
/// two, for one, are all windows that are created, shown or hidden.
///
/// Never add `EVENT_OBJECT_LOCATIONCHANGE`: it comes with every move of the
/// mouse, of any window and of the caret, thousands of times per second.
const EVENTS: [(u32, u32); 5] = [
    (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
    (EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS),
    // The button of the mouse was released, which ends a selection also in an
    // app that does not tell about selections.
    (EVENT_SYSTEM_CAPTUREEND, EVENT_SYSTEM_CAPTUREEND),
    // Selected text may have come back into view. The next range has the event
    // for other ways to scroll.
    (EVENT_SYSTEM_SCROLLINGEND, EVENT_SYSTEM_SCROLLINGEND),
    (
        EVENT_OBJECT_TEXTSELECTIONCHANGED,
        EVENT_OBJECT_CONTENTSCROLLED,
    ),
];

fn classify(event: u32) -> FocusEvent {
    match event {
        EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_FOCUS => FocusEvent::FocusChanged,
        _ => FocusEvent::SelectionChanged,
    }
}

/// The time of the last input, in milliseconds since Windows has started.
pub(super) fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: a local value that says its size.
    unsafe { GetLastInputInfo(&mut info) }
        .as_bool()
        .then_some(info.dwTime)
}

/// The thread, as long as this value exists.
pub(super) struct HookThread {
    id: u32,
    thread: Option<JoinHandle<()>>,
}

impl HookThread {
    pub fn start(sender: Sender<FocusEvent>) -> Result<Self> {
        let (started, has_started) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("quill-caret-hook".into())
            .spawn(move || {
                // Makes the message queue of this thread, which `stop` needs.
                // SAFETY: the message is a local value, and nothing is removed.
                let id = unsafe {
                    let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
                    GetCurrentThreadId()
                };
                let _ = started.send(id);
                run(sender);
            })
            .context("spawn caret hook thread")?;
        Ok(Self {
            id: has_started.recv().context("start caret hook thread")?,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // The thread sleeps until it gets a message. Its number belongs to
        // nobody else as long as there is the handle in `thread`.
        // SAFETY: only plain numbers.
        while !thread.is_finished()
            && unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_err()
        {
            // The queue is full, for a moment.
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = thread.join();
    }
}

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
fn run(sender: Sender<FocusEvent>) {
    SENDER.set(Some(sender));

    // `WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS`: the callback runs on
    // this thread (no DLL injection), and Quill's own events are left out.
    let hooks = EVENTS.map(|(first, last)| {
        // SAFETY: the callback has the right signature and lives forever.
        let hook = unsafe {
            SetWinEventHook(
                first,
                last,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_invalid() {
            tracing::error!("SetWinEventHook({first:#x}..={last:#x}) failed");
        }
        hook
    });

    // Message pump — drives WinEvent dispatch (required for OUTOFCONTEXT
    // hooks). It sleeps until there is an event, and ends with the WM_QUIT that
    // `HookThread::stop` posts.
    let mut msg = MSG::default();
    // SAFETY: `msg` lives longer than each call. -1 is an error.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    for hook in hooks.into_iter().filter(|hook| !hook.is_invalid()) {
        // SAFETY: installed above, on this thread.
        let _ = unsafe { UnhookWinEvent(hook) };
    }
    // Clear the thread-local so no sender clone leaks after the thread exits.
    SENDER.set(None);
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
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread_id: u32,
    _time: u32,
) {
    SENDER.with_borrow(|sender| {
        if let Some(sender) = sender {
            let _ = sender.send(classify(event));
        }
    });
}
