#!/usr/bin/env python3
"""Run one identified candidate through all three episode proofs, stopping on any failure."""
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def main():
    media = json.loads((ROOT / 'target/phase3-8/media.json').read_text())
    for episode in media:
        for mode in ('baseline', 'full'):
            print(f"Starting {episode['name']} {mode}", flush=True)
            # The episode entry point creates its single 100-ms DPMS guard.
            # Do not nest it inside another process-group guard.
            command = [sys.executable, str(ROOT / 'scripts/check-phase3-episode.py'), episode['name']]
            if mode == 'baseline':
                command.append('--baseline')
            subprocess.run(command, cwd=ROOT, check=True)
    print('All three full episodes and no-subtitle baselines passed.', flush=True)


if __name__ == '__main__':
    main()
