#!/usr/bin/env python3
"""Continue measured startup acceptance; never accept partial or interrupted proofs."""
import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid

ROOT = Path('/home/pedro/dev/active/rpv')
OUT = ROOT / 'target/phase3-8'
TOOLS = OUT / 'startup-final-tools'
SEQUENCE = OUT / 'startup-sequence'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


activity = load('sequence_real_session_activity', ROOT/'scripts/real-session-activity.py')


def verify():
    path = SEQUENCE / 'manifest.json'
    assert hashlib.sha256(path.read_bytes()).hexdigest() == os.environ['RPV_PHASE3_SEQUENCE_SHA']
    manifest = json.loads(path.read_text())
    for name, digest in manifest['files'].items():
        assert hashlib.sha256(Path(name).read_bytes()).hexdigest() == digest, name
    for name, frozen in manifest['inputs'].items():
        stat = Path(name).stat()
        assert stat.st_size == frozen['size'] and stat.st_mtime_ns == frozen['mtime_ns'], 'proof input changed: ' + name
    return manifest


def verify_input_bytes(manifest):
    for name, frozen in manifest['inputs'].items():
        digest = hashlib.sha256()
        with Path(name).open('rb') as source:
            for chunk in iter(lambda: source.read(8 * 1024 * 1024), b''):
                digest.update(chunk)
        assert digest.hexdigest() == frozen['sha256'], 'proof input bytes changed: ' + name


def verify_inputs_entrypoint():
    cpu = load('sequence_cpu_verify', ROOT/'scripts/cpu-proof-guard.py')
    cpu.current_group()
    verify_input_bytes(verify())
    proof = load('input_frozen_proof', TOOLS/'check-startup.py')
    proof.verify_candidate(json.loads((OUT/'startup-final-candidate/manifest.json').read_text()))


def admitted_input_verification():
    cpu = load('sequence_cpu_admission', ROOT/'scripts/cpu-proof-guard.py')
    while True:
        code = cpu.run_unit(cpu.heavy_command([sys.executable, str(Path(__file__).resolve()), '--verify-inputs']))
        if code != 75:
            assert code == 0, 'admitted input verification failed'
            return
        time.sleep(5)


def short_verdict(state, candidate):
    if state.get('state') in ('WAITING', 'RUNNING'):
        return 'pending'
    result = state.get('outcome') or {}
    if state.get('state') == 'STOPPED' and activity.interrupted(result):
        return 'pending'
    # The short waiter publishes STOPPED before requalifying a guard retry.
    # Preserve measured failures even if the guard subsequently returns 75.
    if (state.get('state') == 'STOPPED' and result.get('state') not in ('FAILED', 'ERROR')
            and (state.get('exit_code') == 75 or result.get('state') == 'INTERRUPTED')):
        return 'pending'
    valid = (state.get('state') == 'STOPPED' and state.get('exit_code') == 0
             and result.get('state') == 'PASSED' and result.get('checker_exit') == 0
             and result.get('candidate', {}).get('sha256') == candidate
             and 0 <= result.get('first_pts_us', -1) < 200_000
             and result.get('last_pts_us', -1) >= 119_750_000
             and result.get('elapsed_seconds', -1) >= 117
             and 160 <= result.get('measured_hz', -1) <= 170)
    return 'passed' if valid else 'failed'


def without_validation(command):
    command = list(command)
    if command[:3] != ['hypr-isolado', 'run', 'phase3']:
        return command
    at = command.index('env')
    keys = ('VK_INSTANCE_LAYERS', 'RPV_VKVIDEO_VALIDATION', 'VK_LAYER_PATH', 'LD_LIBRARY_PATH')
    end = at + 1
    while end < len(command) and '=' in str(command[end]):
        end += 1
    assignments = command[at + 1:end]
    assert any(str(value).startswith('RPV_VKVIDEO_VALIDATION=') for value in assignments)
    clean = [value for value in assignments if str(value).split('=', 1)[0] not in keys]
    unset = [word for key in keys for word in ('-u', key)]
    return command[:at + 1] + unset + clean + command[end:]


