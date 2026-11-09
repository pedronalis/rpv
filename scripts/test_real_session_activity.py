"""CPU-only IPC and immutable-outcome tests; no real desktop windows."""
import datetime
import importlib.util
import json
from pathlib import Path
import socket
import tempfile
import unittest
from unittest.mock import Mock,patch

spec=importlib.util.spec_from_file_location('activity',Path(__file__).with_name('real-session-activity.py'))
activity=importlib.util.module_from_spec(spec);spec.loader.exec_module(activity)
wait_spec=importlib.util.spec_from_file_location('activity_wait',Path(__file__).with_name('wait-phase3-episodes.py'))
wait=importlib.util.module_from_spec(wait_spec);wait_spec.loader.exec_module(wait)
seq_spec=importlib.util.spec_from_file_location('activity_sequence',Path(__file__).with_name('phase3-startup-sequence.py'))
sequence=importlib.util.module_from_spec(seq_spec);seq_spec.loader.exec_module(sequence)
guard_spec=importlib.util.spec_from_file_location('activity_guard',Path(__file__).with_name('phase3-screen-guard.py'))
guard=importlib.util.module_from_spec(guard_spec);guard_spec.loader.exec_module(guard)


class EventTests(unittest.TestCase):
    def setUp(self):
        self.folder=tempfile.TemporaryDirectory()
        self.reader,self.writer=socket.socketpair()
        self.watch=activity.Watch({'HYPRLAND_INSTANCE_SIGNATURE':'real'},connection=self.reader,
                                  clients=[dict(address='old',identity=dict(pid=10,start_ticks=20))],
                                  output=Path(self.folder.name)/'events.json')

    def tearDown(self):
        self.watch.close();self.writer.close();self.folder.cleanup()

    def test_idle_and_existing_clients_do_not_invalidate(self):
        self.writer.sendall(b'activewindow>>old,title\nwindowtitle>>old\n')
        self.watch.check()
        self.assertEqual(self.watch.events,[])

    def test_open_and_close_between_polls_still_invalidates_without_title(self):
        self.writer.sendall(b'openwindow>>new,1,any-app,private,title\nclosewindow>>new\n')
        with self.assertRaises(activity.NewClient):self.watch.check()
        self.assertEqual(self.watch.events[0]['window_class'],'any-app')
        self.assertNotIn('private',self.watch.output.read_text())
        self.assertEqual(self.watch.events[0]['session'],'real')

    def test_fragmented_event_and_new_window_in_existing_process(self):
        self.writer.sendall(b'openwindow>>old,1,existing-')
        self.watch.check()
        self.writer.sendall(b'process,title\n')
        with self.assertRaises(activity.NewClient):self.watch.check()

    def test_disconnect_fails_closed(self):
        self.writer.close()
        with self.assertRaises(activity.Unavailable):self.watch.check()

    def test_malformed_open_event_fails_closed(self):
        self.writer.sendall(b'openwindow>>missing-fields\n')
        with self.assertRaises(activity.Unavailable):self.watch.check()

    def test_queued_preproof_open_is_baseline_only(self):
        reader,writer=socket.socketpair()
        try:
            writer.sendall(b'openwindow>>old,1,old,title\n')
            watch=activity.Watch({'HYPRLAND_INSTANCE_SIGNATURE':'real'},connection=reader,clients=[],
                                 output=Path(self.folder.name)/'baseline.json')
            watch.check();self.assertEqual(watch.events,[]);watch.close()
        finally:reader.close();writer.close()

    def test_finish_drains_event_arriving_after_last_poll(self):
        self.watch.check()
        self.writer.sendall(b'openwindow>>late,1,any-app,title\n')
        self.assertTrue(self.watch.finish([]))
        self.assertEqual(len(self.watch.events),1)


