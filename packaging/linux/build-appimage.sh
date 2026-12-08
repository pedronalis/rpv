#!/bin/bash
# Builds rpv-x86_64.AppImage: the player compiled in Ubuntu 22.04 (glibc 2.35 floor) from one commit, with
# the models and rpv.conf of the released Windows zip. Run through the CPU guard:
#   python3 scripts/cpu-proof-guard.py --heavy -- packaging/linux/build-appimage.sh <rpv-windows.zip> <commit> <version>
set -euo pipefail
zip=$(realpath "${1:?released Windows zip}")
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
commit=$(git -C "$root" rev-parse --verify "${2:?git commit (e.g. HEAD)}^{commit}")
raw_version=${3:?release version (e.g. 2026.12.6)}
version=${raw_version#v}
version=${version#V}
if ! printf '%s' "$version" | grep -qE '^[0-9]+(\.[0-9]+){1,3}$'; then
    echo "error: invalid version '$raw_version' (expected dotted numeric version like 2026.12.6)" >&2
    exit 2
fi
cache=${RPV_APPIMAGE_CACHE:-$HOME/.cache/rpv-appimage}
out=$root/target/appimage
name=rpv-appimage-build
# Pinned rustup-init binary verified by SHA-256 (never unverified curl | sh).
rustup_ver=1.29.3
rustup_url="https://static.rust-lang.org/rustup/archive/${rustup_ver}/x86_64-unknown-linux-gnu/rustup-init"
rustup_sha=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
# The AppImage project's static type 2 runtime, tag 20251108: packaging only, like Inno on Windows.
runtime_url=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

mkdir -p "$cache"/{cargo,rustup,target,out} "$out"
# A yield of the guard (exit 75) kills the container but can leave its record behind.
podman rm -f "$name" >/dev/null 2>&1 || true

rustup_init=$cache/rustup-init-$rustup_ver
if [ ! -f "$rustup_init" ]; then
    curl -sSfL -o "$rustup_init.part" "$rustup_url" && mv "$rustup_init.part" "$rustup_init"
fi
echo "$rustup_sha  $rustup_init" | sha256sum -c --quiet
chmod 755 "$rustup_init"

# The source is the commit itself, not the working tree, at a neutral path.
rm -rf "$cache/src" && mkdir "$cache/src"
git -C "$root" archive "$commit" | tar -x -C "$cache/src"

# --cgroups=disabled keeps the container inside the guard's unit, so its CPU, memory and stop apply.
podman run --rm --name "$name" --cgroups=disabled --security-opt label=disable \
    -v "$cache/src:/src:ro" -v "$cache/cargo:/cargo" -v "$cache/rustup:/rustup" \
    -v "$cache/target:/target" -v "$cache/out:/out" \
    -v "$rustup_init:/tmp/rustup-init:ro" \
    -e CARGO_HOME=/cargo -e RUSTUP_HOME=/rustup -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=4 \
    -e RPV_VERSION="$version" \
    -e DEBIAN_FRONTEND=noninteractive -w /src docker.io/library/ubuntu:22.04 bash -euc '
        apt-get -qq update >/dev/null
        apt-get -qq install -y --no-install-recommends ca-certificates curl build-essential pkg-config libasound2-dev >/dev/null
        [ -x /cargo/bin/rustup ] || /tmp/rustup-init -y -q --no-modify-path --profile minimal --default-toolchain 1.98.0
        export PATH=/cargo/bin:$PATH
        rustup -q toolchain install --profile minimal 1.98.0
        cargo +1.98.0 build -q --release --locked -p rpv --bin rpv
        strip -o /out/rpv /target/release/rpv'

if grep -q "$HOME" "$cache/out/rpv"; then echo "the player carries $HOME" >&2; exit 1; fi
if readelf -d "$cache/out/rpv" | grep -iE 'NEEDED.*\blib(avcodec|avformat|avutil|swscale|swresample)\b' >/dev/null; then
    echo "error: Linux binary links an FFmpeg shared library" >&2
    exit 1
fi
glibc=$(objdump -T "$cache/out/rpv" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1)

runtime=$cache/runtime-x86_64-20251108
if [ ! -f "$runtime" ]; then
    curl -sSfL -o "$runtime.part" "$runtime_url" && mv "$runtime.part" "$runtime"
fi
echo "$runtime_sha  $runtime" | sha256sum -c --quiet

app=$out/AppDir
rm -rf "$app" "$out/unzip"
mkdir -p "$app/usr/bin" "$app/usr/share/rpv" "$out/unzip"
unzip -q "$zip" 'rpv/share/rpv/models/*' -d "$out/unzip"
install -m 755 "$cache/out/rpv" "$app/usr/bin/rpv"
cp -r "$out/unzip/rpv/share/rpv/models" "$app/usr/share/rpv/"
install -m 644 "$root/packaging/rpv.conf" "$app/usr/share/rpv/rpv.conf"
install -m 755 "$here/AppRun" "$app/AppRun"
cp "$here/rpv.desktop" "$app/rpv.desktop"
install -D -m 644 "$here/rpv.appdata.xml" "$app/usr/share/metainfo/rpv.appdata.xml"
cp "$root/assets/icon/rpv-256.png" "$app/rpv.png"
cp "$root/assets/icon/rpv-256.png" "$app/.DirIcon"
for size in 16 24 32 48 64 128 256 512; do
    install -D -m 644 "$root/assets/icon/rpv-$size.png" "$app/usr/share/icons/hicolor/${size}x$size/apps/rpv.png"
done
install -D -m 644 "$root/assets/icon/rpv.svg" "$app/usr/share/icons/hicolor/scalable/apps/rpv.svg"
printf '%s\n' "$commit" > "$app/usr/share/rpv/build-info.txt"

mksquashfs "$app" "$out/rpv.squashfs" -root-owned -noappend -comp zstd -processors 4 -quiet
cat "$runtime" "$out/rpv.squashfs" > "$out/rpv-x86_64.AppImage.part"
chmod 755 "$out/rpv-x86_64.AppImage.part"
mv "$out/rpv-x86_64.AppImage.part" "$out/rpv-x86_64.AppImage"
rm -f "$out/rpv.squashfs"
echo "commit $commit, glibc floor $glibc"
sha256sum "$app/usr/bin/rpv" "$out/rpv-x86_64.AppImage"
