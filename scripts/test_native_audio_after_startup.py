import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('adapter',Path(__file__).with_name('native-audio-after-startup.py'))
adapter = importlib.util.module_from_spec(spec)
spec.loader.exec_module(adapter)


class SequenceReceiptTests(unittest.TestCase):
    def fixture(self):
        full = dict(state='PASSED',candidate='new',passed=[dict(episode=e,mode=m,folder=f'/{e}/{m}')
            for e in ('bokurano18','guin14','orangetown03') for m in ('baseline','full')])
        completed = ['120s validation timing','functional and exact ASS/PGS pixels','3 validation integrals and baseline controls']
        outcomes = {}
        for row in full['passed']:
            outcome = dict(state='PASSED',checker_exit=0,candidate=dict(sha256='new'),episode=dict(name=row['episode']),
                baseline=row['mode']=='baseline',folder=row['folder'],measured_hz=166.2,integral=True)
            outcomes[row['folder']+'/outcome.json'] = outcome
            path = row['folder']+'/normal.json'
            outcomes[path] = dict(outcome,integral=False,validation_mode='disabled')
            completed.append(dict(normal_resources=path))
        state = dict(state='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE',candidate='new',validated_integrals=full['passed'],completed=completed)
        resources = dict(measurements=[dict(episode=e,subtitles=s,validation=v,window_wall_seconds=60,folder=f'/{e}/{"full" if s else "baseline"}')
            for e in ('bokurano18','guin14','orangetown03') for s in (True,False) for v in ('enabled','disabled')])
        return state,full,resources,outcomes

    def check(self, fixture):
        state,full,resources,outcomes = fixture
        return adapter.completed_sequence(state,full,resources,'new',lambda path:outcomes[str(path)])

    def test_all_twelve_receipts_are_required_before_audio(self):
        fixture = self.fixture()
        self.assertEqual(len(self.check(fixture)),12)
        for index,key,value in [(0,'state','WAITING_FUNCTIONAL'),(0,'candidate','old'),(0,'child_pid',123),
                                (1,'state','FAILED'),(1,'passed',[]),(2,'measurements',[])]:
            bad = copy.deepcopy(fixture)
            bad[index][key] = value
            with self.assertRaises(AssertionError): self.check(bad)
        bad=copy.deepcopy(fixture)
        bad[0]['completed'].pop()
        with self.assertRaises(AssertionError): self.check(bad)

    def test_wrong_candidate_failure_duplicate_or_wrong_validation_rejects(self):
        for field,value in [('state','FAILED'),('checker_exit',1),('candidate',dict(sha256='old')),('measured_hz',62)]:
            bad=copy.deepcopy(self.fixture())
            bad[3]['/bokurano18/baseline/outcome.json'][field]=value
            with self.assertRaises(AssertionError): self.check(bad)
        bad=copy.deepcopy(self.fixture())
        bad[2]['measurements'][-1]=bad[2]['measurements'][0]
        with self.assertRaises(AssertionError): self.check(bad)

    def test_normal_samples_cannot_impersonate_validation_integrals(self):
        for field,value in [('integral',False),('validation_mode','disabled')]:
            bad=copy.deepcopy(self.fixture())
            bad[3]['/bokurano18/full/outcome.json'][field]=value
            with self.assertRaises(AssertionError): self.check(bad)
        bad=copy.deepcopy(self.fixture())
        bad[3]['/bokurano18/full/normal.json']['validation_mode']='enabled'
        with self.assertRaises(AssertionError): self.check(bad)

    def test_resource_summary_cannot_point_at_another_run(self):
        bad=copy.deepcopy(self.fixture())
        bad[2]['measurements'][0]['folder']='/old/run'
        with self.assertRaises(AssertionError): self.check(bad)
        for field,value in [('integral',True),('checker_exit',1)]:
            bad=copy.deepcopy(self.fixture())
            bad[3]['/bokurano18/full/normal.json'][field]=value
            with self.assertRaises(AssertionError): self.check(bad)

    def test_service_running_restart_or_receipt_change_closes_gate(self):
        state,full,resources,outcomes=self.fixture()
        stopped='ActiveState=inactive\nMainPID=0\nResult=success\nInvocationID=one\n'
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);seq=root/'target/phase3-8/startup-sequence';seq.mkdir(parents=True)
            (seq/'state.json').write_text(json.dumps(state));(seq/'resource-summary.json').write_text(json.dumps(resources))
            (seq.parent/'wait-state.json').write_text(json.dumps(full))
            canonical=seq.parent/'candidate/manifest.json';canonical.parent.mkdir();canonical.write_text('{}')
            manifest=dict(phase3_candidate='new',phase3_manifest_sha256=adapter.digest(canonical))
            real_read=Path.read_text
            def read(path,*args,**kwargs):
                return json.dumps(outcomes[str(path)]) if str(path) in outcomes else real_read(path,*args,**kwargs)
            with patch.object(adapter,'ROOT',root),patch.object(adapter,'SEQUENCE',seq),patch.object(Path,'read_text',read):
                with patch.object(adapter,'service_status',return_value=stopped):
                    self.assertEqual(adapter.phase3_snapshot(manifest)['state'],'SUBTITLE_PROOFS_FINISHED')
                for statuses in ([stopped.replace('inactive','active'),stopped], [stopped,stopped.replace('one','two')]):
                    with patch.object(adapter,'service_status',side_effect=statuses):
                        with self.assertRaises(adapter.base.episode.GpuUnavailable): adapter.phase3_snapshot(manifest)
                def race():
                    (seq/'state.json').write_text(json.dumps(dict(state,state='RUNNING')))
                    return stopped
                with patch.object(adapter,'service_status',side_effect=race):
                    with self.assertRaises(adapter.base.episode.GpuUnavailable): adapter.phase3_snapshot(manifest)

    def test_reentry_uses_the_adapter_and_preserves_original_files(self):
        original=Path(adapter.base.__file__)
        before=adapter.digest(original)
        base=adapter.configure()
        self.assertEqual(base.__file__,str(Path(adapter.__file__).resolve()))
        self.assertIs(base.phase3_snapshot,adapter.phase3_snapshot)
        self.assertEqual(base.OUT,adapter.OUT)
        self.assertEqual(adapter.digest(original),before)


if __name__ == '__main__':
    unittest.main()
