# Source this before building on a machine without the WebKitGTK/GTK -dev packages installed:
#   . tools/devenv.sh && cargo build --manifest-path app/src-tauri/Cargo.toml
# It points pkg-config at unpacked copies in ~/.cache/feather-code-build/sysroot (see README, "Build").
S="${FEATHER_SYSROOT:-$HOME/.cache/feather-code-build/sysroot}"
if [ -d "$S" ]; then
  export PKG_CONFIG_PATH="$S/usr/lib/x86_64-linux-gnu/pkgconfig:$S/usr/share/pkgconfig:/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig"
  export LIBRARY_PATH="$S/usr/lib/x86_64-linux-gnu${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi
