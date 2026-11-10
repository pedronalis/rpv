#!/usr/bin/env python3
"""Guard one owned proof group using the same availability rules as its runner."""
import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

spec=importlib.util.spec_from_file_location('episode',Path(__file__).with_name('check-phase3-episode.py'))
proof=importlib.util.module_from_spec(spec)
spec.loader.exec_module(proof)

cpu_spec=importlib.util.spec_from_file_location('presentation_cpu_guard',proof.ROOT/'scripts/cpu-proof-guard.py')
cpu=importlib.util.module_from_spec(cpu_spec)
cpu_spec.loader.exec_module(cpu)
CPU_LOCK_ROOT=cpu.LOCK_ROOT
activity_spec=importlib.util.spec_from_file_location('real_session_activity',Path(cpu.__file__).with_name('real-session-activity.py'))
activity=importlib.util.module_from_spec(activity_spec)
activity_spec.loader.exec_module(activity)


def new_activity_watch():
    return activity.Watch()


def stop_child(child):
    if child.poll() is None:
        try:
            os.killpg(child.pid,signal.SIGINT)
        except ProcessLookupError:
            pass
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            os.killpg(child.pid,signal.SIGKILL)
    child.wait()


def run_guard(command):
    try:
        proof.require_gpu_available()
    except proof.GpuUnavailable:
        return 75
    if cpu.desktop_player_active():
        return 75
    with cpu.timing_lease(CPU_LOCK_ROOT):
        return _run_guard(command)


def _run_guard(command):
    cancelled = None
    def cancel(signum, _frame):
        nonlocal cancelled
        # Defer through Popen registration: raising here could orphan the child.
        cancelled = signum
    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    child = None
    watcher = None
    interrupted = False
    guard_error = None
    try:
        try:
            proof.require_gpu_available()
            if cpu.desktop_player_active():
                return 75
        except proof.GpuUnavailable:
            return 75
        if cancelled is not None:
            return 128 + cancelled
        try:
            watcher=new_activity_watch()
        except (OSError, ValueError, KeyError, AssertionError, subprocess.SubprocessError, activity.Unavailable):
            return 75
        if cancelled is not None:
            return 128 + cancelled
        child=subprocess.Popen(command,start_new_session=True)
        code = watch_child(child, watcher, lambda:cancelled)
    except BaseException as error:
        guard_error=repr(error)
        raise
    finally:
        try:
            if child is not None:
                stop_child(child)
        except BaseException as error:
            guard_error='guard cleanup: '+repr(error)
            raise
        finally:
            try:
                if watcher is not None:
                    interrupted=watcher.finish(command,guard_error=guard_error)
            finally:
                if watcher is not None:
                    watcher.close()
                for sig, handler in handlers.items():
                    signal.signal(sig,handler)
    return 75 if interrupted and code in (0, 75) else code


def watch_child(child, watcher, cancelled):
    while True:
        # Drain before observing exit; finish() drains once more after cleanup.
        try:
            watcher.check()
        except (activity.NewClient, activity.Unavailable, OSError):
            return 75
        if child.poll() is not None:
            return child.returncode
        if cancelled() is not None:
            return 128 + cancelled()
        if cpu.desktop_player_active():
            return 75
        try:
            proof.require_gpu_available(owns_isolate=True)
        except proof.GpuUnavailable:
            return 75
        time.sleep(.1)


if __name__=='__main__':
    sys.exit(run_guard(sys.argv[1:]))
