//! Device-paced audio and an explicit silent clock when no output is available.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rpv_core::AudioFrame;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

struct State {
    samples: VecDeque<f32>,
    blocks: VecDeque<(i64, usize)>,
    queued_end: Option<i64>,
    start: f64,
    played: u64,
    anchor: Instant,
    at_anchor: f64,
    latency: f64,
    paused: bool,
    volume: f32,
    muted: bool,
    initialized: bool,
    eof: bool,
    input_total: u64,
    output_total: u64,
    input_rate: u32,
}
pub struct Audio {
    state: Arc<Mutex<State>>,
    _stream: Option<cpal::Stream>,
    pub rate: u32,
    pub channels: u16,
    pub simulated: bool,
}
impl Audio {
    pub fn new(force_test: bool) -> Self {
        let mut this = Self {
            state: Arc::new(Mutex::new(State {
                samples: VecDeque::new(),
                blocks: VecDeque::new(),
                queued_end: None,
                start: 0.0,
                played: 0,
                anchor: Instant::now(),
                at_anchor: 0.0,
                latency: 0.0,
                paused: false,
                volume: 1.0,
                muted: false,
                initialized: false,
                eof: false,
                input_total: 0,
                output_total: 0,
                input_rate: 0,
            })),
            _stream: None,
            rate: 48000,
            channels: 2,
            simulated: true,
        };
        if !force_test && let Err(e) = this.open() {
            eprintln!("rpv: saída de áudio indisponível ({e}); relógio de teste sem som");
        }
        this
    }
    fn open(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no default output")?;
        let supported = device.default_output_config()?;
        let config: cpal::StreamConfig = supported.clone().into();
        self.rate = config.sample_rate;
        self.channels = config.channels;
        let shared = self.state.clone();
        let rate = self.rate;
        let channels = self.channels;
        let error = |e| eprintln!("rpv: erro de áudio: {e}");
        macro_rules! stream {
            ($ty:ty) => {
                device.build_output_stream(
                    &config,
                    move |data: &mut [$ty], info: &cpal::OutputCallbackInfo| {
                        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                        let latency = info
                            .timestamp()
                            .playback
                            .duration_since(&info.timestamp().callback)
                            .map_or(0.0, |d| d.as_secs_f64());
                        fill(data, &mut state, rate, channels, latency);
                    },
                    error,
                    None,
                )?
            };
        }
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => stream!(f32),
            cpal::SampleFormat::I16 => stream!(i16),
            cpal::SampleFormat::U16 => stream!(u16),
            other => return Err(format!("unsupported device format {other}").into()),
        };
        stream.play()?;
        self._stream = Some(stream);
        self.simulated = false;
        Ok(())
    }
    pub fn enqueue(&mut self, frame: &AudioFrame, pts: f64) {
        if frame.channels == 0 || frame.sample_rate == 0 {
            return;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.initialized {
            s.start = pts;
            s.at_anchor = pts;
            s.anchor = Instant::now();
            s.initialized = true;
        }
        if self.simulated {
            return;
        }
        if s.input_rate != frame.sample_rate {
            s.input_total = 0;
            s.output_total = 0;
            s.input_rate = frame.sample_rate;
        }
        let input_frames = frame.samples.len() / frame.channels as usize;
        let previous_input = s.input_total;
        s.input_total += input_frames as u64;
        let end = s.input_total * self.rate as u64 / frame.sample_rate as u64;
        let count = (end - s.output_total) as usize;
        let desired = ((pts - s.start) * self.rate as f64).round() as i64;
        let start = s
            .queued_end
            .filter(|&end| desired.abs_diff(end) <= self.rate as u64 / 500)
            .unwrap_or(desired);
        if count == 0 {
            return;
        }
        // Carry fractional sample position across blocks; phase 5 replaces linear interpolation.
        for i in 0..count {
            let pos = ((s.output_total + i as u64) as f64 * frame.sample_rate as f64
                / self.rate as f64
                - previous_input as f64)
                .max(0.0);
            let a = (pos as usize).min(input_frames.saturating_sub(1));
            let b = (a + 1).min(input_frames.saturating_sub(1));
            let t = (pos - a as f64).clamp(0.0, 1.0) as f32;
            for ch in 0..self.channels as usize {
                let channel = ch.min(frame.channels as usize - 1);
                let x = frame.samples[a * frame.channels as usize + channel];
                let y = frame.samples[b * frame.channels as usize + channel];
                s.samples.push_back(x + (y - x) * t);
            }
        }
        s.blocks.push_back((start, count));
        s.queued_end = Some(start + count as i64);
        s.output_total = end;
    }
    pub fn control(&self) -> AudioControl {
        AudioControl {
            state: self.state.clone(),
            rate: self.rate,
            simulated: self.simulated,
        }
    }
    pub fn clock(&self) -> f64 {
        self.control().clock()
    }
    pub fn reset(&mut self, time: f64) {
        self.control().reset(time);
    }
    pub fn pause(&mut self, paused: bool) {
        self.control().pause(paused);
    }
    pub fn resume_after(&mut self, until_visible: f64) {
        self.control().resume_after(until_visible);
    }
    pub fn finish(&mut self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).eof = true;
    }
    pub fn volume(&mut self, delta: f32) {
        self.control().volume(delta);
    }
    pub fn mute(&mut self) {
        self.control().mute();
    }
}
fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(
    data: &mut [T],
    s: &mut State,
    rate: u32,
    channels: u16,
    latency: f64,
) {
    s.latency = latency;
    if s.paused || (s.eof && s.samples.is_empty()) {
        for out in data {
            *out = T::from_sample(0.0);
        }
        return;
    }
    s.at_anchor = s.start + s.played as f64 / rate as f64;
    s.anchor = Instant::now();
    for frame in data.chunks_mut(channels as usize) {
        while let Some(&(start, count)) = s.blocks.front() {
            if start >= s.played as i64 {
                break;
            }
            let skip = ((s.played as i64 - start) as usize).min(count);
            s.samples
                .drain(..(skip * channels as usize).min(s.samples.len()));
            if skip == count {
                s.blocks.pop_front();
            } else {
                let block = s.blocks.front_mut().unwrap();
                block.0 += skip as i64;
                block.1 -= skip;
                break;
            }
        }
        let ready = s
            .blocks
            .front()
            .is_some_and(|&(start, _)| start == s.played as i64);
        for out in frame {
            let value = if ready {
                s.samples.pop_front().unwrap_or(0.0)
            } else {
                0.0
            };
            *out = T::from_sample(if s.muted { 0.0 } else { value * s.volume });
        }
        if ready {
            let block = s.blocks.front_mut().unwrap();
            block.0 += 1;
            block.1 -= 1;
            if block.1 == 0 {
                s.blocks.pop_front();
            }
        }
        s.played += 1;
    }
}

