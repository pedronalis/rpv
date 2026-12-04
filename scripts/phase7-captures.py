#!/usr/bin/env python3
"""Prepare identical stills, then capture opt-in RPV/mpv after protected proofs.

Capturing is not visual acceptance. Numerical production and legacy PSNR gates
remain independent; HDR aesthetic differences are reported, never called equal.
"""
import argparse
import datetime
import functools
import hashlib
import html
import importlib.util
import json
import math
import os
import re
from pathlib import Path
import signal
import subprocess
import sys
import time
import types
import uuid

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'target/phase7/captures-20261108'
# A.3 80/20 (Pedro, 10/11): one full-episode AAC integral plus an offline whole-file
# PCM oracle for every track of the matrix file replaces the 13 timing integrals.
AUDIO_ROOT = ROOT / 'target/native-audio-integration'
MATRIX = AUDIO_ROOT / 'bokurano18-matrix.mkv'
ORACLE_TRACKS = 12
AUDIO_UNITS = ('rpv-native-audio-wait.service','rpv-native-audio-after-subtitles.service')
# New real-session windows are recorded, never abort (same decision). Pedro's
# installed player, GPU availability, dark displays and Xid remain hard stops.
ACTIVITY_POLICY = 'real-session-windows-advisory-v1'
ACTIVITY_FILE = 'real-session-activity-advisory.json'
POLICY = ('Capture only after 6 subtitle timing +6 resources, the single A.3 AAC full-episode integral PASSED for the pinned audio '
          'candidate with its services stopped (cadence against the source PTS, as 3.8), all 12 offline whole-file PCM oracle tracks passing, 16 production oracles; '
          'physical screen on 120s and free isolated GPU. New real-session windows are advisory (recorded); Pedro\'s player, '
          'GPU loss, dark displays and Xid abort. Legacy PSNR>=45dB. Images always need inspection; no automatic phase acceptance.')


def load(name,file):
    spec=importlib.util.spec_from_file_location(name,ROOT/'scripts'/file)
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
    return module


ref=load('image_capture_reference','phase7-reference.py')
audio=load('image_capture_audio','native-audio-after-startup.py')
proof=load('image_capture_episode','check-phase3-episode.py')
source_pts=load('image_capture_source_pts','a3-source-pts.py')


def sha(path):
    with Path(path).open('rb') as file:return hashlib.file_digest(file,'sha256').hexdigest()


def preset():
    # Supplemental explicit preset; the original reference manifest stays frozen.
    return ref.PRESET + ['--linear-upscaling=yes','--dscale-radius=3','--icc-profile-auto=no',
        '--tone-mapping-param=0.5','--video-output-levels=full','--fullscreen','--loop-file=inf',
        '--keep-open=yes','--input-default-bindings=yes']


def still_command(spec,raw,output):
    return ['/usr/bin/ffmpeg','-v','error','-nostdin','-hwaccel','none','-threads','1',
        '-stream_loop','-1','-f','rawvideo','-pixel_format',ref.pixel_format(spec),
        '-video_size',f'{spec["width"]}x{spec["height"]}','-framerate','24','-i',str(raw),
        '-f','lavfi','-i','anullsrc=r=48000:cl=stereo','-map','0:v:0','-map','1:a:0',
        '-t','12','-vf',f'setparams=range={"limited" if spec["range"]=="tv" else "full"}:color_primaries={spec["primaries"]}:color_trc={spec["transfer"]}:colorspace={spec["matrix"]}',
        '-c:v','ffv1','-level','3','-threads:v','1','-c:a','pcm_s16le',
        '-colorspace',spec['matrix'],'-color_primaries',spec['primaries'],
        '-color_trc',spec['transfer'],'-color_range',spec['range'],
        '-chroma_sample_location',spec['chroma_location'],'-n',str(output)]


