"""Score restoration methods on the held-out episodes of the dataset manifest.

    eval.py [--name N] [--device cpu|cuda] [--clips 2] [--frames 120] [--crops K] [--smoke] [MODEL ...]

MODEL is a `.rpvnn` file or a trainer checkpoint (`[label=]path`; a checkpoint's config is configs/<L>.yml for the
`rpv-<L>` experiment folder it lives in). Each network is scored in fp32 and, as `<label>-int8`, with the int8
simulation of FORMAT.md ("Int8 execution (planned)"; activation scales calibrated on 32 training tiles).

Cases: per held-out episode, `--clips` clips of `--frames` consecutive frames, degraded by x264 and x265 at
CRF 23/28/32. Kind 1x: the full-size degraded clip. Kind 2x: the clip downscaled to half size (bicubic) before the
encode. Methods: today (1x: the input), catmull-rom (2x: separable Catmull-Rom in Y'CbCr, no anti-ringing; NOT the
player's scaler, which is a polar Catmull-Rom with anti-ringing in RGB), classic (the CPU restore of the player at
the strength it picks for each frame's quantizer, measured on the encoded file with rpv-compression-probe, then
dering; 2x: followed by that Catmull-Rom), lanczos (2x), each network, the public yardstick (2x only, onnxruntime;
lab use, never exported).
The verdict (pass rule for B and C, every A/D/E comparison) uses the `heldout-anime` episodes only; the film has its
own table. `--crops K` (default 10) cuts K blind crops in total from anime cases at CRF 28-32: lettered panels in
shuffled order (classic, networks in fp32, yardstick, lanczos), the key in target/phase9/eval/keys/<name>.json.
Metrics on Y' only (PSNR-Y and SSIM-Y per frame, averaged; PSNR capped at 100 dB per frame), LPIPS (alex, on RGB
from the BT.709 limited-range matrix, every `--lpips-stride`-th frame) and flicker: the mean absolute temporal
difference of the Y' error against the clean target over the clip.
Output: target/phase9/eval/<name>/{report.json,report.md,crops/,models/} and target/phase9/eval/keys/<name>.json.
"""
import argparse
import csv
import io
import json
from fractions import Fraction
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import cv2
import numpy as np
import torch

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))
import degrade  # noqa: E402
import export  # noqa: E402
import rpvnn  # noqa: E402

EVAL = ROOT / "target/phase9/eval"
MANIFEST = Path("/media/SSD/IA/rpv-nn/manifest.json")
DATASET = Path("/media/SSD/IA/rpv-nn/anime")
YARDSTICK = Path("/media/SSD/IA/rpv-nn/yardstick/2x_AnimeJaNai_HD_V3.1_Performance_SPANF3_b5f48_unshuffle_fp16.onnx")
METRICS = ("psnr_y", "ssim_y", "lpips", "flicker")


class _Tmp:
    """degrade.encode_decode puts its temporary files in the dataset folder; keep them in the checkout instead."""

    @staticmethod
    def TemporaryDirectory(dir=None):  # noqa: N802
        EVAL.mkdir(parents=True, exist_ok=True)
        return tempfile.TemporaryDirectory(dir=EVAL)


degrade.tempfile = _Tmp


# ---- metrics ---------------------------------------------------------------------------------------------------

def psnr_y(a, b):
    mse = float(np.mean((a.astype(np.float64) - b.astype(np.float64)) ** 2))
    return float("inf") if mse == 0 else 10 * float(np.log10(255.0 ** 2 / mse))


def ssim_y(a, b):
    """Wang et al. SSIM: 11x11 Gaussian window (sigma 1.5), K1 0.01, K2 0.03, valid region only."""
    a, b = a.astype(np.float64), b.astype(np.float64)
    k = cv2.getGaussianKernel(11, 1.5)
    win = k @ k.T
    blur = lambda z: cv2.filter2D(z, -1, win, borderType=cv2.BORDER_REFLECT)[5:-5, 5:-5]  # noqa: E731
    ma, mb = blur(a), blur(b)
    saa, sbb, sab = blur(a * a) - ma * ma, blur(b * b) - mb * mb, blur(a * b) - ma * mb
    c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
    return float(np.mean((2 * ma * mb + c1) * (2 * sab + c2) / ((ma * ma + mb * mb + c1) * (saa + sbb + c2))))


