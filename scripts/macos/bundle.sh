#!/bin/bash
# Build Quill.app from the current checkout, for testing on this Mac.
#
#   scripts/macos/bundle.sh [--universal] [output directory, default: target/macos]
#
# --universal: for Apple chips and Intel, as in the download. It needs both
# targets of Rust.
#
# The app is signed without a certificate ("ad hoc"), unless
# QUILL_SIGN_IDENTITY names one. macOS ties the Accessibility permission to that
# signature, so after every rebuild it has to be turned off and on again in
# System Settings > Privacy & Security > Accessibility, which macOS 27 calls
# "Device Control and Data Access".
set -euo pipefail
cd "$(dirname "$0")/../.."
universal=
if [ "${1:-}" = --universal ]; then
  universal=1
  shift
fi
out="${1:-target/macos}"
app="$out/Quill.app"
target="${CARGO_TARGET_DIR:-target}"

# Prints the directory where build.rs has put the icon.
build() {
  cargo build --release --locked --bin quill \
    --message-format=json-render-diagnostics "$@" |
    sed -n '/"build-script-executed"/s/.*quill[#@][0-9][^"]*".*"out_dir":"\([^"]*\)".*/\1/p'
}

if [ -n "$universal" ]; then
  export MACOSX_DEPLOYMENT_TARGET=12.0
  programs=()
  for chip in x86_64 aarch64; do
    icons="$(build --target "$chip-apple-darwin")"
    programs+=("$target/$chip-apple-darwin/release/quill")
  done
else
  icons="$(build)"
  programs=("$target/release/quill")
fi
version="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create "${programs[@]}" -output "$app/Contents/MacOS/quill"
cp "$icons/quill.icns" LICENSE resources/fonts/Inter-LICENSE.txt "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>io.github.mariesqu.quill</string>
  <key>CFBundleName</key><string>Quill</string>
  <key>CFBundleExecutable</key><string>quill</string>
  <key>CFBundleIconFile</key><string>quill</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <!-- Lives in the menu bar, without a Dock icon. -->
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" > /dev/null
identity="${QUILL_SIGN_IDENTITY:--}"
options=()
if [ "$identity" != - ]; then
  # Apple asks for both before it notarises an app.
  options=(--options runtime --timestamp)
fi
# The odd form is for an empty list in the bash of macOS.
codesign --force --sign "$identity" ${options[@]+"${options[@]}"} \
  --identifier io.github.mariesqu.quill "$app"
codesign --verify --strict "$app"
echo "$app"
