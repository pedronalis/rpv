"""Launch the pinned trainer with the lab's limits. Only phase9-lab.py starts this."""
import os
import runpy
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TRAINER = HERE / "trainer"
GPU_MEMORY_CAP = 6 * 1024 ** 3  # the desktop session holds about 4 of the 12 GB

# Nothing leaves this machine.
for key, value in {"WANDB_MODE": "disabled", "WANDB_DISABLED": "true", "HF_HUB_OFFLINE": "1",
                   "DO_NOT_TRACK": "1", "TRANSFORMERS_OFFLINE": "1"}.items():
    os.environ[key] = value

import torch  # noqa: E402

if torch.cuda.is_available():
    total = torch.cuda.get_device_properties(0).total_memory
    torch.cuda.set_per_process_memory_fraction(min(1.0, GPU_MEMORY_CAP / total))
os.chdir(TRAINER)
sys.path.insert(0, str(TRAINER))
# The pinned commit demands torch>=2.11; the lab runs 2.10 (brief). Skip only that version gate.
from traiNNer.check import check_dependencies as _gate  # noqa: E402

_gate.check_dependencies = lambda: None
import qat  # noqa: E402

qat.register()   # network types compact_qat and spanf3_qat: training with the int8 simulation
import ycc_loss  # noqa: E402

ycc_loss.register()   # loss type yccperceptualanimeloss: the anime perceptual loss on RGB
sys.argv = [str(TRAINER / "train.py"), *sys.argv[1:]]
runpy.run_path(str(TRAINER / "train.py"), run_name="__main__")