def functional_verdict(code, outcome):
    if activity.interrupted(outcome):
        return 'retry'
    if outcome.get('state') in ('FAILED', 'ERROR'):
        return 'failed'
    if code == 75 or outcome.get('state') == 'INTERRUPTED':
        return 'retry'
    return 'passed' if code == 0 and outcome.get('state') == 'PASSED' else 'failed'


def resource_window(outcome, rows):
    assert rows, 'empty resource measurement'
    origin = rows[0]['mono']
    window = [row for row in rows if 15 <= row['mono'] - origin <= 77]
    assert len(window) >= 2 and window[-1]['mono'] - window[0]['mono'] >= 55
    first, last = window[0], window[-1]
    elapsed = last['mono'] - first['mono']
    hz = outcome['clock_ticks_per_second']
    def main_ticks(row):
        return next(t['cpu_ticks'] for t in row['threads'] if t['tid'] == outcome['pid'])
    return {'window_wall_seconds': elapsed,
            'main_cpu_percent_one_core': 100 * (main_ticks(last) - main_ticks(first)) / hz / elapsed,
            'process_cpu_percent_one_core': 100 * (last['cpu_ticks'] - first['cpu_ticks']) / hz / elapsed,
            'peak_rss_kib_entire_run': max(row['VmRSS_kib'] for row in rows),
            'peak_swap_kib_entire_run': max(row.get('VmSwap_kib', 0) for row in rows)}


def resource_summary(state):
    results = []
    for item in state['validated_integrals']:
        folder = Path(item['folder'])
        results.append((folder, json.loads((folder / 'outcome.json').read_text()), 'enabled'))
    for item in state['completed']:
        if isinstance(item, dict) and 'normal_resources' in item:
            outcome = json.loads(Path(item['normal_resources']).read_text())
            results.append((Path(outcome['folder']), outcome, 'disabled'))
    measured = []
    for folder, outcome, validation in results:
        assert outcome['state'] == 'PASSED'
        if validation == 'enabled':
            candidate=json.loads((OUT/'startup-final-candidate/manifest.json').read_text())
            policy=load('resource_lineage',ROOT/'scripts/phase3-integral-lineage.py')
            row=next(row for row in state['validated_integrals'] if row['folder']==str(folder))
            policy.validate(row,outcome,state['candidate'],policy.load(candidate))
        else:
            assert outcome['candidate']['sha256'] == state['candidate']
        with (folder / 'resources.jsonl').open() as source:
            rows = [json.loads(line) for line in source]
        if validation == 'disabled':
            assert all(row.get('validation_layer_loaded') is False for row in rows)
        measured.append(dict(episode=outcome['episode']['name'], subtitles=not outcome['baseline'],
            validation=validation, folder=str(folder), candidate=outcome['candidate']['sha256'], historical=outcome['candidate']['sha256'] != state['candidate'], scope='integral' if outcome.get('integral') and not outcome['baseline'] else 'startup sample',
            **resource_window(outcome, rows)))
    assert len(measured) == 12
    (SEQUENCE / 'resource-summary.json').write_text(json.dumps({
        'method': 'CPU matched 15–77s from first resource sample; RSS/swap peak over each recorded run. Validation timings are integral, normal-use subtitle samples cover >=120 source seconds; baseline samples cover >=90.',
        'measurements': measured}, indent=2))


def save(state):
    temporary = SEQUENCE / 'state.tmp'
    temporary.write_text(json.dumps(dict(state, time=datetime.datetime.now().astimezone().isoformat()), indent=2))
    temporary.replace(SEQUENCE / 'state.json')


