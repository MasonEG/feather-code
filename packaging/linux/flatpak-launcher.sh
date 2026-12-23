#!/bin/sh
# The Flatpak's command. It is NOT a sandbox: it starts feather-code on the host, from the Flatpak's own files.
set -eu

# FEATHER_FLATPAK_INFO exists to test the parsing outside a Flatpak.
info=${FEATHER_FLATPAK_INFO:-/.flatpak-info}
app_path=
if [ -r "$info" ]; then
    app_path=$(sed -n '/^\[Instance\]$/,/^\[/s/^app-path=//p' "$info")
fi
if [ -z "$app_path" ]; then
    echo "feather-code: no app-path in $info, so the files cannot be found on the host." >&2
    exit 1
fi
exe=$app_path/bin/feather-code

if ! flatpak-spawn --host test -x "$exe"; then
    echo "feather-code: cannot run $exe on the host." >&2
    echo "feather-code: it needs permission to talk to org.freedesktop.Flatpak; if that was removed, restore it with" >&2
    echo "    flatpak override --user --reset io.github.MasonEG.feather-code" >&2
    exit 1
fi

# The host session normally has DISPLAY or WAYLAND_DISPLAY; ours are used only when it has neither.
# shellcheck disable=SC2016 # expanded by the host shell
host='if [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    if [ -n "$1" ]; then export DISPLAY="$1"; fi
    if [ -n "$2" ]; then export WAYLAND_DISPLAY="$2"; fi
fi
shift 2
exec "$0" "$@"'
set -- sh -c "$host" "$exe" "${DISPLAY:-}" "${WAYLAND_DISPLAY:-}" "$@"
if [ -n "${XDG_ACTIVATION_TOKEN:-}" ]; then
    set -- "--env=XDG_ACTIVATION_TOKEN=$XDG_ACTIVATION_TOKEN" "$@"
fi
exec flatpak-spawn --host --watch-bus --directory="${HOME:-/}" "$@"
