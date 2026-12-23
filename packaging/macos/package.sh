#!/usr/bin/env bash
# Build feather-code.app and a .dmg from already-built release binaries (macOS only).
#
# usage: package.sh VERSION TARGET OUTDIR [FEATHER_CODE_BIN [MCP_SHARE_BIN]]
#
# The binaries may also be given as $FEATHER_CODE_BIN and $MCP_SHARE_BIN; the default is
# cargo's release directory for TARGET. Build them with MACOSX_DEPLOYMENT_TARGET=11.0,
# which matches LSMinimumSystemVersion in Info.plist.in.
set -euo pipefail

die() {
  echo "package.sh: $*" >&2
  exit 1
}

[ $# -ge 3 ] && [ $# -le 5 ] ||
  die "usage: package.sh VERSION TARGET OUTDIR [FEATHER_CODE_BIN [MCP_SHARE_BIN]]"
version=$1
target=$2
outdir=$3

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)

case $target in
  aarch64-apple-darwin) arch=arm64 ;;
  x86_64-apple-darwin) arch=x86_64 ;;
  *) die "unsupported target: $target" ;;
esac

# The plist wants plain numbers: "1.2.3-rc1" becomes "1.2.3".
plist_version=${version%%[-+]*}
case $plist_version in
  '' | *[!0-9.]*) die "version must start with numbers, like 1.2.3: $version" ;;
esac

app_bin=${4:-${FEATHER_CODE_BIN:-$root/target/$target/release/feather-code}}
share_bin=${5:-${MCP_SHARE_BIN:-$root/mcp/mcp-share/target/$target/release/mcp-share}}
for f in "$app_bin" "$share_bin"; do
  [ -f "$f" ] || die "binary not found: $f"
  lipo "$f" -verify_arch "$arch" || die "not an $arch binary: $f"
done

mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/feather-code.XXXXXX")
trap 'rm -rf "$work"' EXIT

app=$work/dmg/feather-code.app
contents=$app/Contents
mkdir -p "$contents/MacOS" "$contents/Resources"

# Side by side: the app looks for mcp-share next to its own executable.
cp "$app_bin" "$contents/MacOS/feather-code"
cp "$share_bin" "$contents/MacOS/mcp-share"
chmod 755 "$contents/MacOS/feather-code" "$contents/MacOS/mcp-share"

sed "s/@VERSION@/$plist_version/g" "$here/Info.plist.in" >"$contents/Info.plist"
plutil -lint "$contents/Info.plist"

cp "$root/LICENSE" "$contents/Resources/LICENSE.txt"
cp "$root/mcp/mcp-share/LICENSE" "$contents/Resources/LICENSE-mcp-share.txt"

# The source icon is 512x512, so stop there: no upscaled 512x512@2x.
iconset=$work/feather-code.iconset
mkdir -p "$iconset"
icon() { # pixels name
  sips -z "$1" "$1" "$root/assets/icon.png" --out "$iconset/icon_$2.png" >/dev/null
}
icon 16 16x16
icon 32 16x16@2x
icon 32 32x32
icon 64 32x32@2x
icon 128 128x128
icon 256 128x128@2x
icon 256 256x256
icon 512 256x256@2x
icon 512 512x512
iconutil -c icns "$iconset" -o "$contents/Resources/feather-code.icns"

# Ad-hoc signature only: not notarised, so Gatekeeper will still warn on first launch.
codesign --force --deep -s - "$app"
codesign --verify --deep --strict --verbose=2 "$app"

ln -s /Applications "$work/dmg/Applications"
dmg=$outdir/feather-code-$version-macos-$arch.dmg

# hdiutil now and then fails with "Resource busy" on CI runners.
attempt=1
until hdiutil create -volname feather-code -srcfolder "$work/dmg" -fs HFS+ -format UDZO -ov "$dmg"; do
  [ "$attempt" -lt 5 ] || die "hdiutil create failed $attempt times"
  echo "package.sh: hdiutil failed, retrying ($attempt/5)" >&2
  sleep $((attempt * 5))
  attempt=$((attempt + 1))
done

echo "created $dmg"
