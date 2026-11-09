import copy
import importlib.util
import hashlib
import json
import os
import signal
import subprocess
import tempfile
import time
from unittest import mock
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('suite', Path(__file__).with_name('phase7-production-suite.py'))
suite = importlib.util.module_from_spec(spec)
spec.loader.exec_module(suite)


class ProofTests(unittest.TestCase):
    def report(self, mode):
        _, minimum, count = next(row for row in suite.CASES if row[0] == mode)
        key = 'frame' if mode == 'history' else 'case'
        return dict(mode=mode, equal=minimum, different=0, max_relative=1e-5, max_lsb=1, max_abs_nits=.1,
                    **{'frames' if mode == 'history' else 'cases': [dict(**{key: i}, production_bytes=128 * 1024 * 1024, oracle_bytes=4096, stage_ns=[1] * 7, different=0) for i in range(count)]})

    def test_empty_partial_or_nonfinite_proofs_are_rejected(self):
        for mode, _, _ in suite.CASES:
            valid = self.report(mode)
            suite.validate_report(mode, valid)
            key = 'frames' if mode == 'history' else 'cases'
            mutations = [dict(valid, equal=0), dict(valid, different=1), dict(valid, **{key: valid[key][:-1]})]
            for field, value in [('production_bytes', 256 * 1024 * 1024), ('stage_ns', [float('nan')] * 7)]:
                changed = copy.deepcopy(valid)
                changed[key][0][field] = value
                mutations.append(changed)
            for changed in mutations:
                with self.assertRaises(AssertionError):
                    suite.validate_report(mode, changed)

    def test_pending_cancel_reaps_child_registered_after_signal(self):
        # Popen may create its child before returning the handle to the caller.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'scripts').mkdir()
            (root / 'scripts/phase7-offscreen-guard.py').write_text('import time; time.sleep(3)\n')
            binary = root / 'candidate'
            binary.write_bytes(b'CPU cancellation fixture')
            manifest = root / 'manifest.json'
            manifest.write_text(json.dumps(dict(binary=str(binary), files={str(binary):hashlib.sha256(binary.read_bytes()).hexdigest()})))
            real_popen = subprocess.Popen
            children = []
            def interrupted_popen(*args, **kwargs):
                process = real_popen(*args, **kwargs)
                children.append(process)
                os.kill(os.getpid(), signal.SIGINT)
                return process
            started = time.monotonic()
            with mock.patch.object(suite, 'ROOT', root), mock.patch.object(suite, 'CASES', [('tiny',512,1)]), mock.patch.object(suite, 'admission', return_value=None), mock.patch.object(suite.subprocess, 'Popen', side_effect=interrupted_popen):
                self.assertEqual(suite.run(manifest),143)
            self.assertLess(time.monotonic()-started, 2, 'pending cancellation did not reach child')
            self.assertTrue(all(child.poll() is not None for child in children))
            self.assertEqual(json.loads((root/'proofs/state.json').read_text())['state'],'INTERRUPTED')

    def test_validation_error_wins_over_guard_retry_or_success(self):
        for code in (0,75,1):
            for text in ('VUID-command-invalid','Validation Error: invalid','Vulkan validation error: cleanup'):
                self.assertEqual(suite.attempt_verdict(code,text),'failed')
        self.assertEqual(suite.attempt_verdict(75,'offscreen unavailable: display changed'),'retry')
        self.assertEqual(suite.attempt_verdict(0,'normal exit'),'passed')
        self.assertEqual(suite.attempt_verdict(7,'normal exit'),'failed')

    def test_large_images_are_last_after_small_math_native_and_history(self):
        modes = [row[0] for row in suite.CASES]
        self.assertEqual(modes[0], 'tiny')
        self.assertEqual(modes[-1], '4k')
        self.assertLess(modes.index('native'), modes.index('4k'))
        self.assertLess(modes.index('history'), modes.index('4k'))
        self.assertIn('targets',modes,'missing destination coverage')
        self.assertLess(modes.index('targets'), modes.index('4k'))
        self.assertEqual(sum(row[1] for row in suite.CASES), 4643851)


if __name__ == '__main__':
    unittest.main()
