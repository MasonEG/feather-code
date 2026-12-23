#!/usr/bin/env bash
# Starts the app from a disk image, takes a picture of the screen and fails if the app ends by itself.
# Usage: smoke.sh FILE.dmg
set -euo pipefail
dmg=$1
out=$(cd "$(dirname "$dmg")" && pwd)
mnt=$(mktemp -d)
hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg"
HOME=$(mktemp -d)
export HOME
"$mnt/feather-code.app/Contents/MacOS/feather-code" > "$out/smoke-macos.log" 2>&1 &
pid=$!
sleep 10
screencapture -x "$out/smoke-macos.png" || echo "no screenshot"
if ! kill -0 "$pid" 2> /dev/null; then
  echo "the app ended by itself:"
  cat "$out/smoke-macos.log"
  exit 1
fi
kill "$pid"
wait "$pid" || true
hdiutil detach "$mnt" || true
