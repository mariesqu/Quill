//! The decisions of the Linux backend, apart from the X server. Only the
//! standard library is used here, so that the tests run on every system.

use std::time::Duration;

// ── The desktop ───────────────────────────────────────────────────────────────

/// What kind of desktop Quill was started on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    X11,
    /// Apps are kept apart: none can see a shortcut, a selection or a key press
    /// of another one. An X server may be there too, for old apps, but it only
    /// knows those.
    Wayland,
    NoDisplay,
}

/// `wayland_display`: there is a Wayland socket to connect to. `wayland_type`:
/// the login says that it is a Wayland session. `x11_answers`: there is an X
/// server.
pub fn session(wayland_display: bool, wayland_type: bool, x11_answers: bool) -> Session {
    match (wayland_display, x11_answers) {
        (true, _) => Session::Wayland,
        (false, false) => Session::NoDisplay,
        (false, true) if wayland_type => Session::Wayland,
        (false, true) => Session::X11,
    }
}

pub const NO_DISPLAY: &str = "Quill needs a graphical desktop, and there is none here. \
     Start it from your desktop, not from a text console or over SSH.";
/// Shown when Quill starts.
pub const ON_WAYLAND: &str = "This is a Wayland session, where Quill cannot see the shortcut, \
     read selected text or paste. For that, log out and choose an X11 (Xorg) session, if your system has one. \
     Here you can paste a text into Write and copy the result.";
pub const NO_TRAY: &str = "This desktop shows no Quill icon. To see this window again, open \
     Quill again. To quit, press Ctrl+Q here.";
pub const NO_SHORTCUT: &str = "The shortcut needs an X11 session.";
pub const KEPT_BY_THE_SERVER: &str =
    "The system uses it to switch to another screen. Choose another one.";
pub const NO_READING: &str = "this needs an X11 session. Copy the text and paste it here";
/// Nothing was pressed, so nothing can arrive.
pub const NO_KEYS: &str = "Quill could not press the keys for Paste, so the text was not \
     inserted. Press Copy and paste the text yourself";
pub const NO_PASTING: &str = "this needs an X11 session. Press Copy and paste the text yourself";

/// Time for the panel to start before anything is said about it. After that it
/// is looked for as long as `launch::TRAY_LOOK_AGAIN`, and the message goes when
/// it comes.
const TRAY_PATIENCE: Duration = Duration::from_secs(3);

/// Whether to tell the user that this desktop shows no icon. `None`: wait.
///
/// Who has started Quill by hand waits for something to happen. At login a
/// window would only be in the way, every day.
pub fn no_tray(waited: Duration, at_login: bool) -> Option<bool> {
    if at_login {
        return Some(false);
    }
    (waited >= TRAY_PATIENCE).then_some(true)
}

/// Whether the desktop has started Quill at login. `has_autostart_id`:
/// `DESKTOP_AUTOSTART_ID` is set, as GNOME, MATE and Cinnamon do. `cgroup`: of
/// this process; see [`is_own_autostart`]. `parent`: the
/// name of the program that has started this one, with at most 15 characters.
pub fn is_start_at_login(has_autostart_id: bool, cgroup: &str, parent: &str) -> bool {
    const SESSIONS: [&str; 8] = [
        "cinnamon-sessio",
        "gnome-session",
        "ksmserver",
        "lxqt-session",
        "lxsession",
        "mate-session",
        "plasma_session",
        "xfce4-session",
    ];
    has_autostart_id
        || is_own_autostart(cgroup)
        || SESSIONS.iter().any(|session| parent.starts_with(session))
}

/// Whether systemd has started Quill at login. It names the unit after the
/// autostart entry: "app-quill@autostart.service" for "quill.desktop".
///
/// What an app starts stays in its unit. So a launcher or a terminal that was
/// started at login passes its own name on to a Quill that the user has opened
/// from there.
fn is_own_autostart(cgroup: &str) -> bool {
    // systemd writes "-" as "\x2d".
    let is_quill = |entry: &str| {
        let entry = entry.replace(r"\x2d", "-");
        let mut words = entry.split(['.', '-', '_']);
        words.any(|word| word.eq_ignore_ascii_case("quill"))
    };
    let mut units = cgroup.split(['/', '\n']);
    units.any(|unit| {
        let entry = unit.strip_prefix("app-");
        let entry = entry.and_then(|unit| unit.strip_suffix("@autostart.service"));
        entry.is_some_and(is_quill)
    })
}

