"""The 480-line measure of vote 1 (06/12, target/phase9/medida-480), rebuilt on the CPU: firmness, edge width and
grain of a 2x network against AnimeJaNai SD on the five 480-line scenes, on the player's 2560x1440 picture.

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= lab/nn/.venv/bin/python \
        lab/nn/medida480.py DIR prepare                  # frames, v1, the installed network, AnimeJaNai SD
    ... medida480.py DIR side TAG MODEL.rpvnn            # one network's side (lab INT8 reference, CPU)
    ... medida480.py DIR measure TAG...                  # DIR/medida-<tags>.json, ratios against AnimeJaNai
    ... medida480.py DIR strips TAG...                   # DIR/tiras/<scene>.png, crops of TAG... side by side, 3x

06/12 took the engine's own dumps. Here every side is the 2x output (lab INT8 reference for networks, onnxruntime CPU
for AnimeJaNai) turned into RGB and scaled to its display rectangle by a port of the player's `--image-quality`
display scaler (polar Catmull-Rom of radius 2 with antiringing 1, on the coded signal: rpv-image filter.rs `Polar`).
Geometry as 06/12: edge mask and flat mask from the v1 side, active box from the AnimeJaNai side, 8 px inside.
"""
import json, subprocess, sys, zlib
from pathlib import Path
import numpy as np
from PIL import Image
from scipy.ndimage import binary_dilation, map_coordinates, uniform_filter

D = Path(__file__).resolve().parent
sys.path.insert(0, str(D))
import eval as lab_eval  # noqa: E402
import target_meter as tm  # noqa: E402

V1 = Path.home() / ".local/share/rpv/models/rpv-restore2x-anime-v1.rpvnn"
INSTALLED = Path.home() / ".local/share/rpv/models/rpv-restore2x-anime-v2.rpvnn"
JANAI = Path("/media/SSD/IA/rpv-nn/yardstick/2x_AnimeJaNai_SD_V1beta34_Compact_1x3xHxW_dyn-HW_strong_fp16_op21_dynamo.onnx")
W, H = 2560, 1440
# Vote 1's 480-line scenes (target/votes/piloto-r2s-0612, frames/*.json): the frame the engine dumped, by pts.
SCENES = (
    ("s01", "/media/Backup HD/Animes/Texhnolyze/Texhnolyze_-_01_[Zettai][86A66215].mkv", 156.031, (704, 480), "853/704"),
    ("s02", "/media/SSD/Animes/Kino no Tabi (2003) - Ryuusei/{Ryuusei}-Kino_no_Tabi-{01}-[969F9E9A].mp4", 1019.019629,
     (704, 480), "1/1"),
    ("s03", "/media/Backup HD/Animes/[AnimeNSK]_Geneshaft_/[AnimeNSK]_Geneshaft_01_(H264+AAC)_(1A0C4CED).mkv", 530.03,
     (640, 480), "1/1"),
    ("s04", "/media/Backup HD/Animes/Gilgamesh/[ASUF]_Gilgamesh_03_[5055A352].mkv", 145.02, (704, 480), "853/704"),
    ("s05", "/media/Backup HD/Animes/hack Sign/Hack_Sign 03 - DVD DUAL.mkv", 695.028, (710, 480), "853/710"),
)
STEP, REACH, MIN_SWING, FLAT = 0.25, 6.0, 8.0, 9.0
T = np.arange(-REACH, REACH + STEP / 2, STEP, dtype=np.float32)


# ---- the player's display scaler ---------------------------------------------------------------------------------

def _knots(intervals=1024, radius=2.0):
    r = np.sqrt(np.arange(intervals + 1) * radius * radius / intervals)
    k = np.where(r < 1, (1.5 * r - 2.5) * r * r + 1, ((-0.5 * r + 2.5) * r - 4) * r + 2)
    return np.where(r < radius, k, 0).astype(np.float32)


KNOTS = _knots()


def weight(s):
    u = np.clip(s, 0, None) * (1024 / 4.0)
    i = np.minimum(np.floor(u).astype(np.int64), 1023)
    t = u - i
    w = KNOTS[i] + t * (KNOTS[i + 1] - KNOTS[i])
    return np.where(s >= 4.0, 0, w).astype(np.float32)


def fade(s):
    t = np.clip((1.5 - np.sqrt(np.clip(s, 0, None))) / 0.5, 0, 1)
    return (t * t * (3 - 2 * t)).astype(np.float32)


