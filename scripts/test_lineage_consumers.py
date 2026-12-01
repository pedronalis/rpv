"""Consumer contracts, exercised in staging before changing any pinned helper."""
import copy
import importlib.util
import inspect
import json
import os
from pathlib import Path
import tempfile
import types
import unittest
from unittest.mock import patch

ROOT=Path('/home/pedro/dev/active/rpv')
HERE=Path(__file__).resolve().parent

def load(name):
    source=ROOT/'scripts'/name if os.environ.get('RPV_LINEAGE_RED') else HERE/name
    if not source.exists():source=HERE/name if (HERE/name).exists() else ROOT/'scripts'/name
    module=types.ModuleType('staged_'+name);module.__file__=str(ROOT/'scripts'/name)
    real=importlib.util.spec_from_file_location
    def redirect(label,path,*args,**kwargs):
        if Path(path).name=='phase3-integral-lineage.py':path=HERE/'phase3-integral-lineage.py'
        return real(label,path,*args,**kwargs)
    with patch.object(importlib.util,'spec_from_file_location',redirect):
        exec(compile(source.read_text(),module.__file__,'exec'),module.__dict__)
    return module

class ConsumerTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name);self.policy=load('phase3-integral-lineage.py')
        self.wait=load('wait-phase3-episodes.py');self.audio=load('native-audio-after-startup.py')
        self.rows=[];self.outcomes={};self.entries=[];self.completed=['120s validation timing','functional and exact ASS/PGS pixels','3 validation integrals and baseline controls']
        self.catalog=[{'name':name} for name in ('bokurano18','guin14','orangetown03')]
        for episode in self.catalog:
            for mode in ('baseline','full'):
                folder=self.root/episode['name']/mode;folder.mkdir(parents=True)
                row=dict(episode=episode['name'],mode=mode,folder=str(folder));self.rows.append(row)
                candidate=self.policy.ORIGINAL if episode['name']=='bokurano18' else 'new'
                outcome=dict(state='PASSED',checker_exit=0,candidate=dict(sha256=candidate),episode=episode,baseline=mode=='baseline',folder=str(folder),measured_hz=166.2,integral=True)
                receipt=folder/'outcome.json';receipt.write_text(json.dumps(outcome));self.outcomes[str(receipt)]=outcome
                if candidate==self.policy.ORIGINAL:self.entries.append(dict(row,candidate=candidate,receipt_sha256=self.policy.digest(receipt)))
                normal=folder/'normal.json';self.outcomes[str(normal)]=dict(outcome,candidate=dict(sha256='new'),integral=False,validation_mode='disabled')
                normal.write_text(json.dumps(self.outcomes[str(normal)]))
                self.completed.append(dict(normal_resources=str(normal)))
        self.ledger=dict(candidate='new',receipts=self.entries)
        self.full=dict(state='PASSED',candidate='new',passed=self.rows)
        self.state=dict(state='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE',candidate='new',validated_integrals=self.rows,completed=self.completed)
        self.resources=dict(measurements=[dict(episode=row['episode'],subtitles=row['mode']=='full',validation=v,window_wall_seconds=60,folder=row['folder'],candidate=self.policy.ORIGINAL if v=='enabled' and row['episode']=='bokurano18' else 'new',historical=v=='enabled' and row['episode']=='bokurano18') for row in self.rows for v in ('enabled','disabled')])

    def consume_audio(self):
        args=(self.state,self.full,self.resources,'new',lambda path:self.outcomes[str(path)])
        return self.audio.completed_sequence(*args,**({'ledger':self.ledger} if 'ledger' in inspect.signature(self.audio.completed_sequence).parameters else {}))

    def test_waiter_preserves_exactly_the_two_historical_bokurano_passes(self):
        old=dict(candidate=self.policy.ORIGINAL,passed=self.rows[:2])
        args=(old,'new',self.catalog)
        kwargs={'ledger':self.ledger} if 'ledger' in inspect.signature(self.wait.resume_passed).parameters else {}
        self.assertEqual(self.wait.resume_passed(*args,**kwargs),self.rows[:2])

    def test_audio_accepts_two_historical_and_four_new_integrals_with_six_new_resource_samples(self):
        receipts=self.consume_audio();self.assertEqual(len(receipts),12)
        historical=[row for row in receipts.values() if row['candidate']['sha256']==self.policy.ORIGINAL]
        self.assertEqual(len(historical),2)
        self.assertTrue(all(row['episode']['name']=='bokurano18' and row['integral'] for row in historical))

    def test_audio_rejects_historical_guin_or_normal_resource_sample(self):
        for row in (self.rows[2],self.rows[0]):
            path=str(Path(row['folder'])/('outcome.json' if row['episode']=='guin14' else 'normal.json'))
            original=copy.deepcopy(self.outcomes[path]);self.outcomes[path]['candidate']['sha256']=self.policy.ORIGINAL
            with self.subTest(path=path),self.assertRaises(AssertionError):self.consume_audio()
            self.outcomes[path]=original

    def test_waiter_does_not_preserve_changed_or_extra_historical_rows(self):
        for rows in (self.rows[:1],self.rows[:3],list(reversed(self.rows[:2]))):
            args=(dict(candidate=self.policy.ORIGINAL,passed=rows),'new',self.catalog)
            if 'ledger' not in inspect.signature(self.wait.resume_passed).parameters:continue
            with self.assertRaises(AssertionError):self.wait.resume_passed(*args,ledger=self.ledger)

    def test_audio_rejects_resource_report_that_relabels_old_or_new_candidate(self):
        for index,field,value in ((0,'candidate','new'),(0,'historical',False),(1,'candidate',self.policy.ORIGINAL),(1,'historical',True)):
            row=self.resources['measurements'][index];original=copy.deepcopy(row);row[field]=value
            with self.subTest(index=index,field=field),self.assertRaises(AssertionError):self.consume_audio()
            self.resources['measurements'][index]=original

    def manifest(self):
        path=self.root/'lineage.json';path.write_text(json.dumps(self.ledger))
        files={str(path):self.policy.digest(path)}
        files.update({str(Path(row['folder'])/'outcome.json'):row['receipt_sha256'] for row in self.entries})
        return dict(sha256='new',integral_lineage=str(path),files=files)

    def test_resource_report_labels_each_historical_sha_instead_of_relabelling_it(self):
        seq=load('phase3-startup-sequence.py');out=self.root/'output';out.mkdir()
        candidate=out/'startup-final-candidate';candidate.mkdir();(candidate/'manifest.json').write_text(json.dumps(self.manifest()))
        for row in self.rows:(Path(row['folder'])/'resources.jsonl').write_text(json.dumps(dict(validation_layer_loaded=False))+'\n')
        with patch.object(seq,'OUT',out),patch.object(seq,'SEQUENCE',out),patch.object(seq,'load',return_value=self.policy),patch.object(seq,'resource_window',return_value=dict(window_wall_seconds=60)):
            seq.resource_summary(self.state)
        rows=json.loads((out/'resource-summary.json').read_text())['measurements']
        self.assertEqual(len(rows),12)
        historical=[row for row in rows if row['historical']]
        self.assertEqual(len(historical),2)
        self.assertTrue(all(row['candidate']==self.policy.ORIGINAL and row['episode']=='bokurano18' and row['validation']=='enabled' for row in historical))

