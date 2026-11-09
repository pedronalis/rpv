#!/usr/bin/env python3
"""Wait for a usable display window; retry guard interruptions, never timing failures."""
import datetime
import importlib.util
import json
import os
import signal
import uuid
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('episode', ROOT / 'scripts/check-phase3-episode.py')
episode = importlib.util.module_from_spec(spec)
spec.loader.exec_module(episode)
policy_spec=importlib.util.spec_from_file_location('integral_lineage',ROOT/'scripts/phase3-integral-lineage.py')
policy=importlib.util.module_from_spec(policy_spec);policy_spec.loader.exec_module(policy)
activity_spec=importlib.util.spec_from_file_location('wait_real_session_activity',ROOT/'scripts/real-session-activity.py')
activity=importlib.util.module_from_spec(activity_spec);activity_spec.loader.exec_module(activity)

class ReadyWindow:
    def __init__(self):
        self.since = None
        self.last = None

    def update(self, allowed, now):
        if self.last is not None and not 0 <= now - self.last <= 10:
            self.since = None
        self.last = now
        if not allowed:
            self.since = None
        elif self.since is None:
            self.since = now
        return allowed and self.since is not None and now - self.since >= 120


def attempt_verdict(code, outcome):
    if activity.interrupted(outcome):
        return 'retry'
    # A guard interruption during cleanup cannot erase a recorded timing failure.
    if outcome.get('state') in ('FAILED', 'ERROR') or outcome.get('checker_exit', 0) != 0:
        return 'failed'
    if code == 75 or outcome.get('state') == 'INTERRUPTED':
        return 'retry'
    if code == 0 and outcome.get('state') == 'PASSED':
        return 'passed'
    return 'failed'


def run_attempt(command, result_path):
    # A process group is insufficient: the guard and isolate create new sessions.
    unit = 'rpv-phase3-attempt-' + str(os.getpid()) + '-' + uuid.uuid4().hex[:12]
    launch = ['systemd-run', '--user', '--wait', '--pipe', '--collect', '--unit=' + unit,
              '--working-directory=' + str(ROOT), '-p', 'KillMode=control-group',
              '-p', 'MemoryMax=8G', '-p', 'MemorySwapMax=0', '-p', 'LimitMEMLOCK=4G',
              '-p', 'LimitRTPRIO=70', '-p', 'LimitNICE=39', '-p', 'RuntimeMaxSec=3600',
              '--setenv=PATH=' + os.environ['PATH'], '--setenv=PYTHONDONTWRITEBYTECODE=1']
    for line in Path('/proc/self/cgroup').read_text().splitlines():
        parent = line.rsplit('/', 1)[-1]
        if parent.startswith('rpv-phase3-8-wait') and parent.endswith('.service'):
            launch += ['-p', 'BindsTo=' + parent, '-p', 'After=' + parent]
    cancelled = False
    def cancel(*_):
        nonlocal cancelled
        cancelled = True
    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    child = None
    def stop_unit():
        subprocess.run(['systemctl', '--user', 'stop', unit],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
    try:
        child = subprocess.Popen(launch + command, cwd=ROOT)
        while child.poll() is None:
            if cancelled:
                # Repeat through registration: an early signal may precede StartTransientUnit.
                stop_unit()
            time.sleep(.05)
        if cancelled:
            raise KeyboardInterrupt
        return child.returncode
    finally:
        try:
            if child is not None:
                stop_unit()
                child.wait(timeout=30)
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig, handler)


def resume_passed(previous, candidate, catalog, ledger=None):
    if previous.get('candidate') != candidate:
        if ledger is None:
            return []
        assert previous.get('candidate') == policy.ORIGINAL, 'unexpected prior candidate'
        policy.validate_ledger(ledger, candidate)
        assert previous.get('passed') == [{k: row[k] for k in ('episode','mode','folder')} for row in ledger['receipts']], 'prior passes differ from preserved ledger'
    passed = previous.get('passed', [])
    for row in passed:
        expected = next((item for item in catalog if item['name'] == row['episode']), None)
        assert expected is not None and row['mode'] in ('baseline', 'full'), 'invalid accepted episode/mode'
        outcome = json.loads((Path(row['folder']) / 'outcome.json').read_text())
        assert (attempt_verdict(0, outcome) == 'passed'
                and outcome['episode'] == expected
                and outcome['baseline'] == (row['mode'] == 'baseline')
                and outcome['folder'] == row['folder']), 'invalid accepted receipt'
        if ledger is None:
            assert outcome['candidate']['sha256'] == candidate, 'candidate changed'
        else:
            policy.validate(row, outcome, candidate, ledger)
    assert len({(row['episode'],row['mode']) for row in passed}) == len(passed), 'duplicate accepted receipt'
    return passed


