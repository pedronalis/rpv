//! Device-paced audio and an explicit silent clock when no output is available.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rpv_core::AudioFrame;
use rpv_resample::{Remix, Resampler, Wsola};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Hard cap on queued audio duration so a stalled or slow consumer cannot exhaust RAM.
const MAX_QUEUED_SECONDS: usize = 8;
/// Maximum software volume multiplier (150%). Boost above 1.0 uses [`soft_limit`].
pub const MAX_VOLUME: f32 = 1.5;

/// Smooth knee soft limiter applied only when gain > 1.0 (bit-exact passthrough <= 1.0).
pub fn soft_limit(sample: f32) -> f32 {
    let abs = sample.abs();
    if abs <= 0.85 {
        sample
    } else {
        let compressed = 0.85 + 0.145 * (1.0 - (-(abs - 0.85) / 0.145).exp());
        compressed.copysign(sample)
    }
}

#[inline]
fn apply_gain(sample: f32, gain: f32) -> f32 {
    let out = sample * gain;
    if gain > 1.0 { soft_limit(out) } else { out }
}

/// Zero-allocation linked RMS compressor for Night Mode.
#[derive(Clone, Debug)]
struct NightCompressor {
    rms_sq: f32,
    env_gain_db: f32,
    sample_rate: u32,
    alpha_rms: f32,
    alpha_attack: f32,
    alpha_release: f32,
}

impl Default for NightCompressor {
    fn default() -> Self {
        let mut c = Self {
            rms_sq: 0.0,
            env_gain_db: 0.0,
            sample_rate: 0,
            alpha_rms: 0.0,
            alpha_attack: 0.0,
            alpha_release: 0.0,
        };
        c.configure(48_000);
        c
    }
}

impl NightCompressor {
    fn configure(&mut self, rate: u32) {
        let rate = rate.max(1);
        if self.sample_rate == rate {
            return;
        }
        self.sample_rate = rate;
        let r = rate as f32;
        self.alpha_rms = 1.0 - (-1.0 / (0.050 * r)).exp();
        self.alpha_attack = 1.0 - (-1.0 / (0.010 * r)).exp();
        self.alpha_release = 1.0 - (-1.0 / (0.200 * r)).exp();
    }

    fn reset(&mut self) {
        self.rms_sq = 0.0;
        self.env_gain_db = 0.0;
    }

    /// Updates the linked envelope for one multi-channel frame and returns the linear gain.
    fn next_gain(&mut self, mean_sq: f32, rate: u32) -> f32 {
        self.configure(rate);
        self.rms_sq += self.alpha_rms * (mean_sq - self.rms_sq);
        let level_db = 10.0 * (self.rms_sq.max(1e-12)).log10();

        const THRESH_DB: f32 = -24.0;
        const RATIO: f32 = 4.0;
        const KNEE_DB: f32 = 6.0;
        const HALF_KNEE: f32 = KNEE_DB * 0.5;
        let gr_db = if level_db <= THRESH_DB - HALF_KNEE {
            0.0
        } else if level_db < THRESH_DB + HALF_KNEE {
            let x = level_db - (THRESH_DB - HALF_KNEE);
            (1.0 / RATIO - 1.0) * x * x / (2.0 * KNEE_DB)
        } else {
            (1.0 / RATIO - 1.0) * (level_db - THRESH_DB)
        };

        // Smoothly gate the +6 dB makeup gain to 0 dB between -45 dBFS and -55 dBFS.
        let makeup_db = if level_db <= -55.0 {
            0.0
        } else if level_db >= -45.0 {
            6.0
        } else {
            6.0 * (level_db + 55.0) / 10.0
        };

        let target_db = gr_db + makeup_db;
        let alpha = if target_db < self.env_gain_db {
            self.alpha_attack
        } else {
            self.alpha_release
        };
        self.env_gain_db += alpha * (target_db - self.env_gain_db);
        10.0_f32.powf(self.env_gain_db / 20.0)
    }
}

/// Zero-allocation median-5 + EMA (alpha = 0.1) filter for reported output latency.
#[derive(Clone, Copy, Debug)]
struct LatencyFilter {
    buf: [f64; 5],
    idx: usize,
    len: usize,
    ema: f64,
    primed: bool,
}

impl Default for LatencyFilter {
    fn default() -> Self {
        Self {
            buf: [0.0; 5],
            idx: 0,
            len: 0,
            ema: 0.0,
            primed: false,
        }
    }
}

impl LatencyFilter {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn push(&mut self, sample: f64) -> f64 {
        let v = if sample.is_finite() && sample > 0.0 {
            sample
        } else {
            0.0
        };
        self.buf[self.idx] = v;
        self.idx = (self.idx + 1) % self.buf.len();
        self.len = (self.len + 1).min(self.buf.len());
        let mut sorted = self.buf;
        let slice = &mut sorted[..self.len];
        for i in 1..slice.len() {
            let mut j = i;
            while j > 0 && slice[j - 1] > slice[j] {
                slice.swap(j - 1, j);
                j -= 1;
            }
        }
        let med = slice[slice.len() / 2];
        if !self.primed {
            self.ema = med;
            self.primed = true;
        } else {
            self.ema += 0.1 * (med - self.ema);
        }
        self.ema
    }
}

fn clamp_display_sync_speed(speed: f64) -> f64 {
    if !speed.is_finite() {
        return 1.0;
    }
    let s = speed.clamp(
        1.0 - crate::display_sync::MAX_SLEW_DEV,
        1.0 + crate::display_sync::MAX_SLEW_DEV,
    );
    if (s - 1.0).abs() < 1e-9 { 1.0 } else { s }
}

struct State {
    samples: VecDeque<f32>,
    blocks: VecDeque<(i64, usize)>,
    queued_end: Option<i64>,
    start: f64,
    played: u64,
    anchor: Instant,
    proof_pause: Option<Instant>,
    at_anchor: f64,
    latency: f64,
    latency_filtered: f64,
    latency_filter: LatencyFilter,
    display_sync_active: bool,
    display_sync_played: f64,
    display_sync_delay_s: f64,
    display_sync_speed: f64,
    rate: u32,
    channels: u16,
    output_epoch: u64,
    /// True only while [`Output`] owns a live `cpal::Stream`.
    has_output: bool,
    /// Playback speed factor (`0.25..=4.0`, `1.0` normal).
    speed: f64,
    /// Dynamic range compression for late-night listening.
    night_mode: bool,
    /// Smoothed wet mix (`0.0..=1.0`) slewed over `ramp_frames(rate)`.
    night_mix: f32,
    night: NightCompressor,
    paused: bool,
    stalled: bool,
    had_audio: bool,
    stopping: bool,
    volume: f32,
    muted: bool,
    initialized: bool,
    eof: bool,
    /// Bumped by every reset, so the decoder side drops converter state from before a seek.
    generation: u64,
    /// Output callbacks so far, for the watchdog that notices a stream gone silent.
    fills: u64,
    /// Output gain in steps of [`ramp_frames`]: it rises one step per frame of real sound after
    /// silence and falls one per frame on pause or stop, so the sound never jumps mid-wave.
    ramp: u32,
    /// Smoothed effective output gain (includes volume and mute) slewed over ~5 ms.
    gain: f32,
    /// The sound under way when a seek or reset flushed the queue, already faded to silence and
    /// scaled by the volume: the callback plays it before anything else, so a flush never cuts
    /// the wave mid-way.
    tail: Vec<f32>,
}

/// Frames the output gain takes to rise from silence to full or fall back: about 5 ms.
fn ramp_frames(rate: u32) -> u32 {
    (rate / 200).max(1)
}
pub struct Audio {
    state: Arc<Mutex<State>>,
    wake: Arc<Condvar>,
    display_sync_speed: Arc<AtomicU64>,
    _output: Option<Output>,
    pub rate: u32,
    pub channels: u16,
    output_epoch: u64,
    pub simulated: bool,
    converter: Converter,
}

/// Owns the output stream on its own thread and opens it again when it stops calling back. A cpal
/// ALSA stream whose poll returns POLLERR reports that in a loop, and one the sound server drops
/// just goes quiet; neither ever plays again, which froze the clock and with it the picture.
struct Output {
    state: Arc<Mutex<State>>,
    wake: Arc<Condvar>,
    thread: Option<std::thread::JoinHandle<()>>,
}
/// How long a stream that has played may go without a callback before it counts as broken; it
/// calls back about every 10 ms, paused or not.
const STALLED: Duration = Duration::from_secs(1);
/// A new stream gets this many [`STALLED`] spans for its first callback: a sink waking up is slow.
const FIRST_CALLBACK_SPANS: u32 = 5;
/// Release the PipeWire/ALSA output stream after staying paused this long so pause keeps zero
/// audio callbacks and zero `POLLERR` retries while quick Space toggles stay instant. Windows
/// keeps it two minutes: reopening a WASAPI device is a likely source of the click testers hear
/// on resume, but an open stream there also keeps the PC from sleeping.
const PAUSE_RELEASE: Duration = Duration::from_secs(if cfg!(windows) { 120 } else { 2 });
/// Longest a stopping output keeps its stream for the fade-out to reach the speaker.
const STOP_LIMIT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputAction {
    Keep,
    Release,
    Reopen,
}

fn pause_action(
    has_stream: bool,
    paused: bool,
    paused_since: &mut Option<Instant>,
    now: Instant,
) -> OutputAction {
    if paused {
        let since = *paused_since.get_or_insert(now);
        if has_stream && now.saturating_duration_since(since) >= PAUSE_RELEASE {
            OutputAction::Release
        } else {
            OutputAction::Keep
        }
    } else {
        *paused_since = None;
        if has_stream {
            OutputAction::Keep
        } else {
            OutputAction::Reopen
        }
    }
}

/// Re-anchors the timeline at `s.played` and remixes/resamples any queued blocks to the new
/// output device's `(new_rate, new_channels)` when a reopened stream changes configuration.
fn adapt_queued_samples(s: &mut State, new_rate: u32, new_channels: u16) {
    let old_rate = s.rate.max(1);
    let old_ch = s.channels.max(1) as usize;
    let new_rate = new_rate.max(1);
    let new_ch = new_channels.max(1) as usize;
    if old_rate == new_rate && old_ch == new_ch {
        return;
    }
    let old_played = i64::try_from(s.played).unwrap_or(i64::MAX);
    s.start += (s.played as f64 / f64::from(old_rate)) * s.speed;
    s.played = 0;

    let old_samples = std::mem::take(&mut s.samples);
    let old_blocks = std::mem::take(&mut s.blocks);
    let remix = Remix::from_mask(
        rpv_resample::remix::default_channel_mask(old_ch as u16),
        new_ch,
        true,
    )
    .ok();
    let mut cursor = 0usize;
    let mut new_end: Option<i64> = None;
    let mut remixed = Vec::new();
    let mut chunk_in = Vec::new();

    for (start, count) in old_blocks {
        let block_samples = count.saturating_mul(old_ch);
        let available = old_samples.len().saturating_sub(cursor).min(block_samples);
        let avail_frames = available / old_ch;
        let skip = if start < old_played {
            usize::try_from(old_played.saturating_sub(start))
                .unwrap_or(usize::MAX)
                .min(avail_frames)
        } else {
            0
        };
        let kept_frames = avail_frames.saturating_sub(skip);
        if kept_frames > 0 {
            let rel_start_old = start.saturating_add(skip as i64).saturating_sub(old_played);
            let rel_start_new =
                ((rel_start_old as f64) * f64::from(new_rate) / f64::from(old_rate)).round() as i64;
            let new_frames = ((kept_frames as u128) * u128::from(new_rate))
                .div_ceil(u128::from(old_rate))
                .max(1) as usize;
            let base_sample = cursor + skip * old_ch;
            chunk_in.clear();
            chunk_in.extend((0..kept_frames * old_ch).map(|k| old_samples[base_sample + k]));
            remixed.clear();
            if let Some(r) = &remix {
                let _ = r.process(&chunk_in, &mut remixed);
            } else {
                for f in 0..kept_frames {
                    for ch in 0..new_ch {
                        let v = if ch < old_ch {
                            chunk_in[f * old_ch + ch]
                        } else if ch == 1 && old_ch == 1 {
                            chunk_in[f * old_ch]
                        } else {
                            0.0
                        };
                        remixed.push(v);
                    }
                }
            }
            for out_f in 0..new_frames {
                let pos = out_f as f64 * f64::from(old_rate) / f64::from(new_rate);
                let a = (pos as usize).min(kept_frames.saturating_sub(1));
                let b = (a + 1).min(kept_frames.saturating_sub(1));
                let t = (pos - a as f64).clamp(0.0, 1.0) as f32;
                for ch in 0..new_ch {
                    let va = remixed[a * new_ch + ch];
                    let vb = remixed[b * new_ch + ch];
                    s.samples.push_back(va + (vb - va) * t);
                }
            }
            let block_start = match new_end {
                Some(end) if rel_start_new < end => end,
                _ => rel_start_new,
            };
            s.blocks.push_back((block_start, new_frames));
            new_end = Some(block_start.saturating_add(new_frames as i64));
        }
        cursor = cursor.saturating_add(available);
    }

    s.queued_end = new_end;
    s.display_sync_active = false;
    s.display_sync_played = 0.0;
    s.display_sync_delay_s = 0.0;
    s.display_sync_speed = 1.0;
    s.latency_filter.reset();
    s.latency_filtered = 0.0;
    s.rate = new_rate;
    s.channels = new_channels.max(1);
    s.output_epoch = s.output_epoch.wrapping_add(1);
}

fn advance_unbacked_clock(s: &mut State, now: Instant) {
    if s.has_output || s.paused || s.stalled || !s.initialized {
        return;
    }
    let dt = now.saturating_duration_since(s.anchor).as_secs_f64();
    if dt <= 0.0 {
        return;
    }
    let rate = f64::from(s.rate.max(1));
    let speed = s.speed.max(1e-6);
    let media_now = s.at_anchor + dt * speed;
    let target_played = (((media_now - s.start) / speed) * rate).floor().max(0.0) as u64;
    if target_played > s.played {
        s.played = target_played;
        let played_i64 = i64::try_from(s.played).unwrap_or(i64::MAX);
        let ch = usize::from(s.channels.max(1));
        while let Some(&(start, count)) = s.blocks.front() {
            if start >= played_i64 {
                break;
            }
            let diff = played_i64.saturating_sub(start);
            let skip = usize::try_from(diff).unwrap_or(usize::MAX).min(count);
            let drain_len = skip.saturating_mul(ch).min(s.samples.len());
            s.samples.drain(..drain_len);
            if skip == count {
                s.blocks.pop_front();
            } else {
                let block = s.blocks.front_mut().unwrap();
                block.0 = block.0.saturating_add(skip as i64);
                block.1 -= skip;
                break;
            }
        }
    }
    s.at_anchor = media_now;
    s.anchor = now;
}

/// Ensures `s.start + (s.played / rate) * s.speed >= s.at_anchor` when handing off from the
/// unbacked wall-clock anchor to a live output stream, preventing a sub-frame backward step.
fn align_played_to_anchor(s: &mut State) {
    if !s.initialized || s.paused {
        return;
    }
    let rate = f64::from(s.rate.max(1));
    let played_time = s.start + (s.played as f64 / rate) * s.speed;
    if played_time + 1e-12 < s.at_anchor {
        s.played = s.played.saturating_add(1);
        let played_i64 = i64::try_from(s.played).unwrap_or(i64::MAX);
        let ch = usize::from(s.channels.max(1));
        while let Some(&(start, count)) = s.blocks.front() {
            if start >= played_i64 {
                break;
            }
            let diff = played_i64.saturating_sub(start);
            let skip = usize::try_from(diff).unwrap_or(usize::MAX).min(count);
            let drain_len = skip.saturating_mul(ch).min(s.samples.len());
            s.samples.drain(..drain_len);
            if skip == count {
                s.blocks.pop_front();
            } else {
                let block = s.blocks.front_mut().unwrap();
                block.0 = block.0.saturating_add(skip as i64);
                block.1 -= skip;
                break;
            }
        }
    }
}

fn mark_output_lost(state: &Mutex<State>) {
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    let c = clock_locked_state(&s, false);
    s.has_output = false;
    s.latency = 0.0;
    s.at_anchor = c;
    s.anchor = Instant::now();
}

fn reserve_state_buffers(s: &mut State, rate: u32, channels: u16) {
    let ch = usize::from(channels.max(1));
    let tail_cap = (ramp_frames(rate) as usize).saturating_mul(ch);
    let cap_samples = MAX_QUEUED_SECONDS
        .saturating_mul(rate.max(1) as usize)
        .saturating_mul(ch)
        .saturating_add(tail_cap)
        .saturating_add((rate.max(1) as usize).saturating_mul(ch));
    if s.samples.capacity() < cap_samples {
        s.samples.reserve(cap_samples - s.samples.len());
    }
    if s.blocks.capacity() < 512 {
        s.blocks.reserve(512 - s.blocks.len());
    }
    if s.tail.capacity() < tail_cap {
        s.tail.reserve(tail_cap - s.tail.len());
    }
}

fn prepare_reconnected_stream(s: &mut State, new_rate: u32, new_channels: u16, now: Instant) {
    advance_unbacked_clock(s, now);
    adapt_queued_samples(s, new_rate, new_channels);
    reserve_state_buffers(s, new_rate, new_channels);
    // A new stream starts from silence.
    s.ramp = 0;
    s.tail.clear();
    s.latency = 0.0;
}

fn finish_reconnected_stream(s: &mut State, now: Instant) {
    advance_unbacked_clock(s, now);
    align_played_to_anchor(s);
    s.has_output = true;
}

