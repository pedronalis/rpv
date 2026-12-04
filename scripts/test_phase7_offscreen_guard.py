import datetime
import importlib.util
from pathlib import Path
import unittest
import os
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('guard',Path(__file__).with_name('phase7-offscreen-guard.py'))
guard=importlib.util.module_from_spec(spec);spec.loader.exec_module(guard)


class AdmissionTests(unittest.TestCase):
    def test_dark_waiting_is_admissible_but_not_a_running_proof(self):
        now=datetime.datetime.now().astimezone();short=dict(state='WAITING',time=now.isoformat(),candidate='x');seq=dict(state='WAITING_SHORT',time=now.isoformat(),candidate='x')
        monitors=[dict(name='DP-3',dpmsStatus=False),dict(name='HDMI-A-4',disabled=True)]
        self.assertTrue(guard.admissible(short,seq,monitors,now))
        for state in ['RUNNING','STOPPED','FAILED','unknown']:
            self.assertFalse(guard.admissible(dict(short,state=state),seq,monitors,now))
        for changed in [dict(seq,state='FUNCTIONAL_RUNNING'),dict(seq,candidate='y'),dict(seq,time=(now-datetime.timedelta(seconds=11)).isoformat())]:
            self.assertFalse(guard.admissible(short,changed,monitors,now))

    def test_completed_short_can_yield_only_in_fresh_quiescent_sequence_states(self):
        now=datetime.datetime.now().astimezone()
        short=dict(state='STOPPED',time=(now-datetime.timedelta(hours=2)).isoformat(),candidate='x',exit_code=0,outcome=dict(state='PASSED'))
        sequence=dict(state='WAITING_FUNCTIONAL',time=now.isoformat(),candidate='x')
        monitors=[dict(name='DP-3',dpmsStatus=False),dict(name='HDMI-A-4',disabled=True)]
        for state in ['WAITING_FUNCTIONAL','WAITING_NORMAL_RESOURCES']:
            self.assertTrue(guard.admissible(short,dict(sequence,state=state),monitors,now))
        for state in ['FUNCTIONAL_RUNNING','VALIDATED_INTEGRALS','NORMAL_RESOURCES_RUNNING','PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE']:
            self.assertFalse(guard.admissible(short,dict(sequence,state=state),monitors,now))
        for changed in [dict(short,exit_code=1),dict(short,outcome=dict(state='FAILED')),dict(short,child_pid=42),dict(short,candidate='y')]:
            self.assertFalse(guard.admissible(changed,sequence,monitors,now))
        self.assertFalse(guard.admissible(short,dict(sequence,child_pid=42),monitors,now))
        self.assertFalse(guard.admissible(short,dict(sequence,time=short['time']),monitors,now))

    def test_unknown_or_lit_monitor_stale_state_and_child_close_gate(self):
        now=datetime.datetime.now().astimezone();short=dict(state='WAITING',time=now.isoformat(),candidate='x');seq=dict(state='WAITING_SHORT',time=now.isoformat(),candidate='x')
        for monitors in [[],[{}],[dict(dpmsStatus=True)],[dict(dpmsStatus=False),{}]]:
            self.assertFalse(guard.admissible(short,seq,monitors,now))
        self.assertFalse(guard.admissible(short,seq,[dict(name='DP-3',dpmsStatus=False)],now))
        self.assertFalse(guard.admissible(dict(short,child_pid=123),seq,[dict(dpmsStatus=False)],now))
        self.assertFalse(guard.admissible(dict(short,time='bad'),seq,[dict(dpmsStatus=False)],now))

    def test_finished_sequence_requires_a_verified_matching_receipt_and_dark_outputs(self):
        short=dict(state='STOPPED',candidate='x',exit_code=0,outcome=dict(state='PASSED'))
        sequence=dict(state='PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE',candidate='x')
        monitors=[dict(name='DP-3',dpmsStatus=False),dict(name='HDMI-A-4',disabled=True)]
        receipt=dict(state='SUBTITLE_PROOFS_FINISHED',candidate='x')
        self.assertTrue(guard.finished_window(short,sequence,monitors,receipt))
        for altered in [None,dict(receipt,candidate='old'),dict(receipt,state='WAITING')]:
            self.assertFalse(guard.finished_window(short,sequence,monitors,altered))
        self.assertFalse(guard.finished_window(short,dict(sequence,state='NORMAL_RESOURCES_RUNNING'),monitors,receipt))
        self.assertFalse(guard.finished_window(short,sequence,[dict(name='DP-3',dpmsStatus=True),monitors[1]],receipt))
        self.assertFalse(guard.finished_window(dict(short,child_pid=123),sequence,monitors,receipt))

    def test_audio_waiter_can_yield_only_with_a_fresh_pinned_waiting_state(self):
        now=datetime.datetime.now().astimezone()
        stopped=dict(MainPID='0',ActiveState='inactive')
        active=dict(MainPID='123',ActiveState='active',Result='success')
        state=dict(state='WAITING',candidate='audio',time=now.isoformat())
        self.assertTrue(guard.audio_quiescent(stopped,None,None,now))
        self.assertTrue(guard.audio_quiescent(active,state,'audio',now))
        for changed in [dict(state,state='RUNNING'),dict(state,candidate='old'),dict(state,child_pid=321),dict(state,time=(now-datetime.timedelta(seconds=11)).isoformat())]:
            self.assertFalse(guard.audio_quiescent(active,changed,'audio',now))
        self.assertFalse(guard.audio_quiescent(active,state,None,now))
        self.assertFalse(guard.audio_quiescent(dict(active,Result='exit-code'),state,'audio',now))

    def cpu_child(self,mode):
        with tempfile.TemporaryDirectory() as folder:
            root=Path(folder);helper=root/'helper.py';marker=root/'pid'
            helper.write_text('''import importlib.util,os,signal,sys
from pathlib import Path
spec=importlib.util.spec_from_file_location('guard',sys.argv[1]);g=importlib.util.module_from_spec(spec);spec.loader.exec_module(g)
g.ROOT=Path(sys.argv[2]);g.LOCK=g.ROOT/'lock';g.require_available=lambda:None
g.journal_records=lambda cursor=None:[dict(MESSAGE='CPU test',__CURSOR='test-cursor')]

if sys.argv[3]=='during':
 original=g.subprocess.Popen
 def spawn(*args,**kwargs):
  child=original(*args,**kwargs);os.kill(os.getpid(),signal.SIGINT);return child
 g.subprocess.Popen=spawn
if sys.argv[3]=='orphan':
 command=[sys.executable,'-c',"import subprocess,sys,time;from pathlib import Path;p=subprocess.Popen([sys.executable,'-c','import os,signal,time;os.setsid();signal.signal(signal.SIGTERM,signal.SIG_IGN);time.sleep(30)']);Path(sys.argv[1]).write_text(str(p.pid))",str(g.ROOT/'pid')]
elif sys.argv[3]=='failure': command=[sys.executable,'-c','raise SystemExit(7)']
else: command=[sys.executable,'-c','import os,sys,time;from pathlib import Path;Path(sys.argv[1]).write_text(str(os.getpid()));time.sleep(30)',str(g.ROOT/'pid')]
sys.exit(g.run(command))
''')
            parent=subprocess.Popen([sys.executable,str(helper),str(Path(guard.__file__)),str(root),mode],stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
            pid=None
            try:
                if mode=='after':
                    end=time.monotonic()+3
                    while not marker.exists() and time.monotonic()<end:time.sleep(.01)
                    self.assertTrue(marker.exists());pid=int(marker.read_text());parent.terminate()
                parent.wait(timeout=5)
                self.assertEqual(parent.returncode,{'during':130,'after':143,'failure':7,'orphan':1}[mode])
                if marker.exists():pid=int(marker.read_text())
                if pid is not None:
                    status=Path(f'/proc/{pid}/stat')
                    self.assertTrue(not status.exists() or status.read_text().split()[2]=='Z','guard orphaned running CPU descendant')
                with (root/'lock').open('a+') as lock:
                    import fcntl
                    fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
            finally:
                if parent.poll() is None:parent.kill();parent.wait()
                if parent.stderr:parent.stderr.close()
                if pid is not None:
                    try:os.killpg(pid,9)
                    except ProcessLookupError:pass

    def test_sigterm_reaps_owned_group(self):self.cpu_child('after')
    def test_signal_during_popen_registration_reaps_owned_group(self):self.cpu_child('during')
    def test_real_command_failure_is_preserved(self):self.cpu_child('failure')
    def test_setsid_descendant_is_killed_when_leader_exits(self):self.cpu_child('orphan')

    def test_new_xid_is_terminal_and_latched(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'journal_records',side_effect=[[dict(MESSAGE='boot',__CURSOR='a')],[dict(MESSAGE='NVRM: Xid (PCI:0000:01:00): 31',__CURSOR='b')]]):
            watch=guard.KernelWatch()
            with self.assertRaises(guard.GpuFault):watch.check()
            self.assertIn('Xid', (Path(folder)/'target/GPU-XID-STOP').read_text())
            self.assertIn('Xid', (Path(folder)/'run/XID-ALERT').read_text())

    def test_an_xid_the_owner_released_stays_released_and_anything_else_latches(self):
        xid='NVRM: Xid (PCI:0000:01:00): 31'
        cases=[('100 released by the owner\n',dict(__REALTIME_TIMESTAMP='100'),False),   # at the stamp: released
               ('100 released by the owner\n',dict(__REALTIME_TIMESTAMP='101'),True),    # newer than the release
               ('100 released by the owner\n',{},True),                                  # record with no time
               ('not a number\n',dict(__REALTIME_TIMESTAMP='100'),True),                 # unreadable release
               ('\n',dict(__REALTIME_TIMESTAMP='100'),True),                             # empty release
               (str(10**18)+'\n',dict(__REALTIME_TIMESTAMP='100'),True),                 # release after now (ns typed)
               (None,dict(__REALTIME_TIMESTAMP='100'),True)]                             # no release at all
        for stamp,time_field,faults in cases:
            with self.subTest(stamp=stamp,time_field=time_field), tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'journal_records',side_effect=[[dict(MESSAGE='boot',__CURSOR='a')],[dict(MESSAGE=xid,__CURSOR='b',**time_field)]]):
                if stamp is not None:(Path(folder)/'xid-acknowledged').write_text(stamp)
                watch=guard.KernelWatch()
                if faults:
                    with self.assertRaises(guard.GpuFault):watch.check()
                else:
                    watch.check()
                    self.assertEqual(watch.cursor,'b')
                self.assertEqual((Path(folder)/'target/GPU-XID-STOP').exists(),faults)
                self.assertEqual((Path(folder)/'run/XID-ALERT').exists(),faults)

    def test_a_released_xid_in_the_boot_journal_lets_a_new_watch_start_and_a_newer_one_in_the_same_read_latches(self):
        xid='NVRM: Xid (PCI:0000:01:00): 31'
        old=[dict(MESSAGE='boot',__CURSOR='a'),dict(MESSAGE=xid,__CURSOR='b',__REALTIME_TIMESTAMP='100')]
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'):
            (Path(folder)/'xid-acknowledged').write_text('100 released by the owner\n')
            with patch.object(guard,'journal_records',side_effect=[old,[]]):
                watch=guard.KernelWatch()                              # the whole-boot read of a new watch
                watch.check()
                self.assertEqual(watch.cursor,'b')
            self.assertFalse((Path(folder)/'target/GPU-XID-STOP').exists())
            with patch.object(guard,'journal_records',side_effect=[old+[dict(MESSAGE=xid,__CURSOR='c',__REALTIME_TIMESTAMP='101')]]):
                with self.assertRaises(guard.GpuFault):guard.KernelWatch()
            self.assertTrue((Path(folder)/'target/GPU-XID-STOP').exists())
            self.assertTrue((Path(folder)/'run/XID-ALERT').exists())

    def test_failed_cleanup_publishes_global_stop_before_unlock(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'require_available',return_value=None), patch.object(guard,'KernelWatch'), patch.object(guard.subprocess,'Popen') as spawn, patch.object(guard,'scope_populated',return_value=False), patch.object(guard,'cleanup',side_effect=RuntimeError('scope still populated')):
            spawn.return_value.poll.return_value=0
            spawn.return_value.returncode=0
            with self.assertRaisesRegex(RuntimeError,'scope still populated'):guard.run(['true'])
            self.assertIn('scope still populated',(Path(folder)/'run/XID-ALERT').read_text())
            with (Path(folder)/'lock').open('a+') as lock:
                import fcntl
                fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
                # Exactly the global admission predicate used by hi_up.
                self.assertTrue((Path(folder)/'run/XID-ALERT').exists())

    def test_journal_read_failure_is_terminal(self):
        with patch.object(guard,'journal_records',side_effect=OSError('journal failed')):
            with self.assertRaises(OSError):guard.KernelWatch()

    def test_lease_write_failure_is_terminal(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'require_available',return_value=None), patch.object(guard,'KernelWatch'), patch.object(Path,'write_text',side_effect=OSError('lease failed')):
            with self.assertRaisesRegex(OSError,'lease failed'):guard.run(['true'])

    def test_spawn_failure_is_terminal(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'require_available',return_value=None), patch.object(guard,'KernelWatch'), patch.object(guard.subprocess,'Popen',side_effect=FileNotFoundError('systemd-run')):
            with self.assertRaises(FileNotFoundError):guard.run(['true'])


if __name__=='__main__':unittest.main()
