import importlib.util
import json
import re
from pathlib import Path
import tempfile
import subprocess
import unittest
from unittest import mock
import zipfile

spec = importlib.util.spec_from_file_location('lab', Path(__file__).with_name('phase9-lab.py'))
lab = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lab)

DARK = [dict(name='DP-3', dpmsStatus=False), dict(name='HDMI-A-4', disabled=True)]


def write_checkpoint(experiment, iteration, torn=None, judge=False):
    """A complete checkpoint, or one whose `torn` part is cut in half (a write interrupted by SIGKILL).
    `judge` adds the net_d file of a GAN run; torn='net_d' cuts that one."""
    header = json.dumps({'w': {'dtype': 'F32', 'shape': [4], 'data_offsets': [0, 16]}}).encode()
    safetensors = len(header).to_bytes(8, 'little') + header + bytes(16)
    if judge:
        path = experiment / 'models/resume_models' / f'net_d_{iteration}.safetensors'
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(safetensors[: len(safetensors) // 2] if torn == 'net_d' else safetensors)
    for folder, name, body in (('models', f'net_g_ema_{iteration}.safetensors', safetensors),
                               ('models/resume_models', f'net_g_{iteration}.safetensors', safetensors),
                               ('training_states', f'{iteration}.state', None)):
        path = experiment / folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if body is None:
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr('state/data.pkl', bytes(range(256)) * 40)
        else:
            path.write_bytes(body)
        if torn == folder:
            path.write_bytes(path.read_bytes()[: path.stat().st_size // 2])


class FakeLock:
    def __init__(self):
        self.closed = False

    def close(self):
        self.closed = True

    def fileno(self):
        return -1


def offscreen_watch(env):
    """The real KernelWatch; its journal is the fake one patched in by Base."""
    return lab.offscreen.KernelWatch()


class FakeTrainer:
    """Writes a checkpoint every `every` ticks; on SIGINT writes one more and exits 0 unless it ignores it."""

    def __init__(self, env, experiment):
        self.env, self.experiment = env, experiment
        self.code = None
        self.interrupted = False
        self.killed = False
        self.cleaned = False
        self.iteration = max([i for i in lab.saved_iterations(experiment)] or [0])
        self.ticks = 0

    def poll(self):
        if self.code is None:
            self.ticks += 1
            if self.env.die_after and self.ticks >= self.env.die_after:
                write_checkpoint(self.experiment, self.iteration + 1000, torn='training_states')
                self.code = -9
            elif self.ticks % self.env.every == 0:
                self.iteration += 1000
                write_checkpoint(self.experiment, self.iteration)
                if self.iteration >= self.env.total:
                    self.code = 0
        return self.code

    def interrupt(self):
        self.interrupted = True
        if not self.env.ignore_interrupt:
            self.iteration += 1000
            write_checkpoint(self.experiment, self.iteration)
            self.code = 0

    def kill(self):
        self.killed = True
        self.code = -9

    def cleanup(self):
        self.cleaned = True
        if self.env.scope_stuck:
            raise RuntimeError('trainer scope still populated')
        if self.code is None:
            self.kill()


class FakeTeacher(FakeTrainer):
    """teacher.py: exits `teacher_code` by itself after `teacher_ticks` polls in all (it resumes where the previous
    run stopped); on SIGINT ends the batch and exits 75."""

    def poll(self):
        if self.code is None:
            self.env.teacher_ticks -= 1
            if self.env.teacher_ticks <= 0:
                self.code = self.env.teacher_code
        return self.code

    def interrupt(self):
        self.interrupted = True
        self.code = 75


class FakeEnv:
    def __init__(self, experiment, total=3000):
        self.experiment, self.total = experiment, total
        self.monitors_value = DARK
        self.player = False
        self.timing = False
        self.isolated = False
        self.latches = []
        self.pause = False
        self.lock_free = True
        self.xid = False
        self.latched_by_watch = False
        self.die_after = 0
        self.every = 3
        self.ignore_interrupt = False
        self.clock = 0.0
        self.signals = []
        self.scope_stuck = False
        self.raises = None       # exception raised by the next player_active() call
        self.latch_paths = []
        self.hooks = []          # callables run on every sleep: hook(clock)
        self.locks, self.trainers = [], []
        self.teacher_ticks, self.teacher_code, self.teacher_arguments = 10, 0, []

    def monitors(self):
        if isinstance(self.monitors_value, Exception):
            raise self.monitors_value
        return self.monitors_value

    def isolated_busy(self):
        return self.isolated

    def player_active(self):
        if self.raises:
            raise self.raises
        return self.player

    def cancelled(self):
        return self.signals

    def timing_pending(self):
        return self.timing

    def latched(self):
        return self.latches + [p for p in self.latch_paths if p.exists()]

    def paused(self):
        return self.pause

    def acquire_lock(self):
        if not self.lock_free:
            return None
        self.locks.append(FakeLock())
        return self.locks[-1]

    def kernel_watch(self):
        return offscreen_watch(self)

    def now(self):
        return self.clock

    def sleep(self, seconds):
        self.clock += seconds
        for hook in self.hooks:
            hook(self)

    def start_trainer(self, config, lock, log):
        self.trainers.append(FakeTrainer(self, self.experiment))
        return self.trainers[-1]

    def start_teacher(self, arguments, lock, log):
        self.teacher_arguments.append(arguments)
        self.trainers.append(FakeTeacher(self, self.experiment))
        return self.trainers[-1]


XID = 'NVRM: Xid (PCI:0000:01:00): 79, pid=1, GPU has fallen off the bus.'


class Base(unittest.TestCase):
    """Every path the guard writes is a temporary one: nothing here touches lab/nn/trainer or target/phase9."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.runs = root / 'runs'
        self.runs.mkdir()
        (root / 'C.yml').write_text('name: rpv-C\nmanual_seed: 1024\ntotal_iter: 3000\nsave_checkpoint_freq: 1000\n')
        self.experiment = self.runs / 'rpv-C'
        self.env = FakeEnv(self.experiment)
        self.env.latch_paths = [root / 'main/target/GPU-XID-STOP', root / 'hypr/run/XID-ALERT']
        self.rows = [dict(MESSAGE='boot', __CURSOR='c1')]
        self.journal_error = None
        # ensure_links only checks the real trainer checkout, which the fakes replace.
        for target, value in ((lab, dict(RUNS=self.runs, OUT=root / 'out', PAUSE=root / 'PAUSE',
                                         config_path=lambda model: root / 'C.yml', ensure_links=lambda: None)),
                              (lab.offscreen, dict(LOCK=root / 'hypr/.gpu.lock', ROOT=root / 'main',
                                                   journal_records=self.journal))):
            for name, new in value.items():
                patcher = mock.patch.object(target, name, new)
                patcher.start()
                self.addCleanup(patcher.stop)
        self.assertNotIn('lab/nn/trainer', str(lab.RUNS.parent.parent))
        self.assertTrue(str(lab.OUT).startswith(self.tmp.name))

    def journal(self, cursor=None):
        if self.journal_error:
            raise self.journal_error
        return self.rows[int(cursor[1:]) if cursor else 0:]

    def chunk(self, **kwargs):
        return lab.run_chunk(self.env, self.runs / 'rpv-C.chunk.yml', self.experiment, self.env.total,
                             Path(self.tmp.name) / 'log', **kwargs)


class Admission(Base):
    def test_admits_only_when_both_displays_are_dark(self):
        self.assertIsNone(lab.unavailable(self.env))
        for lit in ([dict(name='DP-3', dpmsStatus=True), DARK[1]], [DARK[0], dict(name='HDMI-A-4', dpmsStatus=True)],
                    [DARK[0]], [], [{}, {}], DARK + [dict(name='extra', dpmsStatus=False)]):
            self.env.monitors_value = lit
            self.assertEqual(lab.unavailable(self.env), 'a display is lit', lit)
        self.env.monitors_value = OSError('no hyprctl')
        self.assertEqual(lab.unavailable(self.env), 'displays unobservable')

    def test_each_condition_blocks(self):
        for attribute, reason in (('player', 'the player is running'), ('timing', 'a timing proof is pending'),
                                  ('isolated', 'the isolated Hyprland is busy'), ('pause', 'pause requested')):
            env = FakeEnv(self.experiment)
            setattr(env, attribute, True)
            self.assertEqual(lab.unavailable(env), reason)

    def test_a_latch_is_a_fault_not_a_yield(self):
        self.env.latches = ['target/GPU-XID-STOP']
        with self.assertRaises(lab.GpuFault):
            lab.unavailable(self.env)
        self.assertEqual(lab.train('C', self.env), lab.EXIT_FAULT)

    def test_no_trainer_and_no_lock_when_not_admitted(self):
        self.env.monitors_value = [dict(name='DP-3', dpmsStatus=True), DARK[1]]
        self.assertEqual(self.chunk(), ('yield', 'a display is lit'))
        self.assertEqual((self.env.trainers, self.env.locks), ([], []))

    def test_busy_gpu_lock_yields(self):
        self.env.lock_free = False
        self.assertEqual(self.chunk()[0], 'yield')
        self.assertEqual(self.env.trainers, [])



class MainCheckout(unittest.TestCase):
    def test_guards_resolve_the_main_checkout_through_git(self):
        self.assertEqual(lab.phase3.ROOT, lab.MAIN)
        self.assertEqual(lab.offscreen.ROOT, lab.MAIN)
        self.assertEqual(lab.cpu_guard.ROOT, lab.MAIN)
        self.assertTrue((lab.MAIN / '.git').exists())
        self.assertEqual(lab.PAUSE, lab.MAIN / 'target/phase9/lab/PAUSE')


class Yielding(Base):
    def yield_when(self, attribute, value=True, at=6.0):
        def hook(env):
            if env.clock >= at:
                setattr(env, attribute, value)
        self.env.hooks.append(hook)

    def test_yield_mid_chunk_on_each_condition_stops_on_a_checkpoint_and_frees_the_lock(self):
        cases = (('player', True, 'the player is running'), ('timing', True, 'a timing proof is pending'),
                 ('isolated', True, 'the isolated Hyprland is busy'), ('pause', True, 'pause requested'),
                 ('monitors_value', [dict(name='DP-3', dpmsStatus=True), DARK[1]], 'a display is lit'))
        for attribute, value, reason in cases:
            with self.subTest(reason):
                self.setUp()
                self.yield_when(attribute, value)
                self.assertEqual(self.chunk(), ('yield', reason))
                trainer = self.env.trainers[0]
                self.assertTrue(trainer.interrupted and not trainer.killed)
                self.assertTrue(self.env.locks[0].closed)
                last = max(lab.saved_iterations(self.experiment))
                self.assertTrue(lab.checkpoint_ok(self.experiment, last))
                self.assertLessEqual(self.env.clock, 6.0 + lab.POLL_SECONDS * 2)

    def test_exit_75_through_train(self):
        self.yield_when('player')
        self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)

    def test_trainer_that_ignores_the_interrupt_is_killed_after_the_grace(self):
        self.env.ignore_interrupt = True
        self.env.total = 10 ** 9
        self.yield_when('pause')
        self.assertEqual(self.chunk()[0], 'yield')
        self.assertTrue(self.env.trainers[0].killed)
        self.assertGreaterEqual(self.env.clock, 6.0 + lab.STOP_GRACE - 1)
        self.assertTrue(self.env.locks[0].closed)

    def test_resume_continues_from_the_last_checkpoint(self):
        self.yield_when('pause')
        self.chunk()
        first = max(lab.saved_iterations(self.experiment))
        self.env.pause, self.env.hooks, self.env.clock = False, [], 0.0
        self.assertEqual(self.chunk()[0], 'done')
        self.assertEqual(self.env.trainers[1].iteration, self.env.total)
        self.assertGreater(self.env.total, first)
        self.assertEqual(lab.prepare_resume(self.experiment), self.env.total)


class Chunks(Base):
    def test_chunk_boundary_at_fifteen_minutes_then_readmitted(self):
        self.env.total, self.env.every = 10 ** 9, 100
        state, detail = self.chunk()
        self.assertEqual(state, 'chunk')
        self.assertGreaterEqual(self.env.clock, lab.CHUNK_SECONDS)
        self.assertLess(self.env.clock, lab.CHUNK_SECONDS + 2 * lab.POLL_SECONDS)
        self.assertTrue(self.env.trainers[0].interrupted)
        self.assertTrue(lab.checkpoint_ok(self.experiment, max(lab.saved_iterations(self.experiment))))
        self.assertTrue(self.env.locks[0].closed)

    def test_train_runs_chunk_after_chunk_until_done(self):
        self.env.total, self.env.every = 3000, 100
        original = lab.run_chunk
        calls = []

        def short(env, config, experiment, total, log, chunk_seconds=lab.CHUNK_SECONDS):
            calls.append(chunk_seconds)
            return original(env, config, experiment, total, log, chunk_seconds=10)

        with mock.patch.object(lab, 'run_chunk', short):
            self.assertEqual(lab.train('C', self.env), 0)
        self.assertGreaterEqual(len(calls), 2)
        self.assertEqual(len(self.env.locks), len(calls))
        self.assertTrue(all(lock.closed for lock in self.env.locks))
        self.assertEqual(json.loads((lab.OUT / 'C-last.json').read_text())['state'], 'done')


class Faults(Base):
    def test_new_xid_goes_through_the_real_watch_and_latches(self):
        def hook(env):
            if env.clock >= 6 and len(self.rows) == 1:
                self.rows.append(dict(MESSAGE=XID, __CURSOR='c2'))
        self.env.hooks.append(hook)
        with self.assertRaises(lab.GpuFault):
            self.chunk()
        trainer = self.env.trainers[0]
        self.assertTrue(trainer.killed and trainer.cleaned)
        self.assertTrue(self.env.locks[0].closed)
        for latch in self.env.latch_paths:                  # written by the real latch_fault
            self.assertIn('Xid', latch.read_text())
        with self.assertRaises(lab.GpuFault):               # and every later call refuses, it is not a yield
            lab.unavailable(self.env)
        self.assertEqual(lab.train('C', self.env), lab.EXIT_FAULT)
        self.assertEqual(json.loads((lab.OUT / 'C-last.json').read_text())['state'], 'fault')

    def test_an_xid_the_owner_released_stays_released_and_a_later_one_latches(self):
        ack = lab.offscreen.LOCK.parent / 'xid-acknowledged'
        ack.parent.mkdir(parents=True, exist_ok=True)
        ack.write_text('100 released by the owner\n')
        self.rows.append(dict(MESSAGE=XID, __CURSOR='c2', __REALTIME_TIMESTAMP='100'))
        offscreen_watch(self.env)
        self.assertFalse(any(latch.exists() for latch in self.env.latch_paths))
        for later in (dict(__REALTIME_TIMESTAMP='101'), {}):            # newer, or with no time at all
            self.rows[2:] = [dict(MESSAGE=XID, __CURSOR='c3', **later)]
            for latch in self.env.latch_paths:
                latch.unlink(missing_ok=True)
            with self.assertRaises(lab.offscreen.GpuFault):
                offscreen_watch(self.env)
            self.assertTrue(all(latch.exists() for latch in self.env.latch_paths))
        for unreadable in ('not a number\n', f'{10**18}\n'):            # garbled, or after now: nothing is released
            ack.write_text(unreadable)
            self.rows[2:] = []
            for latch in self.env.latch_paths:
                latch.unlink(missing_ok=True)
            with self.assertRaises(lab.offscreen.GpuFault):
                offscreen_watch(self.env)

    def test_a_crash_is_reported_not_swallowed(self):
        self.env.die_after = 2
        with self.assertRaises(lab.TrainerFailed):
            self.chunk()
        self.assertTrue(self.env.locks[0].closed)


class Containment(Base):
    """The trainer never outlives the guard: signal, a failing check, a stuck kill, a scope that will not empty."""

    def test_each_signal_stops_on_a_checkpoint_and_exits_75(self):
        for number in (signal_number('SIGINT'), signal_number('SIGTERM'), signal_number('SIGHUP')):
            with self.subTest(number):
                self.setUp()
                self.env.hooks.append(lambda env, n=number: env.clock >= 6 and not env.signals and env.signals.append(n))
                self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)
                trainer = self.env.trainers[0]
                self.assertTrue(trainer.interrupted and trainer.cleaned)
                self.assertTrue(self.env.locks[0].closed)
                self.assertTrue(lab.checkpoint_ok(self.experiment, max(lab.saved_iterations(self.experiment))))
                state = json.loads((lab.OUT / 'C-last.json').read_text())
                self.assertEqual((state['state'], number in (2, 15, 1)), ('yield', True))
                self.assertIn('signal', state['detail'])

    def test_signal_before_the_trainer_starts_never_starts_it(self):
        self.env.signals.append(15)
        self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)
        self.assertEqual(self.env.trainers, [])

    def test_a_check_that_raises_stops_the_trainer_and_exits_75(self):
        for error in (KeyError('pid'), ValueError('bad json'), subprocess.TimeoutExpired('journalctl', 2),
                      RuntimeError('kernel journal unavailable')):
            with self.subTest(error):
                self.setUp()
                self.env.hooks.append(lambda env, e=error: env.clock >= 6 and setattr(env, 'raises', e))
                self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)
                self.assertTrue(self.env.trainers[0].interrupted and self.env.trainers[0].cleaned)
                self.assertTrue(self.env.locks[0].closed)
                state = json.loads((lab.OUT / 'C-last.json').read_text())
                self.assertIn(type(error).__name__, state['detail'])

    def test_an_unreadable_journal_before_the_start_is_a_yield_and_starts_nothing(self):
        for error in (subprocess.TimeoutExpired('journalctl', 2), subprocess.CalledProcessError(1, 'journalctl')):
            with self.subTest(error):
                self.setUp()
                self.journal_error = error
                self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)
                self.assertEqual(self.env.trainers, [])
                self.assertTrue(self.env.locks and all(lock.closed for lock in self.env.locks))
                state = json.loads((lab.OUT / 'C-last.json').read_text())
                self.assertEqual(state['state'], 'yield')
                self.assertIn(type(error).__name__, state['detail'])

    def test_an_unreadable_journal_after_the_trainer_ends_is_a_yield_and_the_next_call_finds_it_done(self):
        def journal(cursor=None):
            if any(t.code is not None for t in self.env.trainers):
                raise subprocess.TimeoutExpired('journalctl', 2)
            return self.journal(cursor)
        with mock.patch.object(lab.offscreen, 'journal_records', journal):
            self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)
        self.assertEqual((len(self.env.trainers), self.env.trainers[0].code), (1, 0))
        self.assertTrue(all(lock.closed for lock in self.env.locks))
        self.assertEqual(lab.train('C', self.env), 0)
        self.assertEqual(len(self.env.trainers), 1)

    def test_a_failing_journal_is_a_stop_too(self):
        self.env.hooks.append(lambda env: env.clock >= 6 and setattr(self, 'journal_error', OSError('journalctl')))
        self.assertEqual(lab.train('C', self.env), lab.EXIT_YIELD)
        self.assertTrue(self.env.trainers[0].cleaned and self.env.locks[0].closed)

    def test_scope_that_will_not_empty_is_reported_and_state_written(self):
        self.env.scope_stuck = True
        self.env.hooks.append(lambda env: env.clock >= 6 and env.signals.append(15))
        self.assertEqual(lab.train('C', self.env), 1)
        self.assertTrue(self.env.locks[0].closed)
        state = json.loads((lab.OUT / 'C-last.json').read_text())
        self.assertEqual(state['state'], 'error')
        self.assertIn('scope', state['detail'])

    def trainer_with(self, child, populated):
        trainer = lab.Trainer.__new__(lab.Trainer)
        trainer.unit, trainer.child = 'rpv-test.scope', child
        return trainer

    def test_kill_that_times_out_still_kills_the_child(self):
        child = mock.Mock()
        child.wait.side_effect = [subprocess.TimeoutExpired('x', 5), 0]
        trainer = self.trainer_with(child, None)
        with mock.patch.object(lab.subprocess, 'run', side_effect=subprocess.TimeoutExpired('systemctl', 5)):
            trainer.kill()                                   # neither the hung systemctl nor a slow wait raises
        child.kill.assert_called()

    def test_cleanup_waits_for_the_scope_to_empty_and_fails_when_it_does_not(self):
        trainer = self.trainer_with(mock.Mock(), None)
        answers = iter([True, True, False])
        with mock.patch.object(lab.subprocess, 'run'), \
                mock.patch.object(lab.offscreen, 'scope_populated', lambda unit: next(answers)):
            trainer.cleanup()
        with mock.patch.object(lab.subprocess, 'run'), mock.patch.object(lab.time, 'sleep'), \
                mock.patch.object(lab.offscreen, 'scope_populated', lambda unit: True), \
                mock.patch.object(lab.time, 'monotonic', side_effect=[0, 1, 99, 100, 101]):
            with self.assertRaises(RuntimeError):
                trainer.cleanup()

    def test_scope_properties_and_parent_death(self):
        source = (Path(__file__).with_name('phase9-lab.py')).read_text()
        self.assertIn('RuntimeMaxSec={int(CHUNK_SECONDS + 60)}', source)
        self.assertIn('preexec_fn=die_with_parent', source)

    def test_every_chunk_gets_its_own_seed(self):
        write_checkpoint(self.experiment, 1000)
        write_checkpoint(self.experiment, 2000)
        config = lab.chunk_config(Path(self.tmp.name) / 'C.yml')
        self.assertIn('manual_seed: 3024', config.read_text())
        self.assertEqual(config.parent, self.runs)
        write_checkpoint(self.experiment, 3000)
        self.assertIn('manual_seed: 4024', lab.chunk_config(Path(self.tmp.name) / 'C.yml').read_text())


def signal_number(name):
    import signal
    return int(getattr(signal, name))


class Checkpoints(Base):
    def test_death_in_the_middle_of_a_checkpoint_falls_back_to_the_previous_one(self):
        write_checkpoint(self.experiment, 1000)
        write_checkpoint(self.experiment, 2000, torn='training_states')
        self.assertFalse(lab.checkpoint_ok(self.experiment, 2000))
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        self.assertEqual(lab.saved_iterations(self.experiment), [1000])
        self.assertFalse((self.experiment / 'models/net_g_ema_2000.safetensors').exists())
        self.assertTrue((self.experiment / 'quarantine').is_dir())          # moved aside, never deleted
        self.assertEqual(len(list((self.experiment / 'quarantine').iterdir())), 3)

    def test_every_part_of_the_triple_is_checked(self):
        for torn in ('models', 'models/resume_models', 'training_states'):
            with self.subTest(torn):
                self.setUp()
                write_checkpoint(self.experiment, 1000)
                write_checkpoint(self.experiment, 2000, torn=torn)
                self.assertEqual(lab.prepare_resume(self.experiment), 1000)

    def test_model_written_but_state_missing(self):
        write_checkpoint(self.experiment, 1000)
        write_checkpoint(self.experiment, 2000)
        (self.experiment / 'training_states/2000.state').unlink()
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        self.assertFalse((self.experiment / 'models/resume_models/net_g_2000.safetensors').exists())

    def test_kill_during_the_chunk_then_next_chunk_resumes_from_the_valid_one(self):
        write_checkpoint(self.experiment, 1000)
        self.env.die_after = 2
        with self.assertRaises(lab.TrainerFailed):
            self.chunk()
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        self.env.die_after = 0
        self.assertEqual(self.chunk()[0], 'done')

    def test_fresh_start_and_validators(self):
        self.assertEqual(lab.prepare_resume(self.experiment), 0)
        path = Path(self.tmp.name) / 'x'
        path.write_bytes(b'')
        self.assertFalse(lab.valid_safetensors(path) or lab.valid_state(path))
        path.write_bytes((10 ** 9).to_bytes(8, 'little'))
        self.assertFalse(lab.valid_safetensors(path))

    def test_prune_keeps_the_last_three_and_every_ten_thousandth(self):
        for i in range(1000, 14000, 1000):
            write_checkpoint(self.experiment, i)
        lab.prune(self.experiment)
        self.assertEqual(lab.saved_iterations(self.experiment), [10000, 11000, 12000, 13000])

    def test_the_judge_goes_to_quarantine_with_the_rest_of_a_torn_checkpoint(self):
        write_checkpoint(self.experiment, 1000, judge=True)
        write_checkpoint(self.experiment, 2000, torn='training_states', judge=True)
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        resume = self.experiment / 'models/resume_models'
        self.assertFalse((resume / 'net_d_2000.safetensors').exists())
        self.assertTrue((resume / 'net_d_1000.safetensors').exists())     # the complete one stays for the resume
        self.assertEqual(sorted(p.name for p in (self.experiment / 'quarantine').iterdir()),
                         ['models-net_g_ema_2000.safetensors', 'resume_models-net_d_2000.safetensors',
                          'resume_models-net_g_2000.safetensors', 'training_states-2000.state'])

    def test_a_torn_judge_makes_the_checkpoint_incomplete(self):
        write_checkpoint(self.experiment, 1000, judge=True)
        write_checkpoint(self.experiment, 2000, torn='net_d', judge=True)
        self.assertTrue(lab.checkpoint_ok(self.experiment, 1000))
        self.assertFalse(lab.checkpoint_ok(self.experiment, 2000))
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        self.assertEqual(lab.saved_iterations(self.experiment), [1000])
        self.assertEqual(len(list((self.experiment / 'quarantine').iterdir())), 4)

    def test_a_judge_file_alone_is_still_a_saved_iteration(self):
        write_checkpoint(self.experiment, 1000, judge=True)
        stray = self.experiment / 'models/resume_models/net_d_2000.safetensors'
        stray.write_bytes((self.experiment / 'models/resume_models/net_d_1000.safetensors').read_bytes())
        self.assertEqual(lab.saved_iterations(self.experiment), [1000, 2000])
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        self.assertFalse(stray.exists())

    def test_a_run_without_a_judge_keeps_the_three_file_checkpoint(self):
        write_checkpoint(self.experiment, 1000)
        self.assertEqual(len(lab.checkpoint_files(self.experiment, 1000)), 3)
        self.assertTrue(lab.checkpoint_ok(self.experiment, 1000))
        self.assertEqual(lab.prepare_resume(self.experiment), 1000)
        self.assertFalse((self.experiment / 'quarantine').exists())

    def test_prune_removes_the_judge_with_its_checkpoint(self):
        for i in range(1000, 6000, 1000):
            write_checkpoint(self.experiment, i, judge=True)
        lab.prune(self.experiment)
        self.assertEqual(sorted(p.name for p in (self.experiment / 'models/resume_models').glob('net_d_*')),
                         ['net_d_3000.safetensors', 'net_d_4000.safetensors', 'net_d_5000.safetensors'])


class Teacher(Base):
    """phase9-lab.py teacher [--verify]: the same admission, stop, chunks, lock and Xid watch as a model."""

    def last(self):
        return json.loads((lab.OUT / 'teacher-last.json').read_text())

    def test_yields_without_starting_when_a_display_is_lit(self):
        self.env.monitors_value = [dict(name='DP-3', dpmsStatus=True), DARK[1]]
        self.assertEqual(lab.teacher(env=self.env), lab.EXIT_YIELD)
        self.assertEqual((self.env.trainers, self.env.locks), ([], []))
        self.assertEqual(self.last()['state'], 'yield')

    def test_a_display_waking_mid_run_stops_it_and_frees_the_lock(self):
        self.env.teacher_ticks = 10 ** 6
        self.env.hooks.append(lambda env: env.clock >= 6 and setattr(env, 'monitors_value',
                                                                       [dict(name='DP-3', dpmsStatus=True), DARK[1]]))
        self.assertEqual(lab.teacher(env=self.env), lab.EXIT_YIELD)
        child = self.env.trainers[0]
        self.assertTrue(child.interrupted and child.cleaned and not child.killed)
        self.assertTrue(self.env.locks[0].closed)
        self.assertLessEqual(self.env.clock, 6.0 + lab.POLL_SECONDS * 2)
        self.assertEqual(self.last()['state'], 'yield')
        self.assertIn('a display is lit', self.last()['detail'])

    def test_done_only_when_the_child_exits_0_by_itself(self):
        for verify, arguments in ((False, []), (True, ['--verify'])):
            with self.subTest(verify=verify):
                self.setUp()
                self.assertEqual(lab.teacher(verify, env=self.env), 0)
                self.assertEqual(self.env.teacher_arguments, [arguments])
                self.assertEqual(self.last()['state'], 'done')
                self.assertTrue(self.env.locks[0].closed and self.env.trainers[0].cleaned)

    def test_a_non_zero_exit_is_a_failure(self):
        for code in (1, 75, -9):     # 75 by itself is the scope's runtime cap or an outside signal, not done
            with self.subTest(code=code):
                self.setUp()
                self.env.teacher_code = code
                self.assertEqual(lab.teacher(env=self.env), 1)
                self.assertEqual(self.last()['state'], 'failed')
                self.assertTrue(self.env.locks[0].closed)

    def test_chunks_of_fifteen_minutes_until_done(self):
        self.env.teacher_ticks = int(lab.CHUNK_SECONDS / lab.POLL_SECONDS) + 50
        self.assertEqual(lab.teacher(env=self.env), 0)
        self.assertEqual(len(self.env.trainers), 2)
        self.assertTrue(self.env.trainers[0].interrupted and not self.env.trainers[1].interrupted)
        self.assertTrue(all(lock.closed for lock in self.env.locks))

    def test_xid_is_a_fault(self):
        self.env.teacher_ticks = 10 ** 6
        self.env.hooks.append(lambda env: env.clock >= 6 and len(self.rows) == 1 and
                              self.rows.append(dict(MESSAGE=XID, __CURSOR='c2')))
        self.assertEqual(lab.teacher(env=self.env), lab.EXIT_FAULT)
        self.assertTrue(self.env.trainers[0].killed and self.env.trainers[0].cleaned)
        self.assertTrue(self.env.locks[0].closed)
        self.assertEqual(self.last()['state'], 'fault')
        self.assertTrue(all(latch.exists() for latch in self.env.latch_paths))

    def test_status_shows_the_teacher_state(self):
        self.assertEqual(lab.teacher(env=self.env), 0)
        with mock.patch.object(lab, 'MODELS', ()), mock.patch('builtins.print') as shown:
            lab.status(self.env)
        self.assertIn('teacher:', [call.args[0] for call in shown.call_args_list])

    def test_the_real_child_runs_teacher_py_in_the_same_scope(self):
        with mock.patch.object(lab, 'Trainer') as trainer:
            lab.RealEnv().start_teacher(['--verify'], FakeLock(), 'log')
        arguments, _, _, cwd = trainer.call_args.args
        self.assertEqual(arguments, [str(lab.LAB / 'teacher.py'), '--verify'])
        self.assertEqual(cwd, lab.LAB)


class Measure(unittest.TestCase):
    def test_performance_is_the_median_without_the_start_up_window(self):
        text = '\n'.join(f'[iter: {i}] [performance: {v} it/s] [eta: 1:00:00]'
                         for i, v in ((50, 1.0), (100, 8.0), (150, 10.0), (200, 9.0)))
        self.assertEqual(lab.performance(text), 9.0)
        self.assertIsNone(lab.performance('nothing'))

    def test_projection_is_measured_for_the_model_and_flagged_estimate_for_the_rest(self):
        hours, basis = lab.project('C', 10.0, dict(A=100, B=50, C=10, D=20, E=80))
        self.assertEqual(hours['C'], round(100000 / 10.0 / 3600, 2))
        self.assertEqual(basis['C'], 'measured')
        self.assertTrue(basis['A'].startswith('estimate'))
        self.assertGreater(hours['A'], hours['D'] > hours['C'] and hours['D'])

    def test_qat_models_are_estimated_only_when_measured(self):
        flops = dict(A=100, B=50, C=10, D=20, E=80, F=15, G=20)
        hours, basis = lab.project('Dq', 5.0, flops)
        self.assertEqual(basis['Dq'], 'measured')
        self.assertNotIn('Eq', hours)
        self.assertEqual(hours['D'], hours['Dq'])   # same network, same FLOPs
        self.assertNotIn('Dq', lab.project('C', 10.0, flops)[0])
        self.assertIn('F', lab.project('C', 10.0, flops)[0])

    def test_r_models_are_measured_only_and_leave_the_others_unchanged(self):
        flops = dict(A=100, B=50, C=10, D=20, E=80, F=15, G=20, H=60)
        self.assertEqual(lab.project('R1a', 7.2, flops), ({'R1a': round(100000 / 7.2 / 3600, 2)}, {'R1a': 'measured'}))
        hours, _ = lab.project('C', 10.0, flops)
        self.assertEqual(set(hours), {'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H'})


JUDGED = ('R2J', 'R2Jg', 'R1J', 'R1Jg')   # the AnimeJaNai-target runs: pixel stage, then the stage with a judge
SD = ('R2S', 'R2Sg', 'R2Sp', 'R2Sf')      # the same two stages on the AnimeJaNai SD Compact targets, the second one without the judge, and the full run of the first
B1X = ('R1JB',)                          # R1L on target B of the 1080p diagnosis plus real 1080-line pairs
SDNET = ('R2K', 'R2Kf')                  # the larger 2x network for sources up to 576 lines (step 7a) and its full run (7b)


class Models(unittest.TestCase):
    def test_the_command_line_accepts_the_judged_models(self):
        for command, called in (('train', 'train'), ('measure', 'measure')):
            for model in JUDGED + SD + B1X + SDNET:
                with self.subTest(command=command, model=model), mock.patch.object(lab.signal, 'signal'), \
                        mock.patch.object(lab, called, return_value=0) as run:
                    self.assertEqual(lab.main([command, model]), 0)
                    self.assertEqual(run.call_args.args[0], model)
        with self.assertRaises(SystemExit) as refused:
            lab.main(['train', 'R2X'])
        self.assertIn('model must be one of', str(refused.exception))

    def test_status_lists_a_model_whose_config_is_not_written_yet(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(lab, 'LAB', Path(tmp)), \
                mock.patch.object(lab, 'RUNS', Path(tmp) / 'runs'), mock.patch.object(lab, 'OUT', Path(tmp) / 'out'), \
                mock.patch.object(lab, 'MODELS', ('R2J',)), mock.patch.object(lab, 'unavailable', return_value=None), \
                mock.patch('builtins.print') as shown:
            self.assertEqual(lab.status(env=object()), 0)
        self.assertIn('R2J: no config yet', [call.args[0] for call in shown.call_args_list])

    def test_every_model_has_a_config_with_its_own_name_and_iterations(self):
        self.assertEqual(lab.MODELS, ('A', 'B', 'C', 'D', 'E', 'Dq', 'Eq', 'F', 'G', 'H', 'R2', 'R1a', 'R1b', 'R2L', 'R1L', 'R1S', 'R2T1', 'R2T2', 'R2E', 'R2F', 'R2G') + JUDGED + SD + B1X + SDNET)
        for model in lab.MODELS:
            if model in JUDGED and not (lab.LAB / 'configs' / f'{model}.yml').exists():
                continue   # accepted by the guard before the config is written
            config = lab.config_path(model)
            self.assertEqual(lab.config_value(config, 'name'), f'rpv-{model}')
        self.assertIn('type: compact_qat', lab.config_path('Dq').read_text())
        self.assertIn('type: spanf3_qat', lab.config_path('Eq').read_text())
        for model in ('Dq', 'Eq'):
            self.assertEqual(lab.config_value(lab.config_path(model), 'total_iter'), '300000')
        for model in ('F', 'G', 'H', 'R2', 'R1a', 'R1b', 'R2T1', 'R2T2'):
            self.assertEqual(lab.config_value(lab.config_path(model), 'total_iter'), '100000')
        for model in ('R2L', 'R1L', 'R1S'):
            self.assertEqual(lab.config_value(lab.config_path(model), 'total_iter'), '800000')
        for model in ('R2', 'R1a', 'R1b', 'R2L', 'R1L', 'R1S'):
            self.assertIn('type: compact_qat', lab.config_path(model).read_text())
            self.assertEqual(lab.config_value(lab.config_path(model), 'dataroot_gt'), '[/media/SSD/IA/rpv-nn/anime/hr-redraw]')
        for model in ('R2T1', 'R2T2'):
            config = lab.config_path(model)
            self.assertIn('type: compact_qat', config.read_text())
            self.assertEqual(lab.config_value(config, 'dataroot_gt'),
                             f'[/media/SSD/IA/rpv-nn/anime/hr-redraw-{model[2:].lower()}]')
            self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                             'experiments/rpv-R2L/models/net_g_ema_800000.safetensors')
            r2l = [line for line in lab.config_path('R2L').read_text().splitlines()[1:]
                   if not re.match(r'\s*(name|dataroot_gt|pretrain_network_g|lr|milestones|total_iter):', line)]
            own = [line for line in config.read_text().splitlines()[1:]
                   if not re.match(r'\s*(name|dataroot_gt|pretrain_network_g|lr|milestones|total_iter):', line)]
            self.assertEqual(own, r2l)   # same losses, seed, network and data pipeline as R2L
            self.assertIn('lr: !!float 5e-5', config.read_text())
            self.assertIn('milestones: [50000, 80000]', config.read_text())

    def test_r2s_is_r2j_on_the_sd_targets_plus_the_real_pairs(self):
        keys = r'^(#|name:|    dataroot_(gt|lq):)'
        roots = lambda m, side: re.search(rf'^    dataroot_{side}: \[(.*)\]$', lab.config_path(m).read_text(),
                                          re.M).group(1).split(', ')
        body = lambda m: [l for l in lab.config_path(m).read_text().splitlines() if not re.match(keys, l)]
        self.assertEqual(body('R2S'), body('R2J'))
        config = lab.config_path('R2S')
        real = '/media/SSD/IA/rpv-nn/anime/real-sd/'
        gt, lq = roots('R2S', 'gt'), roots('R2S', 'lq')
        self.assertEqual(gt[:3], [r.replace('/tj-', '/tjsd-') for r in roots('R2J', 'gt')])
        self.assertEqual(lq[:3], roots('R2J', 'lq'))
        # The real pairs (real_sd.py, 5700 tiles) listed 6 times beside the 3 x 10803 of the set: about half the samples.
        self.assertEqual((gt[3:], lq[3:]), ([real + 'tjsd'] * 6, [real + 'lq'] * 6))
        self.assertEqual((roots('R2Sg', 'gt'), roots('R2Sg', 'lq')), (gt, lq))
        self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                         'experiments/rpv-R2G/models/net_g_ema_150000.safetensors')
        self.assertEqual(lab.config_value(config, 'total_iter'), '20000')
        self.assertIn('milestones: [50000, 80000]', config.read_text())

    def test_r2sg_is_r2jg_on_the_sd_targets_from_r2s_with_a_light_perceptual_loss(self):
        keys = r'^(#|name:|    dataroot_(gt|lq):|  pretrain_network_g:)'
        body = lambda m: lab.config_path(m).read_text().splitlines()
        own = [l for l in body('R2Sg') if not re.match(keys, l)]
        r2jg = [l for l in body('R2Jg') if not re.match(keys, l)]
        at = r2jg.index('    - type: yccperceptualanimeloss') + 1
        self.assertEqual((r2jg[at], own[at]), ('      loss_weight: 1.0', '      loss_weight: 0.05'))
        self.assertEqual(own[:at] + own[at + 1:], r2jg[:at] + r2jg[at + 1:])   # the only other difference
        config = lab.config_path('R2Sg')
        self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                         'experiments/rpv-R2S/models/net_g_ema_20000.safetensors')
        self.assertEqual(lab.config_value(config, 'total_iter'), '40000')
        self.assertIn('milestones: [75000, 120000]', config.read_text())

    def test_r2sp_is_r2sg_without_the_judge(self):
        body = lambda m: re.sub(r'^(#|name:).*\n', '', lab.config_path(m).read_text(), flags=re.M)
        expected = body('R2Sg')
        for judge in ('network_d:\n  type: dunet\n  num_feat: 32\n\n',
                      '  optim_d:\n    type: AdamW\n    lr: !!float 1e-4\n    weight_decay: 0\n    betas: [0.9, 0.99]\n',
                      '    - type: ganloss\n      gan_type: vanilla\n      loss_weight: 0.1\n'):
            self.assertEqual(expected.count(judge), 1)
            expected = expected.replace(judge, '')
        self.assertEqual(body('R2Sp'), expected)   # the judge's three blocks are the only difference
        config = lab.config_path('R2Sp')
        for gone in ('ganloss', 'network_d', 'optim_d'):
            self.assertNotIn(gone, body('R2Sp'))
        self.assertEqual(lab.config_value(config, 'name'), 'rpv-R2Sp')
        self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                         'experiments/rpv-R2S/models/net_g_ema_20000.safetensors')
        self.assertEqual(lab.config_value(config, 'total_iter'), '40000')
        self.assertIn('milestones: [75000, 120000]', config.read_text())

    def test_r2sf_is_r2s_for_150k_iterations_with_the_rate_falling_twice(self):
        keys = r'^(#|name:|    milestones:|  total_iter:|  save_checkpoint_freq:)'
        body = lambda m: [l for l in lab.config_path(m).read_text().splitlines() if not re.match(keys, l)]
        self.assertEqual(body('R2Sf'), body('R2S'))   # same start, data, losses, seed and network
        config = lab.config_path('R2Sf')
        self.assertEqual(lab.config_value(config, 'name'), 'rpv-R2Sf')
        self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                         'experiments/rpv-R2G/models/net_g_ema_150000.safetensors')
        self.assertEqual(lab.config_value(config, 'total_iter'), '150000')
        self.assertEqual(lab.config_value(config, 'save_checkpoint_freq'), '5000')
        self.assertIn('milestones: [75000, 120000]', config.read_text())   # both inside the run

    def test_r1jb_is_r1l_on_target_b_plus_the_real_pairs_for_20k_iterations(self):
        keys = r'^(#|name:|    dataroot_(gt|lq):|  pretrain_network_g:|  total_iter:)'
        roots = lambda side: re.search(rf'^    dataroot_{side}: \[(.*)\]$', lab.config_path('R1JB').read_text(),
                                       re.M).group(1).split(', ')
        body = lambda m: [l for l in lab.config_path(m).read_text().splitlines() if not re.match(keys, l)]
        self.assertEqual(body('R1JB'), body('R1L'))   # same network, seed, rate, pixel losses and checkpoint pace
        config = lab.config_path('R1JB')
        data = '/media/SSD/IA/rpv-nn/anime/'
        # The real pairs (real_sd.py --set hd) 6000, listed 2 times beside the 10803 of the set: 53% of the samples.
        self.assertEqual(roots('gt'), [data + 'full-janai/t1b'] + [data + 'real-hd/t1b'] * 2)
        self.assertEqual(roots('lq'), [data + 'lq1x'] + [data + 'real-hd/lq'] * 2)
        self.assertEqual(lab.config_value(config, 'name'), 'rpv-R1JB')
        self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                         'experiments/rpv-R1L/models/net_g_ema_800000.safetensors')
        self.assertEqual(lab.config_value(config, 'total_iter'), '20000')
        self.assertEqual(lab.config_value(config, 'save_checkpoint_freq'), '1000')
        text = config.read_text()
        self.assertEqual(re.findall(r'- type: (\w+)', text), ['charbonnierloss', 'mssimloss'])   # pixel only: no judge
        for absent in ('network_d', 'ganloss', 'perceptual'):
            self.assertNotIn(absent, text.split('\n', 1)[1])

    def test_r2e_is_r2t2_fine_tuned_on_the_pilot(self):
        config = lab.config_path('R2E')
        self.assertEqual(lab.config_value(config, 'total_iter'), '30000')
        self.assertEqual(lab.config_value(config, 'save_checkpoint_freq'), '1000')
        self.assertEqual(lab.config_value(config, 'pretrain_network_g'),
                         'experiments/rpv-R2T2/models/net_g_ema_100000.safetensors')
        keys = r'\s*(name|dataroot_gt|dataroot_lq|pretrain_network_g|milestones|total_iter):'
        r2t2 = [line for line in lab.config_path('R2T2').read_text().splitlines()[1:] if not re.match(keys, line)]
        own = [line for line in config.read_text().splitlines()[1:] if not re.match(keys, line)]
        self.assertEqual(own, r2t2)   # same network, losses, seed, lr and crop pipeline as R2T2

    def test_r2f_differs_from_r2e_only_in_targets_and_loss(self):
        config = lab.config_path('R2F')
        self.assertIn('tin4-light', lab.config_value(config, 'dataroot_gt'))
        self.assertIn('type: flatweightedcharbonnierloss', config.read_text())
        keys = r'\s*(name|dataroot_gt|- type|flat_gain):'
        r2e = [line for line in lab.config_path('R2E').read_text().splitlines()[1:] if not re.match(keys, line)]
        own = [line for line in config.read_text().splitlines()[1:] if not re.match(keys, line)]
        self.assertEqual(own, r2e)

    def test_r2g_differs_from_r2f_only_in_data_and_length(self):
        keys = r'^(#|name:|    name:|    dataroot_|    milestones:|  total_iter:)'
        body = lambda m: [l for l in lab.config_path(m).read_text().splitlines() if not re.match(keys, l)]
        self.assertEqual(body('R2G'), body('R2F'))
        text = lab.config_path('R2G').read_text()
        self.assertIn('full-r1lchar/tin4-light', text)
        self.assertIn('total_iter: 150000', text)


class SdNet(unittest.TestCase):
    def test_r2k_is_r2s_on_a_64x16_compact_from_scratch_with_only_the_sources_up_to_576_lines(self):
        keys = r'^(#|name:|    dataroot_(gt|lq):|  num_feat:|  num_conv:|  pretrain_network_g:|    lr:)'
        roots = lambda m, side: re.search(rf'^    dataroot_{side}: \[(.*)\]$', lab.config_path(m).read_text(),
                                          re.M).group(1).split(', ')
        body = lambda m: [l for l in lab.config_path(m).read_text().splitlines() if not re.match(keys, l)]
        self.assertEqual(body('R2K'), body('R2S'))   # same losses, targets, crop, batch, seed and iterations
        config = lab.config_path('R2K')
        text = config.read_text()
        self.assertEqual(lab.config_value(config, 'name'), 'rpv-R2K')
        self.assertIn('  type: compact_qat\n  num_feat: 64\n  num_conv: 16\n', text)
        self.assertNotIn('pretrain_network_g', text)   # no checkpoint of this size: from scratch
        self.assertIn('    lr: !!float 2e-4\n', text)
        self.assertEqual(lab.config_value(config, 'total_iter'), '20000')
        gt, lq = roots('R2K', 'gt'), roots('R2K', 'lq')
        self.assertEqual((gt[:3], lq[:3]), (roots('R2S', 'gt')[:3], roots('R2S', 'lq')[:3]))
        # The 3800 real pairs from 352-576-line sources (links to real-sd's sd* tiles), listed 8 times: about half.
        real = '/media/SSD/IA/rpv-nn/anime/real-sd576/'
        self.assertEqual((gt[3:], lq[3:]), ([real + 'tjsd'] * 8, [real + 'lq'] * 8))

    def test_r2kf_is_r2k_for_150k_iterations_with_the_rate_falling_twice(self):
        keys = r'^(#|name:|amp_bf16:|    milestones:|  total_iter:|  save_checkpoint_freq:)'
        body = lambda m: [l for l in lab.config_path(m).read_text().splitlines() if not re.match(keys, l)]
        self.assertEqual(body('R2Kf'), body('R2K'))   # same network, data, losses, rate and seed: its first 20k are R2K's
        config = lab.config_path('R2Kf')
        text = config.read_text()
        self.assertEqual(lab.config_value(config, 'name'), 'rpv-R2Kf')
        self.assertIn('\namp_bf16: true', text)
        self.assertNotIn('pretrain_network_g', text)
        self.assertEqual(lab.config_value(config, 'total_iter'), '150000')
        self.assertEqual(lab.config_value(config, 'save_checkpoint_freq'), '5000')
        self.assertIn('milestones: [75000, 120000]', text)   # both inside the run, past the 20k pilot point


if __name__ == '__main__':
    unittest.main()
