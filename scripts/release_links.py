"""Pin public download links independently of the updater's /latest channel."""

from pathlib import Path
import re

RELEASES = "https://github.com/pedronalis/rpv/releases/"
COMPARISON_PAGES = (
    "site/vs/anime4k.html",
    "site/vs/lossless-scaling.html",
    "site/vs/madvr.html",
    "site/vs/svp.html",
    "site/vs/vlc-mpv.html",
)
NUMERIC_TAG = r"v[0-9]+(?:\.[0-9]+){1,3}"
RELEASE_LINK = re.compile(
    rf"{re.escape(RELEASES)}(?:(?:latest/download/|download/{NUMERIC_TAG}/)"
    rf"(?P<asset>[A-Za-z0-9_.-]+)|latest|tag/{NUMERIC_TAG})(?![A-Za-z0-9_./-])"
)
SHIELDS = "https://img.shields.io/"
RELEASE_BADGE = re.compile(
    rf"{re.escape(SHIELDS)}(?:github/v/release/pedronalis/rpv|badge/Release-{NUMERIC_TAG}-27272a)"
    r"(?![A-Za-z0-9_./-])"
)


def public_pages(root: Path) -> list[Path]:
    return sorted([
        *root.glob("README*.md"),
        *(path for path in (root / "site").rglob("*") if path.is_file()
          and path.suffix in {".html", ".md", ".js", ".json", ".xml"}),
    ])


def pin_release_links(text: str, version: str) -> str:
    def pin(match: re.Match[str]) -> str:
        asset = match.group("asset")
        return RELEASES + (f"download/v{version}/{asset}" if asset else f"tag/v{version}")

    text = RELEASE_LINK.sub(pin, text)
    return RELEASE_BADGE.sub(f"{SHIELDS}badge/Release-v{version}-27272a", text)
