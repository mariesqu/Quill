//! Reading the selection of the active app and pasting into it. `server` has
//! the clipboard meanwhile, on a thread that starts with the first use.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use x11rb::protocol::xproto::Window;

use super::keys::{self, Shortcut};
use super::rules::{NO_PASTING, NO_READING};
use super::server::{Server, Work, LATE_COPY_WINDOW};
use super::session::{for_user, plain, require_x11};
use super::{apps, server};
use crate::core::clipboard::{mute_for, DEFAULT_MUTE_MS};
use crate::state::FocusSnapshot;

/// Longest wait for a paste that is still running when Quill ends.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

enum Thread {
    NotStarted,
    Running(Sender<Work>, UnixStream),
    Closed,
}

static THREAD: Mutex<Thread> = Mutex::new(Thread::NotStarted);

fn start() -> Result<(Sender<Work>, UnixStream)> {
    let (wake, woken) = UnixStream::pair()?;
    let (work, to_do) = mpsc::channel::<Work>();
    let (started, has_started) = mpsc::channel();
    let thread = std::thread::Builder::new().name("quill-clipboard".into());
    thread.spawn(move || {
        let server = match server::Server::new(woken) {
            Ok(server) => server,
            Err(e) => {
                let _ = started.send(Err(e));
                return;
            }
        };
        let _ = started.send(Ok(()));
        match server.run(&to_do) {
            Ok(()) => tracing::debug!("clipboard thread ended"),
            Err(e) => tracing::error!("the clipboard is gone: {e:#}"),
        }
    })?;
    has_started.recv().context("start the clipboard thread")??;
    Ok((work, wake))
}

/// Hand `work` to the thread. Its result arrives later.
fn send<R: Send + 'static>(
    work: impl FnOnce(&mut Server) -> Result<R> + Send + 'static,
) -> Result<mpsc::Receiver<Result<R>>> {
    let mut thread = THREAD.lock().unwrap();
    let (answer, result) = mpsc::channel();
    let mut work: Work = Box::new(move |server| {
        let _ = answer.send(work(server));
    });
    // It ends only if the X server was lost, so a new one is worth one try.
    for _ in 0..2 {
        if let Thread::NotStarted = *thread {
            let (work, wake) = start()?;
            *thread = Thread::Running(work, wake);
        }
        let Thread::Running(to, wake) = &mut *thread else {
            return Err(plain("Quill is quitting"));
        };
        match to.send(work) {
            Ok(()) => {
                // If it is full, the thread wakes up anyway.
                let _ = wake.write(&[1]);
                return Ok(result);
            }
            Err(unsent) => {
                work = unsent.0;
                *thread = Thread::NotStarted;
            }
        }
    }
    anyhow::bail!("the clipboard thread does not run")
}

fn run<R: Send + 'static>(
    work: impl FnOnce(&mut Server) -> Result<R> + Send + 'static,
) -> Result<R> {
    send(work)?.recv().context("the clipboard thread ended")?
}

/// The text that is selected in the active app, without any key press. `None`
/// if the app does not tell.
pub fn selected_text() -> Result<Option<String>> {
    require_x11(NO_READING)?;
    let Some(target) = apps::active_other_window()? else {
        return Ok(None);
    };
    run(move |server| server.selected_text(target))
}

/// Copy the selection of the active app with Ctrl+C. `None` when nothing is
/// selected.
pub fn capture_selection() -> Result<Option<String>> {
    require_x11(NO_READING)?;
    copy_selection().map_err(for_user)
}

fn copy_selection() -> Result<Option<String>> {
    let Some(target) = apps::active_other_window()? else {
        return Ok(None);
    };
    // It would stop the running program. Terminals tell what is selected, so
    // nothing is.
    if apps::is_terminal(target)? {
        tracing::debug!("no Ctrl+C for a terminal");
        return Ok(None);
    }
    // Also a copy that arrives late must not look like one of the user.
    mute_for(LATE_COPY_WINDOW.as_millis() as u64 + DEFAULT_MUTE_MS);
    run(move |server| server.capture(target, move || press(Shortcut::Copy, target)))
}

fn press(shortcut: Shortcut, target: Window) -> Result<()> {
    keys::wait_until_released()?;
    apps::check_in_front(target)?;
    keys::send(shortcut)
}

/// Bring `target` back to the front and paste `text` there, and nowhere else.
/// `settle` is the time for it to give the keyboard to its text field.
pub fn paste_into(text: &str, target: Option<FocusSnapshot>, settle: Duration) -> Result<()> {
    require_x11(NO_PASTING)?;
    paste(text.to_owned(), target, settle).map_err(for_user)
}

fn paste(text: String, target: Option<FocusSnapshot>, settle: Duration) -> Result<()> {
    let target = apps::window_of(target)?;
    let shortcut = if apps::is_terminal(target)? {
        Shortcut::PasteInTerminal
    } else {
        Shortcut::Paste
    };
    apps::bring_to_front(target)?;
    std::thread::sleep(settle);
    // For the time until the old content is back, however long the app takes.
    mute_for(CLOSE_TIMEOUT.as_millis() as u64);
    run(move |server| server.paste(&text, target, move || press(shortcut, target)))?;
    mute_for(DEFAULT_MUTE_MS);
    Ok(())
}

/// Put the user's content back now, and refuse everything from now on.
pub fn close() -> Result<()> {
    let is_running = matches!(*THREAD.lock().unwrap(), Thread::Running(..));
    let result = is_running.then(|| send(Server::close)).transpose()?;
    // Its end of the wake-up line has to stay open until it is done.
    let _thread = std::mem::replace(&mut *THREAD.lock().unwrap(), Thread::Closed);
    if let Some(result) = result {
        result
            .recv_timeout(CLOSE_TIMEOUT)
            .context("the clipboard thread does not answer")??;
    }
    Ok(())
}
