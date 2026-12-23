//! Decides which UI-thread work each `UiEvent` turns into.
//!
//! Every event becomes one piece of work, in order, except `StreamChunk`:
//! chunks arrive far more often than the screen refreshes, so they are merged
//! into at most one text update per [`FRAME`], with at most one live update
//! waiting on the UI thread. An update copies the text when it is applied, not
//! when it is queued, so a slow UI thread always catches up in one step.
//!
//! The text is collected here from the chunks rather than read from `AppState`,
//! which may already hold a later stream than the event being shown.
//!
//! There is no periodic timer: without unseen text the pump only waits for the
//! next event.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::SharedString;
use tokio::sync::{mpsc, Notify};

use crate::state::UiEvent;

/// Shortest time between two updates of the streamed text.
const FRAME: Duration = Duration::from_millis(16);

/// Work for the UI thread. It must run in the order it was posted.
pub(super) enum Work {
    Event(UiEvent),
    Text(TextUpdate),
}

/// Forward `rx` to `post` until the channel closes.
pub(super) async fn run(mut rx: mpsc::UnboundedReceiver<UiEvent>, mut post: impl FnMut(Work)) {
    let shared = Arc::new(Shared::default());
    let update = |stream: u64| {
        Work::Text(TextUpdate {
            shared: Arc::clone(&shared),
            stream,
        })
    };
    loop {
        let next = shared.pacer.lock().unwrap().poll(Instant::now());
        let deadline = match next {
            Next::Post(stream) => {
                post(update(stream));
                None
            }
            Next::WaitUntil(at) => Some(at),
            Next::Idle => None,
        };
        tokio::select! {
            biased;
            event = rx.recv() => match event {
                Some(UiEvent::StreamChunk { text }) => shared.pacer.lock().unwrap().push(&text),
                Some(event) => {
                    let flush = shared.pacer.lock().unwrap().before(&event);
                    if let Some(stream) = flush {
                        post(update(stream));
                    }
                    post(Work::Event(event));
                }
                None => return,
            },
            _ = shared.applied.notified() => {}
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now).into()),
                if deadline.is_some() => {}
        }
    }
}

#[derive(Default)]
struct Shared {
    pacer: Mutex<Pacer>,
    /// Wakes the pump after an update, in case more text arrived meanwhile.
    applied: Notify,
}

/// A queued request to show the current text of one stream.
pub(super) struct TextUpdate {
    shared: Arc<Shared>,
    stream: u64,
}

impl TextUpdate {
    /// The text to show now, or `None` if a later event has replaced it.
    pub(super) fn take(self) -> Option<SharedString> {
        let text = self
            .shared
            .pacer
            .lock()
            .unwrap()
            .apply(self.stream, Instant::now());
        self.shared.applied.notify_one();
        text
    }
}

#[derive(Debug, PartialEq)]
enum Next {
    /// Nothing to show, or an update is already queued.
    Idle,
    WaitUntil(Instant),
    /// Queue an update for this stream.
    Post(u64),
}

/// The merging rules, without threads, windows or a clock.
#[derive(Default)]
struct Pacer {
    /// Identifies the stream `text` belongs to; updates queued for an earlier
    /// one do nothing.
    stream: u64,
    /// Chunks are accepted only between `StreamStart` and the stream's end.
    open: bool,
    text: String,
    /// `text` holds chunks no applied update has shown.
    unseen: bool,
    /// An update for this stream is waiting on the UI thread.
    queued: bool,
    /// When the next update may be shown. `None` before a stream's first one.
    next_frame: Option<Instant>,
}

impl Pacer {
    fn push(&mut self, chunk: &str) {
        if self.open {
            self.text.push_str(chunk);
            self.unseen = true;
        }
    }

    fn poll(&mut self, now: Instant) -> Next {
        if !self.unseen || self.queued {
            return Next::Idle;
        }
        match self.next_frame {
            Some(at) if now < at => Next::WaitUntil(at),
            _ => {
                self.queued = true;
                Next::Post(self.stream)
            }
        }
    }

