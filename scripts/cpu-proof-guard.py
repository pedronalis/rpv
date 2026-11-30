#!/usr/bin/python3
"""Give timing proofs priority over owned, bounded CPU jobs."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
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

spec = importlib.util.spec_from_file_location('real_display', Path(__file__).with_name('real-display.py'))
real_display = importlib.util.module_from_spec(spec)
spec.loader.exec_module(real_display)

ROOT = Path(__file__).resolve().parents[1]
LOCK_ROOT = ROOT / 'target/cpu-proof-arbitration'
PRIVATE_UNIT = re.compile(r'rpv-cpu-heavy-[0-9]+-[0-9a-f]{12}\.service')


class FileWatch:
    """Cheap identity surveillance; byte hashes remain mandatory in admitted children."""
    def __init__(self, manifest, manifest_path):
        paths = set(manifest.get('files', {})) | {str(manifest_path)}
        if manifest.get('binary'):
            paths.add(manifest['binary'])
        self.before = {path: self.identity(path) for path in paths}

    @staticmethod
    def identity(path):
        stat = Path(path).stat()
        return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns

    def check(self):
        assert all(self.identity(path) == value for path, value in self.before.items()), 'pinned proof input changed while waiting'


def open_lock(root, name):
    root.mkdir(parents=True, exist_ok=True)
    return (root / name).open('a+')


@contextmanager
def timing_lease(root=None):
    root = Path(root or LOCK_ROOT)
    # Intent prevents new readers and asks existing owned jobs to yield.
    with open_lock(root, 'timing-intent.lock') as intent, open_lock(root, 'activity.lock') as activity:
        fcntl.flock(intent, fcntl.LOCK_EX)
        try:
            fcntl.flock(activity, fcntl.LOCK_EX)
            try:
                wait_registered_jobs(root)
                yield
            finally:
                fcntl.flock(activity, fcntl.LOCK_UN)
        finally:
            fcntl.flock(intent, fcntl.LOCK_UN)


def desktop_player_active(proc_root=Path('/proc')):
    installed = Path.home() / '.local/bin/rpv'
    for entry in proc_root.glob('[0-9]*'):
        try:
            executable = Path(os.readlink(entry / 'exe').removesuffix(' (deleted)'))
            if executable.name != 'rpv':
                continue
            if executable == installed:
                return True
            signature = real_display.display_environment(ROOT)['HYPRLAND_INSTANCE_SIGNATURE']
            environment = (entry / 'environ').read_bytes().split(b'\0')
            if ('HYPRLAND_INSTANCE_SIGNATURE=' + signature).encode() in environment:
                return True
        except real_display.SessionUnknown:
            return True
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            pass
    return False


def timing_pending(root):
    if desktop_player_active():
        return True
    with open_lock(root, 'timing-intent.lock') as intent:
        try:
            fcntl.flock(intent, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False


def current_group():
    rows = Path('/proc/self/cgroup').read_text().splitlines()
    row = next((row for row in rows if row.startswith('0::')), None)
    if row is None:
        raise RuntimeError('CPU proof guard requires a unified cgroup')
    group = row.split('::', 1)[1]
    if not PRIVATE_UNIT.fullmatch(group.rsplit('/', 1)[-1]):
        raise RuntimeError('CPU workload requires its private rpv-cpu-heavy service')
    return Path('/sys/fs/cgroup') / group.lstrip('/')


def active_members(group):
    result = []
    values = []
    for procs in [group / 'cgroup.procs', *group.rglob('*/cgroup.procs')]:
        try:
            values.extend(procs.read_text().split())
        except FileNotFoundError:
            pass
    for value in values:
        pid = int(value)
        if pid == os.getpid():
            continue
        try:
            fields = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
            if fields[0] != 'Z':
                result.append(pid)
        except FileNotFoundError:
            pass
    return result


def group_busy(group):
    try:
        events = dict(line.split() for line in (group / 'cgroup.events').read_text().splitlines())
    except FileNotFoundError:
        return False
    return events.get('populated') == '1'


def belongs_to(pid, group):
    try:
        rows = Path(f'/proc/{pid}/cgroup').read_text().splitlines()
    except FileNotFoundError:
        return False
    owned = '/' + str(group.relative_to('/sys/fs/cgroup'))
    return any(row == '0::' + owned or row.startswith('0::' + owned + '/') for row in rows)


def signal_member(group, pid, sig):
    # Pin the task before checking ownership: PID reuse cannot redirect the signal.
    try:
        descriptor = os.pidfd_open(pid)
    except ProcessLookupError:
        return
    try:
        if belongs_to(pid, group):
            try:
                signal.pidfd_send_signal(descriptor, sig)
            except ProcessLookupError:
                pass
    finally:
        os.close(descriptor)


def wait_registered_jobs(root):
    # A killed lock owner can leave an uninterruptible kernel task behind.
    # Flock ownership alone therefore cannot certify that CPU work has ended.
    registry = root / 'jobs'
    while True:
        busy = False
        for record in registry.glob('*.json'):
            data = json.loads(record.read_text())
            group = Path(data['cgroup'])
            if not group.is_relative_to('/sys/fs/cgroup') or not PRIVATE_UNIT.fullmatch(group.name):
                raise RuntimeError('invalid owned CPU cgroup receipt')
            if group_busy(group):
                busy = True
            else:
                record.unlink(missing_ok=True)
        if not busy:
            return
        time.sleep(.02)


@contextmanager
def register_job(root, group):
    registry = root / 'jobs'
    registry.mkdir(parents=True, exist_ok=True)
    record = registry / (group.name + '.json')
    record.write_text(json.dumps({'cgroup':str(group),'guard_pid':os.getpid()}))
    try:
        yield
    finally:
        # Keep the receipt on exceptional cleanup; timing waits for real quiescence.
        if not group_busy(group):
            record.unlink(missing_ok=True)


def stop_members(group):
    # A process group is insufficient: decoder/oracle jobs create new sessions.
    deadline = time.monotonic() + 1
    while members := active_members(group):
        sig = signal.SIGTERM if time.monotonic() < deadline else signal.SIGKILL
        for pid in members:
            signal_member(group, pid, sig)
        if time.monotonic() > deadline + 3:
            raise RuntimeError('owned CPU descendants did not terminate')
        time.sleep(.02)


def heavy_child(command, root=None):
    group = current_group()
    root = Path(root or LOCK_ROOT)
    cancelled = False

    def cancel(*_):
        nonlocal cancelled
        cancelled = True

    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    child = None
    try:
        with open_lock(root, 'activity.lock') as activity:
            # Both checks close admission races with a concurrent timing request.
            if cancelled or timing_pending(root):
                return 75
            try:
                fcntl.flock(activity, fcntl.LOCK_SH | fcntl.LOCK_NB)
            except BlockingIOError:
                return 75
            try:
                if cancelled or timing_pending(root):
                    return 75
                with register_job(root, group):
                    try:
                        child = subprocess.Popen(command, start_new_session=True)
                        while child.poll() is None:
                            if cancelled or timing_pending(root):
                                return 75
                            time.sleep(.1)
                        return child.returncode
                    finally:
                        # Drain descendants before releasing the shared lease.
                        stop_members(group)
                        if child is not None:
                            child.wait(timeout=5)
            finally:
                fcntl.flock(activity, fcntl.LOCK_UN)
    finally:
        for sig, handler in handlers.items():
            signal.signal(sig, handler)


def default_cargo_target(cwd=None):
    """Do not reuse generated build-script outputs across different checkouts."""
    checkout = Path(cwd or os.getcwd()).resolve()
    for parent in (checkout, *checkout.parents):
        if (parent / '.git').exists():
            checkout = parent
            break
    key = hashlib.sha256(os.fsencode(checkout)).hexdigest()[:16]
    return ROOT / 'target/cpu-proof-builds' / key


def heavy_command(command, root=None):
    unit = 'rpv-cpu-heavy-' + str(os.getpid()) + '-' + uuid.uuid4().hex[:12]
    launch = ['systemd-run', '--user', '--wait', '--pipe', '--collect', '--quiet', '--unit=' + unit,
              '--working-directory=' + os.getcwd(), '-p', 'Nice=19',
              '-p', 'LimitNICE=1', '-p', 'CPUAffinity=0-3',
              '-p', 'CPUQuota=300%', '-p', 'MemoryMax=4G', '-p', 'MemorySwapMax=0',
              '-p', 'KillMode=control-group', '--setenv=PYTHONDONTWRITEBYTECODE=1']
    environment = dict(os.environ)
    environment['PATH'] = '/usr/bin:' + environment.get('PATH', '')
    environment.setdefault('CARGO_TARGET_DIR', str(default_cargo_target()))
    environment.setdefault('RUST_TEST_THREADS', '4')
    for key in ('PATH', 'CARGO_TARGET_DIR', 'RUST_TEST_THREADS'):
        launch.append('--setenv=' + key + '=' + environment[key])
    for key, value in environment.items():
        if key.startswith('RPV_'):
            launch.append('--setenv=' + key + '=' + value)
    launch += [sys.executable, str(Path(__file__).resolve()), '--heavy-child']
    if root is not None:
        launch += ['--lock-root', str(root)]
    return launch + ['--', str(Path.home() / '.local/bin/quiet-run'), *command]


def run_unit(command):
    unit = next(word.split('=',1)[1] for word in command if word.startswith('--unit='))
    cancelled = False
    child = None

    def cancel(*_):
        nonlocal cancelled
        cancelled = True

    def stop():
        subprocess.run(['systemctl','--user','stop',unit],stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL,timeout=30)

    handlers = {sig:signal.signal(sig,cancel) for sig in (signal.SIGINT,signal.SIGTERM)}
    try:
        if cancelled:return 130
        child = subprocess.Popen(command)
        while child.poll() is None:
            if cancelled:stop()
            time.sleep(.05)
        return 130 if cancelled else child.returncode
    finally:
        try:
            if child is not None:
                try:stop()
                finally:child.wait(timeout=30)
        finally:
            for sig,handler in handlers.items():signal.signal(sig,handler)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument('--heavy', action='store_true')
    action.add_argument('--heavy-child', action='store_true')
    parser.add_argument('--lock-root', type=Path)
    parser.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ['--'] else args.command
    if not command:
        parser.error('a command is required')
    if args.heavy:
        return run_unit(heavy_command(command, args.lock_root))
    return heavy_child(command, args.lock_root)


if __name__ == '__main__':
    raise SystemExit(main())
