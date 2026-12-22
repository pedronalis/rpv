#!/usr/bin/env bash
# Install an already verified local release; DESTDIR supports staging without touching the desktop.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
prefix=${PREFIX:-"$HOME/.local"}
stage=${DESTDIR:-}
[[ $prefix = /* ]] || { echo 'PREFIX must be absolute' >&2; exit 2; }
target_dir=${CARGO_TARGET_DIR:-target}
profile=${RPV_INSTALL_PROFILE:-dist}
bin_dir="$target_dir/$profile"
models_src=${RPV_MODELS_DIR:-packaging/models}
# rpv-pktcmp is FFmpeg's packet oracle (cargo build --release --features ffmpeg); opt-in.
binaries=(rpv rpv-timing-check)
[[ ${RPV_INSTALL_PKTCMP:-} = 1 ]] && binaries+=(rpv-pktcmp)
for binary in "${binaries[@]}"; do
    [[ -x $bin_dir/$binary ]] || { echo "Build $bin_dir/$binary first" >&2; exit 1; }
done
# The installed player is the FFmpeg-free default build; a --features ffmpeg player needs
# RPV_ALLOW_FFMPEG=1.
command -v readelf >/dev/null || { echo 'readelf is needed to check the player' >&2; exit 1; }
command -v python3 >/dev/null || { echo 'python3 is needed to verify models' >&2; exit 1; }
if readelf -d "$bin_dir/rpv" | grep -qE 'NEEDED.*\[lib(av|sw)'; then
    [[ ${RPV_ALLOW_FFMPEG:-} = 1 ]] || {
        echo "$bin_dir/rpv links FFmpeg: build it without --features ffmpeg" >&2
        exit 1
    }
fi
install -d "$stage$prefix/bin" "$stage$prefix/share/applications" "$stage$prefix/share/rpv/models"
for binary in "${binaries[@]}"; do
    install -m 755 "$bin_dir/$binary" "$stage$prefix/bin/$binary"
done
python3 - crates/rpv-nn/models.sha256 "$models_src" "$stage$prefix/share/rpv/models" <<'PY'
import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

manifest_path = Path(sys.argv[1])
src_dir = Path(sys.argv[2])
dst_dir = Path(sys.argv[3])

def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def locate(name: str) -> Path:
    return src_dir / name

expected: dict[str, str] = {}
for raw_line in manifest_path.read_text(encoding="utf-8").splitlines():
    line = raw_line.strip()
    if not line or line.startswith("#"):
        continue
    parts = line.split()
    if len(parts) < 2:
        raise SystemExit(f"malformed models.sha256 line: {raw_line}")
    expected[parts[1]] = parts[0].lower()

for man_name in ("rife426.json",):
    if man_name not in expected:
        raise SystemExit(f"models.sha256 missing {man_name}")
    man_path = locate(man_name)
    if not man_path.is_file():
        raise SystemExit(f"missing model file: {man_path}")
    if sha256_file(man_path) != expected[man_name]:
        raise SystemExit(f"SHA-256 mismatch for {man_path}")
    man_data = json.loads(man_path.read_text(encoding="utf-8"))
    for entry in [man_data["head"], *man_data["blocks"]]:
        name = entry["file"]
        if "/" in name or "\\" in name or ".." in name:
            raise SystemExit(f"unsafe {man_name} file name: {name}")
        expected[name] = entry["sha256"].lower()

for name, want_sha in sorted(expected.items()):
    src = locate(name)
    if not src.is_file():
        raise SystemExit(f"missing verified model file: {src}")
    got_sha = sha256_file(src)
    if got_sha != want_sha:
        raise SystemExit(f"SHA-256 mismatch for {name}: got {got_sha}, want {want_sha}")
    dst_file = dst_dir / name
    shutil.copy2(src, dst_file)
    os.chmod(dst_file, 0o644)

retired = (
    "camflow-v1.json",
    "cam_head.rpvnn",
    "cam_block0.rpvnn",
    "cam_block1.rpvnn",
    "cam_block2.rpvnn",
    "cam_block3.rpvnn",
)
for name in retired:
    stale = dst_dir / name
    if stale.exists():
        stale.unlink()

print(f"verified and installed {len(expected)} model files")
PY
# Fixed sizes win over scalable in hicolor lookup, so 16-32 px get the simplified drawing.
icons="$stage$prefix/share/icons/hicolor"
for size in 16 24 32 48 64 128 256 512; do
    install -D -m 644 "assets/icon/rpv-$size.png" "$icons/${size}x$size/apps/rpv.png"
done
install -D -m 644 assets/icon/rpv.svg "$icons/scalable/apps/rpv.svg"
# Desktop Exec arguments use their own quoting, independent of shell quoting.
executable="$prefix/bin/rpv"
executable=${executable//\\/\\\\}
executable=${executable//\"/\\\"}
executable=${executable//\$/\\\$}
executable=${executable//\`/\\\`}
executable=${executable//%/%%}
# xdg-open's generic mode (Hyprland, Sway) splits Exec on spaces and keeps the quotes,
# so a quoted path never launches: quote only a path that needs it.
[[ $executable =~ ^[A-Za-z0-9/._+-]+$ ]] || executable="\"$executable\""
cat > "$stage$prefix/share/applications/rpv.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=rpv
Comment=Video player
Exec=$executable %f
Icon=rpv
Terminal=false
Categories=AudioVideo;Video;Player;
$(grep '^MimeType=' packaging/linux/rpv.desktop)
StartupNotify=false
DESKTOP
{
    git rev-parse HEAD
    git branch --show-current
    sha256sum "${binaries[@]/#/$bin_dir/}"
    readelf -d "$bin_dir/rpv" | grep -E 'NEEDED.*\[lib(av|sw)' || echo 'ffmpeg: not linked'
    git status --porcelain --untracked-files=no
} > "$stage$prefix/share/rpv/build-info.txt"
if [[ -z $stage ]] && command -v update-desktop-database >/dev/null; then
    update-desktop-database "$prefix/share/applications"
fi
if [[ -z $stage ]] && command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" || true
fi
printf 'Installed in %s%s; origin in share/rpv/build-info.txt\n' "$stage" "$prefix"
