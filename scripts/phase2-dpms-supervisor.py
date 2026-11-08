#!/usr/bin/env python3
"""Run the frozen phase-2 HEVC proof only while both real displays stay off."""
import argparse
import datetime
import fcntl
import hashlib
import json
import os
import pathlib
import signal
import subprocess
import sys
import time
import threading


class DpmsGate:
    def __init__(self, names):
        self.names = tuple(names)
        self.off_since = None
        self.last_seen = None
        self.ready = False
        self.running = False
        self.contaminated = False

    def observe(self, now, monitors):
        dark = (isinstance(monitors, list) and len(monitors) == len(self.names) == 2
                and {m.get('name') for m in monitors if isinstance(m, dict)} == set(self.names)
                # A disabled output is not scanned out, so it counts as dark like DPMS off.
                and all(isinstance(m, dict) and (m.get('disabled') is True
                        or (m.get('disabled') is False and m.get('dpmsStatus') is False))
                        for m in monitors))
        gap = self.last_seen is not None and not 0 <= now - self.last_seen <= 5
        if self.running and (not dark or gap):
            self.contaminated = True
        if not dark or gap:
            self.off_since = None
        if dark and self.off_since is None:
            self.off_since = now
        self.last_seen = now
        self.ready = dark and now - self.off_since >= 120
        return self.ready and not self.running

    def start(self):
        if not self.ready or self.running:
            raise RuntimeError('two minutes of observed darkness are required')
        self.running = True

    def finish(self, now, monitors, accepted):
        self.observe(now, monitors)
        if self.contaminated:
            return 'CONTAMINATED'
        return 'ACCEPTED' if accepted else 'REJECTED'

    def reset(self):
        self.__init__(self.names)


def verify_files(files):
    for name, expected in files.items():
        try:
            with open(name, 'rb') as source:
                actual = hashlib.file_digest(source, 'sha256').hexdigest()
        except OSError as error:
            raise RuntimeError(f'frozen file unavailable: {name}: {error}') from error
        if actual != expected:
            raise RuntimeError(f'frozen file changed: {name}: {actual} != {expected}')


def stop_attempt(process, grace=30):
    if process.poll() is None:
        process.send_signal(signal.SIGINT)
        try:
            return process.wait(timeout=grace)
        except subprocess.TimeoutExpired:
            # Every proof is launched in its own session; never signal a shared group.
            os.killpg(process.pid, signal.SIGKILL)
    return process.wait()


def wall():
    return datetime.datetime.now().astimezone().isoformat(timespec='seconds')


def save(path, value):
    temp = path.with_name(path.name + f'.{os.getpid()}.tmp')
    temp.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n')
    temp.replace(path)


def append(path, value):
    with path.open('a') as output:
        output.write(json.dumps(value, ensure_ascii=False) + '\n')


def gpu_processes():
    # Attribution for timing failures: every process holding a GPU context while the proof runs.
    try:
        out = subprocess.run(['nvidia-smi', '--query-compute-apps=pid,process_name,used_memory',
                              '--format=csv,noheader'], capture_output=True, text=True, timeout=5)
        graphics = subprocess.run(['nvidia-smi', '--query', '--display=PIDS'], capture_output=True,
                                  text=True, timeout=5)
        if out.returncode != 0 or graphics.returncode != 0:
            return ['nvidia-smi unavailable']
        # Preserve the graphics report's PID/name/memory groups, including two
        # processes with the same executable; context presence is not GPU activity.
        return (sorted(line.strip() for line in out.stdout.splitlines() if line.strip())
                + ['graphics: ' + line.strip() for line in graphics.stdout.splitlines() if line.strip()])
    except (OSError, subprocess.SubprocessError):
        return ['nvidia-smi unavailable']


class GpuRecorder:
    def __init__(self, path):
        self.path = path
        self.stopped = threading.Event()
        self.thread = None
        self.failure = None

    def start(self):
        self.thread = threading.Thread(target=self._run, name='gpu-process-recorder', daemon=True)
        self.thread.start()

    def stop(self):
        self.stopped.set()

    def check(self):
        if self.failure is not None:
            raise RuntimeError('GPU process recording failed') from self.failure

    def finish(self):
        self.stop()
        if self.thread is not None:
            self.thread.join(12)
            if self.thread.is_alive():
                raise RuntimeError('GPU process recorder did not stop')
        self.check()

    def _run(self):
        try:
            while not self.stopped.is_set():
                began = time.monotonic_ns()
                procs = gpu_processes()
                if self.stopped.is_set():
                    break
                append(self.path, {'time': wall(), 'monotonic_ns': time.monotonic_ns(),
                                   'query_started_ns': began, 'procs': procs})
                self.stopped.wait(max(0, 1 - (time.monotonic_ns() - began) / 1e9))
        except Exception as error:
            self.failure = error


