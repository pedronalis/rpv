//! Player-side sample-rate conversion: placement, flushing, passthrough and quality.
//!
//! Never opens an audio device: every test drives `enqueue` and the output callback by hand.
use super::*;
use std::f64::consts::TAU;

fn device(rate: u32, channels: u16) -> Audio {
    let mut audio = Audio::new(true);
    audio.simulated = false;
    audio.rate = rate;
    audio.channels = channels;
    audio
}

/// Feeds interleaved `input` in blocks of `block` frames with contiguous timestamps.
fn feed(audio: &mut Audio, input: &[f32], rate: u32, channels: u16, pts: f64, block: usize) {
    for (index, chunk) in input.chunks(block * channels as usize).enumerate() {
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: rate,
                channels,
                samples: chunk.to_vec(),
            },
            pts + (index * block) as f64 / f64::from(rate),
        );
    }
}

/// Runs the output callback for `frames` device frames, exactly as the device would.
fn drain(audio: &Audio, frames: usize) -> Vec<f32> {
    let channels = audio.channels as usize;
    let mut state = audio.state.lock().unwrap();
    let mut output = vec![0f32; frames * channels];
    // Already sounding: these tests compare samples, not the fade-in after silence.
    state.ramp = u32::MAX;
    for chunk in output.chunks_mut(480 * channels) {
        fill(chunk, &mut state, audio.rate, audio.channels, 0.0);
    }
    output
}

fn channel(interleaved: &[f32], channels: usize, index: usize) -> Vec<f32> {
    interleaved
        .iter()
        .skip(index)
        .step_by(channels)
        .copied()
        .collect()
}

/// Deterministic noise in [-1, 1).
fn noise(count: usize, seed: u64) -> Vec<f32> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 40) as f32 / (1u64 << 23) as f32) - 1.0
        })
        .collect()
}

fn sine(rate: u32, frequency: f64, amplitude: f64, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|n| (amplitude * (TAU * frequency * n as f64 / f64::from(rate)).sin()) as f32)
        .collect()
}

/// Energy centroid of the pulse around `peak`: exact for a symmetric band-limited pulse whose
/// square is still band-limited below the sample rate.
fn centroid(samples: &[f32], peak: usize, radius: usize) -> f64 {
    let low = peak.saturating_sub(radius);
    let high = (peak + radius).min(samples.len() - 1);
    let (mut weighted, mut energy) = (0.0, 0.0);
    for (index, &value) in samples.iter().enumerate().take(high + 1).skip(low) {
        let power = f64::from(value) * f64::from(value);
        weighted += index as f64 * power;
        energy += power;
    }
    weighted / energy
}

/// Places one click at input frame `click` and returns, in device frames, where its pts maps
/// exactly, where the clock's frame-rounded block start puts it, the loudest frame and the
/// pulse's energy centroid.
fn click_position(in_rate: u32, out_rate: u32, start: f64, lead: f64, click: usize) -> [f64; 4] {
    let mut audio = device(out_rate, 2);
    audio.reset(start);
    let frames = 8 * 1_000;
    let mut input = vec![0f32; frames];
    input[click] = 1.0;
    feed(&mut audio, &input, in_rate, 1, start + lead, 1_000);
    audio.finish();
    let total = ((lead + frames as f64 / f64::from(in_rate)) * f64::from(out_rate)) as usize;
    let output = channel(&drain(&audio, total + 2_000), 2, 0);
    let peak = output
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .unwrap()
        .0;
    let offset = click as f64 * f64::from(out_rate) / f64::from(in_rate);
    let exact = lead * f64::from(out_rate) + offset;
    // The clock places a block on whole device frames: round((pts - start) * rate).
    let mapped = (lead * f64::from(out_rate)).round() + offset;
    [exact, mapped, peak as f64, centroid(&output, peak, 96)]
}

