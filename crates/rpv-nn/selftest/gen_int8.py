"""Regenerates the int8 self-test vector (model_int8.rpvnn, input_int8.f32, output_int8.f32) from the lab's
reference: python3 crates/rpv-nn/selftest/gen_int8.py. Convolution shapes are the ones the packed variants cover
(16->16 k3, 16->3 k3); it exercises a fused ReLU, packing passes, float-only and packed-only results."""
import sys
from pathlib import Path

import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "lab" / "nn"))
import rpvnn  # noqa: E402

rng = np.random.default_rng(20261115)


def conv(i, o, cin, cout, k):
    return {"op": "Conv2d", "in": [i], "out": o, "cin": cin, "cout": cout, "k": k, "stride": 1, "pad": k // 2,
            "dilation": 1, "groups": 1, "weight": o + ".w", "bias": o + ".b"}


ops = [conv("input", "c1", 3, 16, 3), {"op": "Act", "in": ["c1"], "out": "r1", "kind": "relu"},
       conv("r1", "c2", 16, 16, 3), {"op": "Act", "in": ["c2"], "out": "r2", "kind": "relu"},
       conv("r2", "c3", 16, 16, 3), {"op": "Add", "in": ["c3", "r1"], "out": "s"},
       conv("s", "c4", 16, 3, 3), {"op": "Add", "in": ["c4", "input"], "out": "output"}]
tensors = {}
for name, cin, cout in (("c1", 3, 16), ("c2", 16, 16), ("c3", 16, 16), ("c4", 16, 3)):
    tensors[name + ".w"] = (rng.standard_normal((cout, cin, 3, 3)) * 0.4).astype(np.float32)
    tensors[name + ".b"] = (rng.standard_normal(cout) * 0.2).astype(np.float32)
args = (ops, tensors, ["input"], ["output"], 1, "0" * 64)
x = torch.from_numpy(rng.random((1, 3, 7, 5), dtype=np.float32))
record = {}
rpvnn.run(rpvnn.parse(rpvnn.pack(*args)), x, record=record)
scales = rpvnn.int8_scales(rpvnn.parse(rpvnn.pack(*args)), record)
data = rpvnn.pack(*args, int8=scales)
model = rpvnn.parse(data)
out = rpvnn.run(model, x, act_scales=model.header["int8"])
(HERE / "model_int8.rpvnn").write_bytes(data)
x.numpy().astype("<f4").tofile(HERE / "input_int8.f32")
out.numpy().astype("<f4").tofile(HERE / "output_int8.f32")
print(scales, out.shape)
