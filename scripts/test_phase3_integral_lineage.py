import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
spec=importlib.util.spec_from_file_location('lineage',Path(__file__).with_name('phase3-integral-lineage.py'))
policy=importlib.util.module_from_spec(spec);spec.loader.exec_module(policy)

class LineageTests(unittest.TestCase):
    def fixture(self, directory):
        entries=[];outcomes=[];rows=[]
        for mode in ('baseline','full'):
            folder=Path(directory)/mode;folder.mkdir()
            row={'episode':'bokurano18','mode':mode,'folder':str(folder)}
            outcome={'state':'PASSED','checker_exit':0,'integral':True,'validation_mode':'enabled','episode':{'name':'bokurano18'},'baseline':mode=='baseline','folder':str(folder),'candidate':{'sha256':policy.ORIGINAL}}
            (folder/'outcome.json').write_text(json.dumps(outcome))
            entries.append(dict(row,candidate=policy.ORIGINAL,receipt_sha256=policy.digest(folder/'outcome.json')))
            rows.append(row);outcomes.append(outcome)
        return {'candidate':'new','receipts':entries},rows,outcomes

    def test_two_preserved_receipts_keep_their_real_candidate(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger,rows,outcomes=self.fixture(directory)
            for row,outcome in zip(rows,outcomes):
                self.assertEqual(policy.validate(row,outcome,'new',ledger),policy.ORIGINAL)
            current=dict(outcomes[0],candidate={'sha256':'new'})
            self.assertEqual(policy.validate(rows[0],current,'new',ledger),'new')

    def test_no_blanket_history_exception(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger,rows,outcomes=self.fixture(directory)
            for mutation in ('guin','third','sha','folder','failed','bytes'):
                with self.subTest(mutation=mutation):
                    l=copy.deepcopy(ledger);r=copy.deepcopy(rows[0]);o=copy.deepcopy(outcomes[0])
                    if mutation=='guin':l['receipts'][0]['episode']='guin14'
                    if mutation=='third':l['receipts'].append(l['receipts'][0])
                    if mutation=='sha':o['candidate']['sha256']='other'
                    if mutation=='folder':r['folder']+='/other'
                    if mutation=='failed':o['state']='FAILED';o['checker_exit']=1
                    if mutation=='bytes':(Path(r['folder'])/'outcome.json').write_text('{}')
                    with self.assertRaises(AssertionError):policy.validate(r,o,'new',l)
                    (Path(rows[0]['folder'])/'outcome.json').write_text(json.dumps(outcomes[0]))

    def test_unpinned_ledger_or_receipt_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger,rows,outcomes=self.fixture(directory);path=Path(directory)/'lineage.json';path.write_text(json.dumps(ledger))
            manifest={'sha256':'new','integral_lineage':str(path),'files':{str(path):policy.digest(path)}}
            with self.assertRaisesRegex(AssertionError,'receipt must be byte-pinned'):policy.load(manifest)
            manifest['files'].update({str(Path(r['folder'])/'outcome.json'):r['receipt_sha256'] for r in ledger['receipts']})
            self.assertEqual(policy.load(manifest),ledger)
            path.write_text('{}')
            with self.assertRaisesRegex(AssertionError,'lineage must be byte-pinned'):policy.load(manifest)

    def test_without_ledger_the_single_sha_rule_remains(self):
        with tempfile.TemporaryDirectory() as directory:
            ledger,rows,outcomes=self.fixture(directory)
            with self.assertRaisesRegex(AssertionError,'no authorized lineage'):policy.validate(rows[0],outcomes[0],'new')
