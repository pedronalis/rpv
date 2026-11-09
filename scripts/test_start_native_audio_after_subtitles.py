import importlib.util
from pathlib import Path
import types
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('dependency',Path(__file__).with_name('start-native-audio-after-subtitles.py'))
wait=importlib.util.module_from_spec(spec);spec.loader.exec_module(wait)


class DependencyTests(unittest.TestCase):
    def test_waiter_never_uses_the_protected_unit_before_the_sequence_finishes(self):
        with patch.object(wait.audio,'phase3_snapshot',side_effect=wait.audio.base.episode.GpuUnavailable('3.8 running')),patch.object(wait.audio.base,'bounded_run') as query:
            with self.assertRaises(wait.audio.base.episode.GpuUnavailable):wait.ready({})
            query.assert_not_called()

    def test_existing_audio_owner_is_not_replaced(self):
        with patch.object(wait.audio,'phase3_snapshot',return_value={'receipt':'complete'}):
            for text in ('MainPID=2\nActiveState=active\n','MainPID=0\nActiveState=failed\n'):
                with patch.object(wait.audio.base,'bounded_run',return_value=types.SimpleNamespace(stdout=text)):
                    with self.assertRaises(wait.audio.base.episode.GpuUnavailable):wait.ready({})
            with patch.object(wait.audio.base,'bounded_run',return_value=types.SimpleNamespace(stdout='MainPID=0\nActiveState=inactive\n')):
                self.assertEqual(wait.ready({}),{'receipt':'complete'})

    def test_launch_has_distinct_parent_and_protected_child_and_binds_cancellation(self):
        args=wait.command()
        self.assertIn('--unit=rpv-native-audio-wait',args)
        self.assertIn('BindsTo=rpv-native-audio-after-subtitles.service',args)
        self.assertNotEqual(wait.UNIT,'rpv-native-audio-wait.service')
        self.assertIn('KillMode=control-group',args)
        self.assertEqual(args[-2:],['/home/pedro/dev/active/rpv/scripts/native-audio-after-startup.py','--wait'])


if __name__=='__main__':unittest.main()
