#!/usr/bin/env python3
"""Blind-vote crops through the CPU reference of the player's picture path.

    scripts/image-vote.py <cases.json> <out-dir> [--binary <rpv-image-variants>] [--probe <rpv-compression-probe>]

cases.json:
{
  "seed": 7,                                  # panel-order seed (default 1)
  "conf": "~/.config/rpv/rpv.conf",           # today's keys (default shown)
  "out": "2560x1440",                         # picture size the crop coordinates refer to
  "crops": [
    {"file": "/path/video.mkv", "time": 120.0,    # seconds; the first frame at or after it
     "crop": [x, y, w, h],                         # rectangle in output coordinates
     "out": "1920x1440",                           # optional: this crop's picture size (default: top-level out)
     "master": "scan",                             # scan (default) | yes | no | auto (this frame only)
     "variants": [                                 # panels, in this order before the shuffle
       {"name": "hoje", "set": {}},
       {"name": "ewa",  "set": {"image-scaler": "ewa-lanczossharp"}},
       {"name": "qp",   "set": {"image-clean-qp": "auto"}}   # "auto" = this frame's QP map
     ]}
  ]
}
A variant's "set" overlays today's keys; a null value removes the key. The decoder is
FFmpeg through PyAV (no scaling, no colour change); the frame and its QP map are the same
decoded picture. Output in <out-dir>: page/ (index.html and PNGs named by position only),
key.json (answer key, outside page/), frames/ (raw frames and QP maps), README.txt.
"""
import hashlib
import json
import os
import random
import struct
import subprocess
import sys
import time
from pathlib import Path

import av
import numpy as np
from PIL import Image

# Keys of rpv.conf that have a CPU reference, in the player's order of application.
CPU_KEYS = [
    "image-quality", "image-clean", "image-dering", "image-denoise", "image-grain-guard",
    "image-deband", "image-chroma-guided", "image-grain", "image-edge-upscale",
]
LEFT_OUT = {
    "image-grain": "measured grain needs the model the background scan builds over the file; "
                   "it is left out of every variant",
}
BLOCK = 16


def die(msg):
    sys.exit(f"image-vote: {msg}")


def read_conf(path):
    keys = {}
    p = Path(os.path.expanduser(path))
    if not p.exists():
        die(f"conf not found: {p}")
    for line in p.read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            k, v = line.split("=", 1)
            keys[k.strip()] = v.strip()
    return keys


def find_binary(explicit, name="rpv-image-variants", package="rpv-image"):
    if explicit:
        return explicit
    root = Path(__file__).resolve().parent.parent / "target" / "cpu-proof-builds"
    found = sorted(root.glob(f"*/release/{name}"), key=lambda p: p.stat().st_mtime)
    if not found:
        die(f"{name} not built (cargo build --release -p {package} --bin {name})")
    return str(found[-1])


