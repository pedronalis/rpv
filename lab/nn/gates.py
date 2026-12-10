"""Numeric gates of an exported INT8 2x or 1x restoration model (plan 2026-12-04, "Portões numéricos").

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= lab/nn/.venv/bin/python lab/nn/gates.py \
        MODEL.rpvnn [--targets tj|tjsd|t1b] [--baseline target/phase9/pilot/gates-v1.json] [--json OUT]

--targets t1b measures a 1x network (output the size of the input): one tile set, full-janai/t1b against the lq1x
tile of the same name (reported as level "t1b"), the installed 1x network as the cost reference, and three still
shots at 1080 lines (SHOTS_1X, series outside the training set), their frames in target/phase9/pilot1x/gates-frames.

Every picture comes from the lab's INT8 reference (rpvnn.run with the scales of the model header), on the CPU.
- texture: target_meter's fine-detail ratio, student output over the AnimeJaNai target (full-janai/<targets>-<level>;
  --targets tj, the default, is the HD model's set, tjsd the SD Compact one: use the set the model was trained on), the
  student fed with the lq2x-<level> tile of the same name; the meter's own 400-tile sample (seed 3, the first 150 for
  the ratio), flat areas taken from the target. Passes from 0.90 to 1.05 in every level.
- level: the meter's mean student - target luma in flat pixels per target-luma band; at most 1 code in every band.
- flicker: three still shots (SHOTS), consecutive decoded frames at the size the 2x network works on; mean
  |luma(t) - luma(t-1)| of the output over the still flat pixels (still_flat), at most 1.5 times the value the
  installed network has in the --baseline file. The same number on the source frames is the floor. Without
  --baseline the numbers are only recorded (this is how the baseline file itself is made).
- cost: structural at this stage: the op list, the tensor shapes and the parameter count equal the installed v1
  (78,681); the player cost is measured later.
The decoded frames are kept in target/phase9/pilot/gates-frames so that every model sees the same pictures.
"""
import argparse
import hashlib
import json
import subprocess
import sys
import time
from pathlib import Path

import numpy as np
from scipy.ndimage import uniform_filter

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import target_meter as tm  # noqa: E402

DATA = Path("/media/SSD/IA/rpv-nn/anime")
LEVELS = ("light", "medium", "current")
TARGETS = ("tj", "tjsd", "t1b")   # teacher_janai.py's variants hd and sd, under full-janai; t1b: the 1x set
ONE_X = "t1b"
INSTALLED = Path.home() / ".local/share/rpv/models/rpv-restore2x-anime-v1.rpvnn"
INSTALLED_1X = INSTALLED.with_name("rpv-restore1x-anime-v1.rpvnn")
PINS = ROOT / "crates/rpv-nn/models.sha256"
FRAMES = ROOT / "target/phase9/pilot/gates-frames"
FRAMES_1X = ROOT / "target/phase9/pilot1x/gates-frames"
TEXTURE = (0.90, 1.05)
LEVEL_CODES = 1.0
FLICKER_RATIO = 1.5
STILL_CODES = 1.0      # a still pixel: its 9x9 source-luma mean moves less than this over the whole shot
MIN_STILL_SHARE = 0.02
# name, file, start (s), frames, decoded size. Arslan is a 1080p file: reduced to 720p, the largest 2x input class.
SHOTS = (
    ("texhnolyze-01", "/media/Backup HD/Animes/Texhnolyze/Texhnolyze_-_01_[Zettai][86A66215].mkv", 449.5, 48, (704, 480)),
    ("bokurano-18", "/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv", 520.5, 48, (1280, 720)),
    ("arslan-01", "/run/media/pedro/LaCIE NTFS/Animes/[Shinkai] Arslan Senki/[Shinkai] Arslan Senki - 01 [BD 1080p].mkv",
     739.6, 48, (1280, 720)),
)

