//! Decides when the floating pencil is there, and where.
//!
//! A worker thread asks UI Automation about the focused control and posts
//! `PencilCmd`s onto the Slint event loop. Running UIA calls in a dedicated
//! worker avoids:
//! - COM apartment pitfalls inside the WinEvent hook callback
//! - Re-entrancy when UIA internally posts its own events
//! - Blocking the tokio worker pool on synchronous COM calls
//!
//! While the pencil is hidden, the worker looks at the focused control only after
//! the user has done something, because nothing is selected without that. It
//! learns of it in two ways:
//! - `platform::caret` has events for the focus, for selections and more. They
//!   make the pencil immediate, but many apps send none for a selection.
//! - So the worker asks every [`ASK`] for the time of the last input, which is a
//!   call that touches no other app. Nobody at the computer: every [`ASK_IDLE`].
//!
//! While the pencil is visible, the worker looks every [`INTERVAL`]. No event
//! tells reliably that the selected text has scrolled away or that its window
//! has moved, and an app that hangs or crashes tells nothing at all. The pencil
//! must never stay behind on the screen.
//!
//! [`Watch`] has these rules.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::platform::caret::{self, CaretHookService, FocusEvent};
use crate::platform::selection::{self, CaretQuery, FocusedControl};
use crate::platform::{focus, window as native_window};
use crate::ui::{pencil_window, PencilWindow};

/// Time between two looks while the pencil is visible, and the shortest one
/// between two events that are not about the focus. Clearing a selection feels
/// instantaneous at this rate, and an app that reports every typed letter does
/// not cause more work than that.
const INTERVAL: Duration = Duration::from_millis(120);
/// Time between two questions for the last input while the pencil is hidden.
const ASK: Duration = Duration::from_millis(250);
/// The same after [`IDLE_AFTER`] without input or event.
const ASK_IDLE: Duration = Duration::from_secs(2);
const IDLE_AFTER: Duration = Duration::from_secs(10);
/// Looks after the last input or event, [`ASK`] apart, so for nearly a second. An
/// app may show its selection late, as after "Select All" in a long document.
/// While input goes on, there is still only one look for every question.
const LOOKS: u8 = 4;

// Have we applied native styles to the pencil window yet? Styles must be applied
// AFTER the event loop creates the native window (i.e., after the first
// `show()`). We do it once on the Slint thread.
thread_local! {
    static STYLES_APPLIED: Cell<bool> = const { Cell::new(false) };
}

/// Command posted to the Slint thread to update the pencil window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PencilCmd {
    ShowAt { x: i32, y: i32 },
    Hide,
}

/// Horizontal offset from the selection's right edge to the pencil's left
/// edge, in physical pixels. Kept small so the pencil tracks close to the
/// caret and doesn't visually disconnect from the selection.
const CARET_EDGE_OFFSET_X: i32 = 8;

/// Nominal pencil window height in physical pixels (matches `pencil.slint`
/// at 1.0 DPI — not DPI-aware, but good enough for rough vertical centering
/// against the caret rect).
const PENCIL_HEIGHT_PX: i32 = 32;

/// When to wake up, and whether to look at the focused control then. Without
/// threads, a clock or a system.
struct Watch {
    next: Instant,
    last_look: Option<Instant>,
    /// Looks to do in any case. Every sign of the user makes it [`LOOKS`].
    owed: u8,
    is_visible: bool,
    /// See [`caret::last_input`]. Only another value means something.
    input: Option<u32>,
    /// When there was input or an event, as far as this knows.
    last_sign: Instant,
}

impl Watch {
    /// Something may be selected already.
    fn new(now: Instant) -> Self {
        Self {
            next: now,
            last_look: None,
            owed: LOOKS,
            is_visible: false,
            input: None,
            last_sign: now,
        }
    }

    fn on_sign(&mut self, now: Instant) {
        self.owed = LOOKS;
        self.last_sign = now;
    }

    fn on_event(&mut self, event: FocusEvent, now: Instant) {
        self.on_sign(now);
        let at = match event {
            // The pencil may be at a place that is over now.
            FocusEvent::FocusChanged => now,
            FocusEvent::SelectionChanged => {
                self.last_look.map_or(now, |last| now.max(last + INTERVAL))
            }
        };
        self.next = self.next.min(at);
    }

