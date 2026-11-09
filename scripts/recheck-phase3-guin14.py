#!/usr/bin/env python3
"""Repeat 120 source seconds with validation before resuming the failed queue."""
import importlib.util
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ROOT / 'target/phase3-8/startup-final-tools'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def configure(proof):
    original_run = proof.run
    original_coverage = proof.validate_coverage

    def run(*command):
        command = list(command)
        if command[:3] == ['hypr-isolado', 'run', 'phase3']:
            at = command.index('--duration')
            assert command[at + 1] == '93'
            command[at + 1] = '123'
        return original_run(*command)

    def coverage(pts, baseline, duration, elapsed):
        assert baseline
        return original_coverage(pts, False, 120, elapsed)

    proof.run = run
    proof.validate_coverage = coverage


def main():
    if os.environ.get('RPV_PHASE3_EPISODE_GUARDED') != '1':
        environment = dict(os.environ, RPV_PHASE3_EPISODE_GUARDED='1')
        os.execve(sys.executable, [sys.executable, str(TOOLS/'screen-guard.py'),
                  sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]], environment)
    proof = load('guin_recheck', TOOLS/'check-startup.py')
    configure(proof)
    sys.argv = [str(TOOLS/'check-startup.py'), 'guin14', '--baseline', '--seconds', '120', *sys.argv[1:]]
    return proof.main()


if __name__ == '__main__':
    raise SystemExit(main())
