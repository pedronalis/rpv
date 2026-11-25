"""Tests of the redraw target generator (teacher.py), CPU, temporary dataset root, tiny random teacher.

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= uv run --project lab/nn python -m unittest lab/nn/test_teacher.py
"""
import hashlib
import json
import os
import signal
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

os.environ["CUDA_VISIBLE_DEVICES"] = ""   # CPU only, even when a runner drops the variable
import cv2  # noqa: E402
import numpy as np  # noqa: E402
import torch  # noqa: E402

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import degrade  # noqa: E402
import eval as lab_eval  # noqa: E402
import prep  # noqa: E402
import teacher  # noqa: E402

torch.set_num_threads(2)
TILES = 4
REAL = Path("/media/SSD/IA/rpv-nn/teacher/realesr-animevideov3.pth")


def write_ycc(path, ycc):
    assert cv2.imwrite(str(path), np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])


def picture(seed, size=512):
    """Smooth in-gamut RGB with distinct channels, as coded Y'CbCr."""
    rng = np.random.default_rng(seed)
    small = rng.random((size // 32, size // 32, 3)).astype(np.float32)
    return lab_eval.rgb_to_ycc(cv2.resize(small, (size, size), interpolation=cv2.INTER_LINEAR))


class Base(unittest.TestCase):
    def setUp(self):
        self.assertFalse(torch.cuda.is_available(), "these tests must never touch the GPU")
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for kind in ("hr", "lq1x", "lq2x"):
            (self.root / "anime" / kind).mkdir(parents=True)
        self.names = [f"s00c00_f{i:04d}_0000_0000.png" for i in range(TILES)]
        for i, name in enumerate(self.names):
            hr = picture(i)
            write_ycc(self.root / "anime/hr" / name, hr)
            write_ycc(self.root / "anime/lq1x" / name, hr)
            write_ycc(self.root / "anime/lq2x" / name, hr[::2, ::2])
        (self.root / "clips").mkdir()
        self.weights = self.root / "teacher/tiny.pth"
        self.weights.parent.mkdir()
        self.save_teacher()
        for number in (signal.SIGINT, signal.SIGTERM):
            self.addCleanup(signal.signal, number, signal.getsignal(number))
        self.addCleanup(teacher.STOP.clear)
        self.prep_paths()
        self.manifest = dict(set="anime", ceiling_bytes=25 * 10 ** 9, max_step=3.0, sources=[], held_out=[], tiles=TILES,
                             clips=[dict(clip="s00c00", tiles=self.names,
                                         sha256=degrade.clip_digest(self.root / "anime", self.names))],
                             total_bytes=prep.directory_bytes())
        self.write_manifest()

    def prep_paths(self):
        for name, value in (("OUT", self.root), ("SET", self.root / "anime"), ("REDRAW", self.root / "anime/hr-redraw")):
            patcher = mock.patch.object(prep, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def save_teacher(self, zero=False):
        torch.manual_seed(3)
        net = teacher.SRVGG(nf=4, nc=1)
        if zero:
            for module in net.body:
                if isinstance(module, torch.nn.Conv2d):
                    torch.nn.init.zeros_(module.weight)
                    torch.nn.init.zeros_(module.bias)
        torch.save({"params": net.state_dict()}, self.weights)

    def write_manifest(self):
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))

    def read_manifest(self):
        return json.loads((self.root / "manifest.json").read_text())

    def run_main(self, *extra):
        return teacher.main(["--root", str(self.root), "--weights", str(self.weights), *extra])

    def redrawn(self):
        return sorted(p.name for p in (self.root / "anime/hr-redraw").glob("*.png"))


class Generate(Base):
    def test_one_file_per_tile_in_the_layout_of_hr(self):
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.redrawn(), self.names)
        for name in self.names:
            img = cv2.imread(str(self.root / "anime/hr-redraw" / name), cv2.IMREAD_UNCHANGED)
            self.assertEqual((img.shape, img.dtype), ((512, 512, 3), np.uint8))

    def test_a_zero_teacher_returns_the_input_tile(self):
        """Pins the colour conversion, the channel order and the 4x reduction together."""
        self.save_teacher(zero=True)
        self.assertEqual(self.run_main(), 0)
        for name in self.names:
            source = teacher.read_tile(self.root / "anime/hr" / name).astype(int)
            out = teacher.read_tile(self.root / "anime/hr-redraw" / name).astype(int)
            self.assertLessEqual(np.abs(out - source).max(), 1, name)
            self.assertGreater(np.abs(out - source[..., ::-1]).max(), 1)   # the check would see a channel swap

    def test_the_reduction_is_the_mean_of_each_4x4_block_after_the_clip(self):
        block = torch.arange(16, dtype=torch.float32).reshape(4, 4) / 15          # mean 0.5
        block[0, 0] = 5.0                                                        # clipped to 1 before the mean
        big = block.repeat(8, 8).expand(1, 3, 32, 32)
        out = teacher.redraw(lambda x: big, [np.full((8, 8, 3), 128, np.uint8)], torch.device("cpu"))[0]
        expected = lab_eval.rgb_to_ycc(np.full((8, 8, 3), (block.clamp(0, 1).mean()).item(), np.float32))
        self.assertTrue(np.array_equal(out, expected))

    def test_existing_files_are_skipped_untouched(self):
        self.assertEqual(self.run_main(), 0)
        before = {n: (self.root / "anime/hr-redraw" / n).stat().st_mtime_ns for n in self.names}
        with mock.patch.object(teacher, "redraw", side_effect=AssertionError("recomputed")):
            self.assertEqual(self.run_main(), 0)
        self.assertEqual(before, {n: (self.root / "anime/hr-redraw" / n).stat().st_mtime_ns for n in self.names})

    def test_an_interrupted_run_resumes_and_completes_and_the_manifest_waits_for_it(self):
        original = teacher.redraw
        calls = []

        def interrupted(*args):
            calls.append(1)
            if len(calls) == 1:
                os.kill(os.getpid(), signal.SIGINT)    # the guard's stop, through the real handler
            return original(*args)
        with mock.patch.object(teacher, "redraw", interrupted):
            self.assertEqual(self.run_main(), teacher.EXIT_STOPPED)
        self.assertEqual(len(self.redrawn()), 1)        # CPU batch of 1: stopped after the current batch
        self.assertNotIn("hr_redraw", self.read_manifest())
        teacher.STOP.clear()
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.redrawn(), self.names)
        entry = self.read_manifest()["hr_redraw"]
        self.assertEqual(entry["tiles"], TILES)
        self.assertEqual(entry["folder"], "anime/hr-redraw")
        self.assertEqual(entry["teacher"], "tiny.pth")
        self.assertEqual(entry["teacher_sha256"], hashlib.sha256(self.weights.read_bytes()).hexdigest())
        self.assertEqual(entry["bytes"], sum((self.root / "anime/hr-redraw" / n).stat().st_size for n in self.names))
        self.assertIn("4x4 area mean", entry["recipe"])
        self.assertEqual(self.read_manifest()["total_bytes"], self.manifest["total_bytes"])   # the rest is kept
        self.assertFalse(list(self.root.glob("*.part")))

    def test_a_zero_byte_tile_left_by_a_reset_is_redrawn_before_the_manifest_entry(self):
        self.assertEqual(self.run_main(), 0)
        path = self.root / "anime/hr-redraw" / self.names[1]
        good = path.read_bytes()
        self.manifest = self.read_manifest()
        del self.manifest["hr_redraw"]
        self.write_manifest()
        path.write_bytes(b"")
        self.assertNotEqual(self.run_main("--verify", str(TILES)), 0)
        with mock.patch.object(teacher, "redraw", side_effect=RuntimeError("reset")):
            with self.assertRaises(RuntimeError):     # it is not skipped as present
                self.run_main()
        self.assertNotIn("hr_redraw", self.read_manifest())
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(path.read_bytes(), good)
        self.assertEqual(self.read_manifest()["hr_redraw"]["bytes"],
                         sum((self.root / "anime/hr-redraw" / n).stat().st_size for n in self.names))
        path.write_bytes(b"")
        self.assertEqual(prep.verify(), 1)

    def test_stale_temporaries_are_removed_at_start(self):
        out = self.root / "anime/hr-redraw"
        out.mkdir()
        (out / (self.names[0] + ".part")).write_bytes(b"half")
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(sorted(p.name for p in out.iterdir()), self.names)

    def test_refuses_to_pass_the_disk_ceiling(self):
        self.manifest["ceiling_bytes"] = teacher.tree_bytes(self.root) + 1000
        self.write_manifest()
        with self.assertRaises(SystemExit) as stop:
            self.run_main()
        self.assertIn("ceiling", str(stop.exception.code))
        self.assertEqual(self.redrawn(), [])
        self.assertNotIn("hr_redraw", self.read_manifest())

    def test_refuses_to_mix_teachers(self):
        self.assertEqual(self.run_main(), 0)
        torch.manual_seed(9)
        torch.save({"params": teacher.SRVGG(nf=4, nc=1).state_dict()}, self.weights)
        with self.assertRaises(SystemExit):
            self.run_main()


