//! The pencil, the real UI Automation and real key presses, with a text field of
//! another program. The tests take the focus for a few minutes, so don't type
//! while they run.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use quill::platform::caret::{last_input, CaretHookService, FocusEvent};
use quill::platform::focus::is_quill_in_front;
use quill::platform::selection::selected_text_and_bounds;
use quill::platform::uia::Uia;
use quill::ui::pencil_controller::{PencilCmd, PencilController};
use windows::core::{w, BSTR, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::ApplicationInstallationAndServicing::{
    ActivateActCtx, CreateActCtxW, ACTCTXW,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_IsTextPatternAvailablePropertyId,
    UIA_ProviderDescriptionPropertyId, UIA_TextPatternId,
};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_A, VK_CONTROL,
    VK_LEFT, VK_MENU, VK_RIGHT, VK_SHIFT, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClassLongPtrW, GetClassNameW,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetTopWindow, GetWindow, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, RegisterClassW, SendMessageW, SetForegroundWindow,
    TranslateMessage, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD, GCLP_HMODULE, GUITHREADINFO,
    GW_CHILD, GW_HWNDNEXT, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WM_SETFOCUS, WNDCLASSW,
    WS_CHILD, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

/// Longest wait for the other program. Only a failure takes that long.
const LIMIT: Duration = Duration::from_secs(30);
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

// ── Text fields ─────────────────────────────────────────────────────────────

/// Programs with a text field, the best one for the tests first. Not every field
/// tells UI Automation about its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A real app.
    Notepad,
    /// What many editors are made of, in a window of [`text_field`].
    RichEdit,
    /// The simple field of an app with a manifest, as nearly every one has it.
    Edit,
    /// The one of an app without a manifest.
    OldEdit,
    /// A field that shows dots. Quill must not read it.
    Password,
}

const KINDS: [Kind; 4] = [Kind::Notepad, Kind::RichEdit, Kind::Edit, Kind::OldEdit];

/// Kind and title for [`text_field`].
const FIELD_KIND: &str = "QUILL_SMOKE_FIELD";
const FIELD_NAME: &str = "QUILL_SMOKE_NAME";

