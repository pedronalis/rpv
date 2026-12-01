"""CPU regressions for display priority and the subtitle-to-audio handoff."""
import datetime
import importlib.util
import json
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
wait = load('arbitration_audio', 'start-native-audio-after-subtitles.py')


class ArbitrationTests(unittest.TestCase):
    def test_every_offscreen_window_yields_to_either_lit_display(self):
        now = datetime.datetime.now().astimezone()
        dark = [dict(name='DP-3', dpmsStatus=False), dict(name='HDMI-A-4', dpmsStatus=False)]
        waiting = dict(state='WAITING', candidate='x', time=now.isoformat())
        passed = dict(waiting, state='STOPPED', exit_code=0, outcome=dict(state='PASSED'))
        for state, short in [('WAITING_SHORT', waiting), ('WAITING_FUNCTIONAL', passed),
                             ('WAITING_NORMAL_RESOURCES', passed),
                             ('PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE', passed)]:
            sequence = dict(state=state, candidate='x', time=now.isoformat())
            receipt = dict(state='SUBTITLE_PROOFS_FINISHED', candidate='x')
            def allowed(monitors):
                return (guard.admissible(short, sequence, monitors, now)
                        or guard.finished_window(short, sequence, monitors, receipt))
            with self.subTest(state=state):
                self.assertTrue(allowed(dark))
                for index in range(2):
                    lit = [dict(m, dpmsStatus=True) if i == index else m for i, m in enumerate(dark)]
                    self.assertFalse(allowed(lit))

    def test_display_change_reaps_child_before_unlocking(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            checks = []
            def availability():
                checks.append(True)
                if len(checks) > 1:
                    raise guard.phase3.GpuUnavailable('physical display lit: phase3/audio have priority')
            with patch.object(guard, 'ROOT', root), patch.object(guard, 'LOCK', root / 'lock'), \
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

    def test_dependency_wait_does_not_create_the_protected_audio_unit(self):
        self.assertNotIn(wait.UNIT, ('rpv-native-audio-wait.service', 'rpv-phase3-8-wait.service'))
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder)
            (output / 'candidate').mkdir()
            (output / 'candidate/manifest.json').write_text(json.dumps({}))
            with patch.object(wait.audio, 'OUT', output), patch.object(wait, 'verify_launcher'), \
                 patch.object(wait.audio.base.episode, 'verify_candidate'), \
                 patch.object(wait, 'ready', side_effect=wait.audio.base.episode.GpuUnavailable('3.8 running')), \
                 patch.object(wait.time, 'sleep', side_effect=KeyboardInterrupt), \
                 patch.object(wait.os, 'execvp') as execute:
                with self.assertRaises(KeyboardInterrupt):
                    wait.main()
                execute.assert_not_called()
                self.assertEqual(json.loads((output / 'dependency-state.json').read_text())['state'], 'WAITING_SUBTITLES')


if __name__ == '__main__':
    unittest.main()
