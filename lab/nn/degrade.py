"""Turn short clips of a clean target into aligned (target, degraded) tile pairs.

Colour domain of every stored tile: 8-bit PNG, 3 channels in the order
R=Y', G=Cb, B=Cr (coded values, 4:4:4, full code range as decoded: no RGB, no
range expansion). Chroma is upsampled bilinearly to the luma grid with left
siting (horizontal: co-sited with the even luma column; vertical: centred
between two luma rows), the siting of H.264/H.265 Blu-ray video.

1x pairs: target tile 512x512 and the same clip re-encoded at full size.
2x pairs: the same target tile and the clip downscaled by 2 before encoding
(tile 256x256). The downscale filter is drawn at random per clip; part of the
clips go through a "fake HD" step first (down to 480-720 lines and back up to
the source size) to imitate an upscaled master.
"""
import hashlib
import json
import random
import shutil
import subprocess
import tempfile
from pathlib import Path

import cv2
import numpy as np

FFMPEG = "/home/linuxbrew/.linuxbrew/bin/ffmpeg"
TILE = 512
ALIGN_PSNR = {"1x": 30.0, "2x": 22.0}


def read_clip(path, start, frames, w, h, fps, bit_depth=8):
    """Decode `frames` frames from `start` seconds as a (n, h*3/2*w) uint8 yuv420p array.

    10-bit sources are decoded at 10 bits and reduced here: code8 = (code10 + 2) >> 2, clipped to 0..255. That is
    plain rounding of code10 / 4 (error <= 0.5 code of 8 bits, ties up), no dither, and the limited range stays
    as coded (64..940 becomes 16..235). The target and every degraded variant share this one 8-bit picture."""
    ten = bit_depth > 8
    cmd = [FFMPEG, "-v", "error", "-ss", f"{start:.3f}", "-i", str(path), "-map", "0:v:0",
           "-frames:v", str(frames), "-vf", f"crop={w}:{h}:(iw-{w})/2:(ih-{h})/2",
           "-pix_fmt", "yuv420p10le" if ten else "yuv420p", "-f", "rawvideo", "-"]
    raw = subprocess.run(cmd, capture_output=True, check=True).stdout
    size = w * h * 3 // 2
    step = size * (2 if ten else 1)
    n = len(raw) // step
    if not ten:
        return np.frombuffer(raw[: n * step], np.uint8).reshape(n, size)
    wide = np.frombuffer(raw[: n * step], "<u2").reshape(n, size)
    out = np.empty((n, size), np.uint8)
    for k in range(n):   # frame by frame: keeps the transient memory small
        out[k] = np.minimum((wide[k] + 2) >> 2, 255)
    return out


