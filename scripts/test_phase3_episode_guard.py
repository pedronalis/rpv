import importlib.util
import pathlib
import unittest
import tempfile
import subprocess
import signal
import os
import time
import types
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('proof', pathlib.Path(__file__).with_name('check-phase3-episode.py'))
proof = importlib.util.module_from_spec(spec)
spec.loader.exec_module(proof)


class GuardTests(unittest.TestCase):
    def state(self, **changes):
        return dict({'state': 'WAITING', 'child_pid': None, 'time': '2026-11-07T19:00:00+00:00',
                     'monitors': [{'dpmsStatus': True}]}, **changes)

    def test_active_missing_dark_and_stale_state_cannot_start_gpu_work(self):
        now = proof.datetime.datetime.fromisoformat('2026-11-07T19:00:01+00:00')
        for state in [None, {}, self.state(state='RUNNING'), self.state(child_pid=7),
                      self.state(monitors=[]), self.state(monitors=[{'dpmsStatus': False}]),
                      self.state(monitors=[{'dpmsStatus': 1}]),
                      self.state(time='2026-11-07T18:59:50+00:00')]:
            with self.subTest(state=state):
                self.assertFalse(proof.gpu_allowed(state, now))

    def test_only_fresh_waiting_without_child_and_with_a_lit_display_is_available(self):
        now = proof.datetime.datetime.fromisoformat('2026-11-07T19:00:01+00:00')
        self.assertTrue(proof.gpu_allowed(self.state(), now))

    def test_disabled_outputs_cannot_make_a_dark_desktop_available(self):
        now = proof.datetime.datetime.fromisoformat('2026-11-07T19:00:01+00:00')
        self.assertFalse(proof.gpu_allowed(self.state(monitors=[
            {'dpmsStatus': False, 'disabled': False},
            {'dpmsStatus': True, 'disabled': True}]), now))
        self.assertTrue(proof.gpu_allowed(self.state(monitors=[
            {'dpmsStatus': True, 'disabled': False},
            {'dpmsStatus': True, 'disabled': True}]), now))

    def test_another_isolate_blocks_startup_but_not_owned_playback(self):
        with tempfile.TemporaryDirectory() as folder:
            directory=pathlib.Path(folder)
            cli=directory/'hypr-isolado'
            cli.write_text('#!/bin/sh\n[ "$1" = status ] || exit 2\nexit 0\n')
            cli.chmod(0o755)
            fake_root=directory/'root'
            state=fake_root/'target/phase2-dpms-supervisor/run/state.json'
            state.parent.mkdir(parents=True)
            snapshot=self.state(time=proof.datetime.datetime.now().astimezone().isoformat())
            state.write_text(proof.json.dumps(snapshot))
            with patch.object(proof,'ROOT',fake_root), patch.dict(os.environ,PATH=folder):
                with self.assertRaises(proof.GpuUnavailable):
                    proof.require_gpu_available()
                proof.require_gpu_available(owns_isolate=True)
                for code, expected_busy in [(0, True), (1, False), (2, True)]:
                    cli.write_text(f'#!/bin/sh\n[ "$1" = status ] || exit 2\nexit {code}\n')
                    self.assertEqual(proof.isolated_busy(), expected_busy)

    def test_owned_isolate_reads_physical_dpms_when_phase2_hides_busy_monitors(self):
        with tempfile.TemporaryDirectory() as folder:
            directory=pathlib.Path(folder)
            fake_root=directory/'root'
            state=fake_root/'target/phase2-dpms-supervisor/run/state.json'
            state.parent.mkdir(parents=True)
            snapshot=self.state(time=proof.datetime.datetime.now().astimezone().isoformat(),monitors=None,
                                error='isolated Hyprland in use by another session')
            state.write_text(proof.json.dumps(snapshot))
            (state.parent.parent/'manifest.json').write_text(proof.json.dumps({'display_environment':{}}))
            cli=directory/'hyprctl'
            def display(on):
                monitors=[{'dpmsStatus':on,'disabled':False},{'dpmsStatus':True,'disabled':True}]
                cli.write_text('#!/bin/sh\n[ "$1:$2:$3" = "-j:monitors:all" ] || exit 2\n'
                               + "printf '%s\\n' '"+proof.json.dumps(monitors)+"'\n")
                cli.chmod(0o755)
            with patch.object(proof,'ROOT',fake_root), patch.dict(os.environ,PATH=folder):
                display(True)
                proof.require_gpu_available(owns_isolate=True)
                display(False)
                with self.assertRaises(proof.GpuUnavailable):
                    proof.require_gpu_available(owns_isolate=True)
                cli.write_text('#!/bin/sh\nexit 2\n')
                with self.assertRaises(proof.GpuUnavailable):
                    proof.require_gpu_available(owns_isolate=True)

    def test_startup_availability_race_is_retryable_before_any_attempt_is_created(self):
        with patch.object(proof.sys,'argv',['proof','bokurano18']), \
             patch.object(proof,'require_gpu_available',side_effect=proof.GpuUnavailable('occupied')):
            try:
                code=proof.main()
            except proof.GpuUnavailable:
                code=1
            self.assertEqual(code,75)

    def test_completed_phase2_observes_live_display_and_stopped_service(self):
        with tempfile.TemporaryDirectory() as folder:
            directory = pathlib.Path(folder)
            fake_root = directory/'root'
            state = fake_root/'target/phase2-dpms-supervisor/run/state.json'
            state.parent.mkdir(parents=True)
            accepted = self.state(state='ACCEPTED', time='2026-11-07T01:00:00+00:00')
            state.write_text(proof.json.dumps(accepted))
            (state.parent.parent/'manifest.json').write_text(proof.json.dumps({'display_environment':{}}))
            service = directory/'systemctl'
            service.write_text('#!/bin/sh\nprintf "ActiveState=inactive\\nMainPID=0\\nResult=success\\n"\n')
            service.chmod(0o755)
            display = directory/'hyprctl'
            def monitors(values):
                display.write_text('#!/bin/sh\n[ "$1:$2:$3" = "-j:monitors:all" ] || exit 2\n'
                                   + "printf '%s\\n' '"+proof.json.dumps(values)+"'\n")
                display.chmod(0o755)
            with patch.object(proof,'ROOT',fake_root), patch.dict(os.environ,PATH=folder), \
                 patch.object(proof,'isolated_busy',return_value=False):
                monitors([{'dpmsStatus':True,'disabled':False}])
                proof.require_gpu_available()
                snapshot = proof.availability_state()
                self.assertTrue(proof.gpu_allowed(snapshot, proof.datetime.datetime.now().astimezone()))
                for active, pid, result in [('active','42','success'),('activating','0','success'),
                                            ('failed','0','exit-code'),('inactive','42','success')]:
                    service.write_text(f'#!/bin/sh\nprintf "ActiveState={active}\\nMainPID={pid}\\nResult={result}\\n"\n')
                    with self.subTest(active=active, pid=pid), self.assertRaises(proof.GpuUnavailable):
                        proof.require_gpu_available(owns_isolate=True)
                service.write_text('#!/bin/sh\nprintf "ActiveState=inactive\\nMainPID=0\\nResult=success\\n"\n')
                for values in [[],[{'dpmsStatus':False,'disabled':False}],
                               [{'dpmsStatus':True,'disabled':True}]]:
                    monitors(values)
                    with self.subTest(monitors=values), self.assertRaises(proof.GpuUnavailable):
                        proof.require_gpu_available(owns_isolate=True)
                monitors([{'dpmsStatus':True,'disabled':False}])
                for changes in [{'state':'RUNNING'}, {'state':'REJECTED'}, {'child_pid':42},
                                {'state':'WAITING'}]:
                    state.write_text(proof.json.dumps(dict(accepted,**changes)))
                    with self.subTest(changes=changes), self.assertRaises(proof.GpuUnavailable):
                        proof.require_gpu_available(owns_isolate=True)
                state.write_text(proof.json.dumps(accepted))
                def restart_during_probe():
                    state.write_text(proof.json.dumps(dict(accepted,state='RUNNING',child_pid=42)))
                    return [{'dpmsStatus':True,'disabled':False}]
                with patch.object(proof,'observe_physical_monitors',side_effect=restart_during_probe):
                    with self.assertRaises(proof.GpuUnavailable):
                        proof.require_gpu_available(owns_isolate=True)
                state.write_text(proof.json.dumps(accepted))
                display.write_text('#!/bin/sh\nexit 2\n')
                with self.assertRaises(proof.GpuUnavailable):
                    proof.require_gpu_available(owns_isolate=True)

    def test_missing_phase2_state_observes_live_display_when_service_absent(self):
        with tempfile.TemporaryDirectory() as folder:
            directory = pathlib.Path(folder)
            fake_root = directory/'root'
            fake_root.mkdir()
            service = directory/'systemctl'
            service.write_text('#!/bin/sh\nprintf "LoadState=not-found\\nActiveState=inactive\\nMainPID=0\\nResult=success\\n"\n')
            service.chmod(0o755)
            display = directory/'hyprctl'
            def monitors(values):
                display.write_text('#!/bin/sh\n[ "$1:$2:$3" = "-j:monitors:all" ] || exit 2\n'
                                   + "printf '%s\\n' '"+proof.json.dumps(values)+"'\n")
                display.chmod(0o755)
            with patch.object(proof,'ROOT',fake_root), patch.dict(os.environ,PATH=folder), \
                 patch.object(proof,'isolated_busy',return_value=False), \
                 patch.object(proof.real_display,'display_environment',return_value={}):
                monitors([{'dpmsStatus':True,'disabled':False}])
                proof.require_gpu_available()
                for values in [[],[{'dpmsStatus':False,'disabled':False}],[{'dpmsStatus':True,'disabled':True}]]:
                    monitors(values)
                    with self.subTest(monitors=values), self.assertRaises(proof.GpuUnavailable):
                        proof.require_gpu_available(owns_isolate=True)
                monitors([{'dpmsStatus':True,'disabled':False}])
                service.write_text('#!/bin/sh\nprintf "LoadState=loaded\\nActiveState=active\\nMainPID=99\\nResult=success\\n"\n')
                with self.assertRaises(proof.GpuUnavailable):
                    proof.require_gpu_available(owns_isolate=True)
                service.write_text('#!/bin/sh\nprintf "LoadState=not-found\\nActiveState=inactive\\nMainPID=0\\nResult=success\\n"\n')
                def state_appears():
                    s = fake_root/'target/phase2-dpms-supervisor/run/state.json'
                    s.parent.mkdir(parents=True)
                    s.write_text('{}')
                    return [{'dpmsStatus':True,'disabled':False}]
                with patch.object(proof,'observe_physical_monitors',side_effect=state_appears):
                    with self.assertRaises(proof.GpuUnavailable):
                        proof.require_gpu_available(owns_isolate=True)
                display.write_text('#!/bin/sh\nexit 2\n')
                with self.assertRaises(proof.GpuUnavailable):
                    proof.require_gpu_available(owns_isolate=True)


