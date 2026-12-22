#!/usr/bin/env python3
"""Atomically bumps the rpv release version across packaging and site metadata files.

Updated files:
- packaging/linux/aur/PKGBUILD
- packaging/linux/aur/.SRCINFO
- packaging/linux/rpv.appdata.xml
- packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.yaml
- packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.locale.en-US.yaml
- packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.installer.yaml
- Public release links in README translations and the site
- Site home-page release metadata
- site/sitemap.xml

All edits are computed and validated in memory before any file is written.
Use --dry-run to preview the unified diff without touching disk.
"""

from __future__ import annotations

import argparse
import datetime as dt
import difflib
import os
import re
import sys
import tempfile
from pathlib import Path

from release_links import COMPARISON_PAGES, pin_release_links, public_pages

VERSION_RE = re.compile(r"^[0-9]+(?:\.[0-9]+){1,3}$")
DATE_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def sub_required(pattern: str, repl: str, text: str, label: str, flags: int = 0, count: int = 1) -> str:
    new_text, n = re.subn(pattern, repl, text, count=count, flags=flags)
    if n == 0:
        raise ValueError(f"pattern not found for {label}: {pattern}")
    return new_text


def parse_checksums(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) >= 2 and SHA256_RE.match(parts[0]):
            base = Path(parts[1].lstrip("*")).name
            out[base] = parts[0].lower()
    return out


def update_pkgbuild(text: str, version: str, appimage_sha: str | None) -> str:
    text = sub_required(r"(?m)^pkgver=.*$", f"pkgver={version}", text, "PKGBUILD pkgver")
    text = sub_required(r"(?m)^pkgrel=.*$", "pkgrel=1", text, "PKGBUILD pkgrel")
    if appimage_sha:
        text = sub_required(
            r"(?ms)^(sha256sums=\(\n\s*)'[0-9a-fA-F]{64}'",
            rf"\g<1>'{appimage_sha.lower()}'",
            text,
            "PKGBUILD appimage sha256",
        )
    return text


def update_srcinfo(text: str, version: str, appimage_sha: str | None) -> str:
    text = sub_required(r"(?m)^\tpkgver = .*$", f"\tpkgver = {version}", text, ".SRCINFO pkgver")
    text = sub_required(r"(?m)^\tpkgrel = .*$", "\tpkgrel = 1", text, ".SRCINFO pkgrel")
    text = sub_required(
        r"(?m)^\tnoextract = rpv-[0-9.]+-x86_64\.AppImage$",
        f"\tnoextract = rpv-{version}-x86_64.AppImage",
        text,
        ".SRCINFO noextract",
    )
    text = sub_required(
        r"(?m)^\tsource = rpv-[0-9.]+-x86_64\.AppImage::https://github\.com/pedronalis/rpv/releases/download/v[0-9.]+/rpv-x86_64\.AppImage$",
        f"\tsource = rpv-{version}-x86_64.AppImage::https://github.com/pedronalis/rpv/releases/download/v{version}/rpv-x86_64.AppImage",
        text,
        ".SRCINFO source",
    )
    if appimage_sha:
        text = sub_required(
            r"(?m)^(\tsha256sums = )[0-9a-fA-F]{64}$",
            rf"\g<1>{appimage_sha.lower()}",
            text,
            ".SRCINFO appimage sha256",
            count=1,
        )
    return text


def update_appdata(text: str, version: str, date_str: str) -> str:
    existing = re.compile(rf'(?m)^(\s*)<release version="{re.escape(version)}" date="[^"]*"\s*/>$')
    if existing.search(text):
        return existing.sub(rf'\g<1><release version="{version}" date="{date_str}" />', text, count=1)
    return sub_required(
        r"(?m)^(\s*<releases>\n)(\s*)",
        rf'\g<1>\g<2><release version="{version}" date="{date_str}" />\n\g<2>',
        text,
        "rpv.appdata.xml <releases>",
    )


def update_winget_version(text: str, version: str) -> str:
    return sub_required(
        r'(?m)^PackageVersion: "[^"]+"$',
        f'PackageVersion: "{version}"',
        text,
        "winget version PackageVersion",
    )


def update_winget_locale(text: str, version: str) -> str:
    text = sub_required(
        r'(?m)^PackageVersion: "[^"]+"$',
        f'PackageVersion: "{version}"',
        text,
        "winget locale PackageVersion",
    )
    text = sub_required(
        r"(?m)^ReleaseNotesUrl: https://github\.com/pedronalis/rpv/releases/tag/v[0-9.]+$",
        f"ReleaseNotesUrl: https://github.com/pedronalis/rpv/releases/tag/v{version}",
        text,
        "winget locale ReleaseNotesUrl",
    )
    return text


