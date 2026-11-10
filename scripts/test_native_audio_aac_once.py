import importlib.util
import json
from pathlib import Path
import tempfile
import types
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('aac_once',Path(__file__).with_name('native-audio-aac-once.py'))
once=importlib.util.module_from_spec(spec);spec.loader.exec_module(once)


def write_run(folder,holds,hz=168.0):
    """holds: refreshes per source frame at 24 fps (expected 7)."""
    rows=['seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns'];seq=0;period=int(1e9/hz)
    for frame,count in enumerate(holds):
        for _ in range(count):
            seq+=1;rows.append(f'{seq},{frame*41667},0,{10**12+seq*period},{period},0')
    (folder/'timing.csv').write_text('\n'.join(rows)+'\n')
    (folder/'resources.jsonl').write_text(''.join(json.dumps(dict(time=f'2026-11-10T10:00:{s:02d}-03:00',mono=1000.0+s,
        loadavg=f'{s}.00 1.00 1.00 5/600 {100+s}',cpu_pressure='some avg10=0'))+'\n' for s in range(40)))


class AacOnceTests(unittest.TestCase):
    def test_stalls_are_located_with_wall_time_and_surrounding_load(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);holds=[7]*100;holds[50]=10;holds[80]=4
            write_run(folder,holds)
            system=folder/'system.jsonl'
            system.write_text(json.dumps(dict(mono=1000.0+3,loadavg='9 9 9 9/700 1',processes=700,new_processes=150,new_by_name=[['chrome',90]]))+'\n')
            found=once.stalls(folder,168.0,system)
            self.assertEqual([row['source_pts_us'] for row in found],[50*41667,80*41667])
            self.assertEqual([row['refreshes'] for row in found],[10,4])
            first=found[0]
            self.assertTrue(first['wall_time'].startswith('2026-11-10T10:00:0'))
            self.assertTrue(first['resources']);self.assertIn('loadavg',first['resources'][0])
            self.assertEqual(first['system'][0]['new_processes'],150)

    def test_a_skipped_source_frame_is_a_stall_even_when_the_hold_fits_the_gap(self):
        # Real AAC failure shape: hold 9 then a 55 ms jump; 9 fits 55 ms but one source frame was skipped.
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);write_run(folder,[7]*40)
            lines=(folder/'timing.csv').read_text().splitlines()
            header,rows=lines[0],[line.split(',') for line in lines[1:]]
            for row in rows:
                if int(row[1])>=20*41667:row[1]=str(int(row[1])+13333)
            (folder/'timing.csv').write_text('\n'.join([header]+[','.join(r) for r in rows])+'\n')
            found=once.stalls(folder,168.0,None)
            self.assertEqual([(r['kind'],r['source_pts_us']) for r in found],[('irregular_source_step',19*41667)])

    def test_clean_cadence_has_no_stalls_and_eof_or_startup_holds_are_ignored(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder=Path(temporary);holds=[30]+[7]*60+[40]
            write_run(folder,holds)
            self.assertEqual(once.stalls(folder,168.0,None),[])

    def run_wait(self,verdicts):
        calls=[]
        with tempfile.TemporaryDirectory() as temporary:
            out=Path(temporary);(out/'candidate').mkdir()
            manifest=dict(sha256='audio',source='src',files={})
            (out/'candidate/manifest.json').write_text(json.dumps(manifest))
            item=dict(name='aac',duration=1400)
            class Window:
                since=0
                def update(self,*args):return True
            def attempt(item_,result,pmon):
                calls.append(result);verdict=verdicts[len(calls)-1]
                folder=out/f'run{len(calls)}';folder.mkdir()
                state={'passed':'PASSED','failed':'FAILED','retry':'INTERRUPTED'}[verdict]
                result.write_text(json.dumps(dict(state=state,checker_exit=1 if verdict=='failed' else 0,folder=str(folder),
                    candidate=dict(sha256='audio'),episode=item,baseline=False,measured_hz=168.0)))
                return 0 if verdict=='passed' else (1 if verdict=='failed' else 75)
            proof=types.SimpleNamespace(require_audio_gpu=lambda manifest:dict(state='SUBTITLE_PROOFS_FINISHED'),
                episode=types.SimpleNamespace(GpuUnavailable=RuntimeError,save=lambda p,v:Path(p).write_text(json.dumps(v))),
                validate_catalog=lambda items:items)
            (out/'media.json').write_text(json.dumps([item]))
            wait=types.SimpleNamespace(ReadyWindow=Window,attempt_verdict=lambda code,outcome:{0:'passed',1:'failed',75:'retry'}[code])
            with patch.object(once,'OUT',out),patch.object(once,'monitored',side_effect=attempt), \
                 patch.object(once,'stalls',return_value=[]),patch.object(once.time,'sleep'):
                try:once.wait_once(proof,wait,max_interruptions=2)
                except RuntimeError as error:calls.append(error)
            state=json.loads((out/'wait-state.json').read_text())
            if 'result' in state:state['result_data']=json.loads(Path(state['result']).read_text())
            return calls,state

    def test_failure_stops_after_one_attempt(self):
        calls,state=self.run_wait(['failed'])
        self.assertEqual(len(calls),2);self.assertIsInstance(calls[-1],RuntimeError)
        self.assertEqual(state['state'],'FAILED');self.assertEqual(state['passed'],[])
        self.assertIn('stall_attribution',state['result_data'])

    def test_pass_records_only_the_aac_receipt(self):
        calls,state=self.run_wait(['passed'])
        self.assertEqual(len(calls),1);self.assertEqual(state['state'],'AAC_PASSED')
        self.assertEqual([row['episode'] for row in state['passed']],['aac'])
        self.assertIsNone(state.get('child_pid'))

    def test_environment_interruptions_retry_but_are_capped(self):
        calls,state=self.run_wait(['retry','passed'])
        self.assertEqual(state['state'],'AAC_PASSED');self.assertEqual(len(calls),2)
        calls,state=self.run_wait(['retry','retry','retry'])
        self.assertEqual(state['state'],'GAVE_UP');self.assertIsInstance(calls[-1],RuntimeError)

    def test_attempt_unit_binds_to_the_single_shot_waiter_and_reenters_this_script(self):
        command=once.attempt_command(dict(name='aac',duration=1400),'rpv-native-audio-attempt-1-abcdefabcdef',Path('/r.json'))
        self.assertIn('BindsTo='+once.UNIT,command);self.assertNotIn('BindsTo=rpv-native-audio-wait.service',command)
        self.assertEqual(command[-5:-2],[str(Path(once.__file__).resolve()),'--run','aac'])

    def test_installed_attempt_command_does_not_recurse_into_itself(self):
        with patch.object(once.native_wait,'attempt_command',once.attempt_command):
            command=once.attempt_command(dict(name='aac',duration=1400),'rpv-native-audio-attempt-1-abcdefabcdef',Path('/r.json'))
        self.assertEqual(command[-5:-2],[str(Path(once.__file__).resolve()),'--run','aac'])

    def test_attempt_guard_gets_the_advisory_window_watch(self):
        guard=types.SimpleNamespace(activity=types.SimpleNamespace(),new_activity_watch=None)
        base=types.SimpleNamespace(load=lambda name,file:guard if file=='phase3-screen-guard.py' else 'other')
        once.advisory_loader(base,Path('/x/aac-1-result.json'))
        self.assertIs(base.load('g','phase3-screen-guard.py'),guard)
        self.assertEqual(guard.new_activity_watch.keywords['output'],Path('/x/aac-1-result-'+once.captures.ACTIVITY_FILE))
        self.assertEqual(base.load('n','other.py'),'other')


if __name__=='__main__':unittest.main()
