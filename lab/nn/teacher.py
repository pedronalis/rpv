"""Redraw target: every clean tile of anime/hr redrawn by the public Real-ESRGAN anime network, back at 512x512.

    teacher.py [--root R] [--weights W]     generate what is missing in R/anime/hr-redraw, then record it in the manifest
    teacher.py --verify [N] [--seed S]      recompute N tiles drawn with seed S (default 10, 0) and compare

Recipe per tile: coded Y'CbCr -> BT.709 limited-range RGB, realesr-animevideov3 (SRVGGNetCompact 64x16, 4x, BSD-3)
in fp32, clip to [0, 1], mean of each 4x4 block, back to coded Y'CbCr (same PNG layout as anime/hr).
Lab only: the teacher never goes into export.py or an .rpvnn file. Only phase9-lab.py runs this on the GPU.
Exit 0 only when every tile is present and recorded; 75 when stopped by a signal (rerun resumes).
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import random
import signal
import sys
import time

import cv2
import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import eval as lab_eval  # noqa: E402

ROOT = Path("/media/SSD/IA/rpv-nn")
WEIGHTS = "teacher/realesr-animevideov3.pth"
SCALE = 4
GPU_MEMORY_CAP = 4 * 1024 ** 3  # the desktop session holds about 4 of the 12 GB; a batch of 8 needs about 2
WORKERS = 3
PROGRESS_SECONDS = 30
EXIT_STOPPED = 75
RECIPE = ("coded Y'CbCr -> BT.709 limited RGB, realesr-animevideov3 4x fp32, clip [0,1], 4x4 area mean to 512x512, "
          "-> coded Y'CbCr (R=Y', G=Cb, B=Cr)")
STOP = []  # signal numbers received


class SRVGG(torch.nn.Module):  # Real-ESRGAN SRVGGNetCompact
    def __init__(s, nf=64, nc=16, up=SCALE):
        super().__init__()
        b = [torch.nn.Conv2d(3, nf, 3, 1, 1), torch.nn.PReLU(nf)]
        for _ in range(nc):
            b += [torch.nn.Conv2d(nf, nf, 3, 1, 1), torch.nn.PReLU(nf)]
        b.append(torch.nn.Conv2d(nf, 3 * up * up, 3, 1, 1))
        s.body, s.up, s.shuffle = torch.nn.ModuleList(b), up, torch.nn.PixelShuffle(up)

    def forward(s, x):
        o = x
        for layer in s.body:
            o = layer(o)
        return s.shuffle(o) + torch.nn.functional.interpolate(x, scale_factor=s.up, mode="nearest")


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def load_teacher(path, device):
    """{"params": state dict}; width and depth come from the weights so tests can use a tiny one."""
    state = torch.load(path, map_location="cpu", weights_only=True)["params"]
    convs = sum(1 for k, v in state.items() if k.endswith(".weight") and v.dim() == 4)
    net = SRVGG(nf=state["body.0.weight"].shape[0], nc=convs - 2)
    net.load_state_dict(state, strict=True)
    return net.eval().to(device)


def device_of():
    if not torch.cuda.is_available():
        torch.set_num_threads(4)
        return torch.device("cpu")
    torch.cuda.set_per_process_memory_fraction(min(1.0, GPU_MEMORY_CAP / torch.cuda.get_device_properties(0).total_memory))
    torch.backends.cudnn.allow_tf32 = False   # fp32 means fp32: Ampere convolutions default to TF32
    torch.backends.cuda.matmul.allow_tf32 = False
    return torch.device("cuda")


def read_tile(path):
    return cv2.imread(str(path), cv2.IMREAD_COLOR)[..., ::-1]   # file R=Y', G=Cb, B=Cr; cv2 gives BGR


def write_tile(path, ycc):
    """Temporary name in the same folder, then rename: a kill never leaves a half file. Returns the bytes."""
    ok, data = cv2.imencode(".png", np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])
    assert ok, path
    part = path.with_name(path.name + ".part")
    with open(part, "wb") as file:   # fsync first: a reset after the rename of a new name can leave 0 bytes on ext4
        file.write(data.tobytes())
        file.flush()
        os.fsync(file.fileno())
    os.replace(part, path)
    return len(data)


def redraw(net, tiles, device):
    x = torch.from_numpy(np.stack([lab_eval.ycc_to_rgb(t) for t in tiles])).permute(0, 3, 1, 2).to(device)
    with torch.inference_mode():
        y = torch.nn.functional.avg_pool2d(net(x).clamp(0, 1), SCALE)
    return [lab_eval.rgb_to_ycc(r) for r in y.permute(0, 2, 3, 1).float().cpu().numpy()]


def present(path):
    """A 0-byte file is what a reset can leave behind: it counts as missing and is redrawn."""
    return path.exists() and path.stat().st_size > 0


def tree_bytes(root):
    return sum(os.stat(os.path.join(top, f)).st_size for top, _, files in os.walk(root) for f in files)


def write_manifest(root, manifest):
    part = root / "manifest.json.part"
    part.write_text(json.dumps(manifest, indent=1))
    os.replace(part, root / "manifest.json")


def generate(root, weights):
    hr, out = root / "anime/hr", root / "anime/hr-redraw"
    out.mkdir(exist_ok=True)
    for stale in out.glob("*.part"):
        stale.unlink()
    manifest = json.loads((root / "manifest.json").read_text())
    names = sorted(p.name for p in hr.iterdir() if p.suffix == ".png")
    todo = [n for n in names if not present(out / n)]
    teacher_sha = sha256(weights)
    recorded = manifest.get("hr_redraw", {}).get("teacher_sha256")
    if recorded not in (None, teacher_sha):
        raise SystemExit(f"hr-redraw was made by teacher {recorded}, not {teacher_sha}; refusing to mix")
    device = device_of()
    net = load_teacher(weights, device)
    batch = 8 if device.type == "cuda" else 1   # a batch must end well inside the guard's 10 s stop grace
    used, started, shown = tree_bytes(root), time.monotonic(), None
    print(f"{len(names) - len(todo)}/{len(names)} present, {len(todo)} to do on {device}, batch {batch}", flush=True)
    batches = [todo[i:i + batch] for i in range(0, len(todo), batch)]
    with ThreadPoolExecutor(WORKERS) as pool:
        def reads(chunk):
            return [pool.submit(read_tile, hr / n) for n in chunk]
        ahead = reads(batches[0]) if batches else []
        for i, chunk in enumerate(batches):
            if STOP:
                print(f"stopped by signal {STOP[0]} after {sum(map(len, batches[:i]))} tiles", flush=True)
                return EXIT_STOPPED
            estimate = sum((hr / n).stat().st_size for n in chunk)
            if used + estimate > manifest["ceiling_bytes"]:
                raise SystemExit(f"disk ceiling: {used} bytes under {root} + about {estimate} would pass "
                                 f"{manifest['ceiling_bytes']}")
            tiles = [f.result() for f in ahead]
            ahead = reads(batches[i + 1]) if i + 1 < len(batches) else []
            used += sum(pool.map(write_tile, [out / n for n in chunk], redraw(net, tiles, device)))
            now = time.monotonic()
            if shown is None or now - shown >= PROGRESS_SECONDS or i + 1 == len(batches):
                done = sum(map(len, batches[:i + 1]))
                rate = done / (now - started)
                print(f"{len(names) - len(todo) + done}/{len(names)} tiles, {rate:.2f} tiles/s, "
                      f"{(len(todo) - done) / rate / 60:.1f} min left", flush=True)
                shown = now
    missing = [n for n in names if not present(out / n)]
    if missing:
        raise SystemExit(f"{len(missing)} tiles still missing, first {missing[0]}")
    manifest = json.loads((root / "manifest.json").read_text())
    manifest["hr_redraw"] = dict(folder="anime/hr-redraw", tiles=len(names), teacher=Path(weights).name,
                                 teacher_sha256=teacher_sha, recipe=RECIPE,
                                 bytes=sum((out / n).stat().st_size for n in names))
    write_manifest(root, manifest)
    print("complete:", json.dumps(manifest["hr_redraw"]), flush=True)
    return 0


def verify(root, weights, count, seed=0):
    entry = json.loads((root / "manifest.json").read_text()).get("hr_redraw")
    if not entry:
        print("VERIFY FAIL: no hr_redraw entry in the manifest")
        return 1
    if sha256(weights) != entry["teacher_sha256"]:
        print(f"VERIFY FAIL: teacher {weights} does not match the manifest's {entry['teacher_sha256']}")
        return 1
    hr, out = root / "anime/hr", root / entry["folder"]
    names = sorted(p.name for p in hr.iterdir() if p.suffix == ".png")
    device = device_of()
    net = load_teacher(weights, device)
    worst, differing = 0, 0
    for name in random.Random(seed).sample(names, min(count, len(names))):
        if not present(out / name):
            print(f"VERIFY FAIL: {name} missing")
            return 1
        diff = np.abs(redraw(net, [read_tile(hr / name)], device)[0].astype(np.int16) - read_tile(out / name).astype(np.int16))
        worst, differing = max(worst, int(diff.max())), differing + int((diff.max(2) > 0).sum())
    print(f"verify {'ok' if worst <= 1 else 'FAIL'}: {min(count, len(names))} tiles, {differing} pixels differ, "
          f"max difference {worst} code values")
    return 0 if worst <= 1 else 1


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--weights", type=Path)
    ap.add_argument("--verify", type=int, nargs="?", const=10)
    ap.add_argument("--seed", type=int, default=0, help="--verify's draw; another seed checks other tiles")
    a = ap.parse_args(argv)
    weights = a.weights or a.root / WEIGHTS
    if a.verify is not None:
        return verify(a.root, weights, a.verify, a.seed)
    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, lambda n, _frame: STOP.append(n))
    return generate(a.root, weights)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