/// An error in words for the user. Every other one is technical.
#[derive(Debug, Clone, PartialEq)]
pub struct Plain(pub String);

impl std::fmt::Display for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Plain {}

// ── Apps ──────────────────────────────────────────────────────────────────────

/// The app behind a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    /// The part of the window id that the X server gives to one connection.
    pub base: u32,
    /// The process, if it is known.
    pub pid: Option<u32>,
}

impl Client {
    /// Apps own selections with hidden windows, often without a process id. But
    /// they are made over the same connection, or at least by the same process.
    pub fn is_same(&self, other: &Self) -> bool {
        self.base == other.base || (self.pid.is_some() && self.pid == other.pid)
    }
}

/// What is known about a new content of the clipboard after Quill's Ctrl+C.
#[derive(Debug, PartialEq, Eq)]
pub enum Copy {
    /// The app has done what Quill asked for. The old content comes back.
    Ours,
    /// It stays.
    Theirs,
}

/// `user_acted`: a key or mouse button was pressed since the Ctrl+C.
pub fn whose_copy(owner: &Client, target: &Client, user_acted: bool) -> Copy {
    if owner.is_same(target) && !user_acted {
        Copy::Ours
    } else {
        Copy::Theirs
    }
}

/// What is known about a paste.
#[derive(Debug, PartialEq, Eq)]
pub enum Paste {
    Taken,
    /// The target has begun to read a long text and has not finished.
    Unfinished,
    /// A program has read the text that cannot be told apart from the target.
    Unknown,
    /// The target has not read it. Maybe it does not want to, or it hangs.
    NotTaken,
}

/// `readers`: who has read the text since the Ctrl+V. `managers`: who had read
/// it before, as clipboard managers do. `is_reading`: a long text is on its way
/// to the target.
pub fn paste_result(
    readers: &[Client],
    managers: &[Client],
    target: &Client,
    own_pid: u32,
    is_reading: bool,
) -> Paste {
    let is_manager = |reader: &Client| {
        reader.pid == Some(own_pid) || managers.iter().any(|manager| manager.is_same(reader))
    };
    if readers.iter().any(|reader| reader.is_same(target)) {
        Paste::Taken
    } else if is_reading {
        Paste::Unfinished
    } else if readers.iter().all(is_manager) {
        Paste::NotTaken
    } else {
        Paste::Unknown
    }
}

/// Longest wait for the target to ask for the text, or for its next part.
const PASTE_ANSWER: Duration = Duration::from_secs(3);
/// Longest wait for a text that is on its way. A capture has to wait as well.
const PASTE_LIMIT: Duration = Duration::from_secs(10);

/// How much longer to wait for the target to take the text. `None` if it is
/// time to give up. `since_part`: the target has taken a part of a long text
/// then, and the rest is on its way.
pub fn paste_wait(since_paste: Duration, since_part: Option<Duration>) -> Option<Duration> {
    let answer = PASTE_ANSWER.saturating_sub(since_part.unwrap_or(since_paste));
    let left = answer.min(PASTE_LIMIT.saturating_sub(since_paste));
    (!left.is_zero()).then_some(left)
}

/// Time without a request of the target until it has all it wants of the pasted
/// text. Apps ask several times, for several formats.
pub const PASTE_QUIET: Duration = Duration::from_millis(300);
/// The old content comes back this long after the first request, even if the
/// target keeps asking: some apps look at the clipboard all the time.
pub const PASTE_LONGEST: Duration = Duration::from_secs(2);

/// What an app has done since Quill has sent it a Ctrl+V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch {
    /// Nothing. The Ctrl+V may still be waiting for it, however long it hangs.
    Waiting,
    /// It has read the text. The times since the first and the last request.
    Asked { first: Duration, last: Duration },
    /// Its window is gone, and what was sent there with it.
    Gone,
}

/// When the user's own content may be on the clipboard again.
#[derive(Debug, PartialEq, Eq)]
pub enum Restore {
    Now,
    In(Duration),
    /// An app may still paste, and would get it. That could be a password.
    Unknown,
}