def run_child(command, label):
    # Prefix and BindsTo also cover grandchildren launched by the full waiter.
    unit = 'rpv-phase3-8-wait-sequence-' + label + '-' + uuid.uuid4().hex[:8]
    parent = next((line.rsplit('/', 1)[-1] for line in Path('/proc/self/cgroup').read_text().splitlines()
                   if line.rsplit('/', 1)[-1].endswith('.service')), None)
    if parent is None:
        raise RuntimeError('startup sequence must run in a private systemd .service, not a shell scope')
    launch = ['systemd-run', '--user', '--wait', '--pipe', '--collect', '--unit=' + unit,
              '--working-directory=' + str(ROOT), '-p', 'BindsTo=' + parent, '-p', 'After=' + parent,
              '-p', 'KillMode=control-group', '-p', 'Nice=19', '-p', 'MemoryMax=8G',
              '-p', 'MemorySwapMax=0', '-p', 'LimitMEMLOCK=4G', '-p', 'LimitRTPRIO=70', '-p', 'LimitNICE=39']
    for key in ('PATH', 'RPV_STARTUP_MANIFEST_SHA', 'RPV_PHASE3_SEQUENCE_SHA'):
        launch += ['--setenv=' + key + '=' + os.environ[key]]
    for key in ('RPV_PHASE3_RESUME', 'RPV_PHASE3_RESUME_RECEIPT'):
        if key in os.environ:launch += ['--setenv=' + key + '=' + os.environ[key]]
    launch += ['--setenv=PYTHONDONTWRITEBYTECODE=1']
    child = None
    cancelled = False
    def cancel(*_):
        nonlocal cancelled
        cancelled = True
    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    def stop_unit():
        subprocess.run(['systemctl', '--user', 'stop', unit], check=False, timeout=30)
    try:
        child = subprocess.Popen(launch + command, cwd=ROOT)
        while child.poll() is None:
            if cancelled:
                # Registration may still be in flight when cancellation arrives.
                stop_unit()
            verify()
            time.sleep(.2)
        if cancelled:
            raise KeyboardInterrupt
        return child.returncode
    finally:
        try:
            stop_unit()
            if child is not None:
                child.wait(timeout=30)
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig, handler)


def admission(proof, state):
    waiter = load('frozen_wait', TOOLS / 'wait-full.py')
    window = waiter.ReadyWindow()
    while True:
        verify()
        for alert in [ROOT / 'target/GPU-XID-STOP', Path.home() / '.local/share/hypr-isolado/run/XID-ALERT']:
            assert not alert.exists(), 'Xid alert: ' + str(alert)
        try:
            proof.require_gpu_available()
            allowed = True
        except proof.GpuUnavailable as error:
            allowed = False
            state['reason'] = str(error)
        now = time.monotonic()
        ready = window.update(allowed, now)
        state['stable_seconds'] = 0 if window.since is None else now - window.since
        save(state)
        if ready:
            return
        time.sleep(5)


def compare_captures(folder, candidate=None):
    from PIL import Image, ImageChops
    results = {}
    for codec in ('ass', 'pgs'):
        old_path=folder / 'shots' / (codec + '-old.png')
        if codec == 'ass' and candidate is not None and candidate.get('ass_reference'):
            old_path=Path(candidate['ass_reference'])
            assert str(old_path) in candidate['files'], 'ASS golden must be byte-pinned'
            assert hashlib.sha256(old_path.read_bytes()).hexdigest()==candidate['files'][str(old_path)], 'ASS golden changed'
        old = Image.open(old_path).convert('RGBA')
        new = Image.open(folder / 'shots' / (codec + '-new.png')).convert('RGBA')
        assert old.size == new.size == (2560, 1440)
        differences = ImageChops.difference(old, new)
        assert all(high == 0 for low, high in differences.getextrema()), codec + ' pixels changed'
        results[codec] = {'size': old.size, 'different_pixels': 0, 'maximum_error': 0}
        if codec == 'ass' and candidate is not None and candidate.get('ass_reference'):
            legacy=Image.open(folder/'shots/ass-old.png').convert('RGBA')
            delta=ImageChops.difference(legacy,new)
            results[codec].update(reference=str(old_path),reference_sha256=candidate['files'][str(old_path)],intentional_previous_delta_bbox=delta.getbbox(alpha_only=False))
            delta.save(folder/'ass-intentional-counter-fix-delta.png')
    (folder / 'pixel-comparison.json').write_text(json.dumps(results, indent=2))