fn pick_output_config(
    device: &cpal::Device,
) -> Result<(cpal::StreamConfig, cpal::SampleFormat), String> {
    let supported_rank = |f: cpal::SampleFormat| match f {
        cpal::SampleFormat::F32 => Some(5u8),
        cpal::SampleFormat::I32 => Some(4),
        cpal::SampleFormat::I24 => Some(3),
        cpal::SampleFormat::I16 => Some(2),
        cpal::SampleFormat::U16 => Some(1),
        _ => None,
    };
    if let Ok(default) = device.default_output_config() {
        let format = default.sample_format();
        if supported_rank(format).is_some() {
            return Ok((default.into(), format));
        }
    }
    let ranges = device
        .supported_output_configs()
        .map_err(|e| e.to_string())?;
    let mut best: Option<(u8, cpal::SupportedStreamConfigRange)> = None;
    for range in ranges {
        if let Some(rank) = supported_rank(range.sample_format())
            && best.as_ref().is_none_or(|(r, _)| rank > *r)
        {
            best = Some((rank, range));
        }
    }
    let (_, range) = best.ok_or_else(|| "no supported output format".to_string())?;
    let format = range.sample_format();
    let cfg = range.with_max_sample_rate();
    Ok((cfg.into(), format))
}

fn reopen_stream(
    config: &mut cpal::StreamConfig,
    format: &mut cpal::SampleFormat,
    state: &Arc<Mutex<State>>,
    wake: &Arc<Condvar>,
    invalidated: &Arc<AtomicBool>,
    display_sync_speed: &Arc<AtomicU64>,
) -> Option<cpal::Stream> {
    let mut failed = false;
    loop {
        let query = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| "no default output".to_string())
            .and_then(|d| pick_output_config(&d));
        let attempt = query.and_then(|(new_config, new_format)| {
            invalidated.store(false, Ordering::Release);
            let stream = build_stream(
                &new_config,
                new_format,
                state,
                wake,
                invalidated,
                display_sync_speed,
            )?;
            {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                prepare_reconnected_stream(
                    &mut s,
                    new_config.sample_rate,
                    new_config.channels,
                    Instant::now(),
                );
            }
            stream.play().map_err(|e| e.to_string())?;
            {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                finish_reconnected_stream(&mut s, Instant::now());
            }
            Ok((stream, new_config, new_format))
        });
        match attempt {
            Ok((stream, new_config, new_format)) => {
                *config = new_config;
                *format = new_format;
                return Some(stream);
            }
            Err(e) if !failed => {
                failed = true;
                eprintln!("rpv: saída de áudio não reabriu ({e}); tentando de novo");
            }
            Err(_) => {}
        }
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        advance_unbacked_clock(&mut s, Instant::now());
        if s.stopping || s.paused {
            return None;
        }
        let (mut ns, _) = wake
            .wait_timeout(s, Duration::from_millis(500))
            .unwrap_or_else(|e| e.into_inner());
        advance_unbacked_clock(&mut ns, Instant::now());
        if ns.stopping || ns.paused {
            return None;
        }
    }
}

impl Output {
    fn open(
        state: Arc<Mutex<State>>,
        wake: Arc<Condvar>,
        display_sync_speed: Arc<AtomicU64>,
    ) -> Result<(Self, u32, u16), Box<dyn std::error::Error>> {
        let (ready, opened) = mpsc::channel::<(u32, u16)>();
        let thread_state = state.clone();
        let thread_wake = wake.clone();
        let thread_sync_speed = display_sync_speed;
        let thread = std::thread::Builder::new()
            .name("rpv-audio".into())
            .spawn(move || {
                let invalidated = Arc::new(AtomicBool::new(false));
                let first = cpal::default_host()
                    .default_output_device()
                    .ok_or_else(|| "no default output".to_string())
                    .and_then(|d| pick_output_config(&d))
                    .and_then(|(config, format)| {
                        {
                            let mut s = thread_state.lock().unwrap_or_else(|e| e.into_inner());
                            s.rate = config.sample_rate;
                            s.channels = config.channels;
                            reserve_state_buffers(&mut s, config.sample_rate, config.channels);
                        }
                        let stream = build_stream(
                            &config,
                            format,
                            &thread_state,
                            &thread_wake,
                            &invalidated,
                            &thread_sync_speed,
                        )?;
                        Ok((stream, config, format))
                    });
                let (mut stream, mut config, mut format) = match first {
                    Ok((stream, config, format)) => {
                        {
                            let mut s = thread_state.lock().unwrap_or_else(|e| e.into_inner());
                            s.has_output = true;
                        }
                        let _ = ready.send((config.sample_rate, config.channels));
                        // The device starts with the first sound, not at open: a wireless
                        // headset that gets a second of silence first turns its radio down and
                        // pops when sound comes.
                        if !wait_for_first_sound(&thread_state, &thread_wake) {
                            mark_output_lost(&thread_state);
                            return;
                        }
                        if let Err(e) = stream.play() {
                            eprintln!("rpv: erro de áudio: {e}");
                            drop(stream);
                            mark_output_lost(&thread_state);
                            (None, config, format)
                        } else {
                            (Some(stream), config, format)
                        }
                    }
                    Err(e) => {
                        eprintln!("rpv: saída de áudio indisponível ({e}); tentando reconectar");
                        {
                            let mut s = thread_state.lock().unwrap_or_else(|e| e.into_inner());
                            s.rate = 48000;
                            s.channels = 2;
                            s.has_output = false;
                        }
                        let _ = ready.send((48000, 2));
                        let format = cpal::SampleFormat::F32;
                        let config = cpal::StreamConfig {
                            channels: 2,
                            sample_rate: 48000,
                            buffer_size: cpal::BufferSize::Default,
                        };
                        (None, config, format)
                    }
                };
                let fills = || thread_state.lock().unwrap_or_else(|e| e.into_inner()).fills;
                let mut seen = fills();
                let mut played = false;
                let mut silent = 0;
                let mut paused_since: Option<Instant> = None;
                loop {
                    let (is_paused, now_fills) = {
                        let mut s = thread_state.lock().unwrap_or_else(|e| e.into_inner());
                        while !s.stopping && s.paused && stream.is_none() {
                            s = thread_wake.wait(s).unwrap_or_else(|e| e.into_inner());
                        }
                        if s.stopping {
                            break;
                        }
                        let wait_for = if s.paused {
                            let since = *paused_since.get_or_insert_with(Instant::now);
                            PAUSE_RELEASE.saturating_sub(since.elapsed()).min(STALLED)
                        } else if stream.is_some() {
                            paused_since = None;
                            STALLED
                        } else {
                            Duration::ZERO
                        };
                        if !wait_for.is_zero() {
                            let (ns, _) = thread_wake
                                .wait_timeout(s, wait_for)
                                .unwrap_or_else(|e| e.into_inner());
                            s = ns;
                        }
                        if s.stopping {
                            break;
                        }
                        (s.paused, s.fills)
                    };
                    if invalidated.swap(false, Ordering::AcqRel) {
                        drop(stream.take());
                        mark_output_lost(&thread_state);
                        if !is_paused {
                            stream = reopen_stream(
                                &mut config,
                                &mut format,
                                &thread_state,
                                &thread_wake,
                                &invalidated,
                                &thread_sync_speed,
                            );
                            if stream.is_some() {
                                (seen, played, silent) = (fills(), false, 0);
                            }
                        }
                        continue;
                    }
                    match pause_action(
                        stream.is_some(),
                        is_paused,
                        &mut paused_since,
                        Instant::now(),
                    ) {
                        OutputAction::Release => {
                            drop(stream.take());
                            mark_output_lost(&thread_state);
                            continue;
                        }
                        OutputAction::Reopen => {
                            stream = reopen_stream(
                                &mut config,
                                &mut format,
                                &thread_state,
                                &thread_wake,
                                &invalidated,
                                &thread_sync_speed,
                            );
                            if stream.is_some() {
                                (seen, played, silent) = (fills(), false, 0);
                            }
                            continue;
                        }
                        OutputAction::Keep if is_paused => continue,
                        OutputAction::Keep => {}
                    }
                    if now_fills != seen {
                        (seen, played, silent) = (now_fills, true, 0);
                        continue;
                    }
                    silent += 1;
                    if silent < if played { 1 } else { FIRST_CALLBACK_SPANS } {
                        continue;
                    }
                    eprintln!("rpv: saída de áudio parada; reabrindo");
                    drop(stream.take());
                    mark_output_lost(&thread_state);
                    stream = reopen_stream(
                        &mut config,
                        &mut format,
                        &thread_state,
                        &thread_wake,
                        &invalidated,
                        &thread_sync_speed,
                    );
                    if stream.is_some() {
                        eprintln!("rpv: saída de áudio reaberta");
                        (seen, played, silent) = (fills(), false, 0);
                    }
                }
                // The callback ramps the sound down once it sees `stopping`; the stream goes after.
                if stream.is_some() {
                    wait_for_fade(&thread_state, &thread_wake);
                    drop(stream.take());
                    mark_output_lost(&thread_state);
                }
            })?;
        let (rate, channels) = opened.recv()?;
        let output = Self {
            state,
            wake,
            thread: Some(thread),
        };
        Ok((output, rate, channels))
    }
}
/// Returns once the callback has faded the sound out and the device has played the fade: its
/// buffer goes out when the next callback asks for more and reaches the speaker the device
/// latency after that. Neither ALSA nor WASAPI drains a dropped stream, so dropping it sooner
/// discards the fade. Never past [`STOP_LIMIT`], so a stalled callback cannot hold the thread.
fn wait_for_fade(state: &Mutex<State>, wake: &Condvar) {
    let deadline = Instant::now() + STOP_LIMIT;
    let nap = |s, until: Instant| {
        let left = until.saturating_duration_since(Instant::now());
        wake.wait_timeout(s, left.min(Duration::from_millis(5)))
            .unwrap_or_else(|e| e.into_inner())
            .0
    };
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    while (s.ramp > 0 || !s.tail.is_empty()) && Instant::now() < deadline {
        s = nap(s, deadline);
    }
    let faded = s.fills;
    while s.fills == faded && Instant::now() < deadline {
        s = nap(s, deadline);
    }
    let heard = Instant::now()
        .checked_add(Duration::from_secs_f64(s.latency.clamp(0.0, 1.0)))
        .map_or(deadline, |at| at.min(deadline));
    while Instant::now() < heard {
        s = nap(s, heard);
    }
}

/// Output threads still fading out after their [`Audio`] went, for the program's exit.
static STOPPING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Waits up to [`STOP_LIMIT`] for dropped outputs to finish their fade-out, so quitting does not
/// cut the sound mid-fade. Only the program's exit calls this; closing a file never waits.
pub fn wait_for_stopped_outputs() {
    let deadline = Instant::now() + STOP_LIMIT;
    let threads = std::mem::take(&mut *STOPPING.lock().unwrap_or_else(|e| e.into_inner()));
    for thread in threads {
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.stopping = true;
        }
        self.wake.notify_all();
        // Not joined: the thread waits for the fade-out before it drops the stream, and the
        // caller is often the UI thread. The program's exit waits for it.
        if let Some(thread) = self.thread.take() {
            let mut stopping = STOPPING.lock().unwrap_or_else(|e| e.into_inner());
            stopping.retain(|t| !t.is_finished());
            stopping.push(thread);
        }
    }
}
/// Builds a stream on the current default device without starting playback yet.
const CONSUMER_SCRATCH_FRAMES: usize = 4096;
const CONSUMER_RING_FRAMES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConsumerMode {
    Bypassed,
    Engaging { done: usize, total: usize },
    Active,
    Disengaging { done: usize, total: usize },
    UnityHold,
    RawDelay,
}

/// Pre-allocated, zero-RT-alloc consumer-side 1:1 micro-resampler driven by `DisplaySync`.
///
/// Runs `rpv_resample::Resampler::process` strictly outside `Mutex<State>`.
/// Fast-bypasses to untouched `fill()` when `DisplaySync` has not engaged (`Bypassed`).
struct ConsumerRateStage {
    rate: u32,
    channels: usize,
    resampler: Resampler,
    mode: ConsumerMode,
    generation: u64,
    speed: f64,
    in_pos_base: f64,
    in_scratch: Vec<f32>,
    out_scratch: Vec<f32>,
    out_ring: Vec<f32>,
    out_pos_ring: Vec<f64>,
    out_head: usize,
    out_len: usize,
    raw_ring: Vec<f32>,
    raw_pos_ring: Vec<f64>,
    raw_head: usize,
    raw_len: usize,
    radius: usize,
}

impl ConsumerRateStage {
    fn new(rate: u32, channels: u16) -> Option<Self> {
        let ch = usize::from(channels.max(1));
        let mut resampler = Resampler::new(rate, rate, ch).ok()?;
        let radius = resampler.group_delay_frames().round() as usize;
        let mut in_scratch = vec![0.0f32; CONSUMER_SCRATCH_FRAMES * ch];
        let mut out_scratch = Vec::with_capacity(CONSUMER_SCRATCH_FRAMES * ch);
        // Warm internal filter history capacity outside the RT callback so `process` never allocates.
        let _ = resampler.process(&in_scratch, &mut out_scratch);
        in_scratch.clear();
        out_scratch.clear();
        resampler.reset();
        Some(Self {
            rate,
            channels: ch,
            resampler,
            mode: ConsumerMode::Bypassed,
            generation: 0,
            speed: 1.0,
            in_pos_base: 0.0,
            in_scratch,
            out_scratch,
            out_ring: vec![0.0f32; CONSUMER_RING_FRAMES * ch],
            out_pos_ring: vec![0.0f64; CONSUMER_RING_FRAMES],
            out_head: 0,
            out_len: 0,
            raw_ring: vec![0.0f32; CONSUMER_RING_FRAMES * ch],
            raw_pos_ring: vec![0.0f64; CONSUMER_RING_FRAMES],
            raw_head: 0,
            raw_len: 0,
            radius,
        })
    }

    fn is_bypassed(&self) -> bool {
        self.mode == ConsumerMode::Bypassed
    }

    fn reset(&mut self) {
        self.resampler.reset();
        self.mode = ConsumerMode::Bypassed;
        self.speed = 1.0;
        self.in_pos_base = 0.0;
        self.in_scratch.clear();
        self.out_scratch.clear();
        self.out_head = 0;
        self.out_len = 0;
        self.raw_head = 0;
        self.raw_len = 0;
    }

    fn out_pop(&mut self, dst: &mut [f32]) -> Option<f64> {
        if self.out_len == 0 {
            return None;
        }
        let ch = self.channels;
        let idx = self.out_head;
        dst.copy_from_slice(&self.out_ring[idx * ch..(idx + 1) * ch]);
        let pos = self.out_pos_ring[idx];
        self.out_head = (self.out_head + 1) % CONSUMER_RING_FRAMES;
        self.out_len -= 1;
        Some(pos)
    }

    fn raw_push_scratch(&mut self, first_played: u64) {
        let ch = self.channels;
        let samples = &self.in_scratch;
        let frames = samples.len() / ch;
        for i in 0..frames {
            if self.raw_len >= CONSUMER_RING_FRAMES {
                break;
            }
            let idx = (self.raw_head + self.raw_len) % CONSUMER_RING_FRAMES;
            self.raw_ring[idx * ch..(idx + 1) * ch].copy_from_slice(&samples[i * ch..(i + 1) * ch]);
            self.raw_pos_ring[idx] = (first_played + i as u64) as f64;
            self.raw_len += 1;
        }
    }

    fn raw_pop(&mut self, dst: &mut [f32]) -> Option<f64> {
        if self.raw_len == 0 {
            return None;
        }
        let ch = self.channels;
        let idx = self.raw_head;
        dst.copy_from_slice(&self.raw_ring[idx * ch..(idx + 1) * ch]);
        let pos = self.raw_pos_ring[idx];
        self.raw_head = (self.raw_head + 1) % CONSUMER_RING_FRAMES;
        self.raw_len -= 1;
        Some(pos)
    }

    fn feed_resampler(&mut self, raw: &[f32]) {
        let pos_before = self.in_pos_base + self.resampler.input_position();
        let step = self.resampler.step();
        self.out_scratch.clear();
        if self.resampler.process(raw, &mut self.out_scratch).is_ok() {
            let ch = self.channels;
            let n = self.out_scratch.len() / ch;
            let buf = &self.out_scratch;
            for i in 0..n {
                if self.out_len >= CONSUMER_RING_FRAMES {
                    break;
                }
                let idx = (self.out_head + self.out_len) % CONSUMER_RING_FRAMES;
                self.out_ring[idx * ch..(idx + 1) * ch].copy_from_slice(&buf[i * ch..(i + 1) * ch]);
                self.out_pos_ring[idx] = pos_before + i as f64 * step;
                self.out_len += 1;
            }
        }
        self.out_scratch.clear();
    }

