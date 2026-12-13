#!/usr/bin/env python3
"""GPU guard for the rpv restoration lab (lab/nn).

  phase9-lab.py train <A|B|...|R2Sp|R2Sf|R1JB|R2K|R2Kf>  (see MODELS) chunks of <= 15 min until the config's iterations are done
  phase9-lab.py measure <model> --iterations N  iterations/s and projected hours -> target/phase9/lab/measure-<model>.json
  phase9-lab.py teacher [--verify]              lab/nn/teacher.py (the redraw target) in the same chunks, same checks
  phase9-lab.py status

The trainer touches the GPU only while both real displays are dark, Pedro's player is not running, no timing
proof is pending, no latch is set and the shared GPU lock is free. Any of those failing stops the trainer on a
checkpoint (SIGINT, trainer saves) within STOP_GRACE seconds and exits 75; a later call resumes from the last
valid checkpoint. A new Xid latches the fault and exits 3 (it never exits 75).
Guard state (DPMS supervisor, timing lease, latches) lives only in the main checkout, found through git.
"""
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import uuid
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
CHUNK_SECONDS = 15 * 60
POLL_SECONDS = 2.0
STOP_GRACE = 10.0
EXIT_YIELD = 75
EXIT_FAULT = 3
LAB = ROOT / 'lab/nn'
RUNS = LAB / 'trainer/experiments'  # the trainer's own output folder; checkpoints are pruned, so it stays small
MODELS = ('A', 'B', 'C', 'D', 'E', 'Dq', 'Eq', 'F', 'G', 'H',   # Dq, Eq: D and E trained with the int8 simulation (lab/nn/qat.py)
          'R2', 'R1a', 'R1b',                                      # Dq, C, F fine-tuned on the redraw target (anime/hr-redraw)
          'R2L', 'R1L', 'R1S',                                     # the long trainings of R2, R1b and R1a, from their pilot EMAs
          'R2T1', 'R2T2',                                          # R2L fine-tuned on the corrected targets hr-redraw-t1, -t2
          'R2E', 'R2F', 'R2G',                                          # R2T2 fine-tuned 30k on the R1L-character pilots (T-entrada; limited strokes + flat-weighted loss)
          'R2J', 'R2Jg', 'R1J', 'R1Jg',                            # R2G and R1L on the AnimeJaNai targets: pixel stage, then the stage with a judge (GAN)
          'R2S', 'R2Sg',                                           # R2J and R2Jg on the AnimeJaNai SD Compact targets (firmer line); judge stage with a light perceptual loss
          'R2Sp',                                                  # R2Sg without the judge: the light perceptual loss alone
          'R2Sf',                                                  # R2S for 150k iterations with the rate falling twice: the full run of the pixel stage
          'R1JB',                                                    # R1L on target B (AnimeJaNai HD 2x, then the 2x2 mean) plus real 1080-line pairs: the 1080p pilot's pixel stage
          'R2K',                                                   # the larger 2x network (compact 64x16) for sources up to 576 lines, from scratch on R2S's recipe
          'R2Kf')                                                  # R2K for 150k iterations with the rate falling twice (its 20k checkpoint is the pilot's point)


def main_checkout():
    common = subprocess.run(['git', '-C', str(ROOT), 'rev-parse', '--path-format=absolute', '--git-common-dir'],
                            text=True, capture_output=True, check=True).stdout.strip()
    return Path(common).parent


MAIN = main_checkout()


def load(name, path, main=MAIN):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # The guards read their state relative to ROOT: point them at the main checkout.
    module.ROOT = main
    return module


phase3 = load('phase3', HERE / 'check-phase3-episode.py')
offscreen = load('offscreen', HERE / 'phase7-offscreen-guard.py')
offscreen.phase3.ROOT = MAIN
cpu_guard = load('cpu_guard', HERE / 'cpu-proof-guard.py')
cpu_guard.LOCK_ROOT = MAIN / 'target/cpu-proof-arbitration'
GpuFault = offscreen.GpuFault
LOCK = offscreen.LOCK
PAUSE = MAIN / 'target/phase9/lab/PAUSE'
OUT = ROOT / 'target/phase9/lab'


