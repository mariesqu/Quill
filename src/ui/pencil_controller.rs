//! Decides when the floating pencil is there, and where.
//!
//! A worker thread asks UI Automation about the focused control and posts
//! `PencilCmd`s onto the Slint event loop. Running UIA calls in a dedicated
//! worker avoids:
//! - COM apartment pitfalls inside the WinEvent hook callback
//! - Re-entrancy when UIA internally posts its own events
//! - Blocking the tokio worker pool on synchronous COM calls
//!
//! While the pencil is hidden, the worker sleeps until the system says that the
//! focus or a selection has changed: `platform::caret` has the events for every
//! app, and `platform::selection` the ones of the focused control. [`Watch`] has
//! the rules.
//!
//! While the pencil is visible, the worker also looks every [`INTERVAL`]. No
//! event tells reliably that the selected text has scrolled away or that its
//! window has moved, and an app that hangs or crashes tells nothing at all. The
//! pencil must never stay behind on the screen.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::platform::caret::{CaretHookService, FocusEvent};
use crate::platform::selection::{CaretQuery, FocusedControl, FocusedText};
use crate::platform::window as native_window;
use crate::ui::{pencil_window, PencilWindow};

/// Time between two looks, except after a change of the focus. Making or
/// clearing a selection feels instantaneous at this rate, and an app that
/// reports every typed letter does not cause more work than that.
const INTERVAL: Duration = Duration::from_millis(120);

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

/// When to look at the focused control, without threads or a clock.
struct Watch {
    /// `None`: not before the next event.
    next: Option<Instant>,
    last: Option<Instant>,
    /// Look once more after the next look. Some apps tell about a change a
    /// moment before it can be seen.
    looks_again: bool,
}

impl Watch {
    /// Something may be selected already.
    fn new(now: Instant) -> Self {
        Self {
            next: Some(now),
            last: None,
            looks_again: true,
        }
    }

    fn on_event(&mut self, event: FocusEvent, now: Instant) {
        let at = match event {
            // The pencil may be at a place that is over now.
            FocusEvent::FocusChanged => now,
            FocusEvent::SelectionChanged => self.last.map_or(now, |last| now.max(last + INTERVAL)),
        };
        self.next = Some(self.next.map_or(at, |next| next.min(at)));
        self.looks_again = true;
    }

    fn on_look(&mut self, now: Instant, is_visible: bool) {
        self.last = Some(now);
        let goes_on = is_visible || std::mem::take(&mut self.looks_again);
        self.next = goes_on.then(|| now + INTERVAL);
    }
}

/// The focused control, or a fake one. See [`FocusedText`].
trait Control {
    fn look(&mut self) -> Option<CaretQuery>;
    fn follow(&mut self);
}

impl Control for FocusedText {
    fn look(&mut self) -> Option<CaretQuery> {
        FocusedText::look(self)
    }

    fn follow(&mut self) {
        FocusedText::follow(self);
    }
}

/// Follow the `control` until `stop` is set and one more event comes. `post`
/// returns whether the command will be carried out.
fn run(
    events: &Receiver<FocusEvent>,
    stop: &AtomicBool,
    control: &mut impl Control,
    mut post: impl FnMut(PencilCmd) -> bool,
) {
    let mut watch = Watch::new(Instant::now());
    // The last command, so that only a change crosses the thread boundary.
    let mut last_cmd: Option<PencilCmd> = None;
    loop {
        let event = match watch.next {
            None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => events.recv_timeout(at.saturating_duration_since(Instant::now())),
        };
        if stop.load(Ordering::Acquire) || event == Err(RecvTimeoutError::Disconnected) {
            return;
        }
        // One change often comes as several events.
        for event in event.into_iter().chain(events.try_iter()) {
            watch.on_event(event, Instant::now());
        }
        if watch.next.is_some_and(|at| at > Instant::now()) {
            continue;
        }

        // `None`: the accessibility service is unavailable, so leave the pencil
        // as it is.
        let cmd = control.look().and_then(query_pencil_state);
        if let Some(cmd) = cmd.filter(|cmd| last_cmd != Some(*cmd)) {
            // What was not posted is tried again: a pencil that should be hidden
            // still counts as visible then.
            if post(cmd) {
                last_cmd = Some(cmd);
            }
        }
        let is_visible = matches!(last_cmd, Some(PencilCmd::ShowAt { .. }));
        watch.on_look(Instant::now(), is_visible);
        // Last, because an app may take its time to answer. A change before that
        // is seen by the second look.
        control.follow();
    }
}

/// Handle to the background worker thread. Dropping it ends the thread.
pub struct PencilController {
    /// Wakes the worker up to end it.
    events: Sender<FocusEvent>,
    stop_flag: Arc<AtomicBool>,
    looks: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
    _hook: CaretHookService,
}

/// Counts the looks, for the smoke tests.
struct Counted {
    control: FocusedText,
    looks: Arc<AtomicU64>,
}

impl Control for Counted {
    fn look(&mut self) -> Option<CaretQuery> {
        self.looks.fetch_add(1, Ordering::Relaxed);
        self.control.look()
    }

    fn follow(&mut self) {
        self.control.follow();
    }
}

