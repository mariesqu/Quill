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

#[test]
fn hotkey_service_round_trip() {
    // Register → unregister → re-register a different combo.
    // Verifies that the GlobalHotKeyManager holds a registration through
    // a full lifecycle without leaking the combo.
    let mut service = HotkeyService::new().expect("create HotkeyService");
    service
        .register("Ctrl+Alt+F12")
        .expect("register 1st hotkey");
    service.unregister();
    service
        .register("Ctrl+Alt+F11")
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

    service.stop();
    std::thread::sleep(Duration::from_millis(50));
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