    fn render<T: cpal::SizedSample + cpal::FromSample<f32>>(
        &mut self,
        data: &mut [T],
        shared: &Mutex<State>,
        target_speed: f64,
        latency: f64,
    ) {
        let ch = self.channels;
        let total_out = data.len() / ch;
        if total_out == 0 {
            return;
        }
        let target_speed = clamp_display_sync_speed(target_speed);
        let target_nominal = (target_speed - 1.0).abs() < 1e-9;

        // Lock #1: fast bypass or pull raw frames into `in_scratch` without holding lock during DSP.
        let (start_played, end_played, generation) = {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if self.generation != s.generation {
                self.generation = s.generation;
                self.reset();
            }
            let bypass_now = s.paused
                || s.stalled
                || s.stopping
                || !s.tail.is_empty()
                || (s.eof && s.samples.is_empty())
                || (self.is_bypassed() && target_nominal)
                || total_out > CONSUMER_SCRATCH_FRAMES / 2;
            if bypass_now {
                if !self.is_bypassed() {
                    self.reset();
                }
                s.display_sync_active = false;
                s.display_sync_played = 0.0;
                s.display_sync_delay_s = 0.0;
                s.display_sync_speed = 1.0;
                s.latency_filtered = s.latency_filter.push(latency);
                fill_inner(data, &mut s, self.rate, self.channels as u16, latency, true);
                return;
            }
            s.fills += 1;
            s.latency = latency;
            s.latency_filtered = s.latency_filter.push(latency);
            let start_played = s.played;

            let need_in = match self.mode {
                ConsumerMode::Bypassed => {
                    (total_out + self.radius + 16).min(CONSUMER_SCRATCH_FRAMES)
                }
                ConsumerMode::Engaging { .. } | ConsumerMode::Disengaging { .. } => {
                    let deficit = total_out.saturating_sub(self.out_len);
                    let raw_needed = if deficit == 0 {
                        0
                    } else {
                        ((deficit as f64 * target_speed).ceil() as usize + 8)
                            .min(CONSUMER_SCRATCH_FRAMES)
                    };
                    let room = CONSUMER_RING_FRAMES.saturating_sub(self.out_len + 64);
                    let max_by_raw = CONSUMER_RING_FRAMES.saturating_sub(self.raw_len);
                    raw_needed.min(room).min(max_by_raw)
                }
                ConsumerMode::Active | ConsumerMode::UnityHold => {
                    let deficit = total_out.saturating_sub(self.out_len);
                    let raw_needed = if deficit == 0 {
                        0
                    } else {
                        ((deficit as f64 * target_speed).ceil() as usize + 8)
                            .min(CONSUMER_SCRATCH_FRAMES)
                    };
                    let room = CONSUMER_RING_FRAMES.saturating_sub(self.out_len + 64);
                    if self.mode == ConsumerMode::UnityHold && target_nominal {
                        raw_needed
                            .min(room)
                            .min(CONSUMER_RING_FRAMES.saturating_sub(self.raw_len))
                    } else {
                        raw_needed.min(room)
                    }
                }
                ConsumerMode::RawDelay => {
                    if target_nominal {
                        total_out
                            .saturating_sub(self.raw_len)
                            .min(CONSUMER_SCRATCH_FRAMES)
                    } else {
                        total_out.min(CONSUMER_RING_FRAMES.saturating_sub(self.raw_len))
                    }
                }
            };
            self.in_scratch.clear();
            self.in_scratch.resize(need_in * ch, 0.0);
            if need_in > 0 {
                fill_inner(
                    &mut self.in_scratch,
                    &mut s,
                    self.rate,
                    self.channels as u16,
                    latency,
                    false,
                );
            }
            (start_played, s.played, s.generation)
        };

        // DSP & crossfade run strictly outside `Mutex<State>`.
        let steps = ramp_frames(self.rate) as usize;
        let pulled_frames = self.in_scratch.len() / ch;
        let advanced = end_played.saturating_sub(start_played);
        if (pulled_frames as u64) > advanced {
            // Underrun silence inserted by `fill_inner` must not push `display_sync_played` ahead of `s.played`.
            self.in_pos_base -= (pulled_frames as u64 - advanced) as f64;
        }
        let mut eff_speed = if target_nominal { 1.0 } else { target_speed };

        if self.mode == ConsumerMode::Bypassed {
            self.resampler.reset();
            self.in_pos_base = start_played as f64;
            if (pulled_frames as u64) > advanced {
                self.in_pos_base -= (pulled_frames as u64 - advanced) as f64;
            }
            self.out_head = 0;
            self.out_len = 0;
            self.raw_head = 0;
            self.raw_len = 0;
            self.speed = target_speed;
            // CRITICAL SIGN: `step = (in_rate / out_rate) / scale`, so `scale = 1.0 / speed`.
            let _ = self.resampler.set_rate_scale(1.0 / self.speed);
            self.raw_push_scratch(start_played);
            let raw = std::mem::take(&mut self.in_scratch);
            self.feed_resampler(&raw);
            self.in_scratch = raw;
            self.mode = ConsumerMode::Engaging {
                done: 0,
                total: steps,
            };
        } else if self.mode == ConsumerMode::RawDelay {
            self.raw_push_scratch(start_played);
            if !target_nominal {
                // Re-engage from the queued raw frames with zero skip.
                self.resampler.reset();
                self.out_head = 0;
                self.out_len = 0;
                self.in_pos_base = self.raw_pos_ring[self.raw_head];
                self.speed = target_speed;
                let _ = self.resampler.set_rate_scale(1.0 / self.speed);
                let mut tmp = std::mem::take(&mut self.in_scratch);
                tmp.clear();
                let n = self.raw_len;
                for i in 0..n {
                    let idx = (self.raw_head + i) % CONSUMER_RING_FRAMES;
                    tmp.extend_from_slice(&self.raw_ring[idx * ch..(idx + 1) * ch]);
                }
                self.feed_resampler(&tmp);
                self.in_scratch = tmp;
                self.mode = ConsumerMode::Engaging {
                    done: 0,
                    total: steps,
                };
            }
        } else {
            if !target_nominal {
                if (target_speed - self.speed).abs() > 1e-12 {
                    self.speed = target_speed;
                    let _ = self.resampler.set_rate_scale(1.0 / self.speed);
                }
                if matches!(
                    self.mode,
                    ConsumerMode::Disengaging { .. } | ConsumerMode::UnityHold
                ) {
                    self.mode = ConsumerMode::Active;
                }
            } else if matches!(
                self.mode,
                ConsumerMode::Active | ConsumerMode::Engaging { .. } | ConsumerMode::UnityHold
            ) {
                self.speed = 1.0;
                let _ = self.resampler.set_rate_scale(1.0);
                self.mode = ConsumerMode::Disengaging {
                    done: 0,
                    total: steps,
                };
            }
            if pulled_frames > 0 {
                if matches!(
                    self.mode,
                    ConsumerMode::Engaging { .. } | ConsumerMode::Disengaging { .. }
                ) {
                    self.raw_push_scratch(start_played);
                }
                let raw = std::mem::take(&mut self.in_scratch);
                self.feed_resampler(&raw);
                self.in_scratch = raw;
            }
        }

        let mut dry_frame = [0.0f32; 32];
        let mut wet_frame = [0.0f32; 32];
        let mut first_pos: Option<f64> = None;
        let mut last_pos: f64 = start_played as f64;
        let dry_slice = &mut dry_frame[..ch.min(32)];
        let wet_slice = &mut wet_frame[..ch.min(32)];

        for out_i in 0..total_out {
            let (pos, use_samples): (f64, &[f32]) = match self.mode {
                ConsumerMode::Engaging { done, total } => {
                    let dp = self.raw_pop(dry_slice).unwrap_or(last_pos);
                    let wp = self.out_pop(wet_slice).unwrap_or(dp);
                    let mix = ((done + 1) as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                    for c in 0..dry_slice.len() {
                        wet_slice[c] = dry_slice[c] * (1.0 - mix) + wet_slice[c] * mix;
                    }
                    if done + 1 >= total {
                        self.mode = ConsumerMode::Active;
                        self.raw_head = 0;
                        self.raw_len = 0;
                    } else {
                        self.mode = ConsumerMode::Engaging {
                            done: done + 1,
                            total,
                        };
                    }
                    (wp, wet_slice)
                }
                ConsumerMode::Active => {
                    let wp = self.out_pop(wet_slice).unwrap_or(last_pos);
                    (wp, wet_slice)
                }
                ConsumerMode::UnityHold => {
                    eff_speed = 1.0;
                    if let Some(wp) = self.out_pop(wet_slice) {
                        (wp, wet_slice)
                    } else if let Some(dp) = self.raw_pop(dry_slice) {
                        if target_nominal && self.raw_len == 0 {
                            self.mode = ConsumerMode::Bypassed;
                        } else {
                            self.mode = ConsumerMode::RawDelay;
                        }
                        (dp, dry_slice)
                    } else {
                        if target_nominal {
                            self.mode = ConsumerMode::Bypassed;
                        }
                        wet_slice.fill(0.0);
                        (last_pos, wet_slice)
                    }
                }
                ConsumerMode::Disengaging { done, total } => {
                    let out_p = (self.out_len > 0).then(|| self.out_pos_ring[self.out_head]);
                    let raw_p = (self.raw_len > 0).then(|| self.raw_pos_ring[self.raw_head]);
                    match (out_p, raw_p) {
                        (Some(op), Some(rp)) if op + 0.5 < rp => {
                            let wp = self.out_pop(wet_slice).unwrap_or(last_pos);
                            (wp, wet_slice)
                        }
                        (Some(op), Some(_)) => {
                            while self.raw_len > 0 && self.raw_pos_ring[self.raw_head] + 0.5 < op {
                                let _ = self.raw_pop(dry_slice);
                            }
                            let wp = self.out_pop(wet_slice).unwrap_or(last_pos);
                            if self.raw_len > 0 {
                                let _ = self.raw_pop(dry_slice);
                                let mix = ((done + 1) as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                                for c in 0..dry_slice.len() {
                                    wet_slice[c] = wet_slice[c] * (1.0 - mix) + dry_slice[c] * mix;
                                }
                                if done + 1 >= total {
                                    self.mode = ConsumerMode::RawDelay;
                                    self.out_head = 0;
                                    self.out_len = 0;
                                    self.resampler.reset();
                                    eff_speed = 1.0;
                                } else {
                                    self.mode = ConsumerMode::Disengaging {
                                        done: done + 1,
                                        total,
                                    };
                                }
                            }
                            (wp, wet_slice)
                        }
                        (Some(_), None) => {
                            let wp = self.out_pop(wet_slice).unwrap_or(last_pos);
                            (wp, wet_slice)
                        }
                        (None, Some(_)) => {
                            let dp = self.raw_pop(dry_slice).unwrap_or(last_pos);
                            self.mode = ConsumerMode::RawDelay;
                            self.out_head = 0;
                            self.out_len = 0;
                            self.resampler.reset();
                            eff_speed = 1.0;
                            (dp, dry_slice)
                        }
                        (None, None) => {
                            if target_nominal {
                                self.mode = ConsumerMode::Bypassed;
                                self.raw_head = 0;
                                self.out_head = 0;
                                self.out_len = 0;
                                self.resampler.reset();
                            }
                            wet_slice.fill(0.0);
                            (last_pos, wet_slice)
                        }
                    }
                }
                ConsumerMode::RawDelay => {
                    eff_speed = 1.0;
                    if let Some(dp) = self.raw_pop(dry_slice) {
                        if target_nominal && self.raw_len == 0 {
                            self.mode = ConsumerMode::Bypassed;
                            self.raw_head = 0;
                            self.out_head = 0;
                            self.out_len = 0;
                        }
                        (dp, dry_slice)
                    } else if let Some(wp) = self.out_pop(wet_slice) {
                        (wp, wet_slice)
                    } else {
                        if target_nominal {
                            self.mode = ConsumerMode::Bypassed;
                            self.raw_head = 0;
                            self.out_head = 0;
                            self.out_len = 0;
                        }
                        dry_slice.fill(0.0);
                        (last_pos, dry_slice)
                    }
                }
                ConsumerMode::Bypassed => {
                    let dp = self.raw_pop(dry_slice).unwrap_or(last_pos);
                    (dp, dry_slice)
                }
            };
            if first_pos.is_none() {
                first_pos = Some(pos);
            }
            last_pos = pos + eff_speed;
            for (c, &v) in use_samples.iter().enumerate() {
                data[out_i * ch + c] = T::from_sample(v);
            }
            if ch > 32 {
                for c in 32..ch {
                    data[out_i * ch + c] = T::from_sample(0.0);
                }
            }
        }
        let start_pos = first_pos.unwrap_or(start_played as f64);
        // `out_pos_ring` is already centered on the sinc kernel output.
        let delay_s = 0.0;

        // Lock #2: publish exact emitted input position & anchor matching `fill()`'s convention.
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        if s.generation == generation {
            if self.mode == ConsumerMode::Bypassed && target_nominal {
                s.display_sync_active = false;
                s.display_sync_played = 0.0;
                s.display_sync_delay_s = 0.0;
                s.display_sync_speed = 1.0;
            } else {
                s.display_sync_active = true;
                s.display_sync_played = last_pos;
                s.display_sync_delay_s = delay_s;
                s.display_sync_speed = eff_speed;
            }
            s.at_anchor = s.start + (start_pos / f64::from(self.rate.max(1))) * s.speed;
            s.anchor = Instant::now();
        }
    }
}

fn build_stream(
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    state: &Arc<Mutex<State>>,
    wake: &Arc<Condvar>,
    invalidated: &Arc<AtomicBool>,
    display_sync_speed: &Arc<AtomicU64>,
) -> Result<cpal::Stream, String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no default output")?;
    let rate = config.sample_rate;
    let channels = config.channels;
    // A broken ALSA stream repeats its error in a tight loop until the watchdog replaces it.
    let mut reported = false;
    let err_invalidated = invalidated.clone();
    let err_wake = wake.clone();
    let error = move |e: cpal::Error| {
        let kind = e.kind();
        let underrun = matches!(kind, cpal::ErrorKind::Xrun);
        if matches!(
            kind,
            cpal::ErrorKind::StreamInvalidated
                | cpal::ErrorKind::DeviceNotAvailable
                | cpal::ErrorKind::HostUnavailable
        ) {
            err_invalidated.store(true, Ordering::Release);
            err_wake.notify_all();
        }
        if underrun || !reported {
            reported |= !underrun;
            eprintln!("rpv: erro de áudio: {e}");
        }
    };
    macro_rules! stream {
        ($ty:ty) => {{
            let shared = state.clone();
            let sync_speed = display_sync_speed.clone();
            let mut stage = ConsumerRateStage::new(rate, channels);
            device.build_output_stream(
                *config,
                move |data: &mut [$ty], info: &cpal::OutputCallbackInfo| {
                    let latency = info
                        .timestamp()
                        .playback
                        .duration_since(info.timestamp().callback)
                        .as_secs_f64();
                    let target_speed = f64::from_bits(sync_speed.load(Ordering::Acquire));
                    if let Some(st) = stage.as_mut() {
                        st.render(data, &shared, target_speed, latency);
                    } else {
                        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                        fill(data, &mut state, rate, channels, latency);
                    }
                },
                error,
                None,
            )
        }};
    }
    match format {
        cpal::SampleFormat::F32 => stream!(f32),
        cpal::SampleFormat::I32 => stream!(i32),
        cpal::SampleFormat::I24 => stream!(cpal::I24),
        cpal::SampleFormat::I16 => stream!(i16),
        cpal::SampleFormat::U16 => stream!(u16),
        other => return Err(format!("unsupported device format {other}")),
    }
    .map_err(|e| e.to_string())
}

/// Waits until the player plays queued sound; false when the output stops first. Playing
/// with nothing queued for `SILENT_START` (a track starting late, a resume past the audio's
/// end) or at the stream's end starts the device anyway: the clock only moves with it.
fn wait_for_first_sound(state: &Mutex<State>, wake: &Condvar) -> bool {
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    let mut playing_since: Option<Instant> = None;
    loop {
        if s.stopping {
            return false;
        }
        if first_sound(&s) || (!s.paused && s.eof) {
            return true;
        }
        if s.paused {
            playing_since = None;
        } else if playing_since.get_or_insert_with(Instant::now).elapsed() >= SILENT_START {
            return true;
        }
        // Enqueueing does not signal the condition variable: a short nap finds it.
        s = wake
            .wait_timeout(s, Duration::from_millis(5))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// How long the player may play with no sound queued before the device starts in silence.
const SILENT_START: Duration = Duration::from_millis(250);

/// The moment the output device starts: the player plays and sound is queued.
fn first_sound(s: &State) -> bool {
    !s.paused && !s.samples.is_empty()
}

/// Converts decoded audio to the device layout and rate on the decoder thread, outside the lock
/// the output callback takes. Buffers are reused across blocks.
#[derive(Default)]
struct Converter {
    segment: Option<Segment>,
    mapped: Vec<f32>,
    tail: Vec<f32>,
    converted: Vec<f32>,
    /// Cached speaker-layout remix matrix for `(in_mask, out_channels)`.
    remix: Option<(u64, usize, Remix)>,
    /// Filter tables designed so far; seeks and timestamp jumps must reuse them.
    designs: u64,
    /// Converter segments started so far.
    segments: u64,
    /// The last segment's converter, reset and reused when the next segment has the same rates.
    spare: Option<Resampler>,
    /// The last segment's WSOLA stretcher, reset and reused when rate and channels match.
    spare_wsola: Option<Wsola>,
    resamp_tail: Vec<f32>,
}
impl Converter {
    /// Starts a segment, reusing the spare converter's filter table and WSOLA when they match.
    fn start(&mut self, generation: u64, in_rate: u32, out_rate: u32, channels: usize, speed: f64) {
        let kind = if in_rate == out_rate {
            Kind::Identity { output_frames: 0 }
        } else {
            let reused = self.spare.take().filter(|spare| {
                spare.input_rate() == in_rate
                    && spare.output_rate() == out_rate
                    && spare.channels() == channels
            });
            match reused {
                Some(mut resampler) => {
                    resampler.reset();
                    Kind::Sinc(resampler)
                }
                None => match Resampler::new(in_rate, out_rate, channels) {
                    Ok(resampler) => {
                        self.designs += 1;
                        Kind::Sinc(resampler)
                    }
                    Err(_) => Kind::Linear { output_frames: 0 },
                },
            }
        };
        let wsola = if (speed - 1.0).abs() >= 1e-4 {
            let reused = self
                .spare_wsola
                .take()
                .filter(|spare| spare.sample_rate() == out_rate && spare.channels() == channels);
            match reused {
                Some(mut w) => {
                    w.reset();
                    let _ = w.set_tempo(speed);
                    Some(w)
                }
                None => Wsola::new(out_rate, channels, speed).ok(),
            }
        } else {
            None
        };
        self.segments += 1;
        self.segment = Some(Segment {
            generation,
            in_rate,
            speed,
            input_frames: 0,
            kind,
            wsola,
            resamp_buf: Vec::new(),
        });
    }
    /// Ends the current segment and keeps its converter/WSOLA as spares. With `flush`, first
    /// appends to `tail` the frames still owed for the input received, as if it fell silent.
    fn retire(&mut self, flush: bool) {
        let Some(mut segment) = self.segment.take() else {
            return;
        };
        self.resamp_tail.clear();
        if let Kind::Sinc(mut resampler) = segment.kind {
            if flush && let Err(e) = resampler.finish(&mut self.resamp_tail) {
                eprintln!("rpv: erro na conversão de taxa de áudio: {e}");
            }
            self.spare = Some(resampler);
        }
        if let Some(mut wsola) = segment.wsola.take() {
            if flush {
                if !self.resamp_tail.is_empty()
                    && let Err(e) = wsola.process(&self.resamp_tail, &mut self.tail)
                {
                    eprintln!("rpv: erro no ajuste de velocidade de áudio: {e}");
                }
                if let Err(e) = wsola.finish(&mut self.tail) {
                    eprintln!("rpv: erro ao finalizar ajuste de velocidade de áudio: {e}");
                }
            }
            self.spare_wsola = Some(wsola);
        } else if flush && !self.resamp_tail.is_empty() {
            self.tail.extend_from_slice(&self.resamp_tail);
        }
    }
}

/// One continuous run of input at one sample rate and speed, converted from a fresh state.
///
/// Output frame `n` of a segment represents the same media time as input frame
/// `n * in_rate * speed / out_rate`: the windowed-sinc kernel is symmetric and WSOLA preserves
/// pitch while stretching duration. The frames still owed for input already received are the
/// segment's lag; `finish` or a flush emits them.
struct Segment {
    generation: u64,
    in_rate: u32,
    speed: f64,
    input_frames: u64,
    kind: Kind,
    wsola: Option<Wsola>,
    resamp_buf: Vec<f32>,
}
enum Kind {
    /// Same input and output sample rate (used when WSOLA runs without rate conversion).
    Identity {
        output_frames: u64,
    },
    Sinc(Resampler),
    /// Rates or channel counts outside the windowed-sinc design keep linear interpolation.
    Linear {
        output_frames: u64,
    },
}
impl Segment {
    fn emitted(&self) -> u64 {
        if let Some(wsola) = &self.wsola {
            wsola.output_frames()
        } else {
            match &self.kind {
                Kind::Identity { output_frames } => *output_frames,
                Kind::Sinc(resampler) => resampler.output_frames(),
                Kind::Linear { output_frames } => *output_frames,
            }
        }
    }
    /// Device frames between the end of the converted output and the next input frame.
    fn lag(&self, out_rate: u32) -> f64 {
        self.input_frames as f64 * f64::from(out_rate) / (f64::from(self.in_rate) * self.speed)
            - self.emitted() as f64
    }
    fn process(&mut self, input: &[f32], channels: usize, out_rate: u32, output: &mut Vec<f32>) {
        let frames = input.len() / channels;
        if let Some(wsola) = self.wsola.as_mut() {
            let resamp_out = match &mut self.kind {
                Kind::Identity { output_frames } => {
                    *output_frames += frames as u64;
                    input
                }
                Kind::Sinc(resampler) => {
                    self.resamp_buf.clear();
                    if let Err(e) = resampler.process(input, &mut self.resamp_buf) {
                        eprintln!("rpv: erro na conversão de taxa de áudio: {e}");
                    }
                    &self.resamp_buf
                }
                Kind::Linear { output_frames } => {
                    self.resamp_buf.clear();
                    let previous = self.input_frames;
                    let end =
                        (previous + frames as u64) * u64::from(out_rate) / u64::from(self.in_rate);
                    for index in *output_frames..end {
                        let pos = (index as f64 * f64::from(self.in_rate) / f64::from(out_rate)
                            - previous as f64)
                            .max(0.0);
                        let a = (pos as usize).min(frames.saturating_sub(1));
                        let b = (a + 1).min(frames.saturating_sub(1));
                        let t = (pos - a as f64).clamp(0.0, 1.0) as f32;
                        for channel in 0..channels {
                            let x = input[a * channels + channel];
                            let y = input[b * channels + channel];
                            self.resamp_buf.push(x + (y - x) * t);
                        }
                    }
                    *output_frames = end;
                    &self.resamp_buf
                }
            };
            if !resamp_out.is_empty()
                && let Err(e) = wsola.process(resamp_out, output)
            {
                eprintln!("rpv: erro no ajuste de velocidade de áudio: {e}");
            }
            self.input_frames += frames as u64;
            return;
        }
        match &mut self.kind {
            Kind::Identity { output_frames } => {
                output.extend_from_slice(input);
                *output_frames += frames as u64;
            }
            Kind::Sinc(resampler) => {
                if let Err(e) = resampler.process(input, output) {
                    eprintln!("rpv: erro na conversão de taxa de áudio: {e}");
                }
            }
            Kind::Linear { output_frames } => {
                let previous = self.input_frames;
                let end =
                    (previous + frames as u64) * u64::from(out_rate) / u64::from(self.in_rate);
                for index in *output_frames..end {
                    let pos = (index as f64 * f64::from(self.in_rate) / f64::from(out_rate)
                        - previous as f64)
                        .max(0.0);
                    let a = (pos as usize).min(frames.saturating_sub(1));
                    let b = (a + 1).min(frames.saturating_sub(1));
                    let t = (pos - a as f64).clamp(0.0, 1.0) as f32;
                    for channel in 0..channels {
                        let x = input[a * channels + channel];
                        let y = input[b * channels + channel];
                        output.push(x + (y - x) * t);
                    }
                }
                *output_frames = end;
            }
        }
        self.input_frames += frames as u64;
    }
}

/// Device frames within which a block's timestamp counts as continuing the queue: 5 ms.
///
/// Matroska stamps audio in whole milliseconds, and real WEB-DL episodes carry stamps up to
/// 2.67 ms off their sample count (never above 5 ms in the eight tracks measured on 11/11).
/// Honouring that jitter cut the queue, or restarted the converter, about every two seconds.
/// Real discontinuities are larger; a drifting clock is corrected in steps of at most 5 ms.
fn join_tolerance(rate: u32) -> u32 {
    rate / 200
}

// Some remuxers stamp a group of complete blocks late, then immediately
// return to the sample timeline. Only repair a gap after that confirmation,
// while all affected blocks are still queued. A lasting gap stays intact.
fn join_transient_gap(s: &mut State, next: i64) {
    let n = s.blocks.len();
    let tolerance = u64::from(join_tolerance(s.rate));
    if n < 2
        || s.queued_end
            .is_none_or(|end| end <= next || end.abs_diff(next) <= tolerance)
    {
        return;
    }
    for first in (n.saturating_sub(16).max(1)..n).rev() {
        let (prev, len) = s.blocks[first - 1];
        let start = prev.saturating_add(len as i64);
        let gap = s.blocks[first].0.saturating_sub(start);
        if gap <= tolerance as i64 || gap > i64::from(s.rate) / 25 || start < s.played as i64 {
            continue;
        }
        let mut end = start;
        for block in s.blocks.range(first..n) {
            end = end.saturating_add(block.1 as i64);
        }
        if end.abs_diff(next) <= tolerance {
            let mut at = start;
            for block in s.blocks.range_mut(first..n) {
                block.0 = at;
                at = at.saturating_add(block.1 as i64);
            }
            s.queued_end = Some(end);
            break;
        }
    }
}

/// Queues device frames starting at device frame `start` of the timeline, capped at
/// [`MAX_QUEUED_SECONDS`] so a stalled consumer cannot accumulate unbounded audio in RAM.
fn push(s: &mut State, start: i64, samples: &[f32], channels: usize) {
    let ch = channels.max(1);
    let count = samples.len() / ch;
    if count == 0 {
        return;
    }
    s.had_audio = true;
    s.samples.extend(samples[..count * ch].iter().copied());
    if let Some(last) = s.blocks.back_mut()
        && last.0.saturating_add(last.1 as i64) == start
        && last.1 < 256
        && count < 256
        && last.1.saturating_add(count) <= 512
    {
        last.1 += count;
    } else {
        s.blocks.push_back((start, count));
    }
    s.queued_end = Some(start.saturating_add(count as i64));
    let max_frames = MAX_QUEUED_SECONDS.saturating_mul(s.rate.max(1) as usize);
    let max_samples = max_frames.saturating_mul(ch);
    while s.samples.len() > max_samples {
        let Some((_, block_frames)) = s.blocks.pop_front() else {
            s.samples.clear();
            break;
        };
        let drop_samples = block_frames.saturating_mul(ch).min(s.samples.len());
        s.samples.drain(..drop_samples);
    }
}
impl Audio {
    // A TS PES can group 15 AAC frames under one late timestamp.
    pub(crate) fn transient_gap_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let n = s.blocks.len();
        (n.saturating_sub(16).max(1)..n).rev().any(|i| {
            let (prev, count) = s.blocks[i - 1];
            let delta = s.blocks[i]
                .0
                .saturating_sub(prev.saturating_add(count as i64));
            delta > i64::from(join_tolerance(s.rate)) && delta <= i64::from(s.rate) / 25
        })
    }
    pub fn new(force_test: bool) -> Self {
        let mut this = Self {
            state: Arc::new(Mutex::new(State {
                samples: VecDeque::new(),
                blocks: VecDeque::new(),
                queued_end: None,
                start: 0.0,
                played: 0,
                anchor: Instant::now(),
                proof_pause: None,
                at_anchor: 0.0,
                latency: 0.0,
                latency_filtered: 0.0,
                latency_filter: LatencyFilter::default(),
                display_sync_active: false,
                display_sync_played: 0.0,
                display_sync_delay_s: 0.0,
                display_sync_speed: 1.0,
                rate: 48000,
                channels: 2,
                output_epoch: 0,
                has_output: force_test,
                speed: 1.0,
                night_mode: false,
                night_mix: 0.0,
                night: NightCompressor::default(),
                paused: false,
                stalled: false,
                had_audio: false,
                stopping: false,
                volume: 1.0,
                muted: false,
                initialized: false,
                eof: false,
                generation: 0,
                fills: 0,
                ramp: 0,
                gain: 1.0,
                tail: Vec::new(),
            })),
            wake: Arc::new(Condvar::new()),
            display_sync_speed: Arc::new(AtomicU64::new(1.0_f64.to_bits())),
            _output: None,
            rate: 48000,
            channels: 2,
            output_epoch: 0,
            simulated: force_test,
            converter: Converter::default(),
        };
        if !force_test && let Err(e) = this.open() {
            eprintln!("rpv: saída de áudio indisponível ({e}); reproduzindo sem áudio");
        }
        this
    }
    fn open(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let (output, rate, channels) = Output::open(
            self.state.clone(),
            self.wake.clone(),
            self.display_sync_speed.clone(),
        )?;
        self.rate = rate;
        self.channels = channels;
        self._output = Some(output);
        Ok(())
    }
    /// Converts a decoded block to the device layout and rate and queues it at its timestamp.
    ///
    /// Blocks whose timestamp continues the previous one within [`join_tolerance`] join it
    /// seamlessly; a larger jump, an input-rate change or a reset starts a new converter segment
    /// at the block's own timestamp after the previous segment's filter tail. Input at the device
    /// rate is copied unchanged. The conversion runs without holding the callback's lock.
    pub fn enqueue(&mut self, frame: &AudioFrame, pts: f64) {
        let mask = rpv_resample::remix::default_channel_mask(frame.channels);
        self.enqueue_with_mask(frame, mask, pts);
    }
    /// Converts a decoded block with explicit `WAVE_FORMAT_EXTENSIBLE` speaker mask `channel_mask`
    /// to the output device layout (native 5.1/7.1 passthrough or normalized peak-safe downmix)
    /// and rate, then queues it at its timestamp.
    pub fn enqueue_with_mask(&mut self, frame: &AudioFrame, channel_mask: u64, pts: f64) {
        if frame.channels == 0 || frame.sample_rate == 0 {
            return;
        }
        let converter = &mut self.converter;
        let (generation, epoch, speed, in_rate, speed_active, aligned, restarted, continues) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            advance_unbacked_clock(&mut s, Instant::now());
            if s.output_epoch != self.output_epoch {
                self.rate = s.rate;
                self.channels = s.channels;
                self.output_epoch = s.output_epoch;
                converter.retire(false);
            }
            let speed = s.speed;
            let speed_active = (speed - 1.0).abs() >= 1e-4;
            let in_rate = frame.sample_rate;
            let tolerance = f64::from(join_tolerance(self.rate));
            if !s.initialized {
                s.start = pts;
                s.played = 0;
                s.at_anchor = pts;
                s.anchor = Instant::now();
                s.initialized = true;
            }
            if self.simulated {
                return;
            }
            if converter
                .segment
                .as_ref()
                .is_some_and(|segment| segment.generation != s.generation)
            {
                converter.retire(false);
            }
            // One reference for every decision: the exact device frame where the running segment
            // expects this block, against the block's own frame-rounded pts.
            let desired = ((pts - s.start) * (f64::from(self.rate) / speed)).round();
            if in_rate == self.rate && !speed_active {
                join_transient_gap(&mut s, desired as i64);
            }
            let aligned = match (&converter.segment, s.queued_end) {
                (Some(segment), Some(end)) => {
                    (desired - (end as f64 + segment.lag(self.rate))).abs() <= tolerance
                }
                _ => false,
            };
            let continues = aligned
                && converter.segment.as_ref().is_some_and(|segment| {
                    segment.in_rate == in_rate && (segment.speed - speed).abs() < 1e-4
                });
            let restarted = converter.segment.is_some() && !continues;
            (
                s.generation,
                s.output_epoch,
                speed,
                in_rate,
                speed_active,
                aligned,
                restarted,
                continues,
            )
        };

        let channels = self.channels as usize;
        let source_channels = frame.channels as usize;
        let frames = frame.samples.len() / source_channels;
        converter.tail.clear();
        converter.converted.clear();
        converter.mapped.clear();
        if restarted {
            converter.retire(true);
        }
        let valid_mask = channel_mask.count_ones() == u32::from(frame.channels)
            && channel_mask & !rpv_resample::remix::MAX_CHANNEL_MASK == 0;
        let mask = if valid_mask {
            channel_mask
        } else {
            rpv_resample::remix::default_channel_mask(frame.channels)
        };
        let is_identity = (channels == 2 && mask == 0x3)
            || (channels == 6 && matches!(mask, 0x3f | 0x60f))
            || (channels == 8 && mask == 0x63f)
            || (channels == 1 && source_channels == 1);
        let bypass = !speed_active && in_rate == self.rate;
        let zero_copy_passthrough = bypass && is_identity && source_channels == channels;
        if !zero_copy_passthrough {
            if is_identity && source_channels == channels {
                converter
                    .mapped
                    .extend_from_slice(&frame.samples[..frames * channels]);
            } else {
                let need_new = converter
                    .remix
                    .as_ref()
                    .is_none_or(|(m, ch, _)| *m != mask || *ch != channels);
                if need_new {
                    converter.remix = Remix::from_mask(mask, channels, true)
                        .ok()
                        .map(|r| (mask, channels, r));
                }
                if let Some((_, _, remix)) = &converter.remix {
                    let _ = remix.process(
                        &frame.samples[..frames * source_channels],
                        &mut converter.mapped,
                    );
                } else {
                    for index in 0..frames {
                        let input = &frame.samples[index * source_channels..][..source_channels];
                        for channel in 0..channels {
                            converter.mapped.push(match channel {
                                c if c < source_channels => input[c],
                                1 if source_channels == 1 => input[0],
                                _ => 0.0,
                            });
                        }
                    }
                }
            }
        }
        let fresh = !bypass && converter.segment.is_none();
        if fresh {
            converter.start(generation, in_rate, self.rate, channels, speed);
        }
        if let Some(segment) = converter.segment.as_mut().filter(|_| !bypass) {
            segment.process(
                &converter.mapped,
                channels,
                self.rate,
                &mut converter.converted,
            );
        }

        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.generation != generation || s.output_epoch != epoch {
            // A reset or device change raced with conversion: drop stale output.
            converter.retire(false);
            return;
        }
        if let Some(end) = s.queued_end {
            push(&mut s, end, &converter.tail, channels);
        }
        let desired = ((pts - s.start) * (f64::from(self.rate) / speed)).round() as i64;
        let start = match s.queued_end {
            // Continuing, or restarting on time (an input-rate change): join the queue's end.
            Some(end) if continues || (restarted && aligned) => end,
            // A segment ended because the block is off its expected position: honour the pts.
            Some(_) if restarted => desired,
            // No converter segment to compare with: the device-frame snap of the queue's end.
            end => end
                .filter(|&end| desired.abs_diff(end) <= u64::from(join_tolerance(self.rate)))
                .unwrap_or(desired),
        };
        if fresh {
            s.queued_end = Some(start);
        }
        let output = if zero_copy_passthrough {
            &frame.samples[..frames * channels]
        } else if bypass {
            &converter.mapped
        } else {
            &converter.converted
        };
        push(&mut s, start, output, channels);
    }
    pub fn control(&self) -> AudioControl {
        AudioControl {
            state: self.state.clone(),
            wake: self.wake.clone(),
            display_sync_speed: self.display_sync_speed.clone(),
            simulated: self.simulated,
        }
    }
    /// Sets the lock-free consumer micro-resampler speed ratio used by `DisplaySync`.
    pub fn set_display_sync_speed(&self, speed: f64) {
        self.control().set_display_sync_speed(speed);
    }
    pub fn simulated(&self) -> bool {
        self.simulated
    }
    pub fn had_audio(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .had_audio
    }
    pub fn stalled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stalled
    }
    pub fn set_stalled(&mut self, stalled: bool) {
        let changed = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.stalled == stalled {
                false
            } else {
                let now = Instant::now();
                advance_unbacked_clock(&mut s, now);
                let clock = clock_locked_state(&s, self.simulated);
                s.at_anchor = clock;
                s.anchor = now;
                s.stalled = stalled;
                true
            }
        };
        if changed {
            self.wake.notify_all();
        }
    }
    pub fn queued_duration(&self) -> f64 {
        self.control().queued_duration()
    }
    #[cfg(test)]
    pub(crate) fn enable_test_buffer(&mut self) {
        self.simulated = false;
    }
    #[cfg(test)]
    pub(crate) fn test_fill(&self, data: &mut [f32]) {
        self.control().test_fill(data);
    }
    pub fn clock(&self) -> f64 {
        self.control().clock()
    }
    pub fn reset(&mut self, time: f64) {
        self.control().reset(time);
    }
    pub fn paused(&self) -> bool {
        self.control().paused()
    }
    pub fn pause(&mut self, paused: bool) {
        self.control().pause(paused);
    }
    pub fn resume_after(&mut self, until_visible: f64) {
        self.control().resume_after(until_visible);
    }
    /// Marks end of stream after emitting the converter's filter tail.
    pub fn finish(&mut self) {
        let (generation, epoch) = {
            let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (s.generation, s.output_epoch)
        };
        let converter = &mut self.converter;
        converter.tail.clear();
        let current = converter
            .segment
            .as_ref()
            .is_some_and(|segment| segment.generation == generation && epoch == self.output_epoch);
        converter.retire(current);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.generation == generation
            && s.output_epoch == epoch
            && let Some(end) = s.queued_end
        {
            let channels = s.channels.max(1) as usize;
            push(&mut s, end, &converter.tail, channels);
        }
        s.eof = true;
    }
    pub fn volume(&mut self, delta: f32) {
        self.control().volume(delta);
    }
    pub fn mute(&mut self) {
        self.control().mute();
    }
    /// Sets the volume, from 0 to 1.
    pub fn set_volume(&mut self, level: f32) {
        self.control().set_volume(level);
    }
    /// Sets playback speed (`0.25..=4.0`), time-stretching audio with pitch preservation via WSOLA.
    pub fn set_speed(&mut self, speed: f64) {
        self.control().set_speed(speed);
    }
    pub fn speed(&self) -> f64 {
        self.control().speed()
    }
    /// Enables or disables Night Mode dynamic range compression.
    pub fn set_night_mode(&mut self, on: bool) {
        self.control().set_night_mode(on);
    }
    pub fn night_mode(&self) -> bool {
        self.control().night_mode()
    }
    /// Volume from 0 to 1, and whether the output is muted.
    pub fn level(&self) -> (f32, bool) {
        self.control().level()
    }
}
fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(
    data: &mut [T],
    s: &mut State,
    rate: u32,
    channels: u16,
    latency: f64,
) {
    fill_inner(data, s, rate, channels, latency, true);
}