def prepare(production_manifest):
    # CPU-only, invoked through /tmp/rpv-cpu. Never create a window here.
    ref.verify_lock(ref.OUT)
    original=ref.verify_manifest(json.loads((ref.OUT/'manifest.json').read_text()),ref.OUT)
    production_path=Path(production_manifest).resolve()
    production=json.loads(production_path.read_text())
    assert all(sha(p)==value for p,value in production['files'].items())
    OUT.mkdir(exist_ok=False)
    files={str(production_path):sha(production_path),production['player']:production['files'][production['player']]}
    files.update(json.loads((ref.OUT/'reference-lock.json').read_text())['files'])
    rows=[]
    for row in original['cases']:
        spec=row['spec'];raw=ref.OUT/row['raw']['path'];path=OUT/(spec['id']+'.mkv')
        command=still_command(spec,raw,path)
        subprocess.run(command,check=True,timeout=60,capture_output=True)
        probe=ref.verify_media(spec,raw,path)
        files[str(path)]=sha(path);files[str(raw)]=sha(raw)
        rows.append(dict(id=spec['id'],path=str(path),spec=spec,capture_crop=[0,0,spec['width'],spec['height']],command=command,probe=probe,frame_sha256=sha(raw)))
    for rel in ['scripts/phase7-captures.py','scripts/test_phase7_captures.py','scripts/phase7-reference.py',
                'scripts/native-audio-after-startup.py','scripts/check-native-audio-episode.py',
                'scripts/check-phase3-episode.py','scripts/phase3-screen-guard.py','scripts/real-session-activity.py','scripts/real-display.py',
                'scripts/phase7-offscreen-guard.py','scripts/phase7-production-suite.py']:
        files[str(ROOT/rel)]=sha(ROOT/rel)
    for codec in ('h264','hevc','av1'):
        path=ROOT/'test-data'/f'{codec}.mkv';files[str(path)]=sha(path)
    audio_manifest=audio.OUT/'candidate/manifest.json'
    files[str(audio_manifest)]=sha(audio_manifest)
    manifest=dict(player=production['player'],player_sha256=files[production['player']],
        production_manifest=str(production_path),production_state=str(production_path.parent/'proofs/state.json'),
        audio_manifest=str(audio_manifest),files=files,cases=rows,mpv_preset=preset(),
        policy=POLICY,
        coverage='Full-frame captures, no additional crop. Declared odd crop is covered separately by the native multiplanar production oracle, not these screenshots.',
        differences='RPV uses per-channel BT2390, measured99.8% PQ peak and PCG dither. mpv uses libplacebo perceptual tone mapping, fixed source peak and no dither. Report HDR differences; do not infer numerical equivalence.')
    path=OUT/'manifest.json';path.write_text(json.dumps(manifest,indent=2)+'\n');path.chmod(0o444)
    print(f'{len(rows)} identical-frame clips prepared; no GPU; manifest {sha(path)}')


def verify(manifest):
    assert len(manifest['cases'])==24 and {r['id'] for r in manifest['cases']}=={r['id'] for r in ref.cases()}
    assert manifest['mpv_preset']==preset()
    assert all(sha(path)==expected for path,expected in manifest['files'].items())


def completed_audio(state,candidate,catalog,read):
    """The single AAC integral; the other tracks are covered by the offline oracle."""
    assert state['candidate']==candidate and state.get('child_pid') is None
    item=next(item for item in catalog if item['name']=='aac')
    rows=[row for row in state['passed'] if row['episode']=='aac']
    assert len(rows)==1,'exactly one AAC integral receipt'
    row=rows[0]
    # A source-PTS rejudged run (as 3.8) carries its own receipt beside the raw outcome.
    receipt=Path(row.get('receipt') or Path(row['folder'])/'outcome.json')
    assert receipt.parent==Path(row['folder']),'receipt outside its run folder'
    result=read(receipt)
    if 'rejudged' in result:source_pts.verify_receipt(result)
    assert result['state']=='PASSED' and result['checker_exit']==0 and result['candidate']['sha256']==candidate
    assert result['episode']==item and result['baseline'] is False and result['folder']==row['folder']
    return row


ORACLE_PASS=re.compile(r'^test result: ok\. 1 passed; 0 failed;',re.M)
ORACLE_LINE=re.compile(r'file=(\S+) ordinal=(\d+) codec=\S+ demux=(\S+) backend=(\S+)')
QUIET_FULL=re.compile(r'completa em (/\S+\.log)')


