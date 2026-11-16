"""Forward FLOPs of the pilot networks for one training crop (CPU, batch 1). Prints JSON."""
import json
import sys
from pathlib import Path

import torch
from torch.utils.flop_counter import FlopCounterMode

sys.path.insert(0, str(Path(__file__).resolve().parent / "trainer"))
from traiNNer.archs.spanf3_arch import spanf3  # noqa: E402
from traiNNer.archs.srvgg_arch import compact  # noqa: E402

MODELS = {
    "A": (lambda: spanf3(scale=2, feature_channels=48, num_blocks=5, unshuffle_mod=True), 96),
    "E": (lambda: spanf3(scale=2, feature_channels=40, num_blocks=5, unshuffle_mod=True), 96),
    "D": (lambda: compact(scale=2, num_feat=32, num_conv=8), 96),
    "B": (lambda: spanf3(scale=1, feature_channels=32, num_blocks=4, unshuffle_mod=True), 192),
    "C": (lambda: compact(scale=1, num_feat=16, num_conv=6), 192),
    "F": (lambda: compact(scale=1, num_feat=24, num_conv=6), 192),
    "G": (lambda: compact(scale=1, num_feat=16, num_conv=12), 192),
    "H": (lambda: spanf3(scale=2, feature_channels=32, num_blocks=5, unshuffle_mod=True), 96),
}
torch.set_num_threads(1)
out = {}
for name, (build, lq) in MODELS.items():
    net = build().eval()
    with FlopCounterMode(display=False) as counter, torch.no_grad():
        net(torch.rand(1, 3, lq, lq))
    out[name] = counter.get_total_flops()
print(json.dumps(out))