class ModeTests(unittest.TestCase):
    def test_frozen_mode_helper_receives_dependencies_and_writes_own_report(self):
        with tempfile.TemporaryDirectory() as path:
            root = pathlib.Path(path)
            (root/'scripts').mkdir()
            (root/'scripts/phase3-output-mode.py').write_bytes(pathlib.Path(__file__).with_name('phase3-output-mode.py').read_bytes())
            frozen = root / 'target/phase2-dpms-supervisor/frozen'
            frozen.mkdir(parents=True)
            (frozen / 'highrate-mode.py').write_text("def set_highrate_mode(rate):\n data=json.loads(run('probe').stdout)\n (TARGET/(PREFIX+'-modes.jsonl')).write_text(json.dumps({'rate':rate, 'probe':data}))\n")
            folder = root / 'own-proof'; folder.mkdir()
            with patch.object(proof, 'ROOT', root), patch.object(proof, 'run', return_value=types.SimpleNamespace(stdout='42')):
                proof.highrate_mode(folder)
            self.assertEqual(proof.json.loads((folder/'display-modes.jsonl').read_text()), {'rate':165, 'probe':42})


class CompositorPolicyTests(unittest.TestCase):
    def test_both_owned_compositors_get_rr1_even_without_rtkit(self):
        # A real CPU-only session reproduces Hyprland starting in SCHED_OTHER.
        child_code = "import ctypes,time; ctypes.CDLL(None).prctl(15,b'Hyprland',0,0,0); time.sleep(30)"
        leader_code = ("import ctypes,os,subprocess,sys,time; "
                       "ctypes.CDLL(None).prctl(15,b'cage',0,0,0); "
                       "p=subprocess.Popen([sys.executable,'-c',sys.argv[1]]); "
                       "time.sleep(.1); print(p.pid,flush=True); time.sleep(30)")
        child = subprocess.Popen([proof.sys.executable,'-c',leader_code,child_code],
                                 stdout=subprocess.PIPE,text=True,start_new_session=True)
        try:
            nested = int(child.stdout.readline())
            self.assertEqual(os.sched_getscheduler(nested),os.SCHED_OTHER)
            with tempfile.TemporaryDirectory() as path:
                folder=pathlib.Path(path)
                proof.configure_compositors(str(child.pid),folder)
                for pid in [child.pid,nested]:
                    self.assertEqual(os.sched_getscheduler(pid),os.SCHED_RR)
                    self.assertEqual(os.sched_getparam(pid).sched_priority,1)
                report=proof.json.loads((folder/'policies.json').read_text())
                self.assertEqual(set(report),{'cage','Hyprland'})
                # A failed operation on a live TID must not be mistaken for exit.
                os.sched_setscheduler(nested,os.SCHED_OTHER,os.sched_param(0))
                real_run=proof.run
                def denied(*args):
                    if args[:2]==('chrt','-r'):
                        raise subprocess.CalledProcessError(1,args,stderr='Operation not permitted')
                    return real_run(*args)
                with patch.object(proof,'run',side_effect=denied):
                    with self.assertRaises(subprocess.CalledProcessError):
                        proof.configure_compositors(str(child.pid),folder)
        finally:
            os.killpg(child.pid,signal.SIGKILL)
            child.communicate(timeout=5)

    def test_thread_created_during_rr_setup_is_also_configured(self):
        with tempfile.TemporaryDirectory() as path:
            folder=pathlib.Path(path)
            nested_code = "import ctypes,time; ctypes.CDLL(None).prctl(15,b'Hyprland',0,0,0); time.sleep(30)"
            leader_code = r"""
import ctypes, pathlib, subprocess, sys, threading, time
ctypes.CDLL(None).prctl(15,b'cage',0,0,0)
folder=pathlib.Path(sys.argv[1])
subprocess.Popen([sys.executable,'-c',sys.argv[2]])
def worker():
    while not (folder/'create-thread').exists(): time.sleep(.001)
    def late():
        (folder/'late-tid').write_text(str(threading.get_native_id()))
        time.sleep(30)
    threading.Thread(target=late).start()
    time.sleep(30)
threading.Thread(target=worker).start()
time.sleep(.1)
print('ready',flush=True)
time.sleep(30)
"""
            child=subprocess.Popen([proof.sys.executable,'-c',leader_code,str(folder),nested_code],
                                   stdout=subprocess.PIPE,text=True,start_new_session=True)
            try:
                self.assertEqual(child.stdout.readline().strip(),'ready')
                real_run=proof.run
                triggered=False
                def concurrent_spawn(*args):
                    nonlocal triggered
                    if args[:2]==('chrt','-r') and not triggered:
                        triggered=True
                        (folder/'create-thread').touch()
                        deadline=time.monotonic()+5
                        while not (folder/'late-tid').exists():
                            if time.monotonic()>deadline: self.fail('thread did not start')
                            time.sleep(.001)
                    return real_run(*args)
                with patch.object(proof,'run',side_effect=concurrent_spawn):
                    proof.configure_compositors(str(child.pid),folder)
                late=int((folder/'late-tid').read_text())
                self.assertEqual(os.sched_getscheduler(late),os.SCHED_RR)
                self.assertEqual(os.sched_getparam(late).sched_priority,1)
            finally:
                os.killpg(child.pid,signal.SIGKILL)
                child.communicate(timeout=5)

    def test_thread_exiting_just_before_chrt_does_not_invalidate_setup(self):
        with tempfile.TemporaryDirectory() as path:
            folder=pathlib.Path(path)
            nested_code = "import ctypes,time; ctypes.CDLL(None).prctl(15,b'Hyprland',0,0,0); time.sleep(30)"
            leader_code = r"""
import ctypes, pathlib, subprocess, sys, threading, time
ctypes.CDLL(None).prctl(15,b'cage',0,0,0)
folder=pathlib.Path(sys.argv[1])
subprocess.Popen([sys.executable,'-c',sys.argv[2]])
def worker():
    (folder/'worker-tid').write_text(str(threading.get_native_id()))
    while not (folder/'exit-thread').exists(): time.sleep(.001)
threading.Thread(target=worker).start()
time.sleep(.1)
print('ready',flush=True)
time.sleep(30)
"""
            child=subprocess.Popen([proof.sys.executable,'-c',leader_code,str(folder),nested_code],
                                   stdout=subprocess.PIPE,text=True,start_new_session=True)
            try:
                self.assertEqual(child.stdout.readline().strip(),'ready')
                tid=int((folder/'worker-tid').read_text())
                real_run=proof.run
                exited=False
                def concurrent_exit(*args):
                    nonlocal exited
                    if args[:2]==('chrt','-r') and args[-1]==tid:
                        exited=True
                        (folder/'exit-thread').touch()
                        deadline=time.monotonic()+5
                        while pathlib.Path(f'/proc/{tid}').exists():
                            if time.monotonic()>deadline: self.fail('thread did not exit')
                            time.sleep(.001)
                    return real_run(*args)
                with patch.object(proof,'run',side_effect=concurrent_exit):
                    proof.configure_compositors(str(child.pid),folder)
                self.assertTrue(exited)
                self.assertEqual(os.sched_getscheduler(child.pid),os.SCHED_RR)
                self.assertTrue((folder/'policies.json').exists())
            finally:
                os.killpg(child.pid,signal.SIGKILL)
                child.communicate(timeout=5)