def extract(path, seconds, workdir, tag):
    """Decode the first frame at or after `seconds`; return planar bytes, size, depth, qp data."""
    c = av.open(path)
    s = c.streams.video[0]
    s.thread_type = "NONE"
    s.codec_context.options = {"export_side_data": "venc_params"}
    c.seek(int(seconds / s.time_base), stream=s)
    for f in c.decode(s):
        if f.time is not None and f.time + 1e-6 < seconds:
            continue
        break
    else:
        die(f"no frame at {seconds}s in {path}")
    fmt = f.format.name
    if fmt not in ("yuv420p", "yuv420p10le"):
        die(f"{path}: pixel format {fmt}, only yuv420p and yuv420p10le")
    depth = 8 if fmt == "yuv420p" else 10
    w, h = f.width, f.height
    if w % 2 or h % 2:
        die("odd frame size not supported")
    planes = b"".join(
        np.frombuffer(bytes(p), dtype=np.uint8).reshape(-1, p.line_size)[:, : p.width * (1 if depth == 8 else 2)].tobytes()
        for p in f.planes
    )
    frame_path = workdir / f"{tag}.yuv"
    frame_path.write_bytes(planes)
    info = {"size": (w, h), "depth": depth, "frame": frame_path, "pts_ms": int(round(f.time * 1000)),
            "codec": s.codec_context.name, "time": float(f.time),
            "frame_dur": 1 / float(s.average_rate or 24)}
    sd = None
    for key in list(f.side_data.keys()):
        if "ENCPARAMS" in str(key).upper().replace("_", ""):
            sd = key
    if sd is not None and info["codec"] == "h264":
        b = bytes(sd)
        nb, off, bsz, _typ, qp = struct.unpack_from("<IxxxxQQIi", b, 0)
        offset = 6 * (depth - 8) if info["codec"] == "h264" else 0  # FFmpeg adds the bit-depth offset for H.264
        cols, rows = -(-w // BLOCK), -(-h // BLOCK)
        grid = np.full((rows, cols), np.nan, dtype=np.float32)
        for i in range(nb):
            sx, sy, bw, bh, dq = struct.unpack_from("<iiiii", b, off + i * bsz)
            grid[sy // BLOCK:-(-(sy + bh) // BLOCK), sx // BLOCK:-(-(sx + bw) // BLOCK)] = qp + dq - offset
        if np.isnan(grid).any():
            grid[np.isnan(grid)] = qp - offset
        map_path = workdir / f"{tag}.qpmap"
        map_path.write_bytes(b"RPVQ" + struct.pack("<III", cols, rows, BLOCK) + grid.astype("<f4").tobytes())
        info["qpmap"] = map_path
        info["qp_stats"] = [float(np.min(grid)), float(np.median(grid)), float(np.max(grid))]
    info["avframe"] = f
    return info


SCAN_FRACTIONS = [0.10, 0.26, 0.42, 0.58, 0.74, 0.90]
UPSCALED_BELOW_DB = -19.1


def master_scan(binary, path, workdir):
    """The player's flag: median master::high_band_db over six frames, enlarged below -19.1 dB.
    Cached per file in the output folder. Returns (db or None, flag)."""
    cache = workdir / ("master_" + hashlib.sha1(path.encode()).hexdigest()[:12] + ".json")
    if cache.exists():
        r = json.loads(cache.read_text())
        return r["db"], r["enlarged"]
    c = av.open(path)
    s = c.streams.video[0]
    s.thread_type = "NONE"
    duration = float(c.duration) / 1_000_000
    dbs = []
    for k, frac in enumerate(SCAN_FRACTIONS):
        c.seek(int(duration * frac / s.time_base), stream=s)
        f = next(c.decode(s))
        depth = 8 if f.format.name == "yuv420p" else 10
        p = f.planes[0]
        luma = np.frombuffer(bytes(p), dtype=np.uint8).reshape(-1, p.line_size)[:, : p.width * (1 if depth == 8 else 2)]
        tmp = workdir / f"scan{k}.luma"
        tmp.write_bytes(luma.tobytes())
        r = subprocess.run([binary, "--high-band-db", str(tmp), str(f.width), str(f.height), str(depth)],
                           capture_output=True, text=True)
        tmp.unlink()
        if r.returncode != 0:
            die(f"master scan: {r.stderr.strip()}")
        if r.stdout.strip() != "none":
            dbs.append(float(r.stdout))
    dbs.sort()
    n = len(dbs)
    db = (dbs[(n - 1) // 2] + dbs[n // 2]) / 2 if n else None
    enlarged = db is not None and db < UPSCALED_BELOW_DB
    cache.write_text(json.dumps({"db": db, "enlarged": enlarged, "frames": n}))
    return db, enlarged


def probe_row(probe, path, info):
    """The player's own reader at this picture: the last row of `--at`, as a dict."""
    at = info["time"] - 1e-4
    r = subprocess.run([probe, path, "--at", f"{at:.6f}"], capture_output=True, text=True)
    if r.returncode != 0 or not r.stdout.strip():
        die(f"probe failed on {path}: {r.stderr.strip()}")
    rows = r.stdout.strip().splitlines()
    cols = rows[0].split(",")
    last = dict(zip(cols, rows[-1].split(",")))
    pts = int(last["pts"])
    tb = av.open(path).streams.video[0].time_base
    pts_s = pts * float(tb)
    if abs(pts_s - info["time"]) > info["frame_dur"] / 2:
        die(f"probe picture at {pts_s:.4f}s, extracted frame at {info['time']:.4f}s: not the same picture")
    return {"codec": last["codec"].lower(), "step": None if last["step"] == "unknown" else float(last["step"]),
            "strength": float(last["smoothed_force"]), "probe_pts": pts_s}


def bicubic_reference(info, out_w, out_h):
    """swscale bicubic to the output size, BT.709 limited: a shift/range/channel-swap check."""
    f = info["avframe"]
    r = f.reformat(width=out_w, height=out_h, format="rgb24", src_colorspace="ITU709",
                   src_color_range="MPEG", dst_color_range="JPEG", interpolation="BICUBIC")
    return r.to_ndarray()


def main():
    args = sys.argv[1:]
    binary = probe = None
    if "--binary" in args:
        i = args.index("--binary")
        binary = args[i + 1]
        del args[i:i + 2]
    if "--probe" in args:
        i = args.index("--probe")
        probe = args[i + 1]
        del args[i:i + 2]
    if len(args) != 2:
        die(__doc__.split("\n\n")[0])
    spec = json.loads(Path(args[0]).read_text())
    out_dir = Path(args[1]).resolve()
    binary = find_binary(binary or spec.get("binary"))
    probe = find_binary(probe or spec.get("probe"), "rpv-compression-probe", "rpv-probe")
    page = out_dir / "page"
    frames = out_dir / "frames"
    page.mkdir(parents=True, exist_ok=True)
    frames.mkdir(parents=True, exist_ok=True)
    spec_out = tuple(int(n) for n in spec.get("out", "2560x1440").split("x"))
    today = {k: v for k, v in read_conf(spec.get("conf", "~/.config/rpv/rpv.conf")).items() if k in CPU_KEYS}
    seed = int(spec.get("seed", 1))
    key = {"seed": seed, "binary": binary, "today": today, "crops": []}
    html = []
    seconds_per_crop = []
    for n, crop in enumerate(spec["crops"], start=1):
        started = time.time()
        x, y, cw, ch = crop["crop"]
        out_w, out_h = (int(n) for n in crop["out"].split("x")) if "out" in crop else spec_out
        info = extract(crop["file"], float(crop["time"]), frames, f"crop{n}")
        w, h = info["size"]
        results = []
        pr = probe_row(probe, crop["file"], info)
        mark = crop.get("master", "scan")
        master_db = None
        if mark == "scan":
            master_db, scanned = master_scan(binary, crop["file"], frames)
            mark = scanned
        for v in crop["variants"]:
            keys = dict(today)
            for k, val in v.get("set", {}).items():
                if val is None:
                    keys.pop(k, None)
                else:
                    keys[k] = val
            if keys.get("image-clean-qp") == "auto":
                if "qpmap" not in info:
                    die(f"crop {n} variant {v['name']}: image-clean-qp=auto needs an H.264 file; "
                        f"this one is {info['codec']}")
                keys["image-clean-qp"] = str(info["qpmap"])
                keys.pop("image-clean", None)  # the per-block cleanup replaces the per-picture one
            keys.pop("quantizer", None)
            if pr["step"] is not None:
                keys["quantizer-step"] = f"{pr['codec']}:{pr['step']}"
                # A variant may pin the strength (parity against a dump of the first presented picture).
                keys.setdefault("strength", f"{pr['strength']}")
            keys["master"] = ("yes" if mark else "no") if isinstance(mark, bool) else str(mark).lower()
            raw = frames / f"crop{n}_{len(results)}.rgb"
            cmd = [binary, "--frame", str(info["frame"]), "--size", f"{w}x{h}", "--depth", str(info["depth"]),
                   "--out", f"{out_w}x{out_h}", "--crop", f"{x},{y},{cw},{ch}", "--picture", str(info["pts_ms"])]
            for k, val in keys.items():
                cmd += ["--set", f"{k}={val}"]
            cmd += ["--output", str(raw)]
            t0 = time.time()
            r = subprocess.run(cmd, capture_output=True, text=True)
            seconds = time.time() - t0
            if r.returncode != 0:
                die(f"crop {n} variant {v['name']}: {r.stderr.strip()}")
            pixels = np.frombuffer(raw.read_bytes(), dtype=np.uint8).reshape(ch, cw, 3)
            share = [float(l.split("share=")[1]) for l in r.stderr.splitlines() if l.startswith("descale: keep<0.5")]
            results.append({"name": v["name"], "pixels": pixels, "keys": keys, "seconds": round(seconds, 1),
                            "keep_lt_half": share[0] if share else None})
            raw.unlink()
        # Shuffle the panel order with the fixed seed.
        order = list(range(len(results)))
        random.Random(seed * 1000 + n).shuffle(order)
        panels = []
        for pos, idx in enumerate(order, start=1):
            name = f"c{n}_p{pos}.png"
            Image.fromarray(results[idx]["pixels"], "RGB").save(page / name, optimize=False)
            panels.append({"position": pos, "file": name, "variant": results[idx]["name"],
                           "keys": results[idx]["keys"], "seconds": results[idx]["seconds"],
                           "keep_lt_half": results[idx]["keep_lt_half"]})
        base = results[0]["pixels"].astype(np.int16)  # the first variant is "hoje"
        diffs = {}
        for panel, r_ in zip(panels, [results[i] for i in order]):
            d = np.abs(r_["pixels"].astype(np.int16) - base)
            panel["mean_abs_diff_vs_hoje"] = float(d.mean())
            panel["max_abs_diff_vs_hoje"] = int(d.max())
            panel["identical_to_hoje"] = None if r_ is results[0] else bool(d.max() == 0)
            panel["letter"] = chr(ord("A") + panel["position"] - 1)
            diffs[r_["name"]] = panel["mean_abs_diff_vs_hoje"]
        entry = {"crop": n, "file": crop["file"], "time": crop["time"], "rect": [x, y, cw, ch],
                 "master": mark, "master_db": master_db, "codec": pr["codec"], "step": pr["step"],
                 "strength": pr["strength"], "probe_pts": pr["probe_pts"], "qp_min_median_max": info.get("qp_stats"),
                 "panels": panels}
        ref = bicubic_reference(info, out_w, out_h)[y:y + ch, x:x + cw]
        entry["mean_abs_diff_vs_swscale_bicubic"] = {
            r_["name"]: float(np.abs(r_["pixels"].astype(np.int16) - ref.astype(np.int16)).mean())
            for r_ in results}
        key["crops"].append(entry)
        html.append(f'<section><h2>{n}</h2><div class="row">'
                    + "".join(f'<figure><img src="{p["file"]}" width="{cw}" height="{ch}" alt="">'
                              f'<figcaption>{p["letter"]}</figcaption></figure>' for p in panels)
                    + "</div></section>")
        seconds_per_crop.append(time.time() - started)
    (page / "index.html").write_text(
        '<!doctype html><html><head><meta charset="utf-8"><title></title><style>'
        "html,body{margin:0;background:#161616;color:#8a8a8a;font:14px sans-serif}"
        "body{padding:16px}section{margin:0 0 24px}h2{margin:0 0 8px;font-weight:400;font-size:14px}"
        ".row{display:flex;gap:8px;align-items:flex-start;overflow-x:auto}"
        "figure{margin:0;flex:none}figcaption{margin-top:4px;text-align:center}"
        "img{flex:none;image-rendering:pixelated;display:block}"
        "</style></head><body>" + "".join(html) + "</body></html>")
    key["seconds_per_crop"] = seconds_per_crop
    (out_dir / "key.json").write_text(json.dumps(key, indent=1, default=str))
    left = {k: LEFT_OUT[k] for k in today if k in LEFT_OUT}
    notes = [
        "Left out of every variant:",
        *[f"- {k}: {why}" for k, why in left.items()],
        "- grain guard floor: the player reads it from the background scan over the file; here it is "
        "measured on the crop's own frame only (an estimate)",
        "",
        "Today's keys (CPU reference): " + ", ".join(f"{k}={v}" for k, v in today.items()),
        "Order: cleanup, contour, [descale], noise reducer, grain guard, deband, guided chroma, [grain], "
        "edge 2x stage (marked enlarged master only), scaling, tone, encoding, dither.",
    ]
    (out_dir / "README.txt").write_text("\n".join(notes) + "\n")
    print(f"{len(spec['crops'])} crops, {sum(seconds_per_crop)/len(seconds_per_crop):.1f} s per crop; page: {page/'index.html'}")


if __name__ == "__main__":
    main()
