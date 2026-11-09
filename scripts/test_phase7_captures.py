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
        state=dict(state='PASSED',candidate='audio',passed=[dict(episode=row['name'],folder='/'+row['name']) for row in catalog])
        results={row['folder']+'/outcome.json':dict(state='PASSED',checker_exit=0,candidate=dict(sha256='audio'),
            episode=next(item for item in catalog if item['name']==row['episode']),baseline=False,folder=row['folder']) for row in state['passed']}
        return state,catalog,results

    def test_captures_require_every_audio_integral_with_the_pinned_candidate(self):
        original=self.audio()
        def check(data):
            state,catalog,results=data
            captures.completed_audio(state,'audio',catalog,lambda p:results[str(p)])
        check(original)
        for field,value in [('state','WAITING'),('passed',[]),('candidate','old'),('child_pid',10)]:
            bad=copy.deepcopy(original);bad[0][field]=value
            with self.assertRaises(AssertionError):check(bad)
        for field,value in [('state','FAILED'),('checker_exit',1),('baseline',True),('candidate',dict(sha256='old')),('folder','/old')]:
            bad=copy.deepcopy(original);bad[2]['/aac/outcome.json'][field]=value
            with self.assertRaises(AssertionError):check(bad)
        bad=copy.deepcopy(original);bad[0]['passed'][-1]=bad[0]['passed'][0]
        with self.assertRaises(AssertionError):check(bad)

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