class ProofAcceptanceTests(unittest.TestCase):
    def test_full_episode_rejects_disabled_or_degraded_subtitles(self):
        healthy = 'rpv: subtitle degraded_frames=0 dropped_images=0\nrpv: subtitle uploaded_bytes=1234\n'
        threads = {'rpv-subtitles', 'rpv-raster'}
        proof.validate_subtitles(healthy, False, threads)
        for log, seen in [(healthy+'rpv: subtitles disabled; priority\n', threads),
                          (healthy.replace('frames=0', 'frames=1'), threads),
                          (healthy.replace('images=0', 'images=1'), threads),
                          (healthy.replace('bytes=1234', 'bytes=0'), threads),
                          (healthy, set())]:
            with self.subTest(log=log, seen=seen), self.assertRaises(AssertionError):
                proof.validate_subtitles(log, False, seen)
        proof.validate_subtitles('rpv: subtitle uploaded_bytes=0', True, set())
        with self.assertRaises(AssertionError):
            proof.validate_subtitles(healthy, True, threads)

    def test_cleanup_never_terminates_a_replacement_isolate(self):
        import shutil
        import shlex
        with tempfile.TemporaryDirectory() as path:
            folder=pathlib.Path(path); own=folder/'A'; other=folder/'B'
            own.mkdir(); other.mkdir()
            (own/'state.env').write_text('HI='+shlex.quote(str(own))+'\n')
            (folder/'runtime.txt').write_text(str(own))
            library=folder/'library.sh'
            library.write_text('hi_down(){ rm -rf "$HI"; }\n')
            real=proof.run
            def boundary(*args):
                if args==('hypr-isolado','down'):
                    shutil.rmtree(other)  # global CLI resolves run/current to B
                    return types.SimpleNamespace(stdout='')
                return real(*args)
            with patch.object(proof,'ISOLATE_LIBRARY',library), patch.object(proof,'run',side_effect=boundary):
                proof.cleanup(True,None,folder)  # path discovery failed; own marker remains
            self.assertTrue(other.is_dir(), 'cleanup terminated another isolate')
            self.assertFalse(own.exists())