/// Not a test, but a program with a text field. It runs until it is killed.
#[test]
#[ignore = "the other tests start it"]
fn text_field() {
    let (Ok(kind), Ok(name)) = (std::env::var(FIELD_KIND), std::env::var(FIELD_NAME)) else {
        return;
    };
    extern "C" {
        /// The linker puts it where this program is loaded.
        static __ImageBase: u8;
    }
    let is_rich = kind == format!("{:?}", Kind::RichEdit);
    if is_rich {
        // SAFETY: a library of Windows, which registers the class.
        unsafe { LoadLibraryW(w!("msftedit.dll")) }.expect("the RichEdit control");
    }
    let is_password = kind == format!("{:?}", Kind::Password);
    if is_password || kind == format!("{:?}", Kind::Edit) {
        use_new_controls(&name);
    }
    let field = if is_rich {
        w!("RICHEDIT50W")
    } else {
        w!("EDIT")
    };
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
            &HSTRING::from(name),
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
        let kind_of_edit = if is_password {
            ES_PASSWORD
        } else {
            ES_MULTILINE | ES_AUTOVSCROLL
        };
        let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(kind_of_edit as u32);
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            field,
            &HSTRING::from(TEXT),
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
        // Whether it is the new or the old one.
        let library = HMODULE(GetClassLongPtrW(edit, GCLP_HMODULE) as *mut _);
        let mut path = [0; 300];
        let length = GetModuleFileNameW(library, &mut path) as usize;
        let path = String::from_utf16_lossy(&path[..length]);
        say(&format!("the control {kind} comes from {path}"));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // A simple field may not know it, so its app does that.
            let is_a = msg.message == WM_KEYDOWN && msg.wParam.0 == usize::from(VK_A.0);
            if !is_rich && is_a && GetKeyState(i32::from(VK_CONTROL.0)) < 0 {
                SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Give this thread the common controls 6, as a manifest in the program would.
fn use_new_controls(name: &str) {
    const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Quill.Smoke" version="1.0.0.0"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0" processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;
    let file = std::env::temp_dir().join(format!("{name}.manifest"));
    std::fs::write(&file, MANIFEST).unwrap();
    let path = HSTRING::from(file.as_path());
    let wanted = ACTCTXW {
        cbSize: std::mem::size_of::<ACTCTXW>() as u32,
        lpSource: PCWSTR(path.as_ptr()),
        ..Default::default()
    };
    // SAFETY: the path lives longer than the call. The context stays active as
    // long as the program runs.
    let created = unsafe { CreateActCtxW(&wanted) };
    let _ = std::fs::remove_file(&file);
    let mut cookie = 0;
    // SAFETY: see above.
    unsafe {
        ActivateActCtx(created.expect("the manifest"), &mut cookie).expect("use the manifest");
        LoadLibraryW(w!("comctl32.dll")).expect("the common controls");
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

const TEXT: &str = "Hello smoke";

/// Another program with a text field, ended when dropped.
struct Field {
    kind: Kind,
    /// Part of the title of its window. No other window has it.
    name: String,
    program: Child,
    /// Every Notepad that was there before. It belongs to the user.
    others: Vec<u32>,
    file: Option<PathBuf>,
}

impl Field {
    fn open(kind: Kind) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("quill-smoke-{}-{count}", std::process::id());
        let others = notepads();
        let mut file = None;
        let mut command = if kind == Kind::Notepad {
            let path = std::env::temp_dir().join(format!("{name}.txt"));
            std::fs::write(&path, TEXT).unwrap();
            let windows = std::env::var_os("SystemRoot").expect("where Windows is");
            let mut notepad = Command::new(PathBuf::from(windows).join("System32/notepad.exe"));
            notepad.arg(&path);
            file = Some(path);
            notepad
        } else {
            let mut own = Command::new(std::env::current_exe().unwrap());
            own.args(["--exact", "pencil::text_field", "--ignored", "--nocapture"])
                .arg("--test-threads=1")
                .envs([
                    (FIELD_KIND, format!("{kind:?}")),
                    (FIELD_NAME, name.clone()),
                ]);
            own
        };
        let program = command.stdin(Stdio::null()).spawn().expect("start it");
        Self {
            kind,
            name,
            program,
            others,
            file,
        }
    }

    /// Its window, and the process that has it. That is another one if this
    /// Notepad only calls the one of the Store.
    fn window(&self) -> Option<(HWND, u32)> {
        // SAFETY: plain calls; a window that is gone meanwhile is an error.
        unsafe {
            let mut next = GetTopWindow(None);
            // Not endlessly, because windows change their places.
            for _ in 0..10_000 {
                let window = next.ok()?;
                let mut title = [0; 300];
                let length = GetWindowTextW(window, &mut title).max(0) as usize;
                let title = String::from_utf16_lossy(&title[..length]);
                if title.contains(&self.name) && IsWindowVisible(window).as_bool() {
                    return Some((window, process_of(window)));
                }
                next = GetWindow(window, GW_HWNDNEXT);
            }
        }
        None
    }

    /// Whether this test has started the process.
    fn is_own(&self, pid: u32) -> bool {
        let is_notepad = self.kind == Kind::Notepad;
        pid == self.program.id()
            || (is_notepad && !self.others.contains(&pid) && notepads().contains(&pid))
    }

    /// Bring the text field to the front. Returns whether that works in time.
    fn wait(&mut self) -> bool {
        let started = Instant::now();
        while started.elapsed() < LIMIT {
            if let Some((window, pid)) = self.window() {
                if !self.is_own(pid) {
                    say(&format!("{:?} is in a program of the user", self.kind));
                    return false;
                }
                if foreground() != window {
                    // Windows only allows it to whom has the last input.
                    send(VK_MENU, KEYEVENTF_KEYUP);
                    // SAFETY: a plain call.
                    let _ = unsafe { SetForegroundWindow(window) };
                } else if has_text_focus(pid) {
                    return true;
                }
            } else if self.kind != Kind::Notepad && self.program.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let (window, ended) = (self.window(), self.program.try_wait());
        say(&format!(
            "{:?} has no text field in front; its window: {window:?}, ended: {ended:?}; {}",
            self.kind,
            describe()
        ));
        false
    }

    /// Without a question about the text that was not saved.
    fn end(&mut self) {
        let owner = self.window().map(|(_, pid)| pid);
        if let Some(pid) = owner.filter(|pid| *pid != self.program.id() && self.is_own(*pid)) {
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .status();
        }
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        self.end();
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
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

fn foreground() -> HWND {
    // SAFETY: a plain call.
    unsafe { GetForegroundWindow() }
}

fn process_of(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: without a window, the number stays 0.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// Whether the keyboard is in a text field of this process.
fn has_text_focus(pid: u32) -> bool {
    let is_text = |element: IUIAutomationElement| {
        // SAFETY: an element of UI Automation.
        let (kind, owner) = unsafe { (element.CurrentControlType(), element.CurrentProcessId()) };
        let kinds = [UIA_EditControlTypeId, UIA_DocumentControlTypeId];
        owner.is_ok_and(|owner| owner as u32 == pid) && kind.is_ok_and(|kind| kinds.contains(&kind))
    };
    let focused = Uia::with(|uia| uia.focused_element()).unwrap();
    focused.is_ok_and(is_text)
}

/// The processes of every Notepad.
fn notepads() -> Vec<u32> {
    let mut command = Command::new("tasklist");
    command.args(["/NH", "/FO", "CSV", "/FI", "IMAGENAME eq notepad.exe"]);
    let output = command.output().expect("start tasklist").stdout;
    let output = String::from_utf8_lossy(&output).into_owned();
    let pid = |line: &str| line.split('"').nth(3)?.parse().ok();
    output.lines().filter_map(pid).collect()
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

/// Three ways to ask whether an element has the text pattern. Quill uses the
/// first one.
#[derive(Debug)]
#[allow(dead_code)] // printed
struct Pattern {
    typed: bool,
    untyped: bool,
    property: Result<bool, String>,
}

impl Pattern {
    fn of(element: &IUIAutomationElement) -> Self {
        // SAFETY: an element of UI Automation.
        unsafe {
            let typed = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId);
            let property = element.GetCurrentPropertyValue(UIA_IsTextPatternAvailablePropertyId);
            Self {
                typed: typed.is_ok(),
                untyped: element.GetCurrentPattern(UIA_TextPatternId).is_ok(),
                property: property
                    .and_then(|value| bool::try_from(&value))
                    .map_err(|e| e.to_string()),
            }
        }
    }

    /// Whether Quill gets the wrong answer.
    fn is_contradiction(&self) -> bool {
        let property = self.property.as_ref().is_ok_and(|property| *property);
        self.typed != self.untyped || self.typed != property
    }
}

fn describe_element(element: &IUIAutomationElement) -> String {
    // SAFETY: an element of UI Automation.
    let (class, name, framework, kind, pid, provider) = unsafe {
        (
            element.CurrentClassName(),
            element.CurrentName(),
            element.CurrentFrameworkId(),
            element.CurrentControlType(),
            element.CurrentProcessId().unwrap_or_default() as u32,
            element.GetCurrentPropertyValue(UIA_ProviderDescriptionPropertyId),
        )
    };
    let provider = provider.and_then(|value| BSTR::try_from(&value));
    format!(
        "class {:?}, name {:?}, framework {:?}, type {:?}, process {}\n    {:?}\n    provider {:?}",
        class.map(|text| text.to_string()),
        name.map(|text| text.to_string()),
        framework.map(|text| text.to_string()),
        kind.map(|kind| kind.0),
        process(pid),
        Pattern::of(element),
        provider.map(|text| text.to_string()),
    )
}

/// The window with the keyboard, asked without UI Automation.
fn focused_window() -> HWND {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a local value that says its size. 0 is the thread in front.
    let _ = unsafe { GetGUIThreadInfo(0, &mut info) };
    info.hwndFocus
}

/// What a new object of this class says about [`focused_window`].
fn describe_window(class: &GUID) -> String {
    // SAFETY: `Uia::with` has started COM on this thread.
    let element = unsafe {
        CoCreateInstance::<_, IUIAutomation>(class, None, CLSCTX_INPROC_SERVER)
            .and_then(|automation| automation.ElementFromHandle(focused_window()))
    };
    match element {
        Ok(element) => describe_element(&element),
        Err(e) => format!("nothing: {e}"),
    }
}

/// Everything the pencil depends on.
fn describe() -> String {
    let window = foreground();
    let mut class = [0; 100];
    // SAFETY: plain calls.
    let (length, now) = unsafe { (GetClassNameW(window, &mut class), GetTickCount()) };
    let class = String::from_utf16_lossy(&class[..length.max(0) as usize]);
    let front = process(process_of(window));
    let ago = last_input().map(|input| now.wrapping_sub(input));
    let focused = Uia::with(|uia| {
        let element = match uia.focused_element() {
            Ok(element) => element,
            Err(e) => return format!("nothing: {e:#}"),
        };
        format!(
            "{}\n    Quill: editable {:?}, selected {:?}, at {:?}",
            describe_element(&element),
            uia.is_editable_text(&element),
            uia.selected_text(),
            uia.selection_bounds(),
        )
    });
    let focused = focused.unwrap_or_else(|e| format!("no UI Automation: {e:#}"));
    let (old, new) = (
        describe_window(&CUIAutomation),
        describe_window(&CUIAutomation8),
    );
    format!(
        "\n  in front: class {class:?}, process {front}\n  last input {ago:?} ms ago\n  \
         focus: {focused}\n  its window: {old}\n  its window, CUIAutomation8: {new}"
    )
}

// ── The tests ───────────────────────────────────────────────────────────────

/// What a program with a text field has told.
struct Seen {
    kind: Kind,
    /// The pencil can work there.
    is_usable: bool,
    /// What Quill gets wrong about it.
    contradiction: Option<String>,
}

/// Look at every kind once, and print all of it.
fn survey() -> &'static [Seen] {
    static SEEN: OnceLock<Vec<Seen>> = OnceLock::new();
    SEEN.get_or_init(|| KINDS.into_iter().filter_map(look_at).collect())
}

fn look_at(kind: Kind) -> Option<Seen> {
    let mut field = Field::open(kind);
    if !field.wait() {
        return None;
    }
    let owner = field.window().map(|(_, pid)| pid);
    let is_direct = owner == Some(field.program.id());
    say(&format!("{kind:?}, direct: {is_direct}{}", describe()));
    let (tx, events) = mpsc::channel();
    let _hook = CaretHookService::start(tx).unwrap();
    press(&[VK_CONTROL, VK_A]);
    std::thread::sleep(SECOND);
    let events: Vec<_> = events.try_iter().collect();
    say(&format!("{kind:?}, Ctrl+A: {events:?}{}", describe()));
    let seen = Uia::with(|uia| {
        let element = uia.focused_element().ok()?;
        let pattern = Pattern::of(&element);
        let contradiction = pattern.is_contradiction();
        Some(Seen {
            kind,
            is_usable: uia.is_editable_text(&element).unwrap_or(false),
            contradiction: contradiction.then(|| format!("{kind:?}: {pattern:?}")),
        })
    });
    seen.unwrap()
}

/// A null pointer instead of the pattern looks the same as a wrong question.
/// Every one of these fields tells its text to whom asks in the right way.
#[test]
fn quill_asks_for_the_text_pattern_in_the_right_way() {
    let wrong: Vec<_> = survey()
        .iter()
        .filter_map(|seen| seen.contradiction.as_ref())
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
    let usable = survey().iter().filter(|seen| seen.is_usable);
    let usable: Vec<_> = usable.map(|seen| seen.kind).collect();
    assert_eq!(usable, KINDS);
}

#[test]
fn a_password_is_never_read() {
    let mut field = Field::open(Kind::Password);
    assert!(field.wait(), "see above");
    let pencil = Pencil::start(true);
    pencil.expect(false, "a password");
    press(&[VK_CONTROL, VK_A]);
    std::thread::sleep(2 * SECOND);
    say(&pencil.state());
    assert_eq!(selected(), None);
    assert!(
        pencil.cmds.try_recv().is_err(),
        "the pencil offers to read it"
    );
}

/// What Quill would work with.
fn selected() -> Option<String> {
    selected_text_and_bounds().expect("UI Automation").0
}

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

fn follow_the_keyboard(kind: Kind, has_events: bool) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("quill=debug")
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();
    say(&format!(
        "── {kind:?}, the pencil gets events: {has_events}"
    ));
    let mut field = Field::open(kind);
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
    assert_eq!(selected().as_deref(), Some(TEXT));
    press(&[VK_RIGHT]);
    pencil.expect(false, "an arrow ends the selection");
    assert_eq!(selected(), None);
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
    follow_the_keyboard(Kind::Notepad, false);
}

/// This field has a rectangle for the caret as well.
#[test]
fn the_pencil_follows_the_keyboard_with_the_events_of_windows() {
    follow_the_keyboard(Kind::RichEdit, true);
}
