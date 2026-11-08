#!/usr/bin/env python3
"""Measure normal-use CPU/RSS, retaining the frozen runner's timing and GPU guards."""
import importlib.util
import os
from pathlib import Path
import signal
import sys

ROOT = Path('/home/pedro/dev/active/rpv')
spec = importlib.util.spec_from_file_location('sequence', ROOT / 'scripts/phase3-startup-sequence.py')
sequence = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sequence)


def assert_no_validation(pid):
    proc = Path('/proc') / str(pid)
    environment = (proc / 'environ').read_bytes().split(b'\0')
    keys = (b'VK_INSTANCE_LAYERS=', b'RPV_VKVIDEO_VALIDATION=', b'VK_LAYER_PATH=')
    assert not any(entry.startswith(keys) for entry in environment), 'validation environment remains enabled'
    assert 'libVkLayer_khronos_validation' not in (proc / 'maps').read_text(), 'validation layer is loaded'


def main():
    sequence.verify()
    proof = sequence.load('normal_proof', sequence.TOOLS / 'check-startup.py')
    if os.environ.get('RPV_PHASE3_EPISODE_GUARDED') != '1':
        environment = dict(os.environ, RPV_PHASE3_EPISODE_GUARDED='1')
        os.execve(sys.executable, [sys.executable, str(sequence.TOOLS / 'screen-guard.py'),
                                  sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]], environment)
    assert '--integral' not in sys.argv and '--profile' not in sys.argv
    original_run, original_resource, original_publish = proof.run, proof.resource, proof.publish_outcome
    observed = []

    def run(*command):
        return original_run(*sequence.without_validation(command))

    def resource(pid):
        assert_no_validation(pid)
        sample = dict(original_resource(pid), validation_layer_loaded=False)
        observed.append(sample['mono'])
        return sample

    def publish(folder, outcome, result_path):
        if outcome.get('state') == 'PASSED':
            assert outcome.get('samples', 0) >= 60, 'normal-use resources were not sampled'
            assert len(observed) >= 60 and observed[-1] - observed[0] >= 75, 'no observed normal-use resource coverage'
            origin = observed[0]
            window = [time for time in observed if 15 <= time - origin <= 77]
            assert len(window) >= 2 and window[-1] - window[0] >= 55, 'missing CPU comparison window'
        original_publish(folder, dict(outcome, validation_mode='disabled',
            validation_observations=len(observed),
            purpose='normal-use resource sample; validation-enabled integrals remain mandatory'), result_path)

    proof.run, proof.resource, proof.publish_outcome = run, resource, publish
    signal.signal(signal.SIGINT, proof.stop)
    signal.signal(signal.SIGTERM, proof.stop)
    return proof.main()


if __name__ == '__main__':
    sys.exit(main())
