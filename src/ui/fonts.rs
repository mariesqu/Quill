//! Fonts for the text Quill's own font has no glyphs for.

/// Make Chinese characters and Japanese kanji readable on macOS. Call this
/// first thing in `main`, before other threads and before any window.
///
/// Slint asks the system for a font per script. macOS answers PingFang, which
/// Slint's font list lacks because it is not in a `Fonts` directory, so every
/// Han character was drawn as an empty box. Slint reads this variable once and
/// tries the font after the one a text asks for. Hiragino Sans GB comes with
/// every macOS and has Chinese, kanji and kana.
pub fn add_han_font() {
    const VARIABLE: &str = "SLINT_DEFAULT_FONT";
    const FONT: &str = "/System/Library/Fonts/Hiragino Sans GB.ttc";
    if cfg!(target_os = "macos")
        && std::env::var_os(VARIABLE).is_none()
        && std::path::Path::new(FONT).exists()
    {
        std::env::set_var(VARIABLE, FONT);
    }
}