def polar(src, ow, oh):
    """filter.rs Polar::sample with antiring 1 at every output centre, (h, w, c) float -> (oh, ow, c)."""
    h, w = src.shape[:2]
    cx = (np.arange(ow) + 0.5) * w / ow - 0.5
    cy = (np.arange(oh) + 0.5) * h / oh - 0.5
    bx, by = np.floor(cx).astype(np.int64), np.floor(cy).astype(np.int64)
    fx, fy = (cx - bx).astype(np.float32), (cy - by).astype(np.float32)

    def tap(i, j):
        return src[np.clip(by + j, 0, h - 1)][:, np.clip(bx + i, 0, w - 1)]

    ref = tap(0, 0)
    acc, tot, lobe, ltot = (np.zeros_like(ref), np.zeros((oh, ow, 1), np.float32), np.zeros_like(ref),
                            np.zeros((oh, ow, 1), np.float32))
    for j in range(-3, 5):
        dy2 = ((j - fy) ** 2)[:, None]
        for i in range(-3, 5):
            s = dy2 + ((i - fx) ** 2)[None, :]
            if s.min() >= 4.0:
                continue
            wt = weight(s)[..., None]
            d = tap(i, j) - ref
            acc += wt * d
            tot += wt
            pos = np.maximum(wt, 0)
            lobe += pos * d
            ltot += pos
    result = ref + acc / tot
    mean = ref + lobe / ltot
    below, above = np.zeros_like(ref), np.zeros_like(ref)
    for j in range(-1, 3):
        dy2 = ((j - fy) ** 2)[:, None]
        for i in range(-1, 3):
            f = fade(dy2 + ((i - fx) ** 2)[None, :])[..., None]
            d = tap(i, j) - mean
            below = np.maximum(below, -d * f)
            above = np.maximum(above, d * f)
    return np.clip(result, mean - below, mean + above)


def rect(src, sar):
    w, h = src
    a, b = map(int, sar.split("/"))
    dar = w * a / b / h
    dw, dh = (W, W / dar) if dar > W / H else (H * dar, H)
    dw, dh = int(round(dw)), int(round(dh))
    return (W - dw) // 2, (H - dh) // 2, dw, dh


def canvas(rgb, src, sar, seed):
    """2x RGB float -> the player's 2560x1440 8-bit picture, black bars around. The output pass dithers: one uniform
    value in (-0.5, 0.5) LSB per pixel, the same for the three channels (production.wgsl mode 4, noise_lsb); without it
    the grain ratios of 06/12 do not come back (s03 1.31 against 1.14)."""
    x, y, dw, dh = rect(src, sar)
    noise = np.random.default_rng(seed).random((dh, dw, 1), dtype=np.float32) - 0.5
    out = np.zeros((H, W, 3), np.uint8)
    out[y:y + dh, x:x + dw] = np.clip(np.floor(np.clip(polar(rgb.astype(np.float32), dw, dh), 0, 1) * 255 + noise + 0.5),
                                      0, 255).astype(np.uint8)
    return out


# ---- frames and sides --------------------------------------------------------------------------------------------

def decode(path, t, size):
    """The frame at pts t as coded Y'CbCr uint8 (h, w, 3); same selection as the vote's janai.py."""
    w, h = size
    pix = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=pix_fmt",
                          "-of", "csv=p=0", path], capture_output=True, text=True, check=True).stdout.strip()
    deep = "10" in pix
    vf = (f"select=gte(t\\,{t - 0.004:.6f}),scale=flags=bicubic+accurate_rnd+full_chroma_int+full_chroma_inp,"
          f"format={'yuv444p10le' if deep else 'yuv444p'}")
    raw = subprocess.run(["ffmpeg", "-v", "error", "-threads", "4", "-ss", f"{max(t - 3, 0):.3f}", "-copyts", "-i", path,
                          "-map", "0:v:0", "-vf", vf, "-frames:v", "1", "-f", "rawvideo", "-"],
                         capture_output=True, check=True).stdout
    yuv = np.frombuffer(raw, "<u2" if deep else np.uint8).reshape(3, h, w)
    if deep:
        yuv = np.clip(np.rint(yuv / 4), 0, 255).astype(np.uint8)
    return np.ascontiguousarray(yuv.transpose(1, 2, 0))


def frame(folder, scene):
    sid, path, t, size, _ = scene
    f = folder / "frames" / f"{sid}.png"
    if not f.exists():
        f.parent.mkdir(parents=True, exist_ok=True)
        Image.fromarray(decode(path, t, size)).save(f)   # R=Y' G=Cb B=Cr, coded
    return np.asarray(Image.open(f))


