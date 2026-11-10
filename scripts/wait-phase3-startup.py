#!/usr/bin/python3
"""Wait for exclusive GPU availability, record one diagnostic, then stop."""
import datetime,importlib.util,json,os,signal,sys,time
from pathlib import Path
ROOT=Path('/home/pedro/dev/active/rpv')
HERE=ROOT/'target/phase3-8/startup-final-tools'

def load(name,path):
    spec=importlib.util.spec_from_file_location(name,path)
    module=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

def readiness(probe, watch):
    # Full byte verification happens in check-startup after exclusive admission.
    watch.check()
    probe.verify_tools()
    try:
        probe.require_gpu_available()
        return True, None
    except probe.GpuUnavailable as error:
        return False, str(error)


def main():
    probe=load('startup',HERE/'check-startup.py')
    cpu=load('startup_cpu',ROOT/'scripts/cpu-proof-guard.py')
    wait=load('phase3_wait',ROOT/'scripts/wait-phase3-episodes.py')
    state={'state':'WAITING','purpose':'unprofiled 120s original timing gate with ASS before integral',
           'candidate':json.loads((ROOT/'target/phase3-8/startup-final-candidate/manifest.json').read_text())['sha256'],
           'source':json.loads((ROOT/'target/phase3-8/startup-final-candidate/manifest.json').read_text())['source'],
           'manifest_sha256':os.environ['RPV_STARTUP_MANIFEST_SHA']}
    state_path=HERE/'wait-state.json'
    candidate_path=ROOT/'target/phase3-8/startup-final-candidate/manifest.json'
    watch=cpu.FileWatch(json.loads(candidate_path.read_text()),candidate_path)
    for sig in (signal.SIGINT,signal.SIGTERM):
        signal.signal(sig,probe.stop)
    try:
        while True:
            window=wait.ReadyWindow()
            while True:
                allowed,reason=readiness(probe,watch)
                now=time.monotonic()
                ready=window.update(allowed,now)
                state.update(state='WAITING',time=datetime.datetime.now().astimezone().isoformat(),reason=reason,
                             stable_seconds=0 if window.since is None else now-window.since)
                probe.save(state_path,state)
                if ready:break
                time.sleep(5)
            result=HERE/('profile-'+time.strftime('%Y%m%d-%H%M%S')+'-result.json')
            state.update(state='RUNNING',result=str(result))
            probe.save(state_path,state)
            code=wait.run_attempt(['env','RPV_STARTUP_MANIFEST_SHA='+os.environ['RPV_STARTUP_MANIFEST_SHA'],
                sys.executable,str(HERE/'check-startup.py'),'bokurano18',
                '--seconds','120','--result',str(result)],result)
            outcome=json.loads(result.read_text()) if result.exists() else None
            state.update(state='STOPPED',exit_code=code,outcome=outcome)
            probe.save(state_path,state)
            # Environment interruptions qualify again; measured failures and tool errors stop.
            if probe.retry_interruption(code,outcome):
                continue
            break
    except KeyboardInterrupt:
        state.update(state='INTERRUPTED')
        probe.save(state_path,state)
        raise


if __name__ == "__main__":
    main()