def oracle_log_passes(text,ordinal,media):
    assert ORACLE_PASS.search(text),'oracle test did not pass'
    assert 'test result: FAILED' not in text and 'panicked' not in text
    # quiet-run may keep the PCM summary only in its full log.
    for path in QUIET_FULL.findall(text):
        try:text+=Path(path).read_text(errors='replace')
        except OSError:pass
    for match in ORACLE_LINE.finditer(text):
        assert (match[1],int(match[2]),match[3],match[4])==(str(media),ordinal,'native','native'),match[0]


def completed_oracle(root=AUDIO_ROOT,media=MATRIX):
    for folder in sorted(Path(root).glob('offline-oracle-*'),reverse=True):
        try:
            for ordinal in range(ORACLE_TRACKS):
                oracle_log_passes((folder/f'track-{ordinal}.log').read_text(errors='replace'),ordinal,media)
        except (OSError,AssertionError):
            continue
        return folder
    raise AssertionError('offline whole-file PCM oracle incomplete')


class AdvisoryActivity:
    """Guard watcher that records new real-session windows without aborting."""
    def __init__(self,activity,output):
        self.activity=activity;self.output=Path(output);self.watch=None;self.events=[];self.errors=[]
        try:self.watch=activity.Watch(output=self.output)
        except (OSError,ValueError,KeyError,AssertionError,subprocess.SubprocessError,activity.Unavailable) as error:
            self.errors.append(repr(error))
        self.publish('OBSERVING' if self.watch is not None else 'UNAVAILABLE')

    def publish(self,state,**extra):
        proof.save(self.output,dict(rule=self.activity.RULE,policy=ACTIVITY_POLICY,advisory=True,state=state,
            events=self.events,errors=self.errors,**extra))

    def check(self):
        if self.watch is None:return
        try:self.watch._drain()
        except (OSError,self.activity.Unavailable) as error:
            self.errors.append(repr(error));self.close();self.watch=None
            self.publish('UNAVAILABLE');return
        if len(self.watch.events)!=len(self.events):
            self.events=list(self.watch.events);self.publish('OBSERVING')

    def finish(self,command,*,guard_error=None):
        self.check();self.publish('CLOSED',guard_error=guard_error)
        return False

    def close(self):
        if self.watch is not None:self.watch.close()


def advisory_guard(guard,output):
    guard.new_activity_watch=functools.partial(AdvisoryActivity,guard.activity,output=Path(output))
    return guard


def record_activity(result_path,sidecar):
    if not (Path(result_path).exists() and Path(sidecar).exists()):return
    result=json.loads(Path(result_path).read_text());receipt=json.loads(Path(sidecar).read_text())
    result['real_session_activity']=dict(policy=receipt['policy'],receipt=str(sidecar),windows=len(receipt['events']),
        events=receipt['events'],errors=receipt['errors'])
    proof.save(Path(result_path),result)


def audio_services_stopped():
    for unit in AUDIO_UNITS:
        fields=dict(line.split('=',1) for line in audio.base.bounded_run('systemctl','--user','show',unit,
            '-p','MainPID','-p','ActiveState').stdout.splitlines() if '=' in line)
        assert fields.get('MainPID')=='0' and fields.get('ActiveState') in ('inactive','failed'),(unit,fields)


def require_capture(manifest,*,owns_isolate=False):
    try:
        native=json.loads(Path(manifest['audio_manifest']).read_text())
        audio.phase3_snapshot(native)
        state=json.loads((audio.OUT/'wait-state.json').read_text())
        catalog=audio.base.validate_catalog(json.loads((audio.OUT/'media.json').read_text()))
        completed_audio(state,native['sha256'],catalog,lambda path:json.loads(path.read_text()))
        audio_services_stopped()
        completed_oracle()
        suite=load('image_capture_suite','phase7-production-suite.py')
        result=json.loads(Path(manifest['production_state']).read_text())
        frozen=json.loads(Path(manifest['production_manifest']).read_text())
        assert result['state']=='PASSED' and result['candidate']==frozen['files'][frozen['binary']]
        assert len(result['passed'])==len(suite.CASES)
        assert [r['mode'] for r in result['passed']]==[r[0] for r in suite.CASES]
        for row in result['passed']:
            assert sha(row['result'])==row['sha256']
            suite.validate_report(row['mode'],json.loads(Path(row['result']).read_text()))
        assert result['different']==0 and result['equal']==sum(row[1] for row in suite.CASES)
        audio.base.require_no_probe()
        proof.require_gpu_available(owns_isolate=owns_isolate)
    except (OSError,KeyError,ValueError,TypeError,AssertionError,audio.base.episode.GpuUnavailable,subprocess.SubprocessError) as error:
        raise proof.GpuUnavailable('waiting for subtitle/audio/production proofs, physical display or isolated GPU') from error


