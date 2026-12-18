#!/bin/bash
# Builds the portable Windows release zip (rpv-windows-<version>.zip) reproducibly from source,
# packaging/rpv.conf, and SHA-256-verified models (crates/rpv-nn/models.sha256 + rife426.json) from
# packaging/models and lab/nn/camflow/bundle.
# Run through the CPU guard:
#   python3 scripts/cpu-proof-guard.py --heavy -- scripts/build-windows-zip.sh <version> [models-dir] [out-zip]
set -euo pipefail

raw_version=${1:?usage: $0 <version> [models-dir] [out-zip]}
version=${raw_version#v}
version=${version#V}
if ! printf '%s' "$version" | grep -qE '^[0-9]+(\.[0-9]+){1,3}$'; then
    echo "error: invalid version '$raw_version' (expected dotted numeric version like 2026.12.6)" >&2
    exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
models_dir=${2:-${RPV_MODELS_DIR:-$root/packaging/models}}
out_zip_raw=${3:-$root/target/windows-zip/rpv-windows-$version.zip}
mkdir -p -- "$(dirname -- "$out_zip_raw")"
out_zip="$(cd -- "$(dirname -- "$out_zip_raw")" && pwd)/$(basename -- "$out_zip_raw")"
objdump_bin=${OBJDUMP:-$(command -v x86_64-w64-mingw32-objdump || command -v objdump)}

if [ ! -d "$models_dir" ]; then
    echo "error: models directory not found: $models_dir" >&2
    exit 1
fi

(
    cd "$root"
    RPV_VERSION="$version" cargo build --profile dist --locked --target x86_64-pc-windows-gnu -p rpv --bin rpv
)

target_dir=${CARGO_TARGET_DIR:-$root/target}
built_exe=$target_dir/x86_64-pc-windows-gnu/dist/rpv.exe
test -s "$built_exe"

stage=$(mktemp -d "${TMPDIR:-/tmp}/rpv-win-zip.XXXXXX")
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/rpv/bin" "$stage/rpv/share/rpv/models"
x86_64-w64-mingw32-strip -o "$stage/rpv/bin/rpv.exe" "$built_exe"

pe_info=$("$objdump_bin" -p "$stage/rpv/bin/rpv.exe")
if [ -z "$pe_info" ]; then
    echo "error: objdump produced empty PE header output" >&2
    exit 1
fi
if printf '%s\n' "$pe_info" | grep -iE 'DLL Name:.*\b(avcodec|avformat|avutil|swscale|swresample)' >/dev/null; then
    echo "error: rpv.exe links an FFmpeg DLL" >&2
    exit 1
fi

python3 - "$stage/rpv/bin/rpv.exe" "$version" <<'PY'
import sys
from pathlib import Path

exe_bytes = Path(sys.argv[1]).read_bytes()
ver = sys.argv[2]
has_ascii = ver.encode("ascii") in exe_bytes
has_utf16 = ver.encode("utf-16le") in exe_bytes
if not (has_ascii and has_utf16):
    sys.stderr.write(
        f"error: rpv.exe missing embedded version '{ver}' (ascii={has_ascii}, utf16={has_utf16})\n"
    )
    sys.exit(1)
PY

# Clean CRLF config directly from packaging/rpv.conf at `<prefix>/share/rpv/rpv.conf` so
# `settings::packaged_path_for("<prefix>/bin/rpv.exe")` loads it automatically (never abrir.bat / LEIA.txt).
sed 's/$/\r/' "$root/packaging/rpv.conf" > "$stage/rpv/share/rpv/rpv.conf"

# Copy ONLY verified models listed in crates/rpv-nn/models.sha256, rife426.json, and camflow-v1.json.
python3 - "$root/crates/rpv-nn/models.sha256" "$models_dir" "$stage/rpv/share/rpv/models" "$root/lab/nn/camflow/bundle" <<'PY'
import hashlib
import json
import shutil
import sys
from pathlib import Path

manifest_path = Path(sys.argv[1])
src_dir = Path(sys.argv[2])
dst_dir = Path(sys.argv[3])
cam_fallback = Path(sys.argv[4])

def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def locate(name: str) -> Path:
    p = src_dir / name
    if p.is_file():
        return p
    fb = cam_fallback / name
    if fb.is_file():
        return fb
    return p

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
    shutil.copy2(src, dst_dir / name)

print(f"verified {len(expected)} model files")
PY

stage_zip="$stage/rpv-windows.zip"
(
    cd "$stage"
    find rpv -type f | LC_ALL=C sort | zip -q -9 -@ "$stage_zip"
)

if unzip -Z1 "$stage_zip" | grep -iE '(^|/)(abrir\.bat|leia\.txt)$' >/dev/null; then
    echo "error: zip contains forbidden legacy QA file" >&2
    exit 1
fi
if ! unzip -Z1 "$stage_zip" | grep -Fx 'rpv/share/rpv/rpv.conf' >/dev/null; then
    echo "error: zip missing rpv/share/rpv/rpv.conf" >&2
    exit 1
fi

out_part=$(mktemp -- "${out_zip}.part.XXXXXX")
trap 'rm -rf -- "$stage" "$out_part"' EXIT
cp -- "$stage_zip" "$out_part"
chmod 644 -- "$out_part"
mv -- "$out_part" "$out_zip"
sha256sum -- "$stage/rpv/bin/rpv.exe" "$out_zip"