def isolated_busy():
    try:
        return subprocess.run(['hypr-isolado', 'status'], capture_output=True, timeout=10).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return True


def probe(environment):
    try:
        result = subprocess.run(['hyprctl', '-j', 'monitors', 'all'], env=environment,
                                text=True, capture_output=True, check=True, timeout=4)
        monitors = json.loads(result.stdout)
        if not isinstance(monitors, list):
            raise ValueError('monitor response is not an array')
        return [{key: monitor.get(key) for key in
                 ('name', 'description', 'width', 'height', 'refreshRate', 'dpmsStatus', 'disabled')}
                for monitor in monitors], None
    except (OSError, subprocess.SubprocessError, ValueError, TypeError, AttributeError) as error:
        return None, str(error)


def build_proof(config, folder):
    source = pathlib.Path(config['proof_source']).read_text()
    old = "ROOT=pathlib.Path.cwd();TARGET=ROOT/'target';SHOTS=TARGET/'capturas'"
    if source.count(old) != 1:
        raise RuntimeError('unexpected proof template root')
    source = source.replace(old, f"ROOT=pathlib.Path.cwd();TARGET=pathlib.Path({str(folder)!r});SHOTS=TARGET/'capturas';SHOTS.mkdir()")
    for old, new in [("TARGET/'release/rpv-timing-check'", repr(config['checker'])),
                     ("TARGET/'release/rpv'", "pathlib.Path(" + repr(config['player']) + ")"),
                     ("'target/release/rpv'", repr(config['player'])),
                     ("TARGET/'libphase2-compositor-pin.so'", "pathlib.Path(" + repr(config['pin']) + ")"),
                     ("TARGET/'highrate-mode.py'", "pathlib.Path(" + repr(config['mode_script']) + ")")]:
        if old not in source:
            raise RuntimeError(f'unexpected proof template: {old}')
        source = source.replace(old, new)
    preload = "f'LD_PRELOAD={TARGET}/libphase2-compositor-pin.so'"
    if source.count(preload) != 1:
        raise RuntimeError('unexpected proof preload boundary')
    source = source.replace(preload, repr('LD_PRELOAD=' + config['pin']))
    # The checker expression must stay a Path, including its use in the manifest.
    source = source.replace("(" + repr(config['checker']) + ").read_bytes()",
                            "pathlib.Path(" + repr(config['checker']) + ").read_bytes()")
    hook = ";owned=True\n compositor_pid=normalize_compositor()"
    if source.count(hook) != 1:
        raise RuntimeError('unexpected proof ownership boundary')
    source = source.replace(hook, ";owned=True\n runtime=pathlib.Path(run('hypr-isolado','path').stdout.strip())\n (TARGET/'owned-runtime.json').write_text(json.dumps({'path':str(runtime),'host_pid':(runtime/'host.pid').read_text().strip()}))\n compositor_pid=normalize_compositor()")
    compile(source, str(folder / 'proof.py'), 'exec')
    path = folder / 'proof.py'
    path.write_text(source)
    return path


def cleanup_owned(folder, root):
    ownership = folder / 'owned-runtime.json'
    if not ownership.exists():
        return
    owner = json.loads(ownership.read_text())
    path = pathlib.Path(owner['path'])
    if not str(path).startswith('/tmp/hypr-isolado-'):
        raise RuntimeError('invalid owned runtime path')
    if not path.exists():
        return
    current = subprocess.run(['hypr-isolado', 'path'], cwd=root, text=True,
                             capture_output=True, timeout=10)
    if current.returncode != 0 or current.stdout.strip() != str(path):
        raise RuntimeError('refusing to clean a different isolated compositor')
    if (path / 'host.pid').read_text().strip() != owner['host_pid']:
        raise RuntimeError('isolated compositor owner changed')
    for log in (path / 'logs').glob('*.log'):
        (folder / ('saved-' + log.name)).write_bytes(log.read_bytes())
    subprocess.run(['hypr-isolado', 'down'], cwd=root, check=True, timeout=45)


