#!/bin/bash
# Build Quill and pack it as a .deb and a .tar.gz. Needs the packages of the
# README for building, and dpkg-dev.
#
#   scripts/linux/package.sh <output directory>
#
# The result runs on systems that are as old as this one, or newer.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p "$1"
out="$(cd "$1" && pwd)"
target="${CARGO_TARGET_DIR:-target}"
version="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"

# build.rs says where it has put the icon.
icons="$(cargo build --release --locked --bin quill --message-format=json-render-diagnostics |
  sed -n '/"build-script-executed"/s/.*quill[#@][0-9][^"]*".*"out_dir":"\([^"]*\)".*/\1/p')"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# ── What Quill needs ──────────────────────────────────────────────────────────
# The libraries it is linked with. dpkg-shlibdeps wants to see a source package.
mkdir "$work/debian"
printf 'Source: quill\n\nPackage: quill\nArchitecture: amd64\n' > "$work/debian/control"
cp "$target/release/quill" "$work/quill"
linked="$(cd "$work" && dpkg-shlibdeps -O -e./quill)"
linked="${linked#shlibs:Depends=}"
[ -n "$linked" ]
# The ones it loads while it runs, which no tool can see: the tray icon, the
# window with its keys and pointers, and OpenGL. And the certificates for https.
loaded="libayatana-appindicator3-1, libx11-6, libx11-xcb1, libxcursor1, libxi6"
loaded+=", libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1"
loaded+=", libegl1, libgl1, ca-certificates"
echo "linked: $linked"
echo "loaded: $loaded"

# ── .deb ──────────────────────────────────────────────────────────────────────
root="$work/root"
install -Dm 755 "$target/release/quill" "$root/usr/bin/quill"
install -Dm 644 packaging/linux/quill.desktop "$root/usr/share/applications/quill.desktop"
install -Dm 644 resources/icons/plume.svg "$root/usr/share/icons/hicolor/scalable/apps/quill.svg"
install -Dm 644 "$icons/quill-256.png" "$root/usr/share/icons/hicolor/256x256/apps/quill.png"
mkdir -p "$root/usr/share/doc/quill" "$root/DEBIAN"
{
  printf 'Quill, https://github.com/mariesqu/Quill\n\n'
  cat LICENSE
  printf '\n\nThe font Inter, which is part of the program:\n\n'
  cat resources/fonts/Inter-LICENSE.txt
} > "$root/usr/share/doc/quill/copyright"
cat > "$root/DEBIAN/control" <<CONTROL
Package: quill
Version: $version
Architecture: amd64
Maintainer: Quill Contributors <mariesqu@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $linked, $loaded
Section: utils
Priority: optional
Homepage: https://github.com/mariesqu/Quill
Description: AI writing assistant for any app
 Select a text in any app, press a shortcut, and get it corrected, rewritten or
 translated by the AI model you choose, also by one on your own computer.
 .
 Needs a desktop with X11. With Wayland only the window works.
CONTROL
chmod -R u=rwX,go=rX "$root"
# xz, because every dpkg can read it.
dpkg-deb --build --root-owner-group -Zxz "$root" "$out/quill_${version}_amd64.deb"

# ── .tar.gz ───────────────────────────────────────────────────────────────────
name="quill-$version-linux-x86_64"
mkdir "$work/$name"
install -m 755 "$target/release/quill" "$work/$name/quill"
install -m 644 packaging/linux/quill.desktop LICENSE resources/fonts/Inter-LICENSE.txt "$work/$name/"
install -m 644 "$icons/quill-256.png" "$work/$name/quill.png"
packages="$(sed 's/([^)]*)//g; s/[ ,|][ ,|]*/ /g; s/ *$//' <<< "libgtk-3-0, libssl3, libfontconfig1, $loaded")"
sed "s/@DEPENDS@/$packages/" packaging/linux/README.txt > "$work/$name/README.txt"
tar -C "$work" --owner=0 --group=0 --numeric-owner -czf "$out/$name.tar.gz" "$name"

ls -l "$out"