/// Requests of other apps do not count. A clipboard manager that looks often
/// would keep the user's content away for good.
pub fn restore(targets: impl IntoIterator<Item = Fetch>) -> Restore {
    let mut left = Duration::ZERO;
    for target in targets {
        match target {
            Fetch::Waiting => return Restore::Unknown,
            Fetch::Gone => {}
            Fetch::Asked { first, last } => {
                let quiet = PASTE_QUIET.saturating_sub(last);
                left = left.max(quiet.min(PASTE_LONGEST.saturating_sub(first)));
            }
        }
    }
    if left.is_zero() {
        Restore::Now
    } else {
        Restore::In(left)
    }
}

/// Terminals whose names do not have "term" in them.
const TERMINALS: [&str; 24] = [
    "alacritty",
    "blackbox",
    "contour",
    "dev.warp.warp",
    "foot",
    "ghostty",
    "guake",
    "hyper",
    "kgx",
    "kitty",
    "konsole",
    "org.gnome.console",
    "org.gnome.ptyxis",
    "ptyxis",
    "rio",
    "rxvt",
    "sakura",
    "st",
    "tabby",
    "tilda",
    "tilix",
    "urxvt",
    "xfce4-terminal",
    "yakuake",
];

/// Whether Ctrl+C would stop a program in this window. `names` are the two of
/// `WM_CLASS`, and the one of the process.
pub fn is_terminal<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    names.into_iter().any(|name| {
        let name = name.to_lowercase();
        let last = name.rsplit('.').next().unwrap_or(&name);
        name.contains("term") || TERMINALS.contains(&name.as_str()) || TERMINALS.contains(&last)
    })
}

/// A window and its process in one number, because X servers use the numbers of
/// closed windows again.
pub fn pack(window: u32, pid: Option<u32>) -> isize {
    ((i64::from(pid.unwrap_or(0)) << 32) | i64::from(window)) as isize
}

pub fn unpack(target: isize) -> (u32, Option<u32>) {
    let target = target as i64;
    let pid = (target >> 32) as u32;
    (target as u32, (pid != 0).then_some(pid))
}

// ── Clipboard formats ─────────────────────────────────────────────────────────

/// Requests to the owner, which are no content.
const NOT_CONTENT: [&str; 7] = [
    "TARGETS",
    "MULTIPLE",
    "TIMESTAMP",
    "SAVE_TARGETS",
    "DELETE",
    "INSERT_SELECTION",
    "INSERT_PROPERTY",
];

/// How much a format matters. Apps offer one picture in ten formats and
/// convert it for each, so all but the best come last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Worth {
    Main,
    Spare,
}

/// The formats to save out of `offered`, the most important first, as indices.
pub fn formats_to_save(offered: &[String]) -> Vec<(usize, Worth)> {
    let has_png = offered.iter().any(|name| name == "image/png");
    let mut formats: Vec<_> = offered
        .iter()
        .enumerate()
        .filter(|(i, name)| !NOT_CONTENT.contains(&name.as_str()) && !offered[..*i].contains(name))
        .map(|(i, name)| {
            let is_spare = has_png && name.starts_with("image/") && name != "image/png";
            (i, if is_spare { Worth::Spare } else { Worth::Main })
        })
        .collect();
    formats.sort_by_key(|(_, worth)| *worth);
    formats
}

/// What the app has copied.
#[derive(Debug, PartialEq, Eq)]
pub enum Copied {
    /// The index of the best format to read it in.
    Text(usize),
    Files,
    Image,
    Nothing,
}

const TEXT_FORMATS: [&str; 5] = [
    "UTF8_STRING",
    "text/plain;charset=utf-8",
    "text/plain;charset=UTF-8",
    "STRING",
    "text/plain",
];

pub fn what_was_copied(offered: &[String]) -> Copied {
    let is_file = |name: &String| name == "text/uri-list" || name.ends_with("-copied-files");
    // Browsers offer the address of a link they copy as a file as well.
    let is_web = offered.iter().any(|name| name == "text/x-moz-url");
    if offered.iter().any(is_file) && !is_web {
        return Copied::Files;
    }
    let position = |wanted: &&str| offered.iter().position(|name| name == wanted);
    if let Some(text) = TEXT_FORMATS.iter().find_map(position) {
        return Copied::Text(text);
    }
    if offered.iter().any(|name| name.starts_with("image/")) {
        return Copied::Image;
    }
    Copied::Nothing
}