def update_winget_installer(text: str, version: str, date_str: str, inno_sha: str | None) -> str:
    text = sub_required(
        r'(?m)^PackageVersion: "[^"]+"$',
        f'PackageVersion: "{version}"',
        text,
        "winget installer PackageVersion",
    )
    text = sub_required(
        r'(?m)^(\s+DisplayVersion: )"[^"]+"$',
        rf'\g<1>"{version}"',
        text,
        "winget installer DisplayVersion",
    )
    text = sub_required(
        r"(?m)^ReleaseDate: [0-9]{4}-[0-9]{2}-[0-9]{2}$",
        f"ReleaseDate: {date_str}",
        text,
        "winget installer ReleaseDate",
    )
    text = sub_required(
        r"(?m)^(\s+InstallerUrl: )https://github\.com/pedronalis/rpv/releases/download/v[0-9.]+/rpv-inno\.exe$",
        rf"\g<1>https://github.com/pedronalis/rpv/releases/download/v{version}/rpv-inno.exe",
        text,
        "winget installer InstallerUrl",
    )
    if inno_sha:
        text = sub_required(
            r"(?m)^(\s+InstallerSha256: )[0-9a-fA-F]{64}$",
            rf"\g<1>{inno_sha.upper()}",
            text,
            "winget installer InstallerSha256",
        )
    return text


SITE_PAGES = ["site/index.html", "site/pt-BR/index.html", "site/ja/index.html", "site/zh-CN/index.html"]


def update_site_application(text: str, version: str, date_str: str) -> str:
    text = sub_required(
        r'("softwareVersion":\s*)"[^"]+"',
        rf'\g<1>"{version}"',
        text,
        "site JSON-LD softwareVersion",
    )
    text = sub_required(
        r'("dateModified":\s*)"[0-9]{4}-[0-9]{2}-[0-9]{2}"',
        rf'\g<1>"{date_str}"',
        text,
        "site JSON-LD dateModified",
    )
    return sub_required(
        r'("downloadUrl":\s*)"https://github\.com/pedronalis/rpv/releases/tag/v[0-9.]+"',
        rf'\g<1>"https://github.com/pedronalis/rpv/releases/tag/v{version}"',
        text,
        "site JSON-LD downloadUrl",
    )


def update_site_index(text: str, version: str, date_str: str) -> str:
    text = update_site_application(text, version, date_str)
    text = sub_required(
        r'(id="specs-heading">[^<(]*\(v)[0-9.]+(\))',
        rf"\g<1>{version}\g<2>",
        text,
        "site/index.html specs heading",
    )
    text = sub_required(
        r"(<dd>v)[0-9.]+( \()[0-9]{4}-[0-9]{2}-[0-9]{2}(\))",
        rf"\g<1>{version}\g<2>{date_str}\g<3>",
        text,
        "site/index.html release spec",
    )
    return text


def update_sitemap(text: str, date_str: str, changed_articles: list[str]) -> str:
    # The home page in every language carries the release facts.
    text, n = re.subn(
        r"(<loc>https://pedronalis\.github\.io/rpv/(?:pt-BR/|ja/|zh-CN/)?</loc>\s*<lastmod>)[0-9]{4}-[0-9]{2}-[0-9]{2}(</lastmod>)",
        rf"\g<1>{date_str}\g<2>",
        text,
    )
    if n != len(SITE_PAGES):
        raise ValueError(f"site/sitemap.xml lastmod: expected {len(SITE_PAGES)} home pages, found {n}")
    if changed_articles:
        pages = "|".join(re.escape(path) for path in changed_articles)
        text = re.sub(
            rf"(<loc>https://pedronalis\.github\.io/rpv/(?:{pages})</loc>\s*<lastmod>)[0-9-]+(</lastmod>)",
            rf"\g<1>{date_str}\g<2>",
            text,
        )
    return text


def atomic_write(path: Path, content: str) -> None:
    mode = (path.stat().st_mode & 0o777) if path.exists() else 0o644
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as f:
            f.write(content)
        os.chmod(tmp_name, mode)
        os.replace(tmp_name, path)
    except BaseException:
        if os.path.exists(tmp_name):
            os.unlink(tmp_name)
        raise