class Verify(Base):
    def test_passes_on_an_intact_set_and_fails_after_one_file_is_altered(self):
        self.assertNotEqual(self.run_main("--verify"), 0)     # nothing recorded yet
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.run_main("--verify", str(TILES)), 0)
        path = self.root / "anime/hr-redraw" / self.names[2]
        ycc = teacher.read_tile(path).copy()
        ycc[10, 10, 0] = (int(ycc[10, 10, 0]) + 5) % 256
        write_ycc(path, ycc)
        self.assertEqual(self.run_main("--verify", str(TILES)), 1)

    def test_the_seed_draws_other_tiles(self):
        self.assertEqual(self.run_main(), 0)
        drawn = []
        with mock.patch.object(teacher, "read_tile", side_effect=lambda path: drawn.append(path.name) or
                               cv2.imread(str(path), cv2.IMREAD_COLOR)[..., ::-1]):
            for seed in ("0", "1"):
                self.assertEqual(self.run_main("--verify", "2", "--seed", seed), 0)
        self.assertNotEqual(drawn[:4], drawn[4:])

    def test_a_different_teacher_fails(self):
        self.assertEqual(self.run_main(), 0)
        self.save_teacher(zero=True)
        self.assertEqual(self.run_main("--verify", "1"), 1)


class Manifest(Base):
    def test_prep_verify_passes_after_the_redraw_and_counts_its_files(self):
        self.assertEqual(prep.verify(), 0)
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(prep.verify(), 0)
        (self.root / "anime/hr-redraw" / self.names[1]).unlink()
        self.assertEqual(prep.verify(), 1)

    def test_prep_ceiling_counts_the_redraw_folder(self):
        self.assertEqual(self.run_main(), 0)
        entry = self.read_manifest()
        entry["ceiling_bytes"] = entry["total_bytes"] + entry["hr_redraw"]["bytes"] - 1
        (self.root / "manifest.json").write_text(json.dumps(entry))
        self.assertEqual(prep.verify(), 1)

    def test_the_teacher_never_reaches_the_export(self):
        for name in ("export.py", "rpvnn.py", "vectors.py"):
            self.assertNotIn("teacher", (HERE / name).read_text(), name)


@unittest.skipUnless(REAL.exists(), "real teacher weights not copied")
class RealWeights(unittest.TestCase):
    def test_the_published_weights_load_strictly_as_64_features_16_blocks(self):
        net = teacher.load_teacher(REAL, torch.device("cpu"))
        self.assertEqual((net.body[0].out_channels, sum(isinstance(m, torch.nn.Conv2d) for m in net.body)), (64, 18))
        self.assertEqual(teacher.sha256(REAL), "b8a8376811077954d82ca3fcf476f1ac3da3e8a68a4f4d71363008000a18b75d")


if __name__ == "__main__":
    unittest.main()
