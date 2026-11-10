#!/usr/bin/env python3
"""Functional subtitle proof; persist failures before guarded cleanup can interrupt."""
import datetime,hashlib,importlib.util,json,os,signal,subprocess,sys,time
from pathlib import Path

GPU_TEST = 'gpu::subtitle::tests::gpu_texture_pressure_degrades_subtitles_and_keeps_presenting_video'


def run_functional(e,folder):
    R=e.ROOT;folder.mkdir(exist_ok=True)
    owned=False;runtime=None
    started=datetime.datetime.now().astimezone().isoformat(timespec='seconds')
    
    def kernel():
        log=e.run('journalctl','-k','--since',started).stdout
        (folder/'kernel.log').write_text(log)
        if 'xid' in log.lower():
            (R/'target/GPU-XID-STOP').write_text(log);raise RuntimeError('Xid')
    
    def env(state):
        return ['env','RPV_TEST_AUDIO_CLOCK=1',f'XDG_STATE_HOME={state}',
            f'VK_LAYER_PATH={R}/target/vulkan-validation/usr/share/vulkan/explicit_layer.d',
            f'LD_LIBRARY_PATH={R}/target/vulkan-validation/usr/lib64','RPV_VKVIDEO_VALIDATION=1',
            'VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation']
    
    def record_error(error, field):
        path=folder/'result.json'
        result=json.loads(path.read_text()) if path.exists() else {}
        interrupted=isinstance(error,(KeyboardInterrupt,e.GpuUnavailable))
        if result.get('state') not in ('FAILED','ERROR'):
            result['state']='INTERRUPTED' if interrupted else 'FAILED'
        result[field]=repr(error)
        e.save(path,result)
    
    try:
        e.require_gpu_available();kernel()
        candidate=json.loads((R/'target/phase3-8/startup-final-candidate/manifest.json').read_text());e.verify_candidate(candidate)
        test=Path(candidate.get('test_binary', R/'target/phase3-8/startup-final-candidate/rpv-tests'))
        assert str(test) in candidate['files'], 'functional test binary must be byte-pinned'
        listing=e.run(test,'--list','--ignored').stdout
        assert GPU_TEST+': test' in listing.splitlines(), 'required GPU test missing from binary target'
        try:
            e.run(*e.isolate_command(folder))
        except subprocess.CalledProcessError as error:
            if error.returncode == 75:
                raise e.GpuUnavailable('another isolated session owns the GPU') from error
            raise
        owned=True
        runtime=Path((folder/'runtime.txt').read_text());sid=(runtime/'host.pid').read_text().strip()
        e.configure_compositors(sid,folder);e.highrate_mode(folder);e.require_gpu_available(owns_isolate=True)
        marker=folder/'test-exit.txt'
        wrapper='import pathlib,subprocess,sys; r=subprocess.run(sys.argv[2:]); pathlib.Path(sys.argv[1]).write_text(str(r.returncode)); sys.exit(r.returncode)'
        e.run('hypr-isolado','run','mask-memory','--','sh','-c','renice -n 0 -p $$ >/dev/null || exit; exec "$@"','proof',
            *env(folder/'unit-state'),'python3','-c',wrapper,marker,'/home/pedro/.local/bin/quiet-run','--full',test,
            '--ignored','--exact',GPU_TEST,'--nocapture','--test-threads=1')
        deadline=time.monotonic()+60
        while not marker.exists():
            e.require_gpu_available(owns_isolate=True)
            assert time.monotonic()<deadline,'GPU unit timed out';time.sleep(.1)
        log=e.run('hypr-isolado','logs','mask-memory').stdout;(folder/'gpu-unit.log').write_text(log)
        assert marker.read_text()=='0',log
        assert 'accepted=8192 dropped=0' in log,log
        assert not any(x in log for x in ('VUID-','Validation Error','Vulkan validation error')),log
        old=R/'target/phase3-8/candidate/rpv';new=Path(candidate['binary'])
        cases=[('ass-old',old,'static.mkv'),('ass-new',new,'static.mkv'),('ass-libass',new,'libass.mkv'),('pgs-old',old,'pgs.mkv'),('pgs-new',new,'pgs.mkv')]
        for name,binary,fixture in cases:
            e.require_gpu_available(owns_isolate=True)
            state=folder/name;state.mkdir(exist_ok=True)
            e.run('hypr-isolado','run',name,'--','sh','-c','renice -n 0 -p $$ >/dev/null || exit; exec "$@"','proof',
                *env(state),binary,R/'target/phase3-subtitles/fixtures'/fixture,'--duration','15','--log-timing',folder/(name+'.csv'))
            e.run('hypr-isolado','wait','rpv','20')
            end=time.monotonic()+4
            while time.monotonic()<end:e.require_gpu_available(owns_isolate=True);time.sleep(.1)
            e.run('hypr-isolado','shot',name,'rpv')
            e.run('hypr-isolado','key','-k','q');e.run('hypr-isolado','wait-gone','rpv','15')
            log=e.run('hypr-isolado','logs',name).stdout;(folder/(name+'.log')).write_text(log)
            assert not any(x in log for x in ('VUID-','Validation Error','Vulkan validation error')),log
            assert 'degraded_frames=0 dropped_images=0' in log,log
            kernel()
        e.save(folder/'result.json',{'state':'PASSED','kind':'functional and static captures; no timing acceptance'})
    except BaseException as error:
        record_error(error,'error')
        raise
    finally:
        if not owned and (folder/'runtime.txt').exists():runtime=Path((folder/'runtime.txt').read_text());owned=runtime.is_dir()
        try:
            e.cleanup(owned,runtime,folder)
        except BaseException as error:
            record_error(error,'cleanup_error')
            raise
        finally:
            try:kernel()
            except BaseException as error:
                record_error(error,'kernel_error')
                raise


