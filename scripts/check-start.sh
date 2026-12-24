#!/bin/bash
# Wait until a Quill that was just started says so in its log, and see that it
# goes on without errors. macOS and Linux.
#
#   scripts/check-start.sh <process id>
set -euo pipefail
pid="$1"

fail() {
  echo "error: $1. Quill's log:"
  cat "$HOME"/.quill/quill.log.* || true
  exit 1
}
is_logged() { grep -qs -- "$1" "$HOME"/.quill/quill.log.*; }

for ((waited = 0; ; waited++)); do
  kill -0 "$pid" 2> /dev/null || fail "Quill has ended"
  # The last thing Quill does at the start.
  is_logged ' started at_login=' && break
  [ "$waited" -lt 60 ] || fail "Quill did not start within a minute"
  sleep 1
done
sleep 10
kill -0 "$pid" 2> /dev/null || fail "Quill has ended after its start"
is_logged 'overlay hotkey registered' || fail "Quill has no shortcut"
! is_logged ' ERROR ' || fail "Quill has logged an error"
cat "$HOME"/.quill/quill.log.*
echo "Quill runs"
