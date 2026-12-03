#!/usr/bin/env python3
"""Measure one phase-3 episode. Invoke directly: it arms its own DPMS guard."""
import argparse
import csv
import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import signal
import re
import subprocess
import sys
import statistics
import time

spec = importlib.util.spec_from_file_location('real_display', Path(__file__).with_name('real-display.py'))
real_display = importlib.util.module_from_spec(spec)
spec.loader.exec_module(real_display)

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'target/phase3-8'


def gpu_allowed(state, now):
    try:
        stamp = datetime.datetime.fromisoformat(state['time'])
        return (abs((now - stamp).total_seconds()) < 5
                and state['state'] == 'WAITING' and state.get('child_pid') is None
                and any(m.get('dpmsStatus') is True and m.get('disabled', False) is False
                        for m in state.get('monitors', [])))
    except (KeyError, TypeError, ValueError, AttributeError):
        return False


class GpuUnavailable(RuntimeError):
    """The protected proof owns the GPU, or its availability cannot be observed."""


def isolated_busy():
    try:
        result = subprocess.run(['hypr-isolado', 'status'], capture_output=True, timeout=2)
        # The CLI returns 1 for no live isolate. Unknown failures stay closed.
        return result.returncode != 1
    except (OSError, subprocess.SubprocessError):
        return True


def observe_physical_monitors():
    environment = dict(os.environ, **real_display.display_environment(ROOT))
    observed = subprocess.run(['hyprctl', '-j', 'monitors', 'all'], env=environment,
                              text=True, capture_output=True, check=True, timeout=2)
    return json.loads(observed.stdout)


def availability_state():
    state_path = ROOT/'target/phase2-dpms-supervisor/run/state.json'
    try:
        if state_path.exists():
            state = json.loads(state_path.read_text())
            if isinstance(state, dict) and state.get('state') == 'ACCEPTED' and state.get('child_pid') is None:
                # A completed supervisor no longer publishes DPMS heartbeats. Verify
                # it really stopped, then observe the physical outputs ourselves.
                command = ['systemctl', '--user', 'show', 'rpv-phase2-dpms-proof.service',
                           '-p', 'ActiveState', '-p', 'MainPID', '-p', 'Result', '-p', 'InvocationID']
                status = subprocess.run(command,
                                        text=True, capture_output=True, check=True, timeout=2)
                fields = dict(line.split('=', 1) for line in status.stdout.splitlines() if '=' in line)
                if any(fields.get(key) != value for key, value in
                       {'ActiveState':'inactive', 'MainPID':'0', 'Result':'success'}.items()):
                    return None
                monitors = observe_physical_monitors()
                after = subprocess.run(command, text=True, capture_output=True, check=True, timeout=2)
                if after.stdout != status.stdout or state != json.loads(state_path.read_text()):
                    return None
                state = dict(state, state='WAITING', monitors=monitors,
                             time=datetime.datetime.now().astimezone().isoformat())
            return state
        command = ['systemctl', '--user', 'show', 'rpv-phase2-dpms-proof.service',
                   '-p', 'ActiveState', '-p', 'MainPID', '-p', 'Result', '-p', 'LoadState', '-p', 'InvocationID']
        status = subprocess.run(command, text=True, capture_output=True, check=True, timeout=2)
        fields = dict(line.split('=', 1) for line in status.stdout.splitlines() if '=' in line)
        quiescent = (fields.get('LoadState') == 'not-found'
                     or (fields.get('ActiveState') == 'inactive'
                         and fields.get('MainPID') == '0'
                         and fields.get('Result') == 'success'))
        if not quiescent:
            return None
        monitors = observe_physical_monitors()
        after = subprocess.run(command, text=True, capture_output=True, check=True, timeout=2)
        if after.stdout != status.stdout or state_path.exists():
            return None
        return {
            'state': 'WAITING',
            'child_pid': None,
            'monitors': monitors,
            'time': datetime.datetime.now().astimezone().isoformat(),
        }
    except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
        return None


