//! Clicks: the output must never jump between silence and the middle of a wave.
//!
//! Never opens an audio device: every test drives `enqueue` and the output callback by hand.
use super::*;
use std::f64::consts::TAU;

const RATE: u32 = 48000;
/// Largest step between consecutive output samples; a 100 Hz wave at full scale steps 0.013.
const MAX_JUMP: f32 = 0.05;

/// A 100 Hz stereo wave at full scale that starts at its peak and peaks again every 480 frames.
fn peak_wave(frames: usize) -> AudioFrame {
    let samples = (0..frames)
        .flat_map(|i| {
            let v = (TAU * 100.0 * i as f64 / f64::from(RATE)).cos() as f32;
            [v, v]
        })
        .collect();
    AudioFrame {
        pts: 0,
        sample_rate: RATE,
        channels: 2,
        samples,
    }
}

/// An output with a second of the wave queued from time zero.
fn playing() -> Audio {
    let mut audio = Audio::new(true);
    audio.simulated = false;
    audio.reset(0.0);
    audio.enqueue(&peak_wave(RATE as usize), 0.0);
    audio
}

fn play(audio: &Audio, frames: usize) -> Vec<f32> {
    let mut out = vec![0f32; frames * 2];
    fill(&mut out, &mut audio.state.lock().unwrap(), RATE, 2, 0.0);
    out
}

/// The largest step between consecutive samples of either channel, `before` preceding `out`.
fn largest_jump(before: f32, out: &[f32]) -> f32 {
    let mut previous = [before; 2];
    let mut jump = 0f32;
    for frame in out.chunks(2) {
        for (c, &v) in frame.iter().enumerate() {
            jump = jump.max((v - previous[c]).abs());
            previous[c] = v;
        }
    }
    jump
}

fn assert_smooth(case: &str, before: f32, out: &[f32]) {
    let jump = largest_jump(before, out);
    eprintln!("{case}: largest jump {jump:.4}");
    assert!(jump < MAX_JUMP, "{case}: the output jumped {jump}");
}

#[test]
fn opening_rises_without_a_click() {
    let audio = playing();
    assert_smooth("open", 0.0, &play(&audio, 480));
}

#[test]
fn resuming_rises_without_a_click() {
    let mut audio = playing();
    play(&audio, 480);
    audio.pause(true);
    let paused = play(&audio, 480);
    audio.resume_after(0.0);
    assert_smooth("resume", *paused.last().unwrap(), &play(&audio, 480));
}

#[test]
fn seeking_rises_without_a_click() {
    let mut audio = playing();
    play(&audio, 480);
    let mut control = audio.control();
    control.hold_for_seek();
    let held = play(&audio, 480);
    // As a landed seek: the timeline restarts at the target, then the output unpauses.
    control.reset(10.0);
    audio.enqueue(&peak_wave(RATE as usize), 10.0);
    control.pause(false);
    assert_smooth("seek", *held.last().unwrap(), &play(&audio, 480));
}

#[test]
fn pausing_falls_without_a_click_or_moving_the_clock() {
    let mut audio = playing();
    // Stops one frame short of a peak, where cutting to silence is loudest.
    let played = play(&audio, 480);
    audio.pause(true);
    let clock = audio.clock();
    assert_smooth("pause", *played.last().unwrap(), &play(&audio, 480));
    assert_eq!(audio.state.lock().unwrap().played, 480);
    assert_eq!(audio.clock(), clock);
}

#[test]
fn stopping_falls_without_a_click() {
    let audio = playing();
    let played = play(&audio, 480);
    // A stopping output fades out and only then lets its stream go.
    audio.state.lock().unwrap().stopping = true;
    let out = play(&audio, 480);
    assert_smooth("stop", *played.last().unwrap(), &out);
    assert!(
        out[out.len() - 2..].iter().all(|&v| v == 0.0),
        "still sounding"
    );
}

