//! The pencil, the real UI Automation and real key presses, with a text field of
//! another program. Each test takes the focus for up to a minute, so don't type
//! while they run.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use quill::platform::caret::{last_input, CaretHookService, FocusEvent};
use quill::platform::focus::is_quill_in_front;
use quill::platform::uia::Uia;
use quill::ui::pencil_controller::{PencilCmd, PencilController};
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Accessibility::{
    IUIAutomationElement, IUIAutomationTextPattern, UIA_TextPatternId,
};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_A, VK_CONTROL,
    VK_LEFT, VK_MENU, VK_RIGHT, VK_SHIFT, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClassNameW, GetForegroundWindow,
    GetMessageW, GetWindow, GetWindowThreadProcessId, RegisterClassW, SendMessageW,
    SetForegroundWindow, SetTimer, TranslateMessage, ES_AUTOVSCROLL, ES_MULTILINE, GW_CHILD, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WM_SETFOCUS, WM_TIMER, WNDCLASSW, WS_CHILD,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

/// Longest wait for the other program. Only a failure takes that long.
const LIMIT: Duration = Duration::from_secs(60);
/// The same for the pencil.
const PENCIL_LIMIT: Duration = Duration::from_secs(5);
const SECOND: Duration = Duration::from_secs(1);

/// Also when the test succeeds: `eprintln` is only shown for a failed one.
fn say(line: &str) {
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!("smoke, pencil: {line}\n"),
    );
}

// ── A text field ────────────────────────────────────────────────────────────

const IS_FIELD: &str = "QUILL_SMOKE_FIELD";

/// Not a test, but the program with the text field: a window with a plain EDIT
/// control, which gets its text pattern from UI Automation itself, as in every
/// Win32 app. It runs until it is killed.
#[test]
#[ignore = "the other tests start it"]
fn text_field() {
    if std::env::var_os(IS_FIELD).is_none() {
        return;
    }
    extern "C" {
        /// The linker puts it where this program is loaded.
        static __ImageBase: u8;
    }
    const TAKE_FRONT: usize = 1;
    // SAFETY: plain Win32 calls with values that live long enough. The windows
    // belong to this thread, which also gets their messages.
    unsafe {
        let program = HINSTANCE((&raw const __ImageBase).cast_mut().cast());
        let class = w!("QuillSmoke");
        let registered = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: program,
            lpszClassName: class,
            ..Default::default()
        });
        assert_ne!(registered, 0);
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let window = CreateWindowExW(
            WS_EX_TOPMOST,
            class,
            w!("Quill smoke"),
            style,
            100,
            100,
            500,
            300,
            None,
            None,
            program,
            None,
        )
        .expect("the window");
        let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!("Hello smoke"),
            style,
            0,
            0,
            480,
            250,
            window,
            None,
            program,
            None,
        )
        .expect("the text field");
        let _ = SetFocus(edit);
        SetTimer(window, TAKE_FRONT, 100, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_TIMER && msg.wParam.0 == TAKE_FRONT {
                if GetForegroundWindow() != window && !SetForegroundWindow(window).as_bool() {
                    // Windows only allows it to whom has the last input.
                    send(VK_MENU, KEYEVENTF_KEYUP);
                }
                continue;
            }
            // The control does not know it, so its app does that, as Notepad.
            let is_a = msg.message == WM_KEYDOWN && msg.wParam.0 == usize::from(VK_A.0);
            if is_a && GetKeyState(i32::from(VK_CONTROL.0)) < 0 {
                SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: with the arguments that Windows has given.
    unsafe {
        if message == WM_SETFOCUS {
            if let Ok(edit) = GetWindow(window, GW_CHILD) {
                let _ = SetFocus(edit);
                return LRESULT(0);
            }
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

/// The text box of .NET Framework, for comparison.
const WINFORMS: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$form = New-Object System.Windows.Forms.Form
$form.TopMost = $true
$box = New-Object System.Windows.Forms.TextBox
$box.Multiline = $true
$box.Dock = 'Fill'
$box.Text = 'Hello smoke'
$form.Controls.Add($box)
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 100
$timer.Add_Tick({ if (-not $box.Focused) { $form.Activate(); [void]$box.Focus() } })
$form.Add_Shown({ $timer.Start() })
[void]$form.ShowDialog()
"#;

/// Another program, ended when dropped.
struct Field {
    program: Child,
    script: Option<PathBuf>,
}

impl Field {
    fn edit() -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "pencil::text_field", "--ignored", "--nocapture"])
            .arg("--test-threads=1")
            .envs([(IS_FIELD, "1")]);
        Self::start(command, None)
    }

    fn winforms() -> Self {
        let name = format!("quill-pencil-{}.ps1", std::process::id());
        let script = std::env::temp_dir().join(name);
        std::fs::write(&script, WINFORMS).unwrap();
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script);
        Self::start(command, Some(script))
    }

    fn start(mut command: Command, script: Option<PathBuf>) -> Self {
        let program = command.stdin(Stdio::null()).spawn().expect("start it");
        Self { program, script }
    }

    /// Whether the program has the keyboard, and in a text field.
    fn is_ready(&self) -> bool {
        let is_edit = |element: &IUIAutomationElement| {
            // SAFETY: an element of UI Automation.
            let (class, pid) = unsafe { (element.CurrentClassName(), element.CurrentProcessId()) };
            pid.is_ok_and(|pid| pid as u32 == self.program.id())
                && class.is_ok_and(|class| class.to_string().to_uppercase().contains("EDIT"))
        };
        let focused = Uia::with(|uia| uia.focused_element()).unwrap();
        foreground().1 == self.program.id() && focused.is_ok_and(|e| is_edit(&e))
    }

    /// Returns whether it is ready in time.
    fn wait(&mut self) -> bool {
        let started = Instant::now();
        while !self.is_ready() {
            let ended = self.program.try_wait().unwrap();
            if ended.is_some() || started.elapsed() >= LIMIT {
                let pid = self.program.id();
                say(&format!(
                    "no text field of process {pid}, ended: {ended:?}; {}",
                    describe()
                ));
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    fn end(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        self.end();
        if let Some(script) = &self.script {
            let _ = std::fs::remove_file(script);
        }
    }
}

// ── The keyboard ────────────────────────────────────────────────────────────

fn send(key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) {
    // Without this mark an arrow is one of the number pad, where Shift means
    // something else.
    let is_arrow = key == VK_LEFT || key == VK_RIGHT;
    let mark = if is_arrow {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags | mark,
                ..Default::default()
            },
        },
    };
    // SAFETY: one key event, with its size.
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "{:?}", std::io::Error::last_os_error());
}

