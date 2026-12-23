//! Single source of truth for runtime app state.
//!
//! All state lives here under `Arc<Mutex<AppState>>`. The engine mutates it
//! under the lock; the UI reads it and projects it onto Slint properties.
//! If the two ever drift, `AppState` wins on the next event.
#![allow(dead_code)] // ToastKind / ChainProgress / FocusSnapshot variants + helpers consumed across UI paths that don't all fire in tests

use tokio::sync::watch;

/// One run of an engine operation (a mode, chain, compare or tutor request).
/// It is *current* from `OperationSlot::start` until the slot is stopped or
/// started again, and can never become current a second time.
#[derive(Debug)]
pub struct Operation {
    id: u64,
    current: watch::Receiver<Option<u64>>,
}

impl Operation {
    /// Resolves once this operation is no longer the current one.
    pub async fn stopped(&self) {
        let mut current = self.current.clone();
        let _ = current.wait_for(|id| *id != Some(self.id)).await;
    }
}

/// Holds at most one running operation. It lives in `AppState` so that
/// "am I still current?" and the write that depends on it happen under the
/// same lock.
#[derive(Debug, Default)]
pub struct OperationSlot {
    last_id: u64,
    current: watch::Sender<Option<u64>>,
}

impl OperationSlot {
    /// Start a new operation, superseding the running one.
    pub fn start(&mut self) -> Operation {
        self.last_id += 1;
        self.current.send_replace(Some(self.last_id));
        Operation {
            id: self.last_id,
            current: self.current.subscribe(),
        }
    }

    /// End the running operation. Returns whether there was one.
    pub fn stop(&mut self) -> bool {
        self.current.send_replace(None).is_some()
    }

    pub fn is_running(&self) -> bool {
        self.current.borrow().is_some()
    }