#[test]
fn a_click_plays_at_the_device_frame_its_pts_maps_to() {
    // Mid-block, the last frames of a block (emitted with the next block because of the filter
    // lookahead) and the stream tail (its later half is emitted only by `finish`).
    for (in_rate, out_rate) in [(44_100, 48_000), (48_000, 44_100), (32_000, 48_000)] {
        for click in [2_500, 2_997, 7_940] {
            let [exact, mapped, peak, centroid] =
                click_position(in_rate, out_rate, 3.0, 0.0123, click);
            println!(
                "{in_rate} -> {out_rate} click at input {click}: pts maps to {exact:.3}, \
                 frame-rounded {mapped:.3}, peak {peak}, centroid {centroid:.4} \
                 ({:+.4} vs rounded, {:+.4} vs exact)",
                centroid - mapped,
                centroid - exact
            );
            assert!(
                (peak - exact).abs() <= 1.0,
                "{in_rate} -> {out_rate}: click {click} at {peak}, pts maps to {exact}"
            );
            // The converter adds no delay of its own: the pulse is centred where the clock's
            // mapping puts it, to a small fraction of a frame.
            assert!(
                (centroid - mapped).abs() < 0.02,
                "{in_rate} -> {out_rate}: click {click} centroid {centroid}, mapping {mapped}"
            );
            assert!((centroid - exact).abs() <= 0.52);
        }
    }
}

#[test]
fn same_rate_input_is_bit_identical() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let input = noise(5 * 960 * 2, 7);
    feed(&mut audio, &input, 48_000, 2, 0.0, 960);
    {
        let state = audio.state.lock().unwrap();
        let queued: Vec<u32> = state.samples.iter().map(|x| x.to_bits()).collect();
        let expected: Vec<u32> = input.iter().map(|x| x.to_bits()).collect();
        assert_eq!(queued, expected);
        let starts: Vec<i64> = state.blocks.iter().map(|block| block.0).collect();
        assert_eq!(starts, [0, 960, 1_920, 2_880, 3_840]);
    }
    // Mono at the device rate feeds both stereo fronts at the unified -3 dB (1/sqrt(2)) gain.
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let mono = noise(960, 11);
    feed(&mut audio, &mono, 48_000, 1, 0.0, 960);
    audio.finish();
    let output = drain(&audio, 960);
    for (frame, &value) in mono.iter().enumerate() {
        let expected = value * std::f32::consts::FRAC_1_SQRT_2;
        assert!((output[2 * frame] - expected).abs() < 1e-6);
        assert!((output[2 * frame + 1] - expected).abs() < 1e-6);
    }
}

#[test]
fn seek_flushes_the_converter_history() {
    let loud = sine(44_100, 997.0, 0.9, 4 * 1_024);
    let silence = vec![0f32; 3 * 1_024];
    for shared in [false, true] {
        let mut audio = device(48_000, 2);
        audio.reset(0.0);
        feed(&mut audio, &loud, 44_100, 1, 0.0, 1_024);
        if shared {
            audio.control().reset(5.0);
        } else {
            audio.reset(5.0);
        }
        feed(&mut audio, &silence, 44_100, 1, 5.0, 1_024);
        audio.finish();
        let state = audio.state.lock().unwrap();
        assert!(!state.samples.is_empty());
        assert!(
            state.samples.iter().all(|&x| x == 0.0),
            "stale pre-seek samples leaked after a {} reset",
            if shared { "shared" } else { "direct" }
        );
    }
    // A seek right before end of stream must not flush the pre-seek tail either.
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &loud, 44_100, 1, 0.0, 1_024);
    audio.reset(9.0);
    audio.finish();
    assert!(audio.state.lock().unwrap().samples.is_empty());
}

#[test]
fn input_rate_change_flushes_the_old_converter() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let loud = sine(44_100, 997.0, 0.9, 4 * 1_024);
    feed(&mut audio, &loud, 44_100, 1, 0.0, 1_024);
    let boundary = 4_096.0 / 44_100.0;
    feed(
        &mut audio,
        &vec![0f32; 3 * 1_000],
        32_000,
        1,
        boundary,
        1_000,
    );
    audio.finish();
    let state = audio.state.lock().unwrap();
    // Every 44.1 kHz output frame before the boundary, including the filter tail: frames n with
    // n * 44100 / 48000 < 4096, that is ceil(4096 * 48000 / 44100) = 4459.
    let old: usize = state
        .blocks
        .iter()
        .take_while(|block| block.0 < 4_459)
        .map(|block| block.1)
        .sum();
    assert_eq!(old, 4_459);
    let new_start = state
        .blocks
        .iter()
        .find(|block| block.0 >= 4_459)
        .unwrap()
        .0;
    assert_eq!(
        new_start, 4_459,
        "the 32 kHz segment must continue without a gap"
    );
    let new = state.samples.iter().skip(old * 2);
    assert!(new.len() > 0);
    assert!(new.copied().all(|x| x == 0.0), "44.1 kHz history leaked");
}

