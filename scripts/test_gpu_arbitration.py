"""CPU regressions for display priority."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


guard = load('arbitration_guard', 'phase7-offscreen-guard.py')


class ArbitrationTests(unittest.TestCase):
    def test_display_change_reaps_child_before_unlocking(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            checks = []
            def availability():
                checks.append(True)
                if len(checks) > 1:
                    raise guard.phase3.GpuUnavailable('physical display lit: phase3/audio have priority')
            with patch.object(guard, 'ROOT', root), patch.object(guard, 'MAIN', root), patch.object(guard, 'LOCK', root / 'lock'), \
                 patch.object(guard, 'require_available', side_effect=availability), \
                 patch.object(guard, 'KernelWatch'), patch.object(guard.subprocess, 'Popen') as spawn, \
                 patch.object(guard, 'cleanup') as cleanup:
                spawn.return_value.poll.return_value = None
                def reaped(child, unit):
                    self.assertIs(child, spawn.return_value)
                    # Admission must remain excluded until the owned child is gone.
                    import fcntl
                    with (root / 'lock').open('a+') as contender:
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)
                cleanup.side_effect = reaped
                self.assertEqual(guard.run(['CPU-only-placeholder']), 75)
                cleanup.assert_called_once()
                self.assertEqual(len(checks), 2)
                import fcntl
                with (root / 'lock').open('a+') as contender:
                    fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)


if __name__ == '__main__':
    unittest.main()
