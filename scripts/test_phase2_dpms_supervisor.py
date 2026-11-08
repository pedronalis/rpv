"""CPU regressions for qualification, contamination, immutability and cleanup."""
import hashlib
import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import time
import threading
import unittest
from unittest import mock
import os

SPEC=importlib.util.spec_from_file_location('dpms_supervisor',pathlib.Path(__file__).with_name('phase2-dpms-supervisor.py'))
M=importlib.util.module_from_spec(SPEC);SPEC.loader.exec_module(M)
NAMES=('DP-4','HDMI-A-4')
def displays(on=False):
    return [{'name':name,'description':'physical display','dpmsStatus':on,'disabled':False,'width':2560,'height':1440,'refreshRate':165.0} for name in NAMES]
def qualify(gate, start=0):
    for tick in range(121):gate.observe(start+tick, displays())

class SupervisorTests(unittest.TestCase):
    def test_gpu_process_snapshot_records_compute_and_graphics_names(self):
        compute = subprocess.CompletedProcess([], 0, stdout='42, /usr/bin/compute, 16 MiB\n')
        graphics = subprocess.CompletedProcess([], 0, stdout='    Name : /usr/bin/compositor\n    Name : /usr/bin/compositor\n')
        with mock.patch.object(M.subprocess, 'run', side_effect=[compute, graphics]) as run:
            self.assertEqual(M.gpu_processes(), ['42, /usr/bin/compute, 16 MiB',
                                               'graphics: Name : /usr/bin/compositor',
                                               'graphics: Name : /usr/bin/compositor'])
        self.assertEqual(run.call_count, 2)
        self.assertTrue(all(call.kwargs['timeout'] == 5 for call in run.call_args_list))

    def test_gpu_process_snapshot_reports_unavailable_command(self):
        with mock.patch.object(M.subprocess, 'run', side_effect=FileNotFoundError):
            self.assertEqual(M.gpu_processes(), ['nvidia-smi unavailable'])

    def test_slow_gpu_collection_cannot_block_dpms_or_stop(self):
        entered, release, returned = threading.Event(), threading.Event(), threading.Event()
        def blocked_query():
            entered.set()
            release.wait(2)
            return ['context']
        with tempfile.TemporaryDirectory() as folder, mock.patch.object(M, 'gpu_processes', side_effect=blocked_query):
            path = pathlib.Path(folder) / 'gpu-procs.jsonl'
            recorder = M.GpuRecorder(path)
            caller = threading.Thread(target=lambda: (recorder.start(), returned.set()))
            caller.start()
            try:
                self.assertTrue(entered.wait(1))
                self.assertTrue(returned.wait(.1), 'driver query blocked the DPMS caller')
                before = time.monotonic()
                recorder.stop()
                self.assertLess(time.monotonic() - before, .1)
            finally:
                recorder.stop(); release.set(); caller.join(2)
                if recorder.thread is not None: recorder.thread.join(2)
            self.assertFalse(path.exists(), 'stopped collector published a late snapshot')

    def test_failed_gpu_query_is_not_an_empty_success(self):
        failed = subprocess.CompletedProcess([], 1, stdout='', stderr='driver unavailable')
        with mock.patch.object(M.subprocess, 'run', return_value=failed):
            self.assertIn('nvidia-smi unavailable', M.gpu_processes())

    def test_graphics_process_instances_with_the_same_name_stay_distinct(self):
        compute = subprocess.CompletedProcess([], 0, stdout='')
        snapshots = []
        for pid in (123, 456):
            graphics = subprocess.CompletedProcess([], 0, stdout=f'    Process ID : {pid}\n    Name : /usr/bin/compositor\n')
            with mock.patch.object(M.subprocess, 'run', side_effect=[compute, graphics]):
                snapshots.append(M.gpu_processes())
        self.assertNotEqual(*snapshots)

    def test_unchanged_contexts_are_recorded_every_sample_and_in_every_attempt(self):
        with tempfile.TemporaryDirectory() as folder, mock.patch.object(M, 'gpu_processes', return_value=['same context']):
            for attempt in range(2):
                path = pathlib.Path(folder) / str(attempt)
                recorder = M.GpuRecorder(path)
                samples = []
                def record(_, value):
                    samples.append(value)
                    if len(samples) == 2: recorder.stop()
                with mock.patch.object(M, 'append', side_effect=record), mock.patch.object(recorder.stopped, 'wait'):
                    recorder.start(); recorder.thread.join(1)
                self.assertFalse(recorder.thread.is_alive())
                self.assertEqual(len(samples), 2)
                self.assertEqual([s['procs'] for s in samples], [['same context']] * 2)

    def test_gpu_recording_write_failure_is_observable_by_the_gate(self):
        recorder = M.GpuRecorder(pathlib.Path('unused'))
        with mock.patch.object(M, 'gpu_processes', return_value=[]), mock.patch.object(M, 'append', side_effect=OSError('disk full')):
            recorder.start(); recorder.thread.join(1)
        with self.assertRaisesRegex(RuntimeError, 'recording failed'):
            recorder.check()
        recorder.stop()

    def test_finalization_observes_an_in_flight_write_failure(self):
        entered, release, finished = threading.Event(), threading.Event(), threading.Event()
        errors = []
        def blocked_append(*_):
            entered.set(); release.wait(2)
            raise OSError('disk full after stop')
        recorder = M.GpuRecorder(pathlib.Path('unused'))
        def finalize():
            try: recorder.finish()
            except RuntimeError as error: errors.append(error)
            finally: finished.set()
        with mock.patch.object(M, 'gpu_processes', return_value=[]), mock.patch.object(M, 'append', side_effect=blocked_append):
            recorder.start()
            self.assertTrue(entered.wait(1))
            recorder.stop(); recorder.check()
            caller = threading.Thread(target=finalize)
            caller.start()
            try:
                self.assertFalse(finished.wait(.05), 'verdict bypassed an in-flight write')
            finally:
                release.set(); caller.join(2); recorder.thread.join(2)
            self.assertTrue(finished.is_set())
            self.assertEqual(len(errors), 1)
            self.assertIn('recording failed', str(errors[0]))

    def test_requires_two_continuous_minutes_and_no_early_launch(self):
        gate=M.DpmsGate(NAMES)
        for tick in range(120):self.assertFalse(gate.observe(tick,displays()))
        self.assertFalse(gate.observe(119.999,displays()))
        self.assertTrue(gate.observe(120,displays()))

    def test_one_display_on_restarts_the_entire_qualification(self):
        gate=M.DpmsGate(NAMES);qualify(gate)
        monitors=displays();monitors[1]['dpmsStatus']=True
        self.assertFalse(gate.observe(121,monitors))
        for tick in range(122,242):self.assertFalse(gate.observe(tick,displays()))
        self.assertTrue(gate.observe(242,displays()))

    def test_missing_extra_unknown_disabled_and_duplicate_monitors_reset_wait(self):
        bad=[None,[],displays()[:1],displays()+[{'name':'HEADLESS-1','dpmsStatus':False}],
             [dict(displays()[0],dpmsStatus=None),displays()[1]],
             [dict(displays()[0],disabled=None),displays()[1]],
             [displays()[0],displays()[0]]]
        for monitors in bad:
            with self.subTest(monitors=monitors):
                gate=M.DpmsGate(NAMES);qualify(gate)
                self.assertFalse(gate.observe(121,monitors))
                self.assertFalse(gate.observe(122,displays()))

    def test_disabled_output_counts_as_dark(self):
        gate=M.DpmsGate(NAMES)
        rows=displays();rows[1]=dict(rows[1],disabled=True,dpmsStatus=True)
        self.assertFalse(any(gate.observe(tick,rows) for tick in range(120)))
        self.assertTrue(gate.observe(120,rows))
        lit=displays();lit[0]['dpmsStatus']=True;lit[1]=dict(lit[1],disabled=True)
        gate=M.DpmsGate(NAMES)
        self.assertFalse(any(gate.observe(tick,lit) for tick in range(200)))

    def test_false_must_be_a_json_boolean_not_zero_or_missing(self):
        for value in [0,'false',None]:
            gate=M.DpmsGate(NAMES);qualify(gate)
            rows=displays();rows[0]['dpmsStatus']=value
            self.assertFalse(gate.observe(121,rows))

    def test_unobserved_gap_cannot_count_as_continuous_darkness(self):
        gate=M.DpmsGate(NAMES);gate.observe(0,displays())
        self.assertFalse(gate.observe(120,displays()))
        self.assertFalse(gate.observe(121,displays()))

    def test_wakeup_is_sticky_even_if_displays_turn_off_before_completion(self):
        gate=M.DpmsGate(NAMES);qualify(gate);gate.start()
        gate.observe(121,displays(True));gate.observe(122,displays())
        self.assertEqual(gate.finish(123,displays(),True),'CONTAMINATED')
        gate.reset()
        for tick in range(124,244):self.assertFalse(gate.observe(tick,displays()))
        self.assertTrue(gate.observe(244,displays()))

    def test_final_probe_overrides_both_apparent_pass_and_failure(self):
        for accepted in [True,False]:
            gate=M.DpmsGate(NAMES);qualify(gate);gate.start()
            self.assertEqual(gate.finish(121,displays(True),accepted),'CONTAMINATED')

    def test_real_gate_result_is_preserved_when_no_display_wakes(self):
        for accepted,want in [(True,'ACCEPTED'),(False,'REJECTED')]:
            gate=M.DpmsGate(NAMES);qualify(gate);gate.start()
            self.assertEqual(gate.finish(121,displays(),accepted),want)

    def test_cannot_start_without_qualified_readings(self):
        gate=M.DpmsGate(NAMES)
        with self.assertRaises(RuntimeError):gate.start()

    def test_changed_or_missing_frozen_file_is_rejected(self):
        with tempfile.TemporaryDirectory() as folder:
            path=pathlib.Path(folder)/'candidate';path.write_bytes(b'known candidate')
            expected=hashlib.sha256(b'known candidate').hexdigest()
            M.verify_files({str(path):expected})
            path.write_bytes(b'changed candidate')
            with self.assertRaises(RuntimeError):M.verify_files({str(path):expected})
            path.unlink()
            with self.assertRaises(RuntimeError):M.verify_files({str(path):expected})

    def test_monitoring_gap_during_playback_contaminates_the_attempt(self):
        gate=M.DpmsGate(NAMES);qualify(gate);gate.start()
        self.assertEqual(gate.finish(127,displays(),True),'CONTAMINATED')

    def test_xid_creates_a_permanent_stop_marker(self):
        with tempfile.TemporaryDirectory() as folder:
            folder=pathlib.Path(folder);journal=folder/'journalctl'
            journal.write_text("#!/bin/sh\nprintf '%s\\n' 'kernel: NVRM: Xid (PCI:0000:01:00): 31, test fixture'\n")
            journal.chmod(0o755)
            stop=folder/'GPU-XID-STOP'
            with mock.patch.dict(os.environ,{'PATH':str(folder)+os.pathsep+os.environ['PATH']}):
                with self.assertRaisesRegex(RuntimeError,'XID_STOP'):
                    M.check_xid({'stop_files':[str(stop)]},'2026-11-07')
            self.assertIn('NVRM: Xid',stop.read_text())
            journal.unlink()
            with self.assertRaisesRegex(RuntimeError,'XID_STOP'):
                M.check_xid({'stop_files':[str(stop)]},'2026-11-07')

    def test_stop_signals_only_owned_child_and_allows_finally_cleanup(self):
        with tempfile.TemporaryDirectory() as folder:
            folder=pathlib.Path(folder);ready=folder/'ready';stopped=folder/'stopped'
            code="import signal,time,pathlib; signal.signal(signal.SIGINT, lambda *_: (pathlib.Path(%r).write_text('cleaned'),exit(0))); pathlib.Path(%r).touch(); time.sleep(60)"%(str(stopped),str(ready))
            child=subprocess.Popen([sys.executable,'-c',code],start_new_session=True)
            try:
                deadline=time.monotonic()+3
                while not ready.exists():
                    self.assertLess(time.monotonic(),deadline);time.sleep(.01)
                M.stop_attempt(child,grace=3)
                self.assertEqual(child.poll(),0)
                self.assertEqual(stopped.read_text(),'cleaned')
            finally:
                if child.poll() is None:child.kill();child.wait()

if __name__=='__main__':unittest.main()