# The 1x network's shots, at their own 1080 lines; found by target/phase9/pilot1x/run/find_still*.py.
SHOTS_1X = (
    ("arslan-01", SHOTS[2][1], 739.6, 48, (1920, 1080)),
    ("mushoku-s01e02", "/media/SSD/Animes/Mushoku Tensei - Isekai Ittara Honki Dasu - S01 [BD - 1080p - x265] [DUAL] [BRF]/"
     "Mushoku Tensei - Isekai Ittara Honki Dasu - S01E02 [BD - 1080p - x265] [DUAL] [BRF].mkv", 534.5, 48, (1920, 1080)),
    ("frieren-s01e03", "/media/Backup HD/Animes/Frieren e a Jornada para o Além/"
     "Frieren.e.a.Jornada.para.o.Além.S01E03.1080p.BD.AAC.2.HEVC.Dual.Audio-RC.mkv", 918.5, 48, (1920, 1080)),
)


def within(value, low, high):
    return value is not None and low <= value <= high


def still_flat(luma):
    """(n, h, w) source luma of a still shot -> mask of the pixels that are flat in every frame (9x9 variance below
    the meter's FLAT_DETAIL) and do not move (9x9 mean within STILL_CODES over the shot)."""
    luma = luma.astype(np.float32)
    flat = np.ones(luma.shape[1:], bool)
    low = np.full(luma.shape[1:], np.inf, np.float32)
    high = -low
    for y in luma:
        m = uniform_filter(y, 9)
        flat &= uniform_filter(y * y, 9) - m * m < tm.FLAT_DETAIL
        low, high = np.minimum(low, m), np.maximum(high, m)
    return flat & (high - low < STILL_CODES)


class Flicker:
    """Mean over the frame steps of the mean |luma(t) - luma(t-1)| inside `mask`."""

    def __init__(self, mask):
        self.mask, self.prev, self.total, self.steps = mask, None, 0.0, 0

    def add(self, luma):
        luma = luma.astype(np.float32)
        if self.prev is not None:
            self.total += float(np.abs(luma - self.prev)[self.mask].mean())
            self.steps += 1
        self.prev = luma

    @property
    def value(self):
        return self.total / self.steps if self.steps else None


def flicker_verdict(shots, baseline):
    """shots, baseline: {name: {"output": x, ...}}. None when there is no baseline to compare with."""
    if baseline is None:
        return None
    return all(shots[name]["output"] <= FLICKER_RATIO * baseline[name]["output"] for name in shots)


def read_frames(name, path, start, count, size, folder=None):
    w, h = size
    folder = folder or FRAMES
    folder.mkdir(parents=True, exist_ok=True)
    raw = folder / f"{name}-{start:.2f}-{count}-{w}x{h}.yuv"
    if not raw.exists() or raw.stat().st_size != count * w * h * 3:
        part = raw.with_suffix(".part")
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-threads", "4", "-ss", str(start), "-i", path, "-frames:v",
                        str(count), "-an", "-sn", "-vf", f"scale={w}:{h}:flags=bicubic", "-sws_dither", "none",
                        "-pix_fmt", "yuv444p", "-f", "rawvideo", str(part)], check=True)
        part.rename(raw)
    planes = np.fromfile(raw, np.uint8).reshape(count, 3, h, w)
    return planes.transpose(0, 2, 3, 1)   # (n, h, w, 3) Y' Cb Cr, coded


def tiled(apply, tile=640, margin=24, scale=1):
    """`apply` of a network run tile by tile: the whole 1080-line frame (1x) and a 720-line frame through the 64x16 2x
    network do not fit the CPU guard's 4 GB. Every tile carries `margin` source pixels of context, thrown away (more
    than the reach of the network's convolutions, 18 for 64x16, so the picture equals the one of the whole frame)."""
    s = scale

    def run(frame):
        h, w = frame.shape[:2]
        out = np.empty((h * s, w * s) + frame.shape[2:], frame.dtype)
        for y in range(0, h, tile):
            for x in range(0, w, tile):
                y0, x0 = max(y - margin, 0), max(x - margin, 0)
                part = apply(np.ascontiguousarray(frame[y0:min(y + tile + margin, h), x0:min(x + tile + margin, w)]))
                ty, tx = min(tile, h - y), min(tile, w - x)
                out[y * s:(y + ty) * s, x * s:(x + tx) * s] = part[(y - y0) * s:(y - y0 + ty) * s, (x - x0) * s:(x - x0 + tx) * s]
        return out
    return run