def resume_queue(previous, candidate, environment, catalog, manifest=None):
    if environment.get('RPV_PHASE3_RESUME') != '1':
        return []
    receipt = json.loads(Path(environment['RPV_PHASE3_RESUME_RECEIPT']).read_text())
    assert (receipt['state'] == 'PASSED' and receipt['checker_exit'] == 0
            and receipt['candidate']['sha256'] == candidate
            and receipt['episode'] == next((item for item in catalog if item['name'] == 'guin14'), None)
            and receipt['baseline'] is True
            and 0 <= receipt['first_pts_us'] < 200_000 and receipt['last_pts_us'] >= 119_750_000
            and receipt['elapsed_seconds'] >= 117), 'Guin14 resume barrier did not pass'
    ledger=policy.load(manifest) if manifest is not None else None
    return resume_passed(previous, candidate, catalog, ledger)


def main():
    output = ROOT / 'target/phase3-8'
    manifest = json.loads((output / 'candidate/manifest.json').read_text())
    spec = importlib.util.spec_from_file_location('wait_cpu_watch', ROOT/'scripts/cpu-proof-guard.py')
    cpu = importlib.util.module_from_spec(spec); spec.loader.exec_module(cpu)
    watch = cpu.FileWatch(manifest, output/'candidate/manifest.json')
    prior_path = output / 'wait-state.json'
    prior = json.loads(prior_path.read_text()) if prior_path.exists() else {}
    media = json.loads((output / 'media.json').read_text())
    state = {'state': 'WAITING', 'candidate': manifest['sha256'], 'source': manifest['source'], 'passed': resume_queue(prior, manifest['sha256'], os.environ, media, manifest)}
    for item in media:
        for mode in ('baseline', 'full'):
            if any(row['episode']==item['name'] and row['mode']==mode for row in state['passed']):
                continue
            window = ReadyWindow()
            while True:
                for alert in [ROOT/'target/GPU-XID-STOP',Path.home()/'.local/share/hypr-isolado/run/XID-ALERT']:
                    if alert.exists(): raise RuntimeError('Xid alert: stop all GPU work')
                assert json.loads((output/'candidate/manifest.json').read_text()) == manifest, 'candidate changed while waiting'
                watch.check()
                snapshot = episode.availability_state()
                busy = subprocess.run(['pgrep','-x','bb-probe'],stdout=subprocess.DEVNULL).returncode == 0
                allowed = (episode.gpu_allowed(snapshot,datetime.datetime.now().astimezone())
                           and not busy and not episode.isolated_busy())
                ready = window.update(allowed,time.monotonic())
                state.update(state='WAITING',episode=item['name'],mode=mode,time=datetime.datetime.now().astimezone().isoformat(),stable_seconds=0 if window.since is None else time.monotonic()-window.since)
                episode.save(output/'wait-state.json',state)
                if not ready:
                    time.sleep(5); continue
                watch.check()
                stamp=time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:8]
                result_path=output/f"{item['name']}-{mode}-{stamp}-result.json"
                command=[sys.executable,str(ROOT/'scripts/check-phase3-episode.py'),item['name'],'--result',str(result_path)]
                if mode=='baseline': command.append('--baseline')
                state.update(state='RUNNING');episode.save(output/'wait-state.json',state)
                with (output/f"{item['name']}-{mode}-{stamp}-pmon.log").open('w') as log:
                    monitor=subprocess.Popen(['nvidia-smi','pmon','-d','1','-o','DT'],stdout=log,stderr=subprocess.STDOUT)
                    try: code=run_attempt(command,result_path)
                    finally:
                        monitor.terminate()
                        try: monitor.wait(timeout=5)
                        except subprocess.TimeoutExpired: monitor.kill();monitor.wait()
                outcome=json.loads(result_path.read_text()) if result_path.exists() else {}
                if outcome:
                    assert outcome['candidate']['sha256']==manifest['sha256']
                    assert outcome['episode']['name']==item['name'] and outcome['baseline']==(mode=='baseline')
                verdict=attempt_verdict(code,outcome)
                if verdict=='passed':
                    state['passed'].append({'episode':item['name'],'mode':mode,'folder':outcome['folder']})
                    episode.save(output/'wait-state.json',state)
                    break
                if verdict=='failed':
                    state.update(state='FAILED',exit=code,result=str(result_path));episode.save(output/'wait-state.json',state)
                    raise RuntimeError(f"{item['name']} {mode} failed: {code}, {result_path}")
                state.update(last_interruption={'episode':item['name'],'mode':mode,'time':stamp})
                window=ReadyWindow()
    state.update(state='PASSED');episode.save(output/'wait-state.json',state)

if __name__=='__main__':
    signal.signal(signal.SIGTERM, episode.stop)
    try:
        main()
    except BaseException as error:
        path=ROOT/'target/phase3-8/wait-state.json'
        state=json.loads(path.read_text()) if path.exists() else {}
        state.update(state=state.get('state') if state.get('state')=='FAILED' else ('INTERRUPTED' if isinstance(error,KeyboardInterrupt) else 'ERROR'),error=repr(error))
        episode.save(path,state)
        raise