/// RMS error of the queued 1 kHz tone against the analytic sine, in dB relative to the tone.
fn sine_error_db(samples: &[f32]) -> f64 {
    let (mut error, mut power) = (0.0, 0.0);
    for (n, &value) in samples
        .iter()
        .enumerate()
        .skip(4_800)
        .take(samples.len() - 9_600)
    {
        let reference = 0.5 * (TAU * 1_000.0 * n as f64 / 48_000.0).sin();
        error += (f64::from(value) - reference).powi(2);
        power += reference * reference;
    }
    10.0 * (error / power).log10()
}

#[test]
fn a_1khz_tone_converted_to_48k_matches_the_analytic_sine() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let mono = sine(44_100, 1_000.0, 0.5, 2 * 44_100);
    let stereo: Vec<f32> = mono.iter().flat_map(|&v| [v, v]).collect();
    feed(&mut audio, &stereo, 44_100, 2, 0.0, 1_024);
    audio.finish();
    let player = sine_error_db(&channel(&drain(&audio, 2 * 48_000), 2, 0));
    println!("1 kHz 44.1 -> 48 kHz error against the analytic sine: player {player:.1} dB");
    assert!(player < -110.0, "player conversion error {player:.1} dB");
}

#[test]
fn the_output_callback_does_not_allocate() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(
        &mut audio,
        &sine(44_100, 997.0, 0.5, 8 * 1_024),
        44_100,
        1,
        0.0,
        1_024,
    );
    let mut state = audio.state.lock().unwrap();
    let mut output = vec![0f32; 480 * 2];
    let ((), bytes) = crate::test_allocation::measure(|| {
        for _ in 0..20 {
            fill(&mut output, &mut state, 48_000, 2, 0.004);
        }
    });
    assert!(state.played >= 9_600);
    assert_eq!(bytes, 0, "the realtime callback allocated {bytes} bytes");
}

/// The previous player conversion, kept as the fallback for rates outside the sinc design.
fn linear(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    let mut segment = Segment {
        generation: 0,
        in_rate,
        speed: 1.0,
        input_frames: 0,
        kind: Kind::Linear { output_frames: 0 },
        wsola: None,
        resamp_buf: Vec::new(),
    };
    let mut output = Vec::new();
    for chunk in input.chunks(1_024) {
        segment.process(chunk, 1, out_rate, &mut output);
    }
    output
}

#[test]
fn the_sinc_path_beats_the_previous_linear_interpolation() {
    let input = sine(44_100, 1_000.0, 0.5, 2 * 44_100);
    let stereo: Vec<f32> = input.iter().flat_map(|&v| [v, v]).collect();
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &stereo, 44_100, 2, 0.0, 1_024);
    audio.finish();
    let player = sine_error_db(&channel(&drain(&audio, 2 * 48_000), 2, 0));
    let previous = sine_error_db(&linear(&input, 44_100, 48_000));
    println!("1 kHz 44.1 -> 48 kHz error: previous linear {previous:.1} dB, sinc {player:.1} dB");
    assert!(
        player < previous - 50.0,
        "sinc {player:.1} dB is not far below linear {previous:.1} dB"
    );
}

#[test]
fn rates_outside_the_sinc_design_keep_playing() {
    // 7.35 kHz AAC is below the 8 kHz design floor: the linear fallback still converts it.
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(
        &mut audio,
        &sine(7_350, 440.0, 0.5, 7_350),
        7_350,
        1,
        0.0,
        735,
    );
    audio.finish();
    let state = audio.state.lock().unwrap();
    assert_eq!(state.samples.len(), 48_000 * 2);
    // Mono at amplitude 0.5 downmixes at 1/sqrt(2) (~0.3535 peak).
    assert!(state.samples.iter().any(|&x| x.abs() > 0.3));
}

fn ffmpeg() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| {
        if cfg!(windows) {
            "ffmpeg".into()
        } else {
            "/usr/bin/ffmpeg".into()
        }
    })
}

