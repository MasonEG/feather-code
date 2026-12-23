#!/usr/bin/env bash
# Prints the notes for a release: its section of CHANGELOG.md, then what to download.
# Usage: release-notes.sh VERSION
set -euo pipefail
version=$1
cd "$(dirname "$0")/.."

section=$(awk -v v="[$version]" '
  /^## / { on = index($0, v) > 0; next }
  on { print }
' CHANGELOG.md)
if [ -z "${section//[[:space:]]/}" ]; then
  echo "CHANGELOG.md has no section \"## [$version]\"" >&2
  exit 1
fi

cat <<EOF
$section

### Downloads

| System | File |
|---|---|
| Debian 12, Ubuntu 22.04 or newer | \`feather-code_${version}_amd64.deb\` |
| Fedora | \`feather-code-${version}-1.x86_64.rpm\` |
| Any Linux with glibc 2.35 or newer | \`feather-code-${version}-x86_64.AppImage\` |
| Flatpak (runs outside the sandbox, to reach your agents and git) | \`feather-code-${version}-x86_64.flatpak\` |
| macOS 11 or newer, Apple silicon / Intel (experimental) | \`feather-code-${version}-macos-arm64.dmg\` / \`-x86_64.dmg\` |
| Windows 10 or newer (experimental) | \`feather-code-${version}-windows-x86_64-setup.exe\` or \`.zip\` |

The macOS and Windows builds are **experimental**: they are built automatically and have not been tested by hand. They
are not signed by Apple or Microsoft, so the system warns when you first open them.
EOF