def post_fix_prelude(candidate, read=lambda path:json.loads(Path(path).read_text())):
    policy=load('post_fix_lineage',ROOT/'scripts/phase3-integral-lineage.py')
    assert policy.load(candidate) is not None, 'post-fix continuation needs preserved receipt ledger'
    assert candidate.get('ass_reference') in candidate['files'], 'corrected ASS golden required'
    values={}
    for kind,baseline in (('short',False),('recheck',True)):
        path=candidate['post_fix_prerequisites'][kind]
        assert path in candidate['files'], 'post-fix prerequisite must be pinned'
        assert hashlib.sha256(Path(path).read_bytes()).hexdigest()==candidate['files'][path], 'post-fix receipt changed'
        outcome=read(path)
        assert outcome['state']=='PASSED' and outcome['checker_exit']==0 and outcome['candidate']['sha256']==candidate['sha256']
        assert outcome['episode']==next(item for item in json.loads((OUT/'media.json').read_text()) if item['name']=='guin14')
        assert outcome['baseline'] is baseline and outcome['integral'] is False
        assert outcome.get('validation_mode','enabled')=='enabled'
        assert 160 <= outcome.get('measured_hz',0) <= 170, 'post-fix refresh rate outside validated range'
        assert 0<=outcome['first_pts_us']<200_000 and outcome['last_pts_us']>=119_750_000 and outcome['elapsed_seconds']>=117
        values[kind]=path
    return values


def short_waiter_status():
    return subprocess.run(['systemctl','--user','show','rpv-phase3-8-wait-final-short.service',
        '-p','ActiveState','-p','MainPID','-p','InvocationID'],text=True,capture_output=True,check=True,timeout=2).stdout


def publish_post_fix_short(candidate, receipts):
    status=short_waiter_status()
    fields=dict(line.split('=',1) for line in status.splitlines() if '=' in line)
    assert fields.get('ActiveState')=='inactive' and fields.get('MainPID')=='0', 'short service is not inactive'
    assert receipts == post_fix_prelude(candidate), 'post-fix prerequisite selection changed'
    outcome=json.loads(Path(receipts['short']).read_text())
    current=dict(state='STOPPED',purpose='post-fix original 120s gate from the pinned Guin receipt',
                 candidate=candidate['sha256'],result=receipts['short'],exit_code=0,
                 child_pid=None,outcome=outcome,time=datetime.datetime.now().astimezone().isoformat())
    assert short_verdict(current,candidate['sha256']) == 'passed', 'new short state did not pass'
    path=TOOLS/'wait-state.json'
    original=path.read_bytes() if path.exists() else None
    assert short_waiter_status()==status, 'short service identity changed'
    if original is not None:
        previous=json.loads(original)
        assert previous.get('state') == 'STOPPED' and previous.get('child_pid') is None, 'short waiter is not stopped'
        if all(previous.get(key)==current[key] for key in ('candidate','result','exit_code','outcome')):
            return
        backup=path.with_name('wait-state.before-post-fix-'+uuid.uuid4().hex+'.json')
        with backup.open('xb') as output:output.write(original)
        current['previous_state']=str(backup)
        current['previous_state_sha256']=hashlib.sha256(original).hexdigest()
    temporary=path.with_name('wait-state.post-fix-tmp-'+uuid.uuid4().hex+'.json')
    with temporary.open('x') as output:json.dump(current,output,indent=2)
    temporary.replace(path)


