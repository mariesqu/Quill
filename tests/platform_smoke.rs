//! Tier 3 platform smoke tests. Gated behind `feature = "smoke"`.
//!
//! These tests exercise the platform/ modules against real OS APIs; the ones
//! that need a Windows-only backend are compiled on Windows only.
//! They verify that each module can initialise, perform its operation, and
//! tear down without crashing. They do NOT assert UI correctness or pixel
//! accuracy.
//!
//! Run with:
//!
//! ```bash
//! cargo test --test platform_smoke --features smoke -- --test-threads=1
//! ```
//!
//! `--test-threads=1` is required: these tests touch global OS state
//! (clipboard, tray, foreground window) and must not run concurrently.

#![cfg(feature = "smoke")]

#[cfg(not(target_os = "macos"))]
use std::time::Duration;

#[cfg(windows)]
use quill::platform::caret::{CaretHookService, FocusEvent};
use quill::platform::hotkey::{parse_hotkey_spec, HotkeyService};
#[cfg(not(target_os = "macos"))]
use quill::platform::tray::{TrayService, TRAY_ICON_PNG};
#[cfg(windows)]
use quill::platform::uia::Uia;

#[test]
fn hotkey_parser_accepts_canonical_spec() {
    use global_hotkey::hotkey::{Code, Modifiers};

    let h = parse_hotkey_spec("Ctrl+Shift+Space").unwrap();

    // HotKey has public fields `mods` and `key` — inspect them directly.
    assert_eq!(h.mods, Modifiers::CONTROL | Modifiers::SHIFT);
    assert_eq!(h.key, Code::Space);

    // Modifiers-only spec must fail (no key token).
    assert!(parse_hotkey_spec("Ctrl+Shift").is_err());

    // Single key (no modifiers) must succeed.
    assert!(parse_hotkey_spec("Space").is_ok());
}

/// On Linux the X server itself takes Ctrl+Alt with F1 to F12.
const ROUND_TRIP: [&str; 2] = if cfg!(target_os = "linux") {
    ["Ctrl+Shift+F12", "Ctrl+Shift+F11"]
} else {
    ["Ctrl+Alt+F12", "Ctrl+Alt+F11"]
};

#[test]
fn hotkey_service_round_trip() {
    // Register → unregister → re-register a different combo.
    // Verifies that the GlobalHotKeyManager holds a registration through
    // a full lifecycle without leaking the combo.
    let mut service = HotkeyService::new().expect("create HotkeyService");
    service
        .register(ROUND_TRIP[0])
        .expect("register 1st hotkey");
    service.unregister();
    service
        .register(ROUND_TRIP[1])
        .expect("register 2nd hotkey");
    // Drop unregisters implicitly.
}

// On macOS a tray needs the main thread; `macos::quill_boots_...` covers it.
#[cfg(not(target_os = "macos"))]
#[test]
fn tray_service_builds_and_drops() {
    // Verifies that TrayService::new succeeds with the embedded PNG.
    // The icon actually appears in the tray during this test — eyeball it.
    let tray = TrayService::new(TRAY_ICON_PNG).expect("build tray");
    std::thread::sleep(Duration::from_millis(500));
    // Drain any spurious events during the window. We don't assert the
    // event count — the user might have clicked during the 500ms window
    // — just verify poll() doesn't panic and the tray drops cleanly.
    let _events = tray.poll();
    drop(tray);
}

#[cfg(windows)]
#[test]
fn caret_hook_service_starts_and_stops() {
    // Verify that the WinEvent hook thread installs, pumps messages, and
    // tears down cleanly. We don't assert specific events — we verify the
    // thread doesn't panic and some events flow (or none flow — both OK).
    let (tx, rx) = std::sync::mpsc::channel::<FocusEvent>();
    let mut service = CaretHookService::start(tx)
        .expect("start caret hook")
        .expect("Windows has a caret hook backend");

    std::thread::sleep(Duration::from_millis(200));

    let mut received = 0;
    while rx.try_recv().is_ok() {
        received += 1;
    }
    println!("smoke: caret hook received {received} event(s) in 200ms");

    // It sleeps until there is an event, and `stop` has to wake it up.
    let started = std::time::Instant::now();
    service.stop();
    assert!(started.elapsed() < Duration::from_secs(2));
    service.stop();
}

/// The pencil and the real UI Automation, with a text field of another program.
/// It takes the focus for a few seconds.
#[cfg(windows)]
mod pencil {
    use std::path::PathBuf;
    use std::process::{Child, Command};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use quill::platform::context;
    use quill::ui::pencil_controller::{PencilCmd, PencilController};

    /// Longest wait for the other program. Only a failure takes that long.
    const LIMIT: Duration = Duration::from_secs(60);
    /// The same for the pencil.
    const PENCIL_LIMIT: Duration = Duration::from_secs(5);

    /// Selects everything or nothing in its text field, as a file says.
    const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$form = New-Object System.Windows.Forms.Form
$form.Text = 'Quill smoke'
$form.TopMost = $true
$box = New-Object System.Windows.Forms.TextBox
$box.Multiline = $true
$box.Dock = 'Fill'
$box.Text = 'Hello smoke'
$form.Controls.Add($box)
$script:last = 'none'
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 50
$timer.Add_Tick({
    if (-not $box.Focused) { $form.Activate(); [void]$box.Focus() }
    $now = [string](Get-Content -LiteralPath $env:QUILL_SMOKE_SELECT -ErrorAction SilentlyContinue)
    if ($now -ne $script:last -and ($now -eq 'all' -or $now -eq 'none')) {
        $script:last = $now
        if ($now -eq 'all') { $box.SelectAll() } else { $box.Select(0, 0) }
    }
})
$form.Add_Shown({ $box.Select(0, 0); $timer.Start() })
[void]$form.ShowDialog()
"#;

    struct TextField {
        program: Child,
        dir: PathBuf,
    }

