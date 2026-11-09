#!/usr/bin/env python3
"""Verify bounded HDR simulation evidence without promoting it to real HDR acceptance."""
import argparse
import hashlib
import json
import math
from pathlib import Path

SCENARIOS = {
    'enter_fullscreen': ('Hdr', 'Hdr10Pq', 600),
    'exit_fullscreen': ('Sdr', 'Sdr', 100),
    'sdr_to_hdr': ('Hdr', 'Hdr10Pq', 600),
    'hdr_to_sdr': ('Sdr', 'Sdr', 100),
    'monitor_change_restores_first': ('Hdr', 'Hdr10Pq', 1000),
    'output_loss': ('Sdr', 'Sdr', 100),
    'partial_apply_failure': ('Sdr', 'Sdr', 100),
    'normal_close': ('Sdr', 'Sdr', 100),
    'foreign_generation_preserved': ('Sdr', 'Sdr', 100),
}


def load(path):
    def reject(value):
        raise ValueError('non-finite JSON: ' + value)
    return json.loads(Path(path).read_text(), parse_constant=reject)


def check(report):
    assert report['schema'] == 1 and report['status'] == 'SIMULATION_ONLY'
    assert report['physical_hdr'] is False and report['actual_wsi'] is False
    assert report['forced_process_exit'] is False
    assert set(report['pending']) == {'isolated_wsi', 'forced_process_exit', 'physical_monitors'}
    files = report['files']
    assert files and all(Path(path).is_absolute() for path in files)
    for path, expected in files.items():
        with Path(path).open('rb') as file:
            assert hashlib.file_digest(file, 'sha256').hexdigest() == expected, path
    def artifact(path):
        assert path in files, 'unpinned evidence: ' + path
        return load(path)
    assert set(report['sources']) == {'controller', 'observer', 'gpu_hdr', 'swapchain', 'osd', 'subtitle'}
    assert all(path in files for path in report['sources'].values())
    assert report['overlay_binary'] in files
    observed = artifact(report['output_query'])
    assert observed['route'] == 'read-only-wayland-output-descriptions'
    assert all(observed[key] is False for key in ('surface_created', 'vulkan_used', 'physical_hdr_verified'))
    lifecycle = artifact(report['lifecycle'])
    assert lifecycle['kind'] == 'hdr-controller-simulation'
    assert all(lifecycle[key] is False for key in ('physical_hdr', 'actual_wsi', 'forced_process_exit'))
    rows = lifecycle['scenarios']
    assert len(rows) == len(SCENARIOS) and {r['scenario'] for r in rows} == set(SCENARIOS)
    for row in rows:
        controller, encoding, peak = SCENARIOS[row['scenario']]
        assert (row['controller'], row['encoding'], row['peak_nits']) == (controller, encoding, peak)
        assert row['depth'] == (10 if encoding == 'Hdr10Pq' else 8)
        assert row['metadata_peak'] == (peak if encoding == 'Hdr10Pq' else None)
        assert type(row['generation']) is int and row['generation'] > 0
        assert type(row['applies']) is int and row['applies'] > 0
    wires = [artifact(path) for path in report['wire']]
    assert len(wires) == 4
    assert sorted((r['id'], r['peak_nits']) for r in wires) == [(1, 600), (1, 1000), (2, 600), (2, 1000)]
    for row in wires:
        assert row['information_done'] is True and (row['primaries'], row['transfer']) == (9, 16)
    for output in (1, 2):
        versions = {r['peak_nits']: r['revision'] for r in wires if r['id'] == output}
        assert versions[1000] > versions[600] > 0
    overlay = artifact(report['overlay'])
    assert overlay['proof'] == 'player-overlay-rgb' and overlay['variants'] == 8
    assert overlay['equal'] == 98472 and overlay['different'] == 0 and overlay['physical_hdr'] is False
    assert math.isfinite(overlay['maximum_relative']) and 0 <= overlay['maximum_relative'] <= 1e-4
    negative = artifact(report['overlay_negative'])
    assert negative['proof'] == 'player-overlay-rgb' and negative['different'] > 0
    return 'SIMULATION_ONLY'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check-report', type=Path, required=True)
    args = parser.parse_args()
    check(load(args.check_report))
    print('Simulação HDR conferida; WSI, encerramento forçado e monitores reais seguem pendentes.')


if __name__ == '__main__':
    main()
