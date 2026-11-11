#!/usr/bin/env python3
"""Measure the final image candidate after the pinned capture chain, never accept a phase."""
import argparse
import csv
import datetime
import hashlib
from fractions import Fraction
import importlib.util
import json
import math
import os
import re
import signal
import statistics
import subprocess
import sys
import time
import types
import uuid
from pathlib import Path

ROOT=Path(__file__).resolve().parents[1]
OUT=ROOT/'target/phase7/timing-20261109'

def load(name,file):
    spec=importlib.util.spec_from_file_location(name,ROOT/'scripts'/file)
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
    return module

captures=load('image_timing_capture','phase7-captures.py')
episode=load('image_timing_episode','check-phase3-episode.py')

def quality_command(args,manifest,item):
    command=list(args)
    if command[:3]!=['hypr-isolado','run','phase3']:
        return command
    command=[str(word) for word in command]
    assert command.count(manifest['binary'])==1 and command.count('--log-timing')==1
    assert not any(word in command for word in ('--image-quality','--hdr','--duration'))
    csv_path=Path(command[command.index('--log-timing')+1])
    command.insert(command.index('env')+1,'RPV_GPU_PROFILE='+str(csv_path.with_name('gpu.csv')))
    command.append('--image-quality')
    # The player's --duration is wall time from launch, so startup (up to ~8 s on a
    # cold shader cache) would eat into the window the coverage gate requires.
    if item['limit'] is not None:command+=['--duration',str(item['limit']+STARTUP_ALLOWANCE)]
    return command


def completed_captures(state,result,manifest,folder):
    assert state['state']==result['state']=='CAPTURED_REVIEW_REQUIRED'
    assert state['candidate']==result['candidate']==manifest['player_sha256']
    assert state.get('child_pid') is None and state['folder']==str(folder)
    expected={row['id'] for row in manifest['cases']}
    assert len(expected)==len(manifest['cases'])==len(result['cases'])==24
    assert {row['id'] for row in result['cases']}==expected
    legacy=result['compatibility']
    assert len(legacy)==4 and {r['name'] for r in legacy}=={'legacy-h264-auto','legacy-h264-no','legacy-hevc-auto','legacy-av1-auto'}
    for row in legacy:
        if row['identical']:assert row['psnr_db'] is None
        else:assert math.isfinite(row['psnr_db']) and row['psnr_db']>=45
    return True


def activity_sidecar(result_path):
    return Path(result_path).with_name(Path(result_path).stem+'-'+captures.ACTIVITY_FILE)


def activity_summary(result_path):
    # New real-session windows are advisory evidence; the verdict is the measured timing.
    sidecar=activity_sidecar(result_path)
    try:windows=len(json.loads(sidecar.read_text())['events'])
    except (OSError,ValueError,KeyError,TypeError):windows=None
    return dict(real_session_activity=str(sidecar),real_session_windows=windows)


def status(unit):
    return captures.audio.base.bounded_run('systemctl','--user','show',unit,'-p','ActiveState','-p','MainPID','-p','Result','-p','InvocationID').stdout


def capture_snapshot(manifest,*,owns_isolate=False,verify_dependencies=True):
    try:
        before=status('rpv-phase7-capture-wait.service')
        fields=dict(line.split('=',1) for line in before.splitlines() if '=' in line)
        assert all(fields.get(k)==v for k,v in dict(ActiveState='inactive',MainPID='0',Result='success').items())
        capture=json.loads(Path(manifest['capture_manifest']).read_text())
        assert captures.sha(manifest['capture_manifest'])==manifest['capture_sha256']
        assert capture['player']==manifest['binary'] and capture['player_sha256']==manifest['sha256']
        path=captures.OUT/'state.json';state=json.loads(path.read_text())
        folder=Path(state['folder']).resolve()
        assert folder.parent==captures.OUT and folder.name.startswith('attempt-')
        result=json.loads((folder/'result.json').read_text())
        completed_captures(state,result,capture,folder)
        files={}
        for row in capture['cases']:
            for renderer in ('rpv','mpv'):
                name=row['id']+'-'+renderer
                for file in (folder/'shots'/(name+'.png'),folder/(name+'.log')):
                    stat=file.stat();assert stat.st_size>0;files[str(file)]=[stat.st_size,stat.st_mtime_ns]
        if verify_dependencies:
            captures.require_capture(capture,owns_isolate=owns_isolate)
        else:
            # Readiness is cheap and fresh; full dependency verification remains
            # mandatory after qualification and before starting any monitor/player.
            episode.require_gpu_available(owns_isolate=owns_isolate)
            captures.audio.base.require_no_probe()
        assert status('rpv-phase7-capture-wait.service')==before
        assert json.loads(path.read_text())==state and json.loads((folder/'result.json').read_text())==result
        return dict(state=state,result=result,files=files,service=before,visual_review_pending=True)
    except (OSError,ValueError,TypeError,KeyError,AssertionError,subprocess.SubprocessError,captures.proof.GpuUnavailable,captures.audio.base.episode.GpuUnavailable) as error:
        raise episode.GpuUnavailable('waiting for completed captures and stopped capture service after subtitle/audio proofs') from error


