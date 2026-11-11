import copy
import importlib.util
from pathlib import Path
import unittest

spec=importlib.util.spec_from_file_location('image_timing',Path(__file__).with_name('phase7-timing.py'))
timing=importlib.util.module_from_spec(spec);spec.loader.exec_module(timing)

class ImageTimingTests(unittest.TestCase):
    def fixture(self):
        folder=Path('/proof/attempt-capture')
        manifest=dict(player_sha256='candidate',cases=[dict(id=str(i)) for i in range(24)])
        state=dict(state='CAPTURED_REVIEW_REQUIRED',candidate='candidate',folder=str(folder))
        result=dict(state='CAPTURED_REVIEW_REQUIRED',candidate='candidate',cases=[dict(id=str(i)) for i in range(24)],compatibility=[dict(name=name,psnr_db=49,identical=False) for name in ('legacy-h264-auto','legacy-h264-no','legacy-hevc-auto','legacy-av1-auto')])
        return state,result,manifest,folder

    def test_expected_decoder_follows_codec_depth_and_chroma(self):
        cases=[('h264','yuv420p','Vulkan'),('h264','yuv420p10le','software'),('h264','yuv444p','software'),
               ('hevc','yuv420p','Vulkan'),('hevc','yuv420p10le','Vulkan'),('hevc','yuv420p12le','software'),
               ('hevc','yuv422p10le','software'),('av1','yuv420p10le','Vulkan'),('vp9','yuv420p','Vulkan'),
               ('ffv1','yuv420p','software'),('h264','nv12','Vulkan'),('hevc','p010le','Vulkan')]
        for codec,pix,expected in cases:
            with self.subTest(codec=codec,pix=pix):
                self.assertEqual(timing.expected_decoder(dict(codec_name=codec,pix_fmt=pix)),expected)
        log='rpv: image-quality=linear-float\nrpv: video decoder=software (H.264 hardware supports only 8-bit 4:2:0)\n'
        with self.assertRaises(AssertionError):timing.validate_log(log,dict(subtitle_kind='subrip'),None,'Vulkan')
        mixed=log+'rpv: video decoder=Vulkan\n'
        with self.assertRaises(AssertionError):timing.validate_log(mixed,dict(subtitle_kind='subrip'),None,'software')

    def test_waiting_failed_incomplete_or_wrong_candidate_captures_never_admit_timing(self):
        original=self.fixture()
        for target,key,value in [(0,'state','WAITING'),(0,'child_pid',10),(0,'candidate','old'),(1,'state','FAILED'),(1,'candidate','old'),(1,'cases',[]),(1,'compatibility',[])]:
            rows=copy.deepcopy(original);rows[target][key]=value
            with self.subTest(target=target,key=key),self.assertRaises(AssertionError):timing.completed_captures(*rows)
        self.assertTrue(timing.completed_captures(*original))

    def test_only_owned_player_dispatch_gets_quality_and_sample_limit(self):
        command=['hypr-isolado','run','phase3','--','env','candidate-player','movie','--log-timing',Path('/proof/timing.csv')]
        manifest=dict(binary='candidate-player')
        result=timing.quality_command(command,manifest,dict(limit=60))
        self.assertIn('--image-quality',result)
        self.assertEqual(result[-2:],['--duration',str(60+timing.STARTUP_ALLOWANCE)])
        self.assertIn('RPV_GPU_PROFILE=/proof/gpu.csv',result)
        self.assertEqual(command[-1],Path('/proof/timing.csv'))
        other=['hypr-isolado','logs','phase3']
        self.assertEqual(timing.quality_command(other,manifest,dict(limit=None)),other)
        full=timing.quality_command(command,manifest,dict(limit=None))
        self.assertNotIn('--duration',full)
        self.assertNotIn('--hdr',full,'timing is the confirmed SDR quality preset')

    def test_real_episode_dispatch_uses_a_path_object_for_the_player(self):
        command=['hypr-isolado','run','phase3','--','env',Path('/candidate/rpv'),'movie','--log-timing',Path('/proof/timing.csv')]
        result=timing.quality_command(command,dict(binary='/candidate/rpv'),dict(limit=60))
        self.assertIn('--image-quality',result)

    def test_legacy_psnr_gate_rejects_nonfinite_and_subthreshold_values(self):
        for value in (float('nan'),float('inf'),44.999):
            rows=self.fixture();rows[1]['compatibility'][0]['psnr_db']=value
            with self.subTest(value=value),self.assertRaises(AssertionError):timing.completed_captures(*rows)

    def test_sample_and_full_catalog_must_describe_the_same_two_sources(self):
        rows=[]
        for name,source,limit in [('h264-sample','h264',60),('hevc4k-sample','hevc4k',60),('h264-full','h264',None),('hevc4k-full','hevc4k',None)]:
            rows.append(dict(name=name,source=source,limit=limit,path='/'+source,sha256=('a' if source=='h264' else 'b')*64,fingerprint=[1,1],fps='24000/1001',audio=1,subtitle=2,subtitle_kind='ass' if source=='h264' else 'subrip',duration=1400,video_duration=1399))
        self.assertEqual(timing.validate_catalog(rows),rows)
        rows[-1]['subtitle']=3
        with self.assertRaises(AssertionError):timing.validate_catalog(rows)

    def test_capture_admission_rechecks_service_and_requires_every_real_artifact(self):
        import json,tempfile
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);folder=root/'attempt-capture';folder.mkdir();(folder/'shots').mkdir()
            state,result,capture,_=self.fixture();state['folder']=str(folder);capture['player']='player'
            path=root/'manifest.json';path.write_text(json.dumps(capture))
            manifest=dict(capture_manifest=str(path),capture_sha256=timing.captures.sha(path),binary='player',sha256='candidate')
            (root/'state.json').write_text(json.dumps(state));(folder/'result.json').write_text(json.dumps(result))
            for row in capture['cases']:
                for renderer in ('rpv','mpv'):
                    (folder/'shots'/(row['id']+'-'+renderer+'.png')).write_bytes(b'image evidence')
                    (folder/(row['id']+'-'+renderer+'.log')).write_bytes(b'log evidence')
            inactive='ActiveState=inactive\nMainPID=0\nResult=success\nInvocationID=\n'
            with patch.object(timing.captures,'OUT',root),patch.object(timing.captures,'require_capture') as prior,patch.object(timing,'status',return_value=inactive):
                self.assertTrue(timing.capture_snapshot(manifest,owns_isolate=True)['visual_review_pending'])
                prior.assert_called_once_with(capture,owns_isolate=True)
                with patch.object(timing,'status',side_effect=[inactive,inactive.replace('inactive','active')]):
                    with self.assertRaises(timing.episode.GpuUnavailable):timing.capture_snapshot(manifest)
                (folder/'shots'/'0-rpv.png').unlink()
                with self.assertRaises(timing.episode.GpuUnavailable):timing.capture_snapshot(manifest)

    def test_actual_run_refuses_a_shared_shell_or_unrelated_service_before_gpu(self):
        from unittest.mock import patch
        with patch.object(timing,'capture_snapshot') as capture:
            with self.assertRaisesRegex(AssertionError,'private systemd attempt service'):timing.run_item({}, {},Path('/unused'))
            capture.assert_not_called()

    def test_gpu_profile_rejects_corrupt_flags_and_stage_totals(self):
        import tempfile
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'gpu.csv'
            header='seq,new_frame,upload_ns,yuv_ns,source_copy_ns,scale_ns,overlay_ns,present_copy_ns,total_ns\n'
            valid=''.join(f'{i},1,1,2,3,4,5,6,21\n' for i in range(1,4))
            path.write_text(header+valid)
            self.assertEqual(timing.gpu_summary(path)['milliseconds']['total_ns']['median'],.000021)
            for bad in (valid.replace(',1,1,2',',9,1,2'),valid.replace(',21\n',',22\n')):
                path.write_text(header+bad)
                with self.assertRaises(AssertionError):timing.gpu_summary(path)

    def test_unit_command_refuses_the_audio_helpers_foreign_service_prefix(self):
        bad='rpv-native-audio-attempt-123-'+'a'*12
        with self.assertRaises(AssertionError):timing.attempt_command(dict(name='h264-full',duration=1400),bad,Path('/result'))

    def test_generated_service_command_and_cleanup_share_the_exact_phase7_unit(self):
        from unittest.mock import Mock,patch
        child=Mock();child.poll.return_value=0;child.returncode=0
        with patch.object(timing.subprocess,'Popen',return_value=child) as start,patch.object(timing.subprocess,'run') as stop:
            self.assertEqual(timing.run_attempt(dict(name='h264-full',duration=1400),Path('/result')),0)
        command=start.call_args.args[0];unit=next(word.split('=',1)[1] for word in command if word.startswith('--unit='))
        self.assertRegex(unit,r'^rpv-phase7-timing-attempt-[0-9]+-[0-9a-f]{12}$')
        self.assertEqual(stop.call_args.args[0],['systemctl','--user','stop',unit])
        self.assertIn('BindsTo=rpv-phase7-timing-wait.service',command)
        self.assertIn('Nice=0',command);child.wait.assert_called_once_with(timeout=30)

    def test_signal_during_unit_registration_always_stops_the_owned_child(self):
        import os,signal
        from unittest.mock import Mock,patch
        child=Mock();child.poll.return_value=0;child.returncode=0
        def start(*args,**kwargs):os.kill(os.getpid(),signal.SIGTERM);return child
        with patch.object(timing.subprocess,'Popen',side_effect=start),patch.object(timing.subprocess,'run') as stop:
            with self.assertRaises(KeyboardInterrupt):timing.run_attempt(dict(name='h264-full',duration=1400),Path('/result'))
            stop.assert_called_once();child.wait.assert_called_once_with(timeout=30)

    def test_display_change_after_a_passing_checker_is_interrupted_not_failed(self):
        import contextlib,json,os,tempfile
        from unittest.mock import Mock,patch
        with tempfile.TemporaryDirectory() as temporary,contextlib.ExitStack() as stack:
            root=Path(temporary);media=root/'media';media.write_bytes(b'video');stat=media.stat()
            item=dict(name='h264-sample',path=str(media),fingerprint=[stat.st_size,stat.st_mtime_ns],duration=1400,limit=60)
            manifest=dict(files={});(root/'candidate').mkdir();(root/'candidate/manifest.json').write_text(json.dumps(manifest));result=root/'result.json';folder=root/'run';folder.mkdir()
            stack.enter_context(patch.object(timing,'OUT',root))
            original_read=Path.read_text
            def read(path,*args,**kwargs):
                if str(path)=='/proc/self/cgroup':return '0::/test/rpv-phase7-timing-attempt-123-'+('a'*12)+'.service\n'
                return original_read(path,*args,**kwargs)
            stack.enter_context(patch.object(Path,'read_text',new=read))
            stack.enter_context(patch.dict(os.environ,RPV_PHASE7_TIMING_GUARDED='1'))
            stack.enter_context(patch.object(timing,'capture_snapshot',side_effect=[{}, {},timing.episode.GpuUnavailable('display dark')]))
            stack.enter_context(patch.object(timing,'verify_source',return_value=dict(video=dict(codec_name='h264',pix_fmt='yuv420p'))))
            stack.enter_context(patch.object(timing,'gpu_summary',return_value={}))
            for name in ('OUT','START_ISOLATE','run','require_gpu_available','validate_subtitles','validate_coverage'):
                stack.enter_context(patch.object(timing.episode,name,getattr(timing.episode,name)))
            stack.enter_context(patch.object(timing.episode,'validate_subtitles_original',create=True))
            stack.enter_context(patch.object(timing.episode,'verify_candidate'))
            def passed():result.write_text(json.dumps(dict(state='PASSED',checker_exit=0,folder=str(folder))))
            stack.enter_context(patch.object(timing.episode,'main',side_effect=passed))
            self.assertEqual(timing.run_item(manifest,item,result),75)
            self.assertEqual(json.loads(result.read_text())['state'],'INTERRUPTED')

    def test_playback_readiness_never_runs_the_full_capture_snapshot(self):
        import contextlib,json,os,tempfile
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary,contextlib.ExitStack() as stack:
            root=Path(temporary);media=root/'media';media.write_bytes(b'video');stat=media.stat()
            item=dict(name='h264-sample',path=str(media),fingerprint=[stat.st_size,stat.st_mtime_ns],duration=1400,limit=60)
            manifest=dict(files={});(root/'candidate').mkdir();(root/'candidate/manifest.json').write_text(json.dumps(manifest))
            stack.enter_context(patch.object(timing,'OUT',root))
            original_read=Path.read_text
            def read(path,*args,**kwargs):
                if str(path)=='/proc/self/cgroup':return '0::/test/rpv-phase7-timing-attempt-123-'+('a'*12)+'.service\n'
                return original_read(path,*args,**kwargs)
            stack.enter_context(patch.object(Path,'read_text',new=read))
            stack.enter_context(patch.dict(os.environ,RPV_PHASE7_TIMING_GUARDED='1'))
            snapshot=stack.enter_context(patch.object(timing,'capture_snapshot',return_value={}))
            stack.enter_context(patch.object(timing,'verify_source',return_value=dict(video=dict(codec_name='h264',pix_fmt='yuv420p'))))
            for name in ('OUT','START_ISOLATE','run','validate_subtitles','validate_coverage'):
                stack.enter_context(patch.object(timing.episode,name,getattr(timing.episode,name)))
            ready=stack.enter_context(patch.object(timing.episode,'require_gpu_available'))
            stack.enter_context(patch.object(timing.episode,'validate_subtitles_original',create=True))
            stack.enter_context(patch.object(timing.episode,'verify_candidate'))
            def playback():
                for _ in range(5):timing.episode.require_gpu_available(owns_isolate=True)
                raise timing.episode.GpuUnavailable('stop after sampling')
            stack.enter_context(patch.object(timing.episode,'main',side_effect=playback))
            self.assertEqual(timing.run_item(manifest,item,root/'result.json'),75)
            self.assertEqual(snapshot.call_count,2)
            self.assertEqual(ready.call_count,5)

    def test_timing_guard_records_real_session_windows_as_advisory(self):
        import contextlib,json,os,tempfile,types
        from unittest.mock import patch
        calls={}
        guard=types.SimpleNamespace(new_activity_watch=None,activity=types.SimpleNamespace())
        def run_guard(command):
            calls['factory']=guard.new_activity_watch;calls['command']=command;return 0
        guard.run_guard=run_guard
        with tempfile.TemporaryDirectory() as temporary,contextlib.ExitStack() as stack:
            root=Path(temporary);media=root/'media';media.write_bytes(b'video');stat=media.stat()
            item=dict(name='h264-sample',path=str(media),fingerprint=[stat.st_size,stat.st_mtime_ns],duration=1400,limit=60)
            manifest=dict(files={});(root/'candidate').mkdir();(root/'candidate/manifest.json').write_text(json.dumps(manifest))
            result=root/'h264-sample-abc.json'
            stack.enter_context(patch.object(timing,'OUT',root))
            original_read=Path.read_text
            def read(path,*args,**kwargs):
                if str(path)=='/proc/self/cgroup':return '0::/test/rpv-phase7-timing-attempt-123-'+('a'*12)+'.service\n'
                return original_read(path,*args,**kwargs)
            stack.enter_context(patch.object(Path,'read_text',new=read))
            stack.enter_context(patch.dict(os.environ,{}))
            os.environ.pop('RPV_PHASE7_TIMING_GUARDED',None)
            stack.enter_context(patch.object(timing,'capture_snapshot',return_value={}))
            stack.enter_context(patch.object(timing,'load',return_value=guard))
            self.assertEqual(timing.run_item(manifest,item,result),0)
        self.assertEqual(calls['factory'].func,timing.captures.AdvisoryActivity)
        self.assertEqual(calls['factory'].keywords['output'],timing.activity_sidecar(result))

    def test_passed_timing_entry_carries_the_advisory_window_record(self):
        import json,tempfile
        with tempfile.TemporaryDirectory() as temporary:
            result=Path(temporary)/'h264-sample-abc.json';sidecar=timing.activity_sidecar(result)
            self.assertEqual(timing.activity_summary(result),dict(real_session_activity=str(sidecar),real_session_windows=None))
            sidecar.write_text(json.dumps(dict(policy=timing.captures.ACTIVITY_POLICY,events=[{},{}],errors=[])))
            self.assertEqual(timing.activity_summary(result),dict(real_session_activity=str(sidecar),real_session_windows=2))

    def test_unit_stop_error_still_reaps_its_registration_process(self):
        import subprocess
        from unittest.mock import Mock,patch
        child=Mock();child.poll.return_value=0;child.returncode=0
        with patch.object(timing.subprocess,'Popen',return_value=child),patch.object(timing.subprocess,'run',side_effect=subprocess.TimeoutExpired('systemctl',30)):
            with self.assertRaises(subprocess.TimeoutExpired):timing.run_attempt(dict(name='h264-full',duration=1400),Path('/result'))
        child.wait.assert_called_once_with(timeout=30)

    def test_hevc_labels_cannot_reuse_the_h264_source(self):
        rows=[]
        for name,source,limit in [('h264-sample','h264',60),('hevc4k-sample','hevc4k',60),('h264-full','h264',None),('hevc4k-full','hevc4k',None)]:
            rows.append(dict(name=name,source=source,limit=limit,path='/same-h264',sha256='a'*64,fingerprint=[1,1],fps='24000/1001',audio=1,subtitle=2,subtitle_kind='ass',duration=1400,video_duration=1399))
        with self.assertRaises(AssertionError):timing.validate_catalog(rows)

    def test_real_probe_checks_codec_resolution_fps_duration_and_selected_tracks(self):
        item=dict(source='hevc4k',audio=1,subtitle=2,subtitle_kind='subrip',fps='24000/1001',duration=6173.888)
        probe=dict(streams=[dict(index=0,codec_type='video',codec_name='hevc',width=3840,height=2160,r_frame_rate='24000/1001'),dict(index=1,codec_type='audio'),dict(index=2,codec_type='subtitle',codec_name='subrip')],format=dict(duration='6173.888'))
        self.assertEqual(timing.validate_probe(probe,item)['duration'],6173.888)
        for field,value in [('codec_name','h264'),('width',1920),('height',1080),('r_frame_rate','24/1')]:
            bad=copy.deepcopy(probe);bad['streams'][0][field]=value
            with self.subTest(field=field),self.assertRaises(AssertionError):timing.validate_probe(bad,item)
        bad=copy.deepcopy(probe);bad['format']['duration']='nan'
        with self.assertRaises(AssertionError):timing.validate_probe(bad,item)
        bad=copy.deepcopy(probe);bad['streams'][2]['codec_name']='ass'
        with self.assertRaises(AssertionError):timing.validate_probe(bad,item)

    def test_gpu_summary_separates_new_frames_from_cheap_repeated_presentations(self):
        import tempfile
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'gpu.csv'
            path.write_text('seq,new_frame,upload_ns,yuv_ns,source_copy_ns,scale_ns,overlay_ns,present_copy_ns,total_ns\n1,1,0,3000000,0,0,0,0,3000000\n2,0,0,100000,0,0,0,0,100000\n3,0,0,100000,0,0,0,0,100000\n')
            result=timing.gpu_summary(path)
            self.assertEqual(result['milliseconds']['total_ns']['median'],.1)
            self.assertEqual(result['by_frame_kind']['fresh']['milliseconds']['total_ns']['median'],3)
            self.assertEqual(result['by_frame_kind']['repeat']['rows'],2)

