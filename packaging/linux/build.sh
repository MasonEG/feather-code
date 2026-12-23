#!/usr/bin/env bash
# Builds the Linux packages (deb, rpm, AppImage, and the AppDir tarball that flatpak.sh turns into a Flatpak)
# from one set of binaries. Run as root inside an ubuntu:22.04 container, so the binaries run on glibc 2.35 and newer.
#
#   packaging/linux/build.sh [all|deps|build|package] [VERSION] [OUTDIR]
#
# VERSION defaults to the one in Cargo.toml and OUTDIR to dist/. CARGO_TARGET_DIR and CARGO_BUILD_JOBS are honoured.
set -euo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/../.." && pwd)
APP_ID=io.github.MasonEG.feather-code
BINARIES=(feather-code mcp-share pdf-mcp)
MAX_GLIBC=2.35

LINUXDEPLOY_URL=https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage
LINUXDEPLOY_SHA=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
APPIMAGETOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
APPIMAGETOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
RUNTIME_URL=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
NFPM_URL=https://github.com/goreleaser/nfpm/releases/download/v2.49.2/nfpm_2.49.2_Linux_x86_64.tar.gz
NFPM_SHA=494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15
RUSTUP_URL=https://static.rust-lang.org/rustup/archive/1.28.2/x86_64-unknown-linux-gnu/rustup-init
RUSTUP_SHA=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
CMAKE_PIP=cmake==3.31.6

die() {
    echo "build.sh: $*" >&2
    exit 1
}

# fetch URL SHA256 FILE: downloads once, and fails on a checksum mismatch.
fetch() {
    local url=$1 sha=$2 file=$3
    if [[ ! -f $file ]] || ! echo "$sha  $file" | sha256sum --check --status; then
        curl --fail --silent --show-error --location --retry 3 --output "$file" "$url"
        if ! echo "$sha  $file" | sha256sum --check --status; then
            rm -f "$file"
            die "checksum mismatch for $url"
        fi
    fi
}

cargo_path() {
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
}

deps() {
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends \
        build-essential cmake pkg-config python3 python3-pip curl ca-certificates file binutils git \
        libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev \
        libxrender-dev libxfixes-dev libpango1.0-dev libgl1-mesa-dev \
        libwayland-dev wayland-protocols libxkbcommon-dev libdbus-1-dev libdecor-0-dev
    # fltk-sys needs CMake 3.28 or newer.
    pip3 install "$CMAKE_PIP"
    hash -r
    cargo_path
    if ! command -v cargo >/dev/null; then
        local tmp
        tmp=$(mktemp -d)
        fetch "$RUSTUP_URL" "$RUSTUP_SHA" "$tmp/rustup-init"
        chmod +x "$tmp/rustup-init"
        "$tmp/rustup-init" -y --profile minimal --default-toolchain stable --no-modify-path
        rm -rf "$tmp"
    fi
}

build() {
    cargo_path
    local manifest
    for manifest in Cargo.toml mcp/mcp-share/Cargo.toml mcp/pdf-mcp/Cargo.toml; do
        CARGO_TARGET_DIR=$TARGET cargo build --release --locked --manifest-path "$ROOT/$manifest"
    done
    check_binaries
}

check_binaries() {
    local bin file newest
    for bin in "${BINARIES[@]}"; do
        file=$TARGET/release/$bin
        [[ -x $file ]] || die "missing binary $file (run the build step first)"
        newest=$({ readelf --version-info --wide "$file" | grep -o 'GLIBC_[0-9][0-9.]*' || true; } |
            sed 's/GLIBC_//' | sort -uV | tail -n1)
        if [[ $(printf '%s\n' "$newest" "$MAX_GLIBC" | sort -V | tail -n1) != "$MAX_GLIBC" ]]; then
            die "$bin needs GLIBC_$newest, newer than $MAX_GLIBC: build inside ubuntu:22.04"
        fi
    done
    # fltk-sys silently falls back to X11 when the Wayland development packages are missing.
    readelf -d "$TARGET/release/feather-code" | grep -q 'NEEDED.*libwayland-client' ||
        die "feather-code was built without native Wayland support"
}

# The files every package shares, laid out as under /.
stage() {
    local dest=$1 bin
    rm -rf "$dest"
    for bin in "${BINARIES[@]}"; do
        install -Dm755 "$TARGET/release/$bin" "$dest/usr/bin/$bin"
    done
    install -Dm644 "$ROOT/packaging/feather-code.desktop" "$dest/usr/share/applications/feather-code.desktop"
    install -Dm644 "$ROOT/assets/icon.png" "$dest/usr/share/icons/hicolor/512x512/apps/feather-code.png"
    install -Dm644 "$SELF_DIR/$APP_ID.metainfo.xml" "$dest/usr/share/metainfo/$APP_ID.metainfo.xml"
    sed -i "s|</component>|  <releases>\n    <release version=\"$VERSION\" date=\"$(date -u +%F)\"/>\n  </releases>\n</component>|" \
        "$dest/usr/share/metainfo/$APP_ID.metainfo.xml"
    local lic=$dest/usr/share/licenses/feather-code
    install -Dm644 "$ROOT/LICENSE" "$lic/LICENSE"
    install -Dm644 "$ROOT/mcp/mcp-share/LICENSE" "$lic/LICENSE.mcp-share"
    # pdf-mcp is MIT like mcp-share; it also carries the notice of the server it is ported from.
    install -Dm644 "$ROOT/mcp/mcp-share/LICENSE" "$lic/LICENSE.pdf-mcp"
    install -Dm644 "$ROOT/mcp/pdf-mcp/assets/LICENSE-server-pdf" "$lic/LICENSE.server-pdf"
}

