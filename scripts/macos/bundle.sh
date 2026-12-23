#!/bin/bash
# Build Quill.app from the current checkout, for testing on this Mac.
#
#   scripts/macos/bundle.sh [output directory, default: target/macos]
#
# The app is signed for this Mac only ("ad hoc"). macOS ties the Accessibility
# permission to that signature, so after every rebuild it has to be turned off
# and on again in System Settings > Privacy & Security > Accessibility, which
# macOS 27 calls "Device Control and Data Access".
set -euo pipefail
cd "$(dirname "$0")/../.."
out="${1:-target/macos}"
app="$out/Quill.app"
target="${CARGO_TARGET_DIR:-target}"

cargo build --release --locked --bin quill
version="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$target/release/quill" "$app/Contents/MacOS/quill"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>io.github.mariesqu.quill</string>
  <key>CFBundleName</key><string>Quill</string>
  <key>CFBundleExecutable</key><string>quill</string>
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
codesign --force --sign - --identifier io.github.mariesqu.quill "$app"
codesign --verify --strict "$app"
echo "$app"
