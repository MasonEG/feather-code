#!/usr/bin/env bash
# Turns the AppDir tarball from build.sh into a single-file Flatpak bundle. Runs outside the build container, needs
# flatpak (not flatpak-builder) and installs nothing.
#
#   packaging/linux/flatpak.sh [VERSION] [OUTDIR]
#
# Takes feather-code-VERSION-x86_64.AppDir.tar.gz from OUTDIR (default dist/) and writes the bundle next to it.
# flatpak build-init needs the runtime and SDK installed, for example:
#   flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
#   flatpak install --user -y flathub org.freedesktop.Platform//26.08 org.freedesktop.Sdk//26.08
#
# The Flatpak is NOT sandboxed. The app is only useful when it can run the host's claude, codex, git and node, and it
# hands those tools the path of its own executable. So the Flatpak only carries the files: its command starts
# feather-code on the host (see flatpak-launcher.sh).
set -euo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/../.." && pwd)
APP_ID=io.github.MasonEG.feather-code
RUNTIME=org.freedesktop.Platform
SDK=org.freedesktop.Sdk
RUNTIME_VERSION=26.08
BRANCH=stable

VERSION=${1:-${VERSION:-$(sed -n '/^\[package\]/,/^\[dependencies\]/s/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")}}
OUT=$(realpath -m "${2:-${OUTDIR:-$ROOT/dist}}")
TARBALL=$OUT/feather-code-$VERSION-x86_64.AppDir.tar.gz
[[ -f $TARBALL ]] || {
    echo "flatpak.sh: no AppDir tarball at $TARBALL (run build.sh first)" >&2
    exit 1
}

mkdir -p "$OUT"
work=$(mktemp -d "$OUT/.flatpak.XXXXXX")
trap 'rm -rf "$work"' EXIT

tar -xzf "$TARBALL" -C "$work"
app=$work/build
flatpak build-init --arch=x86_64 "$app" "$APP_ID" "$SDK" "$RUNTIME" "$RUNTIME_VERSION"
cp -a "$work/AppDir/usr/." "$app/files/"

share=$app/files/share
install -Dm755 "$SELF_DIR/flatpak-launcher.sh" "$app/files/bin/feather-code-flatpak"

# Flatpak only exports files named after the app id.
mv "$share/applications/feather-code.desktop" "$share/applications/$APP_ID.desktop"
sed -i -e 's/^Exec=.*/Exec=feather-code-flatpak/' -e "s/^Icon=.*/Icon=$APP_ID/" "$share/applications/$APP_ID.desktop"
mv "$share/icons/hicolor/512x512/apps/feather-code.png" "$share/icons/hicolor/512x512/apps/$APP_ID.png"
sed -i "s|>feather-code.desktop</launchable>|>$APP_ID.desktop</launchable>|" "$share/metainfo/$APP_ID.metainfo.xml"
# linuxdeploy's empty icon folders and pixmaps are of no use here.
rm -rf "$share/pixmaps"
find "$share/icons" -type d -empty -delete

# org.freedesktop.Flatpak lets the launcher start programs on the host. Nothing else is needed: the app itself runs
# outside the sandbox.
flatpak build-finish "$app" \
    --command=feather-code-flatpak \
    --talk-name=org.freedesktop.Flatpak
flatpak build-export --arch=x86_64 "$work/repo" "$app" "$BRANCH"
flatpak build-bundle --arch=x86_64 \
    --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    "$work/repo" "$OUT/feather-code-$VERSION-x86_64.flatpak" "$APP_ID" "$BRANCH"
ls -l "$OUT/feather-code-$VERSION-x86_64.flatpak"