    /// Call before posting any event other than a chunk. Returns the stream to
    /// queue an update for first, if its text would otherwise appear too late.
    fn before(&mut self, event: &UiEvent) -> Option<u64> {
        match event {
            // These replace the shown text, so nothing older may follow them.
            UiEvent::StreamStart { .. }
            | UiEvent::StreamDone { .. }
            | UiEvent::StreamCancelled
            | UiEvent::ShowOverlay { .. }
            | UiEvent::DismissOverlay => {
                *self = Self {
                    stream: self.stream + 1,
                    open: matches!(event, UiEvent::StreamStart { .. }),
                    ..Self::default()
                };
                None
            }
            // Everything else leaves the text up, so it must be complete.
            _ => {
                if let UiEvent::StreamError { .. } = event {
                    self.open = false;
                }
                let flush = self.unseen && !self.queued;
                self.queued |= flush;
                flush.then_some(self.stream)
            }
        }
    }

    /// An update for `stream` runs on the UI thread. Returns the text to show.
    fn apply(&mut self, stream: u64, now: Instant) -> Option<SharedString> {
        if stream != self.stream {
            return None;
        }
        self.queued = false;
        self.unseen = false;
        self.next_frame = Some(now + FRAME);
        Some(self.text.as_str().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start() -> UiEvent {
        UiEvent::StreamStart {
            mode: "rewrite".into(),
            language: "auto".into(),
            in_workspace: false,
        }
    }
    fn chunk(text: &str) -> UiEvent {
        UiEvent::StreamChunk { text: text.into() }
    }
    fn done(text: &str) -> UiEvent {
        UiEvent::StreamDone {
            full_text: text.into(),
            entry_id: None,
        }
    }
    fn failed() -> UiEvent {
        UiEvent::StreamError {
            message: "boom".into(),
        }
    }
    fn show_overlay() -> UiEvent {
        UiEvent::ShowOverlay {
            text: String::new(),
            context: Default::default(),
            suggestion: None,
            anchor_rect: None,
        }
    }
    fn toast() -> UiEvent {
        UiEvent::Error {
            message: "note".into(),
        }
    }

    fn streaming() -> Pacer {
        let mut p = Pacer::default();
        assert_eq!(p.before(&start()), None);
        p
    }
    fn posted(p: &mut Pacer, now: Instant) -> u64 {
        match p.poll(now) {
            Next::Post(stream) => stream,
            other => panic!("expected a post, got {other:?}"),
        }
    }
    fn shown(p: &mut Pacer, stream: u64, now: Instant) -> Option<String> {
        p.apply(stream, now).map(|s| s.to_string())
    }

    #[test]
    fn first_chunk_is_immediate_and_the_next_waits_one_frame() {
        let t0 = Instant::now();
        let mut p = streaming();
        p.push("a");
        let id = posted(&mut p, t0);
        assert_eq!(shown(&mut p, id, t0).as_deref(), Some("a"));

        p.push("b");
        assert_eq!(p.poll(t0), Next::WaitUntil(t0 + FRAME));
        p.push("c");
        let id = posted(&mut p, t0 + FRAME);
        assert_eq!(shown(&mut p, id, t0 + FRAME).as_deref(), Some("abc"));
        assert_eq!(p.poll(t0 + FRAME * 9), Next::Idle, "no work left when idle");
    }

    #[test]
    fn a_new_stream_shows_its_first_chunk_without_waiting() {
        let t0 = Instant::now();
        let mut p = streaming();
        p.push("old");
        let id = posted(&mut p, t0);
        shown(&mut p, id, t0);

        p.before(&start());
        p.push("new");
        let id = posted(&mut p, t0);
        assert_eq!(shown(&mut p, id, t0).as_deref(), Some("new"));
    }

    #[test]
    fn a_slow_ui_has_one_update_queued_and_gets_the_latest_text() {
        let t0 = Instant::now();
        let mut p = streaming();
        p.push("a");
        let id = posted(&mut p, t0);
        for n in 1..100 {
            p.push("b");
            assert_eq!(p.poll(t0 + FRAME * n), Next::Idle);
        }
        let late = t0 + FRAME * 100;
        assert_eq!(
            shown(&mut p, id, late),
            Some(format!("a{}", "b".repeat(99)))
        );
        assert_eq!(p.poll(late + FRAME), Next::Idle, "everything was shown");
    }

    #[test]
    fn unseen_text_is_shown_before_events_that_keep_it() {
        for event in [failed(), toast()] {
            let t0 = Instant::now();
            let mut p = streaming();
            p.push("a");
            let id = posted(&mut p, t0);
            shown(&mut p, id, t0);

            p.push("b");
            let id = p.before(&event).expect("flush first");
            assert_eq!(p.before(&event), None, "already queued");
            assert_eq!(shown(&mut p, id, t0).as_deref(), Some("ab"));
            assert_eq!(p.before(&event), None, "already shown");
        }
    }

    #[test]
    fn events_that_replace_the_text_void_a_queued_update() {
        for event in [
            start(),
            done("full"),
            show_overlay(),
            UiEvent::StreamCancelled,
            UiEvent::DismissOverlay,
        ] {
            let t0 = Instant::now();
            let mut p = streaming();
            p.push("old");
            let id = posted(&mut p, t0);
            p.push("er");
            assert_eq!(p.before(&event), None);
            assert_eq!(p.poll(t0 + FRAME), Next::Idle);
            assert_eq!(shown(&mut p, id, t0), None, "after {event:?}");
        }
    }

    #[test]
    fn a_voided_update_neither_shows_nor_loses_the_next_streams_text() {
        let t0 = Instant::now();
        let mut p = streaming();
        p.push("old");
        let old = posted(&mut p, t0);
        p.before(&start());
        p.push("new");
        let new = p.before(&failed()).expect("flush the new stream");

        assert_eq!(shown(&mut p, old, t0), None);
        assert_eq!(shown(&mut p, new, t0).as_deref(), Some("new"));
    }

    #[test]
    fn chunks_after_the_end_of_a_stream_are_ignored() {
        for event in [
            done("full"),
            failed(),
            show_overlay(),
            UiEvent::StreamCancelled,
            UiEvent::DismissOverlay,
        ] {
            let mut p = streaming();
            p.before(&event);
            p.push("late");
            assert_eq!(p.poll(Instant::now()), Next::Idle, "after {event:?}");
            assert_eq!(p.before(&toast()), None);
        }
    }

    // ── The loop around it ──────────────────────────────────────────────────

    /// Send `events`, close the channel and return the posted work.
    fn pump(events: Vec<UiEvent>, post: impl FnMut(Work)) {
        let (tx, rx) = mpsc::unbounded_channel();
        for event in events {
            tx.send(event).unwrap();
        }
        drop(tx);
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(run(rx, post));
    }

    #[test]
    fn a_burst_while_the_ui_is_busy_posts_one_update() {
        let mut events = vec![start()];
        events.extend((0..2000).map(|_| chunk("word ")));
        events.push(failed());
        let mut queue = Vec::new();
        pump(events, |work| queue.push(work));

        assert_eq!(queue.len(), 3, "start, one update, error");
        assert!(matches!(queue[0], Work::Event(UiEvent::StreamStart { .. })));
        assert!(matches!(queue[2], Work::Event(UiEvent::StreamError { .. })));
        let Work::Text(update) = queue.remove(1) else {
            panic!("expected the text update");
        };
        assert_eq!(update.take().unwrap().as_str(), "word ".repeat(2000));
    }

    #[test]
    fn a_fast_ui_ends_with_the_full_text_before_the_error() {
        let mut shown = String::new();
        let mut at_error = None;
        pump(
            vec![start(), chunk("a"), chunk("b"), chunk("c"), failed()],
            |work| match work {
                Work::Text(update) => shown = update.take().unwrap().to_string(),
                Work::Event(UiEvent::StreamError { .. }) => at_error = Some(shown.clone()),
                Work::Event(_) => {}
            },
        );
        assert_eq!(at_error.as_deref(), Some("abc"));
    }

    #[test]
    fn waiting_text_is_shown_without_another_event() {
        let (tx, rx) = mpsc::unbounded_channel();
        for event in [start(), chunk("a"), chunk("b")] {
            tx.send(event).unwrap();
        }
        // The sender closes only once everything is shown, so this ends only if
        // the pump wakes up by itself.
        let mut tx = Some(tx);
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(run(rx, |work| {
                if let Work::Text(update) = work {
                    if update.take().unwrap() == "ab" {
                        tx = None;
                    }
                }
            }));
        assert!(tx.is_none());
    }

    #[test]
    fn other_events_pass_through_in_order() {
        let mut seen = Vec::new();
        pump(
            vec![toast(), UiEvent::DismissWorkspace, UiEvent::StreamCancelled],
            |work| match work {
                Work::Event(event) => seen.push(format!("{event:?}")),
                Work::Text(_) => panic!("no text was streamed"),
            },
        );
        assert_eq!(
            seen,
            [
                format!("{:?}", toast()),
                "DismissWorkspace".into(),
                "StreamCancelled".into()
            ]
        );
    }
}