#[test]
fn the_rise_ends_at_unity_gain_and_leaves_the_clock_alone() {
    let mut ramped = playing();
    let mut steady = playing();
    for audio in [&mut ramped, &mut steady] {
        audio.set_volume(0.7);
    }
    // The same output without a ramp: already at full gain.
    steady.state.lock().unwrap().ramp = ramp_frames(RATE);
    let (with, without) = (play(&ramped, 960), play(&steady, 960));
    let source = peak_wave(960).samples;
    let rise = ramp_frames(RATE) as usize * 2;
    for (i, &v) in with.iter().enumerate().skip(rise) {
        assert_eq!(v.to_bits(), (source[i] * 0.7).to_bits(), "sample {i}");
    }
    assert_eq!(with[rise..], without[rise..]);
    // The callback's clock state, before the wall clock moves it on.
    let clocks = |a: &Audio| {
        let s = a.state.lock().unwrap();
        (s.played, s.start, s.at_anchor)
    };
    assert_eq!(clocks(&ramped), (960, 0.0, 0.0));
    assert_eq!(clocks(&ramped), clocks(&steady));
    // The fade-out on pause leaves the clock where the pause put it.
    ramped.pause(true);
    let paused = ramped.clock();
    play(&ramped, 960);
    assert_eq!(clocks(&ramped).0, 960);
    assert_eq!(ramped.clock(), paused);
}

/// Runs the stopping thread's wait for the fade on its own thread; yields when it let go.
fn stop_wait(audio: &Audio) -> std::thread::JoinHandle<Instant> {
    let (state, wake) = (audio.state.clone(), audio.wake.clone());
    audio.state.lock().unwrap().stopping = true;
    std::thread::spawn(move || {
        wait_for_fade(&state, &wake);
        Instant::now()
    })
}

#[test]
fn a_stopping_stream_outlives_its_fade_and_the_device_latency() {
    let audio = playing();
    play(&audio, 480);
    let start = Instant::now();
    let waited = stop_wait(&audio);
    let latency = 0.030;
    let mut out = vec![0f32; 480 * 2];
    // Device callbacks every 10 ms, each 30 ms ahead of the speaker: the first one fades out.
    while !waited.is_finished() && start.elapsed() < Duration::from_secs(1) {
        fill(&mut out, &mut audio.state.lock().unwrap(), RATE, 2, latency);
        std::thread::sleep(Duration::from_millis(10));
    }
    let waited = waited.join().unwrap() - start;
    eprintln!("stop with 30 ms latency: stream kept {waited:?}");
    // The fade's buffer leaves the speaker one period after its callback plus the latency.
    assert!(
        waited >= Duration::from_millis(40),
        "dropped after {waited:?}"
    );
    assert!(waited < STOP_LIMIT, "held {waited:?}");
}

#[test]
fn a_stopping_stream_whose_callback_stopped_goes_at_the_limit() {
    let audio = playing();
    play(&audio, 480);
    let start = Instant::now();
    let waited = stop_wait(&audio).join().unwrap() - start;
    eprintln!("stop with no callback: stream kept {waited:?}");
    assert!(waited >= STOP_LIMIT && waited < STOP_LIMIT + Duration::from_millis(50));
}

#[test]
fn quitting_waits_for_fading_outputs_but_never_past_the_limit() {
    let push = |work: Duration| {
        let thread = std::thread::spawn(move || std::thread::sleep(work));
        STOPPING.lock().unwrap().push(thread);
    };
    push(Duration::from_millis(30));
    let start = Instant::now();
    wait_for_stopped_outputs();
    let quick = start.elapsed();
    push(Duration::from_secs(2));
    let start = Instant::now();
    wait_for_stopped_outputs();
    let stuck = start.elapsed();
    eprintln!("quit: waited {quick:?} for a fading output, {stuck:?} for a stuck one");
    assert!(quick >= Duration::from_millis(25) && quick < STOP_LIMIT);
    assert!(stuck >= STOP_LIMIT && stuck < STOP_LIMIT + Duration::from_millis(50));
}