/// Press the keys one after the other, and release them.
fn press(keys: &[VIRTUAL_KEY]) {
    for key in keys {
        send(*key, KEYBD_EVENT_FLAGS(0));
    }
    for key in keys.iter().rev() {
        send(*key, KEYEVENTF_KEYUP);
    }
}

// ── What the system looks like ──────────────────────────────────────────────

/// The window in front and its process.
fn foreground() -> (HWND, u32) {
    let mut pid = 0;
    // SAFETY: without a window, the number stays 0.
    let window = unsafe {
        let window = GetForegroundWindow();
        GetWindowThreadProcessId(window, Some(&mut pid));
        window
    };
    (window, pid)
}

/// The line of `tasklist`.
fn process(pid: u32) -> String {
    let mut command = Command::new("tasklist");
    command.args(["/NH", "/FO", "CSV", "/FI", &format!("PID eq {pid}")]);
    let output = command.output().map(|output| output.stdout);
    String::from_utf8_lossy(&output.unwrap_or_default())
        .trim()
        .to_owned()
}

/// Everything the pencil depends on.
fn describe() -> String {
    let (window, pid) = foreground();
    let mut class = [0; 100];
    // SAFETY: plain calls.
    let (length, now) = unsafe { (GetClassNameW(window, &mut class), GetTickCount()) };
    let class = String::from_utf16_lossy(&class[..length as usize]);
    let front = format!("in front: class {class:?}, process {}", process(pid));
    let ago = last_input().map(|input| now.wrapping_sub(input));
    let focused = Uia::with(|uia| {
        let element = match uia.focused_element() {
            Ok(element) => element,
            Err(e) => return format!("nothing has the focus: {e:#}"),
        };
        // SAFETY: an element of UI Automation.
        let (class, name, framework, kind, pid, pattern) = unsafe {
            (
                element.CurrentClassName(),
                element.CurrentName(),
                element.CurrentFrameworkId(),
                element.CurrentControlType(),
                element.CurrentProcessId().unwrap_or_default() as u32,
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId),
            )
        };
        format!(
            "focus: class {:?}, name {:?}, framework {:?}, type {:?}, process {}\n  \
             text pattern: {}, editable: {:?}, selected: {:?}, at {:?}",
            class.map(|text| text.to_string()),
            name.map(|text| text.to_string()),
            framework.map(|text| text.to_string()),
            kind.map(|kind| kind.0),
            process(pid),
            pattern.is_ok(),
            uia.is_editable_text(&element),
            uia.selected_text(),
            uia.selection_bounds(),
        )
    });
    let focused = focused.unwrap_or_else(|e| format!("no UI Automation: {e:#}"));
    format!("\n  {front}\n  {focused}\n  last input {ago:?} ms ago")
}

// ── The tests ───────────────────────────────────────────────────────────────

struct Pencil {
    controller: PencilController,
    cmds: Receiver<PencilCmd>,
    /// What an app tells, whether the pencil gets it or not.
    events: Receiver<FocusEvent>,
    _hook: CaretHookService,
}

impl Pencil {
    fn start(has_events: bool) -> Self {
        let (tx, events) = mpsc::channel();
        let hook = CaretHookService::start(tx).unwrap();
        let (tx, cmds) = mpsc::channel();
        let controller = PencilController::start_with(has_events, move |cmd| tx.send(cmd).is_ok());
        Self {
            controller: controller.unwrap().expect("Windows has a pencil"),
            cmds,
            events,
            _hook: hook.expect("Windows has events"),
        }
    }

