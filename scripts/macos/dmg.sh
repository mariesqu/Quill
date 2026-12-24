#!/bin/bash
# Put Quill.app into a disk image, next to a link to Applications.
#
#   scripts/macos/dmg.sh <Quill.app> <output.dmg>
#
# With QUILL_SIGN_IDENTITY, the image is signed and notarised by Apple too. That
# needs APPLE_ID, APPLE_TEAM_ID and APPLE_APP_PASSWORD, an app-specific password.
set -euo pipefail
app="$1"
dmg="$2"

content="$(mktemp -d)"
trap 'rm -rf "$content"' EXIT
ditto "$app" "$content/Quill.app"
ln -s /Applications "$content/Applications"

# hdiutil fails now and then because another program looks at the new disk.
for attempt in 1 2 3; do
  hdiutil create -quiet -ov -fs HFS+ -format UDZO -volname Quill -srcfolder "$content" "$dmg" && break
  [ "$attempt" -lt 3 ] || exit 1
  sleep 5
done

if [ -n "${QUILL_SIGN_IDENTITY:-}" ]; then
  codesign --sign "$QUILL_SIGN_IDENTITY" --timestamp "$dmg"
  xcrun notarytool submit "$dmg" --wait --timeout 30m \
    --apple-id "${APPLE_ID:?}" --team-id "${APPLE_TEAM_ID:?}" --password "${APPLE_APP_PASSWORD:?}"
  xcrun stapler staple "$dmg"
fi
echo "$dmg"
