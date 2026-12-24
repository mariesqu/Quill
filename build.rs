use std::path::PathBuf;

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
    let slint_config = slint_build::CompilerConfiguration::new().with_style("native".into());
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

    // ── Icons for the downloads ───────────────────────────────────────────
    // The scripts in `scripts/` put these into Quill.app and the Linux packages.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let png = |size: u32| {
        let mut pix = Pixmap::new(size, size).expect("allocate icon pixmap");
        let scale = Transform::from_scale(
            size as f32 / svg_size.width(),
            size as f32 / svg_size.height(),
        );
        resvg::render(&tree, scale, &mut pix.as_mut());
        pix.encode_png().expect("encode icon")
    };
    if target_os == "macos" {
        std::fs::write(out_dir.join("quill.icns"), icns(png)).expect("write quill.icns");
    }
    if target_os == "linux" {
        std::fs::write(out_dir.join("quill-256.png"), png(256)).expect("write quill-256.png");
    }

    // ── Embed the .ico into the exe resource table ────────────────────────
    // Check the TARGET OS (not the build host) so cross-compilation from
    // Linux/macOS to Windows still embeds the resource. On a non-Windows
    // target this block is a no-op, and nothing uses the .ico above.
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

/// The icon format of macOS: a list of PNG files, each after its type and length.
fn icns(png: impl Fn(u32) -> Vec<u8>) -> Vec<u8> {
    // The types of the second half are for screens with two pixels per point.
    let types: [(&[u8; 4], u32); 10] = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic13", 256),
        (b"ic14", 512),
        (b"ic10", 1024),
    ];
    const HEADER: usize = 8;
    let length = |bytes: usize| u32::try_from(bytes).expect("a small icon").to_be_bytes();
    let mut images = Vec::new();
    for (kind, size) in types {
        let image = png(size);
        images.extend_from_slice(kind);
        images.extend(length(HEADER + image.len()));
        images.extend(image);
    }
    let mut file = b"icns".to_vec();
    file.extend(length(HEADER + images.len()));
    file.extend(images);
    file
}