fn fill_inner<T: cpal::SizedSample + cpal::FromSample<f32>>(
    data: &mut [T],
    s: &mut State,
    rate: u32,
    channels: u16,
    latency: f64,
    update_anchor: bool,
) {
    if update_anchor {
        s.fills += 1;
        s.latency = latency;
    }
    if !s.has_output && !s.paused && s.initialized && !s.stopping {
        advance_unbacked_clock(s, Instant::now());
        align_played_to_anchor(s);
    }
    let ch = channels.max(1) as usize;
    // The faded sound from before a flush goes out first, whole frames only.
    let flushed = s.tail.len().min(data.len()) / ch * ch;
    let data = if flushed > 0 || !s.tail.is_empty() {
        for (out, v) in data[..flushed].iter_mut().zip(s.tail.drain(..flushed)) {
            *out = T::from_sample(v);
        }
        if s.tail.len() < ch {
            s.tail.clear();
        }
        &mut data[flushed..]
    } else {
        data
    };
    if data.is_empty() {
        return;
    }
    let steps = ramp_frames(rate);
    let slew = 1.0 / steps as f32;
    let target_gain = if s.muted { 0.0 } else { s.volume };
    s.ramp = s.ramp.min(steps);
    if s.ramp == 0 {
        s.gain = target_gain;
    }
    if s.paused || s.stalled || s.stopping || (s.eof && s.samples.is_empty()) {
        fade_out(data, s, ch, steps);
        return;
    }
    if update_anchor {
        s.at_anchor = s.start + (s.played as f64 / f64::from(rate.max(1))) * s.speed;
        s.anchor = Instant::now();
    }
    let total_out_frames = data.len() / ch;
    let mut out_frame = 0usize;
    while out_frame < total_out_frames {
        let played = i64::try_from(s.played).unwrap_or(i64::MAX);
        while let Some(&(start, count)) = s.blocks.front() {
            if start >= played {
                break;
            }
            let diff = played.saturating_sub(start);
            let skip = usize::try_from(diff).unwrap_or(usize::MAX).min(count);
            let drain_len = skip.saturating_mul(ch).min(s.samples.len());
            s.samples.drain(..drain_len);
            if skip == count {
                s.blocks.pop_front();
            } else {
                let block = s.blocks.front_mut().unwrap();
                block.0 = block.0.saturating_add(skip as i64);
                block.1 -= skip;
                break;
            }
        }
        if s.ramp == steps
            && (s.gain - target_gain).abs() < 1e-6
            && !s.night_mode
            && s.night_mix == 0.0
            && let Some(&(start, count)) = s.blocks.front()
            && start == played
        {
            s.gain = target_gain;
            let run_frames = count
                .min(total_out_frames - out_frame)
                .min(s.samples.len() / ch);
            if run_frames > 0 {
                let run_samples = run_frames * ch;
                let dst = &mut data[out_frame * ch..(out_frame + run_frames) * ch];
                let eff_vol = s.gain;
                let (first, second) = s.samples.as_slices();
                let first_take = first.len().min(run_samples);
                if eff_vol > 1.0 {
                    for (out, &value) in dst[..first_take].iter_mut().zip(&first[..first_take]) {
                        *out = T::from_sample(soft_limit(value * eff_vol));
                    }
                    if first_take < run_samples {
                        let rem = run_samples - first_take;
                        for (out, &value) in dst[first_take..].iter_mut().zip(&second[..rem]) {
                            *out = T::from_sample(soft_limit(value * eff_vol));
                        }
                    }
                } else {
                    for (out, &value) in dst[..first_take].iter_mut().zip(&first[..first_take]) {
                        *out = T::from_sample(value * eff_vol);
                    }
                    if first_take < run_samples {
                        let rem = run_samples - first_take;
                        for (out, &value) in dst[first_take..].iter_mut().zip(&second[..rem]) {
                            *out = T::from_sample(value * eff_vol);
                        }
                    }
                }
                s.samples.drain(..run_samples);
                let block = s.blocks.front_mut().unwrap();
                block.0 = block.0.saturating_add(run_frames as i64);
                block.1 -= run_frames;
                if block.1 == 0 {
                    s.blocks.pop_front();
                }
                s.played = s.played.saturating_add(run_frames as u64);
                out_frame += run_frames;
                continue;
            }
        }
        let frame = &mut data[out_frame * ch..(out_frame + 1) * ch];
        let ready = s.blocks.front().is_some_and(|&(start, _)| start == played);
        // Sound after silence rises from zero; volume/mute changes slew over ~5 ms.
        s.ramp = if ready { (s.ramp + 1).min(steps) } else { 0 };
        let ramp_gain = s.ramp as f32 / steps as f32;
        if s.gain < target_gain {
            s.gain = (s.gain + slew).min(target_gain);
        } else if s.gain > target_gain {
            s.gain = (s.gain - slew).max(target_gain);
        }
        let gain = s.gain * ramp_gain;
        let night_target = if s.night_mode { 1.0 } else { 0.0 };
        if s.night_mix < night_target {
            s.night_mix = (s.night_mix + slew).min(night_target);
        } else if s.night_mix > night_target {
            s.night_mix = (s.night_mix - slew).max(night_target);
        }
        let night_active = s.night_mode || s.night_mix > 0.0;
        if night_active {
            let mut mean_sq = 0.0f32;
            if ready {
                for c in 0..ch {
                    let v = s.samples.get(c).copied().unwrap_or(0.0);
                    mean_sq += v * v;
                }
                mean_sq /= ch as f32;
            }
            let comp_gain = s.night.next_gain(mean_sq, rate);
            let mix = s.night_mix;
            let blended_gain = 1.0 - mix + comp_gain * mix;
            for out in frame {
                let value = if ready {
                    s.samples.pop_front().unwrap_or(0.0)
                } else {
                    0.0
                };
                *out = T::from_sample(soft_limit(value * blended_gain * gain));
            }
            if !s.night_mode && s.night_mix == 0.0 {
                s.night.reset();
            }
        } else {
            for out in frame {
                let value = if ready {
                    s.samples.pop_front().unwrap_or(0.0)
                } else {
                    0.0
                };
                *out = T::from_sample(apply_gain(value, gain));
            }
        }
        if ready {
            let block = s.blocks.front_mut().unwrap();
            block.0 = block.0.saturating_add(1);
            block.1 -= 1;
            if block.1 == 0 {
                s.blocks.pop_front();
            }
        }
        s.played = s.played.saturating_add(1);
        out_frame += 1;
    }
}

