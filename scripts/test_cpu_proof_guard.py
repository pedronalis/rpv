import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

SCRIPT = Path(__file__).with_name('cpu-proof-guard.py').resolve()
spec = importlib.util.spec_from_file_location('cpu_proof_guard', SCRIPT)
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)


class CpuProofGuardTests(unittest.TestCase):
    def test_timing_intent_prevents_new_heavy_effects(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            marker = root / 'must-not-start'
            with guard.timing_lease(root):
                child = subprocess.run([sys.executable, str(SCRIPT), '--heavy', '--lock-root', str(root), '--',
                    sys.executable, '-c', 'from pathlib import Path;Path(' + repr(str(marker)) + ').touch()'],
                    capture_output=True, text=True, timeout=15)
                self.assertEqual(child.returncode, 75, child.stdout + child.stderr)
            self.assertFalse(marker.exists())

    def test_active_heavy_new_session_descendant_exits_before_timing_grants(self):
        import os
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary); marker = root / 'ready'
            code = ('import os,subprocess,time;from pathlib import Path;'
                    'p=subprocess.Popen(["/usr/bin/sleep","60"],start_new_session=True);'
                    'Path(' + repr(str(marker)) + ').write_text(str(p.pid));time.sleep(60)')
            child = subprocess.Popen([sys.executable,str(SCRIPT),'--heavy','--lock-root',str(root),'--',
                sys.executable,'-c',code],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
            try:
                deadline = time.monotonic() + 15
                while not marker.exists():
                    self.assertIsNone(child.poll(), 'heavy child exited before its readiness marker')
                    self.assertLess(time.monotonic(),deadline)
                    time.sleep(.02)
                pid = int(marker.read_text())
                with guard.timing_lease(root):
                    path = Path(f'/proc/{pid}/stat')
                    if path.exists():self.assertEqual(path.read_text().rsplit(')',1)[1].split()[0],'Z')
                output,_ = child.communicate(timeout=10)
                self.assertEqual(child.returncode,75,output)
            finally:
                if child.poll() is None:
                    child.terminate();child.wait(timeout=10)
                if child.stdout:child.stdout.close()

    def test_internal_child_refuses_a_shell_scope(self):
        from unittest.mock import patch
        with patch.object(guard.Path,'read_text',return_value='0::/user.slice/test.scope\n'):
            with self.assertRaisesRegex(RuntimeError,'private rpv-cpu-heavy service'):guard.current_group()

    def test_generated_unit_applies_limits_to_the_entire_owned_job(self):
        command=guard.heavy_command(['cargo','test','-j4'],Path('/private/locks'))
        for setting in ['Nice=19','CPUAffinity=0-3','CPUQuota=300%','MemoryMax=4G','MemorySwapMax=0','KillMode=control-group']:
            self.assertIn(setting,command)
        self.assertIn('--heavy-child',command)
        self.assertEqual(command[-3:],['cargo','test','-j4'])

    def test_generated_unit_prevents_descendant_priority_boosts(self):
        command = guard.heavy_command([sys.executable, '-c', 'pass'])
        self.assertIn('LimitNICE=1', command)

    def test_descendants_cannot_raise_nice(self):
        import json
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            helper = root / 'priority.py'
            output = root / 'priority.json'
            helper.write_text('''import json,os,resource,subprocess,sys,threading
from pathlib import Path

def probe(name):
    before = os.getpriority(os.PRIO_PROCESS,0)
    blocked = False
    try:
        os.setpriority(os.PRIO_PROCESS,0,9)
    except PermissionError:
        blocked = True
    return {'name':name,'before':before,'after':os.getpriority(os.PRIO_PROCESS,0),
            'boost_blocked':blocked,'nice_limit':resource.getrlimit(resource.RLIMIT_NICE),
            'rtprio_limit':resource.getrlimit(resource.RLIMIT_RTPRIO)}

if len(sys.argv) == 2:
    print(json.dumps(probe('grandchild')))
else:
    records = [probe('main')]
    worker = threading.Thread(target=lambda:records.append(probe('thread')))
    worker.start();worker.join()
    records.append(json.loads(subprocess.check_output([sys.executable,__file__,'child'],text=True)))
    Path(sys.argv[2]).write_text(json.dumps(records))
''')
            command = guard.heavy_command([sys.executable, str(helper), 'output', str(output)], root)
            unit = next(word.split('=', 1)[1] for word in command if word.startswith('--unit='))
            self.assertRegex(unit + ".service", guard.PRIVATE_UNIT)
            # Bound the transient unit even if the outer test process is killed.
            command[1:1] = ['-p', 'RuntimeMaxSec=10s']
            try:
                child = subprocess.run(command, capture_output=True, text=True, timeout=20)
                self.assertEqual(child.returncode, 0, child.stdout + child.stderr)
                records = json.loads(output.read_text())
            finally:
                subprocess.run(['systemctl', '--user', 'stop', unit],
                               capture_output=True, text=True, timeout=20)
                state = subprocess.run(['systemctl', '--user', 'show', unit,
                                        '-p', 'LoadState', '-p', 'ActiveState', '-p', 'MainPID'],
                                       capture_output=True, text=True, timeout=10)
                self.assertEqual(state.returncode, 0, state.stdout + state.stderr)
                properties = dict(line.split('=', 1) for line in state.stdout.splitlines())
                self.assertIn(properties.get('LoadState'), ('loaded', 'not-found'), properties)
                self.assertIn(properties.get('ActiveState'), ('inactive', 'failed'), properties)
                self.assertEqual(properties.get('MainPID'), '0', properties)
            self.assertEqual({row['name'] for row in records}, {'main', 'thread', 'grandchild'})
            for row in records:
                self.assertEqual(row['before'], 19, row)
                self.assertTrue(row['boost_blocked'], row)
                self.assertEqual(row['after'], 19, row)
                self.assertEqual(row['nice_limit'], [1, 1], row)

    def check_cancelled_registration(self,during_spawn):
        import json,os,signal
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);marker=root/'pid';unit_file=root/'unit';helper=root/'controller.py'
            helper.write_text('''import importlib.util,os,signal,subprocess,sys,time
from pathlib import Path
spec=importlib.util.spec_from_file_location('guard',sys.argv[1]);g=importlib.util.module_from_spec(spec);spec.loader.exec_module(g)
marker=Path(sys.argv[2]);root=marker.parent
code='import os,time;from pathlib import Path;Path('+repr(str(marker))+').write_text(str(os.getpid()));time.sleep(60)'
command=g.heavy_command([sys.executable,'-c',code],root)
(root/'unit').write_text(next(s.split('=',1)[1] for s in command if s.startswith('--unit=')))
if sys.argv[3]=='during':
 real=g.subprocess.Popen
 def spawn(*a,**kw):
  child=real(*a,**kw);os.kill(os.getpid(),signal.SIGINT);return child
 g.subprocess.Popen=spawn
raise SystemExit(g.run_unit(command))
''')
            parent=subprocess.Popen([sys.executable,str(helper),str(SCRIPT),str(marker),'during' if during_spawn else 'after'],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
            try:
                deadline=time.monotonic()+15
                if not during_spawn:
                    while not marker.exists():
                        self.assertIsNone(parent.poll());self.assertLess(time.monotonic(),deadline);time.sleep(.02)
                    parent.terminate()
                output,_=parent.communicate(timeout=15)
                self.assertEqual(parent.returncode,130,output)
                unit=unit_file.read_text()
                result=subprocess.run(['systemctl','--user','show',unit,'-p','MainPID','-p','ActiveState'],capture_output=True,text=True,timeout=5)
                self.assertIn('MainPID=0',result.stdout)
                if marker.exists():
                    pid=int(marker.read_text());proc=Path(f'/proc/{pid}/stat')
                    self.assertTrue(not proc.exists() or proc.read_text().rsplit(')',1)[1].split()[0]=='Z')
            finally:
                if parent.poll() is None:parent.terminate();parent.wait(timeout=15)
                if parent.stdout:parent.stdout.close()

    def test_signal_during_real_unit_registration_cannot_leave_work_running(self):
        self.check_cancelled_registration(True)

    def test_signal_after_work_started_cleans_the_owned_unit(self):
        self.check_cancelled_registration(False)


class OwnershipTests(unittest.TestCase):
    def test_recursive_population_keeps_orphan_receipt_until_quiescent(self):
        from unittest.mock import patch
        import json
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);jobs=root/'jobs';jobs.mkdir()
            group=Path('/sys/fs/cgroup/rpv-cpu-heavy-123-123456789abc.service')
            record=jobs/'job.json';record.write_text(json.dumps({'cgroup':str(group)}))
            def sleep(_):
                self.assertTrue(record.exists())
            with patch.object(guard,'group_busy',side_effect=[True,False]),patch.object(guard.time,'sleep',side_effect=sleep) as wait:
                guard.wait_registered_jobs(root)
            wait.assert_called_once()
            self.assertFalse(record.exists())

    def test_pid_reuse_does_not_signal_process_outside_owned_group(self):
        from unittest.mock import patch
        import signal
        group=Path('/sys/fs/cgroup/rpv-cpu-heavy-123-123456789abc.service')
        with patch.object(guard.os,'pidfd_open',return_value=42),patch.object(guard.os,'close'),patch.object(guard,'belongs_to',return_value=False),patch.object(guard.signal,'pidfd_send_signal') as send:
            guard.signal_member(group,123,signal.SIGTERM)
        send.assert_not_called()

    def test_recursive_population_includes_nonempty_subgroup(self):
        with tempfile.TemporaryDirectory() as temporary:
            group=Path(temporary);(group/'cgroup.procs').write_text('')
            (group/'cgroup.events').write_text('populated 1\nfrozen 0\n')
            self.assertTrue(guard.group_busy(group))
            (group/'cgroup.events').write_text('populated 0\nfrozen 0\n')
            self.assertFalse(guard.group_busy(group))


