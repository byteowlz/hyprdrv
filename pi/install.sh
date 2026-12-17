#!/bin/bash
# Keep the Pi helper separate from the running voice app and its shortcut.
set -euo pipefail
umask 077
binary=${1:?expected a built hyprdrv executable}
case "$binary" in /*) ;; *) binary="$PWD/$binary" ;; esac
cd "$(dirname "$0")/.."
dest="$HOME/.local/lib/hyprdrv"
ext="${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}/extensions/hyprdrv"
app="$dest/hyprdrv.app"
if [[ ! -x "$binary" || -L "$ext" || -L "$dest" || -L "$app" || -L "$ext/index.ts" ]]; then
    echo "Missing executable or linked installation. Check $binary, $ext and $dest." >&2
    exit 1
fi
if [[ -e "$ext" && ! -f "$ext/.hyprdrv-managed" ]] || [[ -e "$app" && ! -f "$dest/.hyprdrv-managed" ]]; then
    echo "Existing unmanaged hyprdrv installation. Check $ext and $dest." >&2
    exit 1
fi

mkdir -p "$dest" "$ext"
tmp=$(mktemp -d "$dest/.install.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
contents="$tmp/hyprdrv.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 600 Info.plist "$contents/Info.plist"
install -m 700 "$binary" "$contents/MacOS/hyprdrv"
install -m 600 src/material-symbols-Apache-2.0.txt "$contents/Resources/"
codesign --force --sign - "$tmp/hyprdrv.app"
codesign --verify --strict "$tmp/hyprdrv.app"
if [[ -d "$app" ]]; then mv "$app" "$tmp/previous.app"; fi
if ! mv "$tmp/hyprdrv.app" "$app"; then
    if [[ -d "$tmp/previous.app" ]]; then mv "$tmp/previous.app" "$app"; fi
    exit 1
fi
touch "$dest/.hyprdrv-managed"
install -m 600 pi/index.ts "$ext/index.ts"
touch "$ext/.hyprdrv-managed"
echo "Installed hyprdrv for Pi in $ext. Use /reload in existing Pi sessions."
