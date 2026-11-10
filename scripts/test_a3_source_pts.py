import copy
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

spec=importlib.util.spec_from_file_location('a3_source_pts',Path(__file__).with_name('a3-source-pts.py'))
pts=importlib.util.module_from_spec(spec);spec.loader.exec_module(pts)
RUN=pts.OUT/'aac-full-20261110-112754'
FPS=str(24000/1001)


class SourcePtsTests(unittest.TestCase):
    @unittest.skipUnless((RUN/'timing.csv').exists() and pts.PTS.exists(),'recorded AAC run or source PTS oracle missing')
    def test_recorded_aac_run_fails_nominal_cadence_and_passes_source_pts(self):
        nominal=subprocess.run([str(pts.CHECKER),str(RUN/'timing.csv'),'--fps',FPS],capture_output=True,text=True,timeout=120)
        self.assertEqual(nominal.returncode,1,nominal.stdout)
        self.assertIn('cadência incorreta: 2',nominal.stdout)
        reference=subprocess.run(['/usr/bin/python3',str(Path(pts.__file__).resolve()),str(RUN/'timing.csv'),'--fps',FPS],
                                 capture_output=True,text=True,timeout=120)
        self.assertEqual(reference.returncode,0,reference.stdout+reference.stderr)
        self.assertIn('referência de cadência: ',reference.stdout)
        self.assertIn('cadência incorreta: 0',reference.stdout)

    def test_checker_mode_binds_only_matrix_episodes_and_refuses_a_second_reference(self):
        catalog=[dict(name='aac',path=str(pts.MATRIX)),dict(name='heaac',path='/movies/jinroh.mkv')]
        self.assertEqual(pts.reference_for(Path('/x/aac-full-20261110-1/timing.csv'),catalog),pts.PTS)
        for csv in ('/x/heaac-full-1/timing.csv','/x/unknown-full-1/timing.csv'):
            with self.subTest(csv=csv),self.assertRaises(SystemExit):pts.reference_for(Path(csv),catalog)
        with self.assertRaises(SystemExit):pts.checker_command(['t.csv','--fps',FPS,'--source-pts','x'],catalog)

    def test_pts_conversion_is_microseconds_strictly_increasing(self):
        frames=[dict(best_effort_timestamp_time='0.083000'),dict(best_effort_timestamp_time='0.000000'),dict(best_effort_timestamp_time='0.042000')]
        self.assertEqual(pts.microseconds(frames),[0,42000,83000])
        with self.assertRaises(AssertionError):pts.microseconds(frames+[dict(best_effort_timestamp_time='0.042000')])
        with self.assertRaises(AssertionError):pts.microseconds([dict(best_effort_timestamp_time='N/A')])

    def receipt_fixture(self,root):
        folder=root/'aac-full-1';folder.mkdir()
        for name,text in (('timing.csv','seq\n'),('timing-check.log','cadência incorreta: 2\n'),(pts.LOG,'cadência incorreta: 0\n')):
            (folder/name).write_text(text)
        raw=dict(state='FAILED',checker_exit=1,folder=str(folder),baseline=False,candidate=dict(sha256='audio'),episode=dict(name='aac'))
        (folder/'outcome.json').write_text(json.dumps(raw))
        checker=root/'checker';checker.write_bytes(b'bin');reference=root/'pts.txt';reference.write_text('0\n42000\n')
        wrapper=root/'wrapper.py';wrapper.write_text('#')
        return folder,pts.receipt(folder,0,checker=checker,wrapper=wrapper,reference=reference,kernel=dict(xid=[]))

    def test_receipt_preserves_raw_evidence_and_pins_every_input(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder,receipt=self.receipt_fixture(Path(temporary))
            self.assertEqual((receipt['state'],receipt['checker_exit']),('PASSED',0))
            self.assertEqual((receipt['rejudged']['raw_state'],receipt['rejudged']['raw_checker_exit']),('FAILED',1))
            self.assertIn('recorded',receipt['rejudged']['method'])
            self.assertEqual(json.loads((folder/'outcome.json').read_text())['state'],'FAILED')
            pts.verify_receipt(receipt)
            for name in ('timing.csv','outcome.json',pts.LOG):
                bad=copy.deepcopy(receipt);path=folder/name;original=path.read_bytes()
                path.write_bytes(original+b' ')
                with self.subTest(name=name),self.assertRaises(AssertionError):pts.verify_receipt(bad)
                path.write_bytes(original)
            self.assertEqual(pts.receipt(folder,1,checker=Path(receipt['rejudged']['checker']),wrapper=Path(receipt['rejudged']['wrapper']),
                reference=Path(receipt['rejudged']['source_pts']),kernel={})['state'],'FAILED')

    def test_receipt_refuses_kernel_errors_or_a_failed_raw_safety_check(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder,receipt=self.receipt_fixture(Path(temporary))
            raw=json.loads((folder/'outcome.json').read_text());raw['error']='cleanup failed'
            (folder/'outcome.json').write_text(json.dumps(raw))
            with self.assertRaises(AssertionError):
                pts.receipt(folder,0,checker=Path(receipt['rejudged']['checker']),wrapper=Path(receipt['rejudged']['wrapper']),
                            reference=Path(receipt['rejudged']['source_pts']),kernel={})
            raw.pop('error');(folder/'outcome.json').write_text(json.dumps(raw))
            with self.assertRaises(AssertionError):
                pts.receipt(folder,0,checker=Path(receipt['rejudged']['checker']),wrapper=Path(receipt['rejudged']['wrapper']),
                            reference=Path(receipt['rejudged']['source_pts']),kernel=dict(xid=['NVRM: Xid 79']))


if __name__=='__main__':unittest.main()
