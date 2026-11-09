"""CPU-only checks of the presentation proof's single process-group guard."""
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('screen_guard',Path(__file__).with_name('phase3-screen-guard.py'))
guard=importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)

class ProcessGuardTests(unittest.TestCase):
    def setUp(self):
        self.locks=tempfile.TemporaryDirectory()
        self.lock_patch=patch.object(guard,'CPU_LOCK_ROOT',Path(self.locks.name))
        self.lock_patch.start()

    def tearDown(self):
        self.lock_patch.stop();self.locks.cleanup()

    def check_signal_cancellation(self, during_spawn):
        with tempfile.TemporaryDirectory() as folder:
            folder=Path(folder); marker=folder/'pid'; helper=folder/'bootstrap.py'
            helper.write_text("""import importlib.util,os,signal,sys,time
from pathlib import Path
spec=importlib.util.spec_from_file_location('guard',sys.argv[1]);m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)
m.proof.require_gpu_available=lambda **kw:None
marker=Path(sys.argv[2])
m.CPU_LOCK_ROOT=marker.parent/'cpu-locks'
real=m.subprocess.Popen
if sys.argv[3]=='during':
 def spawn(*args,**kw):
  child=real(*args,**kw)
  deadline=time.monotonic()+3
  while not marker.exists() and time.monotonic()<deadline:time.sleep(.01)
  os.kill(os.getpid(),signal.SIGINT)
  return child
 m.subprocess.Popen=spawn
command=[sys.executable,'-c','import os,signal,time,sys;from pathlib import Path;signal.signal(signal.SIGINT,lambda *a:sys.exit(0));Path(sys.argv[1]).write_text(str(os.getpid()));time.sleep(60)',str(marker)]
sys.exit(m.run_guard(command))
""")
            parent=subprocess.Popen([sys.executable,str(helper),str(Path(guard.__file__)),str(marker),'during' if during_spawn else 'after'],start_new_session=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
            child=None
            try:
                deadline=time.monotonic()+3
                while not marker.exists() and time.monotonic()<deadline:time.sleep(.01)
                self.assertTrue(marker.exists(),'CPU child did not start')
                child=int(marker.read_text())
                if not during_spawn: os.kill(parent.pid,15)
                parent.wait(timeout=5)
                deadline=time.monotonic()+1
                while Path(f'/proc/{child}').exists() and time.monotonic()<deadline:time.sleep(.01)
                self.assertFalse(Path(f'/proc/{child}').exists(),'signal to guard PID left its runner alive')
            finally:
                if parent.poll() is None: parent.kill();parent.wait()
                if child is not None:
                    try:os.killpg(child,9)
                    except ProcessLookupError:pass

    def test_sigterm_to_guard_pid_reaps_the_separate_runner_group(self):
        self.check_signal_cancellation(False)

    def test_sigint_during_spawn_cannot_escape_child_registration(self):
        self.check_signal_cancellation(True)

    def test_busy_startup_is_retryable_before_spawning_any_command(self):
        with patch.object(guard.proof,'require_gpu_available',side_effect=guard.proof.GpuUnavailable('busy')):
            self.assertEqual(guard.run_guard([sys.executable,'-c','raise SystemExit(0)']),75)

    def test_an_exited_child_preserves_its_failure(self):
        with patch.object(guard.proof,'require_gpu_available'):
            self.assertEqual(guard.run_guard([sys.executable,'-c','raise SystemExit(7)']),7)

    def stopped_child(self, failure):
        with tempfile.TemporaryDirectory() as folder:
            marker=Path(folder)/'pid'
            command=[sys.executable,'-c','import os,signal,time,sys;from pathlib import Path;signal.signal(signal.SIGINT,lambda *a:sys.exit(0));Path(sys.argv[1]).write_text(str(os.getpid()));time.sleep(60)',str(marker)]
            def observe(*,owns_isolate=False):
                if not owns_isolate: return
                deadline=time.monotonic()+3
                while not marker.exists() and time.monotonic()<deadline: time.sleep(.01)
                self.assertTrue(marker.exists(),'CPU child did not start')
                raise failure
            with patch.object(guard.proof,'require_gpu_available',side_effect=observe):
                if isinstance(failure,guard.proof.GpuUnavailable):
                    self.assertEqual(guard.run_guard(command),75)
                else:
                    with self.assertRaisesRegex(RuntimeError,'unexpected'):
                        guard.run_guard(command)
            pid=int(marker.read_text())
            self.assertFalse(Path(f'/proc/{pid}').exists(),'guard left its child alive')

    def test_loss_of_permission_stops_only_the_owned_child(self):
        self.stopped_child(guard.proof.GpuUnavailable('display off'))

    def test_unexpected_failure_also_reaps_the_owned_child(self):
        self.stopped_child(RuntimeError('unexpected'))

class TimingCpuAdmissionTests(unittest.TestCase):
    def test_timing_guard_drains_owned_cpu_before_spawning_the_proof(self):
        from unittest.mock import Mock
        script=Path(__file__).with_name('cpu-proof-guard.py').resolve()
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);ready=root/'ready'
            code='import os,time;from pathlib import Path;Path('+repr(str(ready))+').write_text(str(os.getpid()));time.sleep(60)'
            heavy=subprocess.Popen([sys.executable,str(script),'--heavy','--lock-root',str(root),'--',sys.executable,'-c',code],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
            try:
                deadline=time.monotonic()+10
                while not ready.exists():
                    self.assertIsNone(heavy.poll());self.assertLess(time.monotonic(),deadline);time.sleep(.02)
                pid=int(ready.read_text())
                def spawn(*args,**kwargs):
                    path=Path(f'/proc/{pid}/stat')
                    self.assertTrue(not path.exists() or path.read_text().rsplit(')',1)[1].split()[0]=='Z',
                                    'timing proof started while the owned CPU child was still running')
                    child=Mock();child.poll.return_value=0;child.returncode=0
                    return child
                with patch.object(guard,'CPU_LOCK_ROOT',root,create=True), \
                     patch.object(guard.proof,'require_gpu_available'),patch.object(guard.subprocess,'Popen',side_effect=spawn):
                    self.assertEqual(guard.run_guard(['unused-proof']),0)
                output,_=heavy.communicate(timeout=10)
                self.assertEqual(heavy.returncode,75,output)
            finally:
                if heavy.poll() is None:heavy.terminate();heavy.wait(timeout=10)
                if heavy.stdout:heavy.stdout.close()
