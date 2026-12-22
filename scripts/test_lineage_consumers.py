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

if __name__=='__main__':unittest.main()
