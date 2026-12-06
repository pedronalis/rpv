"""Tests of the AnimeJaNai target generator (teacher_janai.py): our logic only, no GPU, no real ONNX model.

    python3 scripts/cpu-proof-guard.py --heavy -- /home/linuxbrew/.linuxbrew/bin/python3 -m pytest lab/nn/test_teacher_janai.py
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

os.environ["CUDA_VISIBLE_DEVICES"] = ""
import cv2  # noqa: E402
import numpy as np  # noqa: E402

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import eval as lab_eval  # noqa: E402
import teacher_janai as tj  # noqa: E402

TILES = 4
LEVELS = ("tj-light", "tj-medium", "tj-current")


def nearest(rgb):
    """Stand-in model: plain 2x pixel repeat of float RGB (1, 3, h, w)."""
    return rgb.repeat(2, 2).repeat(2, 3)


def picture(seed, size=32):
    rng = np.random.default_rng(seed)
    small = rng.random((size // 8, size // 8, 3)).astype(np.float32)
    return lab_eval.rgb_to_ycc(cv2.resize(small, (size, size), interpolation=cv2.INTER_LINEAR))


class Base(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.source = self.root / tj.SOURCE
        self.source.mkdir(parents=True)
        self.out = self.root / tj.FOLDER
        self.names = [f"s00c00_f{i:04d}_0000_0000.png" for i in range(TILES)]
        for i, name in enumerate(self.names):
            assert cv2.imwrite(str(self.source / name), np.ascontiguousarray(picture(i)[..., ::-1]))
        self.teacher = self.root / "yardstick/fake.onnx"
        self.teacher.parent.mkdir()
        self.teacher.write_bytes(b"model one")
        self.manifest = dict(ceiling_bytes=10 ** 9, sources=[dict(height=996), dict(height=1080)], hr_redraw=dict(tiles=1))
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))
        self.calls = []
        patcher = mock.patch.object(tj, "load_teacher", lambda path: lambda ycc: tj.redraw(self.model, ycc))
        patcher.start()
        self.addCleanup(patcher.stop)
        for number in (signal.SIGINT, signal.SIGTERM):
            self.addCleanup(signal.signal, number, signal.getsignal(number))
        self.addCleanup(tj.STOP.clear)

    def model(self, rgb):
        self.calls.append(1)
        return nearest(rgb)

    def run_main(self, *extra):
        return tj.main(["--root", str(self.root), "--teacher", str(self.teacher), *extra])

    def read_manifest(self):
        return json.loads((self.root / "manifest.json").read_text())

    def listed(self, level):
        return sorted(p.name for p in (self.out / level).iterdir())


class Generate(Base):
    def test_the_pixel_repeat_model_returns_the_input_doubled_in_the_same_layout(self):
        """Pins the colour conversion both ways and the channel order of the files."""
        self.assertEqual(self.run_main(), 0)
        for name in self.names:
            source = tj.read_tile(self.source / name).astype(int)
            out = tj.read_tile(self.out / "tj-light" / name).astype(int)
            self.assertEqual(out.shape, (64, 64, 3))
            doubled = source.repeat(2, 0).repeat(2, 1)
            self.assertLessEqual(np.abs(out - doubled).max(), 1, name)
            self.assertGreater(np.abs(out - doubled[..., ::-1]).max(), 1)   # the check would see a channel swap

    def test_the_model_gets_planar_rgb_in_unit_range(self):
        seen = []
        tj.redraw(lambda x: seen.append(x) or nearest(x), np.full((4, 6, 3), (235, 128, 128), np.uint8))
        self.assertEqual(seen[0].shape, (1, 3, 4, 6))
        self.assertTrue(np.allclose(seen[0], 1.0, atol=1e-5))   # coded white, no chroma

    def test_the_three_levels_hold_the_same_names_and_one_file_per_tile(self):
        self.assertEqual(self.run_main(), 0)
        for level in LEVELS:
            self.assertEqual(self.listed(level), self.names)
        for name in self.names:
            inodes = {(self.out / level / name).stat().st_ino for level in LEVELS}
            self.assertEqual(len(inodes), 1, name)
        entry = self.read_manifest()[tj.KEY]
        self.assertEqual(entry["bytes"], sum((self.out / "tj-light" / n).stat().st_size for n in self.names))
        self.assertEqual(tj.tree_bytes(self.out), entry["bytes"])    # hard links are counted once

    def test_existing_files_are_skipped_untouched(self):
        self.assertEqual(self.run_main(), 0)
        before = {n: (self.out / "tj-light" / n).stat().st_mtime_ns for n in self.names}
        self.calls.clear()
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.calls, [])
        self.assertEqual(before, {n: (self.out / "tj-light" / n).stat().st_mtime_ns for n in self.names})

    def test_an_interrupted_run_resumes_and_the_manifest_waits_for_it(self):
        original = self.model

        def interrupted(rgb):
            if not self.calls:
                os.kill(os.getpid(), signal.SIGINT)    # the guard's stop, through the real handler
            return original(rgb)
        self.model = interrupted
        self.assertEqual(self.run_main(), tj.EXIT_STOPPED)
        for level in LEVELS:
            self.assertEqual(self.listed(level), self.names[:1])    # the tile in hand is finished at every level
        self.assertNotIn(tj.KEY, self.read_manifest())
        tj.STOP.clear()
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(len(self.calls), TILES)                    # the finished tile was not drawn again
        entry = self.read_manifest()[tj.KEY]
        self.assertEqual((entry["folder"], entry["tiles"], entry["teacher"]), (tj.FOLDER, TILES, "fake.onnx"))
        self.assertEqual(entry["teacher_sha256"], hashlib.sha256(b"model one").hexdigest())
        self.assertIn("996 to 1080", entry["recipe"])
        self.assertEqual(self.read_manifest()["hr_redraw"], self.manifest["hr_redraw"])   # the rest is kept
        self.assertFalse(list(self.root.glob("*.part")))

    def test_a_missing_or_broken_link_is_repaired_without_drawing_again(self):
        self.assertEqual(self.run_main(), 0)
        (self.out / "tj-medium" / self.names[0]).unlink()
        (self.out / "tj-current" / self.names[1]).unlink()            # the name now holds another file
        (self.out / "tj-current" / self.names[1]).write_bytes(b"other")
        self.calls.clear()
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.calls, [])
        for name in self.names[:2]:
            self.assertEqual(len({(self.out / level / name).stat().st_ino for level in LEVELS}), 1)

    def test_a_zero_byte_tile_left_by_a_reset_is_redrawn(self):
        self.assertEqual(self.run_main(), 0)
        path = self.out / "tj-light" / self.names[2]
        good = path.read_bytes()
        os.truncate(path, 0)                    # the three names share the file
        self.calls.clear()
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(len(self.calls), 1)
        for level in LEVELS:
            self.assertEqual((self.out / level / self.names[2]).read_bytes(), good)

    def test_stale_temporaries_are_removed_at_start(self):
        (self.out / "tj-medium").mkdir(parents=True)
        (self.out / "tj-medium" / (self.names[0] + ".part")).write_bytes(b"half")
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.listed("tj-medium"), self.names)

    def test_refuses_to_pass_the_disk_ceiling(self):
        self.manifest["ceiling_bytes"] = tj.tree_bytes(self.root) + 100
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))
        with self.assertRaises(SystemExit) as stop:
            self.run_main()
        self.assertIn("ceiling", str(stop.exception.code))
        self.assertEqual(self.listed("tj-light"), [])

    def test_refuses_to_mix_teachers(self):
        self.assertEqual(self.run_main(), 0)
        self.teacher.write_bytes(b"model two")
        with self.assertRaises(SystemExit):
            self.run_main()

    def test_refuses_a_set_with_a_source_for_the_sd_model(self):
        self.manifest["sources"].append(dict(height=576))
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))
        with self.assertRaises(SystemExit):
            self.run_main()


class SdVariant(Base):
    SD = ("tjsd-light", "tjsd-medium", "tjsd-current")

    def test_writes_its_own_folders_and_key_and_leaves_the_hd_set_alone(self):
        self.assertEqual(self.run_main(), 0)
        hd = {n: (self.out / "tj-light" / n).stat().st_mtime_ns for n in self.names}
        entry = self.read_manifest()[tj.KEY]
        self.calls.clear()
        self.teacher.write_bytes(b"sd model")           # another model: no clash with the HD record
        self.assertEqual(self.run_main("--variant", "sd"), 0)
        self.assertEqual(len(self.calls), TILES)
        for level in self.SD:
            self.assertEqual(self.listed(level), self.names)
        for name in self.names:
            self.assertEqual(len({(self.out / level / name).stat().st_ino for level in self.SD}), 1, name)
            self.assertNotEqual((self.out / "tjsd-light" / name).stat().st_ino,
                                (self.out / "tj-light" / name).stat().st_ino)
        manifest = self.read_manifest()
        self.assertEqual(manifest[tj.KEY], entry)
        self.assertEqual(hd, {n: (self.out / "tj-light" / n).stat().st_mtime_ns for n in self.names})
        sd = manifest["janai_sd_2x"]
        self.assertEqual((sd["folder"], sd["tiles"], sd["teacher"]), (tj.FOLDER, TILES, "fake.onnx"))
        self.assertEqual(sd["teacher_sha256"], hashlib.sha256(b"sd model").hexdigest())
        self.assertIn("tjsd-light", sd["recipe"])
        self.assertIn("SD Compact", sd["recipe"])
        self.assertEqual(self.run_main("--variant", "sd", "--verify", str(TILES)), 0)
        self.assertEqual(self.run_main("--variant", "hd", "--verify", "1"), 1)   # the HD set has the other teacher

    def test_accepts_a_set_with_a_short_source(self):
        self.manifest["sources"].append(dict(height=480))
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))
        self.assertEqual(self.run_main("--variant", "sd"), 0)
        self.assertIn("480 to 1080", self.read_manifest()["janai_sd_2x"]["recipe"])

    def test_the_default_models_are_the_two_yardsticks(self):
        self.assertIn("_HD_", tj.VARIANTS["hd"].teacher)
        self.assertIn("_SD_", tj.VARIANTS["sd"].teacher)
        self.assertEqual((tj.VARIANTS["hd"].prefix, tj.VARIANTS["hd"].key), ("tj", "janai_2x"))
        with mock.patch.object(tj, "generate", return_value=0) as run, mock.patch.object(tj.signal, "signal"):
            tj.main(["--root", str(self.root), "--variant", "sd"])
        self.assertEqual(run.call_args.args[1], self.root / tj.VARIANTS["sd"].teacher)

    def test_the_hd_recipe_text_is_the_recorded_one(self):
        self.assertEqual(tj.HD.recipe.format(low=996, high=1080),
                         "full-r1lchar/lq2x-light coded Y'CbCr -> BT.709 limited RGB, AnimeJaNai 2x fp16 (onnxruntime, "
                         "CPU), clip [0,1], -> coded Y'CbCr (R=Y', G=Cb, B=Cr) 512x512; one file per tile in tj-light, "
                         "hard-linked into tj-medium and tj-current (bytes counts it once). HD model on every tile: SD "
                         "is for sources of at most 576 lines and the sources of this set have 996 to 1080")


class B1xVariant(Base):
    """--variant b1x: the 1x target, anime/hr (the clean tile) -> t1b, the redraw reduced by the 2x2 mean."""

    def setUp(self):
        super().setUp()
        self.inputs = self.root / "anime/hr"
        self.inputs.mkdir(parents=True)
        self.names = [f"s01c00_f{i:04d}_0000_0000.png" for i in range(TILES)]   # other names than the 2x inputs
        for i, name in enumerate(self.names):
            assert cv2.imwrite(str(self.inputs / name), np.ascontiguousarray(picture(10 + i)[..., ::-1]))
        patcher = mock.patch.object(tj, "load_teacher_half",
                                    lambda path: lambda ycc: tj.redraw(self.model, ycc, half=True))
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_the_target_has_the_size_of_the_input_and_one_folder(self):
        self.assertEqual(self.run_main("--variant", "b1x"), 0)
        self.assertEqual(sorted(p.name for p in self.out.iterdir()), ["t1b"])
        self.assertEqual(self.listed("t1b"), self.names)
        for name in self.names:
            source = tj.read_tile(self.inputs / name).astype(int)
            out = tj.read_tile(self.out / "t1b" / name).astype(int)
            self.assertEqual(out.shape, source.shape)
            self.assertLessEqual(np.abs(out - source).max(), 1, name)   # pixel repeat, then the 2x2 mean: the input
        entry = self.read_manifest()["janai_1x_b"]
        self.assertEqual((entry["folder"], entry["tiles"], entry["teacher"]), (tj.FOLDER, TILES, "fake.onnx"))
        self.assertEqual(entry["bytes"], sum((self.out / "t1b" / n).stat().st_size for n in self.names))
        self.assertIn("mean of each 2x2 block", entry["recipe"])
        self.assertIn("in t1b.", entry["recipe"])
        self.assertIn("996 to 1080", entry["recipe"])
        self.assertNotIn(tj.KEY, self.read_manifest())

    def test_the_mean_is_taken_in_rgb_before_the_coding(self):
        def checker(rgb):   # every 2x2 block of the output: three pixels black, one white
            out = np.zeros((1, 3, rgb.shape[2] * 2, rgb.shape[3] * 2), np.float32)
            out[:, :, ::2, ::2] = 1.0
            return out
        ycc = tj.redraw(checker, np.full((4, 4, 3), 128, np.uint8), half=True)
        self.assertEqual(ycc.shape, (4, 4, 3))
        self.assertEqual(ycc[0, 0].tolist(), [71, 128, 128])   # 16 + 219 / 4 = 70.75

    def test_an_interrupted_run_resumes_and_verify_reads_the_same_folder(self):
        original = self.model

        def interrupted(rgb):
            if not self.calls:
                os.kill(os.getpid(), signal.SIGINT)
            return original(rgb)
        self.model = interrupted
        self.assertEqual(self.run_main("--variant", "b1x"), tj.EXIT_STOPPED)
        self.assertEqual(self.listed("t1b"), self.names[:1])
        self.assertNotIn("janai_1x_b", self.read_manifest())
        tj.STOP.clear()
        self.assertEqual(self.run_main("--variant", "b1x"), 0)
        self.assertEqual(len(self.calls), TILES)
        self.assertEqual(self.run_main("--variant", "b1x", "--verify", str(TILES)), 0)
        path = self.out / "t1b" / self.names[1]
        ycc = tj.read_tile(path).copy()
        ycc[3, 3, 0] = (int(ycc[3, 3, 0]) + 1) % 256
        assert cv2.imwrite(str(path), np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])
        self.assertEqual(self.run_main("--variant", "b1x", "--verify", str(TILES)), 1)

    def test_it_is_the_hd_model_and_refuses_a_short_source(self):
        self.assertEqual(tj.VARIANTS["b1x"].teacher, tj.HD.teacher)
        self.manifest["sources"].append(dict(height=576))
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))
        with self.assertRaises(SystemExit):
            self.run_main("--variant", "b1x")


class Verify(Base):
    def test_passes_on_an_intact_set_and_fails_after_one_file_is_altered(self):
        self.assertNotEqual(self.run_main("--verify"), 0)     # nothing recorded yet
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.run_main("--verify", str(TILES)), 0)
        self.assertFalse(list(self.out.glob(".verify*")))
        path = self.out / "tj-current" / self.names[2]        # one level only: the link replaced by a near copy
        ycc = tj.read_tile(path).copy()
        ycc[10, 10, 0] = (int(ycc[10, 10, 0]) + 1) % 256
        path.unlink()
        assert cv2.imwrite(str(path), np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])
        self.assertEqual(self.run_main("--verify", str(TILES)), 1)

    def test_a_different_teacher_fails(self):
        self.assertEqual(self.run_main(), 0)
        self.teacher.write_bytes(b"model two")
        self.assertEqual(self.run_main("--verify", "1"), 1)

    def test_the_model_never_reaches_the_export(self):
        for name in ("export.py", "rpvnn.py", "vectors.py"):
            self.assertNotIn("teacher_janai", (HERE / name).read_text(), name)


if __name__ == "__main__":
    unittest.main()