class Flicker:
    """Mean absolute temporal difference of the per-frame error arrays fed to `add`."""

    def __init__(self):
        self.prev, self.total, self.count = None, 0.0, 0

    def add(self, error):
        if self.prev is not None:
            self.total += float(np.abs(error - self.prev).mean())
            self.count += 1
        self.prev = error

    @property
    def value(self):
        return self.total / self.count if self.count else 0.0


def ycc_to_rgb(ycc):
    """(h, w, 3) uint8 Y'CbCr coded values to float RGB in [0, 1], BT.709 limited range."""
    y = (ycc[..., 0].astype(np.float32) - 16) / 219
    cb, cr = (ycc[..., 1].astype(np.float32) - 128) / 224, (ycc[..., 2].astype(np.float32) - 128) / 224
    rgb = np.stack([y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb], -1)
    return np.clip(rgb, 0, 1)


def rgb_to_ycc(rgb):
    y = 0.2126 * rgb[..., 0] + 0.7152 * rgb[..., 1] + 0.0722 * rgb[..., 2]
    ycc = np.stack([16 + 219 * y, 128 + 224 * (rgb[..., 2] - y) / 1.8556, 128 + 224 * (rgb[..., 0] - y) / 1.5748], -1)
    return np.clip(np.rint(ycc), 0, 255).astype(np.uint8)


# ---- resampling (2x enlargement, pixel centres aligned) ----------------------------------------------------------

def _catmull(x):
    x = np.abs(x)
    return np.where(x < 1, 1.5 * x ** 3 - 2.5 * x ** 2 + 1, np.where(x < 2, -0.5 * x ** 3 + 2.5 * x ** 2 - 4 * x + 2, 0))


def _lanczos3(x):
    return np.where(np.abs(x) < 3, np.sinc(x) * np.sinc(x / 3), 0)


def _matrix(n, kernel, radius):
    m = np.zeros((2 * n, n), np.float32)
    for i in range(2 * n):
        src = (i + 0.5) / 2 - 0.5
        taps = np.arange(int(np.floor(src)) - radius + 1, int(np.floor(src)) + radius + 1)
        w = kernel(taps - src)
        for t, v in zip(np.clip(taps, 0, n - 1), w / w.sum()):
            m[i, t] += v
    return m


def enlarge2x(ycc, kernel):
    """(h, w, 3) uint8 to (2h, 2w, 3) uint8, separable, edge-clamped. kernel: "catmull" or "lanczos"."""
    fn, radius = (_catmull, 2) if kernel == "catmull" else (_lanczos3, 3)
    my, mx = _matrix(ycc.shape[0], fn, radius), _matrix(ycc.shape[1], fn, radius)
    out = np.stack([my @ ycc[..., c].astype(np.float32) @ mx.T for c in range(3)], -1)
    return np.clip(np.rint(out), 0, 255).astype(np.uint8)


# ---- methods ---------------------------------------------------------------------------------------------------

def classic_binary():
    found = sorted(ROOT.glob("target/cpu-proof-builds/*/release/examples/restore-classic"),
                   key=lambda p: p.stat().st_mtime)
    if not found:
        raise SystemExit("restore-classic is not built: python3 scripts/cpu-proof-guard.py --heavy -- "
                         "cargo build --release -p rpv-image --example restore-classic")
    return found[-1]


def probe_binary():
    found = sorted(ROOT.glob("target/cpu-proof-builds/*/release/rpv-compression-probe"), key=lambda p: p.stat().st_mtime)
    if not found:
        raise SystemExit("rpv-compression-probe is not built: python3 scripts/cpu-proof-guard.py --heavy -- "
                         "cargo build --release -p rpv-probe --bin rpv-compression-probe")
    return found[-1]