class StartupTests(unittest.TestCase):
    def test_failed_runtime_publication_keeps_cleanup_armed(self):
        with tempfile.TemporaryDirectory() as path:
            folder=pathlib.Path(path);(folder/'runtime.txt').mkdir()
            library=folder/'isolate.sh'
            library.write_text('HI=\n_hi_load(){ return 1; }\nhi_up(){ HI="$HI_OUT_DIR/owned"; mkdir -p "$HI"; }\nhi_down(){ rm -rf "$HI"; }\n')
            with patch.object(proof,'ISOLATE_LIBRARY',library):
                command=proof.isolate_command(folder)[2:]
            result=subprocess.run(command,capture_output=True)
            self.assertNotEqual(result.returncode,0)
            self.assertFalse((folder/'shots/owned').exists())

    def test_startup_forwards_writable_bind_to_library(self):
        with tempfile.TemporaryDirectory() as path:
            folder=pathlib.Path(path)
            library=folder/'isolate.sh'
            library.write_text('HI=\n_hi_load(){ return 1; }\nhi_up(){ [ "$HI_BIND" = "$EXPECTED_BIND" ] || return 27; HI="$HI_OUT_DIR/owned"; mkdir -p "$HI"; }\nhi_down(){ rm -rf "$HI"; }\n')
            with patch.object(proof,'ISOLATE_LIBRARY',library):
                command=proof.isolate_command(folder)[2:]
            result=subprocess.run(command,env=dict(os.environ,EXPECTED_BIND=str(proof.ROOT)),capture_output=True)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertTrue((folder/'runtime.txt').exists())

    def test_interrupted_startup_cleans_its_own_unpublished_runtime(self):
        with tempfile.TemporaryDirectory() as path:
            folder=pathlib.Path(path)
            library=folder/'isolate.sh'
            library.write_text('HI=\n_hi_load(){ return 1; }\nhi_up(){ HI="$HI_OUT_DIR/owned"; mkdir -p "$HI"; sleep 30; }\nhi_down(){ rm -rf "$HI"; }\n')
            with patch.object(proof,'ISOLATE_LIBRARY',library):
                command=proof.isolate_command(folder)
            command=command[2:]  # skip the real GPU preload in this CPU-only shell probe
            child=subprocess.Popen(command,start_new_session=True)
            owned=folder/'shots/owned'
            try:
                deadline=time.monotonic()+3
                while not owned.exists():
                    self.assertLess(time.monotonic(),deadline)
                    time.sleep(.01)
                os.killpg(child.pid,signal.SIGINT)
                self.assertEqual(child.wait(timeout=3),130)
                self.assertFalse(owned.exists())
                self.assertFalse((folder/'runtime.txt').exists())
            finally:
                if child.poll() is None:
                    os.killpg(child.pid,signal.SIGKILL); child.wait()