def check_xid(config, started):
    for name in config['stop_files']:
        if pathlib.Path(name).exists():
            raise RuntimeError('XID_STOP: ' + name)
    result = subprocess.run(['journalctl', '-k', '--since', started, '--no-pager'],
                            text=True, capture_output=True, check=True, timeout=10)
    hits = [line for line in result.stdout.splitlines() if 'xid' in line.lower()]
    if hits:
        pathlib.Path(config['stop_files'][0]).write_text('\n'.join(hits) + '\n')
        raise RuntimeError('XID_STOP: ' + '\n'.join(hits))


def supervise(config, state_dir):
    state_dir.mkdir(parents=True, exist_ok=True)
    lock = (state_dir / 'supervisor.lock').open('a')
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    stopped = False

    def request_stop(*_):
        nonlocal stopped
        stopped = True
    signal.signal(signal.SIGTERM, request_stop)
    signal.signal(signal.SIGINT, request_stop)
    environment = os.environ.copy()
    environment.update(config['display_environment'])
    environment.pop('RPV_GPU_PROFILE', None)
    gate = DpmsGate(config['monitors'])
    started = wall()
    child = None
    folder = None
    attempt = max([int(p.name.split('-')[1]) for p in state_dir.glob('attempt-[0-9][0-9][0-9][0-9]') if p.is_dir()], default=0)
    attempt_deadline = None
    last_record = 0.0
    last_snapshot = object()
    recorder = None
    outcome = 'WAITING'
    state = {'pid': os.getpid(), 'started': started, 'candidate': config['candidate'],
             'state': outcome, 'attempt': 0, 'child_pid': None}
    save(state_dir / 'state.json', state)
    append(state_dir / 'events.jsonl', {'time': started, 'event': 'ARMED', 'pid': os.getpid()})
    try:
        verify_files(config['files'])
        while not stopped:
            check_xid(config, started)
            monitors, error = probe(environment)
            if recorder is not None:
                recorder.check()
            if child is None and isolated_busy():
                # Another session owns the isolated Hyprland (and the GPU): restart the wait.
                monitors, error = None, 'isolated Hyprland in use by another session'
            now = time.monotonic()
            ready = gate.observe(now, monitors)
            snapshot = json.dumps([monitors, error], sort_keys=True)
            record = {'time': wall(), 'monotonic_ns': time.monotonic_ns(),
                      'monitors': monitors, 'error': error, 'state': outcome, 'attempt': attempt}
            if now - last_record >= 60 or snapshot != last_snapshot:
                append(state_dir / 'dpms.jsonl', record)
                if child is not None:
                    append(folder / 'dpms.jsonl', record)
                print(json.dumps(record, ensure_ascii=False), flush=True)
                last_record, last_snapshot = now, snapshot
            state.update(time=record['time'], monitors=monitors, error=error,
                         off_seconds=round(now - gate.off_since, 3) if gate.off_since is not None else 0,
                         state=outcome, attempt=attempt, child_pid=child.pid if child else None)
            save(state_dir / 'state.json', state)
            if child is None and ready:
                verify_files(config['files'])
                # Re-read after hashing; a wake at the launch boundary invalidates qualification.
                monitors, error = probe(environment)
                if not gate.observe(time.monotonic(), monitors):
                    continue
                attempt += 1
                folder = state_dir / f'attempt-{attempt:04d}'
                folder.mkdir()
                proof = build_proof(config, folder)
                save(folder / 'frozen-manifest.json', config)
                output = (folder / 'stdout.log').open('w')
                errors = (folder / 'stderr.log').open('w')
                gate.start()
                child = subprocess.Popen([sys.executable, '-u', str(proof)], cwd=config['root'],
                                         env=environment, stdout=output, stderr=errors,
                                         start_new_session=True)
                recorder = GpuRecorder(folder / 'gpu-procs.jsonl')
                recorder.start()
                output.close(); errors.close()
                attempt_deadline = time.monotonic() + 6500
                outcome = 'RUNNING'
                append(folder / 'dpms.jsonl', dict(record, time=wall(), state=outcome, attempt=attempt))
                append(state_dir / 'events.jsonl', {'time': wall(), 'event': outcome,
                                                   'attempt': attempt, 'pid': child.pid})
            elif child is not None:
                if gate.contaminated:
                    recorder.stop()
                    exit_code = stop_attempt(child)
                    cleanup_owned(folder, config['root'])
                    save(folder / 'outcome.json', {'time': wall(), 'state': 'CONTAMINATED',
                         'reason': 'display on, missing/unknown DPMS, or monitoring gap',
                         'monitors': monitors, 'error': error, 'exit_code': exit_code,
                         'accepted': None, 'rejected': None})
                    append(state_dir / 'events.jsonl', {'time': wall(), 'event': 'CONTAMINATED', 'attempt': attempt})
                    child = None; gate.reset(); outcome = 'WAITING'
                    last_record = 0
                elif time.monotonic() > attempt_deadline:
                    recorder.stop()
                    stop_attempt(child)
                    cleanup_owned(folder, config['root'])
                    save(folder / 'outcome.json', {'time': wall(), 'state': 'INCOMPLETE',
                         'reason': 'proof exceeded 6500 seconds', 'accepted': None, 'rejected': None})
                    child = None; outcome = 'INCOMPLETE'
                    break
                elif child.poll() is not None:
                    recorder.stop()
                    recorder.check()
                    # Always sample once more before committing any verdict.
                    final_monitors, final_error = probe(environment)
                    results = folder / 'phase2-player-vram-hevc-results.json'
                    rows = json.loads(results.read_text()) if results.exists() else []
                    accepted = child.returncode == 0 and len(rows) == 1 and rows[0].get('accepted') is True
                    verdict = gate.finish(time.monotonic(), final_monitors, accepted)
                    # Playback and its final DPMS probe are complete. Only now
                    # wait for auxiliary I/O before publishing a final verdict.
                    recorder.finish()
                    cleanup_owned(folder, config['root'])
                    verify_files(config['files'])
                    if verdict != 'CONTAMINATED' and not rows:
                        verdict = 'INCOMPLETE'
                    save(folder / 'outcome.json', {'time': wall(), 'state': verdict,
                         'exit_code': child.returncode, 'monitors': final_monitors,
                         'error': final_error, 'accepted': accepted if verdict != 'CONTAMINATED' else None,
                         'rejected': not accepted if verdict == 'REJECTED' else None,
                         'results': rows})
                    append(folder / 'dpms.jsonl', {'time': wall(), 'monitors': final_monitors,
                                                   'error': final_error, 'state': verdict})
                    append(state_dir / 'events.jsonl', {'time': wall(), 'event': verdict, 'attempt': attempt})
                    child = None
                    if verdict == 'CONTAMINATED':
                        gate.reset(); outcome = 'WAITING'; last_record = 0
                    else:
                        outcome = verdict
                        break
            time.sleep(1)
        if stopped:
            outcome = 'STOPPED'
    except Exception as error:
        outcome = 'XID_STOP' if str(error).startswith('XID_STOP:') else 'ERROR'
        state['failure'] = repr(error)
        print(repr(error), file=sys.stderr, flush=True)
    finally:
        if recorder is not None:
            recorder.stop()
        if child is not None:
            stop_attempt(child, grace=0 if outcome == 'XID_STOP' else 30)
            cleanup_owned(folder, config['root'])
            save(folder / 'outcome.json', {'time': wall(), 'state': outcome,
                                          'accepted': None, 'rejected': None})
        state.update(time=wall(), state=outcome, attempt=attempt, child_pid=None)
        save(state_dir / 'state.json', state)
        append(state_dir / 'events.jsonl', {'time': wall(), 'event': outcome, 'attempt': attempt})
    return 0 if outcome in ('ACCEPTED', 'STOPPED') else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--manifest', type=pathlib.Path, required=True)
    parser.add_argument('--state-dir', type=pathlib.Path)
    parser.add_argument('--probe-once', action='store_true')
    args = parser.parse_args()
    config = json.loads(args.manifest.read_text())
    if args.probe_once:
        environment = os.environ.copy(); environment.update(config['display_environment'])
        monitors, error = probe(environment)
        print(json.dumps({'monitors': monitors, 'error': error}, ensure_ascii=False))
        return int(error is not None)
    if args.state_dir is None:
        parser.error('--state-dir is required')
    return supervise(config, args.state_dir.resolve())


if __name__ == '__main__':
    raise SystemExit(main())