def require_gpu_available(*, owns_isolate=False):
    state = availability_state()
    if (owns_isolate and isinstance(state, dict) and state.get('state') == 'WAITING'
            and state.get('child_pid') is None and state.get('monitors') is None
            and state.get('error') == 'isolated Hyprland in use by another session'):
        # Phase 2 resets its dark qualification for our isolate too. Keep its
        # state/child/freshness gate, but observe real DPMS independently here.
        try:
            state = dict(state, monitors=observe_physical_monitors())
        except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError) as error:
            raise GpuUnavailable('physical DPMS observation unavailable') from error
    if (not gpu_allowed(state, datetime.datetime.now().astimezone())
            or (ROOT / 'target/GPU-XID-STOP').exists()
            or Path('/home/pedro/dev/active/rpv/target/GPU-XID-STOP').exists()
            or (Path.home() / '.local/share/hypr-isolado/run/XID-ALERT').exists()):
        raise GpuUnavailable('GPU unavailable: supervisor active, displays dark, stale state or Xid')
    if not owns_isolate and isolated_busy():
        raise GpuUnavailable('isolated display is occupied or its state is unreadable')


def run(*args):
    return subprocess.run([str(a) for a in args], capture_output=True, text=True, check=True)


def save(path, value):
    tmp = path.with_suffix('.tmp')
    tmp.write_text(json.dumps(value, indent=2))
    tmp.replace(path)


def publish_outcome(folder, outcome, result_path=None):
    save(folder / 'outcome.json', outcome)
    if result_path is not None:
        save(result_path, outcome)
    save(OUT / 'status.json', outcome)


def stop(*_):
    raise KeyboardInterrupt


def resource(pid):
    proc = Path('/proc') / str(pid)
    stat = (proc / 'stat').read_text().rsplit(') ', 1)[1].split()
    status = {}
    for line in (proc / 'status').read_text().splitlines():
        key, _, value = line.partition(':')
        if key in ('VmRSS', 'VmSwap', 'VmHWM', 'VmSize'):
            status[key + '_kib'] = int(value.split()[0])
    threads = []
    for task in (proc / 'task').iterdir():
        try:
            fields = (task / 'stat').read_text().rsplit(') ', 1)[1].split()
            threads.append({'tid': int(task.name), 'name': (task / 'comm').read_text().strip(),
                            'nice': int(fields[16]), 'cpu_ticks': int(fields[11]) + int(fields[12])})
        except FileNotFoundError:
            continue
    return dict(status, time=datetime.datetime.now().astimezone().isoformat(),
                mono=time.monotonic(), cpu_ticks=int(stat[11]) + int(stat[12]),
                nice=int(stat[16]), threads=threads,
                loadavg=Path('/proc/loadavg').read_text().strip(),
                cpu_pressure=Path('/proc/pressure/cpu').read_text().strip(),
                memory_pressure=Path('/proc/pressure/memory').read_text().strip())


def validate_refresh(actual):
    intervals = [b-a for a,b in zip(actual,actual[1:]) if b>a]
    assert len(intervals) >= 3, 'not enough actual presentation timestamps'
    hz = 1e9/statistics.median(intervals)
    assert 160 <= hz <= 170, f'wrong measured refresh rate: {hz:.3f} Hz'
    return hz


def validate_coverage(pts, baseline, duration, elapsed):
    assert pts and min(pts) < 200_000, 'did not start at episode beginning'
    target = 90 if baseline else duration
    assert max(pts) >= (target - .25) * 1e6, 'incomplete episode coverage'
    assert elapsed >= target - 3, 'episode ran faster than real time'


def validate_subtitles(log, baseline, threads):
    assert not any(s in log for s in ('VUID-', 'Validation Error', 'Vulkan validation error'))
    if baseline:
        uploads = re.findall(r'subtitle uploaded_bytes=(\d+)', log)
        assert uploads and int(uploads[-1]) == 0, 'baseline still uploaded subtitles'
        return
    assert 'subtitles disabled' not in log
    assert {'rpv-subtitles', 'rpv-raster'} <= threads
    counts = re.findall(r'subtitle degraded_frames=(\d+) dropped_images=(\d+)', log)
    assert counts and all(int(f) == 0 and int(i) == 0 for f, i in counts), counts
    uploads = re.findall(r'subtitle uploaded_bytes=(\d+)', log)
    assert uploads and int(uploads[-1]) > 0, 'no subtitle uploaded during full episode'


