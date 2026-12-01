#!/usr/bin/env python3
"""Run a short offscreen proof under the same GPU lock as hypr-isolado.

No display is created. A dark display is admissible only while all protected
proofs are waiting. Lighting a physical display immediately yields to phase3.
"""
import datetime
import fcntl
import importlib.util
import hashlib
import json
import os
import re
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid

ROOT=Path(__file__).resolve().parents[1]
spec=importlib.util.spec_from_file_location('phase3',ROOT/'scripts/check-phase3-episode.py')
phase3=importlib.util.module_from_spec(spec);spec.loader.exec_module(phase3)
LOCK=Path.home()/'.local/share/hypr-isolado/.gpu.lock'


def admissible(short,sequence,monitors,now,expected=('DP-3','HDMI-A-4')):
    try:
        fresh=lambda a:abs((now-datetime.datetime.fromisoformat(a['time'])).total_seconds())<10
        dark=(set(m.get('name') for m in monitors)==set(expected) and len(monitors)==len(expected)
              and all(m.get('disabled') is True or m.get('dpmsStatus') is False for m in monitors))
        short_waiting=(fresh(short) and short.get('state')=='WAITING'
                       and sequence.get('state')=='WAITING_SHORT')
        short_passed=(short.get('state')=='STOPPED' and short.get('exit_code')==0
                      and isinstance(short.get('outcome'),dict)
                      and short['outcome'].get('state')=='PASSED'
                      and sequence.get('state') in ('WAITING_FUNCTIONAL','WAITING_NORMAL_RESOURCES'))
        return (fresh(sequence) and (short_waiting or short_passed)
                and short.get('child_pid') is None and sequence.get('child_pid') is None
                and bool(short.get('candidate')) and short['candidate']==sequence['candidate'] and dark)
    except (KeyError,ValueError,TypeError):return False


def dark_outputs(monitors,expected=('DP-3','HDMI-A-4')):
    return (len(monitors)==len(expected) and {m.get('name') for m in monitors}==set(expected)
            and all(m.get('disabled') is True or m.get('dpmsStatus') is False for m in monitors))


def finished_window(short,sequence,monitors,receipt):
    return (isinstance(receipt,dict) and receipt.get('state')=='SUBTITLE_PROOFS_FINISHED'
            and sequence.get('state')=='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE'
            and short.get('state')=='STOPPED' and short.get('exit_code')==0
            and (short.get('outcome') or {}).get('state')=='PASSED'
            and short.get('child_pid') is None and sequence.get('child_pid') is None
            and bool(receipt.get('candidate'))
            and receipt['candidate']==sequence.get('candidate')==short.get('candidate')
            and dark_outputs(monitors))


def audio_quiescent(fields,state,candidate,now):
    if fields.get('MainPID')=='0' and fields.get('ActiveState')=='inactive':return True
    try:
        return (fields.get('ActiveState')=='active' and int(fields['MainPID'])>0
                and fields.get('Result')=='success' and bool(candidate)
                and state.get('state')=='WAITING' and state.get('child_pid') is None
                and state.get('candidate')==candidate
                and 0 <= (now-datetime.datetime.fromisoformat(state['time'])).total_seconds()<10)
    except (KeyError,TypeError,ValueError,AttributeError):return False


