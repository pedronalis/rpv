import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('hdr_isolated', Path(__file__).with_name('phase7-hdr-isolated.py'))
hdr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hdr)


def proof_fixture(folder):
    rows = [dict(name='WAYLAND-1', width=2560, height=1440, currentFormat='XRGB8888', colorManagementPreset='srgb')]
    for name in ('before', 'after-normal', 'after-kill'):
        (folder / f'monitors-{name}.json').write_text(json.dumps(rows))
    for name in ('normal', 'forced'):
        (folder / f'{name}.log').write_text('rpv: image-quality=linear-float\n')
    output = dict(connected=True,color_management=True,outputs=[dict(id=1, primaries=1, transfer=13, peak_nits=80,ready=True)])
    for name,pid in [('normal',10),('forced',11)]:
        (folder/f'{name}-identity.json').write_text(json.dumps(dict(pid=pid,start_ticks=100)))
        (folder/f'{name}-exit.json').write_text(json.dumps(dict(pid=pid,start_ticks=100,exit_code=0 if name=='normal' else 137)))
        (folder/f'{name}.csv').write_text('seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns\n'+''.join(f'{i},{i*40000},{i*1000},{i*1000},1000,0\n' for i in range(1,5)))
    (folder/'forced-kill.json').write_text(json.dumps(dict(pid=11,start_ticks=100,signal=9)))
    for name in ('before', 'after-normal', 'after-kill'):
        (folder / f'output-{name}.json').write_text(json.dumps(output))