/// Runs FFmpeg's `aresample` on mono f32 input through pipes; `None` when it cannot run.
fn aresample(input: &[f32], in_rate: u32, filter: &str) -> Option<Vec<f32>> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(ffmpeg())
        .args(["-nostdin", "-v", "error", "-f", "f32le", "-ar"])
        .arg(in_rate.to_string())
        .args(["-ac", "1", "-i", "pipe:0", "-af", filter])
        .args(["-f", "f32le", "-ac", "1", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let bytes: Vec<u8> = input.iter().flat_map(|x| x.to_le_bytes()).collect();
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let mut raw = Vec::new();
    child.stdout.take()?.read_to_end(&mut raw).ok()?;
    writer.join().ok()?.ok()?;
    child.wait().ok()?.success().then_some(())?;
    let (chunks, _) = raw.as_chunks::<4>();
    Some(chunks.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// Difference of `ours` against `reference` at `lag`, in dB relative to the reference.
fn difference_db(ours: &[f32], reference: &[f32], lag: i64, range: std::ops::Range<usize>) -> f64 {
    let (mut difference, mut power) = (0.0, 0.0);
    for n in range {
        let b = f64::from(reference[(n as i64 + lag) as usize]);
        difference += (f64::from(ours[n]) - b).powi(2);
        power += b * b;
    }
    10.0 * (difference / power).log10()
}

#[test]
#[ignore = "external oracle: runs /usr/bin/ffmpeg (or RPV_FFMPEG); use --ignored --nocapture"]
fn the_player_conversion_matches_ffmpeg_aresample_in_time_and_level() {
    let rate = 44_100;
    let frames = 3 * rate as usize;
    let tones = [
        (440.0, 0.22),
        (997.0, 0.18),
        (3_100.0, 0.12),
        (11_025.0, 0.08),
        (19_000.0, 0.04),
    ];
    let input: Vec<f32> = (0..frames)
        .map(|n| {
            let t = n as f64 / f64::from(rate);
            tones
                .iter()
                .map(|(f, a)| a * (TAU * f * t).sin())
                .sum::<f64>() as f32
        })
        .collect();
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &input, rate, 1, 0.0, 1_024);
    audio.finish();
    let ours = channel(&drain(&audio, 3 * 48_000), 2, 0);
    let previous = linear(&input, rate, 48_000);
    // Both references are linear-phase converters with their own kernels, so the residual is
    // their pass-band ripple and band edge against ours, dominated by the 19 kHz tone. SoXR
    // (default 20-bit precision) is the tighter reference: -80 dB is about 5 dB above the
    // measured -85 dB, and matches the crate's standalone SoXR comparison. FFmpeg's default swr
    // (32-tap Kaiser sinc, cutoff 0.97) rolls off near 19 kHz itself, so its limit is -55 dB.
    // The previous linear conversion scores about -21 dB against either reference. A zero best
    // lag proves the player places converted audio on the same timeline as FFmpeg.
    for (name, filter, limit) in [
        ("soxr", "aresample=48000:resampler=soxr", -80.0),
        ("swr", "aresample=48000", -55.0),
    ] {
        let Some(reference) = aresample(&input, rate, filter) else {
            println!("skipping {name}: {:?} could not run {filter}", ffmpeg());
            continue;
        };
        let range = 4_800..reference.len().min(ours.len()) - 4_800;
        let at = |lag| difference_db(&ours, &reference, lag, range.clone());
        let lag = (-8..=8i64)
            .min_by(|&a, &b| at(a).total_cmp(&at(b)))
            .unwrap();
        let ours_db = difference_db(&ours, &reference, 0, range.clone());
        let previous_db = difference_db(&previous, &reference, 0, range.clone());
        println!(
            "{name}: best lag {lag} frames, player {ours_db:.1} dB, previous linear {previous_db:.1} dB"
        );
        assert_eq!(lag, 0, "player output is shifted against FFmpeg {name}");
        assert!(
            ours_db < limit,
            "player differs from {name} by {ours_db:.1} dB"
        );
    }
}

#[test]
fn a_timestamp_jump_restarts_the_converter_at_the_new_pts() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(
        &mut audio,
        &sine(44_100, 997.0, 0.5, 2 * 1_000),
        44_100,
        1,
        0.0,
        1_000,
    );
    // 50 ms of missing audio, then a click 300 frames into the next block.
    let resume = 2_000.0 / 44_100.0 + 0.05;
    let mut input = vec![0f32; 3 * 1_000];
    input[300] = 1.0;
    feed(&mut audio, &input, 44_100, 1, resume, 1_000);
    audio.finish();
    {
        let state = audio.state.lock().unwrap();
        // The first segment ends with its own filter tail: ceil(2000 * 48000 / 44100) frames.
        assert_eq!(state.blocks.front().map(|block| block.0), Some(0));
        let first: usize = state
            .blocks
            .iter()
            .take_while(|block| block.0 < 2_200)
            .map(|block| block.1)
            .sum();
        assert_eq!(first, 2_177);
        let second = state.blocks.iter().find(|block| block.0 >= 2_200).unwrap();
        assert_eq!(second.0, (resume * 48_000.0).round() as i64);
    }
    let output = channel(&drain(&audio, 8_000), 2, 0);
    let mapped = (resume * 48_000.0).round() + 300.0 * 48_000.0 / 44_100.0;
    let peak = (4_000..output.len())
        .max_by(|&a, &b| output[a].abs().total_cmp(&output[b].abs()))
        .unwrap();
    assert!((centroid(&output, peak, 96) - mapped).abs() < 0.02);
}

/// Feeds a continuous 1 kHz stereo tone in 1024-frame blocks whose timestamps jump by `jump`
/// device frames from block 50 on; returns the converter segments, the gaps or overlaps in the
/// queue and the drained left channel.
fn jumped_tone(jump: f64) -> (u64, usize, Vec<f32>) {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let tone: Vec<f32> = sine(44_100, 1_000.0, 0.5, 100 * 1_024)
        .into_iter()
        .flat_map(|x| [x, x])
        .collect();
    for (index, block) in tone.chunks(2 * 1_024).enumerate() {
        let shift = if index >= 50 { jump / 48_000.0 } else { 0.0 };
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 44_100,
                channels: 2,
                samples: block.to_vec(),
            },
            (index * 1_024) as f64 / 44_100.0 + shift,
        );
    }
    audio.finish();
    let joins = {
        let state = audio.state.lock().unwrap();
        state
            .blocks
            .iter()
            .zip(state.blocks.iter().skip(1))
            .filter(|(a, b)| a.0 + a.1 as i64 != b.0)
            .count()
    };
    let frames = (100.0 * 1_024.0 * 48_000.0 / 44_100.0 + jump) as usize + 200;
    let segments = audio.converter.segments;
    (segments, joins, channel(&drain(&audio, frames), 2, 0))
}

