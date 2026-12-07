"""Test vectors of the RIFE bundle for the engine (lab/nn/FORMAT.md, "RIFE bundle"), written by rife_ref.py on the CPU.

    rife_vectors.py write <bundle> <out_dir>    # restores the pairs (CPU), runs the reference, stores everything
    rife_vectors.py check <bundle> <out_dir>    # re-runs the reference from the stored inputs, bit-exact

Determinism: CPU only, torch.set_num_threads(4), torch.use_deterministic_algorithms(True), float32 everywhere except
the integer accumulation of the int8 convolutions (float64, exact). `check` must run with the same settings.
Files: raw little-endian, C order (channels, rows, columns); `index.json` lists each tensor with dtype and shape.
"""
import hashlib
import json
import sys
from pathlib import Path

import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import rife_ref as R  # noqa: E402
import rpvnn  # noqa: E402

FULL = [("estandarte", 86), ("falcao", 37), ("quarto", 48)]
# small cases: (name, clip, pair, x, y, w, h) crops of the restored pairs (motion inside the crop)
SMALL = [("falcao-crop", "falcao", 37, 1280, 600, 256, 192), ("estandarte-caption", "estandarte", 86, 1384, 816, 256, 192),
         ("quarto-crop", "quarto", 48, 832, 448, 192, 128)]


def setup():
    torch.set_num_threads(4)
    torch.use_deterministic_algorithms(True)


def tensors(res, small):
    """name -> (tensor, dtype, what) of one chain run."""
    out = {"input0_ycc": (res["ycc"][0], "f32", "restored picture k, Y'CbCr coded / 255, unclamped (W x H)"),
           "input1_ycc": (res["ycc"][1], "f32", "restored picture k+1"),
           "rgb0": (res["rgb"][0], "f32", "colour pass output, RGB 0-1, padded size, the last row / column repeated outside"),
           "rgb1": (res["rgb"][1], "f32", "colour pass output of picture k+1"),
           "head0_k2": (res["head"][0], "f32", "head.rpvnn output on rgb0 (k2 form, 16 x (ph/2+1) x (pw/2+1))"),
           "head1_k2": (res["head"][1], "f32", "head.rpvnn output on rgb1")}
    for i in range(5):
        out[f"block{i}_codes"] = (res["codes"][i], "i8", f"block {i} input pass output: int8 codes, manifest channel order")
        out[f"block{i}_k2"] = (res["blocks"][i], "f32", f"block{i}.rpvnn output (k2 form, 208 channels)")
        if small:
            out[f"block{i}_tmp"] = (res["tmps"][i], "f32", f"block {i} output decoded to its grid (13 channels)")
    if small:
        out["feat0"] = (R.decode_head(res["head"][0]), "f32", "head0_k2 decoded to full size (4 channels)")
        out["feat1"] = (R.decode_head(res["head"][1]), "f32", "head1_k2 decoded")
    out["fit"] = (res["fit"], "f32", "fit pass output (16 x ph/8 x pw/8)")
    out["hold"] = (res["hold"], "f32", "hold pass output (2 x ph/32 x pw/32)")
    out["final_rgb"] = (res["final_rgb"], "f32", "final pass before the conversion back (RGB, W x H, flow-gated guard on)")
    out["final_ycc"] = (res["final"], "f32", "final pass output, Y'CbCr coded / 255 (W x H)")
    return out


def chain(bun, y0, y1):
    res = R.run(bun, y0, y1)
    res["ycc"] = [y0, y1]
    return res


def save(d, name, t, dt):
    a = t.detach().cpu().numpy()
    a = a.astype("<f4") if dt == "f32" else a.astype(np.int8)
    (d / name).write_bytes(a.tobytes())
    return list(a.shape), hashlib.sha256(a.tobytes()).hexdigest()


def load(d, e):
    a = np.fromfile(d / e["file"], "<f4" if e["dtype"] == "f32" else np.int8).reshape(e["shape"])
    return torch.from_numpy(a.astype(np.float32))


def write(bdir, out):
    setup()
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    bun = R.Bundle(bdir)
    L = R._lab()
    L.dev = torch.device("cpu")  # q8lib defaults to the GPU
    model = rpvnn.read(R.RESTORE)
    index = {"bundle_manifest_sha256": hashlib.sha256((Path(bdir) / "rife426.json").read_bytes()).hexdigest(),
             "device": "cpu", "torch": torch.__version__, "threads": 4, "deterministic": True, "cases": []}
    pairs = {}
    with torch.inference_mode():
        for c, k in sorted(set([(c, k) for c, k in FULL] + [(c, k) for _, c, k, *_ in SMALL])):
            fr, W, H = L.decode(c)
            pairs[(c, k)] = [R.restored(model, L, fr[k + j], W, H).cpu() for j in range(2)]
            del fr
        cases = [(f"{c}-full", c, k, None) for c, k in FULL] + [(n, c, k, (x, y, w, h)) for n, c, k, x, y, w, h in SMALL]
        for name, c, k, crop in cases:
            y0, y1 = pairs[(c, k)]
            if crop:
                x, y, w, h = crop
                y0, y1 = y0[:, y:y + h, x:x + w].contiguous(), y1[:, y:y + h, x:x + w].contiguous()
            res = chain(bun, y0, y1)
            d = out / name
            d.mkdir(exist_ok=True)
            ent = {"name": name, "clip": c, "pair": k, "crop": crop, "size": list(y0.shape[-2:]), "tensors": []}
            for tn, (t, dt, what) in tensors(res, crop is not None).items():
                shape, sha = save(d, tn + (".f32" if dt == "f32" else ".i8"), t, dt)
                ent["tensors"].append({"name": tn, "file": f"{name}/{tn}.{'f32' if dt == 'f32' else 'i8'}", "dtype": dt,
                                       "shape": shape, "sha256": sha, "what": what})
            index["cases"].append(ent)
            print(name, "written", flush=True)
            (out / "index.json").write_text(json.dumps(index, indent=1))
    files = sorted(p for p in out.rglob("*") if p.is_file() and p.name != "sha256.txt")
    (out / "sha256.txt").write_text("".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.relative_to(out)}\n"
                                            for p in files))


def check(bdir, out):
    setup()
    out = Path(out)
    bun = R.Bundle(bdir)
    index = json.loads((out / "index.json").read_text())
    worst = []
    with torch.inference_mode():
        for ent in index["cases"]:
            got = {e["name"]: e for e in ent["tensors"]}
            res = chain(bun, load(out, got["input0_ycc"]), load(out, got["input1_ycc"]))
            bad = []
            for tn, (t, dt, _) in tensors(res, ent["crop"] is not None).items():
                want = load(out, got[tn])
                t = t.detach().cpu().float()
                if not torch.equal(t, want):
                    bad.append(f"{tn} max {float((t - want).abs().max()):.3e} ({int((t != want).sum())} values)")
            print(ent["name"], "exact" if not bad else "DIFFERS: " + "; ".join(bad), flush=True)
            worst += bad
    return worst


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("write", "check"):
        raise SystemExit(__doc__)
    if sys.argv[1] == "write":
        write(sys.argv[2], sys.argv[3])
    else:
        raise SystemExit(1 if check(sys.argv[2], sys.argv[3]) else 0)
