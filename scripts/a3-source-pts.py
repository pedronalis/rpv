#!/usr/bin/python3
"""A.3 cadence against the source file's own PTS, exactly as 3.8 does.

The matrix file has real VFR gaps (90.966->91.021 s, 1291.929->1291.986 s); the
nominal 24000/1001 reference counts the player's correct longer holds as bad
cadence. Modes:
  <timing.csv> --fps F          checker: exec the frozen 3.8 checker with --source-pts
  --extract                     build the PTS oracle with 3.8's ffprobe command (CPU guard)
  --rejudge <folder>            recompute a recorded run's verdict; write a separate receipt
Loss, missing reports and the 10 ms total gate are unchanged.
"""
import datetime
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path('/home/pedro/dev/active/rpv')
OUT = ROOT/'target/native-audio-integration/timing-after-startup'
MATRIX = ROOT/'target/native-audio-integration/bokurano18-matrix.mkv'
# Frozen 3.8 checker (startup-final-candidate); source-PTS cadence since 57472a9.
CHECKER = ROOT/'target/phase3-8/startup-final-candidate/rpv-timing-check'
CHECKER_SHA = 'c6a62bb0954f844860ce104ae91dbff85f4e2c628f67e89c3889c9b0eed1bf60'
PTS_DIR = ROOT/'target/native-audio-integration/source-pts'
PTS = PTS_DIR/'bokurano18-matrix.txt'
PTS_MANIFEST = PTS_DIR/'manifest.json'
LOG = 'timing-check-source-pts.log'
RECEIPT = 'outcome-source-pts.json'
FPS = str(24000/1001)
METHOD = ('verdict recomputed on the recorded timing.csv with the source-PTS cadence reference (as 3.8); '
          'no new playback; loss/missing/10 ms gates unchanged')


def sha(path):
    with Path(path).open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def reference_for(csv, catalog):
    name = Path(csv).parent.name.split('-')[0]
    item = next((row for row in catalog if row['name'] == name), None)
    if item is None or item['path'] != str(MATRIX):
        raise SystemExit(f'no source PTS oracle for {name!r}')
    return PTS


def checker_command(argv, catalog):
    if '--source-pts' in argv or not argv:
        raise SystemExit('duplicate source oracle or missing CSV')
    return [str(CHECKER), *argv, '--source-pts', str(reference_for(Path(argv[0]), catalog))]


def microseconds(frames):
    values = []
    for frame in frames:
        try:
            values.append(round(float(frame['best_effort_timestamp_time'])*1e6))
        except (KeyError, ValueError) as error:
            raise AssertionError(f'frame without timestamp: {frame}') from error
    values.sort()
    assert len(values) >= 2 and values[0] >= 0 and all(a < b for a, b in zip(values, values[1:])), 'PTS not strictly increasing'
    return values


def extract():
    assert not PTS.exists() and not PTS_MANIFEST.exists(), 'oracle exists; inspect rather than overwrite'
    PTS_DIR.mkdir(parents=True, exist_ok=True)
    command = ['/usr/bin/ffprobe', '-v', 'error', '-threads', '4', '-select_streams', 'v:0', '-show_frames',
               '-show_entries', 'frame=best_effort_timestamp_time', '-of', 'json', str(MATRIX)]
    started = time.monotonic()
    probe = subprocess.run(command, capture_output=True, text=True, check=True, timeout=1800)
    values = microseconds(json.loads(probe.stdout)['frames'])
    PTS.write_text(''.join(f'{value}\n' for value in values))
    PTS.chmod(0o444)
    PTS_MANIFEST.write_text(json.dumps(dict(
        oracle='/usr/bin/ffprobe decoded best_effort_timestamp_time; never playback CSV (same command as target/phase3-8/source-pts)',
        files=dict(bokurano18_matrix=dict(path=str(PTS), sha256=sha(PTS), source_path=str(MATRIX), source_sha256=sha(MATRIX),
                                          frames=len(values), command=command, elapsed_seconds=time.monotonic()-started))), indent=2)+'\n')
    PTS_MANIFEST.chmod(0o444)
    print(f'{len(values)} source PTS; {sha(PTS)}')


