#!/usr/bin/env python3
"""Reuse the frozen episode measurement with an additional native-audio gate."""
import datetime
import importlib.util
import json
import hashlib
import math
import subprocess
import os
from pathlib import Path
import re
import signal
import sys
import types

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'target/native-audio-integration/timing'


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, ROOT / 'scripts' / file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


episode = load('native_audio_episode_base', 'check-phase3-episode.py')
BASE_GPU_REQUIRE = episode.require_gpu_available


FAMILIES = dict(aac='Aac', ac3='Ac3', eac3='Eac3', flac='Flac', mp3='Mp3', mp2='Mp2',
                vorbis='Vorbis', opus='Opus', pcm='Other("pcm_s24le")', alac='Alac',
                dts='Dts', truehd='TrueHd', heaac='Aac')


def isolate_start(item):
    assert episode.START_ISOLATE.count('HI_TTL=1800') == 1
    return episode.START_ISOLATE.replace('HI_TTL=1800', f'HI_TTL={math.ceil(item["duration"]+600)}')


def validate_catalog(items):
    assert isinstance(items, list) and len(items) == len(FAMILIES), 'incomplete codec catalog'
    assert {item['name'] for item in items} == set(FAMILIES), 'missing/duplicate codec'
    assert len({(item['path'], item['audio']) for item in items}) == len(items), 'repeated audio source'
    for item in items:
        assert item['codec'] == FAMILIES[item['name']]
        if item['name'] in ('aac','heaac'):
            assert item['profile'] == ('HE-AAC' if item['name'] == 'heaac' else 'LC')
        assert type(item['audio']) is int and item['audio'] >= 0 and item['subtitle'] == -1
        assert Path(item['path']).is_absolute() and item['duration'] > 90 and item['video_duration'] > 90
        assert item['fps'] == '24000/1001'
        assert len(item['fingerprint']) == 2 and all(type(v) is int and v > 0 for v in item['fingerprint'])
        assert re.fullmatch('[a-f0-9]{64}', item['sha256'])
    return items


def bounded_run(*args, check=True):
    return subprocess.run([str(a) for a in args], capture_output=True, text=True, check=check, timeout=2)


def check_kernel(result):
    if 'xid' in result.stdout.lower():
        marker = ROOT / 'target/GPU-XID-STOP'
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text(result.stdout)
        raise RuntimeError('Xid: stop GPU work permanently')
    return result


def require_no_probe():
    try:
        result = bounded_run('pgrep', '-x', 'bb-probe', check=False)
        if result.returncode != 1:
            raise episode.GpuUnavailable('external GPU probe active or unreadable')
    except (OSError, subprocess.SubprocessError) as error:
        raise episode.GpuUnavailable('external GPU probe observation unavailable') from error


def source_hash(item):
    digest = hashlib.sha256()
    with Path(item['path']).open('rb') as source:
        for block in iter(lambda: source.read(1024*1024), b''):
            digest.update(block)
    assert digest.hexdigest() == item['sha256'], 'proof media content changed'


def verify_source(item, result_path, manifest=None):
    try:
        source_hash(item)
        if item.get('name') in ('aac','heaac'):
            result = subprocess.run(['/usr/bin/ffprobe','-v','error','-show_streams','-of','json',item['path']],
                                    capture_output=True,text=True,check=True,timeout=10)
            stream = next(s for s in json.loads(result.stdout)['streams'] if s['index'] == item['audio'])
            assert stream['codec_name'] == 'aac' and stream['profile'] == item['profile'], 'wrong AAC profile'
    except Exception as error:
        outcome = json.loads(result_path.read_text()) if result_path is not None and result_path.exists() else {}
        outcome.update(state='ERROR',error=repr(error),episode=item,baseline=False)
        if manifest is not None: outcome['candidate'] = manifest
        if result_path is not None: episode.save(result_path,outcome)
        if outcome.get('folder'): episode.save(Path(outcome['folder'])/'outcome.json',outcome)
        raise