class PreludeTests(unittest.TestCase):
    setUp=ConsumerTests.setUp
    manifest=ConsumerTests.manifest
    def prepare(self):
        seq=load('phase3-startup-sequence.py');seq.short_waiter_status=lambda:'ActiveState=inactive\nMainPID=0\nInvocationID=one\n';out=self.root/'prelude';out.mkdir()
        (out/'media.json').write_text(json.dumps(self.catalog));manifest=self.manifest()
        golden=self.root/'ass-corrected.png';golden.write_bytes(b'unit-test-placeholder')
        manifest.update(ass_reference=str(golden),post_fix_prerequisites={})
        manifest['files'][str(golden)]=self.policy.digest(golden)
        for kind,baseline in (('short',False),('recheck',True)):
            path=self.root/(kind+'.json');path.write_text(json.dumps(dict(state='PASSED',checker_exit=0,candidate=dict(sha256='new'),episode=self.catalog[1],baseline=baseline,integral=False,measured_hz=166.2,first_pts_us=0,last_pts_us=122_831_000,elapsed_seconds=123.5)))
            manifest['files'][str(path)]=self.policy.digest(path);manifest['post_fix_prerequisites'][kind]=str(path)
        return seq,out,manifest

    def test_post_fix_requires_both_new_strict_prerequisites(self):
        seq,out,manifest=self.prepare()
        with patch.object(seq,'OUT',out),patch.object(seq,'load',return_value=self.policy):
            self.assertEqual(seq.post_fix_prelude(manifest),manifest['post_fix_prerequisites'])
            for kind in ('short','recheck'):
                for field,value in (('state','FAILED'),('candidate',dict(sha256=self.policy.ORIGINAL)),('last_pts_us',90_000_000),('validation_mode','disabled'),('baseline',kind=='short'),('measured_hz',60)):
                    bad=copy.deepcopy(manifest);path=Path(bad['post_fix_prerequisites'][kind]);original=path.read_bytes();receipt=json.loads(original);receipt[field]=value;path.write_text(json.dumps(receipt));bad['files'][str(path)]=self.policy.digest(path)
                    with self.subTest(kind=kind,field=field),self.assertRaises(AssertionError):seq.post_fix_prelude(bad)
                    path.write_bytes(original)

    def test_changed_prerequisite_or_unpinned_golden_closes_gate(self):
        seq,out,manifest=self.prepare()
        with patch.object(seq,'OUT',out),patch.object(seq,'load',return_value=self.policy):
            bad=copy.deepcopy(manifest);del bad['files'][bad['ass_reference']]
            with self.assertRaisesRegex(AssertionError,'golden required'):seq.post_fix_prelude(bad)
            path=Path(manifest['post_fix_prerequisites']['short']);path.write_text('{}')
            with self.assertRaisesRegex(AssertionError,'receipt changed'):seq.post_fix_prelude(manifest)

    def test_new_short_state_reaches_offscreen_admission_without_rewriting_history(self):
        import datetime
        seq,out,manifest=self.prepare();tools=out/'tools';tools.mkdir();path=tools/'wait-state.json'
        old=dict(state='STOPPED',candidate=self.policy.ORIGINAL,exit_code=0,outcome=dict(state='PASSED'))
        original=json.dumps(old).encode();path.write_bytes(original)
        guard=load('phase7-offscreen-guard.py');now=datetime.datetime.now().astimezone()
        waiting=dict(state='WAITING_FUNCTIONAL',candidate='new',time=now.isoformat())
        finished=dict(state='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE',candidate='new')
        monitors=[dict(name='DP-3',dpmsStatus=False),dict(name='HDMI-A-4',disabled=True)]
        receipt=dict(state='SUBTITLE_PROOFS_FINISHED',candidate='new')
        self.assertFalse(guard.finished_window(old,finished,monitors,receipt))
        with patch.object(seq,'OUT',out),patch.object(seq,'TOOLS',tools),patch.object(seq,'load',return_value=self.policy):
            prerequisites=seq.post_fix_prelude(manifest)
            getattr(seq,'publish_post_fix_short',lambda *_:None)(manifest,prerequisites)
        current=json.loads(path.read_text())
        self.assertTrue(guard.admissible(current,waiting,monitors,now))
        self.assertTrue(guard.finished_window(current,finished,monitors,receipt))
        self.assertEqual(seq.short_verdict(current,'new'),'passed')
        self.assertEqual(current['result'],manifest['post_fix_prerequisites']['short'])
        backups=list(tools.glob('wait-state.before-post-fix-*.json'))
        self.assertEqual(len(backups),1);self.assertEqual(backups[0].read_bytes(),original)
        before=path.read_bytes()
        with patch.object(seq,'OUT',out),patch.object(seq,'TOOLS',tools),patch.object(seq,'load',return_value=self.policy):
            seq.publish_post_fix_short(manifest,prerequisites)
            self.assertEqual(path.read_bytes(),before)
            path.write_text(json.dumps(dict(current,state='RUNNING',child_pid=123)))
            active=path.read_bytes()
            with self.assertRaisesRegex(AssertionError,'not stopped'):seq.publish_post_fix_short(manifest,prerequisites)
            self.assertEqual(path.read_bytes(),active)

    def test_stopped_json_cannot_overwrite_a_live_short_service(self):
        seq,out,manifest=self.prepare();tools=out/'tools';tools.mkdir();path=tools/'wait-state.json'
        original=json.dumps(dict(state='STOPPED',child_pid=None,candidate=self.policy.ORIGINAL)).encode();path.write_bytes(original)
        with patch.object(seq,'OUT',out),patch.object(seq,'TOOLS',tools),patch.object(seq,'load',return_value=self.policy),patch.object(seq,'short_waiter_status',return_value='ActiveState=active\nMainPID=123\nInvocationID=one\n'):
            receipts=seq.post_fix_prelude(manifest)
            with self.assertRaisesRegex(AssertionError,'short service'):seq.publish_post_fix_short(manifest,receipts)
        self.assertEqual(path.read_bytes(),original);self.assertEqual(list(tools.iterdir()),[path])

    def test_short_service_restart_closes_publication_without_writing(self):
        seq,out,manifest=self.prepare();tools=out/'tools';tools.mkdir();path=tools/'wait-state.json'
        original=json.dumps(dict(state='STOPPED',child_pid=None,candidate=self.policy.ORIGINAL)).encode();path.write_bytes(original)
        statuses=['ActiveState=inactive\nMainPID=0\nInvocationID=one\n','ActiveState=inactive\nMainPID=0\nInvocationID=two\n']
        with patch.object(seq,'OUT',out),patch.object(seq,'TOOLS',tools),patch.object(seq,'load',return_value=self.policy),patch.object(seq,'short_waiter_status',side_effect=statuses):
            receipts=seq.post_fix_prelude(manifest)
            with self.assertRaisesRegex(AssertionError,'short service'):seq.publish_post_fix_short(manifest,receipts)
        self.assertEqual(path.read_bytes(),original);self.assertEqual(list(tools.iterdir()),[path])

if __name__=='__main__':unittest.main()