def validate_catalog(items):
    expected=[('h264-sample','h264',60),('hevc4k-sample','hevc4k',60),('h264-full','h264',None),('hevc4k-full','hevc4k',None)]
    assert [(r['name'],r['source'],r['limit']) for r in items]==expected
    for row in items:
        assert row['fps']=='24000/1001' and row['subtitle']>=0 and row['audio']>=0
        assert row['subtitle_kind'] in ('ass','subrip') and row['duration']>120 and row['video_duration']>120
        assert Path(row['path']).is_absolute() and re.fullmatch('[a-f0-9]{64}',row['sha256'])
        assert len(row['fingerprint'])==2 and all(type(v) is int and v>0 for v in row['fingerprint'])
    full=[row for row in items if row['limit'] is None]
    assert len({row['path'] for row in full})==2, 'the H264 and 4K proofs need distinct source files'
    assert len({row['sha256'] for row in full})==2, 'the two source files cannot have identical content'
    for source in ('h264','hevc4k'):
        first,last=[row for row in items if row['source']==source]
        assert {k:v for k,v in first.items() if k not in ('name','limit')}=={k:v for k,v in last.items() if k not in ('name','limit')}
    return items


# Bit depths each native Vulkan decoder takes for 4:2:0 (rpv-vkvideo: H.264
# 8-bit only; HEVC Main/Main10, AV1 Main 8/10, VP9 profiles 0/2).
STARTUP_ALLOWANCE=20
VULKAN_DEPTHS={'h264':(8,),'hevc':(8,10),'av1':(8,10),'vp9':(8,10)}


def expected_decoder(video):
    """The decoder the player is supposed to pick for the probed video stream."""
    match=re.fullmatch(r'(?:yuv(420)p(?:(10|12)le)?|(nv12)|(p010)le)',video.get('pix_fmt',''))
    if not match:return 'software'
    depth=10 if match.group(4) else int(match.group(2) or 8)
    return 'Vulkan' if depth in VULKAN_DEPTHS.get(video.get('codec_name'),()) else 'software'


def validate_log(text,item,threads,decoder):
    assert 'image-quality=linear-float' in text and 'image-quality unsupported' not in text
    assert 'subtitles disabled' not in text
    decoders=re.findall(r'rpv: video decoder=(Vulkan|software)\b',text)
    assert decoders and set(decoders)=={decoder}, f'expected decoder={decoder}, player logged {decoders}'
    assert not any(token in text for token in ('VUID-','Validation Error','Vulkan validation error'))
    counts=re.findall(r'subtitle degraded_frames=(\d+) dropped_images=(\d+)',text)
    assert counts and all(int(a)==int(b)==0 for a,b in counts)
    if item['subtitle_kind']=='ass':episode.validate_subtitles_original(text,False,threads)


def gpu_summary(path):
    with path.open() as file:rows=list(csv.DictReader(file))
    fields=['upload_ns','yuv_ns','source_copy_ns','scale_ns','overlay_ns','present_copy_ns']
    assert len(rows)>=3 and all(all(row.get(k,'').isdigit() for k in ['seq','new_frame','total_ns',*fields]) for row in rows)
    assert all(row['new_frame'] in ('0','1') for row in rows)
    assert all(int(b['seq'])>int(a['seq']) for a,b in zip(rows,rows[1:]))
    assert all(int(row['total_ns'])==sum(int(row[k]) for k in fields) for row in rows)
    assert any(int(row['total_ns'])>0 for row in rows)
    def summarize(group):
        return {key:dict(median=statistics.median(int(r[key]) for r in group)/1e6,mean=statistics.mean(int(r[key]) for r in group)/1e6,maximum=max(int(r[key]) for r in group)/1e6) for key in [*fields,'total_ns']} if group else None
    groups={name:[row for row in rows if row['new_frame']==flag] for name,flag in [('fresh','1'),('repeat','0')]}
    assert groups['fresh'], 'no fresh decoded frame was profiled'
    return dict(rows=len(rows),fresh_rows=len(groups['fresh']),milliseconds=summarize(rows),by_frame_kind={name:dict(rows=len(group),milliseconds=summarize(group)) for name,group in groups.items()})