class CoverageTests(unittest.TestCase):
    def test_clean_short_baseline_and_accelerated_full_cannot_pass(self):
        for pts, baseline, duration, elapsed in [([0,2_000_000],True,1400,2),
            ([0,89_900_000],True,1400,2), ([0,1399_900_000],False,1400,700)]:
            with self.subTest(baseline=baseline,elapsed=elapsed), self.assertRaises(AssertionError):
                proof.validate_coverage(pts,baseline,duration,elapsed)
        proof.validate_coverage([0,89_900_000],True,1400,91)
        proof.validate_coverage([0,1399_900_000],False,1400,1401)


class RefreshTests(unittest.TestCase):
    def test_60hz_cannot_be_reported_as_the_highrate_proof(self):
        with self.assertRaises(AssertionError):
            proof.validate_refresh([0,16_666_667,33_333_334,50_000_001])
        self.assertAlmostEqual(proof.validate_refresh([0,6_000_000,12_000_000,18_000_000]), 166.6666667, places=4)


class OutcomeTests(unittest.TestCase):
    def test_failed_gate_is_published_to_its_attempt_before_cleanup(self):
        with tempfile.TemporaryDirectory() as path:
            root = pathlib.Path(path); folder = root/'proof'; folder.mkdir()
            own = root/'attempt-result.json'
            with patch.object(proof, 'OUT', root):
                proof.publish_outcome(folder, {'state':'FAILED','checker_exit':1}, own)
                proof.save(root/'status.json', {'state':'RUNNING'})  # another writer
            self.assertTrue(own.exists(), 'attempt lost its terminal timing failure')
            self.assertEqual(proof.json.loads(own.read_text()), {'state':'FAILED','checker_exit':1})


