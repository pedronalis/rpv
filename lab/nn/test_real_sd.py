"""Tests of the real-source pair generator (real_sd.py): our logic only, no library, no ffmpeg, no real ONNX model.

    python3 scripts/cpu-proof-guard.py --heavy -- lab/nn/.venv/bin/python -m unittest lab/nn/test_real_sd.py
"""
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
import real_sd as rs  # noqa: E402
import teacher_janai as tj  # noqa: E402

SIZE = {"sd": (352, 288), "720": (400, 720)}   # small pictures: the tile stays 256


def nearest(rgb):
    return rgb.repeat(2, 2).repeat(2, 3)


def drawing(seed, width, height):
    """A picture with edges everywhere: blocks of random levels, each row repeated (nothing alternates by line)."""
    rng = np.random.default_rng(seed)
    blocks = rng.integers(40, 220, (height // 8 + 1, width // 8 + 1, 3)).astype(np.uint8)
    return np.ascontiguousarray(blocks.repeat(8, 0).repeat(8, 1)[:height, :width])


class Rules(unittest.TestCase):
    def test_classes_by_lines(self):
        self.assertEqual([rs.class_of(h) for h in (352, 480, 576, 578, 700, 720, 1080)],
                         ["sd", "sd", "sd", None, None, "720", None])

    def test_every_series_of_the_vote_and_of_the_gate_is_excluded(self):
        for path in ("Texhnolyze/Texhnolyze_-_01.mkv", "Kino no Tabi (2003) - Ryuusei/01.mkv",
                     "[kmplx] Kino's Journey (DVD 576p)/02.mkv", "[AnimeNSK]_Geneshaft_/03.mkv", "Gilgamesh/04.mkv",
                     "hack Sign/05.mkv", "Bokurano/Bokurano 18.mkv", "[EnergyFansubber]Kurozuka -/06.mkv",
                     "[Shinkai] Arslan Senki/07.mkv"):
            self.assertIsNotNone(rs.excluded(path), path)
        for path in ("Trigun/01.mkv", "Mobile Suit Gundam/02.mkv", "Kaiba/03.mkv"):
            self.assertIsNone(rs.excluded(path), path)

    def test_folders_of_one_series_share_a_label(self):
        self.assertEqual(rs.label_of("[Erai-raws] Gyakkyou Burai Kaiji - 01 ~ 26 [480p]"),
                         rs.label_of("[Erai-raws] Gyakkyou Burai Kaiji 2nd Season - 01 ~ 26 [480p]"))
        self.assertEqual(rs.label_of("ZATCH BELL"), rs.label_of("Gash Bell"))
        self.assertEqual(rs.label_of("Mind Game [3A520C39].mkv"), "Mind Game [3A520C39]")

    def test_the_library_scan_drops_excluded_series_and_counts_them(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("Trigun/a.mkv", "Trigun/sub/b.mp4", "Trigun/notes.txt", "Texhnolyze/c.mkv", "Film.mkv"):
                path = Path(tmp) / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"x")
            series, left_out = rs.library_series([tmp])
        self.assertEqual({k: [os.path.basename(f) for f in v] for k, v in series.items()},
                         {"Film": ["Film.mkv"], "Trigun": ["a.mkv", "b.mp4"]})
        self.assertEqual(left_out, {"Texhnolyze": 1})

    def test_a_woven_field_pair_is_combing_and_a_drawing_is_not(self):
        first, second = drawing(1, 352, 288)[..., 0], drawing(2, 352, 288)[..., 0]
        woven = first.copy()
        woven[1::2] = second[1::2]
        self.assertLess(rs.combing(first), 0.05)
        self.assertGreater(rs.combing(woven), rs.COMB_LIMIT)

    def test_tiles_are_even_apart_and_never_flat(self):
        import random
        luma = drawing(3, 704, 480)[..., 0]
        spots = rs.pick_tiles(luma, random.Random(0))
        self.assertTrue(0 < len(spots) <= rs.PER_FRAME)
        for i, (x, y) in enumerate(spots):
            self.assertEqual((x % 2, y % 2), (0, 0))
            self.assertTrue(x + rs.TILE <= 704 and y + rs.TILE <= 480)
            for cx, cy in spots[:i]:
                self.assertTrue(abs(x - cx) >= rs.TILE // 2 or abs(y - cy) >= rs.TILE // 2)
        self.assertEqual(rs.pick_tiles(np.full((480, 704), 90, np.uint8), random.Random(0)), [])


class Select(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.files = []
        for i in range(30):
            path = Path(tmp.name) / f"ep{i:02d}.mkv"
            path.write_bytes(b"x" * (i + 1))
            self.files.append(str(path))
        self.facts = {}
        self.default = dict(width=704, height=480, pix_fmt="yuv420p", duration=1400.0, field_order="progressive",
                            progressive=True)
        self.probed = []
        for name, fake in (("probe", self.probe), ("is_progressive", lambda path, info: info["progressive"])):
            patcher = mock.patch.object(rs, name, fake)
            patcher.start()
            self.addCleanup(patcher.stop)

    def probe(self, path):
        self.probed.append(path)
        return None if self.facts.get(path, 1) is None else dict(self.facts.get(path, self.default))

    def test_takes_at_most_the_episode_count_per_class_in_a_seeded_order(self):
        sources, interlaced = rs.select({"Show": self.files})
        again, _ = rs.select({"Show": self.files})
        self.assertEqual(len(sources), rs.EPISODES)
        self.assertEqual(sources, again)
        self.assertEqual({s["kind"] for s in sources}, {"sd"})
        self.assertNotEqual([s["path"] for s in sources], self.files[:rs.EPISODES])
        self.assertEqual(interlaced, [])

    def test_interlaced_files_are_listed_and_not_used(self):
        for path in self.files[::2]:
            self.facts[path] = dict(self.default, progressive=False)
        sources, interlaced = rs.select({"Show": self.files})
        self.assertTrue(interlaced)
        self.assertFalse({s["path"] for s in sources} & set(interlaced))
        self.assertTrue(all(p in self.files[::2] for p in interlaced))

    def test_other_heights_short_files_and_unreadable_files_are_ignored(self):
        self.facts[self.files[0]] = dict(self.default, height=1080, width=1920)
        self.facts[self.files[1]] = dict(self.default, duration=30.0)
        self.facts[self.files[2]] = dict(self.default, height=240, width=320)
        self.facts[self.files[3]] = None
        sources, _ = rs.select({"Show": self.files[:6]})
        self.assertEqual(sorted(s["path"] for s in sources), self.files[4:6])
        self.assertEqual(set(sources[0]), {"label", "kind", "path", "size", "mtime_ns", "width", "height", "pix_fmt",
                                           "duration"})

    def test_a_series_of_another_height_is_left_after_a_few_files(self):
        self.default.update(height=1080, width=1920)
        self.assertEqual(rs.select({"Show": self.files}), ([], []))
        self.assertEqual(len(self.probed), rs.PROBE_MISSES)

    def test_a_series_gives_both_classes(self):
        for path in self.files[:15]:
            self.facts[path] = dict(self.default, height=720, width=1280)
        sources, _ = rs.select({"Show": self.files})
        self.assertEqual({k: sum(s["kind"] == k for s in sources) for k in rs.CLASSES},
                         {"sd": rs.EPISODES, "720": rs.EPISODES})


class Generate(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "set"
        self.out = self.root / rs.FOLDER
        self.library = Path(tmp.name) / "library"
        self.series = {}
        for label, kind, count in (("Long", "sd", 3), ("Film", "sd", 1), ("Wide", "720", 2)):
            for i in range(count):
                path = self.library / label / f"{label}-{i}.mkv"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(kind.encode() * (i + 1))
                self.series.setdefault(label, []).append(str(path))
        self.teacher = self.root / "yardstick/fake.onnx"
        self.teacher.parent.mkdir(parents=True)
        self.teacher.write_bytes(b"model one")
        (self.root / "manifest.json").write_text(json.dumps(dict(ceiling_bytes=10 ** 9, tiles=1)))
        self.calls, self.decoded, self.stop_after = [], [], None
        for name, fake in (("library_series", lambda: (self.series, {"Texhnolyze": 22})), ("probe", self.probe),
                           ("is_progressive", lambda path, info: True), ("decode_frame", self.decode), ("FRAMES_PER_FILE", 3)):
            patcher = mock.patch.object(rs, name, fake)
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = mock.patch.object(tj, "load_teacher", lambda path: lambda ycc: tj.redraw(self.model, ycc))
        patcher.start()
        self.addCleanup(patcher.stop)
        for number in (signal.SIGINT, signal.SIGTERM):
            self.addCleanup(signal.signal, number, signal.getsignal(number))
        self.addCleanup(rs.STOP.clear)

    def probe(self, path):
        width, height = SIZE["sd" if Path(path).read_bytes()[:2] == b"sd" else "720"]
        return dict(width=width, height=height, pix_fmt="yuv420p", duration=1000.0, field_order="progressive")

    def decode(self, path, at, width, height):
        self.decoded.append((path, at))
        return drawing(abs(hash((os.path.basename(path), round(at * 1000)))) % 2 ** 32, width, height)

    def model(self, rgb):
        self.calls.append(1)
        if self.stop_after is not None and len(self.calls) == self.stop_after:
            signal.raise_signal(signal.SIGTERM)
        return nearest(rgb)

    def run_main(self, *extra):
        return rs.main(["--root", str(self.root), "--teacher", str(self.teacher), "--sd", "10", "--hd", "6", *extra])

    def entry(self):
        return json.loads((self.root / "manifest.json").read_text()).get(rs.KEY)

    def listed(self, sub):
        return sorted(p.name for p in (self.out / sub).iterdir())

    def test_pairs_have_the_same_names_the_tile_size_and_its_double(self):
        self.assertEqual(self.run_main(), 0)
        names = self.listed("lq")
        self.assertEqual(names, self.listed("tjsd"))
        entry = self.entry()
        self.assertEqual(entry["tiles"], len(names))
        self.assertEqual(entry["classes"]["sd"]["tiles"], 10)
        self.assertEqual(entry["classes"]["720"]["tiles"], 6)
        self.assertEqual(set(entry["classes"]["sd"]["per_series"]), {"Long", "Film"})
        self.assertEqual(sum(s["tiles"] for s in entry["sources"]), len(names))
        self.assertTrue(all(len(s["instants"]) > 0 for s in entry["sources"] if s["tiles"]))
        self.assertEqual(entry["excluded_files"], {"Texhnolyze": 22})
        for name in names:
            lq, target = tj.read_tile(self.out / "lq" / name), tj.read_tile(self.out / "tjsd" / name)
            self.assertEqual((lq.shape, target.shape), ((256, 256, 3), (512, 512, 3)))
        self.assertEqual(entry["bytes"], sum(p.stat().st_size for sub in ("lq", "tjsd")
                                             for p in (self.out / sub).iterdir()))

    def test_the_input_tile_is_the_decoded_frame_untouched(self):
        self.assertEqual(self.run_main(), 0)
        entry = self.entry()
        name = self.listed("lq")[0]
        head, at, x, y = name[:-4].split("_")
        groups = rs.series_of(json.loads((self.out / "selection.json").read_text())["sources"])
        source = groups[int(head[2:4])][2][int(head[5:7])]
        frame = self.decode(source["path"], int(at[1:]) / 1000, source["width"], source["height"])
        tile = frame[int(y):int(y) + 256, int(x):int(x) + 256]
        self.assertTrue((tj.read_tile(self.out / "lq" / name) == tile).all())
        self.assertIn(int(at[1:]) / 1000, [i for s in entry["sources"] for i in s["instants"]])

    def test_what_a_short_series_cannot_give_goes_to_the_longer_one(self):
        with mock.patch.object(rs, "FRAMES_PER_FILE", 1), mock.patch.object(rs, "PER_FRAME", 1):
            self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.entry()["classes"]["sd"]["per_series"], {"Film": 1, "Long": 3})

    def test_an_interrupted_run_resumes_and_the_manifest_waits_for_it(self):
        self.stop_after = 5
        self.assertEqual(self.run_main(), 75)
        self.assertIsNone(self.entry())
        self.assertEqual(len(self.listed("tjsd")), 5)
        rs.STOP.clear()
        self.stop_after, decoded = None, len(self.decoded)
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(len(self.decoded), decoded)   # nothing cut again
        self.assertEqual(len(self.calls), 16)          # nothing drawn again
        self.assertEqual(self.listed("lq"), self.listed("tjsd"))

    def test_tiles_without_a_record_are_dropped_and_cut_again(self):
        self.assertEqual(self.run_main(), 0)
        names = self.listed("lq")
        victim = sorted((self.out / "records").glob("sd-*.json"))[0]
        victim.unlink()
        (self.out / "lq" / "sd99f00_t00000001_0000_0000.png").write_bytes(b"orphan")
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.listed("lq"), names)
        self.assertEqual(self.listed("tjsd"), names)

    def test_refuses_to_pass_the_disk_ceiling(self):
        (self.root / "manifest.json").write_text(json.dumps(dict(ceiling_bytes=1000)))
        with self.assertRaises(SystemExit) as stop:
            self.run_main()
        self.assertIn("ceiling", str(stop.exception.code))
        self.assertEqual(self.listed("lq"), [])

    def test_refuses_other_targets_or_another_teacher_on_the_same_folder(self):
        self.assertEqual(self.run_main(), 0)
        with self.assertRaises(SystemExit) as stop:
            rs.main(["--root", str(self.root), "--teacher", str(self.teacher), "--sd", "11", "--hd", "6"])
        self.assertIn("refusing to mix", str(stop.exception.code))
        self.teacher.write_bytes(b"model two")
        with self.assertRaises(SystemExit) as stop:
            self.run_main()
        self.assertIn("refusing to mix", str(stop.exception.code))

    def test_verify_passes_and_catches_a_changed_tile(self):
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.run_main("--verify", "100"), 0)
        name = self.listed("tjsd")[3]
        tj.write_tile(self.out / "tjsd" / name, 255 - tj.read_tile(self.out / "tjsd" / name))
        self.assertEqual(self.run_main("--verify", "100"), 1)


def enlarged(seed, width, height):
    """The drawing made at 480 lines and enlarged: what a 1080-line file of an SD master holds."""
    small = drawing(seed, round(width * 480 / height / 2) * 2, 480)
    return np.ascontiguousarray(cv2.resize(small, (width, height), interpolation=cv2.INTER_CUBIC))


class HdSet(unittest.TestCase):
    """--set hd: frames of 1080 lines, 512x512 pairs, the b1x target; enlargements of SD masters stay out."""

    def setUp(self):
        rs.use("hd")
        self.addCleanup(rs.use, "sd")
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "set"
        self.out = self.root / "anime/real-hd"
        self.series = {}
        for label, count in (("Sharp", 2), ("Other", 1), ("Soft", 2)):
            for i in range(count):
                path = Path(tmp.name) / "library" / label / f"{label}-{i}.mkv"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(label.encode() * (i + 1))
                self.series.setdefault(label, []).append(str(path))
        self.teacher = self.root / "yardstick/fake.onnx"
        self.teacher.parent.mkdir(parents=True)
        self.teacher.write_bytes(b"model one")
        (self.root / "manifest.json").write_text(json.dumps(dict(ceiling_bytes=10 ** 9, tiles=1)))
        facts = dict(width=704, height=1080, pix_fmt="yuv420p10le", duration=1000.0, field_order="progressive")
        for name, fake in (("library_series", lambda: (self.series, {"Arslan Senki": 25})),
                           ("probe", lambda path: dict(facts)), ("is_progressive", lambda path, info: True),
                           ("decode_frame", self.decode), ("FRAMES_PER_FILE", 4)):
            patcher = mock.patch.object(rs, name, fake)
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = mock.patch.object(tj, "load_teacher_half",
                                    lambda path: lambda ycc: tj.redraw(nearest, ycc, half=True))
        patcher.start()
        self.addCleanup(patcher.stop)
        for number in (signal.SIGINT, signal.SIGTERM):
            self.addCleanup(signal.signal, number, signal.getsignal(number))
        self.addCleanup(rs.STOP.clear)

    def decode(self, path, at, width, height):
        seed = abs(hash((os.path.basename(path), round(at * 1000)))) % 2 ** 32
        return (enlarged if "Soft" in path else drawing)(seed, width, height)

    def run_main(self, *extra):
        return rs.main(["--set", "hd", "--root", str(self.root), "--teacher", str(self.teacher), "--tiles", "8", *extra])

    def test_only_1080_lines_and_the_series_of_the_votes_and_proofs_are_out(self):
        self.assertEqual([rs.class_of(h) for h in (480, 720, 1078, 1080, 1088, 2160)],
                         [None, None, None, "1080", None, None])
        for path in ("[Shinkai] Arslan Senki/01.mkv", "Mushoku Tensei - Isekai Ittara Honki Dasu/S01E02.mkv",
                     "Frieren e a Jornada para o Além/E03.mkv", "Sousou no Frieren/03.mkv",
                     "Kill la Kill-[EmmidSubs & Ot4co]/03.mkv", "Lazarus.S01.1080p.AMZN/E03.mkv",
                     "[YusukeFLA] Samurai Champloo [BD] [1080p]/05.mkv", "Texhnolyze/01.mkv", "Bokurano/18.mkv",
                     "[Erai-raws] Ashita no Joe 2 - 01 ~ 47/01.mkv", "TO.BE.HERO.X.S01.1080p/E01.mkv",
                     "GNOSIA.S01.1080p.CR.WEB-DL/E01.mkv", "Gantz.2004.Dual.Audio.Upscale.1080p-CaNNIbal/01.mkv",
                     "Sailor Moon Clássico – 1992-1993/001.mkv", "InuYasha - 2000-2006 - Bluray 1080p/001.mkv"):
            self.assertIsNotNone(rs.excluded(path), path)
        for path in ("Trigun/01.mkv", "Solo.Leveling.2024.1080p.BluRay/01.mkv", "Akudama Drive/02.mkv"):
            self.assertIsNone(rs.excluded(path), path)
        self.assertEqual(rs.label_of("Ajin 2nd Season -"), rs.label_of("Ajin -"))

    def test_a_frame_enlarged_from_480_lines_is_told_from_a_frame_drawn_at_1080(self):
        sharp = rs.through_sd(drawing(1, 704, 1080)[..., 0])
        soft = rs.through_sd(enlarged(1, 704, 1080)[..., 0])
        self.assertLess(sharp, rs.SOFT_LIMIT)
        self.assertGreater(soft, rs.SOFT_LIMIT)

    def test_pairs_of_512_with_a_target_of_the_same_size_and_the_soft_series_left_out(self):
        self.assertEqual(self.run_main(), 0)
        names = sorted(p.name for p in (self.out / "lq").iterdir())
        self.assertEqual(len(names), 8)
        self.assertEqual(sorted(p.name for p in (self.out / "t1b").iterdir()), names)
        self.assertTrue(all(n.startswith("fh") for n in names))
        for name in names:
            lq, target = rs.read_tile(self.out / "lq" / name), rs.read_tile(self.out / "t1b" / name)
            self.assertEqual((lq.shape, target.shape), ((512, 512, 3), (512, 512, 3)))
            self.assertTrue(np.array_equal(target, tj.redraw(nearest, lq, half=True)))
        entry = json.loads((self.root / "manifest.json").read_text())["real_hd"]
        self.assertEqual((entry["folder"], entry["target"], entry["tile"], entry["tiles"]),
                         ("anime/real-hd", "t1b", 512, 8))
        self.assertEqual(sorted(entry["classes"]["1080"]["per_series"]), ["Other", "Sharp"])
        self.assertEqual(list(entry["soft_series_not_used"]), ["Soft"])
        self.assertGreater(entry["soft_series_not_used"]["Soft"], rs.SOFT_LIMIT)
        self.assertEqual(sorted(entry["through_sd_of_the_series_used"]), ["Other", "Sharp"])
        self.assertEqual(entry["excluded_files"], {"Arslan Senki": 25})
        self.assertFalse(any("Soft" in s["path"] for s in entry["sources"]))
        self.assertNotIn("real_sd", json.loads((self.root / "manifest.json").read_text()))
        self.assertEqual(self.run_main("--verify", "8"), 0)
        path = self.out / "t1b" / names[3]
        ycc = rs.read_tile(path).copy()
        ycc[5, 5, 0] = (int(ycc[5, 5, 0]) + 1) % 256
        assert cv2.imwrite(str(path), np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])
        self.assertEqual(self.run_main("--verify", "8"), 1)

    def test_the_sd_set_is_the_default_again_after_use(self):
        rs.use("sd")
        self.assertEqual((rs.FOLDER, rs.KEY, rs.TARGET_DIR, rs.TILE, rs.SOFT_LIMIT),
                         ("anime/real-sd", "real_sd", "tjsd", 256, None))
        self.assertEqual(rs.TARGET, {"sd": 3800, "720": 1900})


if __name__ == "__main__":
    unittest.main()
