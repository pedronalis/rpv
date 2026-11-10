#!/usr/bin/env python3
"""One A.3 AAC full-episode integral under the 80/20 policy (Pedro, 10/11).

Same pinned candidate, admission, guard and original checker as
rpv-native-audio-wait, but only the AAC track runs. New real-session windows are
advisory (recorded, never abort); Pedro's player, GPU loss, dark displays and Xid
still abort. Every incorrect cadence is attributed with wall time, load and
process churn. A timing failure stops; it never loops.
"""
import collections
import csv
import datetime
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import signal
import sys
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
UNIT = 'rpv-native-audio-aac-once.service'
POLICY = 'a3-80-20-single-aac-v1'


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, ROOT/'scripts'/file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


audio = load('aac_once_audio', 'native-audio-after-startup.py')
captures = load('aac_once_captures', 'phase7-captures.py')
native_wait = load('aac_once_native_wait', 'wait-native-audio-episodes.py')
ORIGINAL_ATTEMPT_COMMAND = native_wait.attempt_command
OUT = audio.OUT


def attempt_command(item, unit, result):
    assert re.fullmatch(r'rpv-native-audio-attempt-[0-9]+-[0-9a-f]{12}', unit), 'foreign attempt unit prefix'
    command = [word.replace('rpv-native-audio-wait.service', UNIT) for word in ORIGINAL_ATTEMPT_COMMAND(item, unit, result)]
    script = str(ROOT/'scripts/check-native-audio-episode.py')
    assert command.count(script) == 1
    return command[:command.index(script)] + [str(Path(__file__).resolve()), '--run', item['name'], '--result', str(result)]


def activity_sidecar(result):
    return Path(result).with_name(Path(result).stem+'-'+captures.ACTIVITY_FILE)


def system_log(result):
    return Path(result).with_name(Path(result).stem+'-system.jsonl')


def advisory_loader(base, result):
    original = base.load
    def patched(name, file):
        module = original(name, file)
        if file == 'phase3-screen-guard.py':
            captures.advisory_guard(module, activity_sidecar(result))
        return module
    base.load = patched


class Sampler(threading.Thread):
    """1 Hz load and process churn of the whole machine, for stall attribution."""
    def __init__(self, path):
        super().__init__(daemon=True)
        self.path = Path(path)
        self.done = threading.Event()

    @staticmethod
    def comm(pid):
        try:
            return (Path('/proc')/str(pid)/'comm').read_text().strip()
        except OSError:
            return '?'

    def run(self):
        previous = None
        with self.path.open('w') as log:
            while not self.done.wait(1):
                try:
                    pids = {int(name) for name in os.listdir('/proc') if name.isdigit()}
                    row = dict(time=datetime.datetime.now().astimezone().isoformat(), mono=time.monotonic(),
                               loadavg=Path('/proc/loadavg').read_text().strip(), processes=len(pids))
                    if previous is not None:
                        new = pids - previous
                        row.update(new_processes=len(new),
                                   new_by_name=collections.Counter(self.comm(pid) for pid in new).most_common(5))
                    previous = pids
                    log.write(json.dumps(row)+'\n')
                    log.flush()
                except OSError:
                    continue


def monitored(item, result, pmon):
    sampler = Sampler(system_log(result))
    sampler.start()
    try:
        return native_wait.monitored_attempt(item, result, pmon)
    finally:
        sampler.done.set()
        sampler.join(timeout=5)


