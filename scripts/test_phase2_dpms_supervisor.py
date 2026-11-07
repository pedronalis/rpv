"""CPU regressions for qualification, contamination, immutability and cleanup."""
import hashlib
import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import time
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
