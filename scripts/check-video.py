#!/usr/bin/env python3
"""Compare the actual compute output to FFmpeg's independent RGB conversion."""
import math
from pathlib import Path
import subprocess
import time

root = Path(__file__).resolve().parents[1]

def run(*args):
    return subprocess.run(args, cwd=root, check=True, capture_output=True)

for name in ['h264', 'hevc', 'av1']:
    source = root / 'test-data' / f'{name}.mkv'
    dump = root / 'target' / f'{name}.bgra'
    dump.unlink(missing_ok=True)
    run('hypr-isolado', 'run', 'video', '--', str(root/'target/debug/rpv'), str(source), '--dump-frame', str(dump), '--duration', '8')
    deadline = time.monotonic()+15
    while not dump.exists() and time.monotonic() < deadline:
        time.sleep(.1)
    assert dump.exists(), name
    run('hypr-isolado', 'shot', f'1.3-{name}', 'rpv')
    oracle = run('nice', '-n', '10', 'ffmpeg', '-v', 'error', '-threads', '4', '-i', str(source), '-frames:v', '1', '-vf', 'scale=flags=neighbor,format=bgra', '-f', 'rawvideo', '-').stdout
    actual = dump.read_bytes()
    assert len(actual) == len(oracle)
    mse = sum((a-b)**2 for i, (a,b) in enumerate(zip(actual, oracle)) if i%4 != 3)/(len(actual)*.75)
    psnr = 10*math.log10(255**2/mse) if mse else math.inf
    print(f'{name}: {psnr:.3f} dB', flush=True)
    run('hypr-isolado', 'key', '-k', 'q')
    time.sleep(.3)
    assert psnr >= 45, (name, psnr)