class IsolatedHdrTests(unittest.TestCase):
    def test_scope_has_clear_error_and_service_accepts_only_its_own_process_tree(self):
        with self.assertRaisesRegex(RuntimeError, 'private systemd .service'):
            hdr.owned_service_group('0::/user.slice/terminal.scope\n')
        group = hdr.owned_service_group('0::/user.slice/rpv-phase7-hdr-smoke-'+('a'*32)+'.service\n')
        with self.assertRaisesRegex(RuntimeError,'private systemd .service'):
            hdr.owned_service_group('0::/user.slice/terminal.service\n')
        self.assertTrue(hdr.same_group('0::' + group + '\n', group))
        self.assertTrue(hdr.same_group('0::' + group + '/child\n', group))
        self.assertFalse(hdr.same_group('0::' + group + '-other\n', group))
        self.assertFalse(hdr.same_group('0::/other.service\n', group))

    def test_color_change_and_missing_color_evidence_cannot_pass_restoration(self):
        rows = [dict(name='WAYLAND-1', width=2560, height=1440, currentFormat='XRGB8888', colorManagementPreset='srgb')]
        with tempfile.TemporaryDirectory() as temporary:
            folder = Path(temporary)
            for name in ('before', 'after-normal', 'after-kill'):
                (folder / f'monitors-{name}.json').write_text(json.dumps(rows))
            for name in ('normal', 'forced'):
                (folder / f'{name}.log').write_text('rpv: image-quality=linear-float\n')
            output = dict(connected=True,color_management=True,outputs=[dict(id=1, primaries=1, transfer=13, peak_nits=80,ready=True)])
            for name,pid in [('normal',10),('forced',11)]:
                (folder/f'{name}-identity.json').write_text(json.dumps(dict(pid=pid,start_ticks=100)))
                (folder/f'{name}-exit.json').write_text(json.dumps(dict(pid=pid,start_ticks=100,exit_code=0 if name=='normal' else 137)))
                (folder/f'{name}.csv').write_text('seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns\n'+''.join(f'{i},{i*40000},{i*1000},{i*1000},1000,0\n' for i in range(1,5)))
            (folder/'forced-kill.json').write_text(json.dumps(dict(pid=11,start_ticks=100,signal=9)))
            for name in ('before', 'after-normal', 'after-kill'):
                (folder / f'output-{name}.json').write_text(json.dumps(output))
            self.assertEqual(hdr.check_result(folder)['state'], 'WSI_SDR_FALLBACK_ONLY')
            absent=dict(connected=True,color_management=False,outputs=[])
            for name in ('before','after-normal','after-kill'):(folder/f'output-{name}.json').write_text(json.dumps(absent))
            missing=hdr.check_result(folder);self.assertEqual(missing['state'],'WSI_PROTOCOL_UNAVAILABLE');self.assertFalse(missing['output_configuration_restored'])
            for name in ('before','after-normal','after-kill'):(folder/f'output-{name}.json').write_text(json.dumps(output))

            (folder / 'normal.log').write_text('image-quality=linear-float\nHDR surface_active=1\n')
            with self.assertRaises(AssertionError):
                hdr.check_result(folder)
            (folder / 'normal.log').write_text('image-quality=linear-float\n'+('HDR surface_active=1\nHDR surface_active=0 restored=1\n'*2))
            (folder/'forced.log').write_text('image-quality=linear-float\nHDR surface_active=1\n')
            self.assertEqual(hdr.check_result(folder)['state'], 'WSI_HDR_REVIEW_REQUIRED')
            original=json.loads((folder/'normal-exit.json').read_text())
            (folder/'normal-exit.json').write_text(json.dumps(dict(original,exit_code=1)))
            with self.subTest(reason='bad-exit'),self.assertRaises(AssertionError):hdr.check_result(folder)
            (folder/'normal-exit.json').write_text(json.dumps(original))
            (folder/'output-before.json').write_text(json.dumps(dict(connected=False,color_management=False,outputs=[])))
            with self.subTest(reason='disconnected-query'),self.assertRaises(AssertionError):hdr.check_result(folder)
            (folder/'output-before.json').write_text(json.dumps(output))
            rows[0]['currentFormat'] = 'XRGB2101010'
            (folder / 'monitors-after-kill.json').write_text(json.dumps(rows))
            with self.assertRaises(AssertionError):
                hdr.check_result(folder)

    def test_missing_output_format_is_not_restoration_evidence(self):
        with self.assertRaisesRegex(AssertionError, 'incomplete'):
            hdr.monitor_state([dict(name='WAYLAND-1', width=2560,height=1440)])

    def test_candidate_hash_is_required_before_gpu_admission(self):
        import hashlib
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'candidate';path.write_bytes(b'pinned')
            manifest=dict(player=str(path),probe=str(path),media=str(path),files={str(path):hashlib.sha256(b'pinned').hexdigest()})
            from unittest.mock import patch
            helper=Path(temporary)/'guard';helper.write_bytes(b'guard')
            with patch.object(hdr,'executed_helpers',return_value={str(helper)}):
                with self.assertRaisesRegex(AssertionError,'not pinned'):hdr.verify(manifest)
                manifest['files'][str(helper)]=hashlib.sha256(b'guard').hexdigest()
                hdr.verify(manifest)
                path.write_bytes(b'changed')
                with self.assertRaises(AssertionError):hdr.verify(manifest)
                path.write_bytes(b'pinned');helper.write_bytes(b'changed guard')
                with self.assertRaises(AssertionError):hdr.verify(manifest)

    def test_foreign_isolate_discovered_at_start_is_never_cleaned_up(self):
        import os
        import subprocess
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);marker=folder/'foreign-was-killed';library=folder/'fake-library.sh'
            library.write_text('_hi_load() { HI=/tmp/foreign; return 0; }\nhi_down() { : > "$RPV_TEST_FOREIGN_MARKER"; }\n')
            result=subprocess.run(['bash','-c',hdr.SCRIPT,'test',str(library),str(folder),'player','probe','media','root'],env=dict(os.environ,RPV_TEST_FOREIGN_MARKER=str(marker)),capture_output=True)
            self.assertEqual(result.returncode,75,result.stderr)
            self.assertFalse(marker.exists(),'the foreign instance was cleaned up')

    def test_final_cleanup_or_kernel_failure_overrides_a_passing_receipt(self):
        from unittest.mock import Mock,patch
        for failure in ('cleanup','kernel'):
            with self.subTest(failure=failure),tempfile.TemporaryDirectory() as temporary:
                folder=Path(temporary)/'proof';child=Mock();child.poll.return_value=0;child.returncode=0;watch=Mock()
                if failure=='kernel':watch.check.side_effect=OSError('final journal unavailable')
                with patch.object(hdr,'verify'),patch.object(hdr,'owned_service_group',return_value='/ours.service'),patch.object(hdr.guard,'KernelWatch',return_value=watch),patch.object(hdr.guard,'require_available'),patch.object(hdr.subprocess,'Popen',return_value=child),patch.object(hdr,'check_result',return_value=dict(state='WSI_SDR_FALLBACK_ONLY',output_configuration_restored=True)),patch.object(hdr.process,'stop_child',side_effect=OSError('cleanup failed') if failure=='cleanup' else None),patch.object(hdr.guard,'latch_fault') as latch:
                    with self.assertRaises(OSError):hdr.run(dict(player='player',probe='probe',media='media',files={'player':'hash'}),folder)
                    result=json.loads((folder/'result.json').read_text())
                    self.assertEqual(result['state'],'FAILED')
                    self.assertFalse(result.get('output_configuration_restored',False))
                    self.assertIn('cleanup_error' if failure=='cleanup' else 'kernel_error',result)
                    latch.assert_called()
                watch.check.assert_called()

    def test_cancellation_during_child_registration_still_reaps_the_owned_child(self):
        import os,signal
        from unittest.mock import Mock,patch
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary)/'proof';child=Mock();child.poll.return_value=None;watch=Mock()
            def popen(*args,**kwargs):os.kill(os.getpid(),signal.SIGTERM);return child
            with patch.object(hdr,'verify'),patch.object(hdr,'owned_service_group',return_value='/ours.service'),patch.object(hdr.guard,'KernelWatch',return_value=watch),patch.object(hdr.guard,'require_available'),patch.object(hdr.subprocess,'Popen',side_effect=popen),patch.object(hdr.process,'stop_child') as stop:
                self.assertEqual(hdr.run(dict(player='player',probe='probe',media='media',files={'player':'hash'}),folder),143)
                stop.assert_called_once_with(child);watch.check.assert_called_once()
                self.assertEqual(json.loads((folder/'result.json').read_text())['state'],'INTERRUPTED')

    def test_isolate_library_can_count_zero_xids_without_errexit_aborting_startup(self):
        import os,subprocess
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);marker=folder/'startup-reached';library=folder/'library.sh'
            library.write_text('_hi_load() { return 1; }\n_hi_xids() { printf 0; return 1; }\nhi_up() { HI=/tmp/owned; HI_XID0=$(_hi_xids); : > "$RPV_TEST_STARTUP_MARKER"; }\nhi_down() { :; }\n')
            prefix=hdr.SCRIPT.split('PLAYER_WRAPPER=',1)[0]+'\nexit 0\n'
            result=subprocess.run(['bash','-c',prefix,'test',str(library),str(folder),'player','probe','media','root'],env=dict(os.environ,RPV_TEST_STARTUP_MARKER=str(marker)),capture_output=True)
            self.assertEqual(result.returncode,0,result.stderr);self.assertTrue(marker.exists())

    def test_owned_instance_requires_the_exact_private_cgroup(self):
        with tempfile.TemporaryDirectory(prefix='hypr-isolado-', dir='/tmp') as temporary:
            runtime = Path(temporary)
            (runtime / 'state.env').write_text('HI=unused\n')
            (runtime / 'host.pid').write_text('123')
            current = runtime / 'current'
            current.symlink_to(runtime)
            proc = runtime / 'proc'
            (proc / '123').mkdir(parents=True)
            path = proc / '123/cgroup'
            path.write_text('0::/ours.service\n')
            self.assertTrue(hdr.own_isolate('/ours.service', current, proc))
            path.write_text('0::/foreign.service\n')
            self.assertFalse(hdr.own_isolate('/ours.service', current, proc))
            path.unlink()
            self.assertFalse(hdr.own_isolate('/ours.service', current, proc))

    def test_sigkill_may_truncate_only_the_last_unterminated_csv_record(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);proof_fixture(folder)
            forced=folder/'forced.csv';normal=folder/'normal.csv'
            complete=forced.read_text()
            forced.write_text(complete+'149,')
            result=hdr.check_result(folder)
            self.assertEqual(result['state'],'WSI_SDR_FALLBACK_ONLY')
            self.assertEqual(result['discarded_csv_tail_records'],dict(normal=0,forced=1))
            self.assertEqual(result['presentations']['forced'],4)
            for name,text in [('normal',complete+'149,'),('forced',complete+'149,\n'),('forced',complete.replace('2,80000,','2,,')+'149,'),('forced',complete+'invalid,')]:
                with self.subTest(name=name,text=text[-20:]):
                    forced.write_text(complete);normal.write_text(complete)
                    (folder/f'{name}.csv').write_text(text)
                    with self.assertRaises(AssertionError):hdr.check_result(folder)

    def test_fullscreen_receipt_must_match_geometry_and_a_later_presented_frame(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);proof_fixture(folder)
            # The old driver captured before the second configure took effect.
            for index,name in enumerate(('initial','windowed','fullscreen-again'),1):
                row=dict(class_name='rpv',fullscreen=2 if index==1 else 0,size=[2560,1440] if index==1 else [2518,1398],after_seq=index-1,frame_seq=index,observed_ns=index*1000-1,checked_ns=index*1000+1,clock="CLOCK_MONOTONIC")
                (folder/f'window-{name}.json').write_text(json.dumps(row))
            with self.assertRaises(AssertionError):hdr.check_result(folder)
            path=folder/'window-fullscreen-again.json';row=json.loads(path.read_text())
            row.update(fullscreen=2,size=[2560,1440]);path.write_text(json.dumps(row))
            self.assertTrue(hdr.check_result(folder)['fullscreen_transitions_verified'])
            row['observed_ns']=3001;path.write_text(json.dumps(row))
            with self.assertRaises(AssertionError):hdr.check_result(folder)
            row['observed_ns']=2999
            row['after_seq']=row['frame_seq'];path.write_text(json.dumps(row))
            with self.assertRaises(AssertionError):hdr.check_result(folder)

    def test_buffer_flush_of_old_frames_is_not_a_post_configure_presentation(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary)
            (folder/'clients-current.json').write_text(json.dumps([dict(**{'class':'rpv'},fullscreen=2,size=[2560,1440])]))
            csv=folder/'normal.csv'
            csv.write_text('seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns\n10,40000,0,5000,1000,0\n')
            code=hdr.SCRIPT.split("WINDOW_WAIT_CODE=$(cat <<'WINDOW'\n",1)[1].split('\nWINDOW\n',1)[0]
            def poll():
                with patch('sys.argv',['proof',str(folder),'initial','2']),patch('time.monotonic_ns',return_value=12000):
                    try:exec(code,{})
                    except SystemExit as error:return error.code
                return 0
            self.assertEqual(poll(),1)
            with csv.open('a') as file:file.write('20,80000,0,6000,1000,0\n')
            self.assertEqual(poll(),1,'late CSV flush must not pass the observation barrier')
            with csv.open('a') as file:file.write('21,120000,0,12001,1000,0\n')
            with patch('time.monotonic_ns',return_value=12002):
                with patch('sys.argv',['proof',str(folder),'initial','2']):exec(code,{})
            self.assertEqual(json.loads((folder/'window-initial.json').read_text())['frame_seq'],21)