class TrainerFailed(RuntimeError):
    pass


CANCELLED = []  # signal numbers received; set by the handlers installed in main()


# ---- checkpoints -----------------------------------------------------------------------------------------

def valid_state(path):
    """torch.save zip: every member must pass its CRC."""
    try:
        with zipfile.ZipFile(path) as archive:
            return archive.testzip() is None
    except (OSError, zipfile.BadZipFile):
        return False


def valid_safetensors(path):
    """8-byte header length, JSON header, and the data section must end exactly at the end of the file."""
    try:
        size = os.path.getsize(path)
        with open(path, 'rb') as file:
            head = file.read(8)
            if len(head) != 8:
                return False
            length = int.from_bytes(head, 'little')
            if length <= 0 or 8 + length > size:
                return False
            header = json.loads(file.read(length))
        end = max([v['data_offsets'][1] for k, v in header.items() if k != '__metadata__'] or [0])
        return 8 + length + end == size
    except (OSError, ValueError, KeyError, TypeError):
        return False


def checkpoint_files(experiment, iteration):
    files = [(experiment / 'models' / f'net_g_ema_{iteration}.safetensors', valid_safetensors),
             (experiment / 'models/resume_models' / f'net_g_{iteration}.safetensors', valid_safetensors),
             (experiment / 'training_states' / f'{iteration}.state', valid_state)]
    # The judge of a GAN run (R2Jg, R1Jg, R2Sg). A run without a judge never writes it, so it counts only when present.
    judge = experiment / 'models/resume_models' / f'net_d_{iteration}.safetensors'
    if judge.exists():
        files.append((judge, valid_safetensors))
    return files


def saved_iterations(experiment):
    """Iterations with any checkpoint file on disk (a kill can leave only some of them)."""
    found = set()
    for folder, pattern in (('training_states', r'(\d+)\.state'), ('models', r'net_g_ema_(\d+)\.safetensors'),
                            ('models/resume_models', r'net_[gd]_(\d+)\.safetensors')):
        path = experiment / folder
        if path.is_dir():
            found.update(int(m.group(1)) for p in path.iterdir() if (m := re.fullmatch(pattern, p.name)))
    return sorted(found)


def checkpoint_ok(experiment, iteration):
    return all(check(path) for path, check in checkpoint_files(experiment, iteration))


def prepare_resume(experiment):
    """Move every checkpoint newer than the last complete one aside, so the trainer's auto-resume cannot
    pick a torn write. Returns the iteration it will resume from (0 = fresh start)."""
    good = 0
    for iteration in saved_iterations(experiment):
        if checkpoint_ok(experiment, iteration):
            good = iteration
    quarantine = experiment / 'quarantine'
    for iteration in saved_iterations(experiment):
        if iteration > good or not checkpoint_ok(experiment, iteration):
            quarantine.mkdir(exist_ok=True)
            for path, _ in checkpoint_files(experiment, iteration):
                if path.exists():
                    path.replace(quarantine / f'{path.parent.name}-{path.name}')
    return good


def prune(experiment, keep=3, every=10000):
    """Keep the last `keep` complete checkpoints and every `every`-th one; the rest only costs disk."""
    done = [i for i in saved_iterations(experiment) if checkpoint_ok(experiment, i)]
    for iteration in done[:-keep]:
        if iteration % every:
            for path, _ in checkpoint_files(experiment, iteration):
                path.unlink(missing_ok=True)


# ---- conditions ------------------------------------------------------------------------------------------