def net_rgb(model_path):
    import rpvnn
    import torch
    torch.set_num_threads(4)
    m = rpvnn.read(model_path)

    def apply(ycc):   # eval.net_method without its rounding to bytes: the engine hands the scaler the network's float
        x = torch.from_numpy(ycc).permute(2, 0, 1)[None].float() / 255
        with torch.no_grad():
            out = rpvnn.run(m, x, act_scales=m.header["int8"])
        return lab_eval.ycc_to_rgb(torch.clamp(out[0] * 255, 0, 255).permute(1, 2, 0).numpy())
    return apply


def janai_rgb():
    import onnxruntime as ort
    so = ort.SessionOptions()
    so.intra_op_num_threads = 4
    s = ort.InferenceSession(str(JANAI), so, providers=["CPUExecutionProvider"])
    name = s.get_inputs()[0].name
    return lambda ycc: np.clip(s.run(None, {name: np.ascontiguousarray(
        lab_eval.ycc_to_rgb(ycc).transpose(2, 0, 1)[None]).astype(np.float16)})[0][0].astype(np.float32).transpose(1, 2, 0), 0, 1)


def side(folder, tag, make, force=False):
    apply = None
    for scene in SCENES:
        out = folder / "sides" / f"{scene[0]}-{tag}.png"
        if out.exists() and not force:
            continue
        apply = apply or make()
        rgb = apply(frame(folder, scene))
        out.parent.mkdir(parents=True, exist_ok=True)
        seed = zlib.crc32(f"{scene[0]}-{tag}".encode())
        Image.fromarray(canvas(rgb, scene[3], scene[4], seed)).save(out.with_suffix(".part.png"))
        out.with_suffix(".part.png").rename(out)
        print(scene[0], tag, flush=True)


# ---- the measure (diag-suavidade/diag.py and medida-480/medida.py of 06/12) --------------------------------------

def luma(path):
    rgb = np.asarray(Image.open(path)).astype(np.float32) / 255
    return 16 + 219 * (rgb @ np.array([0.2126, 0.7152, 0.0722], np.float32))


def active(y):
    rows, cols = np.where(y.mean(1) > 24)[0], np.where(y.mean(0) > 24)[0]
    return rows[0] + 8, rows[-1] - 7, cols[0] + 8, cols[-1] - 7


def profiles(y, pts, direction):
    yy = pts[:, 0, None] + direction[:, 0, None] * T
    xx = pts[:, 1, None] + direction[:, 1, None] * T
    return map_coordinates(y, [yy, xx], order=1, mode="nearest")


def rise(p):
    """10-90 % rise width (px) and swing of one profile that goes up through its middle; (nan, nan) if none."""
    d = np.diff(p)
    mid = len(d) // 2
    w = int(2 / STEP)
    c = mid - w + int(np.argmax(d[mid - w:mid + w + 1]))
    if d[c] <= 0:
        return np.nan, np.nan
    lo_i = c
    while lo_i > 0 and d[lo_i - 1] > 0:
        lo_i -= 1
    hi_i = c + 1
    while hi_i < len(d) and d[hi_i] > 0:
        hi_i += 1
    lo, hi = p[lo_i], p[hi_i]
    if hi - lo < MIN_SWING:
        return np.nan, hi - lo
    seg = p[lo_i:hi_i + 1]
    pos = np.arange(len(seg))
    return (np.interp(lo + 0.9 * (hi - lo), seg, pos) - np.interp(lo + 0.1 * (hi - lo), seg, pos)) * STEP, hi - lo


def geometry(y1, box, count, rng):
    g = tm.gradient(y1)
    gy, gx = np.gradient(y1, axis=0), np.gradient(y1, axis=1)
    inside = np.zeros(y1.shape, bool)
    inside[box[0]:box[1], box[2]:box[3]] = True
    limit = np.percentile(g[inside], 99)
    mask = inside & (g >= limit)
    near = binary_dilation(mask, iterations=2) & inside
    pts = np.argwhere(mask)
    if len(pts) > count:
        pts = pts[rng.choice(len(pts), count, replace=False)]
    n = np.hypot(gy[pts[:, 0], pts[:, 1]], gx[pts[:, 0], pts[:, 1]]) + 1e-6
    direction = np.stack([gy[pts[:, 0], pts[:, 1]] / n, gx[pts[:, 0], pts[:, 1]] / n], 1)
    return inside, mask, near, pts.astype(np.float32), direction.astype(np.float32)


