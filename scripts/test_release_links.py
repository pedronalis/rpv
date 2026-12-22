"""Exercise a real release bump and catch bridge-sensitive public links."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
RELEASES = "https://github.com/pedronalis/rpv/releases"


class ReleaseLinksTest(unittest.TestCase):
    def test_bump_pins_distribution_links_and_checker_rejects_stale_links(self):
        source = Path(os.environ.get("RPV_RELEASE_LINK_FIXTURE", ROOT))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for directory in ("site", "packaging"):
                shutil.copytree(source / directory, root / directory)
            for file in (
                *[path.name for path in source.glob("README*.md")],
                "crates/rpv/src/update.rs", "crates/rpv/src/controls.rs",
                "scripts/release-checksums.sh", "scripts/release-bump.py",
                "scripts/smoke-appimage.py", "scripts/build-windows-zip.sh",
            ):
                destination = root / file
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source / file, destination)
            def run(script, *args):
                return subprocess.run(
                    [sys.executable, str(source / "scripts" / script), *args, "--root", str(root)],
                    capture_output=True, text=True,
                )
            bump = run(
                "release-bump.py", "0.4.1", "--date", "2026-12-20",
                "--appimage-sha256", "a" * 64, "--inno-sha256", "b" * 64,
            )
            self.assertEqual(bump.returncode, 0, bump.stderr)
            against = {
                "README.md": f"{RELEASES}/tag/v0.4.1",
                "site/index.html": f"{RELEASES}/download/v0.4.1/rpv-x86_64.AppImage",
                "site/ja/guide/480p-anime-1440p-monitor.html": f"{RELEASES}/download/v0.4.1/rpv-setup.exe",
                "site/vs/svp.html": f"{RELEASES}/tag/v0.4.1",
            }
            for file, target in against.items():
                with self.subTest(file=file):
                    text = (root / file).read_text()
                    self.assertIn(target, text, file)
                    self.assertNotIn(f"{RELEASES}/latest", text)
            comparisons = sorted((root / "site/vs").glob("*.html"))
            self.assertEqual(len(comparisons), 5)
            for page in comparisons:
                with self.subTest(comparison=page.name):
                    before = (source / "site/vs" / page.name).read_text()
                    text = page.read_text()
                    data = re.search(r'<script type="application/ld\+json">([^<]+)</script>', text)
                    app = next(
                        node for node in json.loads(data.group(1))["@graph"]
                        if node.get("@type") == "SoftwareApplication"
                        or (isinstance(node.get("@type"), list) and "SoftwareApplication" in node["@type"])
                    )
                    self.assertEqual(
                        (app["softwareVersion"], app["dateModified"], app["downloadUrl"]),
                        ("0.4.1", "2026-12-20", f"{RELEASES}/tag/v0.4.1"),
                    )
                    self.assertNotIn("fileSize", app)
                    if "v0.3.0" in before:
                        self.assertIn("v0.3.0", text)
            guides = [
                page for page in (root / "site").rglob("*.html")
                if page.parent.name in {"guide", "guia"}
            ]
            self.assertEqual(len(guides), 4)
            for page in guides:
                with self.subTest(guide=page.name):
                    before = (source / page.relative_to(root)).read_text()
                    text = page.read_text()
                    cta = re.search(r'<div class="cta-row">(.*?)</div>', text, re.S).group(1)
                    self.assertIn(f"{RELEASES}/download/v0.4.1/rpv-setup.exe", cta)
                    self.assertIn(f"{RELEASES}/download/v0.4.1/rpv-x86_64.AppImage", cta)
                    self.assertNotIn("MiB", cta)
                    if "v0.3.0" in before:
                        self.assertIn("v0.3.0", text)
            self.assertNotIn("/github/v/release/pedronalis/rpv", (root / "README.md").read_text())
            self.assertIn("rpv v0.3.0", (root / "README.md").read_text())
            guide_sitemap = (
                "<loc>https://pedronalis.github.io/rpv/ja/guide/480p-anime-1440p-monitor.html</loc>"
                "\n    <lastmod>2026-12-20</lastmod>"
            )
            self.assertIn(guide_sitemap, (root / "site/sitemap.xml").read_text())
            checked = run("check-release-metadata.py")
            self.assertEqual(checked.returncode, 0, checked.stdout + checked.stderr)
            guide = root / "site/ja/guide/480p-anime-1440p-monitor.html"
            good = guide.read_text()
            for wrong in (f"{RELEASES}/latest", f"{RELEASES}/tag/v0.4.0"):
                guide.write_text(good.replace(f"{RELEASES}/tag/v0.4.1", wrong))
                checked = run("check-release-metadata.py")
                self.assertEqual(checked.returncode, 1, checked.stdout + checked.stderr)
                self.assertIn("site/ja/guide/480p-anime-1440p-monitor.html", checked.stdout + checked.stderr)
            guide.write_text(good.replace("Linux AppImage</a>", "Linux AppImage（38.9 MiB）</a>"))
            checked = run("check-release-metadata.py")
            self.assertEqual(checked.returncode, 1, checked.stdout + checked.stderr)
            self.assertIn("site/ja/guide/480p-anime-1440p-monitor.html", checked.stderr)
            guide.write_text(good)
            svp = root / "site/vs/svp.html"
            before = svp.read_text()
            svp.write_text(before.replace('"dateModified": "2026-12-20"', '"dateModified": "2026-12-19"'))
            checked = run("check-release-metadata.py")
            self.assertEqual(checked.returncode, 1, checked.stdout + checked.stderr)
            self.assertIn("site/vs/svp.html", checked.stderr)


if __name__ == "__main__":
    unittest.main()