def planes(frame, w, h):
    y = frame[: w * h].reshape(h, w)
    u = frame[w * h: w * h * 5 // 4].reshape(h // 2, w // 2)
    v = frame[w * h * 5 // 4:].reshape(h // 2, w // 2)
    return y, u, v


def upsample_chroma(c):
    """(h/2, w/2) -> (h, w): bilinear, left siting."""
    c = c.astype(np.float32)
    # Horizontal: even output columns sit on a chroma sample, odd ones halfway.
    nxt = np.concatenate([c[:, 1:], c[:, -1:]], axis=1)
    wide = np.empty((c.shape[0], c.shape[1] * 2), np.float32)
    wide[:, 0::2] = c
    wide[:, 1::2] = (c + nxt) / 2
    # Vertical: chroma row i sits half a luma row below luma row 2i.
    prev = np.concatenate([wide[:1], wide[:-1]], axis=0)
    nxt = np.concatenate([wide[1:], wide[-1:]], axis=0)
    tall = np.empty((wide.shape[0] * 2, wide.shape[1]), np.float32)
    tall[0::2] = 0.75 * wide + 0.25 * prev
    tall[1::2] = 0.75 * wide + 0.25 * nxt
    return tall


def ycc444(frame, w, h):
    y, u, v = planes(frame, w, h)
    out = np.stack([y.astype(np.float32), upsample_chroma(u), upsample_chroma(v)], axis=-1)
    return np.clip(np.rint(out), 0, 255).astype(np.uint8)


def save_png(path, ycc):
    # cv2 writes BGR: reverse so the file's R channel holds Y'.
    assert cv2.imwrite(str(path), np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])


def draw_recipe(rng, kind):
    recipe = {"codec": rng.choice(["x264", "x264", "x265"]), "twice": rng.random() < 0.3}
    lo, hi = (20, 32) if recipe["codec"] == "x264" else (22, 34)
    recipe["crf"] = [rng.randint(lo, hi) for _ in range(2 if recipe["twice"] else 1)]
    recipe["codec2"] = rng.choice(["x264", "x265"]) if recipe["twice"] else None
    if kind == "2x":
        recipe["fake_hd"] = rng.random() < 0.25
        recipe["fake_hd_height"] = rng.choice([480, 540, 600, 720])
        recipe["fake_hd_filter"] = rng.choice(["bicubic", "bilinear", "lanczos"])
        recipe["down_filter"] = rng.choice(["bicubic", "bilinear", "lanczos", "area", "spline",
                                            "neighbor", "neighbor"])
        recipe["no_antialias"] = recipe["down_filter"] == "neighbor"
    return recipe


def encode_decode(frames, w, h, fps, recipe, vf=None, keep=None):
    """Encode raw yuv420p frames (optionally filtered), decode them back. Returns (n, size) array.

    keep: path where a copy of the final encoded file is left (for reading its quantizers)."""
    with tempfile.TemporaryDirectory(dir="/media/SSD/IA/rpv-nn") as tmp:
        data = frames.tobytes()
        src_w, src_h = w, h
        steps = [(recipe["codec"], recipe["crf"][0])]
        if recipe["twice"]:
            steps.append((recipe["codec2"], recipe["crf"][1]))
        out_w, out_h = w, h
        for i, (codec, crf) in enumerate(steps):
            out = Path(tmp) / f"enc{i}.mkv"
            filters = vf if (i == 0 and vf) else None
            args = [FFMPEG, "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p",
                    "-s", f"{src_w}x{src_h}", "-r", fps, "-i", "-"]
            if filters:
                args += ["-vf", filters]
            if codec == "x264":
                args += ["-c:v", "libx264", "-preset", "medium", "-crf", str(crf), "-threads", "4"]
            else:
                args += ["-c:v", "libx265", "-preset", "fast", "-crf", str(crf),
                         "-x265-params", "frame-threads=2:pools=4:log-level=error"]
            args += ["-pix_fmt", "yuv420p", str(out)]
            subprocess.run(args, input=data, capture_output=True, check=True)
            dec = [FFMPEG, "-v", "error", "-i", str(out), "-fps_mode", "passthrough",
                   "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"]
            data = subprocess.run(dec, capture_output=True, check=True).stdout
            probe = subprocess.run(["/home/linuxbrew/.linuxbrew/bin/ffprobe", "-v", "error", "-select_streams",
                                    "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0",
                                    str(out)], capture_output=True, text=True, check=True).stdout
            out_w, out_h = (int(v) for v in probe.strip().split(","))
            src_w, src_h = out_w, out_h
        if keep:
            shutil.copyfile(out, keep)
        size = out_w * out_h * 3 // 2
        n = len(data) // size
        return np.frombuffer(data[: n * size], np.uint8).reshape(n, size), out_w, out_h


# Left siting (horizontal co-sited with the even luma column, vertical centred), spelled out for swscale: without
# it a scale filter on yuv420p treats horizontal chroma as centred and shifts it by 1/4 luma pixel.
CHROMA_POS = "in_h_chr_pos=0:out_h_chr_pos=0:in_v_chr_pos=128:out_v_chr_pos=128"


def downscale_filter(recipe, w, h):
    filters = []
    if recipe["fake_hd"]:
        fh = recipe["fake_hd_height"]
        fw = (int(w * fh / h) // 2) * 2
        filters.append(f"scale={fw}:{fh}:flags={recipe['fake_hd_filter']}:{CHROMA_POS}")
        filters.append(f"scale={w}:{h}:flags=bicubic:{CHROMA_POS}")
    filters.append(f"scale={w // 2}:{h // 2}:flags={recipe['down_filter']}:{CHROMA_POS}")
    return ",".join(filters)


def psnr(a, b):
    mse = np.mean((a.astype(np.float32) - b.astype(np.float32)) ** 2)
    return 99.0 if mse == 0 else float(10 * np.log10(255.0 ** 2 / mse))


def shifted(a, dy, dx):
    return np.roll(np.roll(a, dy, axis=0), dx, axis=1)


def check_alignment(ref_y, lq_y, kind, ref_prev=None, ref_next=None):
    """A clip is accepted only if the zero shift beats every +-2 px shift and the neighbour frames."""
    margin = 8
    crop = lambda a: a[margin:-margin, margin:-margin]
    base = psnr(crop(ref_y), crop(lq_y))
    if base < ALIGN_PSNR[kind]:
        return False, base
    for dy in range(-2, 3):
        for dx in range(-2, 3):
            if (dy or dx) and psnr(crop(shifted(ref_y, dy, dx)), crop(lq_y)) >= base:
                return False, base
    for other in (ref_prev, ref_next):
        if other is not None and psnr(crop(other), crop(lq_y)) > base + 0.5:
            return False, base
    return True, base


def reference_for(kind, y):
    if kind == "1x":
        return y
    return cv2.resize(y, (y.shape[1] // 2, y.shape[0] // 2), interpolation=cv2.INTER_AREA)


def tile_score(y):
    gx = cv2.Sobel(y, cv2.CV_32F, 1, 0)
    gy = cv2.Sobel(y, cv2.CV_32F, 0, 1)
    return float(np.mean(np.abs(gx) + np.abs(gy)))


def process_clip(clip_id, src, start, frames, w, h, fps, out_root, seed, per_frame=4, max_tiles=110, bit_depth=8,
                 only=None):
    """Cut tiles for one clip. Returns the clip record, or a rejection record (tiles == []).

    only="lq2x" re-cuts just the 2x degraded tiles into out_root/lq2x (same random stream, so the same tiles):
    hr and lq1x are neither encoded nor written."""
    kinds = ("2x",) if only == "lq2x" else ("1x", "2x")
    rng = random.Random(seed)
    target = read_clip(src, start, frames, w, h, fps, bit_depth)
    n = len(target)
    record = {"clip": clip_id, "source": str(src), "start": start, "frames": n, "tiles": [], "recipes": {}}
    if n < frames // 2:
        record["rejected"] = "short decode"
        return record
    lq = {}
    for kind in ("1x", "2x"):
        recipe = draw_recipe(rng, kind)   # always drawn: keeps the random stream identical to a full run
        if kind not in kinds:
            continue
        vf = downscale_filter(recipe, w, h) if kind == "2x" else None
        data, lw, lh = encode_decode(target, w, h, fps, recipe, vf)
        record["recipes"][kind] = recipe
        if len(data) != n or (lw, lh) != ((w, h) if kind == "1x" else (w // 2, h // 2)):
            record["rejected"] = f"{kind}: frame count or size mismatch"
            return record
        lq[kind] = (data, lw, lh)
    # Alignment: three frames spread over the clip, compared against the target.
    for kind in kinds:
        data, lw, lh = lq[kind]
        for i in (n // 6, n // 2, 5 * n // 6):
            ref = reference_for(kind, planes(target[i], w, h)[0])
            prev = reference_for(kind, planes(target[i - 1], w, h)[0])
            nxt = reference_for(kind, planes(target[i + 1], w, h)[0])
            ok, value = check_alignment(ref, planes(data[i], lw, lh)[0], kind, prev, nxt)
            record.setdefault("align_psnr", {}).setdefault(kind, []).append(round(value, 2))
            if not ok:
                record["rejected"] = f"{kind}: alignment failed at frame {i} (psnr {value:.2f})"
                return record
    # Frame choice: spread over the clip, skip near-black frames and frames close to ANY frame already kept.
    kept, smalls = [], []
    for i in range(2, n - 2, 3):
        y = planes(target[i], w, h)[0]
        small = cv2.resize(y, (w // 8, h // 8), interpolation=cv2.INTER_AREA).astype(np.float32)
        if small.mean() < 24 or small.std() < 6:
            continue
        if any(np.abs(small - other).mean() < 2.0 for other in smalls):
            continue
        kept.append(i)
        smalls.append(small)
    picks = []   # (frame, x, y) for every tile the frames offer; the clip keeps at most max_tiles of them
    for i in kept:
        luma = planes(target[i], w, h)[0]
        candidates = []
        for _ in range(per_frame * 3):
            x = rng.randrange(0, (w - TILE) // 2 + 1) * 2
            y = rng.randrange(0, (h - TILE) // 2 + 1) * 2
            candidates.append((tile_score(luma[y:y + TILE, x:x + TILE]), x, y))
        candidates.sort(reverse=True)
        chosen = []
        for score, x, y in candidates:
            if score < 6.0:
                break
            if all(abs(x - cx) >= TILE // 2 or abs(y - cy) >= TILE // 2 for cx, cy in chosen):
                chosen.append((x, y))
            if len(chosen) == per_frame:
                break
        picks += [(i, x, y) for x, y in chosen]
    if len(picks) > max_tiles:
        picks = sorted(rng.sample(picks, max_tiles))
    outdir = {k: Path(out_root) / k for k in (("lq2x",) if only == "lq2x" else ("hr", "lq1x", "lq2x"))}
    for d in outdir.values():
        d.mkdir(parents=True, exist_ok=True)
    cache = {}
    for i, x, y in picks:
        if i not in cache:
            cache = {i: (None, None, ycc444(lq["2x"][0][i], w // 2, h // 2)) if only == "lq2x" else
                     (ycc444(target[i], w, h), ycc444(lq["1x"][0][i], w, h), ycc444(lq["2x"][0][i], w // 2, h // 2))}
        hr, lq1, lq2 = cache[i]
        name = f"{clip_id}_f{i:04d}_{x:04d}_{y:04d}.png"
        if only != "lq2x":
            save_png(outdir["hr"] / name, hr[y:y + TILE, x:x + TILE])
            save_png(outdir["lq1x"] / name, lq1[y:y + TILE, x:x + TILE])
        save_png(outdir["lq2x"] / name, lq2[y // 2:y // 2 + TILE // 2, x // 2:x // 2 + TILE // 2])
        record["tiles"].append(name)
    record["bytes"] = sum((outdir[k] / t).stat().st_size for k in outdir for t in record["tiles"])
    if only != "lq2x":
        record["sha256"] = clip_digest(out_root, record["tiles"])
    return record


def clip_digest(out_root, tiles, roots=None):
    """SHA-256 over the clip's tile files (hr, lq1x, lq2x of every tile, in name order).

    roots maps a kind to the folder holding it when the kinds do not share out_root / kind."""
    digest = hashlib.sha256()
    for name in sorted(tiles):
        for kind in ("hr", "lq1x", "lq2x"):
            digest.update(((roots or {}).get(kind) or Path(out_root) / kind).joinpath(name).read_bytes())
    return digest.hexdigest()


def clip_seed(*parts):
    return int.from_bytes(hashlib.sha256("|".join(map(str, parts)).encode()).digest()[:8], "big")


if __name__ == "__main__":
    raise SystemExit("run through prep.py")
