#!/bin/bash
# Builds rpv-x86_64.AppImage and rpv-x86_64.AppImage.zsync: the player compiled in Ubuntu 22.04
# (glibc 2.35 floor) from one commit, with the models and rpv.conf of the released Windows zip.
# Run through the CPU guard:
#   python3 scripts/cpu-proof-guard.py --heavy -- packaging/linux/build-appimage.sh <rpv-windows.zip> <commit> <version>
set -euo pipefail
zip=$(realpath -- "${1:?released Windows zip}")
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
update_info="gh-releases-zsync|pedronalis|rpv|latest|rpv-x86_64.AppImage.zsync"
# Pinned rustup-init binary verified by SHA-256 (never unverified curl | sh).
rustup_ver=1.29.3
rustup_url="https://static.rust-lang.org/rustup/archive/${rustup_ver}/x86_64-unknown-linux-gnu/rustup-init"
rustup_sha=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
# The AppImage project's static type 2 runtime, tag 20251108: packaging only, like Inno on Windows.
runtime_url=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

container_rt=${CONTAINER_RT:-}
if [ -z "$container_rt" ]; then
    if command -v podman >/dev/null 2>&1; then
        container_rt=podman
    elif command -v docker >/dev/null 2>&1; then
        container_rt=docker
    else
        echo "error: neither podman nor docker is available" >&2
        exit 1
    fi
fi

mkdir -p "$cache"/{cargo,rustup,target,out} "$out"
# A yield of the guard (exit 75) kills the container but can leave its record behind.
"$container_rt" rm -f "$name" >/dev/null 2>&1 || true
trap '"$container_rt" rm -f "$name" >/dev/null 2>&1 || true' EXIT

rt_flags=()
if [ "$container_rt" = "podman" ]; then
    # --cgroups=disabled keeps the container inside the guard's unit, so its CPU, memory and stop apply.
    rt_flags=(--cgroups=disabled --security-opt label=disable)
else
    rt_flags=(--security-opt label=disable --cpus=4 --memory=12g -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)")
fi

rustup_init=$cache/rustup-init-$rustup_ver
if [ ! -f "$rustup_init" ]; then
    dl_tmp=$(mktemp "$cache/rustup-init.XXXXXX")
    curl --proto '=https' --tlsv1.2 -sSfL -o "$dl_tmp" "$rustup_url"
    if ! printf '%s  %s\n' "$rustup_sha" "$dl_tmp" | sha256sum -c --quiet; then
        rm -f "$dl_tmp"
        exit 1
    fi
    mv "$dl_tmp" "$rustup_init"
fi
echo "$rustup_sha  $rustup_init" | sha256sum -c --quiet
chmod 755 "$rustup_init"

# The source is the commit itself, not the working tree, at a neutral path.
rm -rf "$cache/src" && mkdir "$cache/src"
git -C "$root" archive "$commit" | tar -x -C "$cache/src"

"$container_rt" run --rm --name "$name" "${rt_flags[@]}" \
    -v "$cache/src:/src:ro" -v "$cache/cargo:/cargo" -v "$cache/rustup:/rustup" \
    -v "$cache/target:/target" -v "$cache/out:/out" \
    -v "$rustup_init:/tmp/rustup-init:ro" \
    -e CARGO_HOME=/cargo -e RUSTUP_HOME=/rustup -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=4 \
    -e RPV_VERSION="$version" \
    -e DEBIAN_FRONTEND=noninteractive -w /src docker.io/library/ubuntu:22.04 bash -euc '
        fix_owner() {
            if [ -n "${HOST_UID:-}" ] && [ -n "${HOST_GID:-}" ]; then
                chown -R "$HOST_UID:$HOST_GID" /out /cargo /rustup /target || true
            fi
        }
        trap fix_owner EXIT
        apt-get -qq update >/dev/null
        apt-get -qq install -y --no-install-recommends ca-certificates curl build-essential pkg-config libasound2-dev libxkbcommon-x11-0 libxcursor1 >/dev/null
        [ -x /cargo/bin/rustup ] || /tmp/rustup-init -y -q --no-modify-path --profile minimal --default-toolchain 1.98.0
        export PATH=/cargo/bin:$PATH
        rustup -q toolchain install --profile minimal 1.98.0
        cargo +1.98.0 build -q --profile dist --locked -p rpv --bin rpv
        strip -o /out/rpv /target/dist/rpv
        mkdir -p /out/lib
        for lib in libxkbcommon-x11.so.0 libxkbcommon.so.0 libxcb-xkb.so.1 libXcursor.so.1; do
            cp -L "/usr/lib/x86_64-linux-gnu/$lib" "/out/lib/$lib"
        done'

if grep -aF -- "$HOME" "$cache/out/rpv" >/dev/null; then echo "the player carries $HOME" >&2; exit 1; fi
needed=$(readelf -d "$cache/out/rpv")
if [ -z "$needed" ]; then
    echo "error: readelf produced empty dynamic section" >&2
    exit 1
