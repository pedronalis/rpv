#!/usr/bin/env python3
"""Serial native-audio measurements; never overlap the phase-3.8 candidate."""
import datetime
import importlib.util
import json
import math
import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid

ROOT=Path(__file__).resolve().parents[1]
def load(name,file):
    spec=importlib.util.spec_from_file_location(name,ROOT/'scripts'/file)
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
    return module
proof=load('native','check-native-audio-episode.py')
wait=load('phase3_wait_helpers','wait-phase3-episodes.py')
OUT=proof.OUT


def attempt_command(item, unit, result):
    command=['systemd-run','--user','--wait','--pipe','--collect','--unit='+unit,
             '--working-directory='+str(ROOT),'-p','KillMode=control-group',
             '-p','MemoryMax=8G','-p','MemorySwapMax=0','-p','LimitMEMLOCK=4G',
             '-p','LimitRTPRIO=70','-p','LimitNICE=39',
             '-p','BindsTo=rpv-native-audio-wait.service',
             '-p','After=rpv-native-audio-wait.service',
             '-p',f'RuntimeMaxSec={math.ceil(item["duration"]+300)}',
             '--setenv=PATH='+os.environ['PATH'],'--setenv=PYTHONDONTWRITEBYTECODE=1']
    return command+[sys.executable,str(ROOT/'scripts/check-native-audio-episode.py'),item['name'],'--result',str(result)]


def run_attempt(item, result, external_cancelled=lambda: False):
    unit='rpv-native-audio-attempt-'+str(os.getpid())+'-'+uuid.uuid4().hex[:12]
    cancelled=False
    def cancel(*_):
        nonlocal cancelled
        cancelled=True
    handlers={sig:signal.signal(sig,cancel) for sig in (signal.SIGINT,signal.SIGTERM)}
    child=None
    def stop_unit():
        subprocess.run(['systemctl','--user','stop',unit],stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL,timeout=30)
    try:
        child=subprocess.Popen(attempt_command(item,unit,result),cwd=ROOT)
        while child.poll() is None:
            if cancelled or external_cancelled(): stop_unit()
            time.sleep(.05)
        if cancelled or external_cancelled(): raise KeyboardInterrupt
        return child.returncode
    finally:
        try:
            if child is not None:
                stop_unit();child.wait(timeout=30)
        finally:
            for sig,handler in handlers.items(): signal.signal(sig,handler)


def monitored_attempt(item, result, path):
    cancelled=False
    def cancel(*_):
        nonlocal cancelled
        cancelled=True
    handlers={sig:signal.signal(sig,cancel) for sig in (signal.SIGINT,signal.SIGTERM)}
    monitor=None
    try:
        with path.open('w') as log:
            monitor=subprocess.Popen(['nvidia-smi','pmon','-d','1','-o','DT'],stdout=log,stderr=subprocess.STDOUT)
            if cancelled: raise KeyboardInterrupt
            code=run_attempt(item,result,lambda: cancelled)
            if cancelled: raise KeyboardInterrupt
            return code
    finally:
        try:
            if monitor is not None:
                monitor.terminate()
                try: monitor.wait(timeout=5)
                except subprocess.TimeoutExpired: monitor.kill();monitor.wait()
        finally:
            for sig,handler in handlers.items(): signal.signal(sig,handler)


def main():
    manifest=json.loads((OUT/'candidate/manifest.json').read_text())
    media=proof.validate_catalog(json.loads((OUT/'media.json').read_text()))
    cpu=load('audio_wait_cpu_watch','cpu-proof-guard.py')
    watch=cpu.FileWatch(manifest,OUT/'candidate/manifest.json')
    state=dict(state='WAITING',candidate=manifest['sha256'],source=manifest['source'],passed=[])
    for item in media:
        window=wait.ReadyWindow()
        previous_mode=None
        while True:
            for alert in (ROOT/'target/GPU-XID-STOP', Path.home()/'.local/share/hypr-isolado/run/XID-ALERT'):
                if alert.exists(): raise RuntimeError('Xid alert: stop all GPU work')
            watch.check()
            assert json.loads((OUT/'candidate/manifest.json').read_text())==manifest, 'candidate changed'
            allowed=False
            try:
                snapshot=proof.require_audio_gpu(manifest)
                mode=(snapshot['state'], snapshot.get('dark_window',False))
                allowed=mode==previous_mode
                previous_mode=mode
            except proof.episode.GpuUnavailable:
                pass
            ready=window.update(allowed,time.monotonic())
            state.update(state='WAITING',episode=item['name'],time=datetime.datetime.now().astimezone().isoformat(),
                         reason=None if allowed else 'phase 3.8 active, no dark window, isolate busy or GPU unavailable',
                         stable_seconds=0 if window.since is None else time.monotonic()-window.since)
            proof.episode.save(OUT/'wait-state.json',state)
            if not ready: time.sleep(5);continue
            stamp=time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:8]
            result=OUT/(item['name']+'-'+stamp+'-result.json')
            state.update(state='RUNNING');proof.episode.save(OUT/'wait-state.json',state)
            code=monitored_attempt(item,result,OUT/(item['name']+'-'+stamp+'-pmon.log'))
            outcome=json.loads(result.read_text()) if result.exists() else {}
            if outcome:
                assert outcome['candidate']['sha256']==manifest['sha256']
                assert outcome['episode']==item and outcome['baseline'] is False
            verdict=wait.attempt_verdict(code,outcome)
            if verdict=='passed':
                state['passed'].append(dict(episode=item['name'],folder=outcome['folder']))
                proof.episode.save(OUT/'wait-state.json',state);break
            if verdict=='failed':
                state.update(state='FAILED',exit=code,result=str(result));proof.episode.save(OUT/'wait-state.json',state)
                raise RuntimeError(f'native audio timing failed: {item["name"]}, {result}')
            state.update(last_interruption=dict(episode=item['name'],time=stamp))
            window=wait.ReadyWindow()
    state.update(state='PASSED');proof.episode.save(OUT/'wait-state.json',state)


if __name__=='__main__':
    signal.signal(signal.SIGTERM,proof.episode.stop)
    try: main()
    except BaseException as error:
        path=OUT/'wait-state.json'
        state=json.loads(path.read_text()) if path.exists() else {}
        state.update(state='FAILED' if state.get('state')=='FAILED' else
                     ('INTERRUPTED' if isinstance(error,KeyboardInterrupt) else 'ERROR'),error=repr(error))
        proof.episode.save(path,state)
        raise