/// `STRING` is Latin-1 by definition, everything else here is UTF-8. Some apps
/// add a zero at the end.
pub fn decode(format: &str, data: &[u8]) -> String {
    let text = if format == "STRING" {
        data.iter().map(|byte| char::from(*byte)).collect()
    } else {
        String::from_utf8_lossy(data).into_owned()
    };
    text.trim_end_matches('\0').to_owned()
}

// ── Keys ──────────────────────────────────────────────────────────────────────

/// What one key types, for every layout ("group") of the keyboard.
#[derive(Debug, Clone, Default)]
pub struct Key {
    pub code: u8,
    /// For each layout, the symbols without and with Shift, and so on.
    pub groups: Vec<Vec<u32>>,
}

impl Key {
    /// A key may know fewer layouts than the keyboard has.
    fn group(&self, group: usize) -> usize {
        group % self.groups.len().max(1)
    }

    fn types(&self, group: usize, symbol: u32) -> bool {
        let symbols = self.groups.get(self.group(group));
        symbols.is_some_and(|symbols| symbols.first() == Some(&symbol))
    }
}

/// The key that types `symbol`, and the layout to switch to for it if the
/// `active` one has no such key.
pub fn find_key(keys: &[Key], symbol: u32, active: usize) -> Option<(u8, Option<usize>)> {
    if let Some(key) = keys.iter().find(|key| key.types(active, symbol)) {
        return Some((key.code, None));
    }
    let layouts = keys.iter().map(|key| key.groups.len()).max().unwrap_or(0);
    (0..layouts).find_map(|group| {
        let key = keys.iter().find(|key| key.types(group, symbol))?;
        Some((key.code, Some(group)))
    })
}

/// The key that has `symbol` anywhere, such as a digit that needs Shift.
pub fn find_key_with(keys: &[Key], symbol: u32) -> Option<u8> {
    let plain = find_key(keys, symbol, 0).map(|(code, _)| code);
    plain.or_else(|| {
        let has = |key: &&Key| key.groups.iter().flatten().any(|s| *s == symbol);
        keys.iter().find(has).map(|key| key.code)
    })
}

/// The keys of a shortcut could not all be pressed.
#[derive(Debug, PartialEq, Eq)]
pub struct KeysFailed<E> {
    pub error: E,
    /// Some were, and the app may have got them all. Otherwise it has got none.
    pub any_pressed: bool,
}

impl<E> KeysFailed<E> {
    pub fn before_any(error: impl Into<E>) -> Self {
        Self {
            error: error.into(),
            any_pressed: false,
        }
    }
}

/// Press `letter` while `held` are down. They are released even when a key
/// fails: left held, they would turn everything typed into shortcuts.
pub fn press_while_held<E>(
    held: &[u8],
    letter: u8,
    mut send: impl FnMut(u8, bool) -> Result<(), E>,
) -> Result<(), KeysFailed<E>> {
    let mut result = Ok(());
    let mut down = Vec::new();
    for code in held.iter().chain([&letter]) {
        result = send(*code, true);
        if result.is_err() {
            break;
        }
        down.push(*code);
    }
    let any_pressed = !down.is_empty();
    for code in down.into_iter().rev() {
        result = result.and(send(code, false));
    }
    result.map_err(|error| KeysFailed { error, any_pressed })
}

/// Whether the X server keeps this key press for itself, because `key` switches
/// to another console with it: on nearly every PC that is Ctrl+Alt with F1 to
/// F12. No app ever gets such a press, not even one that has reserved it. With
/// Shift, the key types what it always does.
pub fn is_kept_by_the_server(key: &Key, control: bool, alt: bool, shift: bool) -> bool {
    const SWITCH_CONSOLE: std::ops::RangeInclusive<u32> = 0x1008_fe01..=0x1008_fe0c;
    const END_THE_SERVER: u32 = 0xfed5;
    let is_command = |symbol: &u32| SWITCH_CONSOLE.contains(symbol) || *symbol == END_THE_SERVER;
    control && alt && !shift && key.groups.iter().flatten().any(is_command)
}