fi
if printf '%s\n' "$needed" | grep -iE 'NEEDED.*\blib(avcodec|avformat|avutil|swscale|swresample)\b' >/dev/null; then
    echo "error: Linux binary links an FFmpeg shared library" >&2
    exit 1
fi
glibc=$(objdump -T "$cache/out/rpv" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1)

runtime=$cache/runtime-x86_64-20251108
if [ ! -f "$runtime" ]; then
    rt_tmp=$(mktemp "$cache/runtime.XXXXXX")
    curl --proto '=https' --tlsv1.2 -sSfL -o "$rt_tmp" "$runtime_url"
    if ! printf '%s  %s\n' "$runtime_sha" "$rt_tmp" | sha256sum -c --quiet; then
        rm -f "$rt_tmp"
        exit 1
    fi
    mv "$rt_tmp" "$runtime"
fi
echo "$runtime_sha  $runtime" | sha256sum -c --quiet

app=$out/AppDir
rm -rf "$app" "$out/unzip"
mkdir -p "$app/usr/bin" "$app/usr/share/rpv/models" "$out/unzip"
unzip -q "$zip" 'rpv/share/rpv/models/*' -d "$out/unzip"
# Verify every extracted model against the commit's SHA-256 manifest before copying into AppDir.
python3 - "$cache/src/crates/rpv-nn/models.sha256" "$out/unzip/rpv/share/rpv/models" "$app/usr/share/rpv/models" <<'PY'
import hashlib, json, shutil, sys
from pathlib import Path

manifest_path, src_dir, dst_dir = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3])
def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

expected: dict[str, str] = {}
for raw_line in manifest_path.read_text(encoding="utf-8").splitlines():
    line = raw_line.strip()
    if not line or line.startswith("#"):
        continue
    parts = line.split()
    if len(parts) < 2:
        raise SystemExit(f"malformed models.sha256 line: {raw_line}")
    expected[parts[1]] = parts[0].lower()

for man_name in ("rife426.json", "camflow-v1.json"):
    if man_name not in expected:
        raise SystemExit(f"models.sha256 missing {man_name}")
    man_path = src_dir / man_name
    if not man_path.is_file():
        raise SystemExit(f"missing {man_name} in zip models")
    if sha256_file(man_path) != expected[man_name]:
        raise SystemExit(f"SHA-256 mismatch for {man_name}")
    man_data = json.loads(man_path.read_text(encoding="utf-8"))
    for entry in [man_data["head"], *man_data["blocks"]]:
        name = entry["file"]
        if "/" in name or "\\" in name or ".." in name:
            raise SystemExit(f"unsafe {man_name} file name: {name}")
        expected[name] = entry["sha256"].lower()

for name, want_sha in sorted(expected.items()):
    src = src_dir / name
    if not src.is_file():
        raise SystemExit(f"missing verified model file in zip: {name}")
    got_sha = sha256_file(src)
    if got_sha != want_sha:
        raise SystemExit(f"SHA-256 mismatch for {name}: got {got_sha}, want {want_sha}")
    shutil.copy2(src, dst_dir / name)
PY
install -m 755 "$cache/out/rpv" "$app/usr/bin/rpv"
mkdir -p "$app/usr/lib"
for lib in libxkbcommon-x11.so.0 libxkbcommon.so.0 libxcb-xkb.so.1 libXcursor.so.1; do
    if [ ! -f "$cache/out/lib/$lib" ]; then
        echo "error: missing bundled library $lib from build container" >&2
        exit 1
    fi
    if grep -aF -- "$HOME" "$cache/out/lib/$lib" >/dev/null; then
        echo "error: bundled library $lib carries $HOME" >&2
        exit 1
    fi
    install -m 644 "$cache/out/lib/$lib" "$app/usr/lib/$lib"
done
ln -sf libxkbcommon-x11.so.0 "$app/usr/lib/libxkbcommon-x11.so"
ln -sf libxkbcommon.so.0 "$app/usr/lib/libxkbcommon.so"
ln -sf libXcursor.so.1 "$app/usr/lib/libXcursor.so"
install -m 644 "$cache/src/packaging/rpv.conf" "$app/usr/share/rpv/rpv.conf"
install -m 755 "$cache/src/packaging/linux/AppRun" "$app/AppRun"
python3 - "$cache/src/packaging/linux/rpv.desktop" "$app/rpv.desktop" "$version" <<'PY'
import sys
from pathlib import Path

src, dst, version = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
lines = [
    line
    for line in src.read_text(encoding="utf-8").splitlines()
    if not line.startswith("X-AppImage-")
]
lines.extend([
    "X-AppImage-Homepage=https://github.com/pedronalis/rpv",
    "X-AppImage-Name=rpv",
    f"X-AppImage-Version={version}",
    "X-AppImage-Arch=x86_64",
    "X-AppImage-UpdateURL=https://github.com/pedronalis/rpv",
])
dst.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$app/rpv.desktop"
fi
install -D -m 644 "$cache/src/packaging/linux/rpv.appdata.xml" "$app/usr/share/metainfo/rpv.appdata.xml"
cp "$cache/src/assets/icon/rpv-256.png" "$app/rpv.png"
cp "$cache/src/assets/icon/rpv-256.png" "$app/.DirIcon"
for size in 16 24 32 48 64 128 256 512; do
    install -D -m 644 "$cache/src/assets/icon/rpv-$size.png" "$app/usr/share/icons/hicolor/${size}x$size/apps/rpv.png"