def measured_steps(encoded, count):
    """Quantizer step of each of the first `count` output pictures of the encoded file, read by the player's own
    parsers (rpv-compression-probe). The probe reports no picture type, so there is one value per picture.
    Returns (list of floats or None per picture, number of pictures the probe could not read)."""
    out = subprocess.run([str(probe_binary()), str(encoded), "1", str(count)], check=True, capture_output=True,
                         text=True).stdout
    rows = list(csv.DictReader(io.StringIO(out)))
    steps = [float(r["step"]) if r["step"] != "unknown" else None for r in rows]
    return (steps + [None] * count)[:count]


def run_classic(frames420, w, h, codec, crf, steps=None):
    """The classic restore of every frame. `steps`: measured quantizer step per frame (None entries and a missing
    list fall back to the mean of the known ones, or to the CRF taken as the QP when nothing was measured).
    Returns (frames, record of the strength inputs that were used)."""
    known = [v for v in (steps or []) if v is not None]
    if known:
        mean = sum(known) / len(known)
        used = [v if v is not None else mean for v in steps]
    with tempfile.TemporaryDirectory(dir=EVAL) as tmp:
        src, dst, side = Path(tmp, "in.yuv"), Path(tmp, "out.yuv"), Path(tmp, "steps.txt")
        src.write_bytes(frames420.tobytes())
        cmd = [str(classic_binary()), str(w), str(h), codec, str(crf), str(src), str(dst)]
        if known:
            side.write_text("\n".join(repr(v) for v in used) + "\n")
            cmd.append(str(side))
        done = subprocess.run(cmd, check=True, capture_output=True, text=True)
        pairs = json.loads(done.stderr.strip().splitlines()[-1])   # [[step, strength]] per frame
        record = {"source": "probe" if known else "crf-as-qp", "frames": len(pairs),
                  "unmeasured_frames": (len(steps) - len(known)) if steps else len(pairs),
                  "step_mean": float(np.mean([p[0] for p in pairs])), "step_min": min(p[0] for p in pairs),
                  "step_max": max(p[0] for p in pairs), "strength_mean": float(np.mean([p[1] for p in pairs]))}
        return np.frombuffer(dst.read_bytes(), np.uint8).reshape(frames420.shape), record


def load_net(spec, out_dir):
    """spec `[label=]path` -> (label, rpvnn.Model). A checkpoint is exported first (the file is kept in out_dir)."""
    label, _, path = spec.rpartition("=")
    path = Path(path)
    if path.suffix == ".rpvnn":
        return label or path.stem, rpvnn.read(path)
    m = re.search(r"rpv-([A-Z][0-9]?[a-zA-Z]?)\b", str(path))   # C, Dq, R1a, R2L
    if not m:
        raise SystemExit(f"{path}: cannot tell the config; keep the checkpoint inside its rpv-<L> folder")
    config = export.load_config(HERE / "configs" / f"{m.group(1)}.yml")
    net = export.load_checkpoint(export.build_net(config), path)
    label = label or f"{m.group(1)}@{re.search(r'(\d+)\.safetensors$', path.name).group(1)}"
    (out_dir / "models").mkdir(parents=True, exist_ok=True)
    data = export.pack_net(net, config)
    (out_dir / "models" / f"{label}.rpvnn").write_bytes(data)
    return label, rpvnn.parse(data)


def calibration_tiles(scale, count=32):
    names = sorted(t for c in json.loads(MANIFEST.read_text())["clips"] for t in c["tiles"])
    folder = DATASET / ("lq1x" if scale == 1 else "lq2x")
    tiles = []
    for name in random.Random(7).sample(names, count):
        img = cv2.imread(str(folder / name))[..., ::-1]
        tiles.append(torch.from_numpy(np.ascontiguousarray(img)).permute(2, 0, 1).float() / 255)
    return tiles


def calibrate(model, scale, device):
    record = {}
    with torch.no_grad():
        for tile in calibration_tiles(scale):
            rpvnn.run(model, tile[None].to(device), record=record)
    return {k: (v / 127 or 1.0) for k, v in record.items()}