def edges(y, geo):
    inside, mask, near, pts, direction = geo
    g = tm.gradient(y)
    own = g[inside]
    own = own[own >= np.percentile(own, 99)]
    rw = np.array([rise(p) for p in profiles(y, pts, direction)])
    ok = ~np.isnan(rw[:, 0])
    return dict(firm_own=float(own.mean()), width=float(np.median(rw[ok, 0])) if ok.sum() >= 20 else None)


def scene_measure(folder, sid, tags):
    ys = {k: luma(folder / "sides" / f"{sid}-{k}.png") for k in ("v1", "janai", *tags)}
    box = active(ys["janai"])
    geo = geometry(ys["v1"], box, 6000, np.random.default_rng(3))
    m = uniform_filter(ys["v1"], 9)
    flat = (uniform_filter(ys["v1"] ** 2, 9) - m * m < FLAT) & geo[0]
    res = {}
    for k, y in ys.items():
        r = edges(y, geo)
        r["grain"] = float((y - uniform_filter(y, 3))[flat].std())
        res[k] = r
    j = res["janai"]
    for r in res.values():
        r.update(firm=r["firm_own"] / j["firm_own"], dwidth=r["width"] - j["width"], grain_ratio=r["grain"] / j["grain"])
    return res


def measure(folder, tags):
    per = {s[0]: scene_measure(folder, s[0], tags) for s in SCENES}
    sides = ["v1", *tags]
    mean = {k: {x: float(np.mean([per[s][k][x] for s in per])) for x in ("firm", "dwidth", "grain_ratio")} for k in sides}
    out = dict(mean=mean, per_scene=per)
    for k in sides:
        print(k, " ".join(f"{s} {per[s][k]['firm']:.3f}/{per[s][k]['dwidth']:+.2f}/{per[s][k]['grain_ratio']:.3f}"
                          for s in per), f"mean {mean[k]['firm']:.3f}/{mean[k]['dwidth']:+.3f}/{mean[k]['grain_ratio']:.3f}")
    return out


# ---- strips ------------------------------------------------------------------------------------------------------

CW, CH, ZOOM, GAP = 200, 140, 3, 6


def window(folder, sid):
    """Top-left of the CWxCH crop with the most strong v1 edges inside the active box (fixed per scene)."""
    keep = folder / "tiras" / "janelas.json"
    wins = json.loads(keep.read_text()) if keep.exists() else {}
    if sid not in wins:
        y = luma(folder / "sides" / f"{sid}-v1.png")
        b = active(luma(folder / "sides" / f"{sid}-janai.png"))
        g = tm.gradient(y)
        strong = (g >= np.percentile(g[b[0]:b[1], b[2]:b[3]], 97)).astype(np.float32)
        dens = uniform_filter(strong, (CH, CW))
        sub = dens[b[0] + CH // 2:b[1] - CH // 2, b[2] + CW // 2:b[3] - CW // 2]
        cy, cx = np.unravel_index(int(np.argmax(sub)), sub.shape)
        wins[sid] = [int(b[2] + cx), int(b[0] + cy)]
        keep.parent.mkdir(parents=True, exist_ok=True)
        keep.write_text(json.dumps(wins))
    return wins[sid]


def strips(folder, tags, out=None):
    out = Path(out or folder / "tiras")
    out.mkdir(parents=True, exist_ok=True)
    for scene in SCENES:
        x, y = window(folder, scene[0])
        crops = [np.asarray(Image.open(folder / "sides" / f"{scene[0]}-{t}.png"))[y:y + CH, x:x + CW]
                 .repeat(ZOOM, 0).repeat(ZOOM, 1) for t in tags]
        gap = np.full((CH * ZOOM, GAP, 3), 255, np.uint8)
        row = [crops[0]]
        for c in crops[1:]:
            row += [gap, c]
        Image.fromarray(np.concatenate(row, 1)).save(out / f"{scene[0]}.png")
    return out


def main(argv):
    folder, cmd, rest = Path(argv[0]), argv[1], argv[2:]
    if cmd == "prepare":
        force = "--force" in rest
        side(folder, "v1", lambda: net_rgb(V1), force)
        side(folder, "inst", lambda: net_rgb(INSTALLED), force)
        side(folder, "janai", janai_rgb, force)
    elif cmd == "side":
        side(folder, rest[0], lambda: net_rgb(rest[1]), force="--force" in rest)
    elif cmd == "measure":
        res = measure(folder, rest)
        (folder / f"medida-{'-'.join(rest)}.json").write_text(json.dumps(res, indent=1))
    elif cmd == "strips":
        print(strips(folder, rest))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