def stalls(folder, hz, system_path, context=5.0):
    """Same rule as the checker: hold count outside floor/ceil of the source step."""
    folder = Path(folder)
    with (folder/'timing.csv').open() as stream:
        rows = [row for row in csv.DictReader(stream) if int(row['actual_ns']) > 0]
    runs = []
    for row in rows:
        seq, pts = int(row['seq']), int(row['source_pts_us'])
        if runs and runs[-1]['last_seq']+1 == seq and runs[-1]['pts'] == pts:
            runs[-1].update(last_seq=seq, count=runs[-1]['count']+1)
        else:
            gap = not runs or runs[-1]['last_seq']+1 != seq
            runs.append(dict(pts=pts, first_seq=seq, last_seq=seq, count=1, gap=gap, actual_ns=int(row['actual_ns'])))
    steps = sorted(b['pts']-a['pts'] for a, b in zip(runs, runs[1:]) if b['pts'] > a['pts'])
    median = steps[len(steps)//2] if steps else 0
    with (folder/'resources.jsonl').open() as stream:
        resources = [json.loads(line) for line in stream]
    anchor = resources[0]
    system = []
    if system_path is not None and Path(system_path).exists():
        with Path(system_path).open() as stream:
            system = [json.loads(line) for line in stream]
    found = []
    # The first hold precedes the first transition; the last has no successor (EOF).
    for run, following in zip(runs[1:-1], runs[2:]):
        if run['gap'] or following['gap']:
            continue
        step = following['pts']-run['pts']
        expected = step/1e6*hz
        kind = None
        # Without the source PTS list, the checker's own fallback: one frame period within 2 ms.
        if median and abs(step-median) > 2000:
            kind = 'irregular_source_step'
        elif not math.floor(expected) <= run['count'] <= math.ceil(expected):
            kind = 'hold_length'
        if kind is None:
            continue
        mono = run['actual_ns']/1e9
        wall = datetime.datetime.fromisoformat(anchor['time'])+datetime.timedelta(seconds=mono-anchor['mono'])
        found.append(dict(kind=kind, source_pts_us=run['pts'], refreshes=run['count'], expected=round(expected, 3),
                          first_seq=run['first_seq'], mono=mono, wall_time=wall.isoformat(),
                          resources=[{k: r.get(k) for k in ('time', 'loadavg', 'cpu_pressure', 'memory_pressure')}
                                     for r in resources if abs(r['mono']-mono) <= context],
                          system=[r for r in system if abs(r['mono']-mono) <= context]))
    return found


def attribute(result, outcome):
    record = dict(system=str(system_log(result)), advisory_windows=str(activity_sidecar(result)))
    try:
        record['stalls'] = stalls(outcome['folder'], outcome.get('measured_hz') or 0, system_log(result))
    except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
        record['error'] = repr(error)
    data = json.loads(Path(result).read_text())
    data['stall_attribution'] = record
    tmp = Path(result).with_suffix('.tmp')
    tmp.write_text(json.dumps(data, indent=2))
    tmp.replace(result)


def wait_once(proof, wait, max_interruptions=5):
    manifest = json.loads((OUT/'candidate/manifest.json').read_text())
    item = next(row for row in proof.validate_catalog(json.loads((OUT/'media.json').read_text())) if row['name'] == 'aac')
    cpu = load('aac_once_cpu_watch', 'cpu-proof-guard.py')
    watch = cpu.FileWatch(manifest, OUT/'candidate/manifest.json')
    state = dict(state='WAITING', candidate=manifest['sha256'], source=manifest['source'], passed=[], policy=POLICY)
    save = lambda: proof.episode.save(OUT/'wait-state.json', state)
    window, previous, interruptions = wait.ReadyWindow(), None, 0
    while True:
        for alert in (ROOT/'target/GPU-XID-STOP', Path.home()/'.local/share/hypr-isolado/run/XID-ALERT'):
            if alert.exists():
                raise RuntimeError('Xid alert: stop all GPU work')
        watch.check()
        assert json.loads((OUT/'candidate/manifest.json').read_text()) == manifest, 'candidate changed'
        allowed = False
        try:
            snapshot = proof.require_audio_gpu(manifest)
            mode = (snapshot['state'], snapshot.get('dark_window', False))
            allowed, previous = mode == previous, mode
        except proof.episode.GpuUnavailable:
            pass
        ready = window.update(allowed, time.monotonic())
        state.update(state='WAITING', episode='aac', time=datetime.datetime.now().astimezone().isoformat(),
                     reason=None if allowed else 'phase 3.8 active, isolate busy, display or GPU unavailable')
        save()
        if not ready:
            time.sleep(5)
            continue
        stamp = time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:8]
        result = OUT/f'aac-{stamp}-result.json'
        state.update(state='RUNNING', result=str(result))
        save()
        code = monitored(item, result, OUT/f'aac-{stamp}-pmon.log')
        outcome = json.loads(result.read_text()) if result.exists() else {}
        if outcome:
            assert outcome['candidate']['sha256'] == manifest['sha256']
            assert outcome['episode'] == item and outcome['baseline'] is False
        verdict = wait.attempt_verdict(code, outcome)
        if outcome.get('folder'):
            attribute(result, outcome)
        if verdict == 'passed':
            state['passed'].append(dict(episode='aac', folder=outcome['folder']))
            state.update(state='AAC_PASSED')
            save()
            return
        if verdict == 'failed':
            state.update(state='FAILED', exit=code)
            save()
            raise RuntimeError(f'AAC integral failed: {result}')
        interruptions += 1
        state.update(last_interruption=dict(time=stamp, exit=code), interruptions=interruptions)
        if interruptions > max_interruptions:
            state.update(state='GAVE_UP')
            save()
            raise RuntimeError('AAC integral interrupted too often; not looping')
        window = wait.ReadyWindow()


def run_main(argv):
    base = audio.configure()
    advisory_loader(base, Path(argv[argv.index('--result')+1]))
    sys.argv = [str(ROOT/'scripts/native-audio-after-startup.py'), *argv]
    return base.main()


def main():
    if sys.argv[1:2] == ['--run']:
        return run_main(sys.argv[2:])
    assert sys.argv[1:] == ['--wait'], 'usage: --wait | --run aac --result PATH'
    native_wait.attempt_command = attempt_command
    proof = audio.configure()
    signal.signal(signal.SIGTERM, proof.episode.stop)
    try:
        wait_once(proof, native_wait.wait)
    except BaseException as error:
        path = OUT/'wait-state.json'
        state = json.loads(path.read_text()) if path.exists() else {}
        if state.get('state') not in ('FAILED', 'GAVE_UP'):
            state.update(state='INTERRUPTED' if isinstance(error, KeyboardInterrupt) else 'ERROR')
        state.update(error=repr(error))
        proof.episode.save(path, state)
        raise
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
