import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

spec = importlib.util.spec_from_file_location('lab', Path(__file__).with_name('phase9-lab.py'))
lab = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lab)

DARK = [dict(name='DP-4', dpmsStatus=False), dict(name='HDMI-A-4', disabled=True)]


def write_checkpoint(experiment, iteration, torn=None):
    """A complete checkpoint, or one whose `torn` part is cut in half (a write interrupted by SIGKILL)."""
    header = json.dumps({'w': {'dtype': 'F32', 'shape': [4], 'data_offsets': [0, 16]}}).encode()
    safetensors = len(header).to_bytes(8, 'little') + header + bytes(16)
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


class FakeWatch:
    def __init__(self, env):
        self.env = env

    def check(self):
        if self.env.xid:
            self.env.latched_by_watch = True
            raise lab.GpuFault('Xid 79 test')


class FakeTrainer:
    """Writes a checkpoint every `every` ticks; on SIGINT writes one more and exits 0 unless it ignores it."""

    def __init__(self, env, experiment):
        self.env, self.experiment = env, experiment
        self.code = None
        self.interrupted = False
        self.killed = False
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
        self.hooks = []          # callables run on every sleep: hook(clock)
        self.locks, self.trainers = [], []

    def monitors(self):
        if isinstance(self.monitors_value, Exception):
            raise self.monitors_value
        return self.monitors_value

    def isolated_busy(self):
        return self.isolated

    def player_active(self):
        return self.player

    def timing_pending(self):
        return self.timing

    def latched(self):
        return self.latches

    def paused(self):
        return self.pause

    def acquire_lock(self):
        if not self.lock_free:
            return None
        self.locks.append(FakeLock())
        return self.locks[-1]

    def kernel_watch(self):
        return FakeWatch(self)

    def now(self):
        return self.clock

    def sleep(self, seconds):
        self.clock += seconds
        for hook in self.hooks:
            hook(self)

    def start_trainer(self, config, lock, log):
        self.trainers.append(FakeTrainer(self, self.experiment))
        return self.trainers[-1]


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.experiment = Path(self.tmp.name) / 'rpv-C'
        self.env = FakeEnv(self.experiment)
        self.addCleanup(self.tmp.cleanup)

    def chunk(self, **kwargs):
        return lab.run_chunk(self.env, Path('cfg.yml'), self.experiment, self.env.total, Path(self.tmp.name) / 'log',
                             **kwargs)


class Admission(Base):
    def test_admits_only_when_both_displays_are_dark(self):
        self.assertIsNone(lab.unavailable(self.env))
        for lit in ([dict(name='DP-4', dpmsStatus=True), DARK[1]], [DARK[0], dict(name='HDMI-A-4', dpmsStatus=True)],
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
        self.env.monitors_value = [dict(name='DP-4', dpmsStatus=True), DARK[1]]
        self.assertEqual(self.chunk(), ('yield', 'a display is lit'))
        self.assertEqual((self.env.trainers, self.env.locks), ([], []))

    def test_busy_gpu_lock_yields(self):
        self.env.lock_free = False
        self.assertEqual(self.chunk()[0], 'yield')
        self.assertEqual(self.env.trainers, [])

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
                 ('monitors_value', [dict(name='DP-4', dpmsStatus=True), DARK[1]], 'a display is lit'))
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
        self.env.total, self.env.every = 600, 400   # one 15-minute chunk cannot finish 600 iterations... see below
        calls = []
        original = lab.run_chunk

        def chunked(env, config, experiment, total, log, chunk_seconds=lab.CHUNK_SECONDS):
            calls.append(chunk_seconds)
            return original(env, config, experiment, total, log, chunk_seconds=10)

        lab.run_chunk = chunked
        self.addCleanup(setattr, lab, 'run_chunk', original)
        original_report = lab.report
        lab.report = lambda *a: None
        self.addCleanup(setattr, lab, 'report', original_report)
        original_config, original_runs = lab.config_path, lab.RUNS
        lab.config_path = lambda model: Path(self.tmp.name) / 'C.yml'
        (Path(self.tmp.name) / 'C.yml').write_text('total_iter: 3000\n')
        lab.RUNS = Path(self.tmp.name)
        self.addCleanup(setattr, lab, 'config_path', original_config)
        self.addCleanup(setattr, lab, 'RUNS', original_runs)
        self.env.total, self.env.every = 3000, 100
        self.assertEqual(lab.train('C', self.env), 0)
        self.assertGreaterEqual(len(calls), 2)
        self.assertEqual(len(self.env.locks), len(calls))
        self.assertTrue(all(lock.closed for lock in self.env.locks))


class Faults(Base):
    def test_new_xid_latches_kills_and_is_not_75(self):
        def hook(env):
            if env.clock >= 6:
                env.xid = True
        self.env.hooks.append(hook)
        with self.assertRaises(lab.GpuFault):
            self.chunk()
        self.assertTrue(self.env.trainers[0].killed)
        self.assertTrue(self.env.latched_by_watch)
        self.assertTrue(self.env.locks[0].closed)

    def test_xid_through_train_exits_3(self):
        self.env.xid = True
        original = (lab.config_path, lab.RUNS, lab.report)
        lab.config_path = lambda model: Path(self.tmp.name) / 'C.yml'
        (Path(self.tmp.name) / 'C.yml').write_text('total_iter: 3000\n')
        lab.RUNS, lab.report = Path(self.tmp.name), lambda *a: None
        self.addCleanup(lambda: (setattr(lab, 'config_path', original[0]), setattr(lab, 'RUNS', original[1]),
                                 setattr(lab, 'report', original[2])))
        self.assertEqual(lab.train('C', self.env), lab.EXIT_FAULT)

    def test_a_crash_is_reported_not_swallowed(self):
        self.env.die_after = 2
        with self.assertRaises(lab.TrainerFailed):
            self.chunk()
        self.assertTrue(self.env.locks[0].closed)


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


class Measure(unittest.TestCase):
    def test_performance_is_the_median_without_the_start_up_window(self):
        text = '\n'.join(f'[iter: {i}] [performance: {v} it/s] [eta: 1:00:00]'
                         for i, v in ((50, 1.0), (100, 8.0), (150, 10.0), (200, 9.0)))
        self.assertEqual(lab.performance(text), 9.0)
        self.assertIsNone(lab.performance('nothing'))

    def test_projection_is_measured_for_the_model_and_flagged_estimate_for_the_rest(self):
        hours, basis = lab.project('C', 10.0, dict(A=100, B=50, C=10, D=20))
        self.assertEqual(hours['C'], round(100000 / 10.0 / 3600, 2))
        self.assertEqual(basis['C'], 'measured')
        self.assertTrue(basis['A'].startswith('estimate'))
        self.assertGreater(hours['A'], hours['D'] > hours['C'] and hours['D'])


if __name__ == '__main__':
    unittest.main()
