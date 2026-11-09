import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import signal
import tempfile
from types import SimpleNamespace
from unittest.mock import patch
import unittest
import uuid

PATH = Path(__file__).with_name('phase3-startup-sequence.py')
spec = importlib.util.spec_from_file_location('sequence', PATH)
sequence = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sequence)


class AcceptanceTests(unittest.TestCase):
    def state(self):
        return dict(state='STOPPED', exit_code=0, outcome=dict(state='PASSED', checker_exit=0,
            candidate=dict(sha256='expected'), first_pts_us=0, last_pts_us=120_100_000,
            elapsed_seconds=123, measured_hz=166.1))

    def test_direct_input_hash_entrypoint_refuses_a_shell_before_reading_media(self):
        cpu=sequence.load('cpu_test',PATH.with_name('cpu-proof-guard.py'))
        with patch.object(cpu,'current_group',side_effect=RuntimeError('private service required')),patch.object(sequence,'load',return_value=cpu),patch.object(sequence,'verify_input_bytes') as read:
            with self.assertRaisesRegex(RuntimeError,'private service'):
                sequence.verify_inputs_entrypoint()
        read.assert_not_called()

    def test_only_a_complete_original_gate_for_the_expected_candidate_continues(self):
        self.assertEqual(sequence.short_verdict(self.state(), 'expected'), 'passed')
        for key, value in [('state', 'ERROR'), ('checker_exit', 1), ('last_pts_us', 119_716_000),
                           ('first_pts_us', 500_000), ('elapsed_seconds', 10), ('measured_hz', 62.4),
                           ('candidate', {'sha256': 'different'})]:
            state = self.state()
            state['outcome'][key] = value
            self.assertEqual(sequence.short_verdict(state, 'expected'), 'failed', key)
        for state in [{'state': 'STOPPED'}, {'state': 'INTERRUPTED'}, {'state': 'STOPPED', 'outcome': None}]:
            self.assertEqual(sequence.short_verdict(state, 'expected'), 'failed')
        self.assertEqual(sequence.short_verdict({'state': 'WAITING'}, 'expected'), 'pending')

    def test_short_retry_publication_is_pending_but_a_measured_failure_is_terminal(self):
        self.assertEqual(sequence.short_verdict({'state': 'STOPPED', 'exit_code': 75, 'outcome': None}, 'expected'), 'pending')
        state = self.state()
        state['exit_code'] = 75
        state['outcome']['state'] = 'INTERRUPTED'
        self.assertEqual(sequence.short_verdict(state, 'expected'), 'pending')
        state['outcome']['state'] = 'FAILED'
        self.assertEqual(sequence.short_verdict(state, 'expected'), 'failed')

    def test_normal_use_unsets_validation_including_inherited_environment(self):
        original = ['hypr-isolado', 'run', 'phase3', '--', 'sh', '-c', 'renice; exec "$@"',
            'proof', 'env', 'RPV_TEST_AUDIO_CLOCK=1', 'XDG_STATE_HOME=/tmp/proof',
            'VK_LAYER_PATH=/validation', 'LD_LIBRARY_PATH=/validation/lib',
            'RPV_VKVIDEO_VALIDATION=1', 'VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation',
            'python3', 'wrapper.py', 'exit.txt', '/candidate/rpv', '/media/movie.mkv', '--log-timing', 'timing.csv']
        result = sequence.without_validation(original)
        at = result.index('env')
        self.assertEqual(result[:at], original[:original.index('env')])
        self.assertEqual(result[at + 1:at + 9], ['-u', 'VK_INSTANCE_LAYERS', '-u', 'RPV_VKVIDEO_VALIDATION',
            '-u', 'VK_LAYER_PATH', '-u', 'LD_LIBRARY_PATH'])
        self.assertIn('RPV_TEST_AUDIO_CLOCK=1', result)
        self.assertIn('XDG_STATE_HOME=/tmp/proof', result)
        self.assertEqual(result[-7:], original[-7:])
        self.assertEqual(sequence.without_validation(['hypr-isolado', 'logs', 'phase3']), ['hypr-isolado', 'logs', 'phase3'])
        self.assertIn('RPV_VKVIDEO_VALIDATION=1', original, 'input must remain unchanged')

    def test_a_changed_launcher_cannot_silently_run_as_normal_use(self):
        with self.assertRaises(AssertionError):
            sequence.without_validation(['hypr-isolado', 'run', 'phase3', '--', 'env', 'python3', 'app'])

    def test_normal_use_checks_the_real_process_environment(self):
        helper = PATH.with_name('phase3-normal-resources.py')
        code = ('import importlib.util,os; '
                f's=importlib.util.spec_from_file_location("normal",{str(helper)!r}); '
                'm=importlib.util.module_from_spec(s); s.loader.exec_module(m); '
                'm.assert_no_validation(os.getpid())')
        environment = {k: v for k, v in os.environ.items() if k not in (
            'VK_INSTANCE_LAYERS', 'RPV_VKVIDEO_VALIDATION', 'VK_LAYER_PATH')}
        result = subprocess.run([sys.executable, '-c', code], env=environment, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        environment['RPV_VKVIDEO_VALIDATION'] = '0'
        result = subprocess.run([sys.executable, '-c', code], env=environment, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b'validation environment remains enabled', result.stderr)

    def test_cancellation_during_real_unit_registration_stops_the_owned_child(self):
        if not any(row.rsplit('/',1)[-1].endswith('.service') for row in Path('/proc/self/cgroup').read_text().splitlines()):
            self.skipTest('real cancellation test requires a private systemd .service; use cpu-proof-guard.py --heavy')
        suffix = uuid.uuid4().hex
        unit = 'rpv-phase3-8-wait-sequence-cancel-' + suffix[:8] + '.service'
        original_popen = subprocess.Popen
        def early_cancel(*args, **kwargs):
            child = original_popen(*args, **kwargs)
            if args[0][0] == 'systemd-run':
                os.kill(os.getpid(), signal.SIGTERM)
            return child
        environment = {'RPV_STARTUP_MANIFEST_SHA': 'test', 'RPV_PHASE3_SEQUENCE_SHA': 'test'}
        with patch.dict(os.environ, environment), patch.object(sequence, 'verify'), \
                patch.object(sequence.uuid, 'uuid4', return_value=SimpleNamespace(hex=suffix)), \
                patch.object(sequence.subprocess, 'Popen', side_effect=early_cancel):
            with self.assertRaises(KeyboardInterrupt):
                sequence.run_child(['/usr/bin/sleep', '30'], 'cancel')
        status = subprocess.run(['systemctl', '--user', 'show', unit, '-p', 'MainPID'], capture_output=True, text=True)
        self.assertEqual(status.returncode, 0, status.stderr)
        self.assertEqual(status.stdout.strip(), 'MainPID=0')

    def test_a_nominal_pass_without_observed_normal_resources_cannot_be_accepted(self):
        helper = sequence.load('normal', PATH.with_name('phase3-normal-resources.py'))
        proof = SimpleNamespace(run=lambda *args: None, resource=lambda pid: {},
            publish_outcome=lambda *args: None, stop=lambda *_: None)
        proof.main = lambda: proof.publish_outcome(Path('/unused'), {'state': 'PASSED', 'samples': 60}, None)
        with patch.object(helper.sequence, 'verify'), patch.object(helper.sequence, 'load', return_value=proof), \
                patch.dict(os.environ, {'RPV_PHASE3_EPISODE_GUARDED': '1'}), \
                patch.object(sys, 'argv', ['normal', 'bokurano18']):
            with self.assertRaises(AssertionError):
                helper.main()

    def test_main_and_process_cpu_are_measured_separately_over_the_matched_window(self):
        rows = [dict(mono=time, cpu_ticks=time * 20, VmRSS_kib=rss, VmSwap_kib=0,
            threads=[dict(tid=7, cpu_ticks=time * 10), dict(tid=8, cpu_ticks=time * 10)])
            for time, rss in [(0, 1000), (15, 2000), (77, 4000), (90, 3000)]]
        result = sequence.resource_window({'pid': 7, 'clock_ticks_per_second': 100}, rows)
        self.assertEqual(result['window_wall_seconds'], 62)
        self.assertEqual(result['main_cpu_percent_one_core'], 10)
        self.assertEqual(result['process_cpu_percent_one_core'], 20)
        self.assertEqual(result['peak_rss_kib_entire_run'], 4000)
        self.assertEqual(result['peak_swap_kib_entire_run'], 0)
        with self.assertRaises(AssertionError):
            sequence.resource_window({'pid': 7, 'clock_ticks_per_second': 100}, rows[:2])


class FunctionalTests(unittest.TestCase):
    def test_the_direct_entrypoint_bootstraps_the_guard_before_any_gpu_effect(self):
        helper = sequence.load('functional', PATH.with_name('phase3-functional-subtitles.py'))
        seq = SimpleNamespace(verify=lambda: None, TOOLS=Path('/frozen'), load=lambda *args: self.fail('GPU proof loaded before guard'))
        class ReplacedProcess(Exception):
            pass
        with patch.dict(os.environ, {'RPV_PHASE3_EPISODE_GUARDED': ''}), \
                patch.object(helper.json, 'loads', return_value={}), \
                patch.object(helper.Path, 'read_text', return_value='{}'), \
                patch.object(helper, 'exact_ass_pixels', return_value=0), \
                patch.object(helper.os, 'execve', side_effect=ReplacedProcess) as launch:
            with self.assertRaises(ReplacedProcess):
                helper.main(seq)
        self.assertEqual(launch.call_args.args[1][1], '/frozen/screen-guard.py')
        self.assertEqual(launch.call_args.args[2]['RPV_PHASE3_EPISODE_GUARDED'], '1')

    def test_exact_opening_guard_yields_to_timing_and_records_real_exit(self):
        helper = sequence.load('functional_exact', PATH.with_name('phase3-functional-subtitles.py'))
        with tempfile.TemporaryDirectory() as directory:
            folder=Path(directory)/'pixels'
            candidate={'ass_pixel_test_binary':'/frozen/ass-pixels','files':{'/frozen/ass-pixels':'digest'},'sha256':'player'}
            seq=SimpleNamespace(ROOT=Path('/repo'))
            with patch.object(helper.subprocess,'run',return_value=SimpleNamespace(returncode=75,stdout='yield',stderr='')) as run:
                self.assertEqual(helper.exact_ass_pixels(seq,candidate,folder),75)
            command=run.call_args.args[0]
            self.assertEqual(command[1:3],['/repo/scripts/cpu-proof-guard.py','--heavy'])
            self.assertIn('--ass-pixels-child',command)
            self.assertEqual(json.loads((folder/'result.json').read_text())['state'],'INTERRUPTED')
            candidate['files']={}
            with self.assertRaisesRegex(AssertionError,'byte-pinned'):
                helper.exact_ass_pixels(seq,candidate,Path(directory)/'unpinned')

    def test_exact_opening_guard_rejects_a_zero_test_success(self):
        helper = sequence.load('functional_no_frames', PATH.with_name('phase3-functional-subtitles.py'))
        candidate={'ass_pixel_test_binary':'/frozen/ass-pixels','files':{'/frozen/ass-pixels':'digest'},'sha256':'player'}
        with tempfile.TemporaryDirectory() as directory, patch.object(helper.subprocess,'run',return_value=SimpleNamespace(returncode=0,stdout='0 passed',stderr='')):
            with self.assertRaisesRegex(AssertionError,'did not execute'):
                helper.exact_ass_pixels(SimpleNamespace(ROOT=Path('/repo')),candidate,Path(directory)/'pixels')

    def test_failed_pixel_guard_never_starts_the_display_guard(self):
        helper = sequence.load('functional_failed_pixels', PATH.with_name('phase3-functional-subtitles.py'))
        seq=SimpleNamespace(verify=lambda:None)
        with patch.dict(os.environ,{'RPV_PHASE3_EPISODE_GUARDED':''}), patch.object(helper.json,'loads',return_value={}), patch.object(helper.Path,'read_text',return_value='{}'), patch.object(helper,'exact_ass_pixels',return_value=75), patch.object(helper.os,'execve') as launch:
            self.assertEqual(helper.main(seq),75)
            launch.assert_not_called()

    def test_changed_exact_test_is_rejected_before_exec_inside_cpu_child(self):
        helper = sequence.load('functional_changed_pixels', PATH.with_name('phase3-functional-subtitles.py'))
        with tempfile.TemporaryDirectory() as directory:
            binary=Path(directory)/'test';binary.write_bytes(b'changed')
            with patch.object(helper.os,'execve') as execute:
                with self.assertRaisesRegex(AssertionError,'binary changed'):
                    helper.exact_ass_child(str(binary),'0'*64,directory)
                execute.assert_not_called()
            with patch.object(helper.os,'execve') as execute:
                helper.exact_ass_child(str(binary),helper.hashlib.sha256(b'changed').hexdigest(),directory)
                self.assertIsInstance(execute.call_args.args[0],int)
                self.assertIn('bokurano_opening_libass_and_exact_pixels',execute.call_args.args[1])

    def test_direct_pixel_child_rejects_calls_outside_cpu_guard(self):
        helper = sequence.load('functional_unguarded_pixels', PATH.with_name('phase3-functional-subtitles.py'))
        with patch.object(helper.Path,'read_text',return_value='0::/user.slice/unrelated.scope'), patch.object(helper.os,'execve') as execute:
            with self.assertRaises(RuntimeError):
                helper.exact_ass_child('/never-read','0'*64,'/unused')
            execute.assert_not_called()

    def exercise(self, start_code=None, interrupt_cleanup=False, test_binary=None, pin_test=True, listed=True):
        helper = sequence.load('functional', PATH.with_name('phase3-functional-subtitles.py'))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            folder = root / 'proof'
            runtime = root / 'owned-runtime'
            manifest = root / 'target/phase3-8/startup-final-candidate/manifest.json'
            manifest.parent.mkdir(parents=True)
            candidate=dict(binary='/unused', files={str(Path(test_binary) if test_binary else root/'target/phase3-8/startup-final-candidate/rpv-tests'): 'sha'} if pin_test else {})
            if test_binary: candidate['test_binary']=test_binary
            manifest.write_text(json.dumps(candidate))
            cleanup = []
            class Unavailable(RuntimeError):
                pass
            def run(*args):
                if args[1:] == ('--list', '--ignored'):
                    return SimpleNamespace(stdout='gpu::subtitle::tests::gpu_texture_pressure_degrades_subtitles_and_keeps_presenting_video: test\n' if listed else '')
                if args[0] == 'make-isolate':
                    if start_code is not None:
                        raise subprocess.CalledProcessError(start_code, args)
                    runtime.mkdir()
                    (runtime / 'host.pid').write_text('123')
                    (folder / 'runtime.txt').write_text(str(runtime))
                if args[:3] == ('hypr-isolado', 'run', 'mask-memory'):
                    self.assertIn(Path(test_binary) if test_binary else root/'target/phase3-8/startup-final-candidate/rpv-tests', args)
                    (folder / 'test-exit.txt').write_text('0')
                return SimpleNamespace(stdout='accepted=0 dropped=1' if args[:2] == ('hypr-isolado', 'logs') else '')
            def clean(owned, path, output):
                result = output / 'result.json'
                cleanup.append((owned, path, json.loads(result.read_text()) if result.exists() else {}))
                if interrupt_cleanup:
                    raise KeyboardInterrupt
            proof = SimpleNamespace(ROOT=root, GpuUnavailable=Unavailable, run=run,
                require_gpu_available=lambda **kw: None, isolate_command=lambda folder: ['make-isolate'],
                configure_compositors=lambda *args: None, highrate_mode=lambda folder: None,
                verify_candidate=lambda candidate: None, cleanup=clean,
                save=lambda path, data: path.write_text(json.dumps(data)))
            with self.assertRaises(BaseException):
                helper.run_functional(proof, folder)
            result = json.loads((folder / 'result.json').read_text())
            return result, cleanup

    def test_empty_gpu_test_target_is_rejected_before_starting_an_isolate(self):
        result, cleanup = self.exercise(test_binary='/wrong-library-target', listed=False)
        self.assertEqual(result['state'], 'FAILED')
        self.assertIn('required GPU test missing from binary target', result['error'])
        self.assertFalse(cleanup[0][0], 'an invalid test artifact must not start an isolate')

    def test_functional_proof_rejects_an_unpinned_test_binary(self):
        result, cleanup = self.exercise(test_binary='/new-candidate-tests', pin_test=False)
        self.assertEqual(result['state'], 'FAILED')
        self.assertIn('test binary must be byte-pinned', result['error'])

    def test_functional_proof_uses_the_pinned_candidate_test_binary(self):
        result, cleanup = self.exercise(test_binary='/new-candidate-tests')
        self.assertEqual(result['state'], 'FAILED')
        self.assertIn('accepted=0 dropped=1', result['error'])

    def test_a_recorded_functional_failure_wins_over_a_cleanup_interruption(self):
        result, cleanup = self.exercise(interrupt_cleanup=True)
        self.assertEqual(cleanup[0][2].get('state'), 'FAILED', 'failure must be durable BEFORE cleanup')
        self.assertEqual(result['state'], 'FAILED')
        self.assertEqual(sequence.functional_verdict(75, result), 'failed')

    def test_foreign_isolate_race_is_retryable_without_acquiring_ownership(self):
        result, cleanup = self.exercise(start_code=75)
        self.assertEqual(result['state'], 'INTERRUPTED')
        self.assertFalse(cleanup[0][0])
        self.assertIsNone(cleanup[0][1])
        self.assertEqual(sequence.functional_verdict(1, result), 'retry')
        result, cleanup = self.exercise(start_code=1)
        self.assertEqual(result['state'], 'FAILED')
        self.assertEqual(sequence.functional_verdict(75, result), 'failed')


if __name__ == '__main__':
    unittest.main()