/// Fades the sound under way into `s.tail` before a flush empties the queue, so the next callback
/// finishes the wave instead of jumping to silence.
fn keep_fading_tail(s: &mut State) {
    // No fade in progress: a fade kept by an earlier call (a seek's hold, then its reset)
    // stays.
    if s.ramp == 0 {
        return;
    }
    let ch = usize::from(s.channels.max(1));
    let steps = ramp_frames(s.rate);
    s.ramp = s.ramp.min(steps);
    let mut tail = std::mem::take(&mut s.tail);
    tail.resize(s.ramp as usize * ch, 0.0);
    fade_out(&mut tail, s, ch, steps);
    s.tail = tail;
}

/// Plays the frames due next with a falling gain, then silence. The frames stay queued and
/// `played` stays put, so a pause or stop moves neither the clock nor what resuming plays.
fn fade_out<T: cpal::SizedSample + cpal::FromSample<f32>>(
    data: &mut [T],
    s: &mut State,
    ch: usize,
    steps: u32,
) {
    if s.ramp == 0 {
        data.fill(T::from_sample(0.0));
        return;
    }
    let played = i64::try_from(s.played).unwrap_or(i64::MAX);
    // Walks the queue once: the block holding the current frame and its first sample's index.
    let (mut block, mut offset) = (0usize, 0usize);
    for (k, frame) in data.chunks_mut(ch).enumerate() {
        s.ramp = s.ramp.saturating_sub(1);
        let gain = s.ramp as f32 / steps as f32;
        let at = played.saturating_add(k as i64);
        while let Some(&(start, count)) = s.blocks.get(block) {
            if at < start.saturating_add(count as i64) {
                break;
            }
            offset = offset.saturating_add(count.saturating_mul(ch));
            block += 1;
        }
        let first = match s.blocks.get(block) {
            Some(&(start, _)) if at >= start => usize::try_from(at - start)
                .ok()
                .and_then(|f| f.checked_mul(ch))
                .and_then(|i| i.checked_add(offset)),
            _ => None,
        };
        for (c, out) in frame.iter_mut().enumerate() {
            let value = first
                .and_then(|i| s.samples.get(i + c))
                .copied()
                .unwrap_or(0.0);
            *out = T::from_sample(apply_gain(value, s.gain * gain));
        }
    }
}

/// Starts a real output for the device tests below: the device waits for the first queued sound.
#[cfg(test)]
fn start_silent(audio: &Audio) {
    let mut s = audio.state.lock().unwrap();
    let ch = usize::from(s.channels.max(1));
    let rate = s.rate as usize;
    push(&mut s, 0, &vec![0.0; rate / 10 * ch], ch);
}

/// Needs a sound server: cuts this process's own stream with `pw-cli` and expects the output to
/// come back. Silent: only a tenth of a second of zeros is queued, to start the device. Run it through the CPU guard:
/// `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv --lib -- --ignored reopens`.
#[cfg(test)]
#[test]
#[ignore]
fn output_reopens_after_the_sound_server_drops_it() {
    let audio = Audio::new(false);
    assert!(!audio.simulated, "no sound server");
    start_silent(&audio);
    let played = || audio.state.lock().unwrap().played;
    let advances = || {
        let before = played();
        std::thread::sleep(std::time::Duration::from_millis(300));
        played() > before
    };
    let cut = |kind: &str| {
        let dump = std::process::Command::new("pw-dump")
            .output()
            .unwrap()
            .stdout;
        let objects: Vec<serde_json::Value> = serde_json::from_slice(&dump).unwrap();
        let pid = serde_json::Value::from(std::process::id());
        let typed = |t: &'static str| {
            objects
                .iter()
                .filter(move |o| o["type"].as_str().is_some_and(|k| k.ends_with(t)))
        };
        let clients: Vec<_> = typed("Client")
            .filter(|o| o["info"]["props"]["application.process.id"] == pid)
            .map(|o| o["id"].clone())
            .collect();
        // The live stream's node, and the client that owns it.
        let node = typed("Node")
            .find(|o| clients.contains(&o["info"]["props"]["client.id"]))
            .unwrap_or_else(|| panic!("no stream of this process"));
        let id = match kind {
            "Node" => node["id"].to_string(),
            _ => node["info"]["props"]["client.id"].to_string(),
        };
        std::process::Command::new("pw-cli")
            .args(["destroy", &id])
            .output()
            .unwrap();
    };
    assert!(advances());
    for kind in ["Node", "Client"] {
        cut(kind);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!advances(), "cutting the {kind} did not stop the output");
        std::thread::sleep(STALLED * 3);
        assert!(
            advances(),
            "the output did not come back after its {kind} was cut"
        );
    }
}

/// Needs a sound server, silent like the test above; run it once more while another program plays
/// (`pw-cat -p --raw - < /dev/zero`). Holding the lock the output callback takes runs the device
/// dry: with a running sink PipeWire's ALSA answers with POLLERR, which left cpal 0.17's stream
/// dead and the picture frozen for the watchdog's 1-2 s (07/12; cpal 0.18 prepares the stream).
#[cfg(test)]
#[test]
#[ignore]
fn output_recovers_quickly_from_an_underrun() {
    let audio = Audio::new(false);
    assert!(!audio.simulated, "no sound server");
    start_silent(&audio);
    let played = || audio.state.lock().unwrap().played;
    // A settled stream, as in a film.
    std::thread::sleep(STALLED + Duration::from_millis(500));
    {
        let _held = audio.state.lock().unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_millis(50));
    let (mut last, mut since, mut longest) = (played(), Instant::now(), Duration::ZERO);
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
        let now = played();
        if now != last {
            (last, since) = (now, Instant::now());
        }
        longest = longest.max(since.elapsed());
    }
    eprintln!("longest stand-still after the underrun: {longest:?}");
    assert!(
        longest < Duration::from_millis(400),
        "the output stood still {longest:?} after an underrun"
    );
}

#[cfg(test)]
#[path = "audio_resample_tests.rs"]
mod resample_tests;

#[cfg(test)]
#[path = "audio_click_tests.rs"]
mod click_tests;

#[cfg(test)]
#[path = "audio_episode_oracle.rs"]
mod episode_oracle;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume_and_mute_read_back_as_set() {
        let mut a = Audio::new(true);
        assert_eq!(a.level(), (1.0, false));
        a.volume(-0.35);
        a.mute();
        let (volume, muted) = a.level();
        assert!((volume - 0.65).abs() < 1e-6 && muted);
        a.set_volume(1.7);
        a.mute();
        assert_eq!(a.level(), (MAX_VOLUME, false));
        a.set_volume(f32::NAN);
        assert_eq!(a.level().0, MAX_VOLUME);
    }

    #[test]
    fn soft_limiter_is_exact_up_to_unity_and_caps_boost() {
        assert_eq!(apply_gain(0.95, 1.0), 0.95);
        assert_eq!(apply_gain(-0.98, 0.8), -0.98 * 0.8);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.85), -0.85);
        let pos = apply_gain(1.0, 1.5);
        let neg = apply_gain(-1.0, 1.5);
        assert!(pos > 0.85 && pos < 1.0, "expected soft ceiling, got {pos}");
        assert!((pos + neg).abs() < 1e-6);
    }
    #[test]
    fn device_clock_counts_samples_and_subtracts_latency() {
        let mut a = Audio::new(true);
        a.simulated = false;
        let mut s = a.state.lock().unwrap();
        s.samples.extend(vec![0.25; 960]);
        s.blocks.push_back((0, 480));
        let mut out = [0f32; 960];
        fill(&mut out, &mut s, 48000, 2, 0.005);
        // Past the fade-in from silence.
        assert_eq!(out[959], 0.25);
        assert_eq!(s.played, 480);
        s.at_anchor = 0.1;
        s.start = 0.1;
        s.played = 4800;
        s.anchor = Instant::now();
        drop(s);
        assert!((a.clock() - 0.095).abs() < 0.001);
    }
    #[test]
    fn pause_and_seek_do_not_advance_or_keep_stale_samples() {
        let mut a = Audio::new(true);
        a.reset(12.0);
        a.pause(true);
        assert!((a.clock() - 12.0).abs() < 0.001);
        a.state.lock().unwrap().samples.push_back(1.0);
        a.reset(30.0);
        assert!(a.state.lock().unwrap().samples.is_empty());
        assert_eq!(a.clock(), 30.0);
    }
}

#[cfg(test)]
mod pacing_regressions {
    use super::*;
    #[test]
    fn initial_silence_keeps_the_hardware_clock_running() {
        let a = Audio::new(true);
        let mut s = a.state.lock().unwrap();
        let mut out = [0f32; 960];
        fill(&mut out, &mut s, 48000, 2, 0.005);
        assert_eq!(s.played, 480);
    }
    #[test]
    fn a_paused_output_holds_the_clock_where_a_reset_put_it() {
        let mut a = Audio::new(true);
        a.simulated = false;
        a.pause(true);
        a.reset(16.9);
        let mut out = [0f32; 960];
        for _ in 0..100 {
            fill(&mut out, &mut a.state.lock().unwrap(), 48000, 2, 0.0);
        }
        assert_eq!(a.clock(), 16.9);
        a.pause(false);
        fill(&mut out, &mut a.state.lock().unwrap(), 48000, 2, 0.0);
        assert!((a.clock() - 16.9).abs() < 0.02);
    }
    #[test]
    fn repair_only_transient_packet_timestamp_jumps() {
        for (pts, expected) in [
            (
                vec![0, 1024, 3584, 3585, 4096],
                vec![0, 1024, 2048, 3072, 4096],
            ),
            (
                vec![0, 1024, 3584, 4608, 5632],
                vec![0, 1024, 3584, 4608, 5632],
            ),
        ] {
            let mut a = Audio::new(true);
            a.enable_test_buffer();
            for sample in pts {
                a.enqueue(
                    &AudioFrame {
                        pts: 0,
                        sample_rate: 48000,
                        channels: 2,
                        samples: vec![0.25; 2048],
                    },
                    sample as f64 / 48000.0,
                );
            }
            let s = a.state.lock().unwrap();
            assert_eq!(s.blocks.iter().map(|b| b.0).collect::<Vec<_>>(), expected);
        }
    }
    #[test]
    fn conversion_preserves_fractional_frames_between_aac_blocks() {
        let mut a = Audio::new(true);
        a.simulated = false;
        a.reset(0.0);
        for i in 0..100 {
            a.enqueue(
                &AudioFrame {
                    pts: 0,
                    sample_rate: 44100,
                    channels: 1,
                    samples: vec![0.25; 1024],
                },
                i as f64 * 1024.0 / 44100.0,
            );
        }
        a.finish();
        let s = a.state.lock().unwrap();
        // Every output frame n with n * 44100 / 48000 < 102400 input frames: ceil(111455.78).
        assert_eq!(s.samples.len() / 2, 111456);
        let mut end = 0;
        for &(start, count) in &s.blocks {
            assert_eq!(start, end, "blocks must join without a gap or an overlap");
            end = start + count as i64;
        }
    }
}

