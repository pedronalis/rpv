import importlib.util
import json
from pathlib import Path
from types import SimpleNamespace
import tempfile
import unittest

spec=importlib.util.spec_from_file_location('mode',Path(__file__).with_name('phase3-output-mode.py'))
mode=importlib.util.module_from_spec(spec);spec.loader.exec_module(mode)

class ModeTests(unittest.TestCase):
    def exercise(self, states, timeout=.2):
        tick=[0.0]; reads=[]
        def clock():return tick[0]
        def sleep(dt):tick[0]+=dt
        def run(*args):
            if args == ('hypr-isolado','ctl','-j','monitors'):
                at=min(len(reads),len(states)-1);reads.append(at)
                return SimpleNamespace(stdout=json.dumps(states[at]))
            return SimpleNamespace(stdout='')
        temp=tempfile.TemporaryDirectory();self.addCleanup(temp.cleanup)
        call=mode.settled_queries(run,temp.name,clock=clock,sleep=sleep,timeout=timeout)
        call('hypr-isolado','monitor','WAYLAND-1','2560x1440@165','auto','1')
        return call,reads,Path(temp.name)

    def test_waits_for_geometry_and_refresh_commit_before_returning_query(self):
        final=[dict(name='WAYLAND-1',width=2560,height=1440,refreshRate=166.1)]
        call,reads,folder=self.exercise([[dict(name='WAYLAND-1',width=1280,height=720,refreshRate=60)],
            [dict(name='WAYLAND-1',width=2560,height=1440,refreshRate=60)],final])
        self.assertEqual(json.loads(call('hypr-isolado','ctl','-j','monitors').stdout),final)
        self.assertEqual(len(reads),3)
        self.assertEqual(len(json.loads((folder/'mode-settle.json').read_text())),3)

    def test_timeout_or_wrong_output_never_confirms_mode(self):
        for state in [[],[dict(name='OTHER',width=2560,height=1440,refreshRate=165)],
                      [dict(name='WAYLAND-1',width=2560,height=1440,refreshRate=60)]]:
            call,reads,folder=self.exercise([state])
            with self.assertRaisesRegex(RuntimeError,'did not reach'):call('hypr-isolado','ctl','-j','monitors')
            self.assertGreaterEqual(len(reads),4)
            self.assertTrue((folder/'mode-settle.json').exists())

    def test_initial_query_is_not_filtered_before_mode_request(self):
        calls=[]
        def run(*args):calls.append(args);return SimpleNamespace(stdout='[]')
        with tempfile.TemporaryDirectory() as folder:
            call=mode.settled_queries(run,folder)
            self.assertEqual(call('hypr-isolado','ctl','-j','monitors').stdout,'[]')
        self.assertEqual(len(calls),1)

if __name__=='__main__':unittest.main()
