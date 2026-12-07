import datetime
import importlib.util
from pathlib import Path
import unittest
import os
import subprocess
import sys
import tempfile
import time
import unittest.mock
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('guard',Path(__file__).with_name('phase7-offscreen-guard.py'))
guard=importlib.util.module_from_spec(spec);spec.loader.exec_module(guard)


class AdmissionTests(unittest.TestCase):
    def live(self,folder,player=False,timing=False,isolate=False,units=None,ps='',git=None):
        """Patch every live signal require_available reads; nothing else exists under folder."""
        root=Path(folder)
        units=dict({'rpv-phase2-dpms-proof.service':'MainPID=0\nActiveState=inactive\nResult=success\n',
                    'rpv-native-audio-wait.service':'MainPID=0\nActiveState=inactive\nResult=success\n'},**(units or {}))
        def run(command,**_):
            if command[:3]==['systemctl','--user','show']:out=units[command[3]]
            elif command[0]=='ps':out=ps
            elif command[0]=='git' and git is not None:raise git
            else:raise AssertionError(command)
            return subprocess.CompletedProcess(command,0,out,'')
        return [patch.object(guard,'ROOT',root/'worktree'),patch.object(guard,'MAIN',root/'main'),
                patch.object(guard,'LOCK',root/'hypr/.gpu.lock'),
                patch.object(guard.cpu,'desktop_player_active',return_value=player),
                patch.object(guard.cpu,'timing_pending',side_effect=lambda lock_root:timing is True or timing==lock_root),
                patch.object(guard.phase3,'isolated_busy',return_value=isolate),
                patch.object(guard.subprocess,'run',side_effect=run)]
    def available(self,folder,**signals):
        from contextlib import ExitStack
        with ExitStack() as stack:
            for item in self.live(folder,**signals):stack.enter_context(item)
            guard.require_available()

    def test_quiet_live_signals_admit_without_the_removed_phase3_8_or_phase2_files(self):
        # 23/11 cleanup removed target/phase3-8 and target/phase2-dpms-supervisor/run;
        # before the fix this raised FileNotFoundError and every proof failed with exit 1.
        with tempfile.TemporaryDirectory() as folder:
            self.available(folder)

    def test_every_live_signal_yields(self):
        active='MainPID=42\nActiveState=active\nResult=success\n'
        cases=dict(player=dict(player=True),timing_main=dict(timing='main'),timing_worktree=dict(timing='worktree'),
                   isolate=dict(isolate=True),probe=dict(ps='bash\nbb-probe\n'),
                   phase2_unit=dict(units={'rpv-phase2-dpms-proof.service':active}),
                   audio_unit_without_state=dict(units={'rpv-native-audio-wait.service':active}))
        for name,signals in cases.items():
            with self.subTest(name), tempfile.TemporaryDirectory() as folder:
                if signals.get('timing') in ('main','worktree'):
                    signals=dict(signals,timing=Path(folder)/signals['timing']/'target/cpu-proof-arbitration')
                with self.assertRaises(guard.phase3.GpuUnavailable):self.available(folder,**signals)

    def test_every_xid_latch_yields_including_the_main_checkout_one_from_a_worktree(self):
        for latch in ['main/target/GPU-XID-STOP','worktree/target/GPU-XID-STOP','hypr/run/XID-ALERT']:
            with self.subTest(latch), tempfile.TemporaryDirectory() as folder:
                path=Path(folder)/latch;path.parent.mkdir(parents=True);path.write_text('Xid\n')
                with self.assertRaisesRegex(guard.phase3.GpuUnavailable,'Xid'):self.available(folder)

    def test_a_present_phase2_state_must_still_be_accepted_and_childless(self):
        for text,admitted in [('{"state":"ACCEPTED","child_pid":null}',True),('{"state":"RUNNING","child_pid":null}',False),
                              ('{"state":"ACCEPTED","child_pid":7}',False),('[]',False),('not json',False)]:
            with self.subTest(text), tempfile.TemporaryDirectory() as folder:
                path=Path(folder)/'main/target/phase2-dpms-supervisor/run/state.json'
                path.parent.mkdir(parents=True);path.write_text(text)
                if admitted:self.available(folder)
                else:
                    with self.assertRaises(guard.phase3.GpuUnavailable):self.available(folder)

    def test_timing_intent_yields_through_run_before_any_spawn(self):
        import fcntl
        with tempfile.TemporaryDirectory() as folder:
            items=self.live(folder);items[4]=patch.object(guard.cpu,'timing_pending',wraps=guard.cpu.timing_pending)
            intent=Path(folder)/'main/target/cpu-proof-arbitration/timing-intent.lock';intent.parent.mkdir(parents=True)
            (Path(folder)/'hypr').mkdir()
            from contextlib import ExitStack
            with ExitStack() as stack, intent.open('a+') as held:
                for item in items:stack.enter_context(item)
                spawn=stack.enter_context(patch.object(guard.subprocess,'Popen'))
                fcntl.flock(held,fcntl.LOCK_EX)
                self.assertEqual(guard.run(['true']),75)
                spawn.assert_not_called()

    def test_an_unresolvable_main_checkout_yields_instead_of_becoming_this_checkout(self):
        # Before: a failed or slow git rev-parse silently made MAIN the worktree, hiding
        # the main checkout's Xid latch, timing intent and validation layer.
        from contextlib import ExitStack
        for error in [subprocess.TimeoutExpired('git',10),subprocess.CalledProcessError(128,'git'),OSError('git missing')]:
            with self.subTest(error=type(error).__name__), tempfile.TemporaryDirectory() as folder:
                items=self.live(folder,git=error);items[1]=patch.object(guard,'MAIN',None)
                worktree=Path(folder)/'worktree';worktree.mkdir();(worktree/'.git').write_text('gitdir: '+folder+'/gone\n')
                (Path(folder)/'hypr').mkdir()
                with ExitStack() as stack:
                    for item in items:stack.enter_context(item)
                    stack.enter_context(patch.dict(guard._resolved,clear=True))
                    self.assertIsNone(guard.resolve_main(worktree))
                    with self.assertRaisesRegex(guard.phase3.GpuUnavailable,'main checkout'):guard.require_available()
                    with self.assertRaisesRegex(guard.phase3.GpuUnavailable,'main checkout'):guard.validation_root()
                    spawn=stack.enter_context(patch.object(guard.subprocess,'Popen'))
                    self.assertEqual(guard.run(['true']),75)
                    spawn.assert_not_called()

    def test_the_real_main_checkout_resolves_from_this_checkout(self):
        main=guard.resolve_main(guard.ROOT)
        self.assertIsNotNone(main);self.assertTrue((main/'.git').is_dir())

    def test_a_fault_latches_the_main_checkout_too(self):
        with tempfile.TemporaryDirectory() as folder:
            root=Path(folder)
            with patch.object(guard,'ROOT',root/'worktree'),patch.object(guard,'MAIN',root/'main'),patch.object(guard,'LOCK',root/'hypr/.gpu.lock'), \
                 patch.object(guard,'journal_records',side_effect=[[dict(MESSAGE='boot',__CURSOR='a')],[dict(MESSAGE='NVRM: Xid (PCI:0000:01:00): 31',__CURSOR='b')]]):
                watch=guard.KernelWatch()
                with self.assertRaises(guard.GpuFault):watch.check()
            for latch in ['main/target/GPU-XID-STOP','worktree/target/GPU-XID-STOP','hypr/run/XID-ALERT']:
                self.assertIn('Xid',(root/latch).read_text(),latch)

    def test_an_unknown_main_still_writes_the_shared_and_own_latches(self):
        with tempfile.TemporaryDirectory() as folder:
            root=Path(folder)
            with patch.object(guard,'ROOT',root/'worktree'),patch.object(guard,'MAIN',None),patch.object(guard,'LOCK',root/'hypr/.gpu.lock'):
                guard.latch_fault('Xid test')
            self.assertTrue((root/'hypr/run/XID-ALERT').exists());self.assertTrue((root/'worktree/target/GPU-XID-STOP').exists())

    def test_player_or_timing_proof_appearing_mid_proof_interrupts_it_with_75(self):
        from contextlib import ExitStack
        for signal_name in ['player','timing']:
            with self.subTest(signal_name), tempfile.TemporaryDirectory() as folder:
                calls=[]
                def player():
                    calls.append('player');return signal_name=='player' and calls.count('player')>1
                def timing(lock_root):
                    calls.append('timing');return signal_name=='timing' and calls.count('timing')>2
                items=self.live(folder)
                items[3]=patch.object(guard.cpu,'desktop_player_active',side_effect=player)
                items[4]=patch.object(guard.cpu,'timing_pending',side_effect=timing)
                (Path(folder)/'hypr').mkdir()
                with ExitStack() as stack:
                    for item in items:stack.enter_context(item)
                    stack.enter_context(patch.object(guard,'KernelWatch'))
                    spawn=stack.enter_context(patch.object(guard.subprocess,'Popen'))
                    cleanup=stack.enter_context(patch.object(guard,'cleanup'))
                    spawn.return_value.poll.return_value=None      # the proof is still running
                    self.assertEqual(guard.run(['true']),75)
                    spawn.assert_called_once()
                    cleanup.assert_called_once_with(spawn.return_value,unittest.mock.ANY)

    def test_dark_outputs_needs_exactly_both_known_outputs_dark(self):
        dark=[dict(name='DP-3',dpmsStatus=False),dict(name='HDMI-A-4',disabled=True)]
        self.assertTrue(guard.dark_outputs(dark))
        self.assertTrue(guard.dark_outputs([dict(name='DP-3',disabled=True),dict(name='HDMI-A-4',dpmsStatus=False)]))
        for monitors in [[],dark[:1],[dict(name='DP-3',dpmsStatus=True),dark[1]],[dark[0],dict(name='HDMI-A-4',dpmsStatus=True,disabled=False)],
                         [dark[0],dict(name='HDMI-A-4')],[dark[0],dict(name='DP-4',dpmsStatus=False)],dark+[dict(name='DP-1',dpmsStatus=False)],
                         [dark[0],dark[0]]]:
            with self.subTest(monitors=monitors):self.assertFalse(guard.dark_outputs(monitors))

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
g.ROOT=Path(sys.argv[2]);g.MAIN=g.ROOT;g.LOCK=g.ROOT/'lock';g.require_available=lambda:None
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
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'MAIN',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'require_available',return_value=None), patch.object(guard,'KernelWatch'), patch.object(guard.subprocess,'Popen') as spawn, patch.object(guard,'scope_populated',return_value=False), patch.object(guard,'cleanup',side_effect=RuntimeError('scope still populated')):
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
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'MAIN',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'require_available',return_value=None), patch.object(guard,'KernelWatch'), patch.object(Path,'write_text',side_effect=OSError('lease failed')):
            with self.assertRaisesRegex(OSError,'lease failed'):guard.run(['true'])

    def test_spawn_failure_is_terminal(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(guard,'ROOT',Path(folder)), patch.object(guard,'MAIN',Path(folder)), patch.object(guard,'LOCK',Path(folder)/'lock'), patch.object(guard,'require_available',return_value=None), patch.object(guard,'KernelWatch'), patch.object(guard.subprocess,'Popen',side_effect=FileNotFoundError('systemd-run')):
            with self.assertRaises(FileNotFoundError):guard.run(['true'])


if __name__=='__main__':unittest.main()