def main() -> int:
    parser = argparse.ArgumentParser(description="Atomically bump rpv release version metadata")
    parser.add_argument("version", help="Release version (e.g. 2026.12.6 or v2026.12.6)")
    parser.add_argument(
        "--date",
        default=dt.date.today().isoformat(),
        help="Release date YYYY-MM-DD (default: today)",
    )
    parser.add_argument("--checksums", type=Path, help="Optional SHA256SUMS.txt to read hashes from")
    parser.add_argument(
        "--allow-missing-hashes",
        action="store_true",
        help="Allow --checksums that omit rpv-x86_64.AppImage or rpv-inno.exe",
    )
    parser.add_argument("--appimage-sha256", help="Override AppImage SHA-256 for AUR PKGBUILD/.SRCINFO")
    parser.add_argument("--inno-sha256", help="Override rpv-inno.exe SHA-256 for Winget installer manifest")
    parser.add_argument("--root", type=Path, default=repo_root(), help="Repository root override")
    parser.add_argument("--dry-run", action="store_true", help="Print unified diffs without writing files")
    args = parser.parse_args()

    version = args.version.strip().lstrip("vV")
    if not VERSION_RE.fullmatch(version):
        print(f"error: invalid version {args.version!r}", file=sys.stderr)
        return 2
    if not DATE_RE.fullmatch(args.date):
        print(f"error: invalid date {args.date!r} (expected YYYY-MM-DD)", file=sys.stderr)
        return 2
    try:
        dt.date.fromisoformat(args.date)
    except ValueError:
        print(f"error: impossible calendar date {args.date!r}", file=sys.stderr)
        return 2

    appimage_sha = args.appimage_sha256
    inno_sha = args.inno_sha256
    if args.checksums:
        sums = parse_checksums(args.checksums)
        appimage_sha = appimage_sha or sums.get("rpv-x86_64.AppImage")
        inno_sha = inno_sha or sums.get("rpv-inno.exe")
        if not args.allow_missing_hashes:
            missing = [
                name
                for name, val in [
                    ("rpv-x86_64.AppImage", appimage_sha),
                    ("rpv-inno.exe", inno_sha),
                ]
                if not val
            ]
            if missing:
                print(
                    f"error: --checksums missing required entries: {', '.join(missing)} "
                    "(pass --allow-missing-hashes to override)",
                    file=sys.stderr,
                )
                return 2

    for label, sha in [("appimage", appimage_sha), ("inno", inno_sha)]:
        if sha and not SHA256_RE.fullmatch(sha):
            print(f"error: invalid {label} SHA-256: {sha!r}", file=sys.stderr)
            return 2

    root = args.root.resolve()
    targets: list[tuple[Path, str, str]] = []

    plan = [
        (root / "packaging/linux/aur/PKGBUILD", lambda t: update_pkgbuild(t, version, appimage_sha)),
        (root / "packaging/linux/aur/.SRCINFO", lambda t: update_srcinfo(t, version, appimage_sha)),
        (root / "packaging/linux/rpv.appdata.xml", lambda t: update_appdata(t, version, args.date)),
        (
            root / "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.yaml",
            lambda t: update_winget_version(t, version),
        ),
        (
            root / "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.locale.en-US.yaml",
            lambda t: update_winget_locale(t, version),
        ),
        (
            root / "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.installer.yaml",
            lambda t: update_winget_installer(t, version, args.date, inno_sha),
        ),
        *((root / page, lambda t: update_site_index(t, version, args.date)) for page in SITE_PAGES),
        *((root / page, lambda t: update_site_application(t, version, args.date))
          for page in COMPARISON_PAGES),
    ]

    for path, updater in plan:
        old = path.read_text(encoding="utf-8")
        new = pin_release_links(updater(old), version)
        targets.append((path, old, new))

    planned = {path for path, _, _ in targets}
    for path in public_pages(root):
        if path not in planned:
            old = path.read_text(encoding="utf-8")
            new = pin_release_links(old, version)
            if new != old:
                targets.append((path, old, new))

    site = root / "site"
    articles = [
        path.relative_to(site).as_posix()
        for path, old, new in targets
        if path.is_relative_to(site) and path.suffix == ".html" and path.name != "index.html"
        and old != new
    ]
    sitemap = site / "sitemap.xml"
    old = sitemap.read_text(encoding="utf-8")
    targets.append((sitemap, old, update_sitemap(old, args.date, articles)))

    if args.dry_run:
        for path, old, new in targets:
            rel = str(path.relative_to(root))
            diff = difflib.unified_diff(
                old.splitlines(keepends=True),
                new.splitlines(keepends=True),
                fromfile=f"a/{rel}",
                tofile=f"b/{rel}",
                n=1,
            )
            sys.stdout.writelines(diff)
        print(f"dry-run ok: {len(targets)} files validated for v{version} ({args.date})")
        return 0

    for path, old, new in targets:
        if new != old:
            atomic_write(path, new)
    print(f"bumped {len(targets)} files to v{version} ({args.date})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
