import importlib.util
import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import subprocess

spec=importlib.util.spec_from_file_location('phase7',Path(__file__).with_name('phase7-reference.py'))
reference=importlib.util.module_from_spec(spec);spec.loader.exec_module(reference)

class CorpusContract(unittest.TestCase):
    def test_incomplete_or_relabelled_cases_cannot_pass_manifest(self):
        with tempfile.TemporaryDirectory() as name:
            directory=Path(name);rows=[]
            for case in reference.cases():
                raw=directory/(case['id']+'.yuv');raw.write_bytes(reference.samples(case))
                entry=dict(path=raw.name,sha256=reference.sha(raw))
                rows.append(dict(spec=case,raw=entry,wrapped=entry))
            data=dict(schema=1,preset=reference.PRESET,budget=reference.BUDGET,
                      versions={k:'pinned' for k in ('mpv','ffmpeg','libplacebo','compositor','driver')},
                      reference_status='CPU inputs verified; GPU captures and numeric effect references pending',cases=rows)
            reference.verify_manifest(data,directory)
            for mutation in ('missing-hdr','duplicate','changed-depth','missing-version'):
                bad=copy.deepcopy(data)
                if mutation=='missing-hdr':bad['cases']=[r for r in bad['cases'] if r['spec']['transfer']=='bt709']
                elif mutation=='duplicate':bad['cases'][-1]=bad['cases'][0]
                elif mutation=='changed-depth':bad['cases'][0]['spec']['depth']=12
                else:bad['versions'].pop('mpv')
                with self.assertRaises(AssertionError,msg=mutation):reference.verify_manifest(bad,directory)

class PatternGeometry(unittest.TestCase):
    def test_single_pixel_depth_and_endianness_are_literal(self):
        rows={row['id']:row for row in reference.cases()}
        self.assertEqual(len(rows),24)
        self.assertEqual(reference.samples(rows['single-8']),bytes([255,128,128]))
        self.assertEqual(reference.samples(rows['single-10']),bytes.fromhex('ff0300020002'))
        self.assertEqual(reference.samples(rows['single-12']),bytes.fromhex('ff0f00080008'))
        self.assertEqual(len(reference.samples(rows['bars-8'])),65*49+2*33*25)
        self.assertEqual(len(reference.samples(rows['bars-10'])),2*(65*49+2*33*25))

    def test_color_cases_have_non_neutral_chroma_at_each_depth_and_transfer(self):
        import struct
        for spec in reference.cases():
            if spec['id'].startswith('single-'):continue
            raw=reference.samples(spec)
            values=list(raw) if spec['depth']==8 else list(struct.unpack('<'+'H'*(len(raw)//2),raw))
            chroma=values[spec['width']*spec['height']:]
            midpoint=1<<(spec['depth']-1)
            self.assertGreater(len(set(chroma)),1,spec['id'])
            self.assertTrue(any(value!=midpoint for value in chroma),spec['id'])

    def test_every_depth_covers_patterns_sdr_and_both_hdr_transfers(self):
        for depth in (8,10,12):
            rows=[row for row in reference.cases() if row['depth']==depth]
            self.assertEqual({row['pattern'] for row in rows},set(reference.PATTERNS))
            self.assertEqual({row['transfer'] for row in rows},{'bt709','smpte2084','arib-std-b67'})
            self.assertEqual({row['matrix'] for row in rows},{'bt709','smpte170m','bt2020nc'})
            self.assertEqual({row['range'] for row in rows},{'tv','pc'})
            self.assertEqual({row['sampling'] for row in rows},{'420','422','444'})

class MatrixDiscrimination(unittest.TestCase):
    def test_each_colored_input_detects_a_wrong_matrix_in_real_ffmpeg(self):
        import subprocess
        matrices={'bt709':'bt709','smpte170m':'bt601','bt2020nc':'bt2020'}
        for spec in reference.cases():
            if spec['id'].startswith('single-'):continue
            source=reference.samples(spec)
            outputs=[]
            correct=matrices[spec['matrix']]
            for matrix in (correct,'bt2020' if correct=='bt709' else 'bt709'):
                command=['/usr/bin/ffmpeg','-v','error','-threads','1','-filter_threads','1',
                         '-f','rawvideo','-pixel_format',reference.pixel_format(spec),
                         '-video_size',f'{spec["width"]}x{spec["height"]}',
                         '-i','-','-frames:v','1','-vf',f'scale=in_range={spec["range"]}:in_color_matrix={matrix}:flags=neighbor',
                         '-threads','1','-pix_fmt','rgb24','-f','rawvideo','-']
                outputs.append(subprocess.run(command,input=source,capture_output=True,check=True,timeout=10).stdout)
            self.assertEqual(len(outputs[0]),spec['width']*spec['height']*3)
            difference=max(abs(a-b) for a,b in zip(*outputs))
            self.assertGreaterEqual(difference,2,spec['id'])

class RuntimeReferenceLock(unittest.TestCase):
    def test_updating_only_a_loaded_library_invalidates_the_reference(self):
        from unittest.mock import patch
        for executable in ('/usr/bin/mpv','/usr/bin/ffmpeg','/usr/bin/ffprobe','/usr/bin/Hyprland'):
            with self.subTest(executable=executable),tempfile.TemporaryDirectory() as name:
                directory=Path(name);library=directory/'lib-runtime.so'
                library.write_bytes(b'original runtime library')
                (directory/'manifest.json').write_text('{}')
                dependency=f'lib-runtime.so => {library} (0x1234)\n'
                def dependencies(*args):return dependency if args[-1]==executable else ''
                with patch.object(reference,'run',side_effect=dependencies):
                    reference.freeze_lock(directory)
                    reference.verify_lock(directory)
                    library.write_bytes(b'different runtime library')
                    with self.assertRaises(AssertionError):reference.verify_lock(directory)




class ComputeGuardContract(unittest.TestCase):
    def test_check_always_routes_through_exclusive_guard_and_preserves_failure(self):
        with patch.object(reference.sys,'argv',['phase7-reference.py','--check','croma-scale']), patch.object(reference.subprocess,'run',return_value=subprocess.CompletedProcess([],75)) as run:
            with self.assertRaises(SystemExit) as exit:reference.main()
            self.assertEqual(exit.exception.code,75)
            command=run.call_args.args[0]
            self.assertEqual(Path(command[1]).name,'phase7-offscreen-guard.py')
            self.assertIn('--',command)

if __name__=='__main__':unittest.main()
