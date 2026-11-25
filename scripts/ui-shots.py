#!/usr/bin/env python3
"""Interface captures: each `--ui-test` screen at each window size and language, taken in the
isolated Hyprland (the engine dump holds only the video, not the interface).

    python3 scripts/ui-shots.py --player target/.../rpv --out target/interface/shots \
        --sizes 2560x1440,1080x1920 --screens info,barra --langs pt,ja

Writes `<out>/<screen>-<lang>-<WxH>.png`. Waits while Pedro's own player runs, stops on an Xid
latch, and starts each size only with the GPU under 25 % busy.
"""
import argparse
import subprocess
import sys
import time
from pathlib import Path

HI = 'hypr-isolado'
EPISODE = '/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv'
SIZES = '640x360,1280x720,1280x1440,1080x1920,1920x1080,2560x1440,3440x1440'
LATCHES = [Path(__file__).resolve().parents[1] / 'target/GPU-XID-STOP',
           Path.home() / '.local/share/hypr-isolado/run/XID-ALERT']


def hi(*args, check=True):
    return subprocess.run([HI, *args], check=check, capture_output=True, text=True)


def pedro_watching():
    # The installed player and the test launchers run from ~/.local; proofs run elsewhere.
    found = subprocess.run(['pgrep', '-a', 'rpv'], capture_output=True, text=True).stdout
    programs = [Path(line.split(' ')[1]) for line in found.splitlines() if ' ' in line]
    return any(p.name == 'rpv' and Path.home() / '.local' in p.parents for p in programs)


def gpu_busy():
    out = subprocess.run(['nvidia-smi', '--query-gpu=utilization.gpu', '--format=csv,noheader,nounits'],
                         capture_output=True, text=True).stdout.strip()
    return int(out.splitlines()[0]) if out else 0


def wait_turn():
    while True:
        for latch in LATCHES:
            if latch.exists():
                sys.exit(f'Xid latch {latch}: stop and tell Pedro')
        if not pedro_watching() and gpu_busy() < 25:
            return
        time.sleep(30)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--player', required=True, type=Path)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--file', default=EPISODE)
    parser.add_argument('--sizes', default=SIZES)
    parser.add_argument('--screens', default='info')
    parser.add_argument('--langs', default='pt')
    parser.add_argument('--settle', type=float, default=4.0, help='seconds from window to capture')
    args = parser.parse_args()
    player = args.player.resolve()
    assert player != Path.home() / '.local/bin/rpv', "never capture Pedro's installed binary in place"
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    failed = []
    for size in args.sizes.split(','):
        wait_turn()
        hi('up', size, '--out', str(out))
        try:
            for screen in args.screens.split(','):
                for lang in args.langs.split(','):
                    name = f'{screen}-{lang}-{size}'
                    hi('run', name, '--', str(player), args.file, '--ui-test', screen, '--ui-lang', lang)
                    if hi('wait', 'rpv', '20', check=False).returncode != 0:
                        failed.append(name)
                        print(hi('logs', name, check=False).stdout[-2000:], file=sys.stderr)
                        continue
                    time.sleep(args.settle)
                    hi('shot', name)
                    hi('key', '-k', 'q')
                    hi('wait-gone', 'rpv', '15', check=False)
                    log = hi('logs', name, check=False).stdout
                    (out / f'{name}.log').write_text(log)
                    if 'interface:' in log:
                        failed.append(name)
                    print(out / f'{name}.png', flush=True)
        finally:
            hi('down', check=False)
    if failed:
        sys.exit('failed: ' + ', '.join(failed))


if __name__ == '__main__':
    main()
