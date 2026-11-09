#!/usr/bin/env python3
"""CPU-only dependency waiter; keep the protected audio unit absent during 3.8."""
import datetime
import importlib.util
import hashlib
import json
import os
from pathlib import Path
import signal
import sys
import time

ROOT=Path(__file__).resolve().parents[1]
spec=importlib.util.spec_from_file_location('audio_adapter',ROOT/'scripts/native-audio-after-startup.py')
audio=importlib.util.module_from_spec(spec);spec.loader.exec_module(audio)
UNIT='rpv-native-audio-after-subtitles.service'


def verify_launcher():
    path=audio.OUT/'dependency-manifest.json'
    assert hashlib.sha256(path.read_bytes()).hexdigest()==os.environ['RPV_AUDIO_DEPENDENCY_SHA']
    config=json.loads(path.read_text())
    for file,expected in config['files'].items():
        assert audio.digest(Path(file))==expected,'dependency input changed: '+file


def ready(manifest):
    receipt=audio.phase3_snapshot(manifest)
    status=audio.base.bounded_run('systemctl','--user','show','rpv-native-audio-wait.service','-p','MainPID','-p','ActiveState').stdout
    fields=dict(line.split('=',1) for line in status.splitlines() if '=' in line)
    if fields!={'MainPID':'0','ActiveState':'inactive'}:
        raise audio.base.episode.GpuUnavailable('audio unit already owned')
    return receipt


def command():
    return ['systemd-run','--user','--wait','--pipe','--collect','--unit=rpv-native-audio-wait',
        '--working-directory='+str(ROOT),'-p','BindsTo='+UNIT,'-p','After='+UNIT,'-p','KillMode=control-group',
        '-p','Nice=19','-p','CPUAffinity=0-3','-p','CPUQuota=30%','-p','MemoryMax=512M','-p','MemorySwapMax=0',
        '--setenv=PYTHONDONTWRITEBYTECODE=1','--setenv=PATH='+os.environ['PATH'],
        sys.executable,str(ROOT/'scripts/native-audio-after-startup.py'),'--wait']


def main():
    verify_launcher()
    manifest=json.loads((audio.OUT/'candidate/manifest.json').read_text())
    cpu=audio.load('audio_dependency_cpu_watch','cpu-proof-guard.py')
    watch=cpu.FileWatch(manifest,audio.OUT/'candidate/manifest.json')
    state_path=audio.OUT/'dependency-state.json'
    while True:
        verify_launcher()
        for latch in (ROOT/'target/GPU-XID-STOP',Path.home()/'.local/share/hypr-isolado/run/XID-ALERT'):
            assert not latch.exists(),'Xid stop latch'
        try:receipt=ready(manifest)
        except audio.base.episode.GpuUnavailable as error:
            audio.base.episode.save(state_path,dict(state='WAITING_SUBTITLES',reason=str(error),
                time=datetime.datetime.now().astimezone().isoformat()))
            time.sleep(5);continue
        watch.check()
        ready(manifest)
        audio.base.episode.save(state_path,dict(state='STARTING_AUDIO',subtitle_receipt=receipt))
        # exec has no Popen registration window. The created service is bound to
        # this outer unit; stopping either parent reaps its entire owned tree.
        args=command();os.execvp(args[0],args)


if __name__=='__main__':
    signal.signal(signal.SIGTERM,audio.base.episode.stop)
    signal.signal(signal.SIGINT,audio.base.episode.stop)
    main()
