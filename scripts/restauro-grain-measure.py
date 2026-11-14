#!/usr/bin/env python3
"""Measure four read-only sources using the exact native production scanner.

The manifest and all library paths/results stay in ignored target/restauro.
Run via cpu.sh after building rpv's grain-measure example.
"""
import json
import os
from pathlib import Path
import subprocess
import sys


def main():
    items = json.loads(Path(sys.argv[1]).read_text())
    assert len(items) == 4
    output = Path('target/restauro/grain')
    output.mkdir(parents=True, exist_ok=True)
    binary = Path(os.environ['CARGO_TARGET_DIR']) / 'release/examples/grain-measure'
    summary = []
    for index, item in enumerate(items):
        model = output / f'{index}.grain'
        result = subprocess.run([str(binary), item['path'], str(model)], capture_output=True, text=True)
        (output / f'{index}.log').write_text(result.stderr)
        result.check_returncode()
        report = dict(label=item['label'], **json.loads(result.stdout))
        assert report['keyframes'], 'no real keyframes measured'
        summary.append(report)
        (output / 'measurement.json').write_text(json.dumps(summary, indent=2) + '\n')
        print(json.dumps(report), flush=True)
        if item.get('expected_empty'):
            assert all(not p['points'] for p in report['planes']), report


if __name__ == '__main__':
    main()