def validate_probe(data,item):
    video=next(row for row in data['streams'] if row['codec_type']=='video')
    expected=('h264',1280,720) if item['source']=='h264' else ('hevc',3840,2160)
    assert (video['codec_name'],video['width'],video['height'])==expected, 'wrong actual video codec or resolution'
    assert Fraction(video['r_frame_rate'])==Fraction(item['fps'])
    audio=next(row for row in data['streams'] if row['index']==item['audio'])
    subtitle=next(row for row in data['streams'] if row['index']==item['subtitle'])
    assert audio['codec_type']=='audio' and subtitle['codec_type']=='subtitle' and subtitle['codec_name']==item['subtitle_kind']
    duration=float(data['format']['duration'])
    assert math.isfinite(duration) and abs(duration-item['duration'])<.1
    return dict(video=video,audio=audio,subtitle=subtitle,duration=duration)


def verify_source(item):
    stat=Path(item['path']).stat()
    assert [stat.st_size,stat.st_mtime_ns]==item['fingerprint']
    prefix=['/usr/bin/nice','-n','19','/usr/bin/taskset','-c','0-3']
    hashed=subprocess.run(prefix+['/usr/bin/sha256sum','--',item['path']],capture_output=True,text=True,check=True,timeout=180)
    assert hashed.stdout.split()[0]==item['sha256']
    probed=subprocess.run(prefix+['/usr/bin/ffprobe','-v','error','-show_streams','-show_format','-of','json',item['path']],capture_output=True,text=True,check=True,timeout=15)
    return validate_probe(json.loads(probed.stdout),item)


def run_item(manifest,item,result_path):
    original_ready=episode.require_gpu_available
    group=Path('/proc/self/cgroup').read_text().strip().split('::')[-1]
    assert re.fullmatch(r'rpv-phase7-timing-attempt-[0-9]+-[0-9a-f]{12}\.service',group.rsplit('/',1)[-1]), 'image timing requires its private systemd attempt service'
    fingerprints={p:[Path(p).stat().st_size,Path(p).stat().st_mtime_ns] for p in manifest['files']}
    def require(*,owns_isolate=False):
        assert json.loads((OUT/'candidate/manifest.json').read_text())==manifest, 'timing manifest changed'
        receipt=capture_snapshot(manifest,owns_isolate=owns_isolate)
        assert [Path(item['path']).stat().st_size,Path(item['path']).stat().st_mtime_ns]==item['fingerprint']
        assert all([Path(p).stat().st_size,Path(p).stat().st_mtime_ns]==v for p,v in fingerprints.items()), 'pinned proof input changed'
        return receipt
    manifest_identity=PinWatch.fingerprint(OUT/'candidate/manifest.json')
    def ready(*,owns_isolate=False):
        # During playback only cheap readiness: the full snapshot (~250 ms of CPU, subprocesses
        # and 2.5k stats per call) made the isolated compositor's present block and repeat
        # refreshes. Inputs are fully verified before and after, and must be identical.
        original_ready(owns_isolate=owns_isolate)
        assert PinWatch.fingerprint(OUT/'candidate/manifest.json')==manifest_identity, 'timing manifest changed'
        assert [Path(item['path']).stat().st_size,Path(item['path']).stat().st_mtime_ns]==item['fingerprint']
    try:require()
    except episode.GpuUnavailable:return 75
    if os.environ.get('RPV_PHASE7_TIMING_GUARDED')!='1':
        guard=load('image_timing_screen_guard','phase3-screen-guard.py')
        guard.proof=types.SimpleNamespace(require_gpu_available=ready,GpuUnavailable=episode.GpuUnavailable)
        captures.advisory_guard(guard,activity_sidecar(result_path))
        os.environ['RPV_PHASE7_TIMING_GUARDED']='1'
        return guard.run_guard([sys.executable,str(Path(__file__).resolve()),'--run',item['name'],'--result',str(result_path)])
    episode.verify_candidate(manifest)
    before=require();source_probe=verify_source(item)
    episode.OUT=OUT
    assert episode.START_ISOLATE.count('HI_TTL=1800')==1
    episode.START_ISOLATE=episode.START_ISOLATE.replace('HI_TTL=1800',f'HI_TTL={math.ceil((item["limit"] or item["duration"])+600)}')
    episode.require_gpu_available=ready
    original=episode.run
    def dispatch(*args):return original(*quality_command(args,manifest,item))
    episode.run=dispatch
    episode.validate_subtitles_original=episode.validate_subtitles
    decoder=expected_decoder(source_probe['video'])
    episode.validate_subtitles=lambda log,baseline,threads:validate_log(log,item,threads,decoder)
    original_coverage=episode.validate_coverage
    episode.validate_coverage=lambda pts,baseline,duration,elapsed:original_coverage(pts,False,item['limit'] or duration,elapsed)
    old_argv=sys.argv
    try:
        sys.argv=[str(Path(__file__)),item['name'],'--result',str(result_path)]
        code=episode.main()
        if code==75:return 75
        outcome=json.loads(result_path.read_text());assert outcome['state']=='PASSED' and outcome['checker_exit']==0
        # Playback has finished; keep CSV analysis off the desktop's CPU budget.
        os.setpriority(os.PRIO_PROCESS,0,19);os.sched_setaffinity(0,{0,1,2,3})
        folder=Path(outcome['folder']);profile=gpu_summary(folder/'gpu.csv')
        verify_source(item);episode.verify_candidate(manifest)
        after=require()
        assert before==after,'capture inputs changed during timing'
        outcome.update(source_probe=source_probe,subtitle_visual_review_pending=item['subtitle_kind']=='subrip',image_quality=True,hdr_surface_requested=False,integral=item['limit'] is None,gpu_profile=profile,capture_receipt=before,phase_acceptance=False)
        episode.publish_outcome(folder,outcome,result_path)
        return 0
    except BaseException as error:
        if result_path.exists():
            outcome=json.loads(result_path.read_text())
            if outcome['state']=='PASSED':
                outcome.update(state='INTERRUPTED' if isinstance(error,(episode.GpuUnavailable,KeyboardInterrupt)) else 'FAILED',postcheck_error=repr(error))
                episode.publish_outcome(Path(outcome['folder']),outcome,result_path)
        if isinstance(error,episode.GpuUnavailable):return 75
        raise
    finally:sys.argv=old_argv


