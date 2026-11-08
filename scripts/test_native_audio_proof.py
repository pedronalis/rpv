import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('native_audio', Path(__file__).with_name('check-native-audio-episode.py'))
proof = importlib.util.module_from_spec(spec)
spec.loader.exec_module(proof)

class NativeAudioGate(unittest.TestCase):
    def complete(self):
        return dict(state='PASSED',candidate='abc',passed=[
            dict(episode=e,mode=m,folder=f'/{e}/{m}')
            for e in ('bokurano18','guin14','orangetown03') for m in ('baseline','full')])

    def test_only_six_completed_phase3_proofs_release_the_gpu(self):
        self.assertTrue(proof.phase3_finished(self.complete(),'abc'))
        for state in ({},dict(state='WAITING'),dict(state='PASSED'),dict(self.complete(),passed=[])):
            self.assertFalse(proof.phase3_finished(state,'abc'))
        self.assertFalse(proof.phase3_finished(self.complete(),'other'))
        state=self.complete();state['passed'][-1]=state['passed'][0]
        self.assertFalse(proof.phase3_finished(state,'abc'))

    def test_audio_proof_rejects_missing_or_bridge_container_backend(self):
        item=dict(audio=8,codec='Opus',subtitle=-1)
        audio='rpv: audio stream=8 codec=Opus backend=native\nsubtitle uploaded_bytes=0'
        for demux in ('', 'rpv: demux=ffmpeg\n', 'rpv: demux=native\nrpv: demux=ffmpeg\n'):
            with self.assertRaises(AssertionError): proof.validate_audio_log(demux+audio,item)

    def test_every_native_audio_proof_checks_the_selected_stream(self):
        item=dict(audio=8,codec='Opus',subtitle=-1)
        proof.validate_audio_log('rpv: demux=native\nrpv: audio stream=1 codec=Aac backend=native\nrpv: audio stream=8 codec=Opus backend=native\nsubtitle uploaded_bytes=0',item)
        for text in ('', 'rpv: audio stream=7 codec=Opus backend=native',
                     'rpv: audio stream=8 codec=Opus backend=ffmpeg',
                     'rpv: audio stream=8 codec=Aac backend=native',
                     'rpv: audio stream=8 codec=Opus backend=native\nrpv: audio fallback for unsupported native variant Opus',
                     'rpv: audio stream=8 codec=Opus backend=native\nrpv: skipping corrupt compressed packet: invalid'):
            with self.assertRaises(AssertionError): proof.validate_audio_log("rpv: demux=native\n"+text+"\nsubtitle uploaded_bytes=0",item)


class LongFilmAdmission(unittest.TestCase):
    def test_full_film_is_not_cut_off_by_a_one_hour_episode_limit(self):
        spec=importlib.util.spec_from_file_location('wait_native',Path(__file__).with_name('wait-native-audio-episodes.py'))
        wait=importlib.util.module_from_spec(spec);spec.loader.exec_module(wait)
        command=wait.attempt_command(dict(name='heaac',duration=6120),'test-unit',Path('/tmp/result'))
        timeout=int(next(x for x in command if x.startswith('RuntimeMaxSec=')).split('=')[1])
        self.assertGreaterEqual(timeout,6420)

class CompletedProofSnapshot(unittest.TestCase):
    def test_phase3_service_must_be_stopped_and_result_stable(self):
        import tempfile,json,types
        from unittest.mock import patch
        status='ActiveState=inactive\nMainPID=0\nResult=success\nInvocationID=one\n'
        with tempfile.TemporaryDirectory() as directory:
            root=Path(directory);path=root/'target/phase3-8/wait-state.json';path.parent.mkdir(parents=True)
            state=NativeAudioGate().complete();path.write_text(json.dumps(state))
            plan=root/'docs/plans/2026-11-06-fase3-legendas.md';plan.parent.mkdir(parents=True);plan.write_text('- [x] 3.8 Fechamento\n')
            with patch.object(proof,'ROOT',root),patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(stdout=status)):
                self.assertEqual(proof.phase3_snapshot(dict(phase3_candidate='abc')),state)
            plan.write_text('- [ ] 3.8 Fechamento\n')
            with patch.object(proof,'ROOT',root),patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(stdout=status)):
                with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))
            plan.write_text('- [x] 3.8 Fechamento\n')
            for changed in ('ActiveState=active\nMainPID=7\nResult=success\n',status.replace('success','exit-code')):
                with patch.object(proof,'ROOT',root),patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(stdout=changed)):
                    with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))
            def race(*args):
                path.write_text(json.dumps(dict(state,state='RUNNING')))
                return types.SimpleNamespace(stdout=status)
            with patch.object(proof,'ROOT',root),patch.object(proof,'bounded_run',side_effect=race):
                with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))


