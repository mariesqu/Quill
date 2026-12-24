#!/bin/bash
# Install the .deb on a bare system and start Quill on a virtual screen, then the
# same with the .tar.gz. Only for a container of GitHub's machines, as root.
#
#   scripts/linux/check.sh <quill.deb> <quill.tar.gz> <version>
set -euo pipefail
trap 'echo "error: line $LINENO of $0"' ERR
[ "${CI:-}" = true ] || { echo "error: only for GitHub's machines"; exit 1; }
deb="$(realpath "$1")"
tarball="$(realpath "$2")"
version="$3"
scripts="$(cd "$(dirname "$0")/.." && pwd)"
export DEBIAN_FRONTEND=noninteractive

# Starts the program with a home of its own.
start() {
  echo "── start $1"
  timeout --kill-after=10 180 dbus-run-session -- \
    xvfb-run --auto-servernum --server-args="-screen 0 1280x800x24" \
    bash -c '
      openbox &
      sleep 1
      "$1" &
      pid=$!
      result=0
      "$2/check-start.sh" "$pid" || result=$?
      kill "$pid" 2> /dev/null || true
      exit "$result"' _ "$1" "$scripts"
}

echo "── install the .deb"
apt-get update
apt-get install -y --no-install-recommends "$deb"
[ "$(dpkg-query -W -f '${Version}' quill)" = "$version" ]
# Before the test tools bring libraries of their own.
missing="$(ldd /usr/bin/quill | grep 'not found' || true)"
[ -z "$missing" ] || { echo "error: $missing"; exit 1; }
there="$(ldconfig -p)"
for library in libayatana-appindicator3.so.1 libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 \
  libXi.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0 libwayland-client.so.0 \
  libwayland-egl.so.1 libEGL.so.1 libGL.so.1; do
  grep -qF "$library " <<< "$there" || { echo "error: no $library"; exit 1; }
done
[ -s /etc/ssl/certs/ca-certificates.crt ]

apt-get install -y --no-install-recommends xvfb xauth dbus openbox desktop-file-utils
desktop-file-validate /usr/share/applications/quill.desktop
[ -s /usr/share/icons/hicolor/scalable/apps/quill.svg ]
[ -s /usr/share/icons/hicolor/256x256/apps/quill.png ]
[ -s /usr/share/doc/quill/copyright ]
HOME="$(mktemp -d)"
export HOME
start /usr/bin/quill

echo "── remove it, and use the .tar.gz"
apt-get remove -y quill
[ ! -e /usr/bin/quill ]
[ ! -e /usr/share/applications/quill.desktop ]
HOME="$(mktemp -d)"
cd "$(mktemp -d)"
tar -xzf "$tarball" --strip-components=1
[ -s LICENSE ]
[ -s Inter-LICENSE.txt ]
# The commands of the README.
sed -n 's/^    \([a-z].*\)/\1/p' README.txt > "$HOME/install.sh"
cat "$HOME/install.sh"
[ "$(wc -l < "$HOME/install.sh")" -eq 4 ]
bash -e "$HOME/install.sh"
desktop-file-validate "$HOME/.local/share/applications/quill.desktop"
grep -qF "Exec=\"$HOME/.local/bin/quill\"" "$HOME/.local/share/applications/quill.desktop"
[ -s "$HOME/.local/share/icons/hicolor/256x256/apps/quill.png" ]
start "$HOME/.local/bin/quill"
