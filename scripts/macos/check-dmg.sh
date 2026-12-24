#!/bin/bash
# Check the disk image, and start Quill from it. Only for GitHub's machines,
# because Quill would use your settings.
#
#   scripts/macos/check-dmg.sh <Quill.dmg> <version>
set -euo pipefail
trap 'echo "error: line $LINENO of $0"' ERR
[ "${CI:-}" = true ] || { echo "error: only for GitHub's machines"; exit 1; }
dmg="$1"
version="$2"
scripts="$(cd "$(dirname "$0")/.." && pwd)"

disk="$(mktemp -d)"
pid=
clean_up() {
  if [ -n "$pid" ]; then kill "$pid" || true; sleep 2; fi
  hdiutil detach -force "$disk" || true
}
trap clean_up EXIT
hdiutil attach -nobrowse -readonly -mountpoint "$disk" "$dmg"
app="$disk/Quill.app"
program="$app/Contents/MacOS/quill"
[ "$(readlink "$disk/Applications")" = /Applications ]
[ -s "$app/Contents/Resources/quill.icns" ]
[ "$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")" = "$version" ]

codesign --verify --strict --deep --all-architectures --verbose=2 "$app"
[ "$(lipo -archs "$program")" = "x86_64 arm64" ]
for chip in x86_64 arm64; do
  # Quill promises macOS 12.
  oldest="$(vtool -arch "$chip" -show-build "$program" | awk '!found && ($1 == "minos" || $1 == "version") { print $2; found = 1 }')"
  echo "$chip: macOS $oldest or later"
  [ "${oldest%%.*}" -le 12 ]
  libraries="$(otool -arch "$chip" -L "$program" | tail -n +2)"
  if grep -v '^[[:space:]]*\(/usr/lib/\|/System/\)' <<< "$libraries"; then
    echo "error: these libraries are not part of macOS"
    exit 1
  fi
done

open "$app"
for _ in {1..30}; do
  pid="$(pgrep -n -f "$program" || true)"
  [ -z "$pid" ] || break
  sleep 1
done
[ -n "$pid" ] || { echo "error: Quill did not start"; cat "$HOME"/.quill/quill.log.* || true; exit 1; }
"$scripts/check-start.sh" "$pid"