class Resume:
    """The finished parts of a run, by key, in a file: the CPU guard may stop a run (exit 75) and the 1x gates take
    17 minutes. Without a file nothing is kept."""

    def __init__(self, path=None):
        self.path = path
        self.done = json.loads(path.read_text()) if path and path.exists() else {}

    def get(self, key, make):
        if key not in self.done:
            self.done[key] = make()
            if self.path:
                self.path.write_text(json.dumps(self.done))
        return self.done[key]


def flicker(apply, shots=SHOTS, zoom=2, folder=None, resume=None):
    """zoom: the network's scale (the still mask is enlarged to the output grid)."""
    resume = resume or Resume()
    return {shot[0]: resume.get("flicker " + json.dumps(shot), lambda: flicker_shot(apply, shot, zoom, folder))
            for shot in shots}


def flicker_shot(apply, shot, zoom, folder):
    name, path, start, count, size = shot
    frames = read_frames(name, path, start, count, size, folder)
    mask = still_flat(frames[..., 0])
    share = float(mask.mean())
    if share < MIN_STILL_SHARE:
        raise SystemExit(f"{name}: only {share:.1%} of the picture is still and flat; not a still shot")
    source, output, big = Flicker(mask), Flicker(mask), mask.repeat(zoom, 0).repeat(zoom, 1)
    output.mask = big
    for frame in frames:
        source.add(frame[..., 0])
        output.add(apply(np.ascontiguousarray(frame))[..., 0])
    return dict(file=path, start=start, frames=count, size=list(size), still_flat_share=round(share, 4),
                source=round(source.value, 4), output=round(output.value, 4))


def target_folder(level, targets=TARGETS[0]):
    if targets not in TARGETS:
        raise SystemExit(f"targets must be one of {' '.join(TARGETS)}, not {targets}")
    return DATA / "full-janai" / (ONE_X if targets == ONE_X else f"{targets}-{level}")


def tiles(apply, level, targets=TARGETS[0]):
    lq = DATA / "lq1x" if targets == ONE_X else DATA / "full-r1lchar" / f"lq2x-{level}"
    target = target_folder(level, targets)
    names = tm.tile_names(target)
    result = tm.measure(names, lambda n: (tm.load(target / n), apply(np.asarray(tm.load(lq / n), np.uint8))
                                          .astype(np.float32)))
    luma = {band: b["diff"][0] for band, b in result["bands"].items()}
    worst = max((abs(v) for v in luma.values() if v is not None), default=None)
    return dict(tiles=len(names), detail_tiles=result["detail"]["tiles"], ratio=result["detail"]["ratio"],
                luma_by_band=luma, worst_band=worst, chroma_by_band={k: b["diff"][1:] for k, b in result["bands"].items()},
                period8=result["period"]["8"], period7=result["period"]["7"], period9=result["period"]["9"])


def structure(model):
    """What the player cost depends on: every op with its numeric parameters and constant shapes, and the size."""
    names = ("in", "out", "weight", "bias", "slope")
    ops = [[{k: v for k, v in op.items() if k not in names},
            [list(model.tensors[op[k]].shape) for k in ("weight", "bias") if op.get(k)]] for op in model.header["ops"]]
    return dict(ops=ops, shapes=sorted(list(t.shape) for t in model.tensors.values()),
                parameters=int(sum(t.size for t in model.tensors.values())))


def installed_model(path=INSTALLED):
    import rpvnn
    pin = next(line.split()[0] for line in PINS.read_text().splitlines() if line.endswith(path.name))
    if hashlib.sha256(path.read_bytes()).hexdigest() != pin:
        raise SystemExit(f"{path} is not the file pinned in {PINS}")
    return rpvnn.read(path)