#[cfg(test)]
mod delayed_audio_test {
    use super::*;
    #[test]
    fn resuming_waits_for_frames_already_queued() {
        let mut a = Audio::new(true);
        a.reset(5.0);
        a.pause(true);
        a.resume_after(0.050);
        assert!((a.clock() - 4.95).abs() < 0.002, "clock {}", a.clock());
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!((a.clock() - 5.01).abs() < 0.008, "clock {}", a.clock());
    }
    #[test]
    fn delayed_audio_is_silent_until_its_pts() {
        let mut a = Audio::new(true);
        a.simulated = false;
        a.reset(0.0);
        a.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.5; 960],
            },
            0.01,
        );
        let mut s = a.state.lock().unwrap();
        let mut first = [1f32; 960];
        fill(&mut first, &mut s, 48000, 2, 0.0);
        assert!(first.iter().all(|&x| x == 0.0));
        let mut second = [0f32; 960];
        fill(&mut second, &mut s, 48000, 2, 0.0);
        // It rises from the silence, then plays at full level.
        assert!(second[0] > 0.0 && second[0] < 0.01);
        assert!(second[480..].iter().all(|&x| x == 0.5));
    }
}

/// Shares clock and transport controls without owning or moving the output stream.
#[derive(Clone)]
pub struct AudioControl {
    state: Arc<Mutex<State>>,
    wake: Arc<Condvar>,
    display_sync_speed: Arc<AtomicU64>,
    simulated: bool,
}

#[cfg(test)]
mod shared_reset_test {
    use super::*;
    #[test]
    fn shared_reset_also_restarts_the_resampling_fraction() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        let frame = AudioFrame {
            pts: 0,
            sample_rate: 44100,
            channels: 2,
            samples: vec![0.5; 2048],
        };
        audio.enqueue(&frame, 0.0);
        audio.control().reset(2.0);
        audio.enqueue(&frame, 2.0);
        let mut fresh = Audio::new(true);
        fresh.simulated = false;
        fresh.reset(2.0);
        fresh.enqueue(&frame, 2.0);
        // After a shared reset the converter starts exactly like a fresh one.
        let after_reset = audio.state.lock().unwrap().samples.clone();
        assert!(!after_reset.is_empty());
        assert_eq!(after_reset, fresh.state.lock().unwrap().samples);
    }
    #[test]
    fn pause_releases_stream_after_threshold_and_reopens_on_resume() {
        let t0 = Instant::now();
        let mut since = None;
        // Brief pause keeps the stream open.
        assert_eq!(pause_action(true, true, &mut since, t0), OutputAction::Keep);
        assert_eq!(
            pause_action(true, true, &mut since, t0 + Duration::from_millis(1500)),
            OutputAction::Keep
        );
        // Quick unpause clears timer and never releases.
        assert_eq!(
            pause_action(true, false, &mut since, t0 + Duration::from_millis(1800)),
            OutputAction::Keep
        );
        assert!(since.is_none());

        // Long pause past PAUSE_RELEASE releases stream, then stays idle until unpaused.
        assert_eq!(pause_action(true, true, &mut since, t0), OutputAction::Keep);
        assert_eq!(
            pause_action(true, true, &mut since, t0 + PAUSE_RELEASE),
            OutputAction::Release
        );
        assert_eq!(
            pause_action(
                false,
                true,
                &mut since,
                t0 + PAUSE_RELEASE + Duration::from_secs(10)
            ),
            OutputAction::Keep
        );
        // Unpausing with no stream triggers immediate reopen.
        assert_eq!(
            pause_action(
                false,
                false,
                &mut since,
                t0 + PAUSE_RELEASE + Duration::from_secs(11)
            ),
            OutputAction::Reopen
        );
        assert!(since.is_none());
    }
    #[test]
    fn a_pause_releases_after_two_seconds_on_linux_and_two_minutes_on_windows() {
        let limit = Duration::from_secs(if cfg!(windows) { 120 } else { 2 });
        assert_eq!(PAUSE_RELEASE, limit);
        let t0 = Instant::now();
        let mut since = None;
        assert_eq!(pause_action(true, true, &mut since, t0), OutputAction::Keep);
        let just_before = t0 + limit - Duration::from_millis(1);
        assert_eq!(
            pause_action(true, true, &mut since, just_before),
            OutputAction::Keep
        );
        assert_eq!(
            pause_action(true, true, &mut since, t0 + limit),
            OutputAction::Release
        );
    }
    #[test]
    fn first_enqueue_zeroes_played_so_pre_start_ticks_do_not_shift_audio() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        {
            let mut s = audio.state.lock().unwrap();
            s.played = 12_345;
            assert!(!s.initialized);
        }
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.25; 960],
            },
            0.0,
        );
        let mut s = audio.state.lock().unwrap();
        assert_eq!(s.played, 0);
        let mut out = [0.0f32; 960];
        fill(&mut out, &mut s, 48000, 2, 0.0);
        // Sounding from the first frame, past the fade-in at the queued level.
        assert!(out[0] > 0.0);
        assert!(out[480..].iter().all(|&v| (v - 0.25).abs() < 1e-6));
    }
    #[test]
    fn adapt_queued_samples_resamples_and_remixes_on_device_change() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.5; 4800 * 2], // 100 ms stereo at 48 kHz
            },
            1.0,
        );
        {
            let mut s = audio.state.lock().unwrap();
            s.played = 2400; // 50 ms already played -> 50 ms left
            adapt_queued_samples(&mut s, 96000, 6);
            assert_eq!(s.rate, 96000);
            assert_eq!(s.channels, 6);
            assert_eq!(s.output_epoch, 1);
            assert_eq!(s.played, 0);
            assert!((s.start - 1.05).abs() < 1e-6);
            // 50 ms at 96 kHz = 4800 frames * 6 channels
            assert_eq!(s.blocks.front(), Some(&(0, 4800)));
            assert_eq!(s.samples.len(), 4800 * 6);
            // Front L/R keep 0.5, surround/LFE channels stay silent.
            assert!((s.samples[0] - 0.5).abs() < 1e-6);
            assert!((s.samples[1] - 0.5).abs() < 1e-6);
            assert_eq!(s.samples[2], 0.0);
        }
        // Subsequent enqueue adopts the new output epoch cleanly.
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.25; 480 * 2],
            },
            1.1,
        );
        assert_eq!(
            (audio.rate, audio.channels, audio.output_epoch),
            (96000, 6, 1)
        );
    }
    #[test]
    fn fill_handles_extreme_negative_start_without_overflow() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        let mut s = audio.state.lock().unwrap();
        s.played = 100;
        s.blocks.push_back((i64::MIN, 4));
        s.samples.extend([0.5; 8]);
        let mut out = [0.0f32; 8];
        fill(&mut out, &mut s, 48000, 2, 0.0);
        assert!(s.blocks.is_empty());
        assert!(s.samples.is_empty());
    }
    #[test]
    fn push_caps_queue_at_max_queued_seconds() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        let mut s = audio.state.lock().unwrap();
        for i in 0..12 {
            let chunk = vec![0.1; 48000 * 2]; // 1 s stereo
            push(&mut s, i * 48000, &chunk, 2);
        }
        drop(s);
        let dur = audio.queued_duration();
        assert!(dur <= MAX_QUEUED_SECONDS as f64 + 1e-6, "queued {dur} s");
    }
    #[test]
    fn the_device_starts_with_the_first_queued_sound_played() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        let started = |a: &Audio| first_sound(&a.state.lock().unwrap());
        // Open, then a resume holds while seeking: nothing to play yet.
        audio.control().hold_for_seek();
        assert!(!started(&audio));
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.1; 960],
            },
            0.0,
        );
        // Sound queued but still held: the device waits.
        assert!(!started(&audio));
        audio.control().resume_after(0.05);
        assert!(started(&audio));
    }
    #[test]
    fn playing_with_no_sound_queued_still_starts_the_device() {
        // A track that starts late: the clock moves only with the device, so it must start.
        let mut audio = Audio::new(true);
        audio.simulated = false;
        audio.reset(0.0);
        audio.pause(false);
        let t0 = Instant::now();
        assert!(wait_for_first_sound(&audio.state, &audio.wake));
        assert!(t0.elapsed() >= SILENT_START, "{:?}", t0.elapsed());
        // At the stream's end it starts at once.
        audio.state.lock().unwrap().eof = true;
        let t0 = Instant::now();
        assert!(wait_for_first_sound(&audio.state, &audio.wake));
        assert!(t0.elapsed() < SILENT_START, "{:?}", t0.elapsed());
    }
    #[test]
    fn a_seek_mid_sound_fades_out_instead_of_cutting() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        // A steady level, playing at full gain: any step after the seek is the cut itself.
        let wave = vec![0.9f32; 48000 * 2];
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: wave,
            },
            0.0,
        );
        let mut out = vec![0.0f32; 1024 * 2];
        for _ in 0..4 {
            let mut s = audio.state.lock().unwrap();
            fill(&mut out, &mut s, 48000, 2, 0.0);
        }
        let last = out[out.len() - 1];
        assert!(last.abs() > 0.5, "playing at full gain: {last}");
        audio.control().hold_for_seek();
        // What starting a seek does next, before any callback plays the fade.
        audio.pause(true);
        audio.reset(5.0);
        let mut next = vec![0.0f32; 1024 * 2];
        {
            let mut s = audio.state.lock().unwrap();
            fill(&mut next, &mut s, 48000, 2, 0.0);
        }
        // From the last sample heard down to silence, no step bigger than the ramp allows.
        let steps = ramp_frames(48000) as f32;
        let mut previous = last;
        for frame in next.chunks(2) {
            let step = (frame[0] - previous).abs();
            assert!(step <= 1.0 / steps, "{previous} -> {}", frame[0]);
            previous = frame[0];
        }
        assert_eq!(*next.last().unwrap(), 0.0);
        assert!(audio.state.lock().unwrap().tail.is_empty());
    }
    #[test]
    fn hold_for_seek_pauses_flushes_and_bumps_generation() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.5; 960],
            },
            2.0,
        );
        let gen_before = audio.state.lock().unwrap().generation;
        audio.control().hold_for_seek();
        let s = audio.state.lock().unwrap();
        assert!(s.paused);
        assert!(s.samples.is_empty());
        assert!(s.blocks.is_empty());
        assert_ne!(s.generation, gen_before);
    }
    #[test]
    fn enqueue_with_mask_passes_through_51_on_6ch_and_normalizes_downmix_on_2ch() {
        // 6-channel output device: 5.1 passthrough is 1:1.
        let mut surround = Audio::new(true);
        surround.simulated = false;
        surround.channels = 6;
        {
            let mut s = surround.state.lock().unwrap();
            s.channels = 6;
        }
        let sample_51 = vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6];
        surround.enqueue_with_mask(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 6,
                samples: sample_51.clone(),
            },
            0x3f,
            0.0,
        );
        let got_51: Vec<f32> = surround
            .state
            .lock()
            .unwrap()
            .samples
            .iter()
            .copied()
            .collect();
        assert_eq!(got_51, sample_51);

        // Hot-switch 6ch -> 2ch keeps center/surround energy without clipping.
        {
            let mut s = surround.state.lock().unwrap();
            adapt_queued_samples(&mut s, 48000, 2);
            assert_eq!(s.channels, 2);
            assert_eq!(s.samples.len(), 2);
            assert!(s.samples[0] > 0.1 && s.samples[0] <= 1.0);
            assert!(s.samples[1] > 0.2 && s.samples[1] <= 1.0);
        }

        // 2-channel output device: full-scale 7.1.4 downmix peak <= 1.0.
        let mut stereo = Audio::new(true);
        stereo.simulated = false;
        stereo.enqueue_with_mask(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 12,
                samples: vec![1.0; 12],
            },
            0x2d63f,
            0.0,
        );
        let got_2: Vec<f32> = stereo
            .state
            .lock()
            .unwrap()
            .samples
            .iter()
            .copied()
            .collect();
        assert_eq!(got_2.len(), 2);
        assert!(got_2[0] <= 1.0 + 1e-6 && got_2[1] <= 1.0 + 1e-6);
        assert!(got_2[0] > 0.9 && got_2[1] > 0.9);
    }

    #[test]
    fn playback_speed_scales_clock_and_resamples_queued_audio_cleanly() {
        let mut audio = Audio::new(true);
        audio.reset(10.0);
        audio.set_speed(2.0);
        assert!((audio.speed() - 2.0).abs() < 1e-6);
        std::thread::sleep(Duration::from_millis(40));
        let t2 = audio.clock();
        assert!(
            (10.05..10.4).contains(&t2),
            "expected ~2x clock advance from 10.0, got {t2}"
        );
        audio.set_speed(0.25);
        assert!((audio.speed() - 0.25).abs() < 1e-6);
        audio.set_speed(99.0);
        assert!((audio.speed() - 4.0).abs() < 1e-6);
        audio.set_speed(0.01);
        assert!((audio.speed() - 0.25).abs() < 1e-6);
        audio.set_speed(1.0);
        assert!((audio.speed() - 1.0).abs() < 1e-6);

        // Non-simulated speed change resamples queued samples without panic.
        let mut live = Audio::new(true);
        live.simulated = false;
        let frame = AudioFrame {
            pts: 0,
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.25; 4800 * 2],
        };
        live.enqueue(&frame, 0.0);
        let before = live.state.lock().unwrap().samples.len();
        assert_eq!(before, 4800 * 2);
        live.set_speed(2.0);
        let after = live.state.lock().unwrap().samples.len();
        assert!(
            after > 2000 * 2 && after < 3000 * 2,
            "2x speed should halve queued sample count, got {after} from {before}"
        );
    }

    #[test]
    fn unbacked_startup_drains_expired_frames_and_bounds_queue_over_five_seconds() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        // Enqueue initial 1.5 s read-ahead before entering unbacked playback so virtual wall-clock
        // ticks stay independent of test CPU time during initial setup.
        let mut pts = 0.0;
        for _ in 0..30 {
            let frame = AudioFrame {
                pts: 0,
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.35; 2400 * 2],
            };
            audio.enqueue(&frame, pts);
            pts += 0.05;
        }
        let mut now = Instant::now();
        {
            let mut s = audio.state.lock().unwrap();
            s.has_output = false;
            s.anchor = now;
        }
        // Continue enqueueing up to 6.75 s while advancing the unbacked clock 50 ms per step (>5 s).
        for step in 0..105 {
            now += Duration::from_millis(50);
            {
                let mut s = audio.state.lock().unwrap();
                advance_unbacked_clock(&mut s, now);
            }
            if pts < 6.75 {
                let frame = AudioFrame {
                    pts: 0,
                    sample_rate: 48_000,
                    channels: 2,
                    samples: vec![0.35; 2400 * 2],
                };
                audio.enqueue(&frame, pts);
                pts += 0.05;
                // Re-sync virtual `now` after `enqueue` used real Instant::now().
                let mut s = audio.state.lock().unwrap();
                s.anchor = now;
            }
            let queued = audio.queued_duration();
            assert!(
                queued <= 2.5,
                "unbacked queue must stay bounded <= 2.5 s at step {step}, got {queued:.3} s"
            );
        }
        let s = audio.state.lock().unwrap();
        assert!(!s.has_output);
        assert!(s.played >= 48_000 * 5, "played frames={}", s.played);
    }

    #[test]
    fn unbacked_reconnect_same_and_different_rate_has_zero_gap_or_clock_jump() {
        for (new_rate, new_ch) in [(48_000u32, 2u16), (44_100u32, 6u16)] {
            let mut audio = Audio::new(true);
            audio.simulated = false;
            for i in 0..80 {
                audio.enqueue(
                    &AudioFrame {
                        pts: 0,
                        sample_rate: 48_000,
                        channels: 2,
                        samples: vec![0.4; 2400 * 2], // 50 ms blocks -> 4.0 s total
                    },
                    i as f64 * 0.05,
                );
            }
            let t0 = Instant::now();
            let t_reconnect = t0 + Duration::from_millis(1234);
            let c_before = {
                let mut s = audio.state.lock().unwrap();
                s.has_output = false;
                s.anchor = t0;
                advance_unbacked_clock(&mut s, t_reconnect);
                s.at_anchor
            };
            assert!((c_before - 1.234).abs() < 0.002, "c_before={c_before}");

            let mut out = vec![0.0f32; 960 * usize::from(new_ch)];
            {
                let mut s = audio.state.lock().unwrap();
                prepare_reconnected_stream(&mut s, new_rate, new_ch, t_reconnect);
                finish_reconnected_stream(&mut s, t_reconnect);
                assert!(s.has_output);
                assert_eq!(s.rate, new_rate);
                assert_eq!(s.channels, new_ch);
                // Re-sync anchor to now so clock_locked_state doesn't include test setup overhead.
                s.anchor = Instant::now();
                let c_after = clock_locked_state(&s, false);
                assert!(
                    c_after + 1e-6 >= c_before && (c_after - c_before).abs() < 0.002,
                    "clock jumped on reconnect ({new_rate}/{new_ch}): {c_before} -> {c_after}"
                );
                fill(&mut out, &mut s, new_rate, new_ch, 0.0);
            }
            // Sound starts immediately from frame 0 (ramping up over ~5 ms), zero silence hole.
            assert!(
                out[0] > 0.0,
                "expected immediate ramp-in for {new_rate}/{new_ch}"
            );
            let tail_sample = out[out.len() - usize::from(new_ch)];
            assert!(
                tail_sample > 0.2,
                "expected full queued signal after ramp for {new_rate}/{new_ch}, got {tail_sample}"
            );
        }
    }

    #[test]
    fn mid_stream_output_drop_and_reconnect_preserve_monotonic_clock() {
        let mut audio = Audio::new(true);
        audio.simulated = false;
        for i in 0..80 {
            audio.enqueue(
                &AudioFrame {
                    pts: 0,
                    sample_rate: 48_000,
                    channels: 2,
                    samples: vec![0.5; 2400 * 2],
                },
                i as f64 * 0.05,
            );
        }
        {
            let mut s = audio.state.lock().unwrap();
            s.has_output = true;
            let mut out = vec![0.0f32; 4800 * 2]; // 100 ms
            fill(&mut out, &mut s, 48_000, 2, 0.045);
            // Second callback 100 ms into playback anchors at 0.100 s with 45 ms latency.
            fill(&mut out, &mut s, 48_000, 2, 0.045);
            assert_eq!(s.played, 9600);
            assert!((s.latency - 0.045).abs() < 1e-6);
        }
        let c_before_drop = audio.clock();
        assert!(
            (0.05..0.07).contains(&c_before_drop),
            "c_before_drop={c_before_drop}"
        );

        mark_output_lost(&audio.state);
        let c_after_drop = audio.clock();
        {
            let s = audio.state.lock().unwrap();
            assert!(!s.has_output);
            assert_eq!(s.latency, 0.0);
        }
        assert!(
            c_after_drop + 1e-4 >= c_before_drop && (c_after_drop - c_before_drop).abs() < 0.005,
            "drop jumped clock: {c_before_drop} -> {c_after_drop}"
        );

        let t_mid = audio.state.lock().unwrap().anchor + Duration::from_millis(200);
        let c_mid = {
            let mut s = audio.state.lock().unwrap();
            advance_unbacked_clock(&mut s, t_mid);
            s.at_anchor
        };
        assert!(
            c_mid > c_after_drop + 0.19,
            "c_mid={c_mid} after={c_after_drop}"
        );

        {
            let mut s = audio.state.lock().unwrap();
            prepare_reconnected_stream(&mut s, 48_000, 2, t_mid);
            finish_reconnected_stream(&mut s, t_mid);
            s.anchor = Instant::now();
            let c_reconnected = clock_locked_state(&s, false);
            assert!(
                c_reconnected + 1e-6 >= c_mid && (c_reconnected - c_mid).abs() < 0.002,
                "reconnect jumped clock: {c_mid} -> {c_reconnected}"
            );
            let mut out = vec![0.0f32; 960 * 2];
            fill(&mut out, &mut s, 48_000, 2, 0.01);
            assert!(out[0] > 0.0);
            assert!(out[out.len() - 1] > 0.4);
        }
    }
}
#[test]
fn proof_dump_stops_only_its_own_clock_and_never_rewinds_it() {
    let audio = Audio::new(true);
    let control = audio.control();
    let other = Audio::new(true);
    let before = control.clock();
    let mut during = 0.0;
    let pause = control.proof_dump(|| {
        during = audio.clock();
        let independent = other.clock();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(during, audio.clock());
        assert!(other.clock() > independent);
    });
    assert!(pause >= Duration::from_millis(2));
    assert!(before <= during && during <= control.clock());
}

