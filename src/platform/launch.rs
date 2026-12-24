//! One Quill per user, and opening it again.
//!
//! On macOS, opening the app a second time sends an event to the first copy;
//! see `macos::launch`. Everywhere else, and when the program itself is run
//! again on macOS, a second copy starts. It finds the lock of the first one,
//! calls it, and ends.
//!
//! The lock belongs to an open file, so the system releases it when the first
//! copy ends in any way, also in a crash. The call is only a connection to a
//! socket or a named pipe: nothing is read from it, so nobody can make Quill do
//! more than show its window.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The first copy may be starting, and not listening yet, or about to end.
const PATIENCE: Duration = Duration::from_secs(3);

/// This process is the only copy of Quill, as long as this value exists.
pub struct FirstCopy {
    /// `None` if there can be no lock in that directory.
    lock: Option<File>,
    address: PathBuf,
}

/// `None` if Quill runs already. It was asked to show itself then, and this
/// process has to end.
pub fn first_copy(dir: &Path) -> Option<FirstCopy> {
    first_copy_within(dir, PATIENCE)
}

fn first_copy_within(dir: &Path, patience: Duration) -> Option<FirstCopy> {
    let address = imp::address(dir);
    // Quill must also start where locks do not work.
    let without = |e: std::io::Error| {
        tracing::warn!("a second copy of Quill will not be noticed: {e}");
        let address = imp::address(dir);
        Some(FirstCopy {
            lock: None,
            address,
        })
    };
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    let lock = match options.open(dir.join("quill.lock")) {
        Ok(lock) => lock,
        Err(e) => return without(e),
    };
    let started = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => {
                let lock = Some(lock);
                return Some(FirstCopy { lock, address });
            }
            Err(TryLockError::Error(e)) => return without(e),
            Err(TryLockError::WouldBlock) => {}
        }
        match imp::call(&address) {
            Ok(()) => return None,
            Err(e) if started.elapsed() >= patience => {
                tracing::error!("Quill is running but does not answer: {e}");
                return None;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

impl FirstCopy {
    /// Call `handler` whenever Quill is started again. Abort the task when
    /// Quill is about to end: a copy that is started then takes over.
    pub fn on_second(
        &self,
        rt: &tokio::runtime::Handle,
        handler: impl Fn() + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let has_lock = self.lock.is_some();
        let address = self.address.clone();
        rt.spawn(async move {
            if !has_lock {
                return;
            }
            if let Err(e) = imp::listen(&address, handler).await {
                tracing::warn!("opening Quill again will not show it: {e}");
            }
        })
    }
}

/// Fails if Quill cannot show a window here, with a message that says what to
/// do. Only Linux can be without a desktop.
pub fn check_desktop() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    super::linux::session::check_desktop()?;
    Ok(())
}

/// What the user has to know about this desktop when Quill starts, if there is
/// something that Quill cannot do. Only Linux has such desktops.
pub fn notice(has_tray: bool) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use super::linux::{rules, session};
        let tray = (!has_tray).then_some(rules::NO_TRAY);
        let parts: Vec<_> = session::notice().into_iter().chain(tray).collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = has_tray;
        None
    }
}

/// A message for the user that waits until they look at Quill.
struct Untold(Mutex<Option<String>>);

impl Untold {
    /// Returns what to say now. At login that is nothing: a window would only be
    /// in the way, every day.
    fn at_start(&self, notice: Option<String>, at_login: bool) -> Option<String> {
        if at_login {
            *self.0.lock().unwrap() = notice;
            return None;
        }
        notice
    }

    /// Returns what to say now, once.
    fn on_open(&self) -> Option<String> {
        self.0.lock().unwrap().take()
    }
}

static UNTOLD: Untold = Untold(Mutex::new(None));

/// What to tell the user when Quill has started. `at_login`: not by them.
pub fn notice_at_start(at_login: bool) -> Option<String> {
    // Not about the tray: a panel may be starting together with Quill.
    UNTOLD.at_start(notice(true), at_login)
}

/// What to tell the user who has just opened a window of Quill, because nobody
/// has told them yet.
pub fn notice_on_open() -> Option<String> {
    UNTOLD.on_open()
}

/// How long to look for a tray that was not there at the start.
pub const TRAY_LOOK_AGAIN: Duration = Duration::from_secs(120);

/// Whether to tell the user, who has `waited` so long, that there is no tray.
/// `None`: not decided yet. Only Linux desktops can be without one.
pub fn tells_no_tray(_waited: Duration) -> Option<bool> {
    #[cfg(target_os = "linux")]
    return super::linux::rules::no_tray(_waited, started_at_login());
    #[cfg(not(target_os = "linux"))]
    Some(false)
}

/// Call `handler` when the user opens Quill while it runs, as far as macOS
/// tells. Call this on the main thread once the event loop runs.
pub fn on_reopen(_handler: impl Fn() + 'static) {
    #[cfg(target_os = "macos")]
    super::macos::launch::on_reopen(Box::new(_handler));
}

/// Whether the system has started Quill at login, and not the user. Windows does
/// not tell. Call this on the main thread once the event loop runs.
pub fn started_at_login() -> bool {
    #[cfg(target_os = "macos")]
    return super::macos::launch::started_at_login();
    #[cfg(target_os = "linux")]
    return super::linux::session::started_at_login();
    #[cfg(windows)]
    false
}