def cleanup(owned, runtime, folder):
    if owned:
        if runtime is None:
            runtime = Path((folder / 'runtime.txt').read_text())
        try:
            if runtime is not None:
                for path in (runtime / 'logs').glob('*.log'):
                    (folder / ('raw-' + path.name)).write_bytes(path.read_bytes())
        finally:
            run('bash', '-c', 'source "$1" || exit; [ -f "$2/state.env" ] || exit 0; '
                'source "$2/state.env" || exit; [ "$HI" = "$2" ] || exit 1; hi_down',
                'phase3-cleanup', ISOLATE_LIBRARY, runtime)


ISOLATE_LIBRARY = Path.home() / '.local/share/hypr-isolado/hypr-isolado.sh'
START_ISOLATE = r'''source "$1" || exit
_hi_load 2>/dev/null && exit 75
trap '[ -z "${HI:-}" ] || hi_down' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export HI_OUT_DIR="$2/shots" HI_BIND="$3" HI_TTL=1800 HI_LOCK_WAIT=0
hi_up 2560x1440 || exit
printf '%s' "$HI" > "$2/runtime.txt" || exit
trap - EXIT INT TERM
'''


def isolate_command(folder):
    return ['env', f'LD_PRELOAD={ROOT}/target/libphase2-compositor-pin.so',
            'bash', '-c', START_ISOLATE, 'phase3-isolate', str(ISOLATE_LIBRARY), str(folder), str(ROOT)]


def highrate_mode(folder):
    import importlib.util
    path = ROOT / 'scripts/phase3-output-mode.py'
    spec = importlib.util.spec_from_file_location('isolated_output_mode', path)
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)
    helper.configure(folder, run, ROOT / 'target/phase2-dpms-supervisor/frozen/highrate-mode.py')


def configure_compositors(sid, folder):
    targets = {}
    for line in run('ps', '--sid', sid, '-o', 'pid=,comm=').stdout.splitlines():
        pid, name = line.split()
        if name in ('cage', 'Hyprland'):
            assert os.getsid(int(pid)) == int(sid), 'compositor left the owned session'
            targets[name] = pid
    before = {name: run('chrt', '-p', pid).stdout for name, pid in targets.items()}
    save(folder / 'policies-before.json', before)
    assert targets.keys() >= {'cage', 'Hyprland'}, before
    deadline = time.monotonic() + 5
    while True:
        for pid in targets.values():
            assert os.getsid(int(pid)) == int(sid), 'compositor left the owned session'
            for task in (Path('/proc') / pid / 'task').iterdir():
                try:
                    tid = int(task.name)
                    if (os.sched_getscheduler(tid) != os.SCHED_RR
                            or os.sched_getparam(tid).sched_priority != 1):
                        try:
                            run('chrt', '-r', '-p', '1', tid)
                        except subprocess.CalledProcessError:
                            if task.exists():
                                raise  # Live-thread failures, including EPERM, are fatal.
                except ProcessLookupError:
                    continue  # A thread may exit during compositor startup.
        # A thread created by an unconfigured parent after the first snapshot
        # must also be fixed. Once all parents have RR1, new threads inherit it.
        threads = {}
        for name, pid in targets.items():
            for task in (Path('/proc') / pid / 'task').iterdir():
                try:
                    tid = int(task.name)
                    threads[str(tid)] = {'name': name, 'policy': os.sched_getscheduler(tid),
                                         'priority': os.sched_getparam(tid).sched_priority}
                except ProcessLookupError:
                    continue
        save(folder / 'policies-threads.json', threads)
        if threads and all(t['policy'] == os.SCHED_RR and t['priority'] == 1
                           for t in threads.values()):
            break
        assert time.monotonic() < deadline, threads
    policies = {name: run('chrt', '-p', pid).stdout for name, pid in targets.items()}
    save(folder / 'policies.json', policies)