    fn state(&self) -> String {
        let (wake_ups, looks) = self.controller.counts();
        format!("{wake_ups} wake-ups and {looks} looks so far{}", describe())
    }

    fn events(&self) -> String {
        let events: Vec<_> = self.events.try_iter().collect();
        let focus = events.iter().filter(|e| **e == FocusEvent::FocusChanged);
        let focus = focus.count();
        let others = events.len() - focus;
        format!("{focus} events of the focus, {others} others")
    }

    /// Wait until the pencil is there, or until it is hidden.
    fn expect(&self, is_there: bool, why: &str) {
        let started = Instant::now();
        while let Some(left) = PENCIL_LIMIT.checked_sub(started.elapsed()) {
            let Ok(cmd) = self.cmds.recv_timeout(left) else {
                break;
            };
            if matches!(cmd, PencilCmd::ShowAt { .. }) == is_there {
                let took = started.elapsed();
                say(&format!("{why}: {cmd:?} after {took:?}; {}", self.events()));
                return;
            }
        }
        let (events, state) = (self.events(), self.state());
        panic!("{why}: expected the pencil to be there: {is_there}; {events}; {state}");
    }

    /// The wake-ups and looks while `act` runs, which takes about `seconds`.
    fn count(&self, what: &str, seconds: u32, act: impl FnOnce()) -> (u64, u64) {
        self.events();
        let (input, before) = (last_input(), self.controller.counts());
        act();
        let after = self.controller.counts();
        let (wake_ups, looks) = (after.0 - before.0, after.1 - before.1);
        let had_input = input != last_input();
        say(&format!(
            "{what}, {seconds} s: {wake_ups} wake-ups, {looks} looks; input: {had_input}; {}",
            self.events()
        ));
        (wake_ups, looks)
    }
}

fn follow_the_keyboard(has_events: bool) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("quill=debug")
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();
    say(&format!("── the pencil gets events: {has_events}"));
    let mut field = Field::edit();
    assert!(field.wait(), "see above");
    assert!(!is_quill_in_front());
    press(&[VK_LEFT]);
    let pencil = Pencil::start(has_events);
    pencil.expect(false, "nothing is selected");
    say(&pencil.state());
    let sleep = std::thread::sleep;

    // Every 250 ms a question, which touches no other app.
    sleep(2 * SECOND);
    let (wake_ups, looks) = pencil.count("just idle", 3, || sleep(3 * SECOND));
    assert!(wake_ups <= 16, "{wake_ups} wake-ups; {}", pencil.state());
    assert!(looks <= 2, "{looks} looks; {}", pencil.state());
    // And rarely, when it has been quiet for ten seconds.
    sleep(8 * SECOND);
    let (wake_ups, looks) = pencil.count("idle", 10, || sleep(10 * SECOND));
    assert!(wake_ups <= 8, "{wake_ups} wake-ups; {}", pencil.state());
    assert!(looks <= 2, "{looks} looks; {}", pencil.state());

    press(&[VK_CONTROL, VK_A]);
    pencil.expect(true, "Ctrl+A after a pause");
    press(&[VK_RIGHT]);
    pencil.expect(false, "an arrow ends the selection");
    press(&[VK_SHIFT, VK_LEFT]);
    pencil.expect(true, "Shift and an arrow");
    press(&[VK_RIGHT]);
    pencil.expect(false, "an arrow ends that as well");

    let typing = || {
        for _ in 0..30 {
            press(&[VK_X]);
            sleep(SECOND / 10);
        }
    };
    let (_, looks) = pencil.count("typing", 3, typing);
    // Asking all the time was 25.
    let most = if has_events { 30 } else { 16 };
    assert!((2..=most).contains(&looks), "{looks} looks while typing");

    press(&[VK_CONTROL, VK_A]);
    pencil.expect(true, "Ctrl+A while the user is active");
    let (_, looks) = pencil.count("visible", 3, || sleep(3 * SECOND));
    assert!((10..=30).contains(&looks), "{looks} looks while visible");
    field.end();
    pencil.expect(false, "the app has ended");

    let started = Instant::now();
    drop(pencil);
    assert!(started.elapsed() < 5 * SECOND, "it hangs");
}

/// Many apps send no event for a selection with the keyboard.
#[test]
fn the_pencil_follows_the_keyboard_in_an_app_that_tells_nothing() {
    follow_the_keyboard(false);
}

#[test]
fn the_pencil_follows_the_keyboard_with_the_events_of_windows() {
    follow_the_keyboard(true);
}

/// Only prints. Without the text pattern an app gets no pencil, and the text box
/// of .NET Framework seems to have none.
#[test]
fn what_a_winforms_text_box_tells() {
    let mut field = Field::winforms();
    if !field.wait() {
        return;
    }
    say(&format!("WinForms{}", describe()));
    let (tx, events) = mpsc::channel();
    let _hook = CaretHookService::start(tx).unwrap();
    press(&[VK_SHIFT, VK_RIGHT]);
    std::thread::sleep(SECOND);
    let events: Vec<_> = events.try_iter().collect();
    say(&format!(
        "WinForms, Shift and an arrow: {events:?}{}",
        describe()
    ));
}