def phase3_finished(state, candidate):
    try:
        expected = {(e, m) for e in ('bokurano18', 'guin14', 'orangetown03') for m in ('baseline', 'full')}
        rows = state['passed']
        return (state['state'] == 'PASSED' and state['candidate'] == candidate
                and len(rows) == 6 and all(row['folder'] for row in rows)
                and {(row['episode'], row['mode']) for row in rows} == expected)
    except (KeyError, TypeError, AttributeError):
        return False


def validate_audio_log(text, item):
    assert not any(word in text for word in ('VUID-', 'Validation Error', 'Vulkan validation error',
                                            'audio fallback', 'skipping corrupt compressed packet'))
    demux = re.findall(r'^rpv: demux=(\w+)$', text, re.MULTILINE)
    assert demux and all(value == 'native' for value in demux), 'container backend missing or bridged'
    assert item['subtitle'] == -1, 'audio proof must hide subtitles'
    uploads = re.findall(r'subtitle uploaded_bytes=(\d+)', text)
    assert uploads and all(int(n) == 0 for n in uploads), 'subtitles active or upload report absent'
    rows = re.findall(r'rpv: audio stream=(\d+) codec=(.+) backend=(\w+)', text)
    assert rows and rows[-1] == (str(item['audio']), item['codec'], 'native'), rows


def phase3_snapshot(manifest):
    state_path = ROOT / 'target/phase3-8/wait-state.json'
    try:
        before = json.loads(state_path.read_text())
        if before.get('state') in ('WAITING', 'FAILED'):
            assert before['candidate'] == manifest['phase3_candidate'] and before.get('child_pid') is None
            waiting = before['state'] == 'WAITING'
            if waiting:
                age = (datetime.datetime.now().astimezone() - datetime.datetime.fromisoformat(before['time'])).total_seconds()
                assert 0 <= age <= 10, 'stale phase 3.8 heartbeat'
            command = ['systemctl', '--user', 'show', 'rpv-phase3-8-wait.service',
                       '-p', 'ActiveState', '-p', 'MainPID', '-p', 'Result', '-p', 'InvocationID']
            status = bounded_run(*command).stdout
            fields = dict(line.split('=', 1) for line in status.splitlines() if '=' in line)
            if waiting:
                assert fields.get('ActiveState') == 'active' and int(fields['MainPID']) > 0
                assert fields.get('Result') == 'success' and fields.get('InvocationID')
            else:
                # A rejected, stopped subtitle run is not a GPU owner or an audio pass.
                assert fields.get('ActiveState') in ('inactive','failed') and fields.get('MainPID') == '0'
                assert fields.get('Result') in ('success','exit-code')
            phase2 = ROOT / 'target/phase2-dpms-supervisor'
            accepted = json.loads((phase2/'run/state.json').read_text())
            assert accepted.get('state') == 'ACCEPTED' and accepted.get('child_pid') is None
            observed = episode.availability_state()
            assert isinstance(observed, dict) and observed.get('state') == 'WAITING' and observed.get('child_pid') is None
            monitors = observed['monitors']
            expected = json.loads((phase2/'manifest.json').read_text())['monitors']
            assert len(expected) == 2 and len(set(expected)) == 2
            assert all(sum(m.get('name') == name for m in monitors) == 1 for name in expected)
            dark = all(m.get('disabled') is True or m.get('dpmsStatus') is False for m in monitors)
            assert dark or (not waiting and episode.gpu_allowed(observed, datetime.datetime.now().astimezone()))
            assert bounded_run(*command).stdout == status, 'phase 3.8 service restarted'
            after = json.loads(state_path.read_text())
            identity = lambda value: {k: v for k, v in value.items() if k not in ('time', 'stable_seconds')}
            assert identity(after) == identity(before), 'phase 3.8 started during admission'
            assert json.loads((phase2/'run/state.json').read_text()) == accepted
            # A screen-on transition ends this window before the 120-second
            # phase-3 qualification. hi_up's global lock arbitrates startup.
            return dict(state=before['state'], dark_window=dark, service=status, phase3=identity(before))
        plan_path = ROOT / 'docs/plans/2026-11-06-fase3-legendas.md'
        plan = plan_path.read_text()
        assert re.search(r'^- \[x\] 3\.8 ', plan, re.MULTILINE), 'phase 3.8 still open'
        before = json.loads(state_path.read_text())
        assert phase3_finished(before, manifest['phase3_candidate'])
        command = ['systemctl', '--user', 'show', 'rpv-phase3-8-wait.service',
                   '-p', 'ActiveState', '-p', 'MainPID', '-p', 'Result', '-p', 'InvocationID']
        status = bounded_run(*command).stdout
        fields = dict(line.split('=', 1) for line in status.splitlines() if '=' in line)
        assert all(fields.get(k) == v for k, v in dict(ActiveState='inactive', MainPID='0', Result='success').items())
        assert bounded_run(*command).stdout == status
        assert json.loads(state_path.read_text()) == before
        assert plan_path.read_text() == plan
        return before
    except (OSError, ValueError, TypeError, KeyError, AssertionError, episode.subprocess.SubprocessError) as error:
        raise episode.GpuUnavailable('phase 3.8 owns the GPU or no qualified dark window is available') from error