class CleanupOutcomeTests(unittest.TestCase):
    def check_cleanup_failure(self, kernel_error):
        with tempfile.TemporaryDirectory() as path:
            root=pathlib.Path(path); (root/'candidate').mkdir()
            binary=root/'player'; binary.write_bytes(b'not executable in this CPU test')
            manifest={'binary':str(binary),'sha256':proof.hashlib.sha256(binary.read_bytes()).hexdigest(),'files':{}}
            (root/'candidate/manifest.json').write_text(proof.json.dumps(manifest))
            (root/'media.json').write_text(proof.json.dumps([{'name':'cpu','path':str(root/'media.mkv')}]))
            own=root/'result.json'
            with patch.object(proof,'OUT',root), patch.object(proof.sys,'argv',['proof','cpu','--result',str(own)]), \
                 patch.object(proof,'require_gpu_available'), \
                 patch.object(proof,'run',side_effect=[proof.GpuUnavailable('display dark'),kernel_error or types.SimpleNamespace(stdout='')]), \
                 patch.object(proof,'cleanup',side_effect=OSError('cannot preserve isolate logs')):
                with self.assertRaises(proof.GpuUnavailable if kernel_error else OSError): proof.main()
            outcome=proof.json.loads(own.read_text())
            self.assertEqual(outcome['state'],'ERROR','cleanup failure was hidden as an interruption')
            self.assertIn('cannot preserve isolate logs',outcome['cleanup_error'])
            self.assertIn('display dark',outcome['error'])

    def test_cleanup_failure_after_interruption_is_terminal(self):
        self.check_cleanup_failure(None)

    def test_later_availability_error_cannot_mask_cleanup_failure(self):
        self.check_cleanup_failure(proof.GpuUnavailable('state unreadable in final check'))


