#!/usr/bin/env python3
"""Check the RPV updater's historical path through one or more /latest offers."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parent.parent
REPO = "pedronalis/rpv"
ASSETS = ("rpv-x86_64.AppImage", "rpv-setup.exe")
NO_UPDATER = "v2026.12.2"
DEFAULT_BRIDGE = "v2026.12.12"


def scratch_dir() -> Path:
    root = ROOT / "target/update-path"
    root.mkdir(parents=True, exist_ok=True)
    return root


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True)


def build_libc(root: Path) -> Path:
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    version = next(pkg["version"] for pkg in lock["package"] if pkg["name"] == "libc")
    package = root / "probe-deps"
    package.mkdir()
    (package / "lib.rs").touch()
    manifest = package / "Cargo.toml"
    manifest.write_text(
        '[package]\nname = "rpv-update-path-probe"\nversion = "0.0.0"\nedition = "2024"\n'
        '[lib]\npath = "lib.rs"\n'
        f'[dependencies]\nlibc = "={version}"\n[workspace]\n',
        encoding="utf-8",
    )
    output = subprocess.check_output(
        ["cargo", "build", "--offline", "--manifest-path", str(manifest),
         "--target-dir", str(package / "target"), "--message-format=json"],
        text=True,
    )
    for line in output.splitlines():
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and message["target"]["name"] == "libc":
            return next(Path(name) for name in message["filenames"] if name.endswith(".rlib"))
    raise ValueError("Cargo did not produce the pinned libc library")


def compile_reader(root: Path, tag: str, libc: Path, *, appimage: bool = False) -> Path:
    source = root / release_tag(tag)
    source.mkdir()
    (source / "update.rs").write_text(
        git("show", f"{tag}:crates/rpv/src/update.rs"), encoding="utf-8"
    )
    # The oldest updater predates manifest signatures and has no ed25519 module.
    tree = git("ls-tree", tag, "--", "crates/rpv/src/ed25519.rs")
    (source / "ed25519.rs").write_text(
        git("show", f"{tag}:crates/rpv/src/ed25519.rs") if tree else "", encoding="utf-8"
    )
    harness = source / "probe.rs"
    harness.write_bytes((ROOT / "scripts/update-path-probe.rs").read_bytes())
    probe = source / "probe"
    command = [
        "rustc", "--edition=2024", "--extern", f"libc={libc}", str(harness), "-o", str(probe)
    ]
    if appimage:
        command.extend(["--cfg", "appimage_proof"])
    subprocess.run(
        command, check=True, env={**os.environ, "RPV_RELEASE_VERSION": tag.removeprefix("v")}
    )
    return probe


def verify_channel(
    readers: dict[str, Path], offers: list[tuple[str, Path]],
) -> dict[tuple[str, str], tuple[str, ...]]:
    paths = {}
    for source in readers:
        for asset in ASSETS:
            path = [source]
            for offered_tag, json_file in offers:
                current = path[-1]
                result = subprocess.run(
                    [readers[current], "offer", current, asset, json_file],
                    text=True, capture_output=True, check=False,
                )
                if result.returncode == 2:
                    print(
                        f"{current} parsing {offered_tag} ({asset}): {result.stderr.strip()}",
                        file=sys.stderr,
                    )
                    continue
                result.check_returncode()
                newer = result.stdout.strip()
                if newer == "true":
                    path.append(offered_tag)
                elif newer != "false":
                    raise ValueError(f"unexpected decision from {current}: {newer!r}")
            paths[source, asset] = tuple(path)
    return paths


def reaches_target(paths: dict[tuple[str, str], tuple[str, ...]], target: str) -> bool:
    return bool(paths) and all(path[-1] == target for path in paths.values())


def release_tag(raw: str) -> str:
    if re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", raw):
        return raw
    raise ValueError(f"expected a stable numeric tag, got {raw!r}")


def github(path: str, *flags: str) -> str:
    return subprocess.check_output(
        ["gh", "api", "--hostname", "github.com", *flags, f"repos/{REPO}/releases{path}"], text=True, timeout=30
    )


def save_offer(root: Path, raw: str, expected: str | None = None) -> tuple[str, Path]:
    release = json.loads(raw)
    tag = release_tag(release["tag_name"])
    if (expected is not None and tag != expected) or release["draft"] or release["prerelease"]:
        raise ValueError(f"unexpected stable release {tag!r}, expected {expected!r}")
    path = root / f"{tag}.json"
    path.write_text(raw, encoding="utf-8")
    return tag, path


def check_web_latest(tag: str) -> None:
    url = f"https://github.com/{REPO}/releases"
    location = subprocess.check_output(
        ["curl", "--disable", "-fsS", "--max-time", "15", "-o", os.devnull,
         "-w", "%{redirect_url}", f"{url}/latest"],
        text=True,
    )
    if location != f"{url}/tag/{tag}":
        raise ValueError(f"GitHub web /latest redirected to {location!r}; API offered {tag}")
    print(f"GitHub web /latest and API /latest both offer {tag}.")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Check Windows Setup and Linux AppImage update reachability for published RPV tags.",
        epilog=("Simulation assumes each installed client completes the first offer while it is "
                "available. The live check compares the GitHub API and web /latest."),
    )
    parser.add_argument(
        "--simulate", action="store_true",
        help="simulate two offers, first the published bridge and then the target",
    )
    parser.add_argument("--bridge", default=DEFAULT_BRIDGE, help="published bridge tag for simulation")
    parser.add_argument("--target", help="desired stable tag (default: live API /latest)")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(dir=scratch_dir()) as scratch:
        root = Path(scratch)
        target = release_tag(args.target) if args.target else None
        if args.simulate:
            bridge = release_tag(args.bridge)
            bridge_offer = save_offer(root, github(f"/tags/{bridge}"), bridge)
            if target:
                target_offer = save_offer(root, github(f"/tags/{target}"), target)
            else:
                target_offer = save_offer(root, github("/latest"))
            target = target_offer[0]
            if target == bridge:
                raise ValueError("bridge and target must be different tags")
            offers = [bridge_offer, target_offer]
            print(f"SIMULATION: successive /latest offers {bridge} then {target}.")
        else:
            latest = save_offer(root, github("/latest"))
            check_web_latest(latest[0])
            offers = [latest]
            target = target or latest[0]
            print(f"LIVE: /latest offers only {latest[0]}; desired target is {target}.")

        pages = json.loads(github("?per_page=100", "--paginate", "--slurp"))
        published = {
            release_tag(release["tag_name"])
            for page in pages for release in page
            if not release["draft"] and not release["prerelease"]
        }
        if target not in published or any(tag not in published for tag, _ in offers):
            raise ValueError("release catalog disagrees with the update offers or target")
        print(f"{NO_UPDATER} predates the updater and is outside this check.")
        libc = build_libc(root)
        readers = {
            tag: compile_reader(root, tag, libc)
            for tag in sorted(published - {NO_UPDATER}, key=lambda tag: [
                int(part) for part in tag[1:].split(".")
            ])
        }
        paths = verify_channel(readers, offers)
        for (source, asset), path in paths.items():
            outcome = "reached" if path[-1] == target else "blocked"
            print(f"{source:>11}  {asset:<22}  {outcome:7}  {' -> '.join(path)}")
        remaining = sum(path[-1] != target for path in paths.values())
        print(f"{len(paths) - remaining}/{len(paths)} source/package pairs reach {target}.")
        return 0 if reaches_target(paths, target) else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        raise SystemExit(1) from None
