"""Compatibility tests for the historical updater probe."""

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location(
    "check_update_path", Path(__file__).with_name("check-update-path.py")
)
updater = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(updater)


def release(tag, omit=None):
    names = (*updater.ASSETS, "SHA256SUMS.txt", "SHA256SUMS.txt.sig")
    return json.dumps({
        "tag_name": tag,
        "html_url": f"https://github.com/pedronalis/rpv/releases/tag/{tag}",
        "draft": False,
        "prerelease": False,
        "assets": [{
            "name": name,
            "size": 64,
            "browser_download_url": (
                f"https://github.com/pedronalis/rpv/releases/download/{tag}/{name}"
            ),
        } for name in names if name != omit],
    })


class UpdatePathTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory(dir=updater.scratch_dir()) as tmp:
            root = Path(tmp)
            bridge_tag, target_tag = "v2026.12.12", "v0.4.0"
            bridge = root / "bridge.json"
            target = root / "target.json"
            incomplete = root / "incomplete.json"
            bridge.write_text(release(bridge_tag), encoding="utf-8")
            target.write_text(release(target_tag), encoding="utf-8")
            incomplete.write_text(release(bridge_tag, omit="rpv-setup.exe"), encoding="utf-8")
            libc = updater.build_libc(root)
            readers = {
                tag: updater.compile_reader(root, tag, libc)
                for tag in ("v2026.12.3", "v2026.12.11", bridge_tag, target_tag)
            }
            cls.live = updater.verify_channel(readers, [(target_tag, target)])
            cls.staged = updater.verify_channel(
                readers, [(bridge_tag, bridge), (target_tag, target)]
            )
            cls.missing = updater.verify_channel(
                readers, [(bridge_tag, incomplete), (target_tag, target)]
            )
            cls.stranded = updater.verify_channel(readers, [(bridge_tag, bridge)])

    def test_live_target_strands_legacy_but_staged_channel_reaches_target(self):
        for asset in updater.ASSETS:
            for source in ("v2026.12.3", "v2026.12.11"):
                with self.subTest(asset=asset, source=source):
                    self.assertEqual(self.live[source, asset], (source,))
                    self.assertEqual(
                        self.staged[source, asset], (source, "v2026.12.12", "v0.4.0")
                    )
            self.assertEqual(self.live["v2026.12.12", asset], ("v2026.12.12", "v0.4.0"))
            self.assertEqual(self.live["v0.4.0", asset], ("v0.4.0",))
        self.assertFalse(updater.reaches_target(self.live, "v0.4.0"))
        self.assertTrue(updater.reaches_target(self.staged, "v0.4.0"))

    def test_missing_windows_asset_and_bridge_only_fail(self):
        self.assertEqual(self.missing["v2026.12.11", "rpv-setup.exe"], ("v2026.12.11",))
        self.assertEqual(
            self.missing["v2026.12.11", "rpv-x86_64.AppImage"],
            ("v2026.12.11", "v2026.12.12", "v0.4.0"),
        )
        self.assertFalse(updater.reaches_target(self.missing, "v0.4.0"))
        self.assertFalse(updater.reaches_target(self.stranded, "v0.4.0"))
        self.assertEqual(
            self.stranded["v2026.12.11", "rpv-setup.exe"], ("v2026.12.11", "v2026.12.12")
        )


if __name__ == "__main__":
    unittest.main()
