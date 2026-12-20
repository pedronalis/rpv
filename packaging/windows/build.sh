#!/bin/bash
# Builds rpv-setup.exe from a released Windows zip: the Inno setup compiled in Wine, embedded in the
# window drawn in Rust. Build rpv.exe with RPV_VERSION=<version> so it carries its release version.
# Run through the CPU guard:
#   python3 scripts/cpu-proof-guard.py --heavy -- packaging/windows/build.sh <rpv-windows.zip> <version> [inno]
set -euo pipefail
zip=$(realpath "${1:?released zip}")
version=${2:?version}
version=${version#v}
version=${version#V}
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
work=$root/target/windows-setup
prefix=${INNO_PREFIX:-$HOME/.cache/rpv-windows/wine-inno}
objdump_bin=${OBJDUMP:-$(command -v x86_64-w64-mingw32-objdump || command -v objdump)}

rm -rf "$work"
mkdir -p "$work/stage" "$work/unzip" "$work/out"
unzip -q "$zip" -d "$work/unzip"
cp "$work/unzip/rpv/bin/rpv.exe" "$work/stage/"
if "$objdump_bin" -p "$work/stage/rpv.exe" | grep -iE 'DLL Name:.*\b(avcodec|avformat|avutil|swscale|swresample)' >/dev/null; then
    echo "error: rpv.exe links an FFmpeg DLL" >&2
    exit 1
fi
# Always source the clean versioned config (never recycle old zip configs or QA scripts).
sed 's/$/\r/' "$root/packaging/rpv.conf" > "$work/stage/rpv.conf"
cp -r "$work/unzip/rpv/share/rpv/models" "$work/stage/"
cp "$root/assets/icon/rpv.ico" "$work/stage/"
cp "$root/packaging/windows/rpv.iss" "$work/"

# The compiler only needs its own prefix or container; no display, no link into the real home.
if command -v wine >/dev/null 2>&1 && [ -d "$prefix" ]; then
    (cd "$work" && env -u DISPLAY -u WAYLAND_DISPLAY WINEPREFIX="$prefix" WINEDEBUG=-all WINEDLLOVERRIDES=winemenubuilder.exe=d \
      wine 'C:\Inno\ISCC.exe' /Q "/DAppVersion=$version" /DStage=stage rpv.iss)
else
    inno_rt=${CONTAINER_RT:-}
    if [ -z "$inno_rt" ]; then
        if command -v docker >/dev/null 2>&1; then
            inno_rt=docker
        elif command -v podman >/dev/null 2>&1; then
            inno_rt=podman
        else
            echo "error: neither wine ($prefix) nor docker/podman is available for ISCC.exe" >&2
            exit 1
        fi
    fi
    "$inno_rt" run --rm --security-opt label=disable --cpus=4 --memory=4g -v "$work:/work" "${INNO_IMAGE:-amake/innosetup@sha256:26a5d82c288fb243aacb5919e528fe3a35a11ec510cbcd79131b32d2c28a2d19}" \
        /Q "/DAppVersion=$version" /DStage=stage rpv.iss
fi
test -s "$work/out/rpv-inno.exe"
[ "${3:-}" = inno ] && exit 0

RPV_SETUP_PAYLOAD=$work/out/rpv-inno.exe RPV_SETUP_VERSION=$version cargo build --profile dist --locked --target x86_64-pc-windows-gnu -p rpv-setup
# The CPU guard gives each checkout its own target folder; the dist profile strips symbols directly.
x86_64-w64-mingw32-strip -o "$work/rpv-setup.exe" "${CARGO_TARGET_DIR:-$root/target}/x86_64-pc-windows-gnu/dist/rpv-setup.exe"
if "$objdump_bin" -p "$work/rpv-setup.exe" | grep -iE 'DLL Name:.*\b(avcodec|avformat|avutil|swscale|swresample)' >/dev/null; then
    echo "error: rpv-setup.exe links an FFmpeg DLL" >&2
    exit 1
fi
sha256sum "$work/stage/rpv.exe" "$work/out/rpv-inno.exe" "$work/rpv-setup.exe"