class RealEnv:
    """Everything the guard observes or does; tests replace it with fakes."""

    def monitors(self):
        return phase3.observe_physical_monitors()

    def isolated_busy(self):
        return phase3.isolated_busy()

    def player_active(self):
        return cpu_guard.desktop_player_active()

    def timing_pending(self):
        return cpu_guard.timing_pending(cpu_guard.LOCK_ROOT)

    def latched(self):
        return [p for p in (MAIN / 'target/GPU-XID-STOP', LOCK.parent / 'run/XID-ALERT') if p.exists()]

    def paused(self):
        return PAUSE.exists()

    def cancelled(self):
        return CANCELLED

    def acquire_lock(self):
        lock = LOCK.open('a+')
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            lock.close()
            return None
        return lock

    def kernel_watch(self):
        return offscreen.KernelWatch()

    now = staticmethod(time.monotonic)
    sleep = staticmethod(time.sleep)

    def start_trainer(self, config, lock, log):
        return Trainer([str(LAB / 'run_trainer.py'), '-opt', str(chunk_config(config)), '--auto_resume'], lock, log,
                       LAB / 'trainer')

    def start_teacher(self, arguments, lock, log):
        return Trainer([str(LAB / 'teacher.py'), *arguments], lock, log, LAB)


def chunk_config(config):
    """The pinned trainer reseeds the epoch identically on every resume; a seed tied to the resume point
    gives each chunk its own data order."""
    text = config.read_text()
    experiment = RUNS / re.search(r'^name:\s*(\S+)', text, re.M).group(1)
    resume = max([i for i in saved_iterations(experiment) if checkpoint_ok(experiment, i)] or [0])
    seeded = re.sub(r'^manual_seed:.*$', f'manual_seed: {1024 + resume}', text, flags=re.M)
    path = RUNS / f'{experiment.name}.chunk.yml'
    path.write_text(seeded)
    return path


def unavailable(env):
    """None when the GPU may be used, else the reason. Latches raise GpuFault: a human must clear them."""
    latches = env.latched()
    if latches:
        raise GpuFault('latch present: ' + ', '.join(map(str, latches)))
    if env.cancelled():
        return f'signal {env.cancelled()[0]} received'
    if env.paused():
        return 'pause requested'
    try:
        monitors = env.monitors()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        return 'displays unobservable'
    if not offscreen.dark_outputs(monitors):
        return 'a display is lit'
    if env.player_active():
        return 'the player is running'
    if env.timing_pending():
        return 'a timing proof is pending'
    if env.isolated_busy():
        return 'the isolated Hyprland is busy'
    return None


# ---- the trainer process ---------------------------------------------------------------------------------

def die_with_parent():
    """Runs in the child before exec: the kernel SIGKILLs the trainer if the guard dies, even by SIGKILL."""
    import ctypes
    ctypes.CDLL('libc.so.6', use_errno=True).prctl(1, signal.SIGKILL, 0, 0, 0)  # PR_SET_PDEATHSIG
    if os.getppid() == 1:
        os._exit(1)


class Trainer:
    """A lab Python script (the trainer or the teacher) inside its own scope: nice 19, four CPUs, a memory limit.
    The lock descriptor is inherited so the lock outlives this guard if it is killed."""

    def __init__(self, arguments, lock, log, cwd):
        self.unit = 'rpv-phase9-lab-' + uuid.uuid4().hex + '.scope'
        python = LAB / '.venv/bin/python'
        command = ['systemd-run', '--user', '--scope', '--quiet', '--collect', '--unit=' + self.unit,
                   '--property=CPUQuota=400%', '--property=MemoryMax=10G', '--property=MemorySwapMax=0',
                   f'--property=RuntimeMaxSec={int(CHUNK_SECONDS + 60)}',
                   'nice', '-n', '19', 'taskset', '-c', '0-3', str(python), *arguments]
        self.log = open(log, 'ab')
        self.child = subprocess.Popen(command, stdout=self.log, stderr=subprocess.STDOUT, start_new_session=True,
                                      preexec_fn=die_with_parent, pass_fds=(lock.fileno(),), cwd=cwd)

    def poll(self):
        return self.child.poll()

    def interrupt(self):
        try:
            self.child.send_signal(signal.SIGINT)
        except ProcessLookupError:
            pass

    def kill(self):
        """SIGKILL the whole scope (workers included). A systemctl that hangs must not leave the child alive."""
        try:
            subprocess.run(['systemctl', '--user', 'kill', '--signal=SIGKILL', '--kill-whom=all', self.unit],
                           capture_output=True, timeout=5)
        except (subprocess.SubprocessError, OSError):
            pass
        try:
            self.child.kill()
        except ProcessLookupError:
            pass
        try:
            self.child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass

    def cleanup(self):
        """Runs on every exit path: kill what is left and confirm the scope is empty before the lock is released."""
        self.kill()
        deadline = time.monotonic() + 5
        while True:
            try:
                populated = offscreen.scope_populated(self.unit)
            except (subprocess.SubprocessError, OSError, RuntimeError):
                populated = True
            if not populated:
                return
            if time.monotonic() > deadline:
                raise RuntimeError('trainer scope still populated: ' + self.unit)
            self.kill()
            time.sleep(0.1)

    def wait(self, timeout):
        try:
            return self.child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None


