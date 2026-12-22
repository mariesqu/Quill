//! Run a closure on the main thread and wait for its result.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;

/// How long the main thread may take to START the closure.
const START_TIMEOUT: Duration = Duration::from_secs(1);

/// Whether something services the main queue. Without this, a process that
/// has no event loop (a test binary) would sit through the timeout each call.
static HAS_EVENT_LOOP: AtomicBool = AtomicBool::new(false);

/// Declare that the main thread runs, or is about to run, the event loop.
pub fn mark_event_loop() {
    HAS_EVENT_LOOP.store(true, Ordering::Release);
}

/// Run `work` on the main thread. If it can't start in time, it never runs:
/// an error always means `work` had no effect.
pub fn run<R: Send + 'static>(
    work: impl FnOnce(MainThreadMarker) -> R + Send + 'static,
) -> Result<R> {
    if let Some(mtm) = MainThreadMarker::new() {
        return Ok(work(mtm));
    }
    if !HAS_EVENT_LOOP.load(Ordering::Acquire) {
        bail!("the main thread is not running an event loop");
    }

    // Whoever sets this first decides: the main thread runs the closure, or
    // the waiting thread abandons it.
    let claimed = Arc::new(AtomicBool::new(false));
    let claimed_by_main = Arc::clone(&claimed);
    let (tx, rx) = mpsc::channel();
    DispatchQueue::main().exec_async(move || {
        if claimed_by_main.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(mtm) = MainThreadMarker::new() {
            let _ = tx.send(work(mtm));
        }
    });

    match rx.recv_timeout(START_TIMEOUT) {
        Ok(result) => Ok(result),
        Err(_) if claimed.swap(true, Ordering::AcqRel) => rx
            .recv()
            .map_err(|_| anyhow!("the main thread dropped the request")),
        Err(_) => bail!("the main thread is not responding"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_worker_gets_an_error_instead_of_hanging_without_an_event_loop() {
        let started = std::time::Instant::now();
        assert!(super::run(|_| ()).is_err());
        assert!(started.elapsed() < super::START_TIMEOUT);
    }
}