class SupervisorRegressions(unittest.TestCase):
    def test_long_film_extends_the_isolate_watchdog(self):
        import re
        start=proof.isolate_start(dict(duration=6120))
        self.assertGreaterEqual(int(re.search(r'HI_TTL=(\d+)',start)[1]),6720)

    def test_catalog_rejects_empty_missing_and_duplicate_families(self):
        for items in ([],[dict(name='aac')],[dict(name='aac')]*13):
            with self.assertRaises((AssertionError,KeyError,TypeError)):
                proof.validate_catalog(items)

    def test_catalog_checks_each_selected_family_and_full_source_identity(self):
        import copy
        items=[dict(name=name,codec=codec,profile='HE-AAC' if name=='heaac' else 'LC',audio=i+1,subtitle=-1,path='/tmp/proof.mkv',
                    duration=1400,video_duration=1399,fps='24000/1001',fingerprint=[100,200],sha256='a'*64)
               for i,(name,codec) in enumerate(proof.FAMILIES.items())]
        self.assertEqual(proof.validate_catalog(items),items)
        for key,value in (('codec','Wrong'),('subtitle',0),('audio',True),('path','relative'),
                          ('sha256','bad'),('duration',0),('fps','24/1'),('fingerprint',[0,200])):
            bad=copy.deepcopy(items);bad[0][key]=value
            with self.assertRaises(AssertionError): proof.validate_catalog(bad)
        for bad in (items[:-1],items[:-1]+[items[0]]):
            with self.assertRaises(AssertionError): proof.validate_catalog(bad)

    def test_positive_subtitle_upload_or_visible_track_rejects_audio_proof(self):
        base='rpv: demux=native\nrpv: audio stream=8 codec=Opus backend=native\n'
        for text,item in ((base+'subtitle uploaded_bytes=123',dict(audio=8,codec='Opus',subtitle=-1)),
                          (base+'subtitle uploaded_bytes=0',dict(audio=8,codec='Opus',subtitle=13)),
                          (base,dict(audio=8,codec='Opus',subtitle=-1))):
            with self.assertRaises(AssertionError): proof.validate_audio_log(text,item)

    def test_service_query_has_a_two_second_deadline(self):
        import sys,time,subprocess
        start=time.monotonic()
        with self.assertRaises(subprocess.TimeoutExpired):
            proof.bounded_run(sys.executable,'-c','import time; time.sleep(30)')
        self.assertLess(time.monotonic()-start,3)

    def test_kernel_error_sets_the_global_marker(self):
        import tempfile,types
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(proof,'ROOT',Path(directory)):
                with self.assertRaises(RuntimeError):
                    proof.check_kernel(types.SimpleNamespace(stdout='NVRM: Xid 43'))
                self.assertIn('Xid 43',(Path(directory)/'target/GPU-XID-STOP').read_text())

    def test_external_gpu_probe_blocks_admission(self):
        import types
        from unittest.mock import patch
        with patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(returncode=0)):
            with self.assertRaises(proof.episode.GpuUnavailable): proof.require_no_probe()

class MonitorCancellation(unittest.TestCase):
    def test_signal_during_monitor_registration_does_not_orphan_it(self):
        import signal,sys,subprocess,tempfile
        from unittest.mock import patch
        module=proof.load('wait_cancel_test','wait-native-audio-episodes.py')
        popen=subprocess.Popen
        children=[]
        def register(*args,**kwargs):
            child=popen([sys.executable,'-c','import time;time.sleep(30)'],start_new_session=True)
            children.append(child)
            signal.getsignal(signal.SIGTERM)(signal.SIGTERM,None)
            return child
        original=signal.signal(signal.SIGTERM,proof.episode.stop)
        try:
            with tempfile.TemporaryDirectory() as directory:
                with patch.object(module.subprocess,'Popen',side_effect=register),patch.object(module,'run_attempt') as attempt:
                    with self.assertRaises(KeyboardInterrupt):
                        module.monitored_attempt({},Path(directory)/'result',Path(directory)/'pmon')
                    attempt.assert_not_called()
            self.assertIsNotNone(children[0].poll(),'monitor in another session was orphaned')
        finally:
            for child in children:
                if child.poll() is None: child.kill()
                child.wait()
            signal.signal(signal.SIGTERM,original)


class ProofIdentity(unittest.TestCase):
    def test_aac_lc_cannot_stand_in_for_the_he_aac_source(self):
        items=[dict(name=name,codec=codec,profile='HE-AAC' if name=='heaac' else 'LC',audio=i+1,subtitle=-1,path='/tmp/proof.mkv',
                    duration=1400,video_duration=1399,fps='24000/1001',fingerprint=[100,200],sha256='a'*64)
               for i,(name,codec) in enumerate(proof.FAMILIES.items())]
        proof.validate_catalog(items)
        items[-1]=dict(items[0],name='heaac')
        with self.assertRaises(AssertionError): proof.validate_catalog(items)

    def test_source_integrity_failure_has_precedence_over_a_guard_interruption(self):
        import tempfile,json,hashlib
        module=proof.load('wait_integrity','wait-native-audio-episodes.py')
        with tempfile.TemporaryDirectory() as directory:
            path=Path(directory)/'source';path.write_bytes(b'changed')
            result=Path(directory)/'result.json';result.write_text(json.dumps(dict(state='PASSED')))
            item=dict(path=str(path),sha256=hashlib.sha256(b'original').hexdigest())
            with self.assertRaises(AssertionError): proof.verify_source(item,result)
            self.assertEqual(module.wait.attempt_verdict(75,json.loads(result.read_text())),'failed')