def stop_trainer(env, child, grace=STOP_GRACE):
    """SIGINT makes the trainer finish the iteration and save; SIGKILL after the grace. Returns True if graceful."""
    child.interrupt()
    deadline = env.now() + grace
    while env.now() < deadline:
        if child.poll() is not None:
            return True
        env.sleep(min(0.5, POLL_SECONDS))
    child.kill()
    return False


# ---- one chunk -------------------------------------------------------------------------------------------

def guarded(env, start, chunk_seconds=CHUNK_SECONDS, settle=lambda: None, finish=lambda: None):
    """One child under every check: ('exit', code) when it ended by itself, else ('chunk'|'yield', reason) after
    stopping it. `settle` runs before the start and after the child ends, `finish` before the lock is released.
    Raises GpuFault on a latch or a new Xid."""
    reason = unavailable(env)
    if reason:
        return 'yield', reason
    lock = env.acquire_lock()
    if lock is None:
        return 'yield', 'the GPU lock is held by another job'
    child = None
    try:
        reason = unavailable(env)
        if reason:
            return 'yield', reason
        try:
            watch = env.kernel_watch()
        except GpuFault:
            raise
        except Exception as error:  # an unreadable journal (slow journalctl on a loaded machine) waits, never starts
            return 'yield', f'check failed: {error!r}'
        settle()
        child = start(lock)
        started = env.now()
        while True:
            env.sleep(POLL_SECONDS)
            code = child.poll()
            if code is not None:
                break
            try:
                watch.check()
                reason = unavailable(env)
                if not reason and env.now() - started >= chunk_seconds:
                    reason, state = 'time slice used', 'chunk'
                else:
                    state = 'yield'
            except GpuFault:
                raise
            except Exception as error:  # a check that cannot run is a stop, never a trainer left alive
                reason, state = f'check failed: {error!r}', 'yield'
            if reason:
                stop_trainer(env, child)
                settle()
                return state, reason
        try:
            watch.check()
        except GpuFault:
            raise
        except Exception as error:  # the next call's first read covers the whole boot journal again
            settle()
            return 'yield', f'check failed: {error!r}'
        settle()
        return 'exit', code
    finally:
        try:
            if child is not None:
                child.cleanup()
        finally:
            try:
                finish()
            finally:
                lock.close()


def run_chunk(env, config, experiment, total_iterations, log, chunk_seconds=CHUNK_SECONDS):
    """Returns ('done'|'chunk'|'yield', detail). Raises GpuFault on a latch or a new Xid, TrainerFailed on a crash."""
    state, code = guarded(env, lambda lock: env.start_trainer(config, lock, log), chunk_seconds,
                          settle=lambda: prepare_resume(experiment), finish=lambda: prune(experiment))
    if state != 'exit':
        return state, code
    latest = max([i for i in saved_iterations(experiment) if checkpoint_ok(experiment, i)] or [0])
    if code == 0 and latest >= total_iterations:
        return 'done', f'iteration {latest}'
    if code == 0:
        raise TrainerFailed(f'trainer ended by itself at {latest} of {total_iterations}')
    raise TrainerFailed(f'trainer exited with {code}; last complete checkpoint {latest}')