/// After a keyboard change, a shortcut may be taken on its new key. When to try
/// again after so many `failures`.
pub fn shortcut_retry(failures: u32) -> Duration {
    Duration::from_secs(if failures <= 1 { 1 } else { 10 })
}

/// The shortcut could not be taken once more after so many `failures`. How many
/// there are now, and whether to tell the user. One keyboard change comes as
/// several messages of the X server, which count as one failure together.
pub fn shortcut_failed(failures: u32, keyboard_has_changed: bool) -> (u32, bool) {
    if keyboard_has_changed {
        return (failures.max(1), false);
    }
    (failures + 1, failures == 1)
}

/// Whether one of `codes` is down in the bit map of the X server.
pub fn any_down(keymap: &[u8; 32], codes: impl IntoIterator<Item = u8>) -> bool {
    codes
        .into_iter()
        .any(|code| code != 0 && keymap[usize::from(code / 8)] & (1 << (code % 8)) != 0)
}

// ── Screens ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    fn common(&self, other: &Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    fn size(&self) -> i64 {
        let width = i64::from(self.right) - i64::from(self.left);
        let height = i64::from(self.bottom) - i64::from(self.top);
        width.max(0) * height.max(0)
    }

    fn distance(&self, other: &Self) -> i64 {
        let gap = |a: i32, b: i32| (i64::from(a) - i64::from(b)).max(0);
        let dx = gap(other.left, self.right) + gap(self.left, other.right);
        let dy = gap(other.top, self.bottom) + gap(self.top, other.bottom);
        dx * dx + dy * dy
    }
}