def compare(first,second,difference):
    from PIL import Image,ImageChops
    a=Image.open(first).convert('RGB');b=Image.open(second).convert('RGB')
    assert a.size==b.size==(2560,1440)
    delta=ImageChops.difference(a,b)
    histogram=delta.histogram()
    mse=sum((i%256)**2*n for i,n in enumerate(histogram))/(a.width*a.height*3)
    maximum=max(hi for lo,hi in delta.getextrema())
    delta.point(lambda value:min(255,value*8)).save(difference)
    return dict(psnr_db=10*math.log10(255**2/mse) if mse else None,identical=mse==0,
                maximum_error_8bit=maximum,mean_squared_error=mse)


def gallery(folder,result):
    rows=[]
    for row in result['cases']:
        name=html.escape(row['id'])
        cells=''.join(f'<a href="shots/{name}-{suffix}.png"><img loading="lazy" src="shots/{name}-{suffix}.png" alt="{label}: {name}"></a>'
                      for suffix,label in [('rpv','RPV'),('mpv','mpv'),('difference','Diferença ×8')])
        value='idêntico' if row['identical'] else f"{row['psnr_db']:.3f} dB · pico {row['maximum_error_8bit']}"
        rows.append(f'<section><h2>{name} · {value}</h2><div>{cells}</div></section>')
    (folder/'index.html').write_text('<!doctype html><meta charset="utf-8"><title>Comparação de imagem</title>'
        '<style>body{background:#171717;color:#eee;font:16px system-ui;margin:24px}h1{font-size:24px}h2{font-size:16px;margin-top:32px}section div{display:grid;grid-template-columns:repeat(3,1fr);gap:8px}img{width:100%;height:auto}a{color:inherit}</style>'
        '<h1>Comparação de imagem</h1><p>RPV · mpv · diferença ×8</p>'+''.join(rows))


def finish_capture(cleanup,watch,result,save):
    cleanup_error=None
    kernel_error=None
    try:cleanup()
    except BaseException as error:
        cleanup_error=error;result.update(state='FAILED',cleanup_error=repr(error))
    try:watch.check()
    except BaseException as error:
        kernel_error=error;result.update(state='FAILED',kernel_error=repr(error))
    save(result)
    if kernel_error is not None:raise kernel_error
    if cleanup_error is not None:raise cleanup_error