class VerdictTests(unittest.TestCase):
    def setUp(self):
        self.temporary=tempfile.TemporaryDirectory();self.folder=Path(self.temporary.name)
        self.raw=self.folder/'outcome.json'
        self.outcome=dict(state='FAILED',checker_exit=1,folder=str(self.folder),started='2026-11-09T14:00:00-03:00')
        self.raw.write_text(json.dumps(self.outcome))
        (self.folder/'resources.jsonl').write_text(json.dumps(dict(time='2026-11-09T14:01:00-03:00',mono=160))+'\n')
        (self.folder/'timing.csv').write_text('seq,actual_ns\n1,105000000000\n2,200000000000\n')
        self.event=dict(kind='openwindow',session='real',time='2026-11-09T14:00:49-03:00',origin='real-compositor-ipc')
        self.receipt=dict(rule=activity.RULE,session='real',events=[self.event])

    def tearDown(self):self.temporary.cleanup()

    def review(self):
        before=self.raw.read_bytes()
        result=activity.review(self.raw,self.receipt,self.folder/'desktop-activity.json')
        self.assertEqual(before,self.raw.read_bytes())
        return result

    def test_general_observation_retries_failed_and_passed_without_editing_raw(self):
        self.assertEqual(self.review()['state'],'INTERRUPTED')
        self.assertEqual(wait.attempt_verdict(1,self.outcome),'retry')
        self.assertTrue(activity.retry_interruption(1,self.outcome))
        self.assertEqual(sequence.short_verdict(dict(state='STOPPED',exit_code=1,outcome=self.outcome),'candidate'),'pending')
        self.assertEqual(sequence.functional_verdict(1,self.outcome),'retry')
        self.outcome.update(state='PASSED',checker_exit=0);self.raw.write_text(json.dumps(self.outcome))
        self.review();self.assertEqual(wait.attempt_verdict(0,self.outcome),'retry')

    def test_plain_exit75_still_cannot_erase_raw_failure(self):
        self.assertEqual(wait.attempt_verdict(75,self.outcome),'failed')

    def test_guard_cleanup_failure_cannot_be_relabelled_as_environment_retry(self):
        reader,writer=socket.socketpair()
        watch=guard.activity.Watch({'HYPRLAND_INSTANCE_SIGNATURE':'real'},connection=reader,clients=[],output=self.folder/'watch.json')
        watch.events=[self.event]
        child=Mock();child.poll.return_value=1;child.returncode=1
        try:
            with patch.object(guard.proof,'require_gpu_available'), \
                 patch.object(guard.cpu,'desktop_player_active',return_value=False), \
                 patch.object(guard,'new_activity_watch',return_value=watch), \
                 patch.object(guard.subprocess,'Popen',return_value=child), \
                 patch.object(guard,'stop_child',side_effect=OSError('cleanup failed')):
                with self.assertRaisesRegex(OSError,'cleanup failed'):
                    guard._run_guard(['unused','--result',str(self.raw)])
            receipt=json.loads((self.folder/'desktop-activity.json').read_text())
            self.assertIn('cleanup failed',receipt['observation']['guard_error'])
            self.assertEqual(wait.attempt_verdict(1,self.outcome),'failed')
        finally:reader.close();writer.close()

    def test_overlap_never_excuses_cleanup_kernel_or_other_errors(self):
        for key in ('error','cleanup_error','final_kernel_error','postcheck_error'):
            with self.subTest(key=key):
                self.outcome[key]='safety failure';self.raw.write_text(json.dumps(self.outcome))
                self.review();self.assertEqual(wait.attempt_verdict(75,self.outcome),'failed')
                del self.outcome[key]
        self.outcome['state']='ERROR';self.raw.write_text(json.dumps(self.outcome))
        self.review();self.assertEqual(wait.attempt_verdict(75,self.outcome),'failed')

    def test_cleanup_event_after_last_presentation_cannot_erase_failure(self):
        # IPC is timestamped when drained. Even if opening might have preceded
        # the last present, a later read cannot prove it: keep FAILED.
        self.event['time']='2026-11-09T14:01:41-03:00'
        self.assertEqual(self.review()['state'],'UNCHANGED')
        self.assertEqual(wait.attempt_verdict(75,self.outcome),'failed')

    def test_preproof_event_and_nested_session_are_excluded(self):
        self.event['time']='2026-11-09T13:59:59-03:00'
        self.assertEqual(self.review()['state'],'UNCHANGED')
        self.event.update(time='2026-11-09T14:00:49-03:00',session='isolated')
        self.assertEqual(self.review()['state'],'UNCHANGED')

    def test_stale_receipt_does_not_apply_to_another_outcome(self):
        self.review();self.outcome['checker_exit']=2;self.raw.write_text(json.dumps(self.outcome))
        self.assertFalse(activity.interrupted(self.outcome))

    def test_modified_clock_or_csv_cannot_reinterpret_a_failure(self):
        for name in ('timing.csv','resources.jsonl'):
            with self.subTest(name=name):
                self.review()
                path=self.folder/name;before=path.read_bytes()
                path.write_bytes(before+b'\n')
                self.assertFalse(activity.interrupted(self.outcome))
                path.write_bytes(before)

    def test_missing_or_malformed_recording_does_not_erase_failure(self):
        (self.folder/'desktop-activity.json').write_text('{')
        self.assertFalse(activity.interrupted(self.outcome))
        (self.folder/'timing.csv').unlink()
        self.assertEqual(self.review()['state'],'UNCHANGED')

    def test_retrospective_client_start_requires_kernel_identity_and_journal(self):
        self.event.update(kind='client_start',origin='real-client-identity-and-journal')
        self.assertEqual(self.review()['state'],'UNCHANGED')
        identity=dict(pid=5,start_ticks=100,boot_id='boot')
        when=datetime.datetime.fromisoformat(self.event['time']).timestamp()
        snapshot=self.folder/'clients.json';journal=self.folder/'journal.json'
        snapshot.write_text(json.dumps(dict(session='real',clients=[dict(address='a',identity=identity)])))
        journal.write_text(json.dumps([dict(MESSAGE='Started app-any-5.scope.',__REALTIME_TIMESTAMP=str(round(when*1e6)))]))
        self.event.update(identity=identity,address='a',boot_time_epoch=when-2,clock_ticks_per_second=100,
                          journal_evidence=dict(path=str(journal),sha256=activity.sha(journal)),
                          snapshot_evidence=dict(path=str(snapshot),sha256=activity.sha(snapshot)))
        self.assertEqual(self.review()['state'],'INTERRUPTED')
        # Same PID, different kernel start: never inherit another process's launch.
        self.event['identity']=dict(identity,start_ticks=101)
        self.assertEqual(self.review()['state'],'UNCHANGED')

    def test_presentation_end_uses_actual_clock_anchor_not_source_pts(self):
        start,end=activity.presentation_window(self.outcome)
        self.assertEqual(start.isoformat(),'2026-11-09T14:00:00-03:00')
        self.assertEqual(end.isoformat(),'2026-11-09T14:01:40-03:00')


if __name__=='__main__':unittest.main()
