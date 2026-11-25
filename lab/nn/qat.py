"""Quantisation-aware training for the pinned trainer: the train-mode forward simulates the player's int8 execution.

Scheme (FORMAT.md, "Int8 execution"): every convolution the exporter writes, except the first, runs on an input
fake-quantised with ONE scale (`act_max / 127`); every convolution has its weights fake-quantised per output channel
(`max |w| / 127`). The first convolution keeps a float input. The formulas are rpvnn's own (`_fake_quant`,
`weight_scales`); the gradient is straight-through. The fake quantisation is computed in float32 even under AMP.

`act_max` is a buffer per convolution: exponential moving average (0.99) of the batch `max |input|`, set by the
first batch. It is not persistent, so state dicts, checkpoints and strict loading are the same as without QAT; the
export calibrates its own scales (32 tiles).

A Conv3XC (spanf3) quantises the merged 3x3 weight that export writes (`eval_conv`), rebuilt differentiably from its
training branches on every forward. Eval mode is untouched (float, the trainer's own forward).

Switched on by the network type in the config: `compact_qat` / `spanf3_qat` (same arguments as `compact` / `spanf3`),
registered in the trainer by run_trainer.py through `register()`.
"""
import torch
import torch.nn.functional as F
from torch import nn

import rpvnn
from traiNNer.archs.spanf3_arch import Conv3XC

MOMENTUM = 0.99


def _ste(x, quantised):
    return x + (quantised - x).detach()


def _weight(w):
    """Per output channel int8 fake quantisation of an OIHW weight, in float32, straight-through."""
    w = w.float()
    return _ste(w, rpvnn._fake_quant(w.detach(), rpvnn.weight_scales(w.detach())[:, None, None, None]))


class _Quantised:
    """Mixin of the two convolution classes: the `act_max` buffer and the input fake quantiser."""

    def qat_setup(self, first):
        self.qat_first = first
        self.qat_frozen = False
        self.register_buffer("act_max", torch.zeros(()), persistent=False)

    def qat_input(self, x):
        x = x.float()
        if self.qat_first:
            return x
        if not self.qat_frozen:
            peak = x.detach().abs().max().to(self.act_max)
            self.act_max.copy_(torch.where(self.act_max > 0, MOMENTUM * self.act_max + (1 - MOMENTUM) * peak, peak))
        scale = torch.where(self.act_max > 0, self.act_max / 127, torch.ones_like(self.act_max))
        return _ste(x, rpvnn._fake_quant(x.detach(), scale))


class QConv2d(_Quantised, nn.Conv2d):
    def forward(self, x):
        if not self.training:
            return super().forward(x)
        with torch.autocast(x.device.type, enabled=False):
            x, w = self.qat_input(x), _weight(self.weight)
        return self._conv_forward(x, w, self.bias)


class QConv3XC(_Quantised, Conv3XC):
    def merged(self):
        """The weight and bias of `update_params`, with the graph kept for the gradient (float32)."""
        (c1, c2, c3), sk = self.conv, self.sk
        w = F.conv2d(c1.weight.flip(2, 3).permute(1, 0, 2, 3), c2.weight, padding=2).flip(2, 3).permute(1, 0, 2, 3)
        b = (c2.weight * c1.bias.reshape(1, -1, 1, 1)).sum((1, 2, 3)) + c2.bias
        w = F.conv2d(w.flip(2, 3).permute(1, 0, 2, 3), c3.weight).flip(2, 3).permute(1, 0, 2, 3)
        b = (c3.weight * b.reshape(1, -1, 1, 1)).sum((1, 2, 3)) + c3.bias
        return w + F.pad(sk.weight, [1, 1, 1, 1]), b + sk.bias

    def forward(self, x):
        if not self.training:
            return super().forward(x)
        tf32, torch.backends.cudnn.allow_tf32 = torch.backends.cudnn.allow_tf32, False   # the merge is exact fp32
        try:
            with torch.autocast(x.device.type, enabled=False):
                w, b = self.merged()
                x, w = self.qat_input(x), _weight(w)
        finally:
            torch.backends.cudnn.allow_tf32 = tf32
        return F.conv2d(x, w, b, padding=1)


def quantised_convs(net):
    """The convolutions of `net` in graph order; a Conv3XC counts once (its inner convolutions are not listed)."""
    units, inside = [], None
    for name, module in net.named_modules():
        if inside and name.startswith(inside):
            continue
        if isinstance(module, Conv3XC):
            units.append(module)
            inside = name + "."
        elif isinstance(module, nn.Conv2d):
            units.append(module)
    return units


def enable(net):
    """Turn the convolutions of a trainer module (compact, spanf3) into their QAT form, in place."""
    for i, module in enumerate(quantised_convs(net)):
        if isinstance(module, Conv3XC):
            assert module.stride == 1 and not module.has_relu, "QAT covers the stride 1, no ReLU Conv3XC only"
            module.__class__ = QConv3XC
        else:
            assert module.__class__ is nn.Conv2d, f"unexpected convolution class {module.__class__}"
            module.__class__ = QConv2d
        module.qat_setup(first=i == 0)
    return net


def freeze(net, frozen=True):
    """Stop (or resume) the `act_max` updates of every QAT convolution."""
    for module in quantised_convs(net):
        module.qat_frozen = frozen
    return net


def register():
    """Add `compact_qat` and `spanf3_qat` to the trainer's architecture registry (call before it builds a network)."""
    from traiNNer.archs.spanf3_arch import spanf3
    from traiNNer.archs.srvgg_arch import compact
    from traiNNer.utils.registry import ARCH_REGISTRY

    for plain in (compact, spanf3):
        if plain.__name__ + "_qat" in ARCH_REGISTRY:
            continue

        def build(*args, _plain=plain, **kwargs):
            return enable(_plain(*args, **kwargs))

        build.__name__ = plain.__name__ + "_qat"
        ARCH_REGISTRY.register(build)