def attempt_command(item,unit,result):
    assert re.fullmatch(r'rpv-phase7-timing-attempt-[0-9]+-[0-9a-f]{12}',unit), 'foreign attempt unit prefix'
    helper=load('image_timing_attempt','wait-native-audio-episodes.py')
    args=helper.attempt_command(dict(item,duration=item.get('limit') or item['duration']),unit,result)
    index=args.index(sys.executable)
    prefix=[word.replace('rpv-native-audio-wait.service','rpv-phase7-timing-wait.service') for word in args[:index]]
    return prefix+['-p','Nice=0',sys.executable,str(Path(__file__).resolve()),'--run',item['name'],'--result',str(result)]


def run_attempt(item,result,external_cancelled=lambda:False):
    unit='rpv-phase7-timing-attempt-'+str(os.getpid())+'-'+uuid.uuid4().hex[:12]
    cancelled=False
    def cancel(*_):
        nonlocal cancelled
        cancelled=True
    handlers={sig:signal.signal(sig,cancel) for sig in (signal.SIGINT,signal.SIGTERM)}
    child=None
    def stop_unit():
        subprocess.run(['systemctl','--user','stop',unit],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=30)
    try:
        child=subprocess.Popen(attempt_command(item,unit,result),cwd=ROOT)
        while child.poll() is None:
            if cancelled or external_cancelled():stop_unit()
            time.sleep(.05)
        if cancelled or external_cancelled():raise KeyboardInterrupt
        return child.returncode
    finally:
        try:
            if child is not None:
                try:stop_unit()
                finally:child.wait(timeout=30)
        finally:
            for sig,handler in handlers.items():signal.signal(sig,handler)


class PinWatch:
    """Identity surveillance only; SHA verification still certifies admission."""
    def __init__(self,manifest):
        paths=set(manifest.get('files',{}))
        if manifest.get('binary'):paths.add(manifest['binary'])
        paths.add(str(OUT/'candidate/manifest.json'))
        self.before={path:self.fingerprint(path) for path in paths}

    @staticmethod
    def fingerprint(path):
        stat=Path(path).stat()
        return stat.st_dev,stat.st_ino,stat.st_size,stat.st_mtime_ns,stat.st_ctime_ns

    def check(self):
        assert all(self.fingerprint(path)==value for path,value in self.before.items()),'pinned timing input changed while waiting'