def verify_candidate(manifest):
    binary = Path(manifest['binary'])
    assert hashlib.sha256(binary.read_bytes()).hexdigest() == manifest['sha256']
    for name, expected in manifest['files'].items():
        assert hashlib.sha256(Path(name).read_bytes()).hexdigest() == expected, f'changed frozen artifact: {name}'
    return binary


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('episode')
    parser.add_argument('--baseline', action='store_true')
    parser.add_argument('--result', type=Path, help='unique per-attempt outcome path')
    args = parser.parse_args()
    try:
        require_gpu_available()
    except GpuUnavailable:
        return 75
    media = next(m for m in json.loads((OUT / 'media.json').read_text()) if m['name'] == args.episode)
    assert not Path(media['path']).with_suffix('.srt').exists(), 'external SRT overrides track hiding'
    manifest = json.loads((OUT / 'candidate/manifest.json').read_text())
    binary = verify_candidate(manifest)
    mode = 'baseline' if args.baseline else 'full'
    folder = OUT / (args.episode + '-' + mode + '-' + time.strftime('%Y%m%d-%H%M%S'))
    folder.mkdir()
    started = datetime.datetime.now().astimezone().isoformat(timespec='seconds')
    owned = False
    runtime = None
    outcome = {'state': 'STARTING', 'episode': media, 'baseline': args.baseline,
               'folder': str(folder), 'started': started, 'candidate': manifest,
               'clock_ticks_per_second': os.sysconf('SC_CLK_TCK')}
    publish_outcome(folder, outcome, args.result)

    def kernel():
        log = run('journalctl', '-k', '--since', started).stdout
        if 'xid' in log.lower():
            (OUT.parent / 'GPU-XID-STOP').write_text(log)
            raise RuntimeError('Xid: stop GPU work permanently')

    try:
        kernel()
        try:
            run(*isolate_command(folder))
        except subprocess.CalledProcessError as error:
            if error.returncode == 75:
                raise GpuUnavailable('another isolated session owns the GPU') from error
            raise
        owned = True
        runtime = Path((folder / 'runtime.txt').read_text())
        assert str(runtime).startswith('/tmp/hypr-isolado-')
        sid = (runtime / 'host.pid').read_text().strip()
        configure_compositors(sid, folder)
        highrate_mode(folder)
        require_gpu_available(owns_isolate=True)
        state = folder / 'state'
        (state / 'rpv').mkdir(parents=True)
        sub = -1 if args.baseline else media['subtitle']
        (state / 'rpv/posicoes.tsv').write_text(f"{media['path']}\t0.000000\t{media['audio']}\t{sub}\n")
        exit_file = folder / 'player-exit.txt'
        wrapper = ('import subprocess,sys,pathlib; r=subprocess.run(sys.argv[2:]); '
                   'p=pathlib.Path(sys.argv[1]); t=p.with_suffix(".tmp"); '
                   't.write_text(str(r.returncode)); t.replace(p); sys.exit(r.returncode)')
        command = ['hypr-isolado', 'run', 'phase3', '--', 'sh', '-c',
                   'sleep 1; renice -n 0 -p $$ >/dev/null || exit; exec "$@"', 'rpv-proof',
                   'env', 'RPV_TEST_AUDIO_CLOCK=1', f'XDG_STATE_HOME={state}',
                   f'VK_LAYER_PATH={ROOT}/target/vulkan-validation/usr/share/vulkan/explicit_layer.d',
                   f'LD_LIBRARY_PATH={ROOT}/target/vulkan-validation/usr/lib64',
                   'RPV_VKVIDEO_VALIDATION=1', 'VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation',
                   'python3', '-c', wrapper, exit_file, binary, media['path'],
                   '--log-timing', folder / 'timing.csv']
        if args.baseline:
            command += ['--duration', '90']
        launched = time.monotonic()
        run(*command)
        run('hypr-isolado', 'wait', 'rpv', '25')
        matches = []
        for entry in Path('/proc').iterdir():
            if entry.name.isdigit():
                try:
                    if (entry / 'exe').resolve() == binary:
                        matches.append(int(entry.name))
                except (OSError, PermissionError):
                    pass
        assert len(matches) == 1, matches
        pid = matches[0]
        outcome.update(state='RUNNING', pid=pid)
        publish_outcome(folder, outcome, args.result)
        deadline = time.monotonic() + (130 if args.baseline else media['duration'] + 100)
        samples = 0
        seen_threads = set()
        with (folder / 'resources.jsonl').open('w', buffering=1) as output:
            while not exit_file.exists():
                require_gpu_available(owns_isolate=True)
                if time.monotonic() > deadline:
                    raise RuntimeError('episode did not reach EOF before deadline')
                try:
                    sample = resource(pid)
                except FileNotFoundError:
                    time.sleep(.1)
                    continue
                assert sample['nice'] == 0, sample
                for thread in sample['threads']:
                    seen_threads.add(thread['name'])
                    if thread['name'] in ('rpv-subtitles', 'rpv-raster'):
                        assert thread['nice'] == 19, thread
                    if thread['name'] == 'rpv-media':
                        assert thread['nice'] == 0, thread
                output.write(json.dumps(sample) + '\n')
                if samples % 60 == 0:
                    kernel()
                    print(f"{media['name']} {mode}: {samples}s RSS={sample['VmRSS_kib']} KiB", flush=True)
                samples += 1
                time.sleep(1)
        assert exit_file.read_text() == '0', exit_file.read_text()
        log = run('hypr-isolado', 'logs', 'phase3').stdout
        (folder / 'player.log').write_text(log)
        validate_subtitles(log, args.baseline, seen_threads)
        pts, actual = [], []
        with (folder / 'timing.csv').open() as source:
            for row in csv.DictReader(source):
                pts.append(int(row['source_pts_us']))
                actual.append(int(row['actual_ns']))
        measured_hz = validate_refresh(actual)
        elapsed = time.monotonic() - launched
        validate_coverage(pts, args.baseline, media['video_duration'], elapsed)
        fps = str(24000 / 1001)
        check = subprocess.run([manifest['checker'],
                                str(folder / 'timing.csv'), '--fps', fps], capture_output=True, text=True)
        (folder / 'timing-check.log').write_text(check.stdout + check.stderr)
        outcome.update(state='CHECKED' if check.returncode == 0 else 'FAILED',
                       checker_exit=check.returncode, samples=samples, measured_hz=measured_hz, elapsed_seconds=elapsed, first_pts_us=min(pts), last_pts_us=max(pts))
        publish_outcome(folder, outcome, args.result)
        print(check.stdout, flush=True)
        assert check.returncode == 0, 'original timing gate failed'
        kernel()
    except BaseException as error:
        if outcome['state'] not in ('PASSED', 'FAILED'):
            outcome.update(state='INTERRUPTED' if isinstance(error, (KeyboardInterrupt, GpuUnavailable)) else 'ERROR', error=repr(error))
        publish_outcome(folder, outcome, args.result)
        raise
    finally:
        def final_error(error, key):
            interrupted = isinstance(error, (KeyboardInterrupt, GpuUnavailable))
            if outcome['state'] not in ('FAILED', 'ERROR'):
                outcome['state'] = 'INTERRUPTED' if interrupted else 'ERROR'
            outcome[key] = repr(error)
            publish_outcome(folder, outcome, args.result)
        try:
            marker = folder / 'runtime.txt'
            if not owned and marker.is_file():
                runtime = Path(marker.read_text())
                owned = runtime.is_dir()
            cleanup(owned, runtime, folder)
        except BaseException as error:
            final_error(error, 'cleanup_error')
            raise
        finally:
            try:
                kernel()
            except BaseException as error:
                final_error(error, 'final_kernel_error')
                raise

    outcome.update(state='PASSED')
    publish_outcome(folder, outcome, args.result)


if __name__ == '__main__':
    # Every direct invocation is supervised throughout startup, execution and cleanup.
    if os.environ.get('RPV_PHASE3_EPISODE_GUARDED') != '1':
        env = dict(os.environ, RPV_PHASE3_EPISODE_GUARDED='1')
        os.execve(sys.executable, [sys.executable, str(ROOT / 'scripts/phase3-screen-guard.py'),
                                  sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]], env)
    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    sys.exit(main())