def require_available():
    short=json.loads((ROOT/'target/phase3-8/startup-final-tools/wait-state.json').read_text())
    sequence=json.loads((ROOT/'target/phase3-8/startup-sequence/state.json').read_text())
    monitors=phase3.observe_physical_monitors()
    if not admissible(short,sequence,monitors,datetime.datetime.now().astimezone()):
        receipt=None
        if sequence.get('state')=='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE' and dark_outputs(monitors):
            spec=importlib.util.spec_from_file_location('audio_sequence_receipt',ROOT/'scripts/native-audio-after-startup.py')
            adapter=importlib.util.module_from_spec(spec);spec.loader.exec_module(adapter)
            candidate_path=ROOT/'target/phase3-8/startup-final-candidate/manifest.json'
            try:
                receipt=adapter.phase3_snapshot(dict(phase3_candidate=short['candidate'],
                    phase3_manifest_sha256=hashlib.sha256(candidate_path.read_bytes()).hexdigest()))
            except (OSError,ValueError,KeyError,adapter.base.episode.GpuUnavailable) as error:
                raise phase3.GpuUnavailable('subtitle completion receipt unavailable') from error
        if not finished_window(short,sequence,monitors,receipt):
            raise phase3.GpuUnavailable('protected proof or physical display changed')
    accepted=json.loads((ROOT/'target/phase2-dpms-supervisor/run/state.json').read_text())
    if accepted.get('state')!='ACCEPTED' or accepted.get('child_pid') is not None:
        raise phase3.GpuUnavailable('phase2 is not quiescent')
    units=['rpv-phase2-dpms-proof.service','rpv-native-audio-wait.service']
    for unit in units:
        r=subprocess.run(['systemctl','--user','show',unit,'-p','MainPID','-p','ActiveState','-p','Result'],text=True,capture_output=True,check=True,timeout=2)
        fields=dict(line.split('=',1) for line in r.stdout.splitlines() if '=' in line)
        if unit=='rpv-native-audio-wait.service':
            state=None;candidate=None
            if fields.get('MainPID')!='0':
                folder=ROOT/'target/native-audio-integration/timing-after-startup'
                try:
                    state=json.loads((folder/'wait-state.json').read_text())
                    candidate=json.loads((folder/'candidate/manifest.json').read_text())['sha256']
                except (OSError,ValueError,KeyError):pass
            quiet=audio_quiescent(fields,state,candidate,datetime.datetime.now().astimezone())
        else:quiet=fields.get('MainPID')=='0' and fields.get('ActiveState')=='inactive'
        if not quiet:raise phase3.GpuUnavailable(unit+' active')
    if phase3.isolated_busy() or (ROOT/'target/GPU-XID-STOP').exists() or (LOCK.parent/'run/XID-ALERT').exists():
        raise phase3.GpuUnavailable('isolate/Xid blocks offscreen')
    ps=subprocess.run(['ps','-u',str(os.getuid()),'-o','comm='],text=True,capture_output=True,check=True,timeout=2)
    if any('bb-probe' in line for line in ps.stdout.splitlines()):raise phase3.GpuUnavailable('GPU performance probe active')


class GpuFault(RuntimeError):
    pass


def latch_fault(message):
    # hi_up in every project observes the shared latch before acquiring GPU.
    for latch in [LOCK.parent/'run/XID-ALERT',ROOT/'target/GPU-XID-STOP']:
        latch.parent.mkdir(parents=True,exist_ok=True)
        try:
            with latch.open('x') as file:
                file.write(message+'\n');file.flush();os.fsync(file.fileno())
        except FileExistsError:pass


def acknowledged():
    # Realtime (usec) of the last kernel Xid the owner released by hand. Only he decides it: the boot journal
    # keeps the old record, and without this every later watch latches again on the fault he already judged.
    # A stamp after now releases nothing: it cannot name a fault already judged (wrong unit, typing slip).
    try:stamp=int((LOCK.parent/'xid-acknowledged').read_text().split()[0])
    except (OSError,ValueError,IndexError):return 0
    return stamp if stamp<=time.time()*1e6 else 0


def journal_records(cursor=None):
    command=['journalctl','-k','-b','--no-pager','-o','json']
    if cursor:command+=['--after-cursor='+cursor]
    r=subprocess.run(command,text=True,capture_output=True,check=True,timeout=2)
    return [json.loads(line) for line in r.stdout.splitlines() if line.strip()]


class KernelWatch:
    def __init__(self):
        self.cursor=None
        self.check(initial=True)

    def check(self,initial=False):
        records=journal_records(self.cursor)
        if initial and not records:raise RuntimeError('kernel journal unavailable/empty')
        for row in records:
            message=row.get('MESSAGE','')
            if not isinstance(message,str):raise RuntimeError('invalid kernel journal message')
            if re.search(r'NVRM:.*Xid|Xid\s*\(',message,re.I):
                try:released=int(row['__REALTIME_TIMESTAMP'])<=acknowledged()
                except (KeyError,TypeError,ValueError):released=False
                if not released:
                    latch_fault('phase7 offscreen kernel fault: '+message)
                    raise GpuFault(message)
            self.cursor=row['__CURSOR']


def scope_fields(unit):
    r=subprocess.run(['systemctl','--user','show',unit,'-p','ActiveState','-p','ControlGroup','-p','LoadState'],text=True,capture_output=True,timeout=2)
    fields=dict(line.split('=',1) for line in r.stdout.splitlines() if '=' in line)
    if not fields or (r.returncode and fields.get('LoadState')!='not-found'):
        raise RuntimeError('cannot observe owned scope: '+r.stderr)
    return fields