#[test]
fn timestamp_jumps_near_the_tolerance_cut_the_stream_at_most_once() {
    let tolerance = f64::from(join_tolerance(48_000));
    let natural = 0.5 * 2.0 * (std::f64::consts::PI * 1_000.0 / 48_000.0).sin();
    for tenth in (-20..=30).step_by(2) {
        let jump = tolerance + f64::from(tenth) / 10.0;
        let (segments, joins, output) = jumped_tone(jump);
        // Sample-to-sample steps beyond the tone's own slope mark a cut in the waveform. The
        // stream's own start (from silence) and end are not joins; a joined jump ends the
        // stream `jump` frames earlier, so its end stays outside the inspected span too.
        let loud: Vec<usize> = output
            .windows(2)
            .enumerate()
            .take(output.len() - 400 - jump as usize)
            .skip(200)
            .filter(|(_, pair)| f64::from((pair[1] - pair[0]).abs()) > natural * 1.01)
            .map(|(index, _)| index)
            .collect();
        let spread = loud.last().zip(loud.first()).map_or(0, |(l, f)| l - f);
        let worst = loud
            .iter()
            .map(|&n| f64::from((output[n + 1] - output[n]).abs()) / natural)
            .fold(0.0, f64::max);
        println!(
            "jump {jump:.1} frames: {segments} segments, {joins} joins, cuts spread over \
             {spread} frames, worst step {worst:.2}x the tone's slope"
        );
        assert!(segments <= 2, "jump {jump:.1}: {segments} segments");
        assert_eq!(
            joins as u64,
            segments - 1,
            "jump {jump:.1}: a restart must sit at its pts"
        );
        if jump <= tolerance - 1.0 {
            assert_eq!(segments, 1, "jump {jump:.1} is within the snap tolerance");
            assert!(loud.is_empty(), "jump {jump:.1} cut the waveform");
        }
        if jump >= tolerance + 1.0 {
            assert_eq!(segments, 2, "jump {jump:.1} must restart once at its pts");
        }
        // One cut at most: the waveform is disturbed in a single place, a filter length long,
        // where the tone fades into the gap and restarts from silence. That single band-limited
        // cut measures at most 1.8x the tone's slope; stacked restarts step further.
        assert!(
            spread < 400,
            "jump {jump:.1}: cuts spread over {spread} frames"
        );
        assert!(
            worst < 2.5,
            "jump {jump:.1}: a join steps {worst:.2}x the tone's slope"
        );
    }
}