def run_capture(manifest,folder):
    # Use the same owned isolate/policy/pinning implementation as the prior proofs.
    guardian=load('image_capture_kernel','phase7-offscreen-guard.py')
    watch=guardian.KernelWatch()
    owned=False;runtime=None
    result=dict(state='RUNNING',candidate=manifest['player_sha256'],cases=[])
    def check():require_capture(manifest,owns_isolate=owned);watch.check()
    def wait_for(predicate,seconds):
        deadline=time.monotonic()+seconds
        while not predicate():
            check();assert time.monotonic()<deadline,'capture timeout';time.sleep(.2)
    def player_log(name):
        log=proof.run('hypr-isolado','logs',name).stdout
        (folder/(name+'.log')).write_text(log)
        assert not any(word in log for word in ('VUID-','Validation Error','Vulkan validation error')),log
        return log
    validation=['RPV_TEST_AUDIO_CLOCK=1','RPV_VKVIDEO_VALIDATION=1','VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation',
        f'VK_LAYER_PATH={ROOT}/target/vulkan-validation/usr/share/vulkan/explicit_layer.d',
        f'LD_LIBRARY_PATH={ROOT}/target/vulkan-validation/usr/lib64']
    try:
        verify(manifest);check()
        try:proof.run(*proof.isolate_command(folder))
        except subprocess.CalledProcessError as error:
            if error.returncode==75:raise proof.GpuUnavailable('foreign isolate won admission') from error
            raise
        owned=True;runtime=Path((folder/'runtime.txt').read_text())
        proof.configure_compositors((runtime/'host.pid').read_text().strip(),folder)
        proof.highrate_mode(folder);check()
        for row in manifest['cases']:
            for renderer in ('rpv','mpv'):
                check();name=row['id']+'-'+renderer
                if renderer=='rpv':
                    state=folder/name;state.mkdir()
                    command=[manifest['player'],row['path'],'--image-quality','--duration','10','--log-timing',str(folder/(name+'.csv'))]
                    environment=validation+[f'XDG_STATE_HOME={state}']
                else:
                    command=['/usr/bin/mpv',*manifest['mpv_preset'],row['path']]
                    environment=validation
                proof.run('hypr-isolado','run',name,'--','sh','-c','renice -n 0 -p $$ >/dev/null || exit; exec "$@"',
                          'image-capture','env',*environment,*command)
                proof.run('hypr-isolado','wait',renderer,'20')
                ready=time.monotonic()+4
                wait_for(lambda:time.monotonic()>=ready,6)
                proof.run('hypr-isolado','shot',name,renderer)
                proof.run('hypr-isolado','key','-k','q');proof.run('hypr-isolado','wait-gone',renderer,'15')
                log=player_log(name)
                if renderer=='rpv':
                    assert 'rpv: image-quality=linear-float' in log
                    assert 'image-quality unsupported' not in log,'quality silently fell back'
                check()
            difference=folder/'shots'/(row['id']+'-difference.png')
            measured=compare(folder/'shots'/(row['id']+'-rpv.png'),folder/'shots'/(row['id']+'-mpv.png'),difference)
            result['cases'].append(dict(id=row['id'],**measured))
            proof.save(folder/'result.json',result)
        # The compatibility gate is independent of the new quality filters.
        result['compatibility']=[]
        for codec,mode in [('h264','auto'),('h264','no'),('hevc','auto'),('av1','auto')]:
            name=f'legacy-{codec}-{mode}';source=ROOT/'test-data'/f'{codec}.mkv';dump=folder/(name+'.bgra')
            state=folder/name;state.mkdir();check()
            proof.run('hypr-isolado','run',name,'--','sh','-c','renice -n 0 -p $$ >/dev/null || exit; exec "$@"','legacy-capture',
                'env',*validation,f'XDG_STATE_HOME={state}',manifest['player'],source,f'--hwdec={mode}','--dump-frame',dump,'--duration','10')
            proof.run('hypr-isolado','wait','rpv','20');wait_for(dump.exists,15)
            proof.run('hypr-isolado','shot',name,'rpv');proof.run('hypr-isolado','key','-k','q');proof.run('hypr-isolado','wait-gone','rpv','15')
            log=player_log(name);assert 'image-quality=' not in log
            uploaded=re.search(r'video uploaded_bytes=(\d+)',log);assert uploaded,'upload accounting missing'
            if mode=='auto':assert 'decoder=Vulkan' in log and int(uploaded[1])==0,'native decode/zero upload regressed'
            else:assert int(uploaded[1])>0,'software upload path was not exercised'
            oracle=subprocess.run(['nice','-n','19','taskset','-c','0-3','/usr/bin/ffmpeg','-v','error','-hwaccel','none','-threads','1',
                '-i',str(source),'-frames:v','1','-threads','1','-vf','scale=flags=neighbor,format=bgra','-f','rawvideo','-'],capture_output=True,check=True,timeout=30).stdout
            actual=dump.read_bytes();assert len(actual)==len(oracle) and actual
            mse=sum((a-b)**2 for i,(a,b) in enumerate(zip(actual,oracle)) if i%4!=3)/(len(actual)*.75)
            psnr=10*math.log10(255**2/mse) if mse else math.inf
            assert psnr>=45,(name,psnr)
            result['compatibility'].append(dict(name=name,psnr_db=psnr if math.isfinite(psnr) else None,identical=mse==0))
            check()
        verify(manifest);gallery(folder,result);result['state']='CAPTURED_REVIEW_REQUIRED'
    except BaseException as error:
        result.update(state='INTERRUPTED' if isinstance(error,(KeyboardInterrupt,proof.GpuUnavailable)) else 'FAILED',error=repr(error))
        raise
    finally:
        def owned_cleanup():
            nonlocal owned,runtime
            if not owned and (folder/'runtime.txt').exists():runtime=Path((folder/'runtime.txt').read_text());owned=runtime.is_dir()
            proof.cleanup(owned,runtime,folder)
        finish_capture(owned_cleanup,watch,result,
                       lambda value:proof.save(folder/'result.json',value))