def verify_admission(manifest):
    cpu=load('image_timing_cpu_admission','cpu-proof-guard.py')
    code=cpu.run_unit(cpu.heavy_command([sys.executable,str(Path(__file__).resolve()),'--verify']))
    if code == 75:
        raise episode.GpuUnavailable('input verification yielded to timing or desktop playback')
    assert code == 0, 'timing input verification failed'


def wait_main(manifest,items):
    window=load('image_timing_window','wait-phase3-episodes.py').ReadyWindow()
    runner=load('image_timing_waiter','wait-native-audio-episodes.py')
    runner.run_attempt=run_attempt
    state=dict(state='WAITING',candidate=manifest['sha256'],passed=[])
    watch=PinWatch(manifest)
    previous_receipt=None
    for item in items:
        while True:
            for path in (ROOT/'target/GPU-XID-STOP',Path.home()/'.local/share/hypr-isolado/run/XID-ALERT'):assert not path.exists(),'Xid stop latch'
            watch.check()
            assert json.loads((OUT/'candidate/manifest.json').read_text())==manifest, 'timing manifest changed'
            reason=None
            receipt=None
            try:receipt=capture_snapshot(manifest,verify_dependencies=False)
            except episode.GpuUnavailable as error:reason=str(error)
            if receipt!=previous_receipt:
                window=load('image_timing_identity_change','wait-phase3-episodes.py').ReadyWindow()
            previous_receipt=receipt
            ready=window.update(reason is None,time.monotonic())
            state.update(state='WAITING',episode=item['name'],reason=reason,time=datetime.datetime.now().astimezone().isoformat())
            episode.save(OUT/'state.json',state)
            if not ready:time.sleep(5);continue
            try:
                verify_admission(manifest)
                watch.check()
                fresh=capture_snapshot(manifest)
                if fresh!=receipt:raise episode.GpuUnavailable('capture identity changed during final verification')
            except episode.GpuUnavailable as error:
                state.update(reason=str(error));episode.save(OUT/'state.json',state)
                window=load('image_timing_final_retry','wait-phase3-episodes.py').ReadyWindow()
                time.sleep(5)
                continue
            result=OUT/(item['name']+'-'+uuid.uuid4().hex[:12]+'.json')
            state.update(state='RUNNING');episode.save(OUT/'state.json',state)
            code=runner.monitored_attempt(item,result, result.with_suffix('.pmon.log'))
            outcome=json.loads(result.read_text()) if result.exists() else {}
            verdict=runner.wait.attempt_verdict(code,outcome)
            if verdict=='passed':
                assert outcome['candidate']['sha256']==manifest['sha256'] and outcome['episode']==item
                assert outcome['image_quality'] and outcome['integral']==(item['limit'] is None)
                state['passed'].append(dict(name=item['name'],result=str(result),**activity_summary(result)));episode.save(OUT/'state.json',state);break
            if verdict=='failed':
                state.update(state='FAILED',result=str(result),exit=code);episode.save(OUT/'state.json',state)
                raise RuntimeError('original image timing gate failed: '+str(result))
            state.update(last_interruption=str(result));window=load('image_timing_retry','wait-phase3-episodes.py').ReadyWindow()
        window=load('image_timing_next','wait-phase3-episodes.py').ReadyWindow()
    state.update(state='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE',visual_review_pending=True,physical_hdr=False);episode.save(OUT/'state.json',state)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    action=parser.add_mutually_exclusive_group(required=True)
    action.add_argument('--wait',action='store_true');action.add_argument('--run');action.add_argument('--verify',action='store_true')
    parser.add_argument('--result',type=Path)
    args=parser.parse_args()
    manifest=json.loads((OUT/'candidate/manifest.json').read_text())
    if args.verify:
        cpu=load('image_timing_cpu_verify','cpu-proof-guard.py');cpu.current_group()
        episode.verify_candidate(manifest)
        return 0
    items=validate_catalog(json.loads((OUT/'media.json').read_text()))
    signal.signal(signal.SIGTERM,episode.stop);signal.signal(signal.SIGINT,episode.stop)
    if args.wait:
        try:return wait_main(manifest,items)
        except BaseException as error:
            path=OUT/'state.json';state=json.loads(path.read_text()) if path.exists() else {}
            state.update(state='FAILED' if state.get('state')=='FAILED' else ('INTERRUPTED' if isinstance(error,KeyboardInterrupt) else 'ERROR'),error=repr(error));episode.save(path,state)
            raise
    assert args.result
    return run_item(manifest,next(row for row in items if row['name']==args.run),args.result)


if __name__=='__main__':raise SystemExit(main())