class DesktopPlayerTests(unittest.TestCase):
    def test_installed_desktop_player_blocks_new_cpu_work(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            proc=Path(temporary);entry=proc/'123';entry.mkdir()
            (entry/'exe').symlink_to(Path.home()/'.local/bin/rpv')
            self.assertTrue(guard.desktop_player_active(proc))
            with patch.object(guard,'desktop_player_active',return_value=True):
                self.assertTrue(guard.timing_pending(proc/'locks'))

    def test_other_build_on_real_session_blocks_but_isolated_player_does_not(self):
        from unittest.mock import patch
        import json
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);entry=root/'proc/123';entry.mkdir(parents=True)
            config=root/'target/phase2-dpms-supervisor/manifest.json';config.parent.mkdir(parents=True)
            config.write_text(json.dumps({'display_environment':{'HYPRLAND_INSTANCE_SIGNATURE':'real'}}))
            (entry/'exe').symlink_to('/arbitrary/build/rpv')
            with patch.object(guard,'ROOT',root):
                (entry/'environ').write_bytes(b'HYPRLAND_INSTANCE_SIGNATURE=isolated\0')
                self.assertFalse(guard.desktop_player_active(root/'proc'))
                (entry/'environ').write_bytes(b'HYPRLAND_INSTANCE_SIGNATURE=real\0')
                self.assertTrue(guard.desktop_player_active(root/'proc'))
                with patch.object(guard.real_display,'display_environment',side_effect=guard.real_display.SessionUnknown):
                    self.assertTrue(guard.desktop_player_active(root/'proc'))