done
install -D -m 644 "$cache/src/assets/icon/rpv.svg" "$app/usr/share/icons/hicolor/scalable/apps/rpv.svg"
printf '%s\n' "$commit" > "$app/usr/share/rpv/build-info.txt"

cp "$runtime" "$out/runtime-upd"
python3 - "$out/runtime-upd" "$update_info" <<'PY'
import re, subprocess, sys
from pathlib import Path

rt_path, info = Path(sys.argv[1]), sys.argv[2]
sections = subprocess.check_output(["readelf", "-S", "-W", str(rt_path)], text=True)
m = re.search(r"\.upd_info\s+\S+\s+[0-9a-fA-F]+\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)", sections)
if not m:
    raise SystemExit("error: .upd_info ELF section not found in runtime")
offset, size = int(m.group(1), 16), int(m.group(2), 16)
payload = info.encode("ascii") + b"\x00"
if len(payload) > size:
    raise SystemExit(f"error: update info ({len(payload)} B) exceeds .upd_info ({size} B)")
data = bytearray(rt_path.read_bytes())
if any(data[offset : offset + size]):
    raise SystemExit("error: .upd_info section in runtime is not empty")
data[offset : offset + len(payload)] = payload
rt_path.write_bytes(data)
PY

mksquashfs "$app" "$out/rpv.squashfs" -root-owned -noappend -comp zstd -processors 4 -quiet
cat "$out/runtime-upd" "$out/rpv.squashfs" > "$out/rpv-x86_64.AppImage.part"
chmod 755 "$out/rpv-x86_64.AppImage.part"
mv "$out/rpv-x86_64.AppImage.part" "$out/rpv-x86_64.AppImage"
rm -f "$out/rpv.squashfs" "$out/runtime-upd"

if ! readelf -p .upd_info "$out/rpv-x86_64.AppImage" | grep -Fq -- "$update_info"; then
    echo "error: .upd_info verification failed on AppImage" >&2
    exit 1
fi

if command -v zsyncmake >/dev/null 2>&1; then
    (cd "$out" && zsyncmake -u rpv-x86_64.AppImage -o rpv-x86_64.AppImage.zsync.part rpv-x86_64.AppImage && mv rpv-x86_64.AppImage.zsync.part rpv-x86_64.AppImage.zsync)
else
    zsync_flags=()
    if [ "$container_rt" = "podman" ]; then
        zsync_flags=(--cgroups=disabled --security-opt label=disable)
    else
        zsync_flags=(--security-opt label=disable --cpus=2 --memory=2g -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)")
    fi
    "$container_rt" run --rm --name "$name" "${zsync_flags[@]}" \
        -v "$out:/out" -e DEBIAN_FRONTEND=noninteractive -w /out \
        docker.io/library/ubuntu:22.04 bash -euc '
            fix_owner() {
                if [ -n "${HOST_UID:-}" ] && [ -n "${HOST_GID:-}" ]; then
                    chown "$HOST_UID:$HOST_GID" /out/rpv-x86_64.AppImage.zsync* || true
                fi
            }
            trap fix_owner EXIT
            apt-get -qq update >/dev/null
            apt-get -qq install -y --no-install-recommends zsync >/dev/null
            zsyncmake -u rpv-x86_64.AppImage -o rpv-x86_64.AppImage.zsync.part rpv-x86_64.AppImage
            mv rpv-x86_64.AppImage.zsync.part rpv-x86_64.AppImage.zsync'
fi

python3 - "$out/rpv-x86_64.AppImage.zsync" "$out/rpv-x86_64.AppImage" <<'PY'
import sys
from pathlib import Path

zsync_path, app_path = Path(sys.argv[1]), Path(sys.argv[2])
raw = zsync_path.read_bytes()
sep = raw.find(b"\n\n")
if sep < 0:
    raise SystemExit("error: malformed .zsync file (missing header separator)")
header = raw[:sep].decode("utf-8", errors="strict")
lines = dict(line.split(": ", 1) for line in header.splitlines() if ": " in line)
if not header.startswith("zsync: "):
    raise SystemExit("error: .zsync missing zsync header line")
if lines.get("Filename") != "rpv-x86_64.AppImage":
    raise SystemExit(f"error: unexpected .zsync Filename: {lines.get('Filename')!r}")
if lines.get("URL") != "rpv-x86_64.AppImage":
    raise SystemExit(f"error: unexpected .zsync URL: {lines.get('URL')!r}")
if lines.get("Length") != str(app_path.stat().st_size):
    raise SystemExit(f"error: .zsync Length mismatch: {lines.get('Length')!r}")
PY

echo "commit $commit, glibc floor $glibc"
sha256sum "$app/usr/bin/rpv" "$out/rpv-x86_64.AppImage" "$out/rpv-x86_64.AppImage.zsync"