# ---- commands --------------------------------------------------------------------------------------------

def ensure_links():
    if not (LAB / 'trainer/train.py').exists():
        raise SystemExit('trainer missing: run lab/nn/setup.sh')
    RUNS.mkdir(parents=True, exist_ok=True)


def config_path(model):
    path = LAB / 'configs' / f'{model}.yml'
    if not path.exists():
        raise SystemExit(f'unknown model {model}')
    return path


def config_value(path, key):
    return re.search(rf'^\s*{key}:\s*(\S+)', path.read_text(), re.M).group(1)


def report(state, model, detail):
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / f'{model}-last.json').write_text(json.dumps(dict(state=state, detail=detail,
                                                            time=time.strftime('%Y-%m-%dT%H:%M:%S%z'))))


def keep_running(name, step):
    """step() -> (state, detail) again after every 'chunk', until done (0), a yield (75), a fault (3) or a failure (1);
    each result goes to target/phase9/lab/<name>-last.json."""
    while True:
        try:
            state, detail = step()
        except GpuFault as fault:
            print('GPU fault latched:', fault, file=sys.stderr)
            report('fault', name, str(fault))
            return EXIT_FAULT
        except TrainerFailed as error:
            print(error, file=sys.stderr)
            report('failed', name, str(error))
            return 1
        except Exception as error:
            print('guard error:', repr(error), file=sys.stderr)
            report('error', name, repr(error))
            return 1
        report(state, name, detail)
        print(f'{name}: {state} ({detail})', flush=True)
        if state == 'done':
            return 0
        if state == 'yield':
            return EXIT_YIELD


def train(model, env=None, chunk_seconds=CHUNK_SECONDS):
    env = env or RealEnv()
    config = config_path(model)
    total = int(config_value(config, 'total_iter'))
    experiment = RUNS / f'rpv-{model}'
    ensure_links()
    log = RUNS / f'rpv-{model}.guard.log'

    def step():
        if max([i for i in saved_iterations(experiment) if checkpoint_ok(experiment, i)] or [0]) >= total:
            return 'done', 'all iterations saved'
        return run_chunk(env, config, experiment, total, log, chunk_seconds)
    return keep_running(model, step)


def teacher(verify=False, env=None, chunk_seconds=CHUNK_SECONDS):
    """lab/nn/teacher.py in guarded chunks; done only when it exits 0 by itself (every tile written and recorded,
    or the verification passed). Its progress lines go to target/phase9/lab/teacher[-verify].log."""
    env = env or RealEnv()
    label, arguments = ('teacher --verify', ['--verify']) if verify else ('teacher', [])
    OUT.mkdir(parents=True, exist_ok=True)
    log = OUT / f'{label.replace(" --", "-")}.log'

    def step():
        state, code = guarded(env, lambda lock: env.start_teacher(arguments, lock, log), chunk_seconds)
        if state != 'exit':
            return state, f'{label}: {code}'
        if code != 0:
            raise TrainerFailed(f'{label} exited with {code}')
        return 'done', f'{label}: exit 0'
    return keep_running('teacher', step)