    /// It is time for `next`. Returns whether to look; call `on_look` after that.
    fn on_wake(&mut self, now: Instant, input: Option<u32>) -> bool {
        // If it is not known, there may have been some.
        if input.is_none() || input != self.input {
            self.input = input;
            self.on_sign(now);
        }
        let looks = self.is_visible || self.owed > 0;
        if !looks {
            self.next = now + self.pause(now);
        }
        looks
    }

    fn on_look(&mut self, now: Instant, is_visible: bool) {
        self.last_look = Some(now);
        self.is_visible = is_visible;
        self.next = now
            + if is_visible {
                INTERVAL
            } else {
                self.owed = self.owed.saturating_sub(1);
                self.pause(now)
            };
    }

    /// Until the next question while the pencil is hidden.
    fn pause(&self, now: Instant) -> Duration {
        let is_idle = now.duration_since(self.last_sign) >= IDLE_AFTER;
        if is_idle && self.owed == 0 {
            ASK_IDLE
        } else {
            ASK
        }
    }
}

/// What the worker asks, or a fake.
trait Desktop {
    /// See [`caret::last_input`].
    fn last_input(&mut self) -> Option<u32>;
    /// Whether the focus is in a window of Quill.
    fn is_quill_in_front(&mut self) -> bool;
    /// Ask UI Automation, and with it the app that has the focus.
    fn look(&mut self) -> Option<CaretQuery>;
}

/// Follow the user until `stop` is set and one more event comes. `post`
/// returns whether the command will be carried out.
fn run(
    events: &Receiver<FocusEvent>,
    stop: &AtomicBool,
    desktop: &mut impl Desktop,
    mut post: impl FnMut(PencilCmd) -> bool,
) {
    let mut watch = Watch::new(Instant::now());
    // The last command, so that only a change crosses the thread boundary.
    let mut last_cmd: Option<PencilCmd> = None;
    loop {
        let left = watch.next.saturating_duration_since(Instant::now());
        let event = events.recv_timeout(left);
        if stop.load(Ordering::Acquire) || event == Err(RecvTimeoutError::Disconnected) {
            return;
        }
        // One change often comes as several events.
        for event in event.into_iter().chain(events.try_iter()) {
            watch.on_event(event, Instant::now());
        }
        let now = Instant::now();
        // Read before the look: what comes during it is new for the next one.
        if watch.next > now || !watch.on_wake(now, desktop.last_input()) {
            continue;
        }

        let cmd = if desktop.is_quill_in_front() {
            // Quill's own text fields get no pencil. Asking them would also need
            // the main thread, which waits for this one when Quill quits.
            Some(PencilCmd::Hide)
        } else {
            // `None`: the accessibility service is unavailable, so leave the
            // pencil as it is.
            desktop.look().and_then(query_pencil_state)
        };
        if let Some(cmd) = cmd.filter(|cmd| last_cmd != Some(*cmd)) {
            // What was not posted is tried again: a pencil that should be hidden
            // still counts as visible then.
            if post(cmd) {
                last_cmd = Some(cmd);
            }
        }
        let is_visible = matches!(last_cmd, Some(PencilCmd::ShowAt { .. }));
        watch.on_look(Instant::now(), is_visible);
    }
}

/// Handle to the background worker thread. Dropping it ends the thread.
pub struct PencilController {
    /// Wakes the worker up to end it.
    events: Sender<FocusEvent>,
    stop_flag: Arc<AtomicBool>,
    counts: Arc<Counts>,
    thread: Option<thread::JoinHandle<()>>,
    _hook: Option<CaretHookService>,
}

/// What the worker has done so far, for the smoke tests.
#[derive(Default)]
struct Counts {
    wake_ups: AtomicU64,
    looks: AtomicU64,
}

struct System(Arc<Counts>);

impl Desktop for System {
    fn last_input(&mut self) -> Option<u32> {
        self.0.wake_ups.fetch_add(1, Ordering::Relaxed);
        caret::last_input()
    }

    fn is_quill_in_front(&mut self) -> bool {
        focus::is_quill_in_front()
    }

    fn look(&mut self) -> Option<CaretQuery> {
        self.0.looks.fetch_add(1, Ordering::Relaxed);
        selection::editable_caret_or_element_bounds()
    }
}

