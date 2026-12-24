use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppContext {
    pub app: String,
    pub tone: String,
    pub hint: String,
}

const APP_MAP: &[(&str, &str, &str)] = &[
    ("mail", "professional", "email"),
    ("outlook", "professional", "email"),
    ("thunderbird", "professional", "email"),
    ("gmail", "professional", "email"),
    ("spark", "professional", "email"),
    ("code", "technical", "code editor"),
    ("vscode", "technical", "code editor"),
    ("nvim", "technical", "code editor"),
    ("vim", "technical", "code editor"),
    ("emacs", "technical", "code editor"),
    ("intellij", "technical", "code editor"),
    ("xcode", "technical", "code editor"),
    ("terminal", "technical", "terminal"),
    ("iterm", "technical", "terminal"),
    ("alacritty", "technical", "terminal"),
    ("wezterm", "technical", "terminal"),
    ("cmd", "technical", "terminal"),
    ("powershell", "technical", "terminal"),
    ("chrome", "casual", "browser"),
    ("firefox", "casual", "browser"),
    ("safari", "casual", "browser"),
    ("arc", "casual", "browser"),
    ("edge", "casual", "browser"),
    ("slack", "casual", "chat"),
    ("discord", "casual", "chat"),
    ("telegram", "casual", "chat"),
    ("whatsapp", "casual", "chat"),
    ("teams", "professional", "meeting"),
    ("zoom", "professional", "meeting"),
    ("meet", "professional", "meeting"),
    ("word", "formal", "document"),
    ("docs", "formal", "document"),
    ("pages", "formal", "document"),
    ("notion", "neutral", "notes"),
    ("obsidian", "neutral", "notes"),
    ("bear", "neutral", "notes"),
    ("jira", "professional", "project management"),
    ("linear", "professional", "project management"),
    ("asana", "professional", "project management"),
];

pub fn get_active_context() -> AppContext {
    let app_name = detect_active_app().to_lowercase();
    for (key, tone, hint) in APP_MAP {
        if app_name.contains(key) {
            return AppContext {
                app: app_name,
                tone: tone.to_string(),
                hint: hint.to_string(),
            };
        }
    }
    AppContext {
        app: app_name,
        tone: "neutral".into(),
        hint: "general".into(),
    }
}

#[cfg(target_os = "windows")]
fn detect_active_app() -> String {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    // Always resolve via the process image name, never via the window title.
    // Titles like "How to use Gmail — Arc" would false-match our APP_MAP,
    // whereas image names like "chrome.exe" / "Code.exe" are stable and
    // unambiguous. This matches the intent of the APP_MAP keys.
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.is_invalid() {
            return String::new();
        }

        let mut pid = 0u32;
        let _tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        process_name_for_pid(pid)
    }
}

#[cfg(target_os = "windows")]
fn process_name_for_pid(pid: u32) -> String {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };

        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let query_result =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);

        // If the query failed, don't pretend we have a name — return empty so
        // the caller falls back to the neutral context (rather than matching
        // zeroed buffer contents against APP_MAP).
        if query_result.is_err() || len == 0 {
            return String::new();
        }

        let name = OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .to_string();
        std::path::Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or(name)
    }
}

#[cfg(target_os = "macos")]
fn detect_active_app() -> String {
    crate::platform::macos::apps::frontmost_name().unwrap_or_else(|e| {
        tracing::debug!("frontmost app name unavailable: {e:#}");
        String::new()
    })
}

#[cfg(target_os = "linux")]
fn detect_active_app() -> String {
    // The name of the app, never the title of the window: a tab "How to use
    // Outlook" would match two entries of APP_MAP.
    crate::platform::linux::apps::active_name().unwrap_or_else(|e| {
        tracing::debug!("active app unavailable: {e:#}");
        String::new()
    })
}

// ---------------------------------------------------------------------------
// Trait implementation
// ---------------------------------------------------------------------------

use super::traits::ContextProbe;

/// Production implementation of `ContextProbe`. Wraps the existing
/// `get_active_context` free function.
#[derive(Default)]
pub struct Context;

impl ContextProbe for Context {
    fn active_context(&self) -> AppContext {
        get_active_context()
    }
}
