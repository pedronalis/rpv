"""Keep the two explicitly preserved Bokurano receipts under their original SHA."""
import hashlib
import json
from pathlib import Path

ORIGINAL = 'bf8fa04fb3852c34fc889c035e410ed2b563103b4ec643d414e34954a98bf8fa'


def digest(path):
    with Path(path).open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()


def validate_ledger(ledger, candidate):
    assert ledger['candidate'] == candidate, 'lineage belongs to another candidate'
    entries = ledger['receipts']
    assert len(entries) == 2, 'only the two preserved Bokurano receipts are allowed'
    assert {(row['episode'], row['mode']) for row in entries} == {
        ('bokurano18', 'baseline'), ('bokurano18', 'full')}, 'invalid preserved episode/mode'
    assert len({row['folder'] for row in entries}) == 2, 'duplicate preserved receipt'
    assert all(row['candidate'] == ORIGINAL for row in entries), 'invalid historical candidate'
    assert candidate != ORIGINAL, 'lineage must declare the new candidate'
    return ledger


def load(manifest):
    path = manifest.get('integral_lineage')
    if path is None:
        return None
    assert path in manifest['files'] and digest(path) == manifest['files'][path], 'lineage must be byte-pinned'
    ledger = validate_ledger(json.loads(Path(path).read_text()), manifest['sha256'])
    for row in ledger['receipts']:
        receipt = str(Path(row['folder'])/'outcome.json')
        assert manifest['files'].get(receipt) == row['receipt_sha256'], 'historical receipt must be byte-pinned'
    return ledger


def validate(row, outcome, candidate, ledger=None):
    assert outcome['state'] == 'PASSED' and outcome['checker_exit'] == 0, 'integral did not pass'
    assert outcome.get('integral') is True and outcome.get('validation_mode', 'enabled') == 'enabled', 'validation integral required'
    assert row['episode'] == outcome['episode']['name'] and row['mode'] in ('baseline', 'full'), 'episode/mode changed'
    assert outcome['baseline'] is (row['mode'] == 'baseline'), 'baseline mode changed'
    assert outcome['folder'] == row['folder'], 'receipt folder changed'
    actual = outcome['candidate']['sha256']
    if actual == candidate:
        return actual
    assert ledger is not None, 'historical integral has no authorized lineage'
    validate_ledger(ledger, candidate)
    entries = [entry for entry in ledger['receipts'] if
        (entry['episode'], entry['mode'], entry['folder'], entry['candidate']) ==
        (row['episode'], row['mode'], row['folder'], actual)]
    assert len(entries) == 1, 'integral is not one of the two preserved receipts'
    path = Path(row['folder'])/'outcome.json'
    assert digest(path) == entries[0]['receipt_sha256'], 'historical receipt bytes changed'
    assert json.loads(path.read_text()) == outcome, 'historical receipt object changed'
    return actual
