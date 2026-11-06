#!/usr/bin/env python3
"""Exercise real planar presentation in an already-running isolated compositor."""
import datetime
import math
import os
from pathlib import Path
import re
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / 'target'


def run(*args):
    return subprocess.run(args, cwd=ROOT, text=True, capture_output=True, check=True)


def kernel(start):
    lines = run('journalctl', '-k', '--since', start).stdout.splitlines()
    xid = [line for line in lines if 'xid' in line.lower()]
    if xid:
        raise SystemExit('Xid: stop all task GPU work immediately: ' + '\n'.join(xid))


for codec, mode in [('h264', 'auto'), ('h264', 'no'), ('hevc', 'auto'), ('av1', 'auto')]:
    name = f'2.5-{codec}-{mode}'
    source = ROOT / 'test-data' / f'{codec}.mkv'
    dump = TARGET / f'{name}.bgra'
    dump.unlink(missing_ok=True)
    state = TARGET / 'planar-state' / name
    state.mkdir(parents=True, exist_ok=True)
    start = datetime.datetime.now().astimezone().isoformat(timespec='seconds')
    kernel(start)
    run('hypr-isolado', 'run', name, '--', 'sh', '-c', 'ulimit -c 0; exec "$@"', 'rpv-test', 'env', 'RPV_TEST_AUDIO_CLOCK=1',
        f'XDG_STATE_HOME={state}', 'RPV_VKVIDEO_VALIDATION=1',
        'VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation',
        f'VK_LAYER_PATH={TARGET}/vulkan-validation/usr/share/vulkan/explicit_layer.d',
        f'LD_LIBRARY_PATH={TARGET}/vulkan-validation/usr/lib64',
        'nice', '-n', '10', str(TARGET / 'release/rpv'), str(source),
        f'--hwdec={mode}', '--dump-frame', str(dump), '--duration', '8')
    deadline = time.monotonic() + 15
    while not dump.exists() and time.monotonic() < deadline:
        kernel(start)
        time.sleep(.1)
    assert dump.exists(), run('hypr-isolado', 'logs', name).stdout
    run('hypr-isolado', 'key', '-k', 'space')
    run('hypr-isolado', 'shot', name, 'rpv')
    run('hypr-isolado', 'key', '-k', 'q')
    run('hypr-isolado', 'wait-gone', 'rpv', '10')
    log = run('hypr-isolado', 'logs', name).stdout
    (TARGET / f'{name}.log').write_text(log)
    kernel(start)
    uploaded = int(re.search(r'video uploaded_bytes=(\d+)', log)[1])
    assert 'Vulkan validation error' not in log, log
    if codec == 'h264' and mode == 'auto':
        assert 'decoder=Vulkan' in log and uploaded == 0, log
    elif mode == 'no':
        assert uploaded > 0, log
    oracle = subprocess.run(['nice', '-n', '10', 'ffmpeg', '-v', 'error', '-threads', '4',
        '-i', str(source), '-frames:v', '1', '-threads', '4', '-vf',
        'scale=flags=neighbor,format=bgra', '-f', 'rawvideo', '-'],
        cwd=ROOT, check=True, capture_output=True).stdout
    actual = dump.read_bytes()
    assert len(actual) == len(oracle), (name, len(actual), len(oracle))
    mse = sum((a-b)**2 for i, (a, b) in enumerate(zip(actual, oracle)) if i % 4 != 3) / (len(actual)*.75)
    psnr = 10*math.log10(255**2/mse) if mse else math.inf
    print(f'{name}: {psnr:.3f} dB; uploaded_bytes={uploaded}', flush=True)
    assert psnr >= 45, (name, psnr)