class BusyIsolateTests(unittest.TestCase):
    def test_foreign_isolate_is_an_interruption_without_cleanup(self):
        with tempfile.TemporaryDirectory() as path:
            root=pathlib.Path(path); (root/'candidate').mkdir()
            binary=root/'player'; binary.write_bytes(b'CPU fixture')
            manifest={'binary':str(binary),'sha256':proof.hashlib.sha256(binary.read_bytes()).hexdigest(),'files':{}}
            (root/'candidate/manifest.json').write_text(proof.json.dumps(manifest))
            (root/'media.json').write_text(proof.json.dumps([{'name':'cpu','path':str(root/'media.mkv')}]))
            own=root/'result.json'
            with patch.object(proof,'OUT',root), patch.object(proof.sys,'argv',['proof','cpu','--result',str(own)]), \
                 patch.object(proof,'require_gpu_available'), \
                 patch.object(proof,'run',side_effect=[types.SimpleNamespace(stdout=''),subprocess.CalledProcessError(75,'own-startup'),types.SimpleNamespace(stdout='')]), \
                 patch.object(proof,'cleanup') as cleanup:
                with self.assertRaises(Exception) as raised: proof.main()
            self.assertEqual(proof.json.loads(own.read_text())['state'],'INTERRUPTED')
            self.assertIsInstance(raised.exception,proof.GpuUnavailable)
            self.assertFalse(cleanup.call_args.args[0], 'foreign isolate must never be owned')


class CandidateTests(unittest.TestCase):
    def test_changed_frozen_checker_blocks_the_candidate(self):
        with tempfile.TemporaryDirectory() as path:
            p=pathlib.Path(path);binary=p/'player';checker=p/'checker'
            binary.write_bytes(b'player');checker.write_bytes(b'checker')
            digest=lambda f:proof.hashlib.sha256(f.read_bytes()).hexdigest()
            manifest={'binary':str(binary),'sha256':digest(binary),'files':{str(checker):digest(checker)}}
            proof.verify_candidate(manifest)
            checker.write_bytes(b'changed')
            with self.assertRaises(AssertionError):
                proof.verify_candidate(manifest)


if __name__ == '__main__':
    unittest.main()