    impl TextField {
        fn open() -> Self {
            let dir = std::env::temp_dir().join(format!("quill-pencil-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("field.ps1");
            std::fs::write(&script, SCRIPT).unwrap();
            let program = Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                .env("QUILL_SMOKE_SELECT", dir.join("select"))
                .spawn()
                .expect("start powershell");
            let mut field = Self { program, dir };
            let started = Instant::now();
            loop {
                let app = context::get_active_context().app;
                if app.contains("powershell") {
                    return field;
                }
                let ended = field.program.try_wait().unwrap();
                assert!(
                    ended.is_none() && started.elapsed() < LIMIT,
                    "the text field is not in front, but {app:?}; ended: {ended:?}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn select(&self, what: &str) {
            std::fs::write(self.dir.join("select"), what).unwrap();
        }

        fn end(&mut self) {
            let _ = self.program.kill();
            let _ = self.program.wait();
        }
    }

    impl Drop for TextField {
        fn drop(&mut self) {
            self.end();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Wait until the pencil is there, or until it is hidden.
    fn expect(cmds: &Receiver<PencilCmd>, is_there: bool, why: &str) {
        let started = Instant::now();
        while let Some(left) = PENCIL_LIMIT.checked_sub(started.elapsed()) {
            match cmds.recv_timeout(left) {
                Ok(cmd) if matches!(cmd, PencilCmd::ShowAt { .. }) == is_there => {
                    eprintln!("{why}: {cmd:?} after {:?}", started.elapsed());
                    return;
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(e) => panic!("{why}: {e}"),
            }
        }
        panic!("{why}: expected the pencil to be there: {is_there}");
    }

    #[test]
    fn the_pencil_follows_a_selection_and_sleeps_while_nothing_happens() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("quill=debug")
            .with_ansi(false)
            .with_writer(std::io::stderr)
            .try_init();
        let mut field = TextField::open();
        let (tx, cmds) = mpsc::channel();
        let controller = PencilController::start_with(move |cmd| tx.send(cmd).is_ok());
        let mut controller = controller.unwrap().expect("Windows has a pencil");
        expect(&cmds, false, "nothing is selected");

        // Asking every 120 ms would be 25 times.
        let count = |controller: &PencilController| {
            let before = controller.looks();
            std::thread::sleep(Duration::from_secs(3));
            controller.looks() - before
        };
        std::thread::sleep(Duration::from_secs(1));
        let looks = count(&controller);
        eprintln!("{looks} looks in 3 idle seconds");
        assert!(looks < 10, "{looks} looks while nothing happens");

        // Only an event can wake it up now.
        field.select("all");
        expect(&cmds, true, "the text is selected");
        field.select("none");
        expect(&cmds, false, "the selection is gone");
        field.select("all");
        expect(&cmds, true, "the text is selected again");
        field.end();
        expect(&cmds, false, "the app has ended");

        let started = Instant::now();
        controller.stop();
        assert!(started.elapsed() < Duration::from_secs(5), "it hangs");
    }
}

#[cfg(windows)]
#[test]
fn uia_can_initialize_on_worker_thread() {
    // Verify the UIA thread-local wrapper can initialise COM, create an
    // IUIAutomation instance, and call GetFocusedElement without panicking.
    // Returning an error from focused_element is acceptable (nothing focused
    // in a headless test environment), but the init path must succeed.
    let handle = std::thread::spawn(|| {
        let result = Uia::with(|uia| {
            // Attempt to get focused element — may succeed or Err depending
            // on headless test env. Either outcome is fine as long as we
            // didn't panic during COM init.
            let _ = uia.focused_element();
        });
        result.expect("Uia::with failed to initialise COM or UIA instance")
    });
    handle.join().expect("worker thread panicked");
}

#[cfg(windows)]
#[test]
#[ignore = "requires notepad.exe as scripted target; run manually"]
fn capture_flow_against_notepad() {
    // End-to-end: spawn notepad, type "Hello smoke", select all, invoke
    // capture_selection_blocking, assert the text matches.
    //
    // Ignored by default because it interacts with the GUI. Run with:
    //     cargo test --test platform_smoke --features smoke \
    //         capture_flow_against_notepad -- --ignored --test-threads=1
    //
    // The test opens notepad in the foreground — don't run it while typing
    // into anything else.
    use quill::platform::capture::capture_selection_blocking;

    let mut child = std::process::Command::new("notepad.exe")
        .spawn()
        .expect("spawn notepad");

    std::thread::sleep(Duration::from_millis(800));

    // TODO (Plan 2+): synthesize keyboard input via enigo/SendInput to type
    // "Hello smoke" and Ctrl+A. For Plan 1 this is a manual placeholder.

    let result = capture_selection_blocking();
    println!(
        "captured: text={:?} source={:?}",
        result.text, result.source
    );

    child.kill().ok();
    child.wait().ok();
}

/// Live checks for macOS. The ignored ones open their own TextEdit document
/// and take the focus for a few seconds, so don't type while they run:
///
/// ```bash
/// cargo test --test platform_smoke --features smoke -- --ignored --test-threads=1
/// ```
///
/// Capture and paste need the Accessibility permission for the terminal that
/// runs the tests. They fail, and never prompt, without it.
#[cfg(target_os = "macos")]
mod macos {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};
    use objc2_core_graphics::{
        CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    };
    use quill::platform::traits::ScreenRect;
    use quill::platform::{capture, context, focus, permission, replace, screen, window};
    use quill::state::FocusSnapshot;
    use quill::ui::{overlay_window, OverlayWindow};
    use slint::winit_030::WinitWindowAccessor;
    use slint::ComponentHandle;

    /// Names the check a re-run of this binary has to do.
    const CHECK_VAR: &str = "QUILL_SMOKE_CHECK";

    /// The TextEdit to end when a check aborts, which runs no destructors.
    static STARTED_PID: AtomicI32 = AtomicI32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("quill-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Quill itself, or a new TextEdit; ended when dropped.
    struct App {
        child: Child,
        pid: i32,
    }

    fn text_edit_pids() -> Vec<i32> {
        let found = Command::new("pgrep")
            .args(["-x", "TextEdit"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&found.stdout)
            .lines()
            .filter_map(|pid| pid.parse().ok())
            .collect()
    }

    impl App {
        /// A separate instance with only `document`. macOS kills system apps
        /// that are not started through `open`.
        fn text_edit(document: &Path) -> Self {
            let running = text_edit_pids();
            let child = Command::new("open")
                .args(["-n", "-F", "-W", "-a", "TextEdit"])
                .arg(document)
                .spawn()
                .expect("start TextEdit");
            let mut pid = None;
            wait_until("TextEdit started", || {
                pid = text_edit_pids().into_iter().find(|p| !running.contains(p));
                pid.is_some()
            });
            STARTED_PID.store(pid.unwrap(), Ordering::Release);
            std::thread::sleep(Duration::from_secs(2));
            Self {
                child,
                pid: pid.unwrap(),
            }
        }

        fn target(&self) -> FocusSnapshot {
            FocusSnapshot {
                window: self.pid as isize,
            }
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            let _ = Command::new("kill").arg(self.pid.to_string()).status();
            let _ = self.child.wait();
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) -> Duration {
        let started = Instant::now();
        while !done() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "timeout: {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        started.elapsed()
    }

    /// The tray exists only if the event loop started, and must not come with
    /// a Dock icon or take the focus.
    #[test]
    fn quill_boots_into_the_menu_bar_without_a_dock_icon() {
        let home = TempDir::new("boot");
        let config = home.0.join(".quill/config");
        std::fs::create_dir_all(&config).unwrap();
        // A provider without an API key, so that no Settings window opens.
        std::fs::write(config.join("user.yaml"), "provider: ollama\n").unwrap();
        // Not the first start, which opens the workspace.
        std::fs::write(config.join("welcomed"), "").unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_quill"))
            .env("HOME", &home.0)
            .current_dir(&home.0)
            .spawn()
            .expect("start quill");
        let mut quill = App {
            pid: child.id() as i32,
            child,
        };

        let log = || {
            std::fs::read_dir(home.0.join(".quill"))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("quill.log"))
                .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
                .collect::<String>()
        };
        wait_until("tray icon", || log().contains("tray icon created"));
        std::thread::sleep(Duration::from_millis(500));

        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(quill.pid)
            .expect("quill is still running");
        assert_eq!(
            app.activationPolicy(),
            NSApplicationActivationPolicy::Accessory
        );
        assert!(!app.isActive(), "booting took the focus");
        assert!(log().contains("overlay hotkey registered"), "{}", log());

        // The way another app, or a logout, asks Quill to quit.
        assert!(app.terminate(), "the request was not sent");
        wait_until("quill quits", || quill.child.try_wait().unwrap().is_some());
        assert!(log().contains("clipboard closed"), "{}", log());
    }

    #[test]
    #[ignore = "takes the focus for a few seconds"]
    fn focus_goes_to_the_overlay_and_back() {
        run_check("focus");
    }

    #[test]
    #[ignore = "takes the focus and needs the Accessibility permission"]
    fn captures_from_and_pastes_into_text_edit() {
        if let Err(e) = permission::check() {
            panic!("cannot run: {e}");
        }
        run_check("capture");
    }

    /// libtest never runs a test on the main thread, where AppKit must be.
    /// So a check runs in a child process, before `main`, from the initialiser
    /// below: those always run on the main thread.
    fn run_check(name: &str) {
        let status = Command::new(std::env::current_exe().unwrap())
            .envs([(CHECK_VAR, name)])
            .status()
            .unwrap();
        assert!(status.success(), "check `{name}` failed: {status}");
    }

    #[used]
    #[link_section = "__DATA,__mod_init_func"]
    static BEFORE_MAIN: extern "C" fn() = check_on_main_thread;

    extern "C" fn check_on_main_thread() {
        let Ok(name) = std::env::var(CHECK_VAR) else {
            return;
        };
        // A failed assertion aborts the process instead of unwinding.
        std::panic::set_hook(Box::new(|info| {
            eprintln!("{info}");
            let started = STARTED_PID.load(Ordering::Acquire);
            if started != 0 {
                let _ = Command::new("kill").arg(started.to_string()).status();
            }
            std::process::abort();
        }));
        let check: fn(slint::Weak<OverlayWindow>) = match name.as_str() {
            "focus" => check_focus,
            "capture" => check_capture,
            other => panic!("unknown check {other:?}"),
        };
        window::init_event_loop().expect("init event loop");
        let overlay = overlay_window::build().expect("build overlay");
        let weak = overlay.as_weak();
        std::thread::spawn(move || {
            // The event loop has to be running before the first request.
            std::thread::sleep(Duration::from_millis(500));
            check(weak);
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop_until_quit().expect("run event loop");
        std::process::exit(0);
    }

    /// Run `f` with the overlay on the main thread.
    fn with_overlay<R: Send + 'static>(
        overlay: &slint::Weak<OverlayWindow>,
        f: impl FnOnce(&OverlayWindow) -> R + Send + 'static,
    ) -> R {
        let (tx, rx) = mpsc::channel();
        overlay
            .upgrade_in_event_loop(move |overlay| {
                let _ = tx.send(f(&overlay));
            })
            .unwrap();
        rx.recv().unwrap()
    }

    /// Wait until Quill is the front app and the overlay gets the keyboard.
    fn wait_for_overlay(overlay: &slint::Weak<OverlayWindow>) -> Duration {
        wait_until("the overlay has the keyboard", || {
            focus::snapshot().is_none()
                && NSRunningApplication::currentApplication().isActive()
                && with_overlay(overlay, |o| {
                    o.window().with_winit_window(|w| w.has_focus()) == Some(true)
                })
        })
    }

    /// What `ui::bridge` does for `ShowOverlay`.
    fn show_at(overlay: &slint::Weak<OverlayWindow>, x: i32, y: i32) {
        with_overlay(overlay, move |overlay| {
            overlay_window::set_position(overlay, x, y);
            overlay.show().unwrap();
            overlay_window::reapply_visual_treatment(overlay);
            overlay_window::focus_text_input(overlay);
        });
    }

    fn check_focus(overlay: slint::Weak<OverlayWindow>) {
        let dir = TempDir::new("focus");
        let document = dir.0.join("focus.txt");
        std::fs::write(&document, "Hello smoke").unwrap();
        let text_edit = App::text_edit(&document);
        let target = text_edit.target();
        let in_front = || focus::snapshot().map(|s| s.window);

        focus::restore(target).expect("bring TextEdit to the front");
        assert_eq!(in_front(), Some(target.window));
        let started = Instant::now();
        assert_eq!(context::get_active_context().app, "textedit");
        println!("active app read in {:?}", started.elapsed());

        // One spot on every display, found by stepping across the desktop.
        let mut areas: Vec<ScreenRect> = Vec::new();
        for x in (-8000..8000).step_by(400) {
            let probe = ScreenRect {
                left: x,
                top: 300,
                right: x + 10,
                bottom: 310,
            };
            let area = screen::work_area_for_rect(probe).expect("work area");
            if !areas
                .iter()
                .any(|a| (a.left, a.top) == (area.left, area.top))
            {
                areas.push(area);
            }
        }
        for area in areas {
            let (x, y) = (area.left + 100, area.top + 50);
            show_at(&overlay, x, y);
            let shown = wait_for_overlay(&overlay);
            let position = with_overlay(&overlay, |o| o.window().position());
            println!("work area {area:?}: overlay at {position:?}, active in {shown:?}");
            assert_eq!((position.x, position.y), (x, y));

            with_overlay(&overlay, |o| o.hide().unwrap());
            let back = wait_until("focus returns", || in_front() == Some(target.window));
            println!("focus back in {back:?}");
        }

        // The Replace sequence: hide, then restore at once.
        show_at(&overlay, 200, 200);
        wait_for_overlay(&overlay);
        with_overlay(&overlay, |o| o.hide().unwrap());
        let started = Instant::now();
        focus::restore(target).expect("restore after hiding");
        println!("restored in {:?}", started.elapsed());
        assert_eq!(in_front(), Some(target.window));

        // Also while the overlay is still open.
        show_at(&overlay, 200, 200);
        wait_for_overlay(&overlay);
        focus::restore(target).expect("restore with the overlay open");
        assert_eq!(in_front(), Some(target.window));
        with_overlay(&overlay, |o| o.hide().unwrap());

        drop(text_edit);
        // AppKit learns about the exit from a notification.
        std::thread::sleep(Duration::from_millis(500));
        let error = focus::restore(target).unwrap_err();
        assert_eq!(error.to_string(), "the app you were using has quit");
    }

    fn command_a() {
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(source.as_deref(), 0, down).unwrap();
            CGEvent::set_flags(Some(&event), CGEventFlags::MaskCommand);
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    fn check_capture(overlay: slint::Weak<OverlayWindow>) {
        let dir = TempDir::new("capture");
        let document = dir.0.join("capture.txt");
        std::fs::write(&document, "Hello smoke").unwrap();
        let text_edit = App::text_edit(&document);
        let clipboard = || arboard::Clipboard::new().unwrap().get_text().ok();
        let before = clipboard();

        focus::restore(text_edit.target()).expect("bring TextEdit to the front");
        command_a();
        let started = Instant::now();
        let captured = capture::capture_selection_blocking();
        println!(
            "captured {} characters from {:?} at {:?} in {:?}",
            captured.text.len(),
            captured.source,
            captured.anchor,
            started.elapsed()
        );
        assert!(captured.text == "Hello smoke", "captured something else");
        assert!(captured.anchor.is_some());

        // Quill's own keystrokes must not look like the user's. Fails as well
        // when somebody types meanwhile.
        let presses = || {
            let hardware = CGEventSourceStateID::HIDSystemState;
            CGEventSource::counter_for_event_type(hardware, CGEventType::KeyDown)
        };
        let before_paste = presses();
        replace::restore_and_paste("Pasted by Quill", Some(text_edit.target())).expect("paste");
        assert_eq!(presses(), before_paste, "a posted key counts as pressed");
        std::thread::sleep(Duration::from_millis(800));
        assert!(clipboard() == before, "the clipboard was not restored");
        command_a();
        let after = capture::capture_selection_blocking();
        assert!(after.text == "Pasted by Quill", "pasted something else");

        // The target of the paste above does not count for another one.
        let error = replace::restore_and_paste("Nowhere", None).unwrap_err();
        assert!(
            error.to_string().contains("does not know which app"),
            "{error}"
        );

        // Two pastes and a capture while the clipboard is still borrowed.
        let target = Some(text_edit.target());
        replace::restore_and_paste("One ", target).expect("first paste");
        std::thread::sleep(Duration::from_millis(100));
        replace::restore_and_paste("two", target).expect("second paste");
        command_a();
        let both = capture::capture_selection_blocking();
        assert!(both.text == "One two", "pasted something else");

        // Quitting right after a paste. Nothing can be pasted afterwards.
        replace::restore_and_paste("Last", target).expect("last paste");
        std::thread::sleep(Duration::from_millis(100));
        with_overlay(&overlay, |_| replace::flush_clipboard());
        assert!(clipboard() == before, "the clipboard was not put back");
    }
}

/// Checks against a real X server, a window manager and real apps. They press
/// keys and use the clipboard, so run them on a screen of their own:
///
/// ```bash
/// dbus-run-session -- xvfb-run -a -s "-screen 0 1280x800x24" bash -c \
///   'openbox & cargo test --test platform_smoke --features smoke -- --test-threads=1'
/// ```
///
/// They need mousepad, featherpad, xterm and setxkbmap. Two editors, because
/// one with GTK loses its selection when another app takes PRIMARY.
///
/// A failure says what was on the screen, on the clipboard and on the keyboard,
/// and shows the last lines of Quill's log.
#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::{mpsc, Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use arboard::{Clipboard, GetExtLinux, ImageData, LinuxClipboardKind, SetExtLinux};
    use quill::platform::hotkey::{self, HotkeyService};
    use quill::platform::replace::Unsure;
    use quill::platform::tray::{TrayService, TRAY_ICON_PNG};
    use quill::platform::{capture, context, focus, replace, screen};
    use quill::state::FocusSnapshot;
    use x11rb::connection::Connection;
    use x11rb::protocol::xkb::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, GrabMode, MapState, ModMask, Window,
        WindowClass, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
        MOTION_NOTIFY_EVENT,
    };
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    const CONTROL: u32 = 0xffe3;
    const SHIFT: u32 = 0xffe1;
    const ALT: u32 = 0xffe9;
    const LEFT: u32 = 0xff51;
    const RIGHT: u32 = 0xff53;
    const SPACE: u32 = 0x20;

    /// Longest wait for anything. Only a failure takes that long.
    const LIMIT: Duration = Duration::from_secs(30);

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < LIMIT, "waited too long for: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Do `act` until it has the wanted effect: an app that has just started
    /// may not listen yet.
    fn repeat_until(what: &str, mut act: impl FnMut(), mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        loop {
            act();
            let acted = Instant::now();
            while acted.elapsed() < Duration::from_secs(1) {
                if done() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(started.elapsed() < LIMIT, "waited too long for: {what}");
        }
    }

    /// The test's own connection to the X server.
    struct Desktop {
        conn: RustConnection,
        root: Window,
    }

    fn desktop() -> &'static Desktop {
        static DESKTOP: OnceLock<Desktop> = OnceLock::new();
        DESKTOP.get_or_init(|| {
            explain_failures();
            let (conn, screen) = x11rb::connect(None).expect("an X server; see `mod linux`");
            let root = conn.setup().roots[screen].root;
            // The X server refuses every other XKB request before this one.
            let keyboard = conn.xkb_use_extension(1, 0).unwrap();
            assert!(keyboard.reply().unwrap().supported, "no XKB");
            let desktop = Desktop { conn, root };
            wait_until("a window manager", || {
                let window = AtomEnum::WINDOW.into();
                !desktop
                    .numbers(root, "_NET_SUPPORTING_WM_CHECK", window)
                    .is_empty()
            });
            desktop
        })
    }

    impl Desktop {
        fn numbers(&self, window: Window, property: &str, kind: Atom) -> Vec<u32> {
            let atom = self.conn.intern_atom(false, property.as_bytes()).unwrap();
            let atom = atom.reply().unwrap().atom;
            let request = self.conn.get_property(false, window, atom, kind, 0, 64);
            // The window may be gone.
            let Ok(reply) = request.unwrap().reply() else {
                return Vec::new();
            };
            reply.value32().map(Iterator::collect).unwrap_or_default()
        }

        /// `None` for a window that is gone too: Openbox still names it then.
        fn active_window(&self) -> Option<Window> {
            let window = AtomEnum::WINDOW.into();
            let active = self.numbers(self.root, "_NET_ACTIVE_WINDOW", window);
            active
                .first()
                .copied()
                .filter(|window| self.is_visible(*window))
        }

        /// Whether the app of `window` has made `other` as well.
        fn is_same_app(&self, window: Window, other: Window) -> bool {
            let app = !self.conn.setup().resource_id_mask;
            window & app == other & app
        }

        /// What the app says itself.
        fn active_pid(&self) -> Option<u32> {
            let pid = self.numbers(
                self.active_window()?,
                "_NET_WM_PID",
                AtomEnum::CARDINAL.into(),
            );
            pid.first().copied()
        }

        /// A closed window that is still named may have given its number to a
        /// hidden one of another app.
        fn is_visible(&self, window: Window) -> bool {
            let request = self.conn.get_window_attributes(window).unwrap();
            let attributes = request.reply();
            attributes.is_ok_and(|a| a.map_state == MapState::VIEWABLE)
        }

        fn exists(&self, window: Window) -> bool {
            let request = self.conn.get_window_attributes(window).unwrap();
            request.reply().is_ok()
        }

        fn owner(&self, selection: &str) -> Window {
            let atom = self.conn.intern_atom(false, selection.as_bytes()).unwrap();
            let atom = atom.reply().unwrap().atom;
            let owner = self.conn.get_selection_owner(atom).unwrap();
            owner.reply().unwrap().owner
        }

        fn keycode(&self, symbol: u32) -> u8 {
            let setup = self.conn.setup();
            let (first, last) = (setup.min_keycode, setup.max_keycode);
            let map = self.conn.get_keyboard_mapping(first, last - first + 1);
            let map = map.unwrap().reply().unwrap();
            let keys = map.keysyms.chunks(map.keysyms_per_keycode.into());
            let mut keys = keys.zip(first..=last);
            let key = keys.find(|(symbols, _)| symbols.first() == Some(&symbol));
            key.unwrap_or_else(|| panic!("no key {symbol:#x}")).1
        }

        /// Press the keys one after the other, and release them.
        fn press(&self, symbols: &[u32]) {
            let codes: Vec<u8> = symbols.iter().map(|symbol| self.keycode(*symbol)).collect();
            let send = |kind, code| {
                let request = self
                    .conn
                    .xtest_fake_input(kind, code, 0, self.root, 0, 0, 0);
                request.unwrap().check().unwrap();
            };
            for code in &codes {
                send(KEY_PRESS_EVENT, *code);
            }
            for code in codes.iter().rev() {
                send(KEY_RELEASE_EVENT, *code);
            }
        }

        /// Double-click at this place in `window`.
        fn double_click(&self, window: Window, x: i16, y: i16) {
            let at = self.conn.translate_coordinates(window, self.root, x, y);
            let at = at.unwrap().reply().unwrap();
            let send = |kind, detail| {
                let (x, y) = (at.dst_x, at.dst_y);
                let request = self
                    .conn
                    .xtest_fake_input(kind, detail, 0, self.root, x, y, 0);
                request.unwrap().check().unwrap();
            };
            send(MOTION_NOTIFY_EVENT, 0);
            for _ in 0..2 {
                send(BUTTON_PRESS_EVENT, 1);
                send(BUTTON_RELEASE_EVENT, 1);
            }
        }

        fn layout(&self) -> u8 {
            let keyboard = u16::from(xkb::ID::USE_CORE_KBD);
            let state = self.conn.xkb_get_state(keyboard).unwrap();
            state.reply().unwrap().group.into()
        }

        fn lock_layout(&self, layout: u8) {
            self.try_lock_layout(layout).unwrap();
        }

        fn try_lock_layout(&self, layout: u8) -> Result<(), Box<dyn Error>> {
            let keyboard = u16::from(xkb::ID::USE_CORE_KBD);
            let none = ModMask::from(0u16);
            let layout = xkb::Group::from(layout);
            let request = self
                .conn
                .xkb_latch_lock_state(keyboard, none, none, true, layout, none, false, 0)?;
            Ok(request.check()?)
        }
    }

    fn letter(letter: char) -> u32 {
        letter.into()
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("quill-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A program, ended when dropped.
    struct App(Child);

    impl App {
        fn start(command: &mut Command, home: &Path) -> Self {
            let program = command.get_program().to_owned();
            let child = command
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("GSETTINGS_BACKEND", "memory")
                .env("NO_AT_BRIDGE", "1")
                .spawn();
            Self(child.unwrap_or_else(|e| panic!("start {program:?}: {e}")))
        }

        fn signal(&self, name: &str) {
            let signal = Command::new("kill")
                .args([format!("-{name}"), self.0.id().to_string()])
                .status();
            assert!(signal.expect("start kill").success());
        }

        fn end(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            self.end();
        }
    }

    const TEXT: &str = "Hello smoke";
    const LAST_WORD: &str = "smoke";

    /// An editor in front, with all of [`TEXT`] selected.
    struct Editor {
        app: App,
        dir: TempDir,
        window: Window,
        has_primary: bool,
    }

    impl Editor {
        /// GTK. What is selected is in PRIMARY too.
        fn mousepad(clipboard: &mut Clipboard) -> Self {
            Self::open("mousepad", "--disable-server", true, clipboard)
        }

        /// Qt. Its menu item "Select All", and so Ctrl+A, does not put the text
        /// in PRIMARY. Changes the clipboard.
        fn featherpad(clipboard: &mut Clipboard) -> Self {
            Self::open("featherpad", "--standalone", false, clipboard)
        }

        fn open(program: &str, alone: &str, has_primary: bool, clipboard: &mut Clipboard) -> Self {
            let desktop = desktop();
            let dir = TempDir::new(program);
            let document = dir.0.join("smoke.txt");
            std::fs::write(&document, TEXT).unwrap();
            let mut command = Command::new(program);
            command.arg(alone).arg(&document);
            let app = App::start(&mut command, &dir.0);
            wait_until(&format!("the window of {program}"), || {
                let name = context::get_active_context().app;
                name.contains(program)
            });
            let window = desktop.active_window().expect("it was there just now");
            let mut editor = Self {
                app,
                dir,
                window,
                has_primary,
            };
            editor.select_all(clipboard, TEXT);
            // The one that has got the keys.
            editor.window = desktop.active_window().expect("the editor is in front");
            editor
        }

        /// Check it without Quill: in PRIMARY, or by copying it as well. The
        /// owner matters, because another app may have the same text.
        fn select_all(&self, clipboard: &mut Clipboard, text: &str) {
            let selection = if self.has_primary {
                "PRIMARY"
            } else {
                "CLIPBOARD"
            };
            repeat_until(
                &format!("all of {text:?} is selected, and in {selection}"),
                || {
                    desktop().press(&[CONTROL, letter('a')]);
                    if !self.has_primary {
                        desktop().press(&[CONTROL, letter('c')]);
                    }
                },
                || {
                    let owner = desktop().owner(selection);
                    let now = if self.has_primary {
                        primary(clipboard)
                    } else {
                        clipboard.get_text().ok()
                    };
                    desktop().is_same_app(self.window, owner) && now.as_deref() == Some(text)
                },
            );
        }

        /// Ctrl+S until the document has this text.
        fn expect_document(&self, text: &str) {
            let document = self.dir.0.join("smoke.txt");
            let start: String = text.chars().take(40).collect();
            repeat_until(
                &format!("the document says {start:?}"),
                || desktop().press(&[CONTROL, letter('s')]),
                || std::fs::read_to_string(&document).is_ok_and(|now| now.trim_end() == text),
            );
        }
    }

    fn target() -> FocusSnapshot {
        focus::snapshot().expect("an app is in front")
    }

    fn primary(clipboard: &mut Clipboard) -> Option<String> {
        let primary = clipboard.get().clipboard(LinuxClipboardKind::Primary);
        primary.text().ok()
    }

    /// The old content comes back a moment after a paste. This looks all the
    /// time, as some clipboard managers do, which must not keep it away.
    fn expect_clipboard(clipboard: &mut Clipboard, text: &str) {
        let what = format!("{text:?} is on the clipboard");
        wait_until(&what, || clipboard.get_text().ok().as_deref() == Some(text));
    }

    fn captured() -> String {
        let captured = capture::capture_selection_blocking();
        assert_eq!(captured.failure, None);
        captured.text
    }

    fn image() -> ImageData<'static> {
        let pixels: Vec<u8> = (0..4 * 4 * 4u8).map(|n| n | 0x80).collect();
        ImageData {
            width: 4,
            height: 4,
            bytes: pixels.into(),
        }
    }

    fn has_image(clipboard: &mut Clipboard) -> bool {
        let now = clipboard.get_image();
        now.is_ok_and(|now| now.bytes == image().bytes)
    }

    #[test]
    fn the_clipboard_is_back_after_a_capture() {
        let mut clipboard = Clipboard::new().unwrap();
        let _editor = Editor::mousepad(&mut clipboard);
        clipboard.set_text("old").unwrap();
        assert_eq!(captured(), TEXT);
        // At once, not a moment later.
        assert_eq!(clipboard.get_text().unwrap(), "old");

        clipboard.set_image(image()).unwrap();
        assert_eq!(captured(), TEXT);
        assert!(has_image(&mut clipboard), "the image is gone");

        // It was empty.
        clipboard.clear().unwrap();
        wait_until("the clipboard is empty", || {
            desktop().owner("CLIPBOARD") == x11rb::NONE
        });
        assert_eq!(captured(), TEXT);
        assert_eq!(desktop().owner("CLIPBOARD"), x11rb::NONE);
    }

    /// Select the last word with the keyboard, which puts it in PRIMARY as the
    /// mouse does.
    fn select_last_word(editor: &Editor, clipboard: &mut Clipboard) {
        // From all of the text to its end.
        desktop().press(&[RIGHT]);
        for _ in LAST_WORD.chars() {
            desktop().press(&[SHIFT, LEFT]);
        }
        wait_until("the last word is in PRIMARY", || {
            let owner = desktop().owner("PRIMARY");
            desktop().is_same_app(editor.window, owner)
                && primary(clipboard).as_deref() == Some(LAST_WORD)
        });
    }

    /// Replace would put the new word in the place of the whole text.
    #[test]
    fn select_all_is_captured_and_not_the_word_that_was_selected_before() {
        let mut clipboard = Clipboard::new().unwrap();
        let editor = Editor::featherpad(&mut clipboard);
        select_last_word(&editor, &mut clipboard);
        clipboard.set_text("old").unwrap();
        assert_eq!(captured(), LAST_WORD);

        desktop().press(&[CONTROL, letter('a')]);
        assert_eq!(captured(), TEXT);
        // The app still has the word there, so it could have been read.
        assert_eq!(primary(&mut clipboard).as_deref(), Some(LAST_WORD));
        assert_eq!(clipboard.get_text().unwrap(), "old");
    }

    #[test]
    fn nothing_is_captured_when_nothing_is_selected() {
        let mut clipboard = Clipboard::new().unwrap();
        let editor = Editor::featherpad(&mut clipboard);
        select_last_word(&editor, &mut clipboard);
        desktop().press(&[RIGHT]);
        clipboard.set_text("old").unwrap();
        assert_eq!(captured(), "");
        assert_eq!(primary(&mut clipboard).as_deref(), Some(LAST_WORD));
        assert_eq!(clipboard.get_text().unwrap(), "old");

        // The text on the clipboard is from the same app.
        editor.select_all(&mut clipboard, TEXT);
        desktop().press(&[RIGHT]);
        assert_eq!(captured(), "");
        assert_eq!(clipboard.get_text().unwrap(), TEXT);
    }

    #[test]
    fn a_text_is_replaced_and_the_old_clipboard_comes_back() {
        let mut clipboard = Clipboard::new().unwrap();
        clipboard.set_text("old").unwrap();
        let editor = Editor::mousepad(&mut clipboard);
        replace::restore_and_paste("Pasted by Quill", Some(target())).expect("paste");
        expect_clipboard(&mut clipboard, "old");
        editor.expect_document("Pasted by Quill");

        // Longer than one answer of the X server, and not only Latin letters.
        let long = "Größe → 12 €.\n".repeat(20_000);
        let long = long.trim_end();
        editor.select_all(&mut clipboard, "Pasted by Quill");
        replace::restore_and_paste(long, Some(target())).expect("paste a long text");
        expect_clipboard(&mut clipboard, "old");
        editor.expect_document(long);
    }

    #[test]
    fn an_image_on_the_clipboard_survives_a_paste() {
        let mut clipboard = Clipboard::new().unwrap();
        let editor = Editor::mousepad(&mut clipboard);
        clipboard.set_image(image()).unwrap();
        assert!(has_image(&mut clipboard));
        replace::restore_and_paste("Pasted by Quill", Some(target())).expect("paste");
        wait_until("the image is back", || has_image(&mut clipboard));
        editor.expect_document("Pasted by Quill");
    }

    #[test]
    fn what_the_user_copies_meanwhile_stays() {
        let mut clipboard = Clipboard::new().unwrap();
        clipboard.set_text("old").unwrap();
        let editor = Editor::mousepad(&mut clipboard);
        replace::restore_and_paste("One", Some(target())).expect("first paste");
        // Before the old content is back.
        clipboard.set_text("newer").unwrap();
        // The second paste brings back what it finds. That would be "old" if
        // the first one had put it over the new content.
        replace::restore_and_paste(" two", Some(target())).expect("second paste");
        expect_clipboard(&mut clipboard, "newer");
        editor.expect_document("One two");
    }

    #[test]
    fn nothing_is_pasted_when_the_window_is_gone() {
        let mut clipboard = Clipboard::new().unwrap();
        clipboard.set_text("old").unwrap();
        let mut editor = Editor::mousepad(&mut clipboard);
        let target = target();
        editor.app.end();
        wait_until("the window is gone", || !desktop().exists(editor.window));
        // Even if the window manager still names it.
        assert!(focus::snapshot().is_none(), "no window is left");
        assert_eq!(context::get_active_context().app, "");
        let owner = desktop().owner("CLIPBOARD");
        let error = replace::restore_and_paste("Nowhere", Some(target)).unwrap_err();
        assert!(error.to_string().contains("is closed"), "{error}");
        let error = replace::restore_and_paste("Nowhere", None).unwrap_err();
        assert!(error.to_string().contains("does not know"), "{error}");
        assert_eq!(desktop().owner("CLIPBOARD"), owner);
        assert_eq!(clipboard.get_text().unwrap(), "old");
    }

    /// What the terminal shows in its first line.
    const PRINTED: &str = "Printed";

    /// A terminal in front that writes every key it gets to `typed`, also
    /// Ctrl+C.
    struct Terminal {
        _app: App,
        _dir: TempDir,
        typed: PathBuf,
    }

    impl Terminal {
        fn open() -> Self {
            // A window that is there before the window manager gets no focus.
            desktop();
            let dir = TempDir::new("xterm");
            let (ready, typed) = (dir.0.join("ready"), dir.0.join("typed"));
            let script = format!(
                "stty raw -echo; printf {PRINTED}; echo > '{}'; exec cat > '{}'",
                ready.display(),
                typed.display()
            );
            let mut command = Command::new("xterm");
            // Without a scroll bar, so that the text begins at the edge.
            command.args(["+sb", "-e", "sh", "-c", &script]);
            let mut app = App::start(&mut command, &dir.0);
            wait_until("the script in xterm runs", || {
                let ended = app.0.try_wait().unwrap();
                assert!(ended.is_none(), "xterm has ended: {ended:?}");
                ready.exists()
            });
            wait_until("xterm is in front", || {
                context::get_active_context().app.contains("xterm")
            });
            Self {
                _app: app,
                _dir: dir,
                typed,
            }
        }
    }

    /// xterm does not know Ctrl+Shift+V, so it stands for an app that ignores
    /// a paste as well.
    #[test]
    fn a_terminal_tells_what_is_selected_and_never_gets_ctrl_c() {
        let mut clipboard = Clipboard::new().unwrap();
        clipboard.set_text("old").unwrap();
        let terminal = Terminal::open();
        let typed = &terminal.typed;
        let primary_of_another = clipboard.set().clipboard(LinuxClipboardKind::Primary);
        primary_of_another.text("of another app").unwrap();
        let owner = desktop().owner("CLIPBOARD");
        assert_eq!(captured(), "", "nothing is selected");

        let window = desktop().active_window().expect("xterm is in front");
        repeat_until(
            "the word in the first line is selected",
            // Inside the first line, whatever the font.
            || desktop().double_click(window, 8, 8),
            || {
                desktop().is_same_app(window, desktop().owner("PRIMARY"))
                    && primary(&mut clipboard).as_deref() == Some(PRINTED)
            },
        );
        assert_eq!(captured(), PRINTED);
        assert_eq!(desktop().owner("CLIPBOARD"), owner, "it was borrowed");
        // What Quill has pressed would come first.
        repeat_until(
            "a key arrives in xterm",
            || desktop().press(&[letter('q')]),
            || std::fs::read(typed).is_ok_and(|typed| !typed.is_empty()),
        );
        assert_eq!(std::fs::read(typed).unwrap()[0], b'q');

        // Quill cannot know that xterm will never want it, so the old content
        // has to wait until xterm is gone.
        let error = replace::restore_and_paste("ignored", Some(target())).unwrap_err();
        assert!(error.is::<Unsure>(), "{error}");
        assert_eq!(clipboard.get_text().unwrap(), "ignored");
        drop(terminal);
        expect_clipboard(&mut clipboard, "old");
    }

    /// An app that hangs still has the Ctrl+V in its queue. When it wakes up, it
    /// inserts what is on the clipboard then, which must not be the old content.
    #[test]
    fn an_app_that_hangs_gets_the_text_later_and_never_the_old_clipboard() {
        let mut clipboard = Clipboard::new().unwrap();
        clipboard.set_text("old").unwrap();
        let editor = Editor::mousepad(&mut clipboard);
        editor.app.signal("STOP");
        let error = replace::restore_and_paste("Pasted by Quill", Some(target())).unwrap_err();
        assert!(error.is::<Unsure>(), "{error}");
        assert!(error.to_string().contains("may still arrive"), "{error}");
        assert_eq!(clipboard.get_text().unwrap(), "Pasted by Quill");
        editor.app.signal("CONT");
        expect_clipboard(&mut clipboard, "old");
        editor.expect_document("Pasted by Quill");

        // One that is ended while it hangs will not paste any more.
        editor.app.signal("STOP");
        replace::restore_and_paste("Never read", Some(target())).unwrap_err();
        assert_eq!(clipboard.get_text().unwrap(), "Never read");
        drop(editor);
        expect_clipboard(&mut clipboard, "old");
    }

    #[test]
    fn a_paste_without_a_key_press_gives_the_clipboard_back_at_once() {
        let mut clipboard = Clipboard::new().unwrap();
        clipboard.set_text("old").unwrap();
        let editor = Editor::mousepad(&mut clipboard);
        let layouts = Layouts::without_control();
        let started = Instant::now();
        let error = replace::restore_and_paste("Never pasted", Some(target())).unwrap_err();
        assert!(!error.is::<Unsure>(), "{error}");
        assert!(error.to_string().contains("could not press"), "{error}");
        assert_eq!(clipboard.get_text().unwrap(), "old");
        // Waiting for the app would take three seconds.
        assert!(started.elapsed() < Duration::from_secs(2));

        // With the key it works.
        drop(layouts);
        replace::restore_and_paste("Pasted by Quill", Some(target())).expect("paste");
        expect_clipboard(&mut clipboard, "old");
        editor.expect_document("Pasted by Quill");
    }

    /// Another keyboard layout, back to English when dropped.
    struct Layouts;

    impl Layouts {
        fn set(layouts: &str) {
            assert!(Self::is_set(layouts), "setxkbmap -layout {layouts}");
        }

        fn is_set(layouts: &str) -> bool {
            let mut command = Command::new("setxkbmap");
            let done = command.args(["-layout", layouts]).status();
            done.is_ok_and(|status| status.success())
        }

        fn english_and_russian() -> Self {
            Self::set("us,ru");
            Self
        }

        fn french() -> Self {
            Self::set("fr");
            Self
        }

        /// No key is Control any more.
        fn without_control() -> Self {
            let layouts = Self;
            let conn = &desktop().conn;
            let key = desktop().keycode(CONTROL);
            let nothing = conn.change_keyboard_mapping(1, key, 1, &[0]).unwrap();
            nothing.check().unwrap();
            layouts
        }
    }

    impl Drop for Layouts {
        /// Also when a test has failed. The other tests need the keyboard.
        fn drop(&mut self) {
            let is_first = desktop().try_lock_layout(0);
            let is_english = Self::is_set("us");
            if !std::thread::panicking() {
                is_first.expect("the first layout");
                assert!(is_english, "setxkbmap -layout us");
            }
        }
    }

    #[test]
    fn copy_and_paste_work_while_the_keyboard_is_russian() {
        let mut clipboard = Clipboard::new().unwrap();
        let layouts = Layouts::english_and_russian();
        let editor = Editor::featherpad(&mut clipboard);
        clipboard.set_text("old").unwrap();
        let primary = clipboard.set().clipboard(LinuxClipboardKind::Primary);
        primary.text("of another app").unwrap();
        desktop().lock_layout(1);
        assert_eq!(captured(), TEXT);
        replace::restore_and_paste("Pasted by Quill", Some(target())).expect("paste");
        assert_eq!(desktop().layout(), 1, "it is Russian again");
        expect_clipboard(&mut clipboard, "old");
        drop(layouts);
        editor.expect_document("Pasted by Quill");
    }

    #[test]
    fn a_window_comes_back_to_the_front_before_a_paste() {
        let mut clipboard = Clipboard::new().unwrap();
        let editor = Editor::mousepad(&mut clipboard);
        let target = target();
        // Not a second editor: a selection there ends the one in the first.
        let _other = Terminal::open();
        assert_ne!(desktop().active_window(), Some(editor.window));
        replace::restore_and_paste("Pasted by Quill", Some(target)).expect("paste");
        assert_eq!(desktop().active_window(), Some(editor.window));
        editor.expect_document("Pasted by Quill");

        let area = screen::work_area_for_foreground().expect("a work area");
        assert!(area.width() > 0 && area.height() > 0, "{area:?}");
        assert!(screen::cursor_position().is_some());
    }

    /// Every press of a shortcut in this process from now on. There is one handler
    /// for all.
    fn presses() -> std::sync::MutexGuard<'static, mpsc::Receiver<()>> {
        static PRESSES: OnceLock<Mutex<mpsc::Receiver<()>>> = OnceLock::new();
        let presses = PRESSES.get_or_init(|| {
            let (tx, presses) = mpsc::channel();
            hotkey::on_press(move || {
                let _ = tx.send(());
            });
            Mutex::new(presses)
        });
        // A test that has failed with it does not matter to the next one.
        let presses = presses.lock().unwrap_or_else(PoisonError::into_inner);
        while presses.try_recv().is_ok() {}
        presses
    }

    /// On a French keyboard, Q is where A is on an English one.
    #[test]
    fn a_shortcut_that_a_keyboard_change_takes_away_is_told_and_comes_back() {
        const A_KEY: u8 = 38;
        let desktop = desktop();
        let presses = presses();
        let (tx, lost) = mpsc::channel();
        hotkey::on_lost(move |message| {
            let _ = tx.send(message);
        });
        let mut service = HotkeyService::new().unwrap();
        service.register("Ctrl+Alt+Q").unwrap();
        // The test is another app, which has the key that Quill will need.
        let modifiers = ModMask::CONTROL | ModMask::M1;
        let (grab, mode) = (&desktop.conn, GrabMode::ASYNC);
        grab.grab_key(false, desktop.root, modifiers, A_KEY, mode, mode)
            .unwrap()
            .check()
            .unwrap();
        let french = Layouts::french();
        let message = lost.recv_timeout(LIMIT).expect("the user is told");
        assert!(message.contains("Another app uses it"), "{message}");

        let ungrab = grab.ungrab_key(A_KEY, desktop.root, modifiers).unwrap();
        ungrab.check().unwrap();
        let press = || desktop.press(&[CONTROL, ALT, letter('q')]);
        let is_received = || presses.try_recv().is_ok();
        repeat_until("the shortcut is back", press, is_received);
        drop(french);
        repeat_until("it works on the English keyboard", press, is_received);
        assert!(lost.try_recv().is_err(), "it is told once");
    }

    #[test]
    fn the_shortcut_is_received_and_a_taken_one_is_noticed() {
        desktop();
        let pressed = presses();
        let mut service = HotkeyService::new().unwrap();
        service.register("Ctrl+Alt+K").unwrap();
        for n in 1..=3 {
            desktop().press(&[CONTROL, ALT, letter('k')]);
            let received = pressed.recv_timeout(LIMIT);
            received.unwrap_or_else(|e| panic!("press {n} was not received: {e}"));
            // As a finger does. Without a pause it is the repeat of a held key.
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(pressed.try_recv().is_err(), "once per press");

        let mut other = HotkeyService::new().unwrap();
        let error = other.register("Ctrl+Alt+K").unwrap_err();
        assert_eq!(error, "Another app uses it. Choose another one.");
        service.unregister();
        other.register("Ctrl+Alt+K").expect("it is free again");

        // The X server would switch consoles instead, and tell nobody.
        let error = other.register("Ctrl+Alt+F10").unwrap_err();
        assert!(error.contains("switch to another screen"), "{error}");
        assert_eq!(other.current(), Some("Ctrl+Alt+K"));
    }

    // ── What a failure tells ────────────────────────────────────────────────

    /// The log of Quill's code in this process.
    static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    struct Log;

    impl std::io::Write for Log {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            LOG.lock().unwrap().extend_from_slice(line);
            Ok(line.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Before anything is cleaned up, say what the desktop looks like.
    fn explain_failures() {
        let log = tracing_subscriber::fmt()
            .with_env_filter("quill=debug")
            .with_ansi(false)
            .with_writer(|| Log);
        let _ = log.try_init();
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            usual(info);
            let mut state = String::new();
            if let Err(e) = describe(&mut state) {
                let _ = writeln!(state, "(the rest is not known: {e})");
            }
            eprintln!("{state}");
        }));
    }

    fn last_lines(log: &[u8], count: usize) -> String {
        let log = String::from_utf8_lossy(log);
        let lines: Vec<&str> = log.lines().collect();
        lines[lines.len().saturating_sub(count)..].join("\n")
    }

    type Described = Result<(), Box<dyn Error>>;

    fn describe(to: &mut String) -> Described {
        let own_log = LOG.try_lock().map(|log| last_lines(&log, 60));
        let own_log = own_log.unwrap_or_else(|_| "(in use)".into());
        writeln!(to, "── Quill's log in this process ──\n{own_log}")?;
        // Of each Quill that this process has started and not cleaned up yet.
        let own = format!("-{}", std::process::id());
        for home in std::fs::read_dir(std::env::temp_dir())?.flatten() {
            let is_own = home.file_name().to_string_lossy().ends_with(&own);
            for file in std::fs::read_dir(home.path().join(".quill"))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|_| is_own)
            {
                if file.file_name().to_string_lossy().starts_with("quill.log") {
                    let log = std::fs::read(file.path())?;
                    writeln!(to, "── {:?} ──\n{}", file.path(), last_lines(&log, 60))?;
                }
            }
        }
        // A new connection, because the failure may have come from the usual one.
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let desktop = Desktop { conn, root };
        desktop.describe_windows(to)?;
        for selection in ["PRIMARY", "CLIPBOARD"] {
            desktop.describe_selection(to, selection)?;
        }
        desktop.describe_keyboard(to)
    }

    impl Desktop {
        fn text(&self, window: Window, property: &str) -> Result<String, Box<dyn Error>> {
            let atom = self.conn.intern_atom(false, property.as_bytes())?;
            let atom = atom.reply()?.atom;
            let any = AtomEnum::ANY;
            let request = self
                .conn
                .get_property(false, window, atom, any, 0, 64)?
                .reply();
            let value = request.map(|reply| reply.value).unwrap_or_default();
            Ok(String::from_utf8_lossy(&value).replace('\0', " "))
        }

        fn describe_window(&self, to: &mut String, name: &str, window: Window) -> Described {
            let exists = self.conn.get_window_attributes(window)?.reply().is_ok();
            let class = self.text(window, "WM_CLASS")?;
            let title = self.text(window, "_NET_WM_NAME")?;
            writeln!(
                to,
                "{name}: {window:#x} exists={exists} class={class:?} title={title:?}"
            )?;
            Ok(())
        }

        fn describe_windows(&self, to: &mut String) -> Described {
            writeln!(to, "── Windows ──")?;
            let window = AtomEnum::WINDOW.into();
            for active in self.numbers(self.root, "_NET_ACTIVE_WINDOW", window) {
                self.describe_window(to, "active", active)?;
            }
            let focus = self.conn.get_input_focus()?.reply()?.focus;
            self.describe_window(to, "has the keyboard", focus)?;
            for open in self.numbers(self.root, "_NET_CLIENT_LIST", window) {
                self.describe_window(to, "open", open)?;
            }
            Ok(())
        }

        /// Only the owner and the formats: the content may be long.
        fn describe_selection(&self, to: &mut String, name: &str) -> Described {
            let atom = |name: &str| -> Result<Atom, Box<dyn Error>> {
                let request = self.conn.intern_atom(false, name.as_bytes())?;
                Ok(request.reply()?.atom)
            };
            let selection = atom(name)?;
            let owner = self.conn.get_selection_owner(selection)?.reply()?.owner;
            self.describe_window(to, &format!("owner of {name}"), owner)?;
            let window = self.conn.generate_id()?;
            let class = WindowClass::INPUT_ONLY;
            let values = CreateWindowAux::new();
            self.conn
                .create_window(0, window, self.root, 0, 0, 1, 1, 0, class, 0, &values)?;
            let (targets, property) = (atom("TARGETS")?, atom("QUILL_SMOKE")?);
            self.conn
                .convert_selection(window, selection, targets, property, 0u32)?;
            self.conn.flush()?;
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(1) {
                let request =
                    self.conn
                        .get_property(false, window, property, AtomEnum::ANY, 0, 256)?;
                let reply = request.reply()?;
                if let Some(formats) = reply.value32() {
                    for format in formats {
                        let format = self.conn.get_atom_name(format)?.reply()?.name;
                        write!(to, " {}", String::from_utf8_lossy(&format))?;
                    }
                    writeln!(to)?;
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            writeln!(to, " no formats")?;
            Ok(())
        }

        fn describe_keyboard(&self, to: &mut String) -> Described {
            writeln!(to, "── Keyboard ──")?;
            let keymap = self.conn.query_keymap()?.reply()?.keys;
            let is_down = |code: &u8| keymap[usize::from(code / 8)] & (1 << (code % 8)) != 0;
            let down: Vec<u8> = (8..=255).filter(is_down).collect();
            let state = self.conn.query_pointer(self.root)?.reply()?.mask;
            let modifiers = self.conn.get_modifier_mapping()?.reply()?;
            writeln!(to, "keys down: {down:?}, state: {state:?}")?;
            writeln!(to, "keys of the modifiers: {:?}", modifiers.keycodes)?;
            for (name, symbol) in [
                ("Control", CONTROL),
                ("Alt", ALT),
                ("a", letter('a')),
                ("c", letter('c')),
                ("k", letter('k')),
                ("v", letter('v')),
                ("F10", 0xffc7),
            ] {
                let setup = self.conn.setup();
                let (first, last) = (setup.min_keycode, setup.max_keycode);
                let map = self.conn.get_keyboard_mapping(first, last - first + 1)?;
                let map = map.reply()?;
                let keys = map.keysyms.chunks(map.keysyms_per_keycode.into());
                for (symbols, code) in keys.zip(first..=last).filter(|(s, _)| s.contains(&symbol)) {
                    writeln!(to, "{name}: key {code} types {symbols:x?}")?;
                }
            }
            Ok(())
        }
    }

    // ── Quill itself ────────────────────────────────────────────────────────

    /// A home directory in which Quill can be used and is not new.
    fn quill_home(name: &str) -> TempDir {
        let home = TempDir::new(name);
        let config = home.0.join(".quill/config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("user.yaml"), "provider: ollama\n").unwrap();
        std::fs::write(config.join("welcomed"), "").unwrap();
        home
    }

    fn quill(home: &TempDir) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_quill"));
        command.current_dir(&home.0);
        command
    }

    fn log(home: &TempDir) -> String {
        std::fs::read_dir(home.0.join(".quill"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("quill.log"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
            .collect()
    }

    /// Wait for a line in Quill's log. Shows the log if Quill ends before.
    fn wait_for_log(quill: &mut App, home: &TempDir, line: &str) {
        let started = Instant::now();
        while !log(home).contains(line) {
            let ended = quill.0.try_wait().unwrap();
            assert!(
                ended.is_none() && started.elapsed() < LIMIT,
                "no {line:?} in the log; ended: {ended:?}\n{}",
                log(home)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn quill_works_on_a_desktop_without_a_tray() {
        let mut clipboard = Clipboard::new().unwrap();
        desktop();
        let home = quill_home("boot");
        let mut quill_app = App::start(&mut quill(&home), &home.0);
        let pid = Some(quill_app.0.id());
        wait_for_log(&mut quill_app, &home, "overlay hotkey registered");
        // The window that says how to reach Quill.
        wait_for_log(&mut quill_app, &home, "open Quill again");
        wait_until("the workspace is in front", || {
            desktop().active_pid() == pid
        });

        // The shortcut in another app opens the card with the text.
        let editor = Editor::mousepad(&mut clipboard);
        desktop().press(&[CONTROL, SHIFT, SPACE]);
        let length = format!("captured_len={}", TEXT.len());
        wait_for_log(&mut quill_app, &home, &length);
        wait_until("the card is in front", || desktop().active_pid() == pid);
        drop(editor);

        // Quill is started again, which shows the workspace.
        let mut second = App::start(&mut quill(&home), &home.0);
        wait_until("the second copy ends", || {
            second.0.try_wait().unwrap().is_some()
        });
        assert!(second.0.wait().unwrap().success());
        wait_for_log(&mut quill_app, &home, "Quill was started again");

        repeat_until(
            "Ctrl+Q ends Quill",
            || {
                if desktop().active_pid() == pid {
                    desktop().press(&[CONTROL, letter('q')]);
                }
            },
            || quill_app.0.try_wait().unwrap().is_some(),
        );
        let status = quill_app.0.wait().unwrap();
        assert!(status.success(), "{status}\n{}", log(&home));
        assert!(log(&home).contains("clipboard closed"), "{}", log(&home));
    }

    /// How often every thread of `pid` has waited for something so far, by its
    /// number and name.
    fn waits(pid: u32) -> BTreeMap<(String, String), u64> {
        let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).unwrap();
        let waits = tasks.flatten().filter_map(|task| {
            let read = |name| std::fs::read_to_string(task.path().join(name)).ok();
            let status = read("status")?;
            let count = status
                .lines()
                .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))?;
            let id = task.file_name().to_string_lossy().into_owned();
            let name = read("comm")?.trim().to_owned();
            Some(((id, name), count.trim().parse().ok()?))
        });
        waits.collect()
    }

    /// Count for one second how often the threads of `pid` wake up, and print it
    /// for each. Returns the sum of the main thread, which has the windows, and
    /// the one of GTK.
    fn wake_ups_in_a_second(pid: u32, what: &str) -> u64 {
        let before = waits(pid);
        // Not a wait for something, but the time that is measured.
        std::thread::sleep(Duration::from_secs(1));
        let mut ours = 0;
        let mut line = format!("{what}:");
        for ((id, name), count) in waits(pid) {
            let key = (id, name);
            // A new thread starts at zero.
            let count = count - before.get(&key).copied().unwrap_or(0);
            let (id, name) = key;
            if id == pid.to_string() || name == "quill-gtk" {
                ours += count;
            }
            if count > 0 {
                let _ = write!(line, " {name}/{id}={count}");
            }
        }
        // Not `eprintln`, which only a failed test shows.
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{line}\n"));
        ours
    }

    /// Every day a window about the missing tray would be a nuisance.
    #[test]
    fn a_start_at_login_is_silent_and_then_quill_sleeps() {
        desktop();
        let home = quill_home("login");
        let mut command = quill(&home);
        command.env("DESKTOP_AUTOSTART_ID", "smoke");
        let mut quill_app = App::start(&mut command, &home.0);
        wait_for_log(&mut quill_app, &home, "tray icon created");
        wait_for_log(&mut quill_app, &home, "this desktop has no tray");
        assert!(log(&home).contains("at_login=true"), "{}", log(&home));

        // At the start Quill makes its windows, although it shows none, and with
        // them the graphics. That is over when a second is as quiet as every one
        // has to be from then on.
        const SECONDS: u64 = 5;
        // Looking for GTK's events 20 times a second would be 100.
        const MOST: u64 = 50;
        let pid = quill_app.0.id();
        let started = Instant::now();
        while wake_ups_in_a_second(pid, "starting") >= MOST / SECONDS {
            assert!(started.elapsed() < LIMIT, "Quill does not come to rest");
        }
        let ours: u64 = (0..SECONDS)
            .map(|_| wake_ups_in_a_second(pid, "idle"))
            .sum();
        assert!(ours < MOST, "{ours} wake-ups while nothing happens");

        assert!(!log(&home).contains("told the user"), "{}", log(&home));
        assert_ne!(desktop().active_pid(), Some(quill_app.0.id()));
    }

    #[test]
    fn the_message_about_the_tray_goes_when_the_panel_comes() {
        let desktop = desktop();
        let home = quill_home("panel");
        let mut quill_app = App::start(&mut quill(&home), &home.0);
        wait_for_log(&mut quill_app, &home, "open Quill again");
        // A panel owns this selection. The first screen is number 0.
        let name = b"_NET_SYSTEM_TRAY_S0";
        let tray = desktop.conn.intern_atom(false, name).unwrap();
        let tray = tray.reply().unwrap().atom;
        let panel = desktop.conn.generate_id().unwrap();
        let class = WindowClass::INPUT_ONLY;
        let values = CreateWindowAux::new();
        let window =
            desktop
                .conn
                .create_window(0, panel, desktop.root, 0, 0, 1, 1, 0, class, 0, &values);
        window.unwrap().check().unwrap();
        let own = desktop.conn.set_selection_owner(panel, tray, 0u32).unwrap();
        own.check().unwrap();
        wait_for_log(&mut quill_app, &home, "the message is taken back");
        let gone = desktop.conn.destroy_window(panel).unwrap();
        gone.check().unwrap();
    }

    /// The dialog needs GTK while the caller waits, as the main thread does for
    /// "Export".
    #[test]
    fn a_file_dialog_opens_while_there_is_a_tray_icon() {
        const ESCAPE: u32 = 0xff1b;
        desktop();
        let tray = TrayService::new(TRAY_ICON_PNG).expect("build tray");
        let (tx, answer) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(rfd::FileDialog::new().save_file());
        });
        wait_until("the dialog is in front", || {
            desktop().active_pid() == Some(std::process::id())
        });
        let mut answered = None;
        repeat_until(
            "Escape closes the dialog",
            || desktop().press(&[ESCAPE]),
            || {
                answered = answer.try_recv().ok();
                answered.is_some()
            },
        );
        assert_eq!(answered, Some(None), "nothing was chosen");
        drop(tray);
    }

    #[test]
    fn quill_says_what_it_cannot_do_on_wayland() {
        desktop();
        let home = quill_home("wayland");
        let mut command = quill(&home);
        // The X server is there for old apps only.
        command.env("XDG_SESSION_TYPE", "wayland");
        let mut quill_app = App::start(&mut command, &home.0);
        wait_for_log(&mut quill_app, &home, "choose an X11 (Xorg) session");
        let pid = Some(quill_app.0.id());
        wait_until("the workspace is in front", || {
            desktop().active_pid() == pid
        });
        assert!(!log(&home).contains("overlay hotkey registered"));
    }

    /// Silent at login, but not when the user opens a window and wonders why the
    /// shortcut does nothing.
    #[test]
    fn a_start_at_login_on_wayland_is_told_when_the_user_opens_a_window() {
        desktop();
        let home = quill_home("wayland-login");
        let mut command = quill(&home);
        command.env("XDG_SESSION_TYPE", "wayland");
        command.env("DESKTOP_AUTOSTART_ID", "smoke");
        let mut quill_app = App::start(&mut command, &home.0);
        wait_for_log(&mut quill_app, &home, "this desktop has no tray");
        assert!(log(&home).contains("at_login=true"), "{}", log(&home));
        assert!(!log(&home).contains("told the user"), "{}", log(&home));

        let open_again = || {
            let mut second = App::start(&mut quill(&home), &home.0);
            wait_until("the second copy ends", || {
                second.0.try_wait().unwrap().is_some()
            });
        };
        open_again();
        wait_for_log(&mut quill_app, &home, "choose an X11 (Xorg) session");
        open_again();
        wait_until("Quill is opened twice", || {
            log(&home).matches("Quill was started again").count() == 2
        });
        // Time for a second message.
        std::thread::sleep(Duration::from_secs(1));
        let told = log(&home).matches("told the user").count();
        assert_eq!(told, 1, "{}", log(&home));
    }

    #[test]
    fn quill_ends_with_a_message_where_no_desktop_is() {
        // None at all, and one that does not answer.
        for display in [None, Some(":4242")] {
            let home = quill_home("no-display");
            let mut command = quill(&home);
            command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
            command.envs(display.map(|display| ("DISPLAY", display)));
            command.stderr(Stdio::piped());
            let mut quill_app = App::start(&mut command, &home.0);
            wait_until("Quill ends", || quill_app.0.try_wait().unwrap().is_some());
            // A crash has a signal instead of a code.
            assert_eq!(quill_app.0.wait().unwrap().code(), Some(1), "{display:?}");
            let mut stderr = quill_app.0.stderr.take().unwrap();
            let said = std::io::read_to_string(&mut stderr).unwrap();
            assert!(said.contains("needs a graphical desktop"), "{said}");
            assert!(!said.contains("panicked"), "{said}");
        }
    }
}