def scope_populated(unit):
    fields=scope_fields(unit)
    group=fields.get('ControlGroup')
    if not group:return fields.get('ActiveState') not in ('inactive','failed')
    path=Path('/sys/fs/cgroup')/group.lstrip('/')/'cgroup.events'
    try:return 'populated 1' in path.read_text()
    except FileNotFoundError:return False


def cleanup(child,unit):
    # Scope membership survives setsid and the leader exiting. Never stop or
    # signal another session; this random scope belongs only to this command.
    if child is not None and child.poll() is None:
        try:child.terminate()
        except ProcessLookupError:pass
    r=subprocess.run(['systemctl','--user','kill','--signal=SIGKILL','--kill-whom=all',unit],capture_output=True,text=True,timeout=2)
    if r.returncode and scope_populated(unit):raise RuntimeError('cannot kill owned scope: '+r.stderr)
    if child is not None:
        try:child.wait(timeout=2)
        except subprocess.TimeoutExpired:child.kill();child.wait(timeout=2)
    deadline=time.monotonic()+2
    while scope_populated(unit):
        if time.monotonic()>deadline:raise RuntimeError('owned GPU scope still populated')
        time.sleep(.02)


def run(command):
    cancelled=None;child=None;lock=None;watch=None
    unit='rpv-phase7-offscreen-'+uuid.uuid4().hex+'.scope'
    def cancel(sig,_frame):
        nonlocal cancelled
        cancelled=sig
    handlers={sig:signal.signal(sig,cancel) for sig in (signal.SIGINT,signal.SIGTERM)}
    folder=ROOT/'target/phase7/offscreen-leases';folder.mkdir(parents=True,exist_ok=True)
    path=folder/(uuid.uuid4().hex+'.json');nonce=uuid.uuid4().hex
    try:
        lock=LOCK.open('a+')
        try:fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError:return 75
        require_available()
        watch=KernelWatch()
        environment=dict(os.environ,RPV_IMAGE_LEASE=str(path),RPV_IMAGE_NONCE=nonce,
                         RPV_IMAGE_LOCK_FD=str(lock.fileno()),VK_INSTANCE_LAYERS='VK_LAYER_KHRONOS_validation',
                         VK_LAYER_PATH=str(ROOT/'target/vulkan-validation/usr/share/vulkan/explicit_layer.d'),
                         LD_LIBRARY_PATH=str(ROOT/'target/vulkan-validation/usr/lib64'))
        def renew():
            data=dict(parent=os.getpid(),nonce=nonce,unix=time.time(),scope=unit)
            tmp=path.with_suffix('.tmp');tmp.write_text(json.dumps(data));tmp.replace(path)
        renew()
        if cancelled:return 128+cancelled
        # --scope preserves the descriptor and execs the binary in the same
        # child PID. Proved with a CPU descriptor/inode/PPID/cgroup experiment.
        wrapped=['systemd-run','--user','--scope','--quiet','--collect','--unit='+unit,'--property=CPUQuota=300%','--property=MemoryMax=2G','--property=MemorySwapMax=0','--property=RuntimeMaxSec=65','nice','-n','19','taskset','-c','0-3',*command]
        child=subprocess.Popen(wrapped,env=environment,start_new_session=True,pass_fds=(lock.fileno(),))
        started=time.monotonic()
        while child.poll() is None:
            if cancelled:return 128+cancelled
            if time.monotonic()-started>60:raise RuntimeError('offscreen proof exceeded60s budget')
            require_available();watch.check();renew();time.sleep(.1)
        if child.returncode:return child.returncode
        if cancelled:return 128+cancelled
        watch.check();require_available()
        if scope_populated(unit):raise RuntimeError('command left descendants after leader exit')
        return 0
    except phase3.GpuUnavailable as e:
        if child is not None and child.poll() not in (None,0):return child.returncode
        print('offscreen unavailable:',e,file=sys.stderr);return 75
    finally:
        try:
            if child is not None:cleanup(child,unit)
            if watch is not None:watch.check()
        except BaseException as error:
            latch_fault('offscreen cleanup/final kernel check failed: '+str(error))
            raise
        finally:
            path.unlink(missing_ok=True)
            if lock is not None:lock.close()
            for sig,handler in handlers.items():signal.signal(sig,handler)


if __name__=='__main__':
    command=sys.argv[1:];command=command[1:] if command[:1]==['--'] else command
    if not command:raise SystemExit('expected -- command')
    try:result=run(command)
    except Exception as error:print('offscreen harness failed:',error,file=sys.stderr);result=1
    raise SystemExit(result)
