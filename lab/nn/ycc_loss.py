"""The trainer's anime perceptual loss for the lab's tiles.

The tiles are PNGs holding coded Y'CbCr (R = Y', G = Cb, B = Cr), and the network works on them as they are. The
feature network of `perceptualanimeloss` (a ResNet50 trained on RGB drawings) expects RGB, so this loss converts both
sides first: BT.709 limited range, the same matrix as eval.ycc_to_rgb, without the clip (the gradient stays linear).

Config type `yccperceptualanimeloss`, same arguments as `perceptualanimeloss`; registered by run_trainer.py through
`register()`. The feature network's weights exist only in training.
"""
import torch


def ycc_to_rgb(x):
    """(N, 3, H, W) coded Y'CbCr / 255 -> RGB, BT.709 limited range, not clipped."""
    x = x.float()
    y = (x[:, 0:1] - 16 / 255) * (255 / 219)
    cb, cr = (x[:, 1:2] - 128 / 255) * (255 / 224), (x[:, 2:3] - 128 / 255) * (255 / 224)
    return torch.cat([y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb], 1)


def register():
    """Add `yccperceptualanimeloss` to the trainer's loss registry (call before it builds the losses)."""
    from traiNNer.losses.perceptual_anime_loss import PerceptualAnimeLoss
    from traiNNer.utils.registry import LOSS_REGISTRY

    if "yccperceptualanimeloss" in LOSS_REGISTRY:
        return

    class YccPerceptualAnimeLoss(PerceptualAnimeLoss):
        def forward(self, gen, gt):
            return super().forward(ycc_to_rgb(gen), ycc_to_rgb(gt))

    LOSS_REGISTRY.register(YccPerceptualAnimeLoss)