#[cfg(unix)]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub fn address(dir: &Path) -> PathBuf {
        dir.join("quill.sock")
    }

    pub fn call(address: &Path) -> io::Result<()> {
        std::os::unix::net::UnixStream::connect(address).map(|_| ())
    }

    /// Only the owner of the lock may call this. Fails if the home directory has
    /// a very long path; a second copy then ends without showing the first.
    pub async fn listen(address: &Path, handler: impl Fn()) -> io::Result<()> {
        // The one of a copy that has ended.
        match std::fs::remove_file(address) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = tokio::net::UnixListener::bind(address)?;
        loop {
            match listener.accept().await {
                Ok(_) => handler(),
                Err(e) => {
                    tracing::warn!("a second start was not noticed: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::net::windows::named_pipe::ServerOptions;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    /// The client was gone before the server looked.
    const ERROR_NO_DATA: i32 = 232;

    /// The names of pipes are shared by all users, so it has the directory of
    /// this one in it.
    pub fn address(dir: &Path) -> PathBuf {
        let dir = dir.to_string_lossy().to_lowercase();
        format!(r"\\.\pipe\quill-{}", dir.replace(['\\', ':', '/'], "-")).into()
    }

    pub fn call(address: &Path) -> io::Result<()> {
        // Only the process the user has just started may pass on the right to
        // come to the front. SAFETY: takes a plain number.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        // With 0, whoever has the other end learns nothing about this user and
        // cannot act in their name.
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).security_qos_flags(0);
        options.open(address).map(|_| ())
    }

    pub async fn listen(address: &Path, handler: impl Fn()) -> io::Result<()> {
        let mut pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .create(address)?;
        loop {
            let called = pipe.connect().await;
            // A pipe is for one client. The next one has to exist before this
            // one goes, or the name would be free for a moment.
            let next = ServerOptions::new().create(address)?;
            drop(std::mem::replace(&mut pipe, next));
            match called {
                Err(e) if e.raw_os_error() != Some(ERROR_NO_DATA) => {
                    tracing::warn!("a second start was not noticed: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                _ => handler(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::core::history::TestDir;

    /// The address of a socket has room for about 100 characters, and the
    /// usual temporary directory of macOS takes most of them.
    fn test_dir() -> TestDir {
        if cfg!(windows) {
            return TestDir::new();
        }
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/quill-launch-{}-{n}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        TestDir(dir)
    }

    const SHORT: Duration = Duration::from_millis(100);

    #[test]
    fn what_was_not_said_at_login_is_said_once_when_a_window_opens() {
        let untold = Untold(Mutex::new(None));
        let message = || Some("no shortcut here".to_owned());
        assert_eq!(untold.at_start(message(), true), None, "a silent start");
        assert_eq!(untold.on_open(), message());
        assert_eq!(untold.on_open(), None, "not at every window");

        // Whoever starts Quill by hand is told at once.
        assert_eq!(untold.at_start(message(), false), message());
        assert_eq!(untold.on_open(), None);

        // Nothing is wrong with this desktop.
        for at_login in [true, false] {
            assert_eq!(untold.at_start(None, at_login), None);
            assert_eq!(untold.on_open(), None);
        }
    }

    #[test]
    fn a_second_copy_calls_the_first_one_and_ends() {
        let dir = test_dir();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let first = first_copy(&dir.0).expect("the first one");
        let (tx, called) = mpsc::channel();
        first.on_second(rt.handle(), move || tx.send(()).unwrap());
        for _ in 0..3 {
            // Also when it comes before the first one listens.
            assert!(first_copy(&dir.0).is_none());
            called.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(called.try_recv().is_err(), "once per start");

        // Another user, or another home directory.
        let other = test_dir();
        assert!(first_copy(&other.0).is_some());
        assert!(called.try_recv().is_err());
    }

    #[test]
    fn a_crashed_copy_leaves_nothing_in_the_way() {
        let dir = test_dir();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let first = first_copy(&dir.0).unwrap();
        first.on_second(rt.handle(), || {});
        assert!(first_copy(&dir.0).is_none());
        // What the system does with the lock and the socket of a dead process.
        // The files stay.
        drop(rt);
        drop(first);

        let rt = tokio::runtime::Runtime::new().unwrap();
        let next = first_copy(&dir.0).expect("nobody has the lock");
        let (tx, called) = mpsc::channel();
        next.on_second(rt.handle(), move || tx.send(()).unwrap());
        assert!(first_copy(&dir.0).is_none());
        called.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_copy_started_while_the_first_one_ends_takes_over() {
        let dir = test_dir();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let first = first_copy(&dir.0).unwrap();
        let task = first.on_second(rt.handle(), || {});
        assert!(first_copy(&dir.0).is_none());
        task.abort();
        assert!(rt.block_on(task).unwrap_err().is_cancelled());
        let ending = std::thread::spawn(move || {
            std::thread::sleep(SHORT);
            drop(first);
        });
        assert!(first_copy(&dir.0).is_some());
        ending.join().unwrap();
    }

    #[test]
    fn two_copies_never_run_and_one_always_can() {
        let dir = test_dir();
        let _hangs = first_copy(&dir.0).unwrap();
        assert!(first_copy_within(&dir.0, SHORT).is_none(), "no answer");
        let nowhere = dir.0.join("missing");
        for _ in 0..2 {
            let copy = first_copy_within(&nowhere, SHORT);
            assert!(copy.is_some(), "without a lock it starts as before");
        }
    }
}