def verdicts(result):
    t, f, c = result["tiles"], result["flicker"], result["cost"]
    return dict(texture=all(within(v["ratio"], *TEXTURE) for v in t.values()),
                level=all(within(v["worst_band"], 0, LEVEL_CODES) for v in t.values()),
                flicker=flicker_verdict(f["shots"], f["baseline"]),
                cost=c["same_structure"] and c["parameters"] == c["installed_parameters"])


def show(result):
    word = {True: "PASS", False: "FAIL", None: "REFERENCE (no baseline)"}
    v, t, f, c = result["gates"], result["tiles"], result["flicker"], result["cost"]
    print("texture", word[v["texture"]], " ".join(f"{k} {x['ratio']}" for k, x in t.items()), f"(pass {TEXTURE})")
    print("level", word[v["level"]], " ".join(f"{k} {x['luma_by_band']}" for k, x in t.items()),
          f"(pass <= {LEVEL_CODES})")
    print("flicker", word[v["flicker"]],
          " ".join(f"{k} out {s['output']} src {s['source']}" + (f" v1 {f['baseline'][k]['output']}" if f["baseline"]
                                                                  else "") for k, s in f["shots"].items()),
          f"(pass <= {FLICKER_RATIO} x v1)")
    print("cost", word[v["cost"]], f"parameters {c['parameters']} installed {c['installed_parameters']}",
          f"same structure {c['same_structure']}")


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("model")
    ap.add_argument("--targets", choices=TARGETS, default=TARGETS[0],
                    help="the texture and level gates' target set under full-janai (default tj)")
    ap.add_argument("--baseline", help="gates JSON of the installed network (flicker reference)")
    ap.add_argument("--json")
    a = ap.parse_args(argv)
    import eval as lab_eval
    import rpvnn
    import torch
    torch.set_num_threads(4)
    began = time.time()
    model = rpvnn.read(a.model)
    apply = lab_eval.net_method(model, "cpu", model.header["int8"])
    one = a.targets == ONE_X
    if (model.header["scale"] == 1) != one:
        raise SystemExit(f"--targets {a.targets} does not fit a model of scale {model.header['scale']}")
    mine, v1 = structure(model), structure(installed_model(INSTALLED_1X if one else INSTALLED))
    sha = hashlib.sha256(Path(a.model).read_bytes()).hexdigest()
    resume = Resume(Path(f"{a.json}.{sha[:12]}.partial") if a.json else None)
    shots = flicker(tiled(apply), SHOTS_1X, 1, FRAMES_1X, resume) if one else flicker(tiled(apply, 320, 48, scale=2), resume=resume)
    baseline = json.loads(Path(a.baseline).read_text())["flicker"]["shots"] if a.baseline else None
    result = dict(model=str(a.model), sha256=sha, targets=a.targets,
                  tiles={level: resume.get(f"tiles {a.targets} {level}", lambda: tiles(apply, level, a.targets))
                         for level in ((ONE_X,) if one else LEVELS)},
                  flicker=dict(shots=shots, baseline=baseline),
                  cost=dict(parameters=mine["parameters"], installed_parameters=v1["parameters"],
                            same_structure=mine["ops"] == v1["ops"] and mine["shapes"] == v1["shapes"]))
    if baseline is not None:
        for name, shot in result["flicker"]["shots"].items():
            b = baseline[name]
            if [b["file"], b["start"], b["frames"], b["size"]] != [shot[k] for k in ("file", "start", "frames", "size")]:
                raise SystemExit(f"{name}: the baseline measured another shot; remake it")
    result["gates"] = verdicts(result)
    result["seconds"] = round(time.time() - began)
    show(result)
    if a.json:
        Path(a.json).parent.mkdir(parents=True, exist_ok=True)
        Path(a.json).write_text(json.dumps(result, indent=1))
        if resume.path.exists():
            resume.path.unlink()
    return 0 if all(v is not False for v in result["gates"].values()) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
