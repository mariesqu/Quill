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
pub const NO_PASTING: &str = "this needs an X11 session. Press Copy and paste the text yourself";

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

/// How a paste has ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Paste {
    Taken,
    /// The target has begun to read a long text and has not finished.
    Unfinished,
    /// Somebody has read the text, but maybe a clipboard manager.
    Unknown,
    Ignored,
}

/// `readers`: who has read the text since the Ctrl+V. `is_reading`: a long text
/// is on its way to the target.
pub fn paste_result(readers: &[Client], target: &Client, own_pid: u32, is_reading: bool) -> Paste {
    if readers.iter().any(|reader| reader.is_same(target)) {
        Paste::Taken
    } else if is_reading {
        Paste::Unfinished
    } else if readers.iter().any(|reader| reader.pid != Some(own_pid)) {
        Paste::Unknown
    } else {
        Paste::Ignored
    }
}

/// Longest wait for the target to ask for the text, or for its next part.
const PASTE_ANSWER: Duration = Duration::from_secs(3);
/// Longest wait for a text that is on its way. A capture has to wait as well.
pub const PASTE_LIMIT: Duration = Duration::from_secs(10);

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
/// The old content comes back by then, even if the target keeps asking: some
/// apps look at the clipboard all the time.
pub const PASTE_LONGEST: Duration = Duration::from_secs(2);

/// How long to wait until the old content can come back. `None` if it can now.
/// Requests of other apps do not count. A clipboard manager that looks often
/// would keep the user's content away for good.
pub fn restore_in(since_target_asked: Duration, since_paste: Duration) -> Option<Duration> {
    let quiet = PASTE_QUIET.saturating_sub(since_target_asked);
    let left = quiet.min(PASTE_LONGEST.saturating_sub(since_paste));
    (!left.is_zero()).then_some(left)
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
        let result = |readers: &[Client], is_reading| paste_result(readers, &EDITOR, 1, is_reading);
        assert_eq!(result(&[manager, EDITOR], false), Paste::Taken);
        assert_eq!(result(&[quill, manager], false), Paste::Unknown);
        assert_eq!(result(&[quill], false), Paste::Ignored);
        assert_eq!(result(&[], false), Paste::Ignored);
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
        assert_eq!(restore_in(ms(0), ms(0)), Some(PASTE_QUIET));
        assert_eq!(restore_in(ms(299), ms(299)), Some(ms(1)));
        assert_eq!(restore_in(ms(300), ms(300)), None);
        // It asks again and again.
        assert_eq!(restore_in(ms(0), ms(1900)), Some(ms(100)));
        assert_eq!(restore_in(ms(0), PASTE_LONGEST), None);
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
