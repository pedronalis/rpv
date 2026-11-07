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
    cancelled = None
    def cancel(signum, _frame):
        nonlocal cancelled
        # Defer through Popen registration: raising here could orphan the child.
        cancelled = signum
    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    child = None
    try:
        try:
            proof.require_gpu_available()
        except proof.GpuUnavailable:
            return 75
        if cancelled is not None:
            return 128 + cancelled
        child=subprocess.Popen(command,start_new_session=True)
        while child.poll() is None:
            if cancelled is not None:
                return 128 + cancelled
            try:
                proof.require_gpu_available(owns_isolate=True)
            except proof.GpuUnavailable:
                return 75
            time.sleep(.1)
        return child.returncode
    finally:
        try:
            if child is not None:
                stop_child(child)
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig,handler)


if __name__=='__main__':
    sys.exit(run_guard(sys.argv[1:]))