def require_audio_gpu(manifest, *, owns_isolate=False):
    require_no_probe()
    before = phase3_snapshot(manifest)
    if before.get('dark_window'):
        if ((ROOT/'target/GPU-XID-STOP').exists()
                or (Path.home()/'.local/share/hypr-isolado/run/XID-ALERT').exists()
                or (not owns_isolate and episode.isolated_busy())):
            raise episode.GpuUnavailable('Xid or isolated display occupied')
    else:
        BASE_GPU_REQUIRE(owns_isolate=owns_isolate)
    if phase3_snapshot(manifest) != before:
        raise episode.GpuUnavailable('phase 3.8 changed during admission')
    return before


def main():
    manifest = json.loads((OUT / 'candidate/manifest.json').read_text())
    episode.verify_candidate(manifest)
    catalog = validate_catalog(json.loads((OUT / 'media.json').read_text()))
    item = next(m for m in catalog if m['name'] == sys.argv[1])

    def require(*, owns_isolate=False):
        require_audio_gpu(manifest, owns_isolate=owns_isolate)
        stat = Path(item['path']).stat()
        assert [stat.st_size, stat.st_mtime_ns] == item['fingerprint'], 'proof media changed'

    episode.require_gpu_available = require
    try:
        require()
    except episode.GpuUnavailable:
        return 75
    if os.environ.get('RPV_NATIVE_AUDIO_GUARDED') != '1':
        guard = load('native_audio_screen_guard', 'phase3-screen-guard.py')
        guard.proof = types.SimpleNamespace(require_gpu_available=require, GpuUnavailable=episode.GpuUnavailable)
        os.environ['RPV_NATIVE_AUDIO_GUARDED'] = '1'
        return guard.run_guard([sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]])
    result_path = Path(sys.argv[sys.argv.index('--result')+1]) if '--result' in sys.argv else None
    verify_source(item,result_path,manifest)
    episode.START_ISOLATE = isolate_start(item)
    original_run = episode.run
    def checked_run(*args):
        result = original_run(*args)
        return check_kernel(result) if args[0] == "journalctl" else result
    episode.run = checked_run
    episode.OUT = OUT
    # Audio proofs hide subtitles; they do not certify subtitle fidelity/resources.
    episode.validate_subtitles = lambda log, baseline, threads: validate_audio_log(log, item)
    signal.signal(signal.SIGINT, episode.stop)
    signal.signal(signal.SIGTERM, episode.stop)
    result = episode.main()
    verify_source(item,result_path,manifest)
    return result


if __name__ == '__main__':
    sys.exit(main())