fn clock_locked_state(s: &State, simulated: bool) -> f64 {
    if s.paused || s.stalled {
        s.at_anchor
    } else if simulated {
        let now = s.proof_pause.unwrap_or_else(Instant::now);
        let eff_speed = s.speed
            * if s.display_sync_active {
                s.display_sync_speed
            } else {
                1.0
            };
        s.at_anchor + now.saturating_duration_since(s.anchor).as_secs_f64() * eff_speed
    } else {
        // Do not run beyond the samples actually accepted by the output callback.
        let (eff_speed, lat, played_frames) = if s.display_sync_active {
            (
                s.speed * s.display_sync_speed,
                s.latency_filtered + s.display_sync_delay_s,
                s.display_sync_played,
            )
        } else {
            let lat = if s.latency_filtered > 0.0 {
                s.latency_filtered
            } else {
                s.latency
            };
            (s.speed, lat, s.played as f64)
        };
        let clock = s.at_anchor + (s.anchor.elapsed().as_secs_f64() - lat) * eff_speed;
        if !s.has_output || (s.eof && s.samples.is_empty()) {
            clock.max(0.0)
        } else {
            clock
                .min(s.start + (played_frames / f64::from(s.rate.max(1))) * s.speed)
                .max(0.0)
        }
    }
}

impl AudioControl {
    /// Freeze all readers of this simulated clock, including the decoder. No audio
    /// lock is held during GPU readback or disk I/O.
    pub fn proof_dump(&self, dump: impl FnOnce()) -> Duration {
        if !self.simulated {
            dump();
            return Duration::ZERO;
        }
        struct ProofPauseGuard<'a> {
            state: &'a Mutex<State>,
            start: Instant,
        }
        impl Drop for ProofPauseGuard<'_> {
            fn drop(&mut self) {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let end = Instant::now();
                // A concurrent seek may have established a new anchor during the dump.
                let anchor = s.anchor;
                s.anchor += end.saturating_duration_since(self.start.max(anchor));
                s.proof_pause = None;
            }
        }
        let start = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            s.proof_pause = Some(now);
            now
        };
        let guard = ProofPauseGuard {
            state: &self.state,
            start,
        };
        dump();
        drop(guard);
        start.elapsed()
    }

    fn clock_locked(&self, s: &State) -> f64 {
        clock_locked_state(s, self.simulated)
    }
    pub fn clock(&self) -> f64 {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.clock_locked(&s)
    }
    #[cfg(test)]
    pub(crate) fn test_fill(&self, data: &mut [f32]) {
        let mut state = self.state.lock().unwrap();
        let (rate, channels) = (state.rate, state.channels);
        fill(data, &mut state, rate, channels, 0.0);
    }
    #[cfg(test)]
    pub(crate) fn test_queued_samples(&self) -> Vec<f32> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .samples
            .iter()
            .copied()
            .collect()
    }
    pub fn speed(&self) -> f64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).speed
    }
    pub fn night_mode(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .night_mode
    }
    pub fn set_night_mode(&mut self, on: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.night_mode = on;
        if on && s.night_mix == 0.0 {
            s.night.reset();
        }
    }
    /// Changes playback speed (`0.25..=4.0`), re-anchoring the media clock and resampling any
    /// already-queued output blocks off-lock so speed changes are seamless and never stall RT audio.
    pub fn set_speed(&mut self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        let mut new_speed = speed.clamp(0.25, 4.0);
        if (new_speed - 1.0).abs() < 1e-4 {
            new_speed = 1.0;
        }
        let (old_speed, ch, rate, old_played, generation, epoch, old_samples, old_blocks) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            advance_unbacked_clock(&mut s, Instant::now());
            let old_speed = s.speed;
            if (new_speed - old_speed).abs() < 1e-4 {
                return;
            }
            let clock = self.clock_locked(&s);
            let ch = s.channels.max(1) as usize;
            let rate = s.rate.max(1);
            let old_played = i64::try_from(s.played).unwrap_or(i64::MAX);
            let played_time = if !self.simulated && s.initialized {
                s.start + (s.played as f64 / f64::from(rate)) * old_speed
            } else {
                clock
            };
            s.start = played_time;
            s.played = 0;
            s.at_anchor = if !s.paused && !self.simulated {
                clock + s.latency * new_speed
            } else {
                clock
            };
            s.anchor = Instant::now();
            s.speed = new_speed;
            s.generation = s.generation.wrapping_add(1);
            s.queued_end = None;
            (
                old_speed,
                ch,
                rate,
                old_played,
                s.generation,
                s.output_epoch,
                std::mem::take(&mut s.samples),
                std::mem::take(&mut s.blocks),
            )
        };

        // Coalesce contiguous queued blocks and resample outside the audio callback lock.
        let mut stretches: Vec<(i64, Vec<f32>)> = Vec::new();
        let mut cursor = 0usize;
        for (start, count) in old_blocks {
            let block_samples = count.saturating_mul(ch);
            let available = old_samples.len().saturating_sub(cursor).min(block_samples);
            let avail_frames = available / ch;
            let skip = if start < old_played {
                usize::try_from(old_played.saturating_sub(start))
                    .unwrap_or(usize::MAX)
                    .min(avail_frames)
            } else {
                0
            };
            let kept_frames = avail_frames.saturating_sub(skip);
            if kept_frames > 0 {
                let rel_start_old = start.saturating_add(skip as i64).saturating_sub(old_played);
                let base = cursor + skip * ch;
                let append_prev = stretches.last().is_some_and(|(s0, buf)| {
                    let prev_end = s0.saturating_add((buf.len() / ch) as i64);
                    rel_start_old.abs_diff(prev_end) <= 1
                });
                if append_prev {
                    let (_, buf) = stretches.last_mut().unwrap();
                    buf.extend((0..kept_frames * ch).map(|k| old_samples[base + k]));
                } else {
                    let mut buf = Vec::with_capacity(kept_frames * ch);
                    buf.extend((0..kept_frames * ch).map(|k| old_samples[base + k]));
                    stretches.push((rel_start_old, buf));
                }
            }
            cursor += available;
        }

        let ratio = old_speed / new_speed;
        let wsola_tempo = new_speed / old_speed;
        let mut resampled: Vec<(i64, Vec<f32>)> = Vec::with_capacity(stretches.len());
        for (rel_start_old, chunk_in) in stretches {
            let kept_frames = chunk_in.len() / ch;
            if kept_frames == 0 {
                continue;
            }
            let rel_start_new = (rel_start_old as f64 * ratio).round() as i64;
            let mut chunk_out = Vec::new();
            let used_wsola = if (rpv_resample::MIN_TEMPO..=rpv_resample::MAX_TEMPO)
                .contains(&wsola_tempo)
                && let Ok(mut w) = Wsola::new(rate, ch, wsola_tempo)
                && kept_frames >= w.window_frames()
                && w.process(&chunk_in, &mut chunk_out).is_ok()
                && w.finish(&mut chunk_out).is_ok()
                && !chunk_out.is_empty()
            {
                true
            } else if !(rpv_resample::MIN_TEMPO..=rpv_resample::MAX_TEMPO).contains(&wsola_tempo) {
                let half_tempo = wsola_tempo.sqrt();
                if let Ok(mut w1) = Wsola::new(rate, ch, half_tempo)
                    && kept_frames >= w1.window_frames()
                {
                    let mut mid = Vec::new();
                    if w1.process(&chunk_in, &mut mid).is_ok()
                        && w1.finish(&mut mid).is_ok()
                        && let Ok(mut w2) = Wsola::new(rate, ch, half_tempo)
                        && mid.len() / ch >= w2.window_frames()
                        && w2.process(&mid, &mut chunk_out).is_ok()
                        && w2.finish(&mut chunk_out).is_ok()
                        && !chunk_out.is_empty()
                    {
                        true
                    } else {
                        chunk_out.clear();
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if !used_wsola {
                let out_frames = ((kept_frames as f64) * ratio).round().max(1.0) as usize;
                chunk_out.reserve(out_frames * ch);
                for i in 0..out_frames {
                    let src = (i as f64 / ratio).min((kept_frames - 1) as f64);
                    let idx = src.floor() as usize;
                    let frac = (src - idx as f64) as f32;
                    let next = (idx + 1).min(kept_frames - 1);
                    for c in 0..ch {
                        let a = chunk_in[idx * ch + c];
                        let b = chunk_in[next * ch + c];
                        chunk_out.push(a + (b - a) * frac);
                    }
                }
            }
            if chunk_out.len() >= ch {
                resampled.push((rel_start_new, chunk_out));
            }
        }

        if !resampled.is_empty() {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.generation == generation
                && s.output_epoch == epoch
                && s.rate.max(1) == rate
                && s.channels.max(1) as usize == ch
                && s.blocks.is_empty()
            {
                let played_now = i64::try_from(s.played).unwrap_or(0);
                let mut new_end: Option<i64> = None;
                for (rel_start_new, chunk_out) in resampled {
                    let block_start = new_end
                        .map_or(rel_start_new, |e| rel_start_new.max(e))
                        .max(played_now);
                    push(&mut s, block_start, &chunk_out, ch);
                    new_end = s.queued_end;
                }
            }
        }
        self.wake.notify_all();
    }
    pub fn simulated(&self) -> bool {
        self.simulated
    }
    pub fn had_audio(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .had_audio
    }
    pub fn stalled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stalled
    }
    pub fn set_stalled(&mut self, stalled: bool) {
        let changed = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.stalled == stalled {
                false
            } else {
                let now = Instant::now();
                advance_unbacked_clock(&mut s, now);
                let clock = clock_locked_state(&s, self.simulated);
                s.at_anchor = clock;
                s.anchor = now;
                s.stalled = stalled;
                true
            }
        };
        if changed {
            self.wake.notify_all();
        }
    }
    pub fn queued_duration(&self) -> f64 {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let denom = f64::from(s.rate.max(1)) * f64::from(s.channels.max(1));
        s.samples.len() as f64 / denom
    }
    /// Immediately silences and flushes pre-seek audio on the caller's thread before the
    /// background worker executes `demux.seek()`, preventing stale samples from playing during
    /// the seek or racing with user pause toggles.
    pub fn hold_for_seek(&mut self) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            advance_unbacked_clock(&mut s, Instant::now());
            let clock = self.clock_locked(&s);
            keep_fading_tail(&mut s);
            s.generation = s.generation.wrapping_add(1);
            s.blocks.clear();
            s.queued_end = None;
            s.samples.clear();
            s.eof = false;
            s.at_anchor = clock;
            s.anchor = Instant::now();
            s.paused = true;
            s.stalled = false;
            s.had_audio = false;
            s.ramp = 0;
        }
        self.wake.notify_all();
    }
    pub fn paused(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).paused
    }
    pub fn pause(&mut self, paused: bool) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            advance_unbacked_clock(&mut s, Instant::now());
            let clock = self.clock_locked(&s);
            s.at_anchor = clock;
            s.anchor = Instant::now();
            s.paused = paused;
            if paused {
                s.stalled = false;
            }
        }
        self.wake.notify_all();
    }
    /// Unpauses so that the clock reaches its current position only once the frames already queued
    /// on the swapchain, which still show the paused image, are on screen.
    pub fn resume_after(&mut self, until_visible: f64) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let clock = self.clock_locked(&s);
            let rate = f64::from(s.rate.max(1));
            // Real output already delays the first sample by its latency; only the remainder is padded.
            let latency = if self.simulated { 0.0 } else { s.latency };
            let samples = ((until_visible - latency).max(0.0) * rate).round() as i64;
            let shift = (samples as f64 / rate) * s.speed;
            // The timeline starts `shift` earlier, so the output plays that much silence first.
            s.start -= shift;
            for block in &mut s.blocks {
                block.0 = block.0.saturating_add(samples);
            }
            if let Some(end) = &mut s.queued_end {
                *end = end.saturating_add(samples);
            }
            s.at_anchor = clock - shift;
            s.anchor = Instant::now();
            s.paused = false;
        }
        self.wake.notify_all();
    }
    pub fn volume(&mut self, delta: f32) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.volume = (s.volume + delta).clamp(0.0, MAX_VOLUME);
    }
    pub fn mute(&mut self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.muted = !s.muted;
    }
    pub fn set_volume(&mut self, level: f32) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if level.is_finite() {
            s.volume = level.clamp(0.0, MAX_VOLUME);
        }
    }
    pub fn level(&self) -> (f32, bool) {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (s.volume, s.muted)
    }
    pub fn reset(&mut self, time: f64) {
        self.display_sync_speed
            .store(1.0_f64.to_bits(), Ordering::Release);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        advance_unbacked_clock(&mut s, Instant::now());
        keep_fading_tail(&mut s);
        s.generation = s.generation.wrapping_add(1);
        s.blocks.clear();
        s.queued_end = None;
        s.samples.clear();
        s.eof = false;
        s.stalled = false;
        s.had_audio = false;
        s.start = time;
        s.played = 0;
        s.at_anchor = time;
        s.anchor = Instant::now();
        s.initialized = true;
        s.ramp = 0;
        s.display_sync_active = false;
        s.display_sync_played = 0.0;
        s.display_sync_delay_s = 0.0;
        s.display_sync_speed = 1.0;
        s.latency_filter.reset();
        s.latency_filtered = 0.0;
    }

    /// Sets the lock-free consumer micro-resampler speed ratio used by `DisplaySync`.
    /// Never locks `state` on live output threads (simulated clocks re-anchor in place).
    pub fn set_display_sync_speed(&self, speed: f64) {
        let clamped = clamp_display_sync_speed(speed);
        self.display_sync_speed
            .store(clamped.to_bits(), Ordering::Release);
        if self.simulated {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = s.proof_pause.unwrap_or_else(Instant::now);
            let cur = clock_locked_state(&s, true);
            s.at_anchor = cur;
            s.anchor = now;
            s.display_sync_active = (clamped - 1.0).abs() >= 1e-9;
            s.display_sync_speed = clamped;
        }
    }
}

#[cfg(test)]
mod gain_slew_tests {
    use super::*;

