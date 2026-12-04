#!/bin/bash
# Runs a script in a throwaway Wine: fresh prefix and home under ~/.cache/rpv-windows, its own X
# server, no menu entries or links into the real desktop. The script gets $WINEPREFIX and $PROOF.
#   packaging/windows/sealed-wine.sh <script> [args...]
set -euo pipefail
script=$(realpath "${1:?script}"); shift
cache=$HOME/.cache/rpv-windows
mkdir -p "$cache"
base=$(mktemp -d -p "$cache" wine-proof-XXXX)
echo "$base" > "$cache/last-proof"
mkdir -p "$base/home"
exec env -u WAYLAND_DISPLAY -u DISPLAY -u XDG_DATA_HOME -u XDG_CONFIG_HOME -u XDG_CACHE_HOME \
  -u XDG_DATA_DIRS -u DBUS_SESSION_BUS_ADDRESS \
  HOME="$base/home" WINEPREFIX="$base/prefix" PROOF="$base" WINEDEBUG=-all \
  WINEDLLOVERRIDES="winemenubuilder.exe=d;mscoree=d;mshtml=d" \
  xvfb-run -a -s "-screen 0 1600x1100x24" bash -c '
    wineboot -i >/dev/null 2>&1; wineserver -w
    for l in "$WINEPREFIX"/drive_c/users/*/*; do if [ -L "$l" ]; then unlink "$l"; mkdir "$l"; fi; done
    "$0" "$@"; code=$?
    wineserver -k 2>/dev/null || true
    exit $code' "$script" "$@"
