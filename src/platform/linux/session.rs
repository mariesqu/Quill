//! Which kind of desktop this is, and what the user has to know about it.

use std::sync::OnceLock;

use anyhow::Result;

use super::rules::{self, Plain, Session};
use super::x11::x11;
use crate::platform::replace::Unsure;

/// Does not change while Quill runs.
pub fn current() -> Session {
    static SESSION: OnceLock<Session> = OnceLock::new();
    *SESSION.get_or_init(|| {
        let is_set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let wayland_display = is_set("WAYLAND_DISPLAY") || is_set("WAYLAND_SOCKET");
        let wayland_type = std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland");
        let x11_answers = match x11() {
            Ok(_) => true,
            Err(e) => {
                tracing::info!("no X server: {e:#}");
                false
            }
        };
        let session = rules::session(wayland_display, wayland_type, x11_answers);
        tracing::info!(?session, "desktop");
        session
    })
}

/// Fails with `otherwise` if this is no X11 session.
pub fn require_x11(otherwise: &str) -> Result<()> {
    if current() != Session::X11 {
        return Err(plain(otherwise));
    }
    Ok(())
}

/// Fails if Quill cannot show a window.
pub fn check_desktop() -> Result<()> {
    if current() == Session::NoDisplay {
        return Err(plain(rules::NO_DISPLAY));
    }
    Ok(())
}

/// What Quill cannot do in this session.
pub fn notice() -> Option<&'static str> {
    (current() == Session::Wayland).then_some(rules::ON_WAYLAND)
}

/// Whether the desktop has started Quill at login, and not the user.
pub fn started_at_login() -> bool {
    let read = |path: String| std::fs::read_to_string(path).unwrap_or_default();
    rules::is_start_at_login(
        std::env::var_os("DESKTOP_AUTOSTART_ID").is_some(),
        &read("/proc/self/cgroup".into()),
        read(format!(
            "/proc/{}/comm",
            std::os::unix::process::parent_id()
        ))
        .trim(),
    )
}

/// An error in words for the user.
pub fn plain(message: impl Into<String>) -> anyhow::Error {
    Plain(message.into()).into()
}

/// `error` if it is for the user. Everything else is technical and goes to the
/// log.
pub fn for_user(error: anyhow::Error) -> anyhow::Error {
    if error.is::<Plain>() || error.is::<Unsure>() {
        return error;
    }
    tracing::warn!("X11: {error:#}");
    plain("the desktop did not answer as expected. Try again")
}