def run_functional_proof(proof,state,candidate):
    visual=OUT/'startup-mask-final-visual'
    while True:
        state['state']='WAITING_FUNCTIONAL';admission(proof,state)
        if visual.exists():visual.rename(visual.with_name(visual.name+'-partial-'+uuid.uuid4().hex[:8]))
        state['state']='FUNCTIONAL_RUNNING';save(state)
        code=run_child([sys.executable,str(ROOT/'scripts/phase3-functional-subtitles.py')],'functional')
        outcome=json.loads((visual/'result.json').read_text()) if (visual/'result.json').exists() else {}
        verdict=functional_verdict(code,outcome)
        if verdict=='retry':continue
        assert verdict=='passed','functional check failed: '+repr(outcome)
        compare_captures(visual,candidate)
        return


def main():
    manifest = verify()
    admitted_input_verification()
    proof = load('frozen_proof', TOOLS / 'check-startup.py')
    candidate_path = OUT / 'startup-final-candidate/manifest.json'
    candidate = json.loads(candidate_path.read_text())
    resume = os.environ.get('RPV_PHASE3_RESUME') == '1'
    previous = json.loads((SEQUENCE / 'state.json').read_text()) if resume else {}
    state = {'state': 'WAITING_SHORT', 'candidate': candidate['sha256'], 'completed': []}
    if os.environ.get('RPV_PHASE3_POST_FIX') == '1':
        receipts=post_fix_prelude(candidate)
        publish_post_fix_short(candidate,receipts)
        state.update(completed=['120s validation timing'],short=json.loads(Path(receipts['short']).read_text())['folder'],guin_recheck=receipts['recheck'])
        os.environ['RPV_PHASE3_RESUME']='1'
        os.environ['RPV_PHASE3_RESUME_RECEIPT']=receipts['recheck']
        run_functional_proof(proof,state,candidate)
        state['completed'].append('functional and exact ASS/PGS pixels')
    elif resume:
        assert previous['candidate'] == candidate['sha256'], 'resume candidate changed'
        assert previous['completed'][:2] == ['120s validation timing', 'functional and exact ASS/PGS pixels']
        short = json.loads((TOOLS / 'wait-state.json').read_text())
        assert short_verdict(short, candidate['sha256']) == 'passed'
        visual = OUT / 'startup-mask-final-visual'
        outcome = json.loads((visual / 'result.json').read_text())
        assert functional_verdict(0, outcome) == 'passed'
        compare_captures(visual,candidate)
        state.update(completed=previous['completed'][:2], short=previous['short'])
        while True:
            state['state'] = 'WAITING_GUIN_RECHECK'
            admission(proof, state)
            result = SEQUENCE / ('guin14-recheck-' + uuid.uuid4().hex[:8] + '.json')
            state['state'] = 'GUIN_RECHECK_RUNNING'
            save(state)
            code = run_child([sys.executable, str(ROOT/'scripts/recheck-phase3-guin14.py'), '--result', str(result)], 'guin-recheck')
            outcome = json.loads(result.read_text()) if result.exists() else {}
            if proof.retry_interruption(code, outcome):
                continue
            assert code == 0 and outcome.get('state') == 'PASSED' and outcome['checker_exit'] == 0, 'Guin14 clean recheck failed: ' + str(result)
            assert outcome['last_pts_us'] >= 119_750_000 and outcome['elapsed_seconds'] >= 117
            state['guin_recheck'] = str(result)
            os.environ['RPV_PHASE3_RESUME_RECEIPT'] = str(result)
            break
    else:
        while True:
            verify()
            short = json.loads((TOOLS / 'wait-state.json').read_text())
            verdict = short_verdict(short, candidate['sha256'])
            assert verdict != 'failed', '120s proof did not pass: ' + repr(short)
            if verdict == 'passed':
                state['short'] = short['outcome']['folder']
                break
            status = subprocess.run(['systemctl', '--user', 'is-active', 'rpv-phase3-8-wait-final-short.service'], capture_output=True, timeout=2)
            assert status.returncode == 0, 'short waiter stopped without acceptance'
            save(state)
            time.sleep(5)
        state['completed'].append('120s validation timing')
        visual = OUT / 'startup-mask-final-visual'
        while True:
            state['state'] = 'WAITING_FUNCTIONAL'
            admission(proof, state)
            if visual.exists():
                visual.rename(visual.with_name(visual.name + '-partial-' + uuid.uuid4().hex[:8]))
            state['state'] = 'FUNCTIONAL_RUNNING'
            save(state)
            code = run_child([sys.executable, str(ROOT / 'scripts/phase3-functional-subtitles.py')], 'functional')
            outcome = json.loads((visual / 'result.json').read_text()) if (visual / 'result.json').exists() else {}
            verdict = functional_verdict(code, outcome)
            if verdict == 'retry':
                continue
            assert verdict == 'passed', 'functional check failed: ' + repr(outcome)
            compare_captures(visual,candidate)
            break
        state['completed'].append('functional and exact ASS/PGS pixels')
    canonical = OUT / 'candidate/manifest.json'
    if canonical.read_bytes() != candidate_path.read_bytes():
        assert hashlib.sha256(canonical.read_bytes()).hexdigest() == manifest['previous_candidate_manifest_sha256']
        canonical.with_name('manifest.before-startup-sequence-' + uuid.uuid4().hex[:8] + '.json').write_bytes(canonical.read_bytes())
        temporary = canonical.with_suffix('.sequence-tmp')
        temporary.write_bytes(candidate_path.read_bytes())
        temporary.replace(canonical)
    state['state'] = 'VALIDATED_INTEGRALS'
    save(state)
    assert run_child([sys.executable, str(TOOLS / 'wait-full.py')], 'integrals') == 0, 'integral waiter failed'
    full = json.loads((OUT / 'wait-state.json').read_text())
    assert full['state'] == 'PASSED' and len(full['passed']) == 6
    assert full['candidate'] == candidate['sha256']
    expected = {(item['name'], mode) for item in json.loads((OUT / 'media.json').read_text()) for mode in ('baseline', 'full')}
    assert {(item['episode'], item['mode']) for item in full['passed']} == expected
    state['validated_integrals'] = full['passed']
    state['completed'].append('3 validation integrals and baseline controls')
    for item in json.loads((OUT / 'media.json').read_text()):
        for baseline in (True, False):
            while True:
                state.update(state='WAITING_NORMAL_RESOURCES', episode=item['name'], baseline=baseline)
                admission(proof, state)
                result = SEQUENCE / ('normal-' + item['name'] + '-' + uuid.uuid4().hex[:8] + '.json')
                command = [sys.executable, str(ROOT / 'scripts/phase3-normal-resources.py'), item['name'], '--seconds', '120', '--result', str(result)]
                if baseline:
                    command.append('--baseline')
                state['state'] = 'NORMAL_RESOURCES_RUNNING'
                save(state)
                code = run_child(command, 'normal')
                outcome = json.loads(result.read_text()) if result.exists() else None
                if proof.retry_interruption(code, outcome):
                    continue
                assert code == 0 and outcome and outcome['state'] == 'PASSED', 'normal-use measurement failed'
                assert outcome['validation_mode'] == 'disabled'
                state['completed'].append({'normal_resources': str(result)})
                break
    resource_summary(state)
    admitted_input_verification()
    state['state'] = 'PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE'
    save(state)


if __name__ == '__main__':
    def stop(*_):
        raise KeyboardInterrupt
    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    try:
        if sys.argv[1:] == ['--verify-inputs']:
            verify_inputs_entrypoint()
        else:
            main()
    except BaseException as error:
        current = json.loads((SEQUENCE / 'state.json').read_text()) if (SEQUENCE / 'state.json').exists() else {}
        save(dict(current, state='INTERRUPTED' if isinstance(error, KeyboardInterrupt) else 'FAILED', error=repr(error)))
        raise