def wait_main(manifest_path):
    manifest=json.loads(manifest_path.read_text())
    cpu=load('image_capture_cpu_watch','cpu-proof-guard.py')
    watch=cpu.FileWatch(manifest,manifest_path)
    window=load('image_capture_wait','wait-phase3-episodes.py').ReadyWindow()
    while True:
        for path in (ROOT/'target/GPU-XID-STOP',Path.home()/'.local/share/hypr-isolado/run/XID-ALERT'):
            assert not path.exists(),'Xid stop latch'
        watch.check()
        reason=None
        try:require_capture(manifest)
        except proof.GpuUnavailable as error:reason=str(error)
        ready=window.update(reason is None,time.monotonic())
        proof.save(OUT/'state.json',dict(state='WAITING',candidate=manifest['player_sha256'],reason=reason,
            time=datetime.datetime.now().astimezone().isoformat()))
        if not ready:time.sleep(5);continue
        folder=OUT/('attempt-'+uuid.uuid4().hex[:12]);folder.mkdir()
        result=folder/'result.json'
        proof.save(OUT/'state.json',dict(state='RUNNING',folder=str(folder),candidate=manifest['player_sha256']))
        wait=load('image_capture_process','wait-native-audio-episodes.py')
        original=wait.attempt_command
        def command(item,unit,output):
            args=original(dict(name='capture',duration=1800),unit,output)
            index=args.index(sys.executable)
            args=[word.replace('rpv-native-audio-wait.service','rpv-phase7-capture-wait.service') for word in args[:index]]
            return args+[sys.executable,str(Path(__file__).resolve()),'--run',str(manifest_path),str(folder)]
        wait.attempt_command=command
        code=wait.run_attempt({},result)
        outcome=json.loads(result.read_text()) if result.exists() else {}
        if outcome.get('state')=='FAILED':raise RuntimeError('capture failed: '+str(result))
        if code==75 or outcome.get('state')=='INTERRUPTED':window=load('image_capture_retry','wait-phase3-episodes.py').ReadyWindow();continue
        assert code==0 and outcome.get('state')=='CAPTURED_REVIEW_REQUIRED',outcome
        proof.save(OUT/'state.json',dict(state='CAPTURED_REVIEW_REQUIRED',folder=str(folder),candidate=manifest['player_sha256']))
        return


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prepare',type=Path)
    parser.add_argument('--wait',type=Path)
    parser.add_argument('--run',nargs=2,type=Path)
    args=parser.parse_args()
    signal.signal(signal.SIGTERM,proof.stop);signal.signal(signal.SIGINT,proof.stop)
    if args.prepare:return prepare(args.prepare)
    if args.wait:return wait_main(args.wait.resolve())
    assert args.run
    manifest_path,folder=args.run
    manifest=json.loads(manifest_path.read_text())
    require=lambda **kwargs:require_capture(manifest,**kwargs)
    if os.environ.get('RPV_PHASE7_CAPTURE_GUARDED')!='1':
        guard=load('image_capture_guard','phase3-screen-guard.py')
        guard.proof=types.SimpleNamespace(require_gpu_available=require,GpuUnavailable=proof.GpuUnavailable)
        sidecar=Path(folder)/ACTIVITY_FILE
        advisory_guard(guard,sidecar)
        os.environ['RPV_PHASE7_CAPTURE_GUARDED']='1'
        code=guard.run_guard([sys.executable,str(Path(__file__).resolve()),*sys.argv[1:]])
        record_activity(Path(folder)/'result.json',sidecar)
        return code
    verify(manifest)
    try:run_capture(manifest,folder)
    except proof.GpuUnavailable:return 75
    return 0


if __name__=='__main__':
    raise SystemExit(main())