#[cfg(test)]
#[path = "audio_resample_tests.rs"]
mod resample_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_clock_counts_samples_and_subtracts_latency() {
        let mut a = Audio::new(true);
        a.simulated = false;
        let mut s = a.state.lock().unwrap();
        s.samples.extend(vec![0.25; 960]);
        s.blocks.push_back((0, 480));
        let mut out = [0f32; 960];
        fill(&mut out, &mut s, 48000, 2, 0.005);
        assert_eq!(out[0], 0.25);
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
        let s = a.state.lock().unwrap();
        assert_eq!(s.samples.len() / 2, 111455);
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
        assert!(second.iter().all(|&x| x == 0.5));
    }
}

/// Shares clock and transport controls without owning or moving the output stream.
#[derive(Clone)]
pub struct AudioControl {
    state: Arc<Mutex<State>>,
    rate: u32,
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
        // A fresh 1,024-frame 44.1 kHz block contains floor(1024 * 48000 / 44100) output frames.
        assert_eq!(audio.state.lock().unwrap().samples.len(), 1114 * 2);
    }
}
impl AudioControl {
    pub fn clock(&self) -> f64 {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.paused {
            s.at_anchor
        } else if self.simulated {
            s.at_anchor + s.anchor.elapsed().as_secs_f64()
        } else {
            // Do not run beyond the samples actually accepted by the output callback.
            let clock = s.at_anchor + s.anchor.elapsed().as_secs_f64() - s.latency;
            if s.eof && s.samples.is_empty() {
                clock.max(0.0)
            } else {
                clock
                    .min(s.start + s.played as f64 / self.rate as f64)
                    .max(0.0)
            }
        }
    }
    pub fn pause(&mut self, paused: bool) {
        let clock = self.clock();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.at_anchor = clock;
        s.anchor = Instant::now();
        s.paused = paused;
    }
    /// Unpauses so that the clock reaches its current position only once the frames already queued
    /// on the swapchain, which still show the paused image, are on screen.
    pub fn resume_after(&mut self, until_visible: f64) {
        let clock = self.clock();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Real output already delays the first sample by its latency; only the remainder is padded.
        let latency = if self.simulated { 0.0 } else { s.latency };
        let samples = ((until_visible - latency).max(0.0) * self.rate as f64).round() as i64;
        let shift = samples as f64 / self.rate as f64;
        // The timeline starts `shift` earlier, so the output plays that much silence first.
        s.start -= shift;
        for block in &mut s.blocks {
            block.0 += samples;
        }
        if let Some(end) = &mut s.queued_end {
            *end += samples;
        }
        s.at_anchor = clock - shift;
        s.anchor = Instant::now();
        s.paused = false;
    }
    pub fn volume(&mut self, delta: f32) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.volume = (s.volume + delta).clamp(0.0, 1.0);
    }
    pub fn mute(&mut self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.muted = !s.muted;
    }
    pub fn reset(&mut self, time: f64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.input_total = 0;
        s.output_total = 0;
        s.input_rate = 0;
        s.blocks.clear();
        s.queued_end = None;
        s.samples.clear();
        s.eof = false;
        s.start = time;
        s.played = 0;
        s.at_anchor = time;
        s.anchor = Instant::now();
        s.initialized = true;
    }
}