impl PencilController {
    /// Let the pencil follow the selections of the user. Call this on the Slint
    /// thread. `Ok(None)`: this system does not tell about them, so the pencil
    /// never appears, and nothing runs for it.
    pub fn start(window: &PencilWindow) -> Result<Option<Self>> {
        let weak = window.as_weak();
        let controller = Self::start_with(move |cmd| {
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
    /// commands. `post` returns whether it will.
    pub fn start_with(
        post: impl FnMut(PencilCmd) -> bool + Send + 'static,
    ) -> Result<Option<Self>> {
        let (events, received) = mpsc::channel();
        let Some(hook) = CaretHookService::start(events.clone())? else {
            return Ok(None);
        };
        let stop_flag = Arc::new(AtomicBool::new(false));
        let looks = Arc::new(AtomicU64::new(0));
        let (stop, counter, for_control) =
            (Arc::clone(&stop_flag), Arc::clone(&looks), events.clone());
        let thread = thread::Builder::new()
            .name("quill-pencil-uia".into())
            .spawn(move || {
                // Made here, because COM belongs to a thread.
                let mut control = Counted {
                    control: FocusedText::new(for_control),
                    looks: counter,
                };
                run(&received, &stop, &mut control, post);
            })
            .context("spawn pencil UIA worker thread")?;
        Ok(Some(Self {
            events,
            stop_flag,
            looks,
            thread: Some(thread),
            _hook: hook,
        }))
    }

    /// How often the worker has asked UI Automation so far.
    #[allow(dead_code)] // only the smoke tests use it
    pub fn looks(&self) -> u64 {
        self.looks.load(Ordering::Relaxed)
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

    #[test]
    fn a_hidden_pencil_looks_twice_after_an_event_and_then_sleeps() {
        let t0 = Instant::now();
        let mut watch = Watch::new(t0);
        assert_eq!(watch.next, Some(t0), "something may be selected already");
        watch.on_look(t0, false);
        let second = t0 + INTERVAL;
        assert_eq!(watch.next, Some(second));
        watch.on_look(second, false);
        assert_eq!(watch.next, None);

        for event in [FocusEvent::FocusChanged, FocusEvent::SelectionChanged] {
            let later = t0 + INTERVAL * 100;
            watch.last = Some(t0);
            watch.on_event(event, later);
            assert_eq!(watch.next, Some(later), "at once after {event:?}");
            watch.on_look(later, false);
            assert_eq!(watch.next, Some(later + INTERVAL));
            watch.on_look(later + INTERVAL, false);
            assert_eq!(watch.next, None, "after {event:?}");
        }
    }

    #[test]
    fn a_visible_pencil_is_checked_until_it_is_hidden() {
        let t0 = Instant::now();
        let mut watch = Watch::new(t0);
        for n in 0..100 {
            let now = t0 + INTERVAL * n;
            watch.on_look(now, true);
            assert_eq!(watch.next, Some(now + INTERVAL));
        }
    }

    #[test]
    fn typing_causes_no_more_looks_than_the_interval_but_the_focus_is_followed_at_once() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut watch = Watch::new(t0);
        watch.on_look(t0, false);
        for n in 1..10 {
            watch.on_event(FocusEvent::SelectionChanged, t0 + ms(10 * n));
            assert_eq!(watch.next, Some(t0 + INTERVAL), "never put off either");
        }
        watch.on_event(FocusEvent::FocusChanged, t0 + ms(100));
        assert_eq!(watch.next, Some(t0 + ms(100)));
        watch.on_event(FocusEvent::SelectionChanged, t0 + ms(101));
        assert_eq!(watch.next, Some(t0 + ms(100)));
    }

    // ── The worker around it ────────────────────────────────────────────────

    /// A desktop whose focused control the test changes.
    #[derive(Clone)]
    struct Desktop {
        focused: Arc<Mutex<FocusedControl>>,
        looks: Arc<AtomicU64>,
        follows: Arc<AtomicU64>,
    }

    impl Control for Desktop {
        fn look(&mut self) -> Option<CaretQuery> {
            self.looks.fetch_add(1, Ordering::Relaxed);
            Some(Ok(Some(*self.focused.lock().unwrap())))
        }

        fn follow(&mut self) {
            self.follows.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct Worker {
        desktop: Desktop,
        events: Sender<FocusEvent>,
        stop: Arc<AtomicBool>,
        cmds: Receiver<PencilCmd>,
        thread: thread::JoinHandle<()>,
    }

    impl Worker {
        /// The commands fail as often as `failures` says.
        fn start(mut failures: u32) -> Self {
            let desktop = Desktop {
                focused: Arc::new(Mutex::new(control(true, false))),
                looks: Arc::default(),
                follows: Arc::default(),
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

        fn next(&self) -> PencilCmd {
            let limit = Duration::from_secs(10);
            self.cmds.recv_timeout(limit).expect("a command")
        }

        /// The number of looks, once there are no more of them.
        fn looks_at_rest(&self) -> u64 {
            let looks = || self.desktop.looks.load(Ordering::Relaxed);
            // More than enough for the second look.
            thread::sleep(INTERVAL * 5);
            let before = looks();
            thread::sleep(INTERVAL * 5);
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
    fn the_worker_sleeps_while_the_pencil_is_hidden_and_never_misses_a_hide() {
        let worker = Worker::start(0);
        assert_eq!(worker.next(), PencilCmd::Hide);
        let looks = worker.looks_at_rest();
        assert_eq!(looks, 2);
        assert_eq!(worker.desktop.follows.load(Ordering::Relaxed), looks);

        worker.focus(control(true, true));
        worker.events.send(FocusEvent::SelectionChanged).unwrap();
        assert_eq!(worker.next(), SHOWN);
        // The app has ended, and nobody tells.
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