class LightweightTimingWaitTests(unittest.TestCase):
    def test_blocked_wait_does_not_rehash_candidate_before_sleeping(self):
        import json, tempfile, types
        from unittest.mock import patch
        class Window:
            def update(self, *args): return False
        modules = types.SimpleNamespace(ReadyWindow=Window)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary); (root/'candidate').mkdir()
            manifest = {'sha256': 'candidate', 'files': {}}
            (root/'candidate/manifest.json').write_text(json.dumps(manifest))
            with patch.object(timing,'OUT',root), patch.object(timing,'load',return_value=modules), \
                 patch.object(timing,'verify_admission') as verify, \
                 patch.object(timing,'capture_snapshot',side_effect=timing.episode.GpuUnavailable('prior proof pending')), \
                 patch.object(timing.time,'sleep',side_effect=[None]*19+[KeyboardInterrupt]):
                with self.assertRaises(KeyboardInterrupt):
                    timing.wait_main(manifest,[{'name':'test'}])
                verify.assert_not_called()

    def test_active_capture_waiter_blocks_before_dependency_verification(self):
        import json, tempfile
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);capture=root/'capture.json'
            capture.write_text(json.dumps({'player':'player','player_sha256':'candidate'}))
            manifest=dict(capture_manifest=str(capture),capture_sha256=timing.captures.sha(capture),binary='player',sha256='candidate')
            with patch.object(timing,'status',return_value='ActiveState=active\nMainPID=123\nResult=success\n'), \
                 patch.object(timing.captures,'require_capture') as verify:
                with self.assertRaises(timing.episode.GpuUnavailable):timing.capture_snapshot(manifest)
                verify.assert_not_called()

    def test_pin_watch_detects_same_size_change_with_restored_mtime(self):
        import os, tempfile
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);(root/'candidate').mkdir()
            manifest=root/'candidate/manifest.json';manifest.write_text('{}')
            pin=root/'pin';pin.write_bytes(b'aaaa');before=pin.stat()
            with patch.object(timing,'OUT',root):watch=timing.PinWatch({'files':{str(pin):'hash'}})
            pin.write_bytes(b'bbbb');os.utime(pin,ns=(before.st_atime_ns,before.st_mtime_ns))
            with self.assertRaisesRegex(AssertionError,'pinned timing input changed'):watch.check()

    def test_lost_availability_during_final_hash_blocks_pmon_and_player(self):
        import json, tempfile, types
        from unittest.mock import patch
        class Window:
            def update(self,*args):return True
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);(root/'candidate').mkdir();manifest={'sha256':'candidate','files':{}}
            (root/'candidate/manifest.json').write_text(json.dumps(manifest))
            modules=types.SimpleNamespace(ReadyWindow=Window,monitored_attempt=lambda *args:None)
            with patch.object(timing,'OUT',root),patch.object(timing,'load',return_value=modules), \
                 patch.object(timing,'verify_admission') as verify, \
                 patch.object(timing,'capture_snapshot',side_effect=[{'service':'same'},timing.episode.GpuUnavailable('display changed'),KeyboardInterrupt]), \
                 patch.object(modules,'monitored_attempt') as launch,patch.object(timing.time,'sleep'):
                with self.assertRaises(KeyboardInterrupt):timing.wait_main(manifest,[{'name':'test'}])
                verify.assert_called_once_with(manifest)
                launch.assert_not_called()

    def test_capture_service_identity_change_restarts_qualification(self):
        import json, tempfile, types
        from unittest.mock import patch
        class Window:
            def __init__(self):self.calls=0
            def update(self,*args):
                self.calls+=1
                return self.calls>=3
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);(root/'candidate').mkdir();manifest={'sha256':'candidate','files':{}}
            (root/'candidate/manifest.json').write_text(json.dumps(manifest))
            modules=types.SimpleNamespace(ReadyWindow=Window,monitored_attempt=lambda *args:None)
            with patch.object(timing,'OUT',root),patch.object(timing,'load',return_value=modules), \
                 patch.object(timing,'verify_admission') as verify, \
                 patch.object(timing,'capture_snapshot',side_effect=[{'service':'first'},{'service':'first'},{'service':'second'}]), \
                 patch.object(modules,'monitored_attempt') as launch, \
                 patch.object(timing.time,'sleep',side_effect=[None,None,KeyboardInterrupt]):
                with self.assertRaises(KeyboardInterrupt):timing.wait_main(manifest,[{'name':'test'}])
                verify.assert_not_called();launch.assert_not_called()

    def test_light_wait_translates_the_real_foreign_probe_unavailable_class(self):
        import json,tempfile
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);folder=root/'attempt-capture';folder.mkdir();(folder/'shots').mkdir()
            state,result,capture,_=ImageTimingTests().fixture()
            state['folder']=str(folder);capture['player']='player'
            path=root/'manifest.json';path.write_text(json.dumps(capture))
            manifest=dict(capture_manifest=str(path),capture_sha256=timing.captures.sha(path),binary='player',sha256='candidate')
            (root/'state.json').write_text(json.dumps(state));(folder/'result.json').write_text(json.dumps(result))
            for row in capture['cases']:
                for renderer in ('rpv','mpv'):
                    (folder/'shots'/(row['id']+'-'+renderer+'.png')).write_bytes(b'image')
                    (folder/(row['id']+'-'+renderer+'.log')).write_bytes(b'log')
            with patch.object(timing.captures,'OUT',root), \
                 patch.object(timing,'status',return_value='ActiveState=inactive\nMainPID=0\nResult=success\nInvocationID=one\n'), \
                 patch.object(timing.episode,'require_gpu_available'), \
                 patch.object(timing.captures.audio.base,'require_no_probe',side_effect=timing.captures.audio.base.episode.GpuUnavailable('probe active')):
                with self.assertRaises(timing.episode.GpuUnavailable):
                    timing.capture_snapshot(manifest,verify_dependencies=False)