impl PencilController {
    /// Let the pencil follow the selections of the user. Call this on the Slint
    /// thread. `Ok(None)`: this system does not tell about them, so the pencil
    /// never appears, and nothing runs for it.
    pub fn start(window: &PencilWindow) -> Result<Option<Self>> {
        let weak = window.as_weak();
        let controller = Self::start_with(true, move |cmd| {
            let weak = weak.clone();
            slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply_cmd(&window, cmd);
                }
            })
            .is_ok()
        })?;
        if controller.is_some() {
            pencil_window::follow_pointer(window);
        }
        Ok(controller)
    }

    /// The same, with something else than a window that carries out the
    /// commands. `post` returns whether it will. Without `has_events`, every app
    /// is one that sends none.
    pub fn start_with(
        has_events: bool,
        post: impl FnMut(PencilCmd) -> bool + Send + 'static,
    ) -> Result<Option<Self>> {
        let (events, received) = mpsc::channel();
        let Some(hook) = CaretHookService::start(events.clone())? else {
            return Ok(None);
        };
        let stop_flag = Arc::new(AtomicBool::new(false));
        let counts = Arc::new(Counts::default());
        let (stop, mut system) = (Arc::clone(&stop_flag), System(Arc::clone(&counts)));
        let thread = thread::Builder::new()
            .name("quill-pencil-uia".into())
            .spawn(move || run(&received, &stop, &mut system, post))
            .context("spawn pencil UIA worker thread")?;
        Ok(Some(Self {
            events,
            stop_flag,
            counts,
            thread: Some(thread),
            _hook: has_events.then_some(hook),
        }))
    }

    /// How often the worker has woken up so far, and how often it has asked UI
    /// Automation.
    #[allow(dead_code)] // only the smoke tests use it
    pub fn counts(&self) -> (u64, u64) {
        let read = |count: &AtomicU64| count.load(Ordering::Relaxed);
        (read(&self.counts.wake_ups), read(&self.counts.looks))
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        // Any event will do. Without a receiver, the thread has ended already.
        let _ = self.events.send(FocusEvent::SelectionChanged);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PencilController {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Translate the state of the focused control into a pencil command.
///
/// Option B semantics: the pencil is visible ONLY when the focused control
/// is an editable text control AND the user has a non-empty selection
/// (`has_selection`, so `rect` is that of the selection).
fn query_pencil_state(query: CaretQuery) -> Option<PencilCmd> {
    match query {
        Ok(Some(FocusedControl {
            rect,
            editable: true,
            has_selection: true,
        })) => {
            // Editable + non-empty selection → anchor next to the caret.
            let caret_height = (rect.bottom - rect.top).max(1);
            let vertical_offset = (PENCIL_HEIGHT_PX - caret_height) / 2;
            let x = rect.right + CARET_EDGE_OFFSET_X;
            let y = rect.top - vertical_offset.max(0);
            tracing::debug!(
                left = rect.left,
                top = rect.top,
                right = rect.right,
                bottom = rect.bottom,
                x,
                y,
                "pencil: show at caret"
            );
            Some(PencilCmd::ShowAt { x, y })
        }
        Ok(Some(_)) => {
            // The user deselected the text, or the focus moved to a control
            // that takes no text.
            Some(PencilCmd::Hide)
        }
        Ok(None) => {
            // No focused element at all.
            Some(PencilCmd::Hide)
        }
        Err(e) => {
            tracing::debug!("the focused control is not known: {e:#}");
            Some(PencilCmd::Hide)
        }
    }
}

fn apply_cmd(window: &PencilWindow, cmd: PencilCmd) {
    match cmd {
        PencilCmd::ShowAt { x, y } => {
            // Materialise the native window first. Slint's winit backend creates
            // the window lazily on the first `show()` call. Before that,
            // `Window::set_position()` is a silent no-op — which is why
            // positioning then showing (the old order) left the pencil at
            // Windows' default cascade position on the first ever focus event.
            let _ = window.show();

            // Now that the native window exists, apply its styles (layered,
            // tool window, no-activate, click-through). Latched so we only
            // do it once per process.
            STYLES_APPLIED.with(|applied| {
                if !applied.get() {
                    let styled = native_window::set_pencil_styles(window.window(), true);
                    applied.set(styled.is_ok());
                }
            });

            // Position AFTER show() — only works once the winit window exists.
            pencil_window::set_position(window, x, y);

            tracing::debug!(x, y, "pencil ShowAt: positioned after show()");

            window.set_is_visible(true);
            window.invoke_watch_pointer(true);
        }
        PencilCmd::Hide => {
            window.set_is_visible(false);
            window.invoke_watch_pointer(false);
            // Keep the native window visible so the fade-out animation runs;
            // opacity: 0.0 makes it visually absent while the native window
            // stays alive. It takes no clicks meanwhile.
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::platform::traits::ScreenRect;
    use crate::ui::headless;

    const SHOWN: PencilCmd = PencilCmd::ShowAt { x: 308, y: 194 };

    fn control(editable: bool, has_selection: bool) -> FocusedControl {
        let rect = ScreenRect {
            left: 100,
            top: 200,
            right: 300,
            bottom: 220,
        };
        FocusedControl {
            rect,
            editable,
            has_selection,
        }
    }

    fn state(editable: bool, has_selection: bool) -> Option<PencilCmd> {
        query_pencil_state(Ok(Some(control(editable, has_selection))))
    }

    #[test]
    fn the_pencil_shows_only_next_to_selected_text_that_can_be_edited() {
        // 8 px right of the selection, centred on its line.
        assert_eq!(state(true, true), Some(SHOWN));
        assert_eq!(state(true, false), Some(PencilCmd::Hide));
        assert_eq!(state(false, true), Some(PencilCmd::Hide));
        assert_eq!(state(false, false), Some(PencilCmd::Hide));
        assert_eq!(query_pencil_state(Ok(None)), Some(PencilCmd::Hide));
        let failed = Err(anyhow::anyhow!("no answer"));
        assert_eq!(query_pencil_state(failed), Some(PencilCmd::Hide));
    }

    // ── When to look ────────────────────────────────────────────────────────

    /// A clock and a user, both fake.
    struct Fake {
        watch: Watch,
        now: Instant,
        input: u32,
        wake_ups: u32,
        looks: u32,
        is_visible: bool,
    }

    impl Fake {
        fn new() -> Self {
            let now = Instant::now();
            Self {
                watch: Watch::new(now),
                now,
                input: 7,
                wake_ups: 0,
                looks: 0,
                is_visible: false,
            }
        }

        /// Let `time` pass. Returns the wake-ups and the looks in it.
        fn wait(&mut self, time: Duration) -> (u32, u32) {
            let before = (self.wake_ups, self.looks);
            let end = self.now + time;
            while self.watch.next < end {
                self.now = self.now.max(self.watch.next);
                self.wake_ups += 1;
                if self.watch.on_wake(self.now, Some(self.input)) {
                    self.looks += 1;
                    self.watch.on_look(self.now, self.is_visible);
                }
                assert!(self.watch.next > self.now, "it would never sleep");
            }
            self.now = end;
            (self.wake_ups - before.0, self.looks - before.1)
        }

        /// Nothing has happened for so long that it asks rarely.
        fn idle() -> Self {
            let mut fake = Self::new();
            fake.wait(IDLE_AFTER * 2);
            fake
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn without_input_it_never_looks_and_soon_asks_rarely() {
        let mut fake = Fake::new();
        assert_eq!(
            fake.wait(SECOND),
            (4, 4),
            "something may be selected already"
        );
        assert_eq!(fake.wait(8 * SECOND), (32, 0));
        fake.wait(2 * SECOND);
        assert_eq!(fake.wait(60 * SECOND), (30, 0));
    }

    #[test]
    fn it_looks_for_a_second_after_an_input_and_then_asks_often_again() {
        let mut fake = Fake::idle();
        fake.input += 1;
        let (_, looks) = fake.wait(ASK_IDLE + SECOND);
        assert_eq!(looks, 4);
        assert_eq!(fake.wait(SECOND), (4, 0));
        fake.input += 1;
        for n in 0..4 {
            assert_eq!(fake.wait(ASK).1, 1, "{n}: one every {ASK:?}");
        }
        assert_eq!(fake.wait(SECOND).1, 0);
    }

    #[test]
    fn the_time_of_the_input_may_start_again_at_zero() {
        let mut fake = Fake::new();
        fake.input = u32::MAX;
        fake.wait(SECOND);
        assert_eq!(fake.wait(SECOND).1, 0);
        fake.input = 0;
        assert_eq!(fake.wait(SECOND).1, 4);
        assert_eq!(fake.wait(SECOND).1, 0);
    }

    #[test]
    fn an_unknown_time_of_the_input_counts_as_input() {
        let now = Instant::now();
        let mut watch = Watch::new(now);
        for n in 0..100 {
            let now = now + ASK * n;
            assert!(watch.on_wake(now, None));
            watch.on_look(now, false);
            assert_eq!(watch.next, now + ASK);
        }
    }

    #[test]
    fn typing_causes_no_more_looks_than_questions() {
        let mut fake = Fake::new();
        fake.wait(SECOND);
        let mut all = (0, 0);
        for _ in 0..100 {
            fake.input += 1;
            let (wake_ups, looks) = fake.wait(SECOND / 10);
            all = (all.0 + wake_ups, all.1 + looks);
        }
        assert_eq!(all, (40, 40), "in ten seconds");
    }

    #[test]
    fn an_event_ends_the_long_wait_at_once() {
        for event in [FocusEvent::FocusChanged, FocusEvent::SelectionChanged] {
            let mut fake = Fake::idle();
            fake.watch.on_event(event, fake.now);
            assert_eq!(fake.watch.next, fake.now, "{event:?}");
            assert_eq!(fake.wait(SECOND), (4, 4), "{event:?}");
            assert_eq!(fake.wait(SECOND), (4, 0), "{event:?}");
        }
    }

    #[test]
    fn an_app_that_tells_every_letter_is_not_asked_more_often_than_before() {
        let mut fake = Fake::new();
        fake.wait(SECOND);
        let mut looks = 0;
        for _ in 0..1000 {
            fake.input += 1;
            fake.watch.on_event(FocusEvent::SelectionChanged, fake.now);
            looks += fake.wait(Duration::from_millis(10)).1;
        }
        assert!((80..=84).contains(&looks), "{looks} looks in ten seconds");
        // But a new focus is followed at once.
        fake.watch.on_event(FocusEvent::FocusChanged, fake.now);
        assert_eq!(fake.watch.next, fake.now);
    }

    #[test]
    fn a_visible_pencil_is_checked_until_it_is_hidden() {
        let mut fake = Fake::idle();
        fake.is_visible = true;
        fake.input += 1;
        fake.wait(ASK_IDLE);
        // Nobody touches the computer, and the app may end any time.
        for _ in 0..10 {
            let (wake_ups, looks) = fake.wait(12 * SECOND);
            assert_eq!((wake_ups, looks), (100, 100));
        }
        fake.is_visible = false;
        fake.wait(SECOND);
        assert_eq!(fake.wait(20 * SECOND), (10, 0));
    }

    // ── The worker around it ────────────────────────────────────────────────

    /// A desktop whose focused control the test changes.
    #[derive(Clone)]
    struct Changing {
        focused: Arc<Mutex<FocusedControl>>,
        input: Arc<AtomicU64>,
        is_quill_in_front: Arc<AtomicBool>,
        looks: Arc<AtomicU64>,
    }

    impl Desktop for Changing {
        fn last_input(&mut self) -> Option<u32> {
            Some(self.input.load(Ordering::Relaxed) as u32)
        }

        fn is_quill_in_front(&mut self) -> bool {
            self.is_quill_in_front.load(Ordering::Relaxed)
        }

        fn look(&mut self) -> Option<CaretQuery> {
            self.looks.fetch_add(1, Ordering::Relaxed);
            Some(Ok(Some(*self.focused.lock().unwrap())))
        }
    }

    struct Worker {
        desktop: Changing,
        events: Sender<FocusEvent>,
        stop: Arc<AtomicBool>,
        cmds: Receiver<PencilCmd>,
        thread: thread::JoinHandle<()>,
    }

    impl Worker {
        /// Hiding fails as often as `failures` says.
        fn start(mut failures: u32) -> Self {
            let desktop = Changing {
                focused: Arc::new(Mutex::new(control(true, false))),
                input: Arc::default(),
                is_quill_in_front: Arc::default(),
                looks: Arc::default(),
            };
            let (events, received) = mpsc::channel();
            let (tx, cmds) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let (mut seen, stopped) = (desktop.clone(), Arc::clone(&stop));
            let thread = thread::spawn(move || {
                run(&received, &stopped, &mut seen, |cmd| {
                    if cmd == PencilCmd::Hide && failures > 0 {
                        failures -= 1;
                        return false;
                    }
                    tx.send(cmd).is_ok()
                });
            });
            Self {
                desktop,
                events,
                stop,
                cmds,
                thread,
            }
        }

        fn focus(&self, focused: FocusedControl) {
            *self.desktop.focused.lock().unwrap() = focused;
        }

        /// The user does something, and the app sends no event.
        fn input(&self) {
            self.desktop.input.fetch_add(1, Ordering::Relaxed);
        }

        fn next(&self) -> PencilCmd {
            let limit = Duration::from_secs(10);
            self.cmds.recv_timeout(limit).expect("a command")
        }

        /// The number of looks, once there are no more of them.
        fn looks_at_rest(&self) -> u64 {
            let looks = || self.desktop.looks.load(Ordering::Relaxed);
            // More than enough for the last look.
            thread::sleep(ASK * 8);
            let before = looks();
            thread::sleep(ASK * 4);
            assert_eq!(looks(), before, "it looks while nothing happens");
            before
        }

        fn end(self) {
            self.stop.store(true, Ordering::Release);
            self.events.send(FocusEvent::SelectionChanged).unwrap();
            self.thread.join().unwrap();
        }
    }

    #[test]
    fn a_selection_without_an_event_is_seen_and_its_end_is_never_missed() {
        let worker = Worker::start(0);
        assert_eq!(worker.next(), PencilCmd::Hide);
        assert_eq!(worker.looks_at_rest(), 4);

        worker.focus(control(true, true));
        worker.input();
        assert_eq!(worker.next(), SHOWN);
        // The app has ended, without input or an event.
        worker.focus(control(false, false));
        assert_eq!(worker.next(), PencilCmd::Hide);
        worker.looks_at_rest();
        assert!(worker.cmds.try_recv().is_err(), "each change once");
        worker.end();
    }

    #[test]
    fn the_visible_pencil_follows_text_that_scrolls() {
        let worker = Worker::start(0);
        assert_eq!(worker.next(), PencilCmd::Hide);
        let mut selected = control(true, true);
        worker.focus(selected);
        worker.events.send(FocusEvent::FocusChanged).unwrap();
        assert_eq!(worker.next(), SHOWN);
        selected.rect.top += 50;
        selected.rect.bottom += 50;
        worker.focus(selected);
        assert_eq!(worker.next(), PencilCmd::ShowAt { x: 308, y: 244 });
        worker.end();
    }

    #[test]
    fn quills_own_windows_get_no_pencil_and_are_never_asked() {
        let worker = Worker::start(0);
        worker.focus(control(true, true));
        worker.input();
        while worker.next() != SHOWN {}
        worker
            .desktop
            .is_quill_in_front
            .store(true, Ordering::Relaxed);
        assert_eq!(worker.next(), PencilCmd::Hide);
        let looks = worker.looks_at_rest();
        worker.input();
        worker.events.send(FocusEvent::FocusChanged).unwrap();
        assert_eq!(worker.looks_at_rest(), looks);
        assert!(worker.cmds.try_recv().is_err());
        worker.end();
    }

    #[test]
    fn a_hide_that_was_not_posted_is_tried_again() {
        let worker = Worker::start(3);
        worker.focus(control(true, true));
        worker.events.send(FocusEvent::FocusChanged).unwrap();
        assert_eq!(worker.next(), SHOWN);
        worker.focus(control(true, false));
        assert_eq!(worker.next(), PencilCmd::Hide);
        worker.looks_at_rest();
        worker.end();
    }

    #[test]
    fn a_pencil_that_goes_leaves_nothing_running() {
        headless::init();
        let window = pencil_window::build().unwrap();
        pencil_window::follow_pointer(&window);
        apply_cmd(&window, SHOWN);
        assert!(window.get_is_visible());
        headless::wait(Duration::from_secs(1));
        assert!(headless::is_busy(), "it looks at the pointer");
        apply_cmd(&window, PencilCmd::Hide);
        assert!(!window.get_is_visible());
        // The time to fade.
        headless::wait(Duration::from_secs(1));
        assert!(!headless::is_busy());
    }
}
