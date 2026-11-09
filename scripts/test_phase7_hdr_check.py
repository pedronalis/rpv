import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('hdr_check', Path(__file__).with_name('phase7-hdr-check.py'))
hdr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hdr)


class HdrReportTests(unittest.TestCase):
    def fixture(self, folder):
        report = dict(schema=1, status='SIMULATION_ONLY', physical_hdr=False, actual_wsi=False,
                      forced_process_exit=False, pending=['isolated_wsi', 'forced_process_exit', 'physical_monitors'], files={})
        def artifact(name, data):
            path = folder / name
            path.write_text(json.dumps(data))
            report['files'][str(path)] = hashlib.sha256(path.read_bytes()).hexdigest()
            return str(path)
        report['sources'] = {name: artifact(name + '.source.json', {}) for name in ('controller', 'observer', 'gpu_hdr', 'swapchain', 'osd', 'subtitle')}
        report['overlay_binary'] = artifact('overlay.binary.json', {})
        report['output_query'] = artifact('output.json', dict(route='read-only-wayland-output-descriptions', surface_created=False, vulkan_used=False, physical_hdr_verified=False))
        rows = [dict(scenario=name, controller=state, encoding=encoding, peak_nits=peak,
                     depth=10 if encoding == 'Hdr10Pq' else 8, metadata_peak=peak if encoding == 'Hdr10Pq' else None,
                     generation=index + 1, applies=index + 1)
                for index, (name, (state, encoding, peak)) in enumerate(hdr.SCENARIOS.items())]
        report['lifecycle'] = artifact('lifecycle.json', dict(kind='hdr-controller-simulation', physical_hdr=False,
                                                            actual_wsi=False, forced_process_exit=False, scenarios=rows))
        report['wire'] = [artifact(f'wire-{i}-{peak}.json', dict(id=i, peak_nits=peak, revision=revision,
                         primaries=9, transfer=16, information_done=True))
                          for i in (1, 2) for revision, peak in ((1, 600), (2, 1000))]
        report['overlay'] = artifact('overlay.json', dict(proof='player-overlay-rgb', variants=8, equal=98472,
                                     different=0, physical_hdr=False, maximum_relative=1e-6))
        report['overlay_negative'] = artifact('negative.json', dict(proof='player-overlay-rgb', different=10))
        return report

    def test_complete_simulation_is_not_real_hdr_acceptance(self):
        with tempfile.TemporaryDirectory() as temporary:
            report = self.fixture(Path(temporary))
            self.assertEqual(hdr.check(report), 'SIMULATION_ONLY')
            for key, value in [('physical_hdr', True), ('actual_wsi', True), ('forced_process_exit', True),
                               ('status', 'PASSED'), ('pending', [])]:
                broken = copy.deepcopy(report)
                broken[key] = value
                with self.subTest(key=key), self.assertRaises(AssertionError):
                    hdr.check(broken)

    def test_missing_changed_and_unpinned_evidence_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            report = self.fixture(Path(temporary))
            for key in ('wire', 'files'):
                broken = copy.deepcopy(report)
                broken[key] = [] if key == 'wire' else {}
                with self.subTest(key=key), self.assertRaises(AssertionError):
                    hdr.check(broken)
            broken = copy.deepcopy(report)
            del broken['files'][broken['overlay']]
            with self.assertRaises(AssertionError):
                hdr.check(broken)
            Path(report['overlay']).write_text('{}')
            with self.assertRaises(AssertionError):
                hdr.check(report)

    def test_matching_hashes_do_not_hide_bad_measured_states(self):
        for kind in ('lifecycle', 'wire', 'overlay', 'overlay_negative'):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as temporary:
                report = self.fixture(Path(temporary))
                path = Path(report[kind][0] if kind == 'wire' else report[kind])
                data = json.loads(path.read_text())
                if kind == 'lifecycle':
                    data['scenarios'][1]['encoding'] = 'Hdr10Pq'
                elif kind == 'wire':
                    data['information_done'] = False
                elif kind == 'overlay':
                    data['different'] = 1
                else:
                    data['different'] = 0
                path.write_text(json.dumps(data))
                report['files'][str(path)] = hashlib.sha256(path.read_bytes()).hexdigest()
                with self.assertRaises(AssertionError):
                    hdr.check(report)

    def test_nonfinite_values_are_rejected_before_validation(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'report.json'
            path.write_text('{"maximum_relative": NaN}')
            with self.assertRaises(ValueError):
                hdr.load(path)
