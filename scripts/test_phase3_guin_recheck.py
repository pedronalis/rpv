import importlib.util
from pathlib import Path
from types import SimpleNamespace
import unittest

spec=importlib.util.spec_from_file_location('recheck',Path(__file__).with_name('recheck-phase3-guin14.py'))
recheck=importlib.util.module_from_spec(spec);spec.loader.exec_module(recheck)


class RecheckTests(unittest.TestCase):
    def test_baseline_really_requests_120_seconds_and_cannot_pass_at_90(self):
        commands=[]
        def coverage(pts,baseline,duration,elapsed):
            target=90 if baseline else duration
            assert max(pts)>=(target-.25)*1e6
            assert elapsed>=target-3
        proof=SimpleNamespace(run=lambda *args:commands.append(args),validate_coverage=coverage)
        recheck.configure(proof)
        proof.run('hypr-isolado','run','phase3','--','player','--duration','93')
        self.assertEqual(commands[0][-1],'123')
        with self.assertRaises(AssertionError):proof.validate_coverage([0,90_000_000],True,120,93)
        proof.validate_coverage([0,120_000_000],True,120,123)
        proof.run('hypr-isolado','logs','phase3')
        self.assertEqual(commands[-1],('hypr-isolado','logs','phase3'))