class WaitingPhase3DarkWindow(unittest.TestCase):
    def test_waiting_dark_window_yields_to_screen_on_and_every_phase3_attempt(self):
        import tempfile,json,datetime,types,copy
        from unittest.mock import patch
        now=datetime.datetime.now().astimezone().isoformat()
        status='ActiveState=active\nMainPID=42\nResult=success\nInvocationID=night\n'
        with tempfile.TemporaryDirectory() as directory:
            root=Path(directory)
            state_path=root/'target/phase3-8/wait-state.json';state_path.parent.mkdir(parents=True)
            plan=root/'docs/plans/2026-11-06-fase3-legendas.md';plan.parent.mkdir(parents=True);plan.write_text('- [ ] 3.8 Pending\n')
            state=dict(state='WAITING',candidate='abc',time=now,passed=[],episode='bokurano18',mode='full')
            phase2=root/'target/phase2-dpms-supervisor';(phase2/'run').mkdir(parents=True)
            (phase2/'manifest.json').write_text(json.dumps(dict(monitors=['DP-4','HDMI-A-4'])))
            (phase2/'run/state.json').write_text(json.dumps(dict(state='ACCEPTED',child_pid=None)))
            monitors=[dict(name='DP-4',disabled=False,dpmsStatus=False),dict(name='HDMI-A-4',disabled=True,dpmsStatus=True)]
            observation=dict(state='WAITING',child_pid=None,monitors=monitors,time=now)
            with patch.object(proof,'ROOT',root),patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(stdout=status)),patch.object(proof.episode,'availability_state',return_value=observation):
                state_path.write_text(json.dumps(state))
                self.assertEqual(proof.phase3_snapshot(dict(phase3_candidate='abc'))['state'],'WAITING')
                state_path.write_text(json.dumps(dict(state,state='FAILED')))
                with patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(stdout=status.replace('ActiveState=active','ActiveState=inactive').replace('MainPID=42','MainPID=0'))):
                    self.assertTrue(proof.phase3_snapshot(dict(phase3_candidate='abc'))['dark_window'])
                    observation['monitors']=[dict(monitors[0],dpmsStatus=True),monitors[1]]
                    self.assertFalse(proof.phase3_snapshot(dict(phase3_candidate='abc'))['dark_window'])
                    observation['monitors']=monitors
                state_path.write_text(json.dumps(state))
                for changed in (dict(state,state='RUNNING'),dict(state,state='ERROR'),dict(state,time='2000-01-01T00:00:00+00:00'),dict(state,candidate='other'),dict(state,child_pid=77)):
                    state_path.write_text(json.dumps(changed))
                    with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))
                state_path.write_text(json.dumps(state))
                for bad in ([],monitors[:1],[dict(monitors[0],dpmsStatus=True),monitors[1]],[dict(monitors[0],dpmsStatus=None),monitors[1]],[monitors[0],monitors[0],monitors[1]]):
                    observation['monitors']=bad
                    with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))
                observation['monitors']=monitors
                for bad_status in (status.replace('active','inactive'),status.replace('42','0'),status.replace('success','exit-code')):
                    with patch.object(proof,'bounded_run',return_value=types.SimpleNamespace(stdout=bad_status)):
                        with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))
                (phase2/'run/state.json').write_text(json.dumps(dict(state='RUNNING')))
                with self.assertRaises(proof.episode.GpuUnavailable): proof.phase3_snapshot(dict(phase3_candidate='abc'))

class AudioWindowAdmission(unittest.TestCase):
    def test_dark_start_never_bypasses_exclusion_or_probe_and_rechecks_transition(self):
        from unittest.mock import patch
        window=dict(state='WAITING',dark_window=True,phase3='same')
        manifest={}
        with patch.object(proof,'require_no_probe') as probe, patch.object(proof,'phase3_snapshot',return_value=window), patch.object(proof.episode,'isolated_busy',return_value=False), patch.object(proof,'BASE_GPU_REQUIRE') as base:
            self.assertEqual(proof.require_audio_gpu(manifest),window)
            probe.assert_called_once();base.assert_not_called()
            with patch.object(proof.episode,'isolated_busy',return_value=True):
                with self.assertRaises(proof.episode.GpuUnavailable): proof.require_audio_gpu(manifest)
                self.assertEqual(proof.require_audio_gpu(manifest,owns_isolate=True),window)
            with patch.object(proof,'phase3_snapshot',side_effect=[window,dict(state='RUNNING')]):
                with self.assertRaises(proof.episode.GpuUnavailable): proof.require_audio_gpu(manifest)
            with patch.object(proof,'require_no_probe',side_effect=proof.episode.GpuUnavailable('probe')):
                with self.assertRaises(proof.episode.GpuUnavailable): proof.require_audio_gpu(manifest)
            with patch.object(proof,'phase3_snapshot',return_value=dict(state='PASSED')):
                proof.require_audio_gpu(manifest,owns_isolate=True)
                base.assert_called_once_with(owns_isolate=True)


if __name__ == '__main__': unittest.main()