#[test]
fn seeks_and_timestamp_jumps_reuse_the_filter_table() {
    let mut audio = device(48_000, 2);
    let block = sine(44_100, 997.0, 0.5, 4 * 1_024);
    for seek in 0..5 {
        audio.reset(f64::from(seek) * 10.0);
        feed(&mut audio, &block, 44_100, 1, f64::from(seek) * 10.0, 1_024);
        // A 200 ms jump inside the same stream restarts the segment too.
        feed(
            &mut audio,
            &block,
            44_100,
            1,
            f64::from(seek) * 10.0 + 0.3,
            1_024,
        );
    }
    audio.finish();
    audio.reset(100.0);
    feed(&mut audio, &block, 44_100, 1, 100.0, 1_024);
    assert_eq!(audio.converter.designs, 1, "the filter table was rebuilt");
}

/// Feeds 400 blocks of 1024 frames at `rate` with millisecond timestamps as real WEB-DL
/// Matroska files carry them: the true time rounded to the millisecond, and every eighth block
/// stamped `late_ms` early (measured up to 2.67 ms in real episodes, never above 5 ms). Returns
/// the converter segments and the gaps or overlaps between queued blocks.
fn jittered_stamps(rate: u32, late_ms: f64) -> (u64, usize) {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    for index in 0..400 {
        let exact = (index * 1_024) as f64 / f64::from(rate);
        let mut stamp = (exact * 1_000.0).round();
        if index % 8 == 7 {
            stamp -= late_ms;
        }
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: rate,
                channels: 2,
                samples: vec![0.25; 2 * 1_024],
            },
            stamp / 1_000.0,
        );
    }
    audio.finish();
    let state = audio.state.lock().unwrap();
    let joins = state
        .blocks
        .iter()
        .zip(state.blocks.iter().skip(1))
        .filter(|(a, b)| a.0 + a.1 as i64 != b.0)
        .count();
    (audio.converter.segments, joins)
}

#[test]
fn millisecond_stamp_jitter_keeps_converted_audio_continuous() {
    // Boogiepop Phantom E01 (44.1 kHz AAC in Matroska): 674 restarts in one episode before.
    let (segments, joins) = jittered_stamps(44_100, 2.5);
    assert_eq!(segments, 1, "stamp jitter restarted the converter");
    assert_eq!(joins, 0, "stamp jitter cut the queue");
}

#[test]
fn millisecond_stamp_jitter_keeps_device_rate_audio_continuous() {
    // One Pace (48 kHz AAC in Matroska): stamps up to 2.67 ms off the sample count.
    let (segments, joins) = jittered_stamps(48_000, 2.67);
    assert_eq!(segments, 0, "device-rate input bypasses the converter");
    assert_eq!(joins, 0, "stamp jitter cut the queue");
}

#[test]
fn stereo_on_a_surround_device_feeds_only_the_front_pair() {
    let mut audio = device(48_000, 6);
    audio.reset(0.0);
    feed(&mut audio, &[0.5, -0.25].repeat(480), 48_000, 2, 0.0, 480);
    let output = drain(&audio, 480);
    for frame in output.chunks(6) {
        assert_eq!(frame, [0.5, -0.25, 0.0, 0.0, 0.0, 0.0]);
    }
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &[0.5; 480], 48_000, 1, 0.0, 480);
    let expected = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        drain(&audio, 480)
            .iter()
            .all(|&x| (x - expected).abs() < 1e-6),
        "mono feeds both fronts at -3 dB"
    );
}
