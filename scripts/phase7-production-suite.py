#!/usr/bin/env python3
"""Serial, resumable production-image oracles under the global GPU guardian."""
import datetime
import hashlib
import fcntl
import importlib.util
import json
import math
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
CASES = [('tiny', 512, 1), *[(f'matrix:{i}', 258464 if i < 4 else 64616, 20 if i < 4 else 5) for i in range(5)],
         ('native', 392160, 4), ('sampling', 888960, 10), ('locations', 588240, 6), ('overlay', 254736, 6), ('letterbox', 101920, 4), ('peak', 8523, 3),
         ('history', 308856, 12), ('deband', 76440, 3), ('targets', 917280, 36), ('4k', 7752, 3)]


def digest(path):
    value = hashlib.sha256()
    with Path(path).open('rb') as file:
        for block in iter(lambda: file.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def verify(manifest):
    assert manifest['files'] and manifest['binary'] in manifest['files']
    for path, expected in manifest['files'].items():
        assert digest(path) == expected, 'pinned offscreen input changed: ' + path


def validate_report(mode, report):
    _, minimum, count = next(row for row in CASES if row[0] == mode)
    assert report['mode'] == mode and type(report['equal']) is int and report['equal'] == minimum
    assert type(report['different']) is int and report['different'] == 0
    rows = report['frames' if mode == 'history' else 'cases']
    assert len(rows) == count and [r['frame' if mode == 'history' else 'case'] for r in rows] == list(range(count))
    for row in rows:
        assert 0 < row['production_bytes'] <= 256 * 1024 * 1024
        assert 0 < row['oracle_bytes'] and row['production_bytes'] + row['oracle_bytes'] <= 256 * 1024 * 1024
        assert len(row['stage_ns']) == 7
        assert all(type(n) in (int, float) and math.isfinite(n) and n >= 0 for n in row['stage_ns'])
        assert sum(row['stage_ns']) > 0
    if mode != 'history':
        assert all(type(report[k]) in (int, float) and math.isfinite(report[k]) for k in ('max_relative', 'max_lsb', 'max_abs_nits'))
        assert report['max_relative'] <= 1e-4 and report['max_lsb'] <= 1.0
        assert all(row['different'] == 0 for row in rows)


def attempt_verdict(code, log):
    # Validation remains a measured failure if DPMS/another guard then yields.
    if any(token in log for token in ('VUID-', 'Validation Error', 'Vulkan validation error')):
        return 'failed'
    return 'retry' if code == 75 else ('passed' if code == 0 else 'failed')


def save(path, state):
    state['time'] = datetime.datetime.now().astimezone().isoformat()
    temporary = path.with_suffix('.tmp')
    temporary.write_text(json.dumps(state, indent=2) + '\n')
    temporary.replace(path)


def admission():
    spec=importlib.util.spec_from_file_location('offscreen_guard',ROOT/'scripts/phase7-offscreen-guard.py')
    guard=importlib.util.module_from_spec(spec);spec.loader.exec_module(guard)
    with guard.LOCK.open('a+') as lock:
        try:fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError:return 'global GPU lock held'
        try:guard.require_available()
        except guard.phase3.GpuUnavailable as error:return str(error)
    return None


def pause(cancelled):
    for _ in range(20):
        if cancelled():break
        time.sleep(.25)


def run(manifest_path):
    manifest_path = Path(manifest_path).resolve()
    manifest = json.loads(manifest_path.read_text())
    folder = manifest_path.parent / 'proofs'
    folder.mkdir(exist_ok=True)
    state_path = folder / 'state.json'
    state = dict(state='WAITING', candidate=manifest['files'][manifest['binary']], passed=[])
    cancelled = False
    child = None
    def cancel(*_):
        nonlocal cancelled
        cancelled = True
        if child is not None and child.poll() is None:
            child.terminate()  # The guardian reaps its own GPU scope before releasing the lock.
    old_handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    try:
        for mode, _, _ in CASES:
            while True:
                for alert in (ROOT / 'target/GPU-XID-STOP', Path.home() / '.local/share/hypr-isolado/run/XID-ALERT'):
                    if alert.exists():
                        state.update(state='XID_STOP', error=alert.read_text())
                        save(state_path, state)
                        return 1
                verify(manifest)
                if cancelled:
                    state.update(state='INTERRUPTED')
                    save(state_path, state)
                    return 143
                reason=admission()
                if reason is not None:
                    state.update(state='WAITING',mode=mode,reason=reason)
                    save(state_path,state);pause(lambda:cancelled);continue
                attempt = folder / (mode.replace(':', '-') + '-' + uuid.uuid4().hex[:12])
                attempt.mkdir()
                result = attempt / 'result.json'
                state.update(state='WAITING_OR_RUNNING', mode=mode, attempt=str(attempt))
                save(state_path, state)
                with (attempt / 'log.txt').open('w') as log:
                    child = subprocess.Popen([sys.executable, str(ROOT / 'scripts/phase7-offscreen-guard.py'), '--', manifest['binary'], mode, str(result)], cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
                    while child.poll() is None:
                        if cancelled:
                            child.terminate()  # Deliver a signal deferred through Popen registration.
                        save(state_path, state)
                        time.sleep(.25)
                    code = child.returncode
                    child = None
                verify(manifest)
                text = (attempt / 'log.txt').read_text()
                verdict = attempt_verdict(code, text)
                if cancelled and attempt_verdict(0, text) != 'failed':
                    continue
                if verdict == 'failed':
                    state.update(state='FAILED', exit_code=code or 1, log=str(attempt / 'log.txt'))
                    save(state_path, state)
                    return code if code not in (0,75) else 1
                if verdict == 'retry':
                    state.update(state='WAITING', reason='GPU guardian yielded; attempt preserved')
                    save(state_path, state)
                    pause(lambda:cancelled)
                    continue
                report = json.loads(result.read_text())
                validate_report(mode, report)
                state['passed'].append(dict(mode=mode, result=str(result), sha256=digest(result), equal=report['equal']))
                save(state_path, state)
                break
        state.update(state='PASSED', equal=sum(row['equal'] for row in state['passed']), different=0)
        save(state_path, state)
        return 0
    except Exception as error:
        state.update(state='ERROR', error=repr(error))
        save(state_path, state)
        raise
    finally:
        if child is not None and child.poll() is None:
            child.terminate()
            child.wait(timeout=70)
        for sig, handler in old_handlers.items():
            signal.signal(sig, handler)


if __name__ == '__main__':
    raise SystemExit(run(sys.argv[1]))