def net_method(model, device, scales=None):
    def apply(ycc):
        x = torch.from_numpy(ycc).to(device).permute(2, 0, 1)[None].float() / 255
        with torch.no_grad():
            y = rpvnn.run(model, x, act_scales=scales)
        return torch.clamp(y[0] * 255, 0, 255).round().byte().permute(1, 2, 0).cpu().numpy()
    return apply


def yardstick_method():
    import onnxruntime as ort
    session = ort.InferenceSession(str(YARDSTICK), providers=["CPUExecutionProvider"])

    def apply(ycc):
        x = np.ascontiguousarray(ycc_to_rgb(ycc).transpose(2, 0, 1)[None]).astype(np.float16)
        y = session.run(None, {"input": x})[0][0].astype(np.float32).transpose(1, 2, 0)
        return rgb_to_ycc(np.clip(y, 0, 1))
    return apply


# ---- clips and cases -----------------------------------------------------------------------------------------

def cut_clips(manifest, per_episode, frames, size, episodes):
    w, h = size
    clips = []
    for src in manifest["held_out"][:episodes]:
        fps = float(Fraction(src["fps"]))
        for k in range(per_episode):
            for attempt in range(8):
                rng = random.Random(degrade.clip_seed("eval", src["path"], k, attempt))
                start = rng.uniform(0.1 * src["duration"], 0.9 * src["duration"] - frames / fps)
                target = degrade.read_clip(src["path"], start, frames, w, h, src["fps"], src["bit_depth"])
                if len(target) < frames:
                    continue
                y = degrade.planes(target[len(target) // 2], w, h)[0]
                if y.mean() >= 24 and y.std() >= 6:   # not a black or flat frame
                    break
            else:
                raise SystemExit(f"no usable clip found in {src['path']}")
            clips.append({"episode": Path(src["path"]).name, "role": src["role"], "k": k, "start": round(start, 3),
                          "fps": src["fps"], "target": target, "w": w, "h": h})
    return clips


def make_recipe(codec, crf, kind):
    r = {"codec": codec, "twice": False, "crf": [crf], "codec2": None}
    if kind == "2x":
        r |= {"fake_hd": False, "fake_hd_height": 540, "fake_hd_filter": "bicubic", "down_filter": "bicubic",
              "no_antialias": False}
    return r


class Lpips:
    def __init__(self, device):
        import lpips
        self.device, self.net = device, lpips.LPIPS(net="alex", verbose=False).to(device).eval()

    def __call__(self, a, b):
        t = lambda z: torch.from_numpy(ycc_to_rgb(z).transpose(2, 0, 1)[None] * 2 - 1).float().to(self.device)  # noqa: E731
        with torch.no_grad():
            return float(self.net(t(a), t(b)))


def check_frame_alignment(target, lq, lw, lh, w, h, kind, n, label):
    """prep.py's test on every frame: the degraded luma must match its own target at least as well as the
    neighbouring frames' targets (within 0.5 dB), wherever the neighbour is a different picture. A shifted frame
    fails the whole case."""
    def ref(t):
        return degrade.reference_for(kind, degrade.planes(target[t], w, h)[0])
    margin = 8
    crop = lambda a: a[margin:-margin, margin:-margin]  # noqa: E731
    refs = {}
    for t in range(n):
        for k in (t - 1, t, t + 1):
            if 0 <= k < n and k not in refs:
                refs[k] = crop(ref(k))
        own = degrade.psnr(refs[t], crop(degrade.planes(lq[t], lw, lh)[0]))
        for k in (t - 1, t + 1):
            # A neighbour that is the same drawing held (targets within 40 dB: only source noise apart) cannot
            # tell a shift apart, and the codec may repeat it; a real shift shows where the drawing changes.
            # Measured on a clip animated on threes: held frames 50-54 dB apart, changes 25-28 dB.
            if 0 <= k < n and degrade.psnr(refs[k], refs[t]) >= 40:
                continue
            if 0 <= k < n and degrade.psnr(refs[k], crop(degrade.planes(lq[t], lw, lh)[0])) > own + 0.5:
                raise SystemExit(f"{label}: frame {t} of the degraded clip matches the target of frame {k} better "
                                 f"than its own ({own:.2f} dB): frames are shifted")
        refs.pop(t - 1, None)


def evaluate_case(clip, kind, codec, crf, methods, lp, stride):
    """Returns (results, crop panels, classic record). `methods`: name -> callable(lq444 uint8) -> 444 uint8."""
    w, h, target = clip["w"], clip["h"], clip["target"]
    recipe = make_recipe(codec, crf, kind)
    vf = degrade.downscale_filter(recipe, w, h) if kind == "2x" else None
    with tempfile.TemporaryDirectory(dir=EVAL) as keep_dir:
        encoded = Path(keep_dir, "encoded.mkv")
        lq, lw, lh = degrade.encode_decode(target, w, h, clip["fps"], recipe, vf, keep=encoded)
        n = min(len(lq), len(target))
        check_frame_alignment(target, lq, lw, lh, w, h, kind, n, f"{clip['episode'][:30]} {kind} {codec} crf{crf}")
        classic, classic_info = run_classic(lq[:n], lw, lh, codec, crf, measured_steps(encoded, n))
    acc = {m: {"psnr": [], "ssim": [], "lpips": [], "flicker": Flicker()} for m in methods}
    mid, panels = n // 2, {}
    for t in range(n):
        ref_y = degrade.planes(target[t], w, h)[0]
        ref444 = degrade.ycc444(target[t], w, h) if (t % stride == 0 or t == mid) else None
        lq444 = degrade.ycc444(lq[t], lw, lh)
        for name, fn in methods.items():
            if name == "classic":
                c = degrade.ycc444(classic[t], lw, lh)
                out = enlarge2x(c, "catmull") if kind == "2x" else c
            else:
                out = fn(lq444)
            y = out[..., 0]
            a = acc[name]
            a["psnr"].append(min(psnr_y(y, ref_y), 100.0))
            a["ssim"].append(ssim_y(y, ref_y))
            a["flicker"].add(y.astype(np.float32) - ref_y.astype(np.float32))
            if t % stride == 0:
                a["lpips"].append(lp(out, ref444))
            if t == mid:
                panels[name] = out
        if t == mid:
            panels["target"] = ref444
    results = {m: {"psnr_y": float(np.mean(a["psnr"])), "ssim_y": float(np.mean(a["ssim"])),
                   "lpips": float(np.mean(a["lpips"])), "flicker": a["flicker"].value} for m, a in acc.items()}
    return results, panels, classic_info


BLIND_SKIP = ("target", "today", "catmull-rom")   # the clean target, the untouched input and the plain enlargement


def blind_panels(panels):
    """The methods a crop may show: classic, each network in fp32, the yardstick, lanczos."""
    return [m for m in sorted(panels) if m not in BLIND_SKIP and not m.endswith("-int8")]


def plan_crops(clips, codecs, crfs, kinds, total, seed=11):
    """{(clip index, kind, codec, crf): number of crops}: anime cases at CRF 28-32 only, spread over episodes
    (round robin) and, inside an episode, over cases in a seeded random order."""
    rng = random.Random(seed)
    by_episode = {}
    for i, clip in enumerate(clips):
        if clip["role"] != "heldout-anime":
            continue
        cases = [(i, kind, codec, crf) for kind in kinds for codec in codecs for crf in crfs if crf in (28, 32)]
        rng.shuffle(cases)
        by_episode.setdefault(clip["episode"], []).extend(cases)
    order = []
    for round_ in range(max((len(v) for v in by_episode.values()), default=0)):
        order += [v[round_] for v in by_episode.values() if round_ < len(v)]
    if total and not order:
        raise SystemExit("no anime case at CRF 28-32 to cut crops from")
    plan = {}
    for k in range(total):
        plan[order[k % len(order)]] = plan.get(order[k % len(order)], 0) + 1
    return plan


def write_crops(out_dir, counter, panels, count, rng, key, case_info):
    """`count` crops of the middle frame at busy places. Each file is one row of lettered panels in a shuffled
    order; the letters are the only caption, the key (letter -> method) goes to `key`. Returns the new counter."""
    ref = panels["target"]   # only used to find busy places; never drawn
    size = 80
    h, w = ref.shape[:2]
    gray = ref[..., 0].astype(np.float32)
    spots = []
    for _ in range(40):
        y, x = rng.randrange(0, h - size + 1), rng.randrange(0, w - size + 1)
        score = float(np.abs(np.diff(gray[y:y + size, x:x + size], axis=1)).mean())
        if all(abs(y - py) >= size or abs(x - px) >= size for py, px, _ in spots):
            spots.append((y, x, score))
    spots = sorted(spots, key=lambda s: -s[2])[:count]
    (out_dir / "crops").mkdir(parents=True, exist_ok=True)
    for y, x, _ in spots:
        order = blind_panels(panels)
        rng.shuffle(order)
        tiles = []
        for letter, m in zip("ABCDEFGHIJKL", order):
            tile = cv2.resize((ycc_to_rgb(panels[m][y:y + size, x:x + size]) * 255).astype(np.uint8), None, fx=3,
                              fy=3, interpolation=cv2.INTER_NEAREST)
            tile = np.ascontiguousarray(tile)
            cv2.rectangle(tile, (0, 0), (26, 28), (0, 0, 0), -1)
            cv2.putText(tile, letter, (4, 22), cv2.FONT_HERSHEY_SIMPLEX, 0.8, (255, 255, 255), 2, cv2.LINE_AA)
            tiles.append(tile)
        counter += 1
        name = f"crop{counter:02d}.png"
        cv2.imwrite(str(out_dir / "crops" / name), np.concatenate(tiles, 1)[..., ::-1])
        key[name] = {"case": case_info, "panels": dict(zip("ABCDEFGHIJKL", order)), "window_yx": [y, x, size]}
    return counter


# ---- report ----------------------------------------------------------------------------------------------------

def summarise(cases):
    """role -> label -> kind -> method -> metric mean, over all cases ("all") and over the CRF 28 and 32 cases."""
    out = {}
    for role in sorted({c["role"] for c in cases}):
        for label, keep in (("all", lambda c: True), ("crf28_32", lambda c: c["crf"] in (28, 32))):
            for kind in ("1x", "2x"):
                rows = [c for c in cases if c["role"] == role and c["kind"] == kind and keep(c)]
                if rows:
                    out.setdefault(role, {}).setdefault(label, {})[kind] = {
                        m: {k: float(np.mean([c["results"][m][k] for c in rows])) for k in METRICS}
                        for m in rows[0]["results"]}
    return out


def pass_rule(summary, labels):
    """The pilot rule on heldout-anime at CRF 28-32: a 1x network passes when it is at least +1 dB PSNR-Y and
    -20% LPIPS against classic. `labels`: the fp32 network labels. Returns a list of (label, dB, LPIPS %, pass)."""
    rows = summary.get("heldout-anime", {}).get("crf28_32", {}).get("1x", {})
    base = rows.get("classic")
    out = []
    for label in labels:
        if base is None or label not in rows:
            continue
        d = rows[label]["psnr_y"] - base["psnr_y"]
        p = 100 * (rows[label]["lpips"] / base["lpips"] - 1) if base["lpips"] else float("nan")
        out.append((label, d, p, bool(d >= 1.0 and p <= -20.0)))
    return out


ROLE_TITLE = {"heldout-anime": "anime (the verdict)", "heldout-film": "film (not part of the verdict)"}


def markdown(report):
    lines = [f"# Evaluation {report['name']}", "", f"Frames per clip {report['frames']}, clips per episode "
             f"{report['clips']}, crop {report['size']}, cases {len(report['cases'])}. Y' metrics; LPIPS alex. "
             "2x enlargement of `catmull-rom` and `classic` is a separable Catmull-Rom in Y'CbCr without anti-ringing; "
             "it is not the player's scaler.", ""]
    rule = report.get("pass_rule", [])
    lines += ["## Pass rule (anime only, CRF 28 and 32, 1x): at least +1 dB PSNR-Y and -20% LPIPS over classic", ""]
    if rule:
        lines += ["| network | dB vs classic | LPIPS vs classic | result |", "|---|---|---|---|"]
        lines += [f"| {m} | {d:+.2f} | {p:+.0f}% | {'PASS' if ok else 'FAIL'} |" for m, d, p, ok in rule]
        bc = [(m, ok) for m, _, _, ok in rule if m[:1] in ("B", "C")]
        lines += ["", "B or C passes: " + (("YES (" + ", ".join(m for m, ok in bc if ok) + ")") if any(ok for _, ok in bc)
                                           else "NO") if bc else "No B or C network was evaluated."]
    else:
        lines += ["No 1x network was evaluated."]
    lines += [""]
    for role in sorted(report["summary"], key=lambda r: r != "heldout-anime"):
        for label, title in (("all", "all CRF"), ("crf28_32", "CRF 28 and 32")):
            for kind, rows in report["summary"][role].get(label, {}).items():
                base = rows.get("classic")
                lines += [f"## {ROLE_TITLE.get(role, role)}: {kind}, {title}", "",
                          "| method | PSNR-Y | SSIM-Y | LPIPS | flicker | dB vs classic | LPIPS vs classic |",
                          "|---|---|---|---|---|---|---|"]
                for m, v in rows.items():
                    d = f"{v['psnr_y'] - base['psnr_y']:+.2f}" if base else ""
                    p = f"{100 * (v['lpips'] / base['lpips'] - 1):+.0f}%" if base and base["lpips"] else ""
                    lines.append(f"| {m} | {v['psnr_y']:.2f} | {v['ssim_y']:.4f} | {v['lpips']:.4f} | {v['flicker']:.3f} | {d} | {p} |")
                lines.append("")
    lines += ["## Classic strength per case (quantizer step measured on the encoded file)", "",
              "| case | source | frames unmeasured | step mean (min-max) | strength mean |", "|---|---|---|---|---|"]
    for c in report["cases"]:
        k = c["classic"]
        lines.append(f"| {c['id']} | {k['source']} | {k['unmeasured_frames']} | {k['step_mean']:.2f} "
                     f"({k['step_min']:.2f}-{k['step_max']:.2f}) | {k['strength_mean']:.3f} |")
    lines += ["", "## Cases", "", "| case | role | episode | clip | kind | codec | CRF | method | PSNR-Y | SSIM-Y | LPIPS | flicker |",
              "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for c in report["cases"]:
        for m, v in c["results"].items():
            lines.append(f"| {c['id']} | {c['role']} | {c['episode'][:30]} | {c['k']} | {c['kind']} | {c['codec']} | {c['crf']} | {m} | "
                         f"{v['psnr_y']:.2f} | {v['ssim_y']:.4f} | {v['lpips']:.4f} | {v['flicker']:.3f} |")
    return "\n".join(lines) + "\n"


def newest_checkpoint(letter):
    best = max(((int(m.group(1)), p) for p in (HERE / f"trainer/experiments/rpv-{letter}/models").glob("net_g_ema_*.safetensors")
                if (m := re.search(r"_(\d+)\.safetensors$", p.name))), default=None)
    if not best:
        raise SystemExit(f"no rpv-{letter} checkpoint found")
    return str(best[1])


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("models", nargs="*")
    ap.add_argument("--name", default=time.strftime("%Y%m%d-%H%M%S"))
    ap.add_argument("--device", default="cpu", choices=("cpu", "cuda"))
    ap.add_argument("--clips", type=int, default=2)
    ap.add_argument("--frames", type=int, default=120)
    ap.add_argument("--size", default="1920x1080")
    ap.add_argument("--crfs", default="23,28,32")
    ap.add_argument("--codecs", default="x264,x265")
    ap.add_argument("--episodes", type=int, default=4)
    ap.add_argument("--lpips-stride", type=int, default=6)
    ap.add_argument("--crops", type=int, default=10, help="blind crops in total (0: none)")
    ap.add_argument("--smoke", action="store_true", help="newest C checkpoint, 1 clip of 8 frames, CRF 28")
    a = ap.parse_args(argv)
    if a.smoke:
        a.name, a.clips, a.frames, a.size, a.crfs, a.episodes, a.lpips_stride = "smoke", 1, 8, "640x360", "28", 1, 4
        a.models = a.models or [newest_checkpoint("C")]
    if not a.models:
        raise SystemExit("give at least one model (.rpvnn or checkpoint)")
    torch.set_num_threads(4)
    cv2.setNumThreads(4)
    out_dir = EVAL / a.name
    out_dir.mkdir(parents=True, exist_ok=True)
    shutil.rmtree(out_dir / "crops", ignore_errors=True)   # a rerun under the same name leaves no stale crops
    (out_dir / "key.json").unlink(missing_ok=True)
    device = torch.device(a.device)
    size = tuple(int(v) for v in a.size.split("x"))
    manifest = json.loads(MANIFEST.read_text())

    nets = [load_net(spec, out_dir) for spec in a.models]
    methods = {"1x": {"today": lambda x: x, "classic": None}, "2x": {
        "catmull-rom": lambda x: enlarge2x(x, "catmull"), "lanczos": lambda x: enlarge2x(x, "lanczos"), "classic": None}}
    for label, model in nets:
        kind = f"{model.header['scale']}x"
        methods[kind][label] = net_method(model, device)
        methods[kind][label + "-int8"] = net_method(model, device, calibrate(model, model.header["scale"], device))
    if YARDSTICK.exists():
        methods["2x"]["yardstick"] = yardstick_method()
    lp = Lpips(device)

    clips = cut_clips(manifest, a.clips, a.frames, size, a.episodes)
    cases, key, rng, counter = [], {}, random.Random(11), 0
    kinds = ("1x", "2x")
    plan = plan_crops(clips, a.codecs.split(","), [int(v) for v in a.crfs.split(",")], kinds, a.crops)
    for ci, clip in enumerate(clips):
        for kind in kinds:
            for codec in a.codecs.split(","):
                for crf in (int(v) for v in a.crfs.split(",")):
                    started = time.time()
                    results, panels, classic_info = evaluate_case(clip, kind, codec, crf, methods[kind], lp,
                                                                  a.lpips_stride)
                    info = {"id": len(cases), "episode": clip["episode"], "role": clip["role"], "k": clip["k"],
                            "start": clip["start"], "kind": kind, "codec": codec, "crf": crf, "results": results,
                            "classic": classic_info}
                    cases.append(info)
                    if plan.get((ci, kind, codec, crf)):
                        counter = write_crops(out_dir, counter, panels, plan[(ci, kind, codec, crf)], rng, key,
                                              {k: info[k] for k in ("episode", "k", "kind", "codec", "crf")})
                    print(f"case {info['id']} {kind} {codec} crf{crf} {clip['episode'][:24]}: {time.time() - started:.0f}s",
                          flush=True)
    summary = summarise(cases)
    fp32_1x = [label for label, model in nets if model.header["scale"] == 1]
    report = {"name": a.name, "frames": a.frames, "clips": a.clips, "size": a.size, "device": a.device,
              "models": a.models, "cases": cases, "summary": summary,
              "pass_rule": [list(r) for r in pass_rule(summary, fp32_1x)]}
    (out_dir / "report.json").write_text(json.dumps(report, indent=1))
    (out_dir / "report.md").write_text(markdown(report))
    if key:
        (EVAL / "keys").mkdir(exist_ok=True)
        (EVAL / "keys" / f"{a.name}.json").write_text(json.dumps(key, indent=1))
    print(f"report: {out_dir / 'report.md'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