    #[test]
    fn mute_and_volume_changes_slew_smoothly_without_step_click() {
        let mut audio = Audio::new(true);
        let rate = 48_000u32;
        let ch = 2usize;
        let steps = ramp_frames(rate) as usize;
        {
            let mut s = audio.state.lock().unwrap();
            s.rate = rate;
            s.channels = ch as u16;
            s.initialized = true;
            s.ramp = steps as u32;
            s.gain = 1.0;
            s.volume = 1.0;
            s.muted = false;
            push(&mut s, 0, &vec![1.0; (steps + 16) * ch], ch);
            s.muted = true;
        }
        let mut out = vec![0.0f32; (steps + 16) * ch];
        {
            let mut s = audio.state.lock().unwrap();
            fill(&mut out, &mut s, rate, ch as u16, 0.0);
            assert_eq!(s.gain, 0.0);
        }
        let first_l = out[0];
        assert!(
            first_l > 0.9 && first_l < 1.0,
            "expected gradual slew, got {first_l}"
        );
        let max_step = out
            .chunks_exact(ch)
            .map(|f| f[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step <= (1.0 / steps as f32) + 1e-4,
            "max step {max_step}"
        );
        assert_eq!(out[(steps + 10) * ch], 0.0);

        // Rapid resume keeps partial ramp instead of dropping abruptly to 0.
        {
            let mut s = audio.state.lock().unwrap();
            s.paused = true;
            s.ramp = (steps / 2) as u32;
        }
        audio.resume_after(0.0);
        let s = audio.state.lock().unwrap();
        assert_eq!(s.ramp, (steps / 2) as u32);
    }

    fn zero_cross_freq(samples: &[f32], ch: usize, rate: u32) -> f64 {
        let frames = samples.len() / ch;
        let skip = frames / 8;
        let end = frames - skip;
        let mut crossings = 0usize;
        let mut prev = samples[skip * ch];
        for f in (skip + 1)..end {
            let cur = samples[f * ch];
            if prev <= 0.0 && cur > 0.0 {
                crossings += 1;
            }
            prev = cur;
        }
        crossings as f64 / ((end - skip) as f64 / f64::from(rate))
    }

    #[test]
    fn enqueue_speed_preserves_pitch_with_wsola() {
        let rate = 48_000u32;
        let ch = 2usize;
        let frames = rate as usize * 2;
        let input: Vec<f32> = (0..frames)
            .flat_map(|n| {
                let v = (std::f64::consts::TAU * 440.0 * n as f64 / f64::from(rate)).sin() * 0.6;
                [v as f32, v as f32]
            })
            .collect();
        for speed in [1.5, 0.75] {
            let mut audio = Audio::new(true);
            audio.enable_test_buffer();
            audio.set_speed(speed);
            for (idx, chunk) in input.chunks(1024 * ch).enumerate() {
                let pts = (idx * 1024) as f64 / f64::from(rate);
                audio.enqueue(
                    &AudioFrame {
                        pts: 0,
                        sample_rate: rate,
                        channels: ch as u16,
                        samples: chunk.to_vec(),
                    },
                    pts,
                );
            }
            audio.finish();
            let queued = audio.control().test_queued_samples();
            let expected = (frames as f64 / speed).round() as usize;
            assert!(
                (queued.len() / ch).abs_diff(expected) <= 1024,
                "speed {speed}: got {} frames, expected {expected}",
                queued.len() / ch
            );
            let freq = zero_cross_freq(&queued, ch, rate);
            assert!(
                (freq - 440.0).abs() <= 6.0,
                "speed {speed}: pitch shifted to {freq:.2} Hz"
            );
        }
    }

    #[test]
    fn night_mode_is_bit_exact_off_compresses_range_and_keeps_noise_quiet() {
        let rate = 48_000u32;
        let ch = 2usize;
        let frames = rate as usize;
        let steps = ramp_frames(rate) as usize;
        let sine = |rms_db: f32| -> Vec<f32> {
            let amp = 10.0_f32.powf(rms_db / 20.0) * std::f32::consts::SQRT_2;
            (0..frames)
                .flat_map(|n| {
                    let v = (std::f32::consts::TAU * 440.0 * n as f32 / rate as f32).sin() * amp;
                    [v, v]
                })
                .collect()
        };
        let rms_db = |samples: &[f32]| -> f32 {
            let skip = samples.len() / 2;
            let tail = &samples[skip..];
            let sum: f64 = tail.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
            10.0 * (sum / tail.len() as f64).max(1e-12).log10() as f32
        };

        // Bit-exact passthrough when off.
        let src = sine(-12.0);
        let mut off = Audio::new(true);
        off.enable_test_buffer();
        {
            let mut s = off.state.lock().unwrap();
            s.initialized = true;
            s.ramp = steps as u32;
            push(&mut s, 0, &src, ch);
        }
        let mut out_off = vec![0.0f32; src.len()];
        off.test_fill(&mut out_off);
        assert_eq!(
            out_off.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            src.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
        );

        let run_night = |db: f32| -> (f32, f32) {
            let input = sine(db);
            let mut a = Audio::new(true);
            a.enable_test_buffer();
            a.set_night_mode(true);
            {
                let mut s = a.state.lock().unwrap();
                s.initialized = true;
                s.ramp = steps as u32;
                push(&mut s, 0, &input, ch);
            }
            let mut out = vec![0.0f32; input.len()];
            a.test_fill(&mut out);
            let peak = out.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
            (rms_db(&out), peak)
        };
        let (loud_db, loud_peak) = run_night(-3.0);
        let (quiet_db, _) = run_night(-34.0);
        let (floor_db, _) = run_night(-70.0);
        assert!(loud_peak <= 1.0, "night peak clipped: {loud_peak}");
        assert!(
            loud_db - quiet_db <= 16.0,
            "expected <= 16 dB gap, got {loud_db:.2} - {quiet_db:.2} = {:.2}",
            loud_db - quiet_db
        );
        assert!(
            floor_db <= -68.0,
            "noise floor lifted unexpectedly to {floor_db:.2} dBFS"
        );

        // Live toggle slews cleanly without a step discontinuity.
        let dc = vec![0.5f32; steps * 4 * ch];
        let mut live = Audio::new(true);
        live.enable_test_buffer();
        {
            let mut s = live.state.lock().unwrap();
            s.initialized = true;
            s.ramp = steps as u32;
            push(&mut s, 0, &dc, ch);
        }
        let mut out_live = vec![0.0f32; dc.len()];
        live.test_fill(&mut out_live[..steps * ch]);
        live.set_night_mode(true);
        live.test_fill(&mut out_live[steps * ch..steps * 3 * ch]);
        live.set_night_mode(false);
        live.test_fill(&mut out_live[steps * 3 * ch..]);
        let max_step = out_live
            .chunks_exact(ch)
            .map(|f| f[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step < 0.02, "live toggle clicked: max_step={max_step}");
    }

    #[test]
    fn stalled_fades_out_and_freezes_clock_without_affecting_paused() {
        let mut audio = Audio::new(true);
        audio.enable_test_buffer();
        let ch = 2usize;
        let rate = 48_000u32;
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: rate,
                channels: ch as u16,
                samples: vec![0.5f32; 4800 * ch],
            },
            1.0,
        );
        let mut ctrl = audio.control();
        assert!(ctrl.had_audio());
        let mut buf = vec![0.0f32; 960 * ch];
        ctrl.test_fill(&mut buf);
        let played_before = audio.state.lock().unwrap().played;
        let clock_before = ctrl.clock();

        ctrl.set_stalled(true);
        assert!(ctrl.stalled());
        assert!(!ctrl.paused());
        let stalled_clock = ctrl.clock();
        assert!(stalled_clock >= clock_before);

        // Fade-out ramps to zero without advancing `played` or consuming queued audio.
        let mut stall_buf = vec![1.0f32; 960 * ch];
        ctrl.test_fill(&mut stall_buf);
        assert_eq!(*stall_buf.last().unwrap(), 0.0);
        assert_eq!(audio.state.lock().unwrap().played, played_before);
        std::thread::sleep(Duration::from_millis(20));
        assert!((ctrl.clock() - stalled_clock).abs() < 1e-6);

        // Resuming from stall plays cleanly from the exact queued sample.
        ctrl.set_stalled(false);
        assert!(!ctrl.stalled());
        let mut resume_buf = vec![0.0f32; 960 * ch];
        ctrl.test_fill(&mut resume_buf);
        assert!(resume_buf[0] > 0.0);
        assert!(audio.state.lock().unwrap().played > played_before);
    }
}

#[cfg(test)]
mod display_sync_audio_tests {
    use super::*;

    fn sine_samples(rate: u32, ch: usize, frames: usize, freq: f64) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * ch);
        for n in 0..frames {
            let v = (2.0 * std::f64::consts::PI * freq * n as f64 / f64::from(rate)).sin() as f32;
            for _ in 0..ch {
                out.push(v * 0.5);
            }
        }
        out
    }

    #[test]
    fn rate_scale_sign_advances_input_faster_for_speed_above_one() {
        let mut r = Resampler::new(48_000, 48_000, 2).unwrap();
        let speed = 1.001001_f64;
        r.set_rate_scale(1.0 / speed).unwrap();
        let input = vec![0.0f32; 48_000 * 2];
        let mut out = Vec::new();
        let produced = r.process(&input, &mut out).unwrap();
        // Consuming 48000 input frames at speed=1.001001 keeps `group_delay_frames()` lookahead
        // inside the filter and emits `(48000 - delay) / speed` output frames.
        let expected = (48_000.0 - r.group_delay_frames()) / speed;
        assert!(
            (produced as f64 - expected).abs() < 2.0,
            "expected ~{expected} out frames for speed={speed}, got {produced}"
        );
        assert!((r.step() - speed).abs() < 1e-9);
    }

    #[test]
    fn bypass_at_unity_speed_is_bit_exact_to_fill() {
        let rate = 48_000u32;
        let ch = 2u16;
        let samples = sine_samples(rate, ch as usize, 4096, 440.0);

        let mut a_ref = Audio::new(true);
        a_ref.simulated = false;
        let mut a_stage = Audio::new(true);
        a_stage.simulated = false;
        for a in [&mut a_ref, &mut a_stage] {
            let mut s = a.state.lock().unwrap();
            s.rate = rate;
            s.channels = ch;
            s.initialized = true;
            s.ramp = ramp_frames(rate);
            s.gain = 1.0;
            push(&mut s, 0, &samples, ch as usize);
        }

        let mut ref_out = vec![0.0f32; 512 * ch as usize];
        let mut stage_out = vec![0.0f32; 512 * ch as usize];
        {
            let mut s = a_ref.state.lock().unwrap();
            fill(&mut ref_out, &mut s, rate, ch, 0.01);
        }
        let mut stage = ConsumerRateStage::new(rate, ch).unwrap();
        stage.render(&mut stage_out, &a_stage.state, 1.0, 0.01);

        assert!(stage.is_bypassed());
        for (i, (&x, &y)) in ref_out.iter().zip(stage_out.iter()).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "bit mismatch at sample {i}");
        }
    }

    #[test]
    fn crossfade_engage_and_disengage_on_440hz_sine_is_click_free() {
        let rate = 48_000u32;
        let ch = 2usize;
        let total_frames = 48_000 * 2;
        let samples = sine_samples(rate, ch, total_frames, 440.0);

        let mut audio = Audio::new(true);
        audio.simulated = false;
        {
            let mut s = audio.state.lock().unwrap();
            s.rate = rate;
            s.channels = ch as u16;
            s.initialized = true;
            s.ramp = ramp_frames(rate);
            s.gain = 1.0;
            push(&mut s, 0, &samples, ch);
        }
        let mut stage = ConsumerRateStage::new(rate, ch as u16).unwrap();
        let mut captured = Vec::new();
        let mut buf = vec![0.0f32; 480 * ch];
        // 10 callbacks unity (bypassed), 30 callbacks locked at 1.001, 20 callbacks back to 1.0.
        for cb in 0..60 {
            let speed = if (10..40).contains(&cb) {
                1.001001
            } else {
                1.0
            };
            stage.render(&mut buf, &audio.state, speed, 0.01);
            for f in 0..480 {
                captured.push(buf[f * ch]);
            }
        }
        // Max sample-to-sample step for 0.5-amp 440 Hz @ 48 kHz is ~0.0288; allow generous 0.08 bound.
        let mut max_step = 0.0f32;
        let mut max_idx = 0usize;
        for (i, w) in captured.windows(2).enumerate() {
            let d = (w[1] - w[0]).abs();
            if d > max_step {
                max_step = d;
                max_idx = i;
            }
        }
        assert!(
            max_step < 0.08,
            "click detected at frame {max_idx}: max |ds| = {max_step}"
        );
        assert!(
            matches!(
                stage.mode,
                ConsumerMode::UnityHold | ConsumerMode::RawDelay | ConsumerMode::Bypassed
            ),
            "expected clean unity hold, raw delay, or bypassed after disengage, got {:?}",
            stage.mode
        );
    }

    #[test]
    fn ten_minute_sim_with_pollerr_stall_and_seeks_recreates_zero_segments() {
        let rate = 48_000u32;
        let ch = 2usize;
        let mut audio = Audio::new(true);
        audio.simulated = false;
        {
            let mut s = audio.state.lock().unwrap();
            s.rate = rate;
            s.channels = ch as u16;
            s.initialized = true;
            s.ramp = ramp_frames(rate);
            s.gain = 1.0;
        }
        let mut stage = ConsumerRateStage::new(rate, ch as u16).unwrap();
        let speed = 1.001001;
        let block_frames = 480usize;
        let mut buf = vec![0.0f32; block_frames * ch];
        let mut next_pts = 0i64;
        // Fill 2 s queue initially.
        let chunk = vec![0.1f32; 4800 * ch];
        for _ in 0..20 {
            let mut s = audio.state.lock().unwrap();
            push(&mut s, next_pts, &chunk, ch);
            next_pts += 4800;
        }
        let mut ds = crate::display_sync::DisplaySync::default();
        let period = 8_333_333u64;
        let mut t_ns = 1_000_000_000u64;
        for _ in 0..24 {
            ds.observe_present(t_ns, period);
            t_ns += period;
        }
        let gen_before = audio.state.lock().unwrap().generation;
        // 10 minutes = 600 s = 60,000 callbacks of 10 ms (step by 10 blocks per iter to stay fast).
        let mut out_frames = 0u64;
        for cb in 0..60_000u32 {
            if cb == 30_000 {
                // Simulate 82 ms POLLERR callback stall (no sample loss, no segment recreation).
                continue;
            }
            {
                let mut s = audio.state.lock().unwrap();
                let queued = s.samples.len() / ch;
                if queued < rate as usize * 2 {
                    push(&mut s, next_pts, &chunk, ch);
                    next_pts += 4800;
                }
            }
            stage.render(&mut buf, &audio.state, speed, 0.01);
            out_frames += block_frames as u64;
        }
        let s = audio.state.lock().unwrap();
        assert_eq!(
            s.generation, gen_before,
            "zero segment recreations during 10 min + stall"
        );
        let expected_in = out_frames as f64 * speed;
        assert!(
            (s.display_sync_played - expected_in).abs() < 4_800.0,
            "consumed {} vs expected {}",
            s.display_sync_played,
            expected_in
        );
        drop(s);
        // Seek resets cleanly back to bypassed.
        audio.control().reset(123.0);
        audio.set_display_sync_speed(1.0);
        let mut s = audio.state.lock().unwrap();
        push(&mut s, 0, &chunk, ch);
        drop(s);
        stage.render(&mut buf, &audio.state, 1.0, 0.01);
        assert!(stage.is_bypassed());
    }

    #[test]
    fn one_hour_closed_loop_with_display_sync_and_consumer_audio_stays_within_1ms() {
        let period = 8_333_333u64; // 120 Hz
        let src_fps = 24_000.0 / 1001.0;
        let mut ds = crate::display_sync::DisplaySync::default();
        let mut t = 1_000_000_000u64;
        for _ in 0..24 {
            ds.observe_present(t, period);
            t += period;
        }
        let inputs = crate::display_sync::DisplaySyncInputs {
            interp_mode: crate::interp::Mode::Steady,
            pacing_mode: crate::pacing::Mode::Auto,
            vrr: false,
            normal_speed: true,
            paused: false,
            stalled: false,
            trusted_scanout: true,
            source_fps: Some(src_fps),
            refresh_ns: period,
        };
        let audio = Audio::new(true);
        audio.control().reset(0.0);
        let mut consumer_pos_frames = 0.0f64;
        let rate = 48_000.0;
        let mut max_err_ms = 0.0f64;
        for seq in 1..=(3600u64 * 120) {
            let audio_clock_s = consumer_pos_frames / rate;
            let (phase_ns, speed) = ds
                .step(seq, (audio_clock_s * 1e9).round() as i64, inputs)
                .unwrap();
            audio.set_display_sync_speed(speed);
            if seq > 240 {
                let err_ms = ((phase_ns as f64 / 1e9) - audio_clock_s).abs() * 1e3;
                max_err_ms = max_err_ms.max(err_ms);
            }
            // Consumer resampler runs with `scale = 1.0 / speed`, so `step = speed`.
            consumer_pos_frames += (period as f64 / 1e9) * rate * speed;
        }
        assert_eq!(ds.reanchors(), 0);
        assert!(
            max_err_ms <= 1.0,
            "1h closed-loop A/V drift {max_err_ms:.4} ms exceeds 1 ms"
        );
    }

    #[test]
    fn display_sync_disengage_reaches_bypassed_without_click_or_clock_jump() {
        let rate = 48_000u32;
        let ch = 2usize;
        let block = 480usize;
        let audio = Audio::new(true);
        audio.control().reset(0.0);
        let mut stage = ConsumerRateStage::new(rate, ch as u16).expect("consumer rate stage");
        let mut buf = vec![0.0f32; block * ch];
        let mut next_pts = 0i64;
        let mut phase = 0.0f64;
        let omega = 2.0 * std::f64::consts::PI * 440.0 / f64::from(rate);
        let max_step = (omega * 0.5 * 1.35) as f32;
        let mut refill = |s: &mut State| {
            while s.samples.len() / ch < rate as usize {
                let mut chunk = Vec::with_capacity(block * ch);
                for _ in 0..block {
                    let v = (phase.sin() * 0.5) as f32;
                    phase += omega;
                    for _ in 0..ch {
                        chunk.push(v);
                    }
                }
                push(s, next_pts, &chunk, ch);
                next_pts += block as i64;
            }
        };
        let mut prev_l: Option<f32> = None;
        let mut worst_jump = 0.0f32;
        for cb in 0..80 {
            {
                let mut s = audio.state.lock().unwrap();
                refill(&mut s);
            }
            let target = if cb < 30 { 1.001 } else { 1.0 };
            stage.render(&mut buf, &audio.state, target, 0.01);
            for i in 0..block {
                let v = buf[i * ch];
                if let Some(p) = prev_l {
                    worst_jump = worst_jump.max((v - p).abs());
                }
                prev_l = Some(v);
            }
        }
        assert!(
            stage.is_bypassed(),
            "expected ConsumerRateStage to reach Bypassed after returning to 1.0, got {:?}",
            stage.mode
        );
        let s = audio.state.lock().unwrap();
        assert!(!s.display_sync_active);
        assert_eq!(s.display_sync_speed, 1.0);
        assert!(
            worst_jump <= max_step,
            "click detected on disengage: worst_jump={worst_jump:.5} > max_step={max_step:.5}"
        );
    }
}
