import importlib.util
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock
import unittest

spec=importlib.util.spec_from_file_location('short_wait',Path(__file__).with_name('wait-phase3-startup.py'))
wait=importlib.util.module_from_spec(spec);spec.loader.exec_module(wait)

class WaitingTests(unittest.TestCase):
    def test_blocked_polls_never_hash_candidate_bytes(self):
        class Unavailable(RuntimeError): pass
        probe=SimpleNamespace(verify_tools=Mock(),verify_candidate=Mock(),
            GpuUnavailable=Unavailable,require_gpu_available=Mock(side_effect=Unavailable('dark')))
        watch=SimpleNamespace(check=Mock())
        for _ in range(20): self.assertEqual(wait.readiness(probe,watch),(False,'dark'))
        probe.verify_candidate.assert_not_called()
        self.assertEqual(probe.require_gpu_available.call_count,20)
        self.assertEqual(watch.check.call_count,20)
        probe.require_gpu_available.side_effect=None
        self.assertEqual(wait.readiness(probe,watch),(True,None))

    def test_changed_pin_stops_before_readiness_or_effects(self):
        probe=SimpleNamespace(verify_tools=Mock(),require_gpu_available=Mock())
        watch=SimpleNamespace(check=Mock(side_effect=AssertionError('pin changed')))
        with self.assertRaisesRegex(AssertionError,'pin changed'): wait.readiness(probe,watch)
        probe.verify_tools.assert_not_called();probe.require_gpu_available.assert_not_called()

if __name__=='__main__': unittest.main()