class PersistentReceiptTests(unittest.TestCase):
    def test_empty_member_snapshot_cannot_remove_a_populated_cgroup_receipt(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            group=Path('/sys/fs/cgroup/rpv-cpu-heavy-123-123456789abc.service')
            with patch.object(guard,'active_members',return_value=[]),patch.object(guard,'group_busy',return_value=True):
                with guard.register_job(root,group):pass
            self.assertEqual(len(list((root/'jobs').glob('*.json'))),1)


class CargoTargetScopeTests(unittest.TestCase):
    def target(self,cwd,extra=None):
        import os
        from unittest.mock import patch
        with patch.dict(os.environ,extra or {},clear=True),patch.object(guard.os,'getcwd',return_value=str(cwd)):
            command=guard.heavy_command(['cargo','build'])
        values=[word.split('=',2)[2] for word in command if word.startswith('--setenv=CARGO_TARGET_DIR=')]
        self.assertEqual(len(values),1)
        return values[0]
    def test_distinct_checkouts_never_share_default_generated_artifacts(self):
        with tempfile.TemporaryDirectory() as tmp:
            a=Path(tmp)/'a';b=Path(tmp)/'b';a.mkdir();b.mkdir();(a/'.git').touch();(b/'.git').touch()
            self.assertNotEqual(self.target(a),self.target(b))
    def test_nested_command_keeps_the_same_checkout_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);(root/'.git').touch();nested=root/'crates/player';nested.mkdir(parents=True)
            self.assertEqual(self.target(root),self.target(nested))
    def test_explicit_owned_target_is_preserved(self):
        self.assertEqual(self.target(Path('/tmp'),{'CARGO_TARGET_DIR':'/private/unique-target'}),'/private/unique-target')
    def test_symlink_alias_uses_the_real_checkout_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)/'checkout';root.mkdir();(root/'.git').touch()
            alias=Path(tmp)/'alias';alias.symlink_to(root,target_is_directory=True)
            self.assertEqual(self.target(root),self.target(alias))
