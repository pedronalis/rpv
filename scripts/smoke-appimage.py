#!/usr/bin/env python3
"""Smoke-tests an rpv-x86_64.AppImage without hardcoded user paths.

Offline structural checks (always run):
- Extracts the AppImage into a temporary directory.
- Verifies AppRun, binary, desktop/appdata metadata, rpv.conf, and models.
- Verifies zero FFmpeg DT_NEEDED entries via readelf -d and no /home/ leak.
- Verifies all neural models against crates/rpv-nn/models.sha256 and rife426.json.

Optional playback check (when --video is provided without --extract-only):
- Launches the AppImage in an isolated XDG environment for a short timed run
  (invoke under phase3-screen-guard.py / hypr-isolado when testing playback).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

FFMPEG_RE = re.compile(r"NEEDED.*\blib(avcodec|avformat|avutil|swscale|swresample)\b", re.IGNORECASE)
HOME_LEAK_RE = re.compile(rb"/home/[A-Za-z0-9._-]+/")
VERSION_RE = re.compile(r"^[0-9]+(?:\.[0-9]+){1,3}$")
EXPECTED_UPD_INFO = "gh-releases-zsync|pedronalis|rpv|latest|rpv-x86_64.AppImage.zsync"
EXPECTED_DESKTOP_KEYS = {
    "X-AppImage-Homepage": "https://github.com/pedronalis/rpv",
    "X-AppImage-Name": "rpv",
    "X-AppImage-Arch": "x86_64",
    "X-AppImage-UpdateURL": "https://github.com/pedronalis/rpv",
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def load_expected_models(manifest: Path, models_dir: Path) -> dict[str, str]:
    expected: dict[str, str] = {}
    for raw in manifest.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        digest, name = line.split(None, 1)
        expected[name.strip()] = digest.lower()
    for man_name in ("rife426.json", "camflow-v1.json"):
        man_path = models_dir / man_name
        if not man_path.is_file():
            raise RuntimeError(f"AppImage missing {man_path.name}")
        if sha256_file(man_path) != expected.get(man_name):
            raise RuntimeError(f"AppImage {man_name} SHA-256 mismatch")
        man = json.loads(man_path.read_text(encoding="utf-8"))
        for entry in [man["head"], *man["blocks"]]:
            expected[entry["file"]] = entry["sha256"].lower()
    return expected


def verify_extracted(appdir: Path, root: Path, expect_version: str | None) -> None:
    required = [
        appdir / "AppRun",
        appdir / "usr/bin/rpv",
        appdir / "usr/lib/libxkbcommon-x11.so.0",
        appdir / "usr/lib/libxkbcommon-x11.so",
        appdir / "usr/lib/libxkbcommon.so.0",
        appdir / "usr/lib/libxkbcommon.so",
        appdir / "usr/lib/libxcb-xkb.so.1",
        appdir / "usr/lib/libXcursor.so.1",
        appdir / "usr/lib/libXcursor.so",
        appdir / "rpv.desktop",
        appdir / "usr/share/metainfo/rpv.appdata.xml",
        appdir / "usr/share/rpv/rpv.conf",
        appdir / "usr/share/rpv/build-info.txt",
        appdir / "usr/share/rpv/models",
    ]
    for path in required:
        if not path.exists():
            raise RuntimeError(f"AppImage missing required path: {path.relative_to(appdir)}")

    apprun_text = (appdir / "AppRun").read_text(encoding="utf-8")
    if "LD_LIBRARY_PATH=" not in apprun_text or "$here/usr/lib" not in apprun_text:
        raise RuntimeError("AppImage AppRun missing LD_LIBRARY_PATH fallback to $here/usr/lib")

    forbidden_lib_prefixes = (
        "libc.so",
        "libm.so",
        "libpthread.so",
        "libdl.so",
        "libgcc_s.so",
        "libX11.so",
        "libxcb.so",
        "libvulkan.so",
        "libasound.so",
        "libwayland-client.so",
    )
    for lib_entry in (appdir / "usr/lib").iterdir():
        if lib_entry.name.startswith(forbidden_lib_prefixes):
            raise RuntimeError(f"AppImage usr/lib must not bundle host/driver library: {lib_entry.name}")

    binary = appdir / "usr/bin/rpv"
    readelf = shutil.which("readelf")
    if not readelf:
        raise RuntimeError("readelf not found in PATH")
    dyn = subprocess.check_output([readelf, "-d", str(binary)], text=True)
    if FFMPEG_RE.search(dyn):
        raise RuntimeError("AppImage usr/bin/rpv links an FFmpeg shared library")

    raw_bin = binary.read_bytes()
    leak = HOME_LEAK_RE.search(raw_bin)
    if leak:
        raise RuntimeError(f"AppImage usr/bin/rpv contains personal path leak: {leak.group(0)!r}")

    if expect_version:
        clean = expect_version.lstrip("vV")
        if clean.encode("ascii") not in raw_bin:
            raise RuntimeError(f"AppImage usr/bin/rpv does not contain expected version {clean!r}")

    desktop_path = appdir / "rpv.desktop"
    desktop_text = desktop_path.read_text(encoding="utf-8")
    desktop_kv: dict[str, str] = {}
    for line in desktop_text.splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            desktop_kv[k.strip()] = v.strip()
    for key, want in EXPECTED_DESKTOP_KEYS.items():
        if desktop_kv.get(key) != want:
            raise RuntimeError(
                f"AppImage rpv.desktop {key}={desktop_kv.get(key)!r} (expected {want!r})"
            )
    desktop_ver = desktop_kv.get("X-AppImage-Version", "")
    if expect_version:
        clean = expect_version.lstrip("vV")
        if desktop_ver != clean:
            raise RuntimeError(
                f"AppImage rpv.desktop X-AppImage-Version={desktop_ver!r} != {clean!r}"
            )
    elif not VERSION_RE.match(desktop_ver):
        raise RuntimeError(f"AppImage rpv.desktop missing valid X-AppImage-Version: {desktop_ver!r}")
    if dfv := shutil.which("desktop-file-validate"):
        subprocess.run([dfv, str(desktop_path)], check=True, stdout=subprocess.DEVNULL)

    conf_got = (appdir / "usr/share/rpv/rpv.conf").read_text(encoding="utf-8")
    conf_want = (root / "packaging/rpv.conf").read_text(encoding="utf-8")
    if conf_got != conf_want:
        raise RuntimeError("AppImage usr/share/rpv/rpv.conf diverges from packaging/rpv.conf")

    models_dir = appdir / "usr/share/rpv/models"
    expected = load_expected_models(root / "crates/rpv-nn/models.sha256", models_dir)
    actual_files = sorted(p.name for p in models_dir.iterdir() if p.is_file())
    if actual_files != sorted(expected):
        raise RuntimeError(
            f"AppImage models set mismatch: got {actual_files}, expected {sorted(expected)}"
        )
    for name, want_sha in sorted(expected.items()):
        got_sha = sha256_file(models_dir / name)
        if got_sha != want_sha:
            raise RuntimeError(f"model SHA-256 mismatch for {name}: {got_sha} != {want_sha}")


def verify_upd_info(appimage: Path) -> None:
    readelf = shutil.which("readelf")
    if not readelf:
        raise RuntimeError("readelf not found in PATH")
    out = subprocess.check_output([readelf, "-p", ".upd_info", str(appimage)], text=True)
    if EXPECTED_UPD_INFO not in out:
        raise RuntimeError(
            f"AppImage .upd_info missing {EXPECTED_UPD_INFO!r}; got: {out.strip()!r}"
        )


def verify_zsync(zsync_path: Path, appimage: Path) -> None:
    raw = zsync_path.read_bytes()
    sep = raw.find(b"\n\n")
    if sep < 0:
        raise RuntimeError(f"malformed zsync file (missing header separator): {zsync_path}")
    header_bytes = raw[:sep]
    leak = HOME_LEAK_RE.search(header_bytes)
    if leak:
        raise RuntimeError(f".zsync header contains personal path leak: {leak.group(0)!r}")
    header = header_bytes.decode("utf-8", errors="strict")
    lines = dict(line.split(": ", 1) for line in header.splitlines() if ": " in line)
    if not header.startswith("zsync: "):
        raise RuntimeError(f".zsync missing zsync: header ({zsync_path})")
    if lines.get("Filename") != appimage.name:
        raise RuntimeError(
            f".zsync Filename={lines.get('Filename')!r} (expected {appimage.name!r})"
        )
    if lines.get("URL") != appimage.name:
        raise RuntimeError(f".zsync URL={lines.get('URL')!r} (expected {appimage.name!r})")
    want_len = str(appimage.stat().st_size)
    if lines.get("Length") != want_len:
        raise RuntimeError(f".zsync Length={lines.get('Length')!r} (expected {want_len!r})")


def run_playback_smoke(appimage: Path, video: Path, duration_s: int) -> None:
    xid_alert = Path.home() / ".local/share/hypr-isolado/run/XID-ALERT"
    if xid_alert.exists():
        raise RuntimeError(f"refusing graphical smoke while XID-ALERT is active: {xid_alert}")
    with tempfile.TemporaryDirectory(prefix="rpv-appimage-run-") as tmp:
        tmp_path = Path(tmp)
        timing = tmp_path / "timing.csv"
        env = os.environ.copy()
        env["XDG_CONFIG_HOME"] = str(tmp_path / "config")
        env["XDG_STATE_HOME"] = str(tmp_path / "state")
        env["XDG_CACHE_HOME"] = str(tmp_path / "cache")
        cmd = [
            str(appimage),
            "--duration",
            str(duration_s),
            "--log-timing",
            str(timing),
            str(video),
        ]
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=duration_s + 45)
        if proc.returncode != 0:
            raise RuntimeError(
                f"AppImage playback failed (exit {proc.returncode}): {proc.stderr.strip()}"
            )
        if not timing.is_file() or timing.stat().st_size == 0:
            raise RuntimeError("AppImage playback produced no timing log")


def main() -> int:
    parser = argparse.ArgumentParser(description="Smoke-test an rpv-x86_64.AppImage")
    parser.add_argument("appimage", type=Path, help="Path to rpv-x86_64.AppImage")
    parser.add_argument("--expect-version", help="Expected embedded version string (e.g. 2026.12.6)")
    parser.add_argument("--video", type=Path, help="Optional video file for live playback smoke")
    parser.add_argument("--duration", type=int, default=3, help="Playback smoke duration in seconds")
    parser.add_argument(
        "--extract-only",
        action="store_true",
        help="Run only offline structural/ELF/model checks (no display or GPU)",
    )
    parser.add_argument(
        "--require-zsync",
        action="store_true",
        help="Fail if sibling <appimage>.zsync is missing",
    )
    args = parser.parse_args()

    appimage = args.appimage.resolve()
    if not appimage.is_file():
        print(f"error: AppImage not found: {appimage}", file=sys.stderr)
        return 2

    verify_upd_info(appimage)
    zsync_path = Path(f"{appimage}.zsync")
    if zsync_path.is_file():
        verify_zsync(zsync_path, appimage)
    elif args.require_zsync:
        print(f"error: .zsync file not found: {zsync_path}", file=sys.stderr)
        return 2

    root = repo_root()
    with tempfile.TemporaryDirectory(prefix="rpv-appimage-extract-") as tmp:
        subprocess.run(
            [str(appimage), "--appimage-extract"],
            cwd=tmp,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        verify_extracted(Path(tmp) / "squashfs-root", root, args.expect_version)
    print(f"ok: AppImage structure, metadata, .upd_info, ELF, rpv.conf, and models verified ({appimage.name})")

    if args.video and not args.extract_only:
        video = args.video.resolve()
        if not video.is_file():
            print(f"error: video file not found: {video}", file=sys.stderr)
            return 2
        run_playback_smoke(appimage, video, args.duration)
        print(f"ok: AppImage playback smoke passed ({args.duration}s)")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
