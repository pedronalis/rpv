#!/usr/bin/env python3
"""Versioned audio proof admission after the pinned subtitle startup sequence.

The original audio candidate and its helpers remain immutable. This adapter
changes only the ordering receipt, not the player, timing gate or audio oracle.
"""
import hashlib
import importlib.util
import json
from pathlib import Path
import signal
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'target/native-audio-integration/timing-after-startup'
SEQUENCE = ROOT / 'target/phase3-8/startup-sequence'
UNIT = 'rpv-phase3-8-wait-sequence.service'


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, ROOT / 'scripts' / file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


base = load('native_after_startup_base', 'check-native-audio-episode.py')
policy = load('integral_lineage', 'phase3-integral-lineage.py')


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def completed_sequence(state, full, resources, candidate, read, ledger=None):
    """Validate the recorded experiment, without claiming phase-3 acceptance."""
    assert state['state'] == 'PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE'
    assert state['candidate'] == candidate and state.get('child_pid') is None
    assert base.phase3_finished(full, candidate)
    assert state['validated_integrals'] == full['passed']
    required = {'120s validation timing', 'functional and exact ASS/PGS pixels',
                '3 validation integrals and baseline controls'}
    assert required <= {row for row in state['completed'] if isinstance(row, str)}
    receipts = {}
    resource_folders = {}
    resource_candidates = {}
    expected = {(name, mode) for name in ('bokurano18', 'guin14', 'orangetown03') for mode in ('baseline', 'full')}
    for row in full['passed']:
        path = Path(row['folder']) / 'outcome.json'
        outcome = read(path)
        assert outcome['state'] == 'PASSED' and outcome['checker_exit'] == 0
        assert outcome.get('integral') is True
        # Pinned legacy timing runner always enables the layer, without this field.
        assert outcome.get('validation_mode','enabled') == 'enabled'
        policy.validate(row, outcome, candidate, ledger)
        assert outcome['episode']['name'] == row['episode']
        assert outcome['baseline'] is (row['mode'] == 'baseline')
        assert outcome['folder'] == row['folder']
        assert 160 <= outcome['measured_hz'] <= 170
        receipts[str(path)] = outcome
        resource_folders[(row['episode'],not outcome['baseline'],'enabled')] = outcome['folder']
        resource_candidates[(row['episode'],not outcome['baseline'],'enabled')] = outcome['candidate']['sha256']
    normals = [row['normal_resources'] for row in state['completed'] if isinstance(row, dict) and 'normal_resources' in row]
    assert len(normals) == 6 and len(set(normals)) == 6
    seen = set()
    for path in normals:
        outcome = read(Path(path))
        assert outcome['state'] == 'PASSED' and outcome['validation_mode'] == 'disabled'
        assert outcome['checker_exit'] == 0 and outcome['integral'] is False
        assert outcome['candidate']['sha256'] == candidate
        pair = (outcome['episode']['name'], 'baseline' if outcome['baseline'] else 'full')
        assert pair not in seen
        seen.add(pair)
        receipts[str(path)] = outcome
        resource_folders[(outcome['episode']['name'],not outcome['baseline'],'disabled')] = outcome['folder']
        resource_candidates[(outcome['episode']['name'],not outcome['baseline'],'disabled')] = outcome['candidate']['sha256']
    assert seen == expected
    rows = resources['measurements']
    assert len(rows) == 12
    assert {(row['episode'], row['subtitles'], row['validation']) for row in rows} == {
        (name, subtitles, validation) for name in ('bokurano18','guin14','orangetown03')
        for subtitles in (True, False) for validation in ('enabled', 'disabled')}
    assert all(row['window_wall_seconds'] >= 55 for row in rows)
    assert all(row['folder'] == resource_folders[(row['episode'],row['subtitles'],row['validation'])] for row in rows)
    if ledger is not None:
        for row in rows:
            actual = resource_candidates[(row['episode'],row['subtitles'],row['validation'])]
            assert row['candidate'] == actual, 'resource report relabels candidate'
            assert row['historical'] is (actual != candidate), 'resource history label changed'
    return receipts


def service_status():
    return base.bounded_run('systemctl', '--user', 'show', UNIT, '-p', 'ActiveState',
                            '-p', 'MainPID', '-p', 'Result', '-p', 'InvocationID').stdout


def phase3_snapshot(manifest):
    try:
        state = json.loads((SEQUENCE / 'state.json').read_text())
        assert state.get('state') == 'PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE'
        status = service_status()
        fields = dict(line.split('=',1) for line in status.splitlines() if '=' in line)
        assert all(fields.get(k) == v for k,v in dict(ActiveState='inactive',MainPID='0',Result='success').items())
        full_path = ROOT / 'target/phase3-8/wait-state.json'
        resource_path = SEQUENCE / 'resource-summary.json'
        full = json.loads(full_path.read_text())
        resources = json.loads(resource_path.read_text())
        read = lambda p: json.loads(p.read_text())
        canonical = ROOT / 'target/phase3-8/candidate/manifest.json'
        assert digest(canonical) == manifest['phase3_manifest_sha256']
        ledger=policy.load(json.loads(canonical.read_text()))
        receipts = completed_sequence(state, full, resources, manifest['phase3_candidate'], read, ledger)
        canonical = ROOT / 'target/phase3-8/candidate/manifest.json'
        assert digest(canonical) == manifest['phase3_manifest_sha256']
        # No heartbeat exemption while waiting: phase 3 must finish and stop first.
        assert service_status() == status
        assert json.loads((SEQUENCE / 'state.json').read_text()) == state
        assert read(full_path) == full and read(resource_path) == resources
        assert all(read(Path(path)) == value for path,value in receipts.items())
        return dict(state='SUBTITLE_PROOFS_FINISHED',candidate=state['candidate'],service=status,
                    receipt=hashlib.sha256(json.dumps([state,full,resources,receipts],sort_keys=True).encode()).hexdigest())
    except (OSError,ValueError,KeyError,TypeError,AssertionError,subprocess.SubprocessError) as error:
        raise base.episode.GpuUnavailable('waiting for complete pinned subtitle sequence and stopped service') from error


def configure():
    base.OUT = OUT
    base.phase3_snapshot = phase3_snapshot
    # The existing proof's child dispatch must re-enter this versioned adapter.
    base.__file__ = str(Path(__file__).resolve())
    return base


def wait_main():
    wait = load('native_after_startup_wait', 'wait-native-audio-episodes.py')
    wait.proof = configure()
    wait.OUT = OUT
    original = wait.attempt_command
    def attempt_command(*args):
        command = original(*args)
        before = str(ROOT / 'scripts/check-native-audio-episode.py')
        assert command.count(before) == 1
        return [str(Path(__file__).resolve()) if word == before else word for word in command]
    wait.attempt_command = attempt_command
    signal.signal(signal.SIGTERM,base.episode.stop)
    try:
        wait.main()
    except BaseException as error:
        path = OUT / 'wait-state.json'
        state = json.loads(path.read_text()) if path.exists() else {}
        state.update(state='FAILED' if state.get('state') == 'FAILED' else
                     ('INTERRUPTED' if isinstance(error,KeyboardInterrupt) else 'ERROR'),error=repr(error))
        base.episode.save(path,state)
        raise


if __name__ == '__main__':
    if sys.argv[1:] == ['--wait']:
        wait_main()
    else:
        raise SystemExit(configure().main())