def performance(log_text):
    """it/s values the trainer printed; the first window includes start-up and is dropped."""
    values = [float(v) for v in re.findall(r'performance:\s*([0-9.]+)\s*it/s', log_text)]
    values = values[1:] or values
    return sorted(values)[len(values) // 2] if values else None


def flops():
    result = subprocess.run([str(LAB / '.venv/bin/python'), str(LAB / 'macs.py')], text=True, capture_output=True,
                            check=True, timeout=120)
    return json.loads(result.stdout)


def project(model, rate, iterations_flops):
    """Hours for 100k iterations. Only `model` is measured; the others scale by the forward-FLOPs ratio. A QAT model
    (Dq, Eq) has the FLOPs of its plain network and is estimated only when it is the one measured."""
    if model.startswith('R'):   # the R models reuse pilot networks on another target: no FLOPs entry, measured only
        return {model: round(100000 / rate / 3600, 2)}, {model: 'measured'}
    hours, basis = {}, {}
    for other in MODELS:
        if (other != model and other.endswith('q')) or other[0] not in iterations_flops:
            continue
        factor = iterations_flops[model[0]] / iterations_flops[other[0]]
        hours[other] = round(100000 / (rate * factor) / 3600, 2)
        basis[other] = 'measured' if other == model else 'estimate from the FLOPs ratio, not measured'
    return hours, basis


def measure(model, iterations, env=None):
    env = env or RealEnv()
    config = config_path(model)
    name = f'rpv-{model}-measure-{int(time.time())}'
    text = config.read_text()
    text = re.sub(r'^name: .*$', f'name: {name}', text, flags=re.M)
    text = re.sub(r'^(\s*total_iter:)\s*\d+', rf'\g<1> {iterations}', text, flags=re.M)
    text = re.sub(r'^(\s*save_checkpoint_freq:)\s*\d+', rf'\g<1> {iterations}', text, flags=re.M)
    ensure_links()
    OUT.mkdir(parents=True, exist_ok=True)
    effective = RUNS / f'{name}.yml'
    effective.write_text(text)
    log = RUNS / f'{name}.guard.log'
    started = time.time()
    try:
        state, detail = run_chunk(env, effective, RUNS / name, iterations, log)
    except (GpuFault, TrainerFailed) as error:
        print('measurement failed:', error, file=sys.stderr)
        return EXIT_FAULT if isinstance(error, GpuFault) else 1
    except Exception as error:
        print('measurement failed:', repr(error), file=sys.stderr)
        return 1
    if state != 'done':
        print(f'measurement pending: {detail}')
        return EXIT_YIELD
    logs = [p.read_text(errors='replace') for p in (RUNS / name).glob('*.log')] or [log.read_text(errors='replace')]
    rate = performance('\n'.join(logs)) or iterations / (time.time() - started)
    hours, basis = project(model, rate, flops())
    result = dict(model=model, iterations=iterations, iterations_per_second=round(rate, 3),
                  projected_hours_for_100k=hours, projection_basis=basis)
    (OUT / f'measure-{model}.json').write_text(json.dumps(result, indent=1))
    print(json.dumps(result, indent=1))
    return 0


def status(env=None):
    env = env or RealEnv()
    for model in MODELS:
        config = LAB / 'configs' / f'{model}.yml'
        if not config.exists():   # a name accepted before its config is written
            print(f'{model}: no config yet')
            continue
        total = int(config_value(config, 'total_iter'))
        experiment = RUNS / f'rpv-{model}'
        good = max([i for i in saved_iterations(experiment) if checkpoint_ok(experiment, i)] or [0])
        last = OUT / f'{model}-last.json'
        print(f'{model}: {good}/{total}', last.read_text() if last.exists() else '')
    if (OUT / 'teacher-last.json').exists():
        print('teacher:', (OUT / 'teacher-last.json').read_text())
    try:
        reason = unavailable(env) or 'GPU free for the lab'
    except GpuFault as fault:
        reason = f'FAULT: {fault}'
    print('now:', reason)
    return 0


def main(argv):
    if not argv or argv[0] not in ('train', 'measure', 'status', 'teacher'):
        raise SystemExit(__doc__)
    if argv[0] == 'status':
        return status()
    if argv[0] == 'teacher' and argv[1:] not in ([], ['--verify']):
        raise SystemExit(__doc__)
    if argv[0] != 'teacher' and (len(argv) < 2 or argv[1] not in MODELS):
        raise SystemExit('model must be one of ' + ' '.join(MODELS))
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda number, _frame: CANCELLED.append(number))
    if argv[0] == 'teacher':
        return teacher(verify=argv[1:] == ['--verify'])
    if argv[0] == 'train':
        return train(argv[1])
    iterations = int(argv[argv.index('--iterations') + 1]) if '--iterations' in argv else 500
    return measure(argv[1], iterations)


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