/// The part of the monitor with most of `rect`, or the nearest one, that panels
/// leave free. `free` is one area for all monitors together: that is all a
/// window manager tells. It is not used where it cannot be right.
pub fn work_area(monitors: &[Area], free: Option<Area>, rect: Area) -> Option<Area> {
    let monitor = monitors.iter().min_by_key(|monitor| {
        let shown = monitor.common(&rect).size();
        (std::cmp::Reverse(shown), monitor.distance(&rect))
    })?;
    let area = free.map(|free| monitor.common(&free));
    let is_plausible = |area: &Area| area.size() * 2 >= monitor.size();
    Some(area.filter(is_plausible).unwrap_or(*monitor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_x_server_for_old_apps_does_not_make_wayland_an_x11_session() {
        for (display, kind, x11, expected) in [
            (false, false, true, Session::X11),
            (true, true, true, Session::Wayland),
            (true, false, false, Session::Wayland),
            (false, true, true, Session::Wayland),
            (false, false, false, Session::NoDisplay),
            (false, true, false, Session::NoDisplay),
        ] {
            assert_eq!(session(display, kind, x11), expected);
        }
    }

    #[test]
    fn messages_are_short_and_say_what_to_do() {
        for (message, todo) in [
            (NO_DISPLAY, "Start it from your desktop"),
            (ON_WAYLAND, "choose an X11 (Xorg) session"),
            (NO_TRAY, "open Quill again"),
            (NO_READING, "Copy the text"),
            (NO_PASTING, "Press Copy"),
            (NO_KEYS, "Press Copy"),
        ] {
            assert!(message.contains(todo), "{message}");
            assert!(!message.contains("  "), "{message}");
        }
        // The workspace cuts a message off after 400 characters.
        assert!(ON_WAYLAND.len() + NO_TRAY.len() < 400);
    }

    const EDITOR: Client = Client {
        base: 0x0260_0000,
        pid: Some(70),
    };

    fn client(base: u32, pid: Option<u32>) -> Client {
        Client { base, pid }
    }

    #[test]
    fn a_selection_belongs_to_an_app_by_connection_or_process() {
        assert!(EDITOR.is_same(&client(0x0260_0000, None)));
        assert!(EDITOR.is_same(&client(0x0300_0000, Some(70))));
        assert!(!EDITOR.is_same(&client(0x0300_0000, Some(71))));
        // Two unknown processes are not the same one.
        assert!(!client(1, None).is_same(&client(2, None)));
    }

    #[test]
    fn only_the_copy_quill_asked_for_is_undone() {
        let other = client(0x0300_0000, Some(71));
        assert_eq!(whose_copy(&EDITOR, &EDITOR, false), Copy::Ours);
        assert_eq!(whose_copy(&EDITOR, &EDITOR, true), Copy::Theirs);
        assert_eq!(whose_copy(&other, &EDITOR, false), Copy::Theirs);
    }

    #[test]
    fn a_text_that_nobody_reads_was_not_pasted() {
        let manager = client(0x0400_0000, Some(80));
        let quill = client(0x0500_0000, Some(1));
        let unknown = client(0x0600_0000, Some(81));
        let result = |readers: &[Client], is_reading| {
            paste_result(readers, &[manager], &EDITOR, 1, is_reading)
        };
        assert_eq!(result(&[manager, EDITOR], false), Paste::Taken);
        // It reads everything that is copied, so that says nothing.
        assert_eq!(result(&[quill, manager], false), Paste::NotTaken);
        assert_eq!(result(&[], false), Paste::NotTaken);
        assert_eq!(result(&[manager, unknown], false), Paste::Unknown);
        // A long text is on its way. A manager may have it already.
        assert_eq!(result(&[manager], true), Paste::Unfinished);
        assert_eq!(result(&[EDITOR], true), Paste::Taken, "it asks once more");
    }

    #[test]
    fn a_long_text_gets_more_time_while_the_target_reads_it() {
        let ms = Duration::from_millis;
        // Nobody has asked.
        assert_eq!(paste_wait(ms(0), None), Some(ms(3000)));
        assert_eq!(paste_wait(ms(2999), None), Some(ms(1)));
        assert_eq!(paste_wait(ms(3000), None), None);
        // It goes on, slowly.
        assert_eq!(paste_wait(ms(5000), Some(ms(400))), Some(ms(2600)));
        // It has stopped.
        assert_eq!(paste_wait(ms(5000), Some(ms(3000))), None);
        // Not for ever.
        assert_eq!(paste_wait(ms(9500), Some(ms(0))), Some(ms(500)));
        assert_eq!(paste_wait(PASTE_LIMIT, Some(ms(0))), None);
    }

    #[test]
    fn the_old_content_waits_until_the_target_asks_no_more() {
        let ms = Duration::from_millis;
        let asked = |first, last| Fetch::Asked {
            first: ms(first),
            last: ms(last),
        };
        assert_eq!(restore([asked(0, 0)]), Restore::In(PASTE_QUIET));
        assert_eq!(restore([asked(299, 299)]), Restore::In(ms(1)));
        assert_eq!(restore([asked(300, 300)]), Restore::Now);
        // It asks again and again.
        assert_eq!(restore([asked(1900, 0)]), Restore::In(ms(100)));
        assert_eq!(restore([asked(2000, 0)]), Restore::Now);
    }

    #[test]
    fn an_app_that_may_still_paste_never_gets_the_old_content() {
        let long_ago = Duration::from_secs(3600);
        let done = Fetch::Asked {
            first: long_ago,
            last: long_ago,
        };
        assert_eq!(restore([Fetch::Waiting]), Restore::Unknown);
        // Not even when a later paste into another app went well.
        assert_eq!(restore([Fetch::Waiting, done]), Restore::Unknown);
        assert_eq!(restore([done, Fetch::Gone]), Restore::Now);
        assert_eq!(restore([Fetch::Gone]), Restore::Now);
    }

    #[test]
    fn a_missing_tray_is_told_only_to_who_has_started_quill() {
        let seconds = Duration::from_secs;
        assert_eq!(no_tray(seconds(1), false), None, "the panel may be slow");
        assert_eq!(no_tray(seconds(3), false), Some(true));
        assert_eq!(no_tray(seconds(1), true), Some(false));
    }

    #[test]
    fn a_start_at_login_is_known_by_what_has_started_quill() {
        let by_menu = "0::/user.slice/user@1000.service/app.slice/app-quill-4711.scope";
        let by_login = "0::/user.slice/user@1000.service/app.slice/app-quill@autostart.service";
        assert!(!is_start_at_login(false, by_menu, "systemd"));
        assert!(is_start_at_login(true, by_menu, "systemd"));
        assert!(is_start_at_login(false, by_login, "systemd"));
        let own = |entry| {
            let unit = format!("0::/user.slice/app.slice/app-{entry}@autostart.service");
            is_start_at_login(false, &unit, "systemd")
        };
        for entry in ["Quill", "io.github.mariesqu.Quill", r"quill\x2dat\x2dlogin"] {
            assert!(own(entry), "{entry}");
        }
        // The user has opened Quill from one of these, which systemd had started
        // at login.
        for entry in ["albert", "org.kde.yakuake", r"guake\x2dquillpad", ""] {
            assert!(!own(entry), "{entry}");
        }
        let nested = "1:name=systemd:/a/app-quill@autostart.service/sub\n0::/b";
        assert!(is_start_at_login(false, nested, ""));
        // As long as /proc shows it.
        for parent in ["xfce4-session", "gnome-session-b", "cinnamon-sessio"] {
            assert!(is_start_at_login(false, "", parent), "{parent}");
        }
        for parent in ["bash", "xfce4-panel", "dbus-run-sessio", ""] {
            assert!(!is_start_at_login(false, "", parent), "{parent}");
        }
    }

    #[test]
    fn a_lost_shortcut_is_told_once_and_tried_again() {
        // Three messages about one change, which may not be over yet.
        for failures in [0, 1, 1] {
            assert_eq!(shortcut_failed(failures, true), (1, false));
        }
        assert_eq!(shortcut_retry(1), Duration::from_secs(1));
        assert_eq!(shortcut_failed(1, false), (2, true));
        assert_eq!(shortcut_retry(2), Duration::from_secs(10));
        assert_eq!(shortcut_failed(2, false), (3, false));
        // The next change does not bring it back either.
        assert_eq!(shortcut_failed(2, true), (2, false));
    }

    #[test]
    fn terminals_are_known_by_name() {
        for name in [
            "XTerm",
            "Gnome-terminal",
            "org.wezfurlong.wezterm",
            "konsole",
            "kitty",
            "Alacritty",
            "com.mitchellh.ghostty",
            "st",
            "URxvt",
        ] {
            assert!(is_terminal(["", name]), "{name}");
        }
        for name in ["Mousepad", "firefox", "Code", "steam", "gedit", ""] {
            assert!(!is_terminal([name]), "{name}");
        }
    }

    #[test]
    fn a_target_keeps_its_window_and_process() {
        for target in [(0x0260_0007, Some(4_194_304)), (0x0260_0007, None)] {
            let packed = pack(target.0, target.1);
            if isize::BITS == 64 {
                assert_eq!(unpack(packed), target);
            }
            assert_eq!(unpack(packed).0, target.0);
        }
        assert_eq!(unpack(0), (0, None));
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn every_format_is_saved_and_spare_pictures_last() {
        let offered = names(&[
            "TARGETS",
            "image/bmp",
            "image/png",
            "MULTIPLE",
            "text/html",
            "TIMESTAMP",
            "image/png",
        ]);
        let saved = formats_to_save(&offered);
        let expected = [(2, Worth::Main), (4, Worth::Main), (1, Worth::Spare)];
        assert_eq!(saved, expected);
        let only_bmp = formats_to_save(&names(&["image/bmp"]));
        assert_eq!(only_bmp, [(0, Worth::Main)]);
    }

    #[test]
    fn files_and_pictures_are_no_text() {
        let copied = |formats: &[&str]| what_was_copied(&names(formats));
        assert_eq!(copied(&["STRING", "UTF8_STRING"]), Copied::Text(1));
        assert_eq!(copied(&["text/plain"]), Copied::Text(0));
        assert_eq!(copied(&["UTF8_STRING", "text/uri-list"]), Copied::Files);
        let link = ["text/x-moz-url", "text/uri-list", "UTF8_STRING"];
        assert_eq!(copied(&link), Copied::Text(2));
        assert_eq!(copied(&["TARGETS", "image/png"]), Copied::Image);
        assert_eq!(copied(&["TARGETS"]), Copied::Nothing);
    }

    #[test]
    fn text_is_decoded_by_its_format() {
        assert_eq!(decode("STRING", b"caf\xe9"), "café");
        assert_eq!(decode("UTF8_STRING", "café\0".as_bytes()), "café");
    }

    const C: u32 = 'c' as u32;
    const RUSSIAN_C: u32 = 0x06d3;

    fn key(code: u8, groups: &[&[u32]]) -> Key {
        let groups = groups.iter().map(|g| g.to_vec()).collect();
        Key { code, groups }
    }

    #[test]
    fn a_letter_is_found_on_another_layout() {
        let upper = 'C' as u32;
        let both = [key(38, &[&[0x61]]), key(54, &[&[C, upper], &[RUSSIAN_C]])];
        assert_eq!(find_key(&both, C, 0), Some((54, None)));
        assert_eq!(find_key(&both, C, 1), Some((54, Some(0))));
        // One layout for a key means the same in every layout.
        assert_eq!(find_key(&both, 0x61, 1), Some((38, None)));
        let russian = [key(54, &[&[RUSSIAN_C]])];
        assert_eq!(find_key(&russian, C, 0), None);
        assert_eq!(find_key(&[], C, 0), None);
        // A French keyboard needs Shift for digits.
        let french = [key(10, &[&[0x26, 0x31]])];
        assert_eq!(find_key(&french, 0x31, 0), None);
        assert_eq!(find_key_with(&french, 0x31), Some(10));
    }

    #[test]
    fn a_key_that_switches_consoles_is_no_shortcut() {
        const F10: u32 = 0xffc7;
        let f10 = key(76, &[&[F10, F10, F10, F10, 0x1008_fe0a]]);
        assert!(is_kept_by_the_server(&f10, true, true, false));
        assert!(!is_kept_by_the_server(&f10, true, false, false));
        assert!(!is_kept_by_the_server(&f10, false, true, false));
        assert!(!is_kept_by_the_server(&f10, true, true, true));
        // A keyboard without that, and any other key.
        let plain = key(76, &[&[F10]]);
        assert!(!is_kept_by_the_server(&plain, true, true, false));
        assert!(!is_kept_by_the_server(&key(54, &[&[C]]), true, true, false));
    }

    #[test]
    fn every_key_that_went_down_comes_up_again() {
        let run = |failing: Option<(u8, bool)>| {
            let mut sent = Vec::new();
            let result = press_while_held(&[37, 50], 55, |code, down| {
                if failing == Some((code, down)) {
                    return Err("refused");
                }
                sent.push((code, down));
                Ok(())
            });
            (sent, result.map_err(|e| (e.error, e.any_pressed)))
        };
        let (d, u) = (true, false);
        let all = vec![(37, d), (50, d), (55, d), (55, u), (50, u), (37, u)];
        assert_eq!(run(None), (all, Ok(())));
        let no_letter = vec![(37, d), (50, d), (50, u), (37, u)];
        assert_eq!(run(Some((55, d))), (no_letter, Err(("refused", true))));
        // All were pressed, so the app has got them.
        let no_release = vec![(37, d), (50, d), (55, d), (50, u), (37, u)];
        assert_eq!(run(Some((55, u))), (no_release, Err(("refused", true))));
        // Nothing was, so nothing can arrive.
        assert_eq!(run(Some((37, d))), (vec![], Err(("refused", false))));
    }

    #[test]
    fn held_keys_are_read_from_the_bit_map() {
        let mut keymap = [0; 32];
        keymap[37 / 8] |= 1 << (37 % 8);
        assert!(any_down(&keymap, [50, 37]));
        assert!(!any_down(&keymap, [50, 38]));
        keymap[0] = 1;
        assert!(!any_down(&keymap, [0]), "an empty place in the list");
    }

    fn area(left: i32, top: i32, right: i32, bottom: i32) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn the_work_area_is_the_free_part_of_the_right_monitor() {
        let monitors = [area(0, 0, 1920, 1080), area(1920, 0, 4480, 1440)];
        let free = Some(area(0, 30, 4480, 1440));
        let on_second = area(1900, 100, 2300, 200);
        let expected = Some(area(1920, 30, 4480, 1440));
        assert_eq!(work_area(&monitors, free, on_second), expected);
        let caret = area(100, 50, 100, 60);
        let expected = Some(area(0, 30, 1920, 1080));
        assert_eq!(work_area(&monitors, free, caret), expected);
        // Below the first one, where there is no screen.
        let nowhere = area(100, 1300, 200, 1400);
        assert_eq!(work_area(&monitors, None, nowhere), Some(monitors[0]));
        // Some window managers only tell about the first monitor.
        let first_only = Some(area(0, 30, 1920, 1080));
        let second = work_area(&monitors, first_only, on_second);
        assert_eq!(second, Some(monitors[1]));
        assert_eq!(work_area(&[], free, caret), None);
    }
}
