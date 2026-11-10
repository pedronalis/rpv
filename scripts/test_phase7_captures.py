import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('captures',Path(__file__).with_name('phase7-captures.py'))
captures=importlib.util.module_from_spec(spec);spec.loader.exec_module(captures)


class CaptureTests(unittest.TestCase):
    def audio(self):
        catalog=[dict(name=name) for name in captures.audio.base.FAMILIES]
        # 80/20 (10/11): only the AAC integral runs; the waiter is stopped after it passes.
        state=dict(state='INTERRUPTED',candidate='audio',passed=[dict(episode='aac',folder='/aac')])
        results={'/aac/outcome.json':dict(state='PASSED',checker_exit=0,candidate=dict(sha256='audio'),
            episode=next(item for item in catalog if item['name']=='aac'),baseline=False,folder='/aac')}
        return state,catalog,results

    def test_captures_require_the_single_aac_integral_with_the_pinned_candidate(self):
        original=self.audio()
        def check(data):
            state,catalog,results=data
            return captures.completed_audio(state,'audio',catalog,lambda p:results[str(p)])
        self.assertEqual(check(original)['episode'],'aac')
        for field,value in [('passed',[]),('candidate','old'),('child_pid',10)]:
            bad=copy.deepcopy(original);bad[0][field]=value
            with self.assertRaises(AssertionError):check(bad)
        for field,value in [('state','FAILED'),('checker_exit',1),('baseline',True),('candidate',dict(sha256='old')),('folder','/old')]:
            bad=copy.deepcopy(original);bad[2]['/aac/outcome.json'][field]=value
            with self.assertRaises(AssertionError):check(bad)
        bad=copy.deepcopy(original);bad[0]['passed']=[dict(episode='flac',folder='/aac')]
        with self.assertRaises(AssertionError):check(bad)
        bad=copy.deepcopy(original);bad[0]['passed'].append(dict(bad[0]['passed'][0]))
        with self.assertRaises(AssertionError):check(bad)

    def test_captures_accept_a_source_pts_rejudged_receipt_only_with_intact_pins(self):
        state,catalog,results=self.audio()
        receipt=dict(results['/aac/outcome.json'],rejudged=dict(method='recomputed'))
        state['passed'][0]['receipt']='/aac/outcome-source-pts.json'
        read=lambda p:{'/aac/outcome-source-pts.json':receipt}[str(p)]
        with patch.object(captures.source_pts,'verify_receipt') as verify:
            self.assertEqual(captures.completed_audio(state,'audio',catalog,read)['episode'],'aac')
            verify.assert_called_once_with(receipt)
            verify.side_effect=AssertionError('rejudged input changed')
            with self.assertRaises(AssertionError):captures.completed_audio(state,'audio',catalog,read)
        bad=copy.deepcopy(state);bad['passed'][0]['receipt']='/elsewhere/outcome-source-pts.json'
        with self.assertRaises(AssertionError):captures.completed_audio(bad,'audio',catalog,lambda p:receipt)

    def oracle_logs(self,root,media):
        folder=root/'offline-oracle-20261110';folder.mkdir()
        for ordinal in range(captures.ORACLE_TRACKS):
            (folder/f'track-{ordinal}.log').write_text(
                f'file={media} ordinal={ordinal} codec=Aac demux=native backend=native samples=9 peak=0\n'
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 84 filtered out; finished in 1s\n')
        return folder

    def test_offline_oracle_needs_all_twelve_passing_track_logs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);media=root/'matrix.mkv';folder=self.oracle_logs(root,media)
            self.assertEqual(captures.completed_oracle(root,media),folder)
            log=folder/'track-11.log';good=log.read_text()
            for bad in ['',good.replace('ok. 1 passed; 0 failed','FAILED. 0 passed; 1 failed'),
                        good+"thread 'x' panicked at oracle\n",good.replace('ordinal=11','ordinal=3'),
                        good.replace('backend=native','backend=ffmpeg'),good.replace(str(media),'/other.mkv')]:
                log.write_text(bad)
                with self.subTest(bad=bad[:60]),self.assertRaises(AssertionError):captures.completed_oracle(root,media)
            log.unlink()
            with self.assertRaises(AssertionError):captures.completed_oracle(root,media)

    def test_offline_oracle_follows_the_quiet_run_full_log(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);media=root/'matrix.mkv';folder=self.oracle_logs(root,media)
            full=root/'quiet-run-x.log';full.write_text(f'file={media} ordinal=2 codec=Aac demux=native backend=native\n')
            (folder/'track-5.log').write_text('test result: ok. 1 passed; 0 failed; 0 ignored\n'
                f'… 25 linhas de saída rotineira suprimidas · completa em {full}\n')
            with self.assertRaises(AssertionError):captures.completed_oracle(root,media)
            full.write_text(f'file={media} ordinal=5 codec=Aac demux=native backend=native\n')
            self.assertEqual(captures.completed_oracle(root,media),folder)

    def test_real_session_windows_are_recorded_but_never_abort_the_proof(self):
        guard=captures.load('capture_advisory_guard','phase3-screen-guard.py')
        events=[]
        class Watch:
            def __init__(self,output):self.events=events;self.closed=False
            def _drain(self):events.append(dict(kind='openwindow',window_class='ghostty'))
            def check(self):raise AssertionError('advisory must not use the aborting check')
            def finish(self,*args,**kwargs):raise AssertionError('advisory must not write an interruption review')
            def close(self):self.closed=True
        fake=type('Activity',(),dict(Watch=Watch,Unavailable=guard.activity.Unavailable,RULE=guard.activity.RULE))
        with tempfile.TemporaryDirectory() as temporary:
            sidecar=Path(temporary)/'activity.json'
            watcher=captures.AdvisoryActivity(fake,sidecar)
            child=type('Child',(),dict(poll=lambda self:0 if len(events)>=3 else None,returncode=0))()
            with patch.object(guard.cpu,'desktop_player_active',return_value=False),patch.object(guard.proof,'require_gpu_available'),patch.object(guard.time,'sleep'):
                self.assertEqual(guard.watch_child(child,watcher,lambda:None),0)
            self.assertFalse(watcher.finish(['x','--result','r.json']))
            receipt=json.loads(sidecar.read_text())
            self.assertEqual(receipt['policy'],captures.ACTIVITY_POLICY)
            self.assertTrue(receipt['advisory']);self.assertGreaterEqual(len(receipt['events']),3)
            result=Path(temporary)/'result.json';result.write_text(json.dumps(dict(state='CAPTURED_REVIEW_REQUIRED')))
            captures.record_activity(result,sidecar)
            recorded=json.loads(result.read_text())
            self.assertEqual(recorded['state'],'CAPTURED_REVIEW_REQUIRED')
            self.assertEqual(recorded['real_session_activity']['windows'],len(receipt['events']))

    def test_pedros_player_still_aborts_an_advisory_proof(self):
        guard=captures.load('capture_player_guard','phase3-screen-guard.py')
        class Watcher:
            def check(self):pass
        child=type('Child',(),dict(poll=lambda self:None,returncode=None))()
        with patch.object(guard.cpu,'desktop_player_active',return_value=True):
            self.assertEqual(guard.watch_child(child,Watcher(),lambda:None),75)

    def test_unavailable_real_session_ipc_is_recorded_not_fatal(self):
        guard=captures.load('capture_unavailable_guard','phase3-screen-guard.py')
        class Watch:
            def __init__(self,output):raise guard.activity.Unavailable('socket gone')
        fake=type('Activity',(),dict(Watch=Watch,Unavailable=guard.activity.Unavailable,RULE=guard.activity.RULE))
        with tempfile.TemporaryDirectory() as temporary:
            sidecar=Path(temporary)/'activity.json'
            watcher=captures.AdvisoryActivity(fake,sidecar);watcher.check()
            self.assertFalse(watcher.finish(['x']));watcher.close()
            receipt=json.loads(sidecar.read_text())
            self.assertEqual(receipt['events'],[]);self.assertIn('socket gone',receipt['errors'][0])

    def test_capture_run_installs_the_advisory_watch_in_its_guard(self):
        import os,types
        calls={}
        guard=types.SimpleNamespace(new_activity_watch=None,activity=types.SimpleNamespace())
        def run_guard(command):
            calls['factory']=guard.new_activity_watch;return 0
        guard.run_guard=run_guard
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);manifest=folder/'manifest.json';manifest.write_text('{}')
            with patch.object(captures,'load',return_value=guard),patch.dict(os.environ,{},clear=False), \
                 patch.object(captures.sys,'argv',['phase7-captures.py','--run',str(manifest),str(folder)]), \
                 patch.object(captures.signal,'signal'):
                os.environ.pop('RPV_PHASE7_CAPTURE_GUARDED',None)
                self.assertEqual(captures.main(),0)
        self.assertIsNotNone(calls['factory'])
        self.assertEqual(calls['factory'].keywords['output'],folder/captures.ACTIVITY_FILE)

    def test_still_generation_is_cpu_only_and_preserves_frame_color_and_depth(self):
        for row in captures.ref.cases():
            command=captures.still_command(row,Path('/tmp/in.yuv'),Path('/tmp/out.mkv'))
            for flag,value in [('-hwaccel','none'),('-threads','1'),('-threads:v','1'),('-c:v','ffv1'),('-color_trc',row['transfer']),
                               ('-colorspace',row['matrix']),('-color_range',row['range']),('-pixel_format',captures.ref.pixel_format(row))]:
                self.assertEqual(command[command.index(flag)+1],value)
            self.assertIn('-n',command)
            self.assertEqual(command[command.index('-t')+1],'12')
            self.assertNotIn('-s',command,'reference pixels must not be scaled on CPU')

    def test_comparison_reports_real_differences_and_does_not_accept_them(self):
        from PIL import Image
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);a=root/'a.png';b=root/'b.png';diff=root/'diff.png'
            Image.new('RGB',(2560,1440),(10,20,30)).save(a)
            Image.new('RGB',(2560,1440),(11,22,33)).save(b)
            result=captures.compare(a,b,diff)
            self.assertFalse(result['identical'])
            self.assertEqual(result['maximum_error_8bit'],3)
            self.assertAlmostEqual(result['mean_squared_error'],14/3)
            self.assertGreater(result['psnr_db'],40)
            self.assertEqual(Image.open(diff).getpixel((0,0)),(8,16,24))
            Image.new('RGB',(1,1)).save(b)
            with self.assertRaises(AssertionError):captures.compare(a,b,diff)

    def test_final_kernel_check_survives_cleanup_failure_and_latches_xid(self):
        guard=captures.load('capture_kernel_test','phase7-offscreen-guard.py')
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            with patch.object(guard,'ROOT',root),patch.object(guard,'LOCK',root/'lock'),patch.object(guard,'journal_records',side_effect=[[dict(MESSAGE='boot',__CURSOR='a')],[dict(MESSAGE='NVRM: Xid (PCI:0000:01:00): 31',__CURSOR='b')]]):
                watch=guard.KernelWatch();result={};saved=[]
                def cleanup():raise OSError('owned cleanup failed')
                with self.assertRaises(guard.GpuFault):captures.finish_capture(cleanup,watch,result,lambda value:saved.append(dict(value)))
                self.assertIn('owned cleanup failed',result['cleanup_error'])
                self.assertIn('Xid',result['kernel_error'])
                self.assertEqual(saved,[result])
                self.assertTrue((root/'target/GPU-XID-STOP').exists())
                self.assertTrue((root/'run/XID-ALERT').exists())

    def test_runtime_recovery_io_error_still_checks_kernel_and_saves_result(self):
        guard=captures.load('capture_runtime_kernel_test','phase7-offscreen-guard.py')
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);folder=root/'attempt';folder.mkdir();(folder/'runtime.txt').mkdir()
            with patch.object(guard,'ROOT',root),patch.object(guard,'LOCK',root/'lock'),patch.object(guard,'journal_records',side_effect=[[dict(MESSAGE='boot',__CURSOR='a')],[dict(MESSAGE='NVRM: Xid (PCI:0000:01:00): 31',__CURSOR='b')]]),patch.object(captures,'load',return_value=guard),patch.object(captures,'verify',side_effect=AssertionError('preflight failed')):
                with self.assertRaises(guard.GpuFault):captures.run_capture(dict(player_sha256='test'),folder)
                result=json.loads((folder/'result.json').read_text())
                self.assertIn('IsADirectoryError',result['cleanup_error'])
                self.assertIn('Xid',result['kernel_error'])
                self.assertEqual(result['state'],'FAILED')
                self.assertTrue((root/'target/GPU-XID-STOP').exists())

    def test_supplemental_preset_is_explicit_without_changing_frozen_reference(self):
        before=list(captures.ref.PRESET)
        preset=captures.preset()
        for option in ['--linear-upscaling=yes','--sigmoid-upscaling=no','--tone-mapping-param=0.5',
                       '--dscale-radius=3','--icc-profile-auto=no','--dither-depth=no','--target-peak=203']:
            self.assertIn(option,preset)
        self.assertEqual(captures.ref.PRESET,before)


if __name__=='__main__':unittest.main()