def journal_xid(start, end):
    text = subprocess.run(['journalctl', '-k', '-o', 'cat', '--since', start, '--until', end],
                          capture_output=True, text=True, check=True, timeout=60).stdout
    latches = [str(p) for p in (ROOT/'target/GPU-XID-STOP', Path.home()/'.local/share/hypr-isolado/run/XID-ALERT') if p.exists()]
    return dict(since=start, until=end, xid=[line for line in text.splitlines() if 'Xid' in line], latches=latches)


def receipt(folder, code, *, checker, wrapper, reference, kernel):
    folder = Path(folder)
    raw = json.loads((folder/'outcome.json').read_text())
    assert raw['folder'] == str(folder) and raw['baseline'] is False
    # Only the cadence verdict is recomputed; any safety, cleanup or kernel failure stands.
    assert not any(raw.get(key) for key in ('error', 'cleanup_error', 'final_kernel_error', 'postcheck_error'))
    assert raw['state'] == 'PASSED' or (raw['state'] == 'FAILED' and raw['checker_exit'] != 0)
    assert not kernel.get('xid') and not kernel.get('latches'), 'kernel GPU fault during the recorded run'
    files = {str(folder/name): sha(folder/name) for name in ('timing.csv', 'timing-check.log', 'outcome.json', LOG)}
    return dict(raw, state='PASSED' if code == 0 else 'FAILED', checker_exit=code, rejudged=dict(
        method=METHOD, decision='Pedro 10/11 80/20; coordinator: the player held VFR gaps correctly',
        raw_outcome=str(folder/'outcome.json'), raw_state=raw['state'], raw_checker_exit=raw['checker_exit'],
        checker=str(checker), checker_sha256=sha(checker), wrapper=str(wrapper), wrapper_sha256=sha(wrapper),
        source_pts=str(reference), source_pts_sha256=sha(reference), log=str(folder/LOG), files=files, kernel=kernel,
        time=datetime.datetime.now().astimezone().isoformat()))


def verify_receipt(result):
    rejudged = result['rejudged']
    assert (result['state'] == 'PASSED') == (result['checker_exit'] == 0)
    pins = dict(rejudged['files'])
    pins.update({rejudged['checker']: rejudged['checker_sha256'], rejudged['wrapper']: rejudged['wrapper_sha256'],
                 rejudged['source_pts']: rejudged['source_pts_sha256']})
    for path, digest in pins.items():
        assert sha(path) == digest, f'rejudged input changed: {path}'


def rejudge(folder):
    folder = Path(folder).resolve()
    assert folder.parent == OUT and folder.name.startswith('aac-full-')
    assert not (folder/LOG).exists() and not (folder/RECEIPT).exists(), 'already rejudged; inspect rather than overwrite'
    check = subprocess.run(['/usr/bin/python3', str(Path(__file__).resolve()), str(folder/'timing.csv'), '--fps', FPS],
                           capture_output=True, text=True, timeout=300)
    (folder/LOG).write_text(check.stdout+check.stderr)
    raw = json.loads((folder/'outcome.json').read_text())
    start = datetime.datetime.fromisoformat(raw['started'])
    end = start+datetime.timedelta(seconds=raw['elapsed_seconds']+120)
    kernel = journal_xid(start.strftime('%Y-%m-%d %H:%M:%S'), end.strftime('%Y-%m-%d %H:%M:%S'))
    result = receipt(folder, check.returncode, checker=CHECKER, wrapper=Path(__file__).resolve(), reference=PTS, kernel=kernel)
    path = folder/RECEIPT
    path.write_text(json.dumps(result, indent=2)+'\n')
    path.chmod(0o444)
    print(check.stdout, end='')
    print(f'{folder.name}: {result["state"]} (raw {raw["state"]}/{raw["checker_exit"]}) receipt {sha(path)}')
    return check.returncode


def main(argv):
    if argv[:1] == ['--extract']:
        return extract()
    if argv[:1] == ['--rejudge']:
        return rejudge(argv[1])
    assert sha(CHECKER) == CHECKER_SHA, 'frozen 3.8 checker changed'
    manifest = json.loads(PTS_MANIFEST.read_text())['files']['bokurano18_matrix']
    assert sha(PTS) == manifest['sha256'], 'source PTS oracle changed'
    command = checker_command(argv, json.loads((OUT/'media.json').read_text()))
    os.execv(command[0], command)


if __name__ == '__main__':
    raise SystemExit(main(sys.argv[1:]))