    pub fn is_current(&self, op: &Operation) -> bool {
        *self.current.borrow() == Some(op.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct ChainProgress {
    pub step: usize,
    pub total: usize,
    pub mode: String,
}

/// Snapshot of the OS focus state captured at the instant the hotkey fires.
///
/// `window` identifies the foreground window. It is opaque: only
/// `platform::focus` creates and interprets it, and its meaning depends on
/// the OS. It is a plain integer so the snapshot can live in `AppState`
/// (which is `Send + Sync`).
///
/// On Replace, the engine restores focus to this window before simulating
/// Ctrl+V so that the paste lands in the app the user was originally
/// typing in (e.g. Teams, Outlook), not inside the overlay itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct FocusSnapshot {
    pub window: isize,
}

#[derive(Debug, Default)]
pub struct HistorySearch {
    /// Counted by the UI. A higher number replaces a lower one.
    pub request: u64,
    pub query: String,
    /// Where the next page starts. `None` while a page is being read.
    pub next: Option<crate::core::history::Cursor>,
}

#[derive(Debug, Default)]
pub struct AppState {
    // Session (reset on every hotkey trigger)
    pub selected_text: String,
    /// The whitespace around the captured text. Neither shown nor sent to the
    /// model, but Replace has to put it back.
    pub margins: [String; 2],
    pub last_result: String,
    pub last_app_hint: String,
    pub last_entry_id: Option<i64>,

    // View
    pub is_streaming: bool,
    pub is_done: bool,
    pub stream_buffer: String,
    pub chain_progress: Option<ChainProgress>,

    /// The mode, chain or compare that owns the view fields above.
    /// `is_streaming` is true exactly while it runs.
    pub primary: OperationSlot,
    /// The tutor request. Separate, because it runs next to a finished
    /// primary result and must not disturb it.
    pub tutor: OperationSlot,

    /// The search the History tab shows, or waits for.
    pub history: HistorySearch,

    // Focus snapshot — captured by `handle_hotkey` right before the overlay
    // steals foreground. Used by `ConfirmReplace` to restore the user's
    // original app before simulating Ctrl+V.
    pub focus_target: Option<FocusSnapshot>,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset the per-session fields at the start of a new hotkey capture.
    /// Preserves focus target. Ends the running stream, which belongs to the
    /// previous session.
    pub fn reset_session(&mut self) {
        self.selected_text.clear();
        self.margins = Default::default();
        self.last_result.clear();
        self.last_app_hint.clear();
        self.last_entry_id = None;
        self.stop_stream();
        self.stream_buffer.clear();
    }

    /// Start a primary operation, superseding the running one.
    pub fn begin_stream(&mut self, _mode: &str, _language: &str) -> Operation {
        self.stop_stream();
        self.stream_buffer.clear();
        self.is_streaming = true;
        self.primary.start()
    }

    /// End the primary operation without a result. Returns whether one was
    /// running.
    pub fn stop_stream(&mut self) -> bool {
        self.is_streaming = false;
        self.is_done = false;
        self.chain_progress = None;
        self.primary.stop()
    }

    pub fn push_chunk(&mut self, chunk: &str) {
        self.stream_buffer.push_str(chunk);
    }

    pub fn finish_stream(&mut self, full_text: &str, entry_id: Option<i64>) {
        self.stop_stream();
        self.last_result = full_text.to_string();
        self.last_entry_id = entry_id;
        self.is_done = true;
    }

    pub fn fail_stream(&mut self, _message: &str) {
        self.stop_stream();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_is_sensible() {
        let s = AppState::new();
        assert!(!s.is_streaming);
        assert!(!s.is_done);
        assert!(s.stream_buffer.is_empty());
    }

    #[test]
    fn reset_session_clears_per_capture_fields_only() {
        let mut s = AppState::new();
        s.selected_text = "hello".into();
        s.stream_buffer = "partial".into();
        s.is_streaming = true;
        s.last_entry_id = Some(42);
        s.focus_target = Some(FocusSnapshot { window: 123 });

        s.reset_session();

        // Per-session fields cleared
        assert!(s.selected_text.is_empty());
        assert!(s.stream_buffer.is_empty());
        assert!(!s.is_streaming);
        assert_eq!(s.last_entry_id, None);
        // Focus target preserved
        assert!(s.focus_target.is_some());
    }

    #[test]
    fn begin_stream_sets_flags() {
        let mut s = AppState::new();
        s.stream_buffer = "leftover".into();

        s.begin_stream("rewrite", "en");

        assert!(s.is_streaming);
        assert!(!s.is_done);
        assert!(s.stream_buffer.is_empty());
    }

    #[test]
    fn push_chunk_appends() {
        let mut s = AppState::new();
        s.push_chunk("Hel");
        s.push_chunk("lo");
        assert_eq!(s.stream_buffer, "Hello");
    }

    #[test]
    fn finish_stream_latches_result() {
        let mut s = AppState::new();
        s.begin_stream("rewrite", "en");
        s.push_chunk("Hello world");
        s.finish_stream("Hello world", Some(7));
        assert!(!s.is_streaming);
        assert!(s.is_done);
        assert_eq!(s.last_result, "Hello world");
        assert_eq!(s.last_entry_id, Some(7));
    }

    #[test]
    fn fail_stream_clears_stream_flags() {
        let mut s = AppState::new();
        s.begin_stream("rewrite", "en");
        s.fail_stream("network down");
        assert!(!s.is_streaming);
        assert!(!s.is_done);
    }

    #[tokio::test]
    async fn starting_an_operation_stops_the_previous_one_for_good() {
        let mut slot = OperationSlot::default();
        let a = slot.start();
        assert!(slot.is_current(&a));
        let b = slot.start();
        a.stopped().await;
        assert!(!slot.is_current(&a) && slot.is_current(&b));

        assert!(slot.stop());
        b.stopped().await;
        assert!(!slot.stop(), "nothing left to stop");
        assert!(!slot.is_current(&a) && !slot.is_current(&b));
    }
}
