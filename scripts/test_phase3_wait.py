import importlib.util
from pathlib import Path
import unittest
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
spec=importlib.util.spec_from_file_location('waiter',Path(__file__).with_name('wait-phase3-episodes.py'))
waiter=importlib.util.module_from_spec(spec);spec.loader.exec_module(waiter)
class WindowTests(unittest.TestCase):
 def test_one_dark_or_stale_sample_requires_two_new_minutes(self):
  w=waiter.ReadyWindow()
  self.assertFalse(w.update(True,0))
  for t in range(5,120,5): self.assertFalse(w.update(True,t))
  self.assertTrue(w.update(True,120))
  self.assertFalse(w.update(False,121))
  self.assertFalse(w.update(True,122))
  for t in range(127,242,5): self.assertFalse(w.update(True,t))
  self.assertTrue(w.update(True,242))
class AttemptTests(unittest.TestCase):
 def test_guard_interruption_after_recorded_gate_failure_is_terminal(self):
  self.assertEqual(waiter.attempt_verdict(75,{'state':'FAILED','checker_exit':1}),'failed')
  self.assertEqual(waiter.attempt_verdict(75,{'state':'ERROR','error':"AssertionError('degraded_frames=1')"}),'failed')
  self.assertEqual(waiter.attempt_verdict(1,{'state':'ERROR'}),'failed')
  self.assertEqual(waiter.attempt_verdict(75,{'state':'INTERRUPTED'}),'retry')
  self.assertEqual(waiter.attempt_verdict(1,{'state':'INTERRUPTED'}),'retry')
 def test_unobserved_time_does_not_qualify_the_display_window(self):
  w=waiter.ReadyWindow()
  self.assertFalse(w.update(True,0))
  self.assertFalse(w.update(True,121))
class CancellationTests(unittest.TestCase):
 def test_cancel_waiter_pid_stops_descendants_in_new_sessions(self):
  with tempfile.TemporaryDirectory() as directory:
   folder=Path(directory); pids=folder/'pids.json'
   payload=folder/'payload.py'
   payload.write_text("import subprocess,sys,os,json,time\nfrom pathlib import Path\nchild=subprocess.Popen([sys.executable,'-c','import time; time.sleep(60)'],start_new_session=True)\nPath(sys.argv[1]).write_text(json.dumps([os.getpid(),child.pid]))\ntime.sleep(60)\n")
   helper=folder/'helper.py'
   helper.write_text("import importlib.util,sys\nfrom pathlib import Path\nspec=importlib.util.spec_from_file_location('waiter',sys.argv[1]); m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)\nm.run_attempt([sys.executable,sys.argv[2],sys.argv[3]],Path(sys.argv[4]))\n")
   child=subprocess.Popen([sys.executable,str(helper),str(Path(waiter.__file__)),str(payload),str(pids),str(folder/'result.json')],start_new_session=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
   ids=[]
   def alive(pid):
    try: return Path(f'/proc/{pid}/stat').read_text().rsplit(') ',1)[1].split()[0]!='Z'
    except FileNotFoundError: return False
   try:
    deadline=time.monotonic()+8
    while not pids.exists() and time.monotonic()<deadline: time.sleep(.02)
    self.assertTrue(pids.exists(),'CPU payload never started')
    ids=json.loads(pids.read_text())
    os.kill(child.pid,signal.SIGINT)
    child.wait(timeout=8)
    deadline=time.monotonic()+2
    while any(alive(pid) for pid in ids) and time.monotonic()<deadline: time.sleep(.02)
    self.assertFalse(any(alive(pid) for pid in ids),'cancel left an unguarded descendant alive')
   finally:
    if child.poll() is None: child.kill();child.wait()
    for pid in ids:
     if alive(pid): os.kill(pid,signal.SIGKILL)

class ResumeTests(unittest.TestCase):
 def test_only_matching_accepted_receipts_resume_and_interrupted_attempt_does_not(self):
  from unittest.mock import patch
  with tempfile.TemporaryDirectory() as temporary:
   folder=Path(temporary);passed=folder/'passed';passed.mkdir()
   result={'state':'PASSED','checker_exit':0,'candidate':{'sha256':'candidate'},'episode':{'name':'bokurano18'},'baseline':False,'folder':str(passed)}
   (passed/'outcome.json').write_text(json.dumps(result))
   row={'episode':'bokurano18','mode':'full','folder':str(passed)}
   state={'candidate':'candidate','passed':[row],'last_interruption':{'episode':'bokurano18','mode':'full'}}
   self.assertEqual(waiter.resume_passed(state,'candidate',[{'name':'bokurano18'}]),[row])
   self.assertEqual(waiter.resume_passed(state,'other',[{'name':'bokurano18'}]),[])
   with self.assertRaisesRegex(AssertionError,'accepted receipt'):
    waiter.resume_passed(state,'candidate',[{'name':'bokurano18','subtitle':4}])
   result['state']='INTERRUPTED';(passed/'outcome.json').write_text(json.dumps(result))
   with self.assertRaisesRegex(AssertionError,'accepted receipt'):waiter.resume_passed(state,'candidate',[{'name':'bokurano18'}])

class ResumeAdmissionTests(unittest.TestCase):
 def test_direct_waiter_needs_explicit_resume_and_a_passing_guin_barrier(self):
  with tempfile.TemporaryDirectory() as temporary:
   path=Path(temporary)/'receipt.json'
   previous={'candidate':'candidate','passed':[]}
   self.assertEqual(waiter.resume_queue(previous,'candidate',{},[]),[])
   with self.assertRaises(KeyError):waiter.resume_queue(previous,'candidate',{'RPV_PHASE3_RESUME':'1'},[])
   receipt=dict(state='PASSED',checker_exit=0,candidate={'sha256':'candidate'},episode={'name':'guin14'},baseline=True,first_pts_us=0,last_pts_us=120_000_000,elapsed_seconds=123)
   path.write_text(json.dumps(receipt));env={'RPV_PHASE3_RESUME':'1','RPV_PHASE3_RESUME_RECEIPT':str(path)}
   self.assertEqual(waiter.resume_queue(previous,'candidate',env,[{'name':'guin14'}]),[])
   receipt['state']='FAILED';path.write_text(json.dumps(receipt))
   with self.assertRaisesRegex(AssertionError,'resume barrier'):waiter.resume_queue(previous,'candidate',env,[{'name':'guin14'}])

if __name__=='__main__':unittest.main()