def exact_ass_pixels(sequence, candidate, folder):
    """Run the font-pinned CPU pixel guard before acquiring the display lease."""
    binary = Path(candidate['ass_pixel_test_binary'])
    assert str(binary) in candidate['files'], 'ASS pixel test must be byte-pinned'
    folder.mkdir(parents=True, exist_ok=False)
    command = [sys.executable, str(sequence.ROOT/'scripts/cpu-proof-guard.py'), '--heavy',
               sys.executable, str(Path(__file__).resolve()), '--ass-pixels-child',
               str(binary), candidate['files'][str(binary)], str(folder)]
    result = subprocess.run(command, text=True, capture_output=True)
    (folder/'guard.log').write_text(result.stdout + result.stderr)
    if result.returncode == 0:
        pixels = folder/'exact-pixels.json'
        assert pixels.exists(), 'ASS exact guard did not execute its frames'
        assert json.loads(pixels.read_text()) == {'frames':253,'different':0,'width':2560,'height':1440}, 'incomplete ASS exact pixels'
    receipt = {'state': 'PASSED' if result.returncode == 0 else ('INTERRUPTED' if result.returncode == 75 else 'FAILED'),
               'exit_code': result.returncode, 'candidate': candidate['sha256'],
               'test_binary': str(binary), 'test_sha256': candidate['files'][str(binary)],
               'kind': '253 exact RGBA opening frames plus libass ink comparison'}
    (folder/'result.json').write_text(json.dumps(receipt, indent=2))
    return result.returncode


def exact_ass_child(binary, expected, folder):
    spec=importlib.util.spec_from_file_location('ass_pixel_cpu_guard',Path(__file__).with_name('cpu-proof-guard.py'))
    cpu=importlib.util.module_from_spec(spec);spec.loader.exec_module(cpu)
    cpu.current_group()
    # Hash inside the admitted CPU job. Execute that same open ELF, so replacing
    # its pathname between verification and exec cannot substitute another file.
    with open(binary, 'rb') as file:
        assert hashlib.file_digest(file, 'sha256').hexdigest() == expected, 'ASS pixel binary changed'
        environment=dict(os.environ, RPV_KARAOKE_OUTPUT=folder)
        os.execve(file.fileno(), [binary, '--ignored', '--exact',
            'bokurano_opening_libass_and_exact_pixels', '--nocapture', '--test-threads=1'], environment)


def main(sequence=None):
    root=Path('/home/pedro/dev/active/rpv')
    if sequence is None:
        spec=importlib.util.spec_from_file_location('sequence',root/'scripts/phase3-startup-sequence.py')
        sequence=importlib.util.module_from_spec(spec);spec.loader.exec_module(sequence)
    sequence.verify()
    if os.environ.get('RPV_PHASE3_EPISODE_GUARDED') != '1':
        candidate=json.loads((root/'target/phase3-8/startup-final-candidate/manifest.json').read_text())
        pixel_folder=root/'target/phase3-8'/('opening-exact-'+str(time.time_ns()))
        code=exact_ass_pixels(sequence,candidate,pixel_folder)
        if code != 0:
            return code
        environment=dict(os.environ,RPV_PHASE3_EPISODE_GUARDED='1')
        os.execve(sys.executable,[sys.executable,str(sequence.TOOLS/'screen-guard.py'),
                                 sys.executable,str(Path(__file__).resolve())],environment)
    proof=sequence.load('functional_proof',sequence.TOOLS/'check-startup.py')
    signal.signal(signal.SIGINT,proof.stop);signal.signal(signal.SIGTERM,proof.stop)
    run_functional(proof,root/'target/phase3-8/startup-mask-final-visual')


if __name__=='__main__':
    if sys.argv[1:2] == ['--ass-pixels-child']:
        exact_ass_child(*sys.argv[2:])
    else:
        raise SystemExit(main())