package_nfpm() {
    local tools=$1 root=$2 format=$3 name=$4
    (cd "$root" && VERSION=$VERSION "$tools/nfpm" package \
        --config "$SELF_DIR/nfpm.yaml" --packager "$format" --target "$OUT/$name")
}

# extract_appimage FILE DIR: there is no FUSE in a container, so the tools run unpacked.
extract_appimage() {
    local file=$1 dir=$2
    rm -rf "$dir"
    mkdir -p "$dir"
    chmod +x "$file"
    (cd "$dir" && "$file" --appimage-extract >/dev/null)
}

# linuxdeploy misses the copyright files of libraries that dpkg knows under /usr/lib rather than /lib.
bundled_copyrights() {
    local appdir=$1 lib owner
    for lib in "$appdir"/usr/lib/*.so*; do
        owner=$(dpkg-query --search "*/x86_64-linux-gnu/$(basename "$lib")" | head -n1 | cut -d: -f1) ||
            die "no package owns $(basename "$lib")"
        install -Dm644 "/usr/share/doc/$owner/copyright" "$appdir/usr/share/doc/$owner/copyright"
    done
}

package_appimage() {
    local tools=$1 root=$2 appdir=$3 bin args=()
    rm -rf "$appdir"
    cp -a "$root" "$appdir"
    extract_appimage "$tools/linuxdeploy.AppImage" "$tools/linuxdeploy"
    extract_appimage "$tools/appimagetool.AppImage" "$tools/appimagetool"
    for bin in "${BINARIES[@]}"; do
        args+=(--executable "$appdir/usr/bin/$bin")
    done
    # linuxdeploy bundles the libraries and points to them with $ORIGIN rpaths. AppRun is a plain symlink to the
    # binary: nothing sets LD_LIBRARY_PATH, which the host CLIs that the app starts would inherit.
    # libxkbcommon and libwayland-cursor stay with the host, like libwayland-client: they must match its data files.
    NO_STRIP=1 "$tools/linuxdeploy/squashfs-root/AppRun" --appdir "$appdir" "${args[@]}" \
        --exclude-library 'libxkbcommon.so*' --exclude-library 'libwayland-cursor.so*' \
        --desktop-file "$appdir/usr/share/applications/feather-code.desktop" \
        --icon-file "$appdir/usr/share/icons/hicolor/512x512/apps/feather-code.png"
    [[ -L $appdir/AppRun ]] || die "expected AppRun to be a symlink"
    bundled_copyrights "$appdir"
    env ARCH=x86_64 VERSION="$VERSION" "$tools/appimagetool/squashfs-root/AppRun" --no-appstream \
        --runtime-file "$tools/runtime-x86_64" "$appdir" "$OUT/feather-code-$VERSION-x86_64.AppImage"
}

package() {
    check_binaries
    local work=$TARGET/pkg-work
    local tools=$work/tools
    mkdir -p "$tools" "$OUT"
    fetch "$LINUXDEPLOY_URL" "$LINUXDEPLOY_SHA" "$tools/linuxdeploy.AppImage"
    fetch "$APPIMAGETOOL_URL" "$APPIMAGETOOL_SHA" "$tools/appimagetool.AppImage"
    fetch "$RUNTIME_URL" "$RUNTIME_SHA" "$tools/runtime-x86_64"
    fetch "$NFPM_URL" "$NFPM_SHA" "$tools/nfpm.tar.gz"
    tar -xzf "$tools/nfpm.tar.gz" -C "$tools" nfpm

    stage "$work/root"
    package_nfpm "$tools" "$work/root" deb "feather-code_${VERSION}_amd64.deb"
    package_nfpm "$tools" "$work/root" rpm "feather-code-$VERSION-1.x86_64.rpm"
    package_appimage "$tools" "$work/root" "$work/AppDir"
    tar -C "$work" --owner=0 --group=0 -czf "$OUT/feather-code-$VERSION-x86_64.AppDir.tar.gz" AppDir
    ls -l "$OUT"
}

main() {
    local command=${1:-all}
    VERSION=${2:-${VERSION:-$(sed -n '/^\[package\]/,/^\[dependencies\]/s/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")}}
    [[ -n $VERSION ]] || die "no version"
    OUT=$(realpath -m "${3:-${OUTDIR:-$ROOT/dist}}")
    TARGET=$(realpath -m "${CARGO_TARGET_DIR:-$ROOT/target}")
    case $command in
        deps) deps ;;
        build) build ;;
        package) package ;;
        all)
            deps
            build
            package
            ;;
        *) die "unknown command '$command' (use all, deps, build or package)" ;;
    esac
}

main "$@"
