use std::path::{Path, PathBuf};

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

fn main() {
    // Compile Slint sources. main_window.slint is the compile-entry hub
    // that re-exports every Window, global, and struct used from Rust
    // (OverlayWindow, WorkspaceWindow, PencilWindow, AppBridge, ModeInfo,
    // ChainInfo, ...). slint-build emits Rust code which
    // slint::include_modules!() picks up at build time.
    //
    // Use the "native" style — we paint every widget ourselves from the
    // tokens in theme.slint, so no other style's widgets are needed.
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir =
        PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR for build scripts"));
    let fonts_dir = write_ui_fonts(&manifest_dir.join("resources/fonts"), &out_dir);
    let slint_config = slint_build::CompilerConfiguration::new()
        .with_style("native".into())
        .with_include_paths(vec![fonts_dir]);
    slint_build::compile_with_config("src/ui/slint/main_window.slint", slint_config)
        .expect("slint compilation failed");
    println!("cargo:rerun-if-changed=src/ui/slint");

    let svg_path = manifest_dir.join("resources/icons/plume.svg");

    // Re-run only when the source SVG or this script changes
    println!("cargo:rerun-if-changed={}", svg_path.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/fonts");

    let svg_bytes = std::fs::read(&svg_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", svg_path.display()));

    let tree =
        Tree::from_data(&svg_bytes, &Options::default()).expect("plume.svg is not valid SVG");
    let svg_size = tree.size();

    // ── Tray PNG ──────────────────────────────────────────────────────────
    // Consumed at runtime by `platform/tray.rs` via
    // `include_bytes!(concat!(env!("OUT_DIR"), "/quill-tray-32.png"))`.
    let tray_size: u32 = 32;
    let mut tray_pix = Pixmap::new(tray_size, tray_size).expect("allocate tray pixmap");
    let tray_transform = Transform::from_scale(
        tray_size as f32 / svg_size.width(),
        tray_size as f32 / svg_size.height(),
    );
    resvg::render(&tree, tray_transform, &mut tray_pix.as_mut());
    let tray_png_path = out_dir.join("quill-tray-32.png");
    std::fs::write(
        &tray_png_path,
        tray_pix.encode_png().expect("encode quill-tray-32.png"),
    )
    .expect("write quill-tray-32.png");

    // ── Multi-size .ico for the Windows exe resource ──────────────────────
    // Rendered at every standard Windows icon size so Explorer, taskbar,
    // Alt-Tab picker, and the MSI installer all have a crisp glyph to
    // sample. The .ico is embedded into the exe via winresource below;
    // runtime Slint window taskbar icons are set separately by each
    // Window's `icon: @image-url(...)` declaration.
    let ico_sizes: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
    let mut icon_dir = ico::IconDir::new(ico::ResourceType::Icon);
    for &sz in &ico_sizes {
        let mut pix = Pixmap::new(sz, sz).expect("allocate ico pixmap");
        let t = Transform::from_scale(sz as f32 / svg_size.width(), sz as f32 / svg_size.height());
        resvg::render(&tree, t, &mut pix.as_mut());
        let img = ico::IconImage::from_rgba_data(sz, sz, pix.data().to_vec());
        icon_dir.add_entry(ico::IconDirEntry::encode(&img).expect("encode ico entry"));
    }
    let ico_path = out_dir.join("quill.ico");
    let mut ico_file = std::fs::File::create(&ico_path).expect("create quill.ico");
    icon_dir.write(&mut ico_file).expect("write quill.ico");
    drop(ico_file);

    // ── Embed the .ico into the exe resource table ────────────────────────
    // Check the TARGET OS (not the build host) so cross-compilation from
    // Linux/macOS to Windows still embeds the resource. On a non-Windows
    // target this block is a no-op — the .ico above is still generated
    // because cargo-wix references it for the MSI installer branding.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().expect("ico path must be UTF-8"));
        // Metadata shown in Explorer's Properties dialog and the MSI's
        // Add/Remove Programs entry.
        res.set("ProductName", "Quill");
        res.set("FileDescription", env!("CARGO_PKG_DESCRIPTION"));
        res.set("CompanyName", "Quill");
        res.set("LegalCopyright", "MIT License");
        if let Err(e) = res.compile() {
            // Non-fatal — an exe without the embedded icon still runs.
            // Surface via cargo warning so the developer notices.
            println!("cargo:warning=winresource failed to embed icon: {e}");
        }
    }
}

/// Line height of the UI font, as a multiple of its size: 15px text gets the
/// 24px line of the design.
const LINE_HEIGHT: f32 = 1.6;

/// Write Inter with taller lines to `out_dir/fonts` and return that directory.
///
/// Slint has no line height property; it uses the one the font asks for,
/// which is 1.21 for Inter. The copies are named "Quill", so that an Inter
/// installed on the system is never picked instead of them. Inter's licence
/// allows both changes: it reserves no font name.
fn write_ui_fonts(fonts: &Path, out_dir: &Path) -> PathBuf {
    let dir = out_dir.join("fonts");
    std::fs::create_dir_all(&dir).expect("create the font directory");
    for weight in ["Regular", "SemiBold"] {
        let source = fonts.join(format!("Inter-{weight}.ttf"));
        let mut font = std::fs::read(&source)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", source.display()));
        set_line_height(&mut font);
        std::fs::write(dir.join(format!("Quill-{weight}.ttf")), font).expect("write a UI font");
    }
    dir
}

fn set_line_height(font: &mut [u8]) {
    let u16_at = |f: &[u8], at: usize| u16::from_be_bytes([f[at], f[at + 1]]);
    let u32_at = |f: &[u8], at: usize| u32::from_be_bytes(f[at..at + 4].try_into().unwrap());
    // The table directory: tag, checksum, offset, length.
    let tables = u16_at(font, 4) as usize;
    let table = |f: &[u8], tag: &[u8; 4]| {
        let entry = (0..tables)
            .map(|i| 12 + i * 16)
            .find(|&at| &f[at..at + 4] == tag)
            .unwrap_or_else(|| panic!("the font has no {} table", tag.escape_ascii()));
        let (start, len) = (
            u32_at(f, entry + 8) as usize,
            u32_at(f, entry + 12) as usize,
        );
        (entry, start, len)
    };

    let (_, head, _) = table(font, b"head");
    let (_, hhea, _) = table(font, b"hhea");
    let (_, os2, _) = table(font, b"OS/2");
    let units_per_em = u16_at(font, head + 18);
    let ascent = u16_at(font, hhea + 4) as i16;
    let descent = u16_at(font, hhea + 6) as i16; // negative
    let missing = (units_per_em as f32 * LINE_HEIGHT) as i16 - (ascent - descent);
    let ascent = ascent + missing / 2;
    let descent = descent - missing / 2;
    let mut put = |at: usize, value: i16| font[at..at + 2].copy_from_slice(&value.to_be_bytes());
    // Ascent, descent and line gap; then the same for the three places
    // where the systems look for them.
    for at in [hhea + 4, os2 + 68] {
        put(at, ascent);
        put(at + 2, descent);
        put(at + 4, 0);
    }
    put(os2 + 74, ascent);
    put(os2 + 76, -descent);

    // Names are in UTF-16. The new one has the same length on purpose.
    let (_, name, name_len) = table(font, b"name");
    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_be_bytes).collect() };
    let (old, new) = (utf16("Inter"), utf16("Quill"));
    let mut renamed = 0;
    for at in name..name + name_len - old.len() {
        if font[at..].starts_with(&old) {
            font[at..at + new.len()].copy_from_slice(&new);
            renamed += 1;
        }
    }
    assert!(renamed > 0, "the font is not named Inter");

    let sum = |bytes: &[u8]| {
        bytes.chunks(4).fold(0u32, |sum, chunk| {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            sum.wrapping_add(u32::from_be_bytes(word))
        })
    };
    font[head + 8..head + 12].fill(0);
    for tag in [b"head", b"hhea", b"OS/2", b"name"] {
        let (entry, start, len) = table(font, tag);
        let checksum = sum(&font[start..start + len]);
        font[entry + 4..entry + 8].copy_from_slice(&checksum.to_be_bytes());
    }
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(sum(font));
    font[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
}
