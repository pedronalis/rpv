//! Device-paced audio and an explicit silent clock when no output is available.
use std::{collections::VecDeque, sync::{Arc, Mutex}, time::Instant};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rpv_core::AudioFrame;

struct State {
    samples: VecDeque<f32>, start: f64, played: u64, anchor: Instant, at_anchor: f64,
    latency: f64, paused: bool, volume: f32, muted: bool, initialized: bool,
}
pub struct Audio {
    state: Arc<Mutex<State>>, _stream: Option<cpal::Stream>,
    pub rate: u32, pub channels: u16, pub simulated: bool,
}
impl Audio {
    pub fn new(force_test: bool) -> Self {
        let mut this = Self { state: Arc::new(Mutex::new(State { samples: VecDeque::new(), start: 0.0, played: 0, anchor: Instant::now(), at_anchor: 0.0, latency: 0.0, paused: false, volume: 1.0, muted: false, initialized: false })), _stream: None, rate: 48000, channels: 2, simulated: true };
        if !force_test && let Err(e) = this.open() { eprintln!("rpv: saída de áudio indisponível ({e}); relógio de teste sem som"); }
        this
    }
    fn open(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let device = cpal::default_host().default_output_device().ok_or("no default output")?;
        let supported = device.default_output_config()?;
        let config: cpal::StreamConfig = supported.clone().into();
        self.rate = config.sample_rate; self.channels = config.channels;
        let shared = self.state.clone();
        let rate = self.rate; let channels = self.channels;
        let error = |e| eprintln!("rpv: erro de áudio: {e}");
        macro_rules! stream {
            ($ty:ty) => { device.build_output_stream(&config, move |data: &mut [$ty], info: &cpal::OutputCallbackInfo| {
                let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                let latency = info.timestamp().playback.duration_since(&info.timestamp().callback).map_or(0.0, |d| d.as_secs_f64());
                fill(data, &mut state, rate, channels, latency);
            }, error, None)? };
        }
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => stream!(f32), cpal::SampleFormat::I16 => stream!(i16), cpal::SampleFormat::U16 => stream!(u16),
            other => return Err(format!("unsupported device format {other}").into())
        };
        stream.play()?;
        self._stream = Some(stream); self.simulated = false;
        Ok(())
    }
    pub fn enqueue(&mut self, frame: &AudioFrame, pts: f64) {
        if frame.channels == 0 || frame.sample_rate == 0 { return; }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.initialized {
            s.start = pts; s.at_anchor = pts; s.anchor = Instant::now(); s.initialized = true;
        }
        if self.simulated { return; }
        // Linear conversion is temporary until the native resampler in phase 5.
        let input_frames = frame.samples.len()/frame.channels as usize;
        let count = (input_frames as u64 * self.rate as u64 / frame.sample_rate as u64) as usize;
        for i in 0..count {
            let pos = i as f64 * frame.sample_rate as f64 / self.rate as f64;
            let a = pos as usize; let b = (a+1).min(input_frames.saturating_sub(1)); let t = (pos-a as f64) as f32;
            for ch in 0..self.channels as usize {
                let channel = ch.min(frame.channels as usize-1);
                let x = frame.samples[a*frame.channels as usize+channel]; let y = frame.samples[b*frame.channels as usize+channel];
                s.samples.push_back(x+(y-x)*t);
            }
        }
    }
    pub fn clock(&self) -> f64 {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.paused { s.at_anchor } else if self.simulated { s.at_anchor+s.anchor.elapsed().as_secs_f64() } else {
            // Do not run beyond the samples actually accepted by the output callback.
            (s.at_anchor+s.anchor.elapsed().as_secs_f64()-s.latency).min(s.start+s.played as f64/self.rate as f64).max(0.0)
        }
    }
    pub fn reset(&mut self, time: f64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.samples.clear(); s.start = time; s.played = 0; s.at_anchor = time; s.anchor = Instant::now(); s.initialized = true;
    }
    pub fn pause(&mut self, paused: bool) {
        let clock = self.clock();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.at_anchor = clock; s.anchor = Instant::now(); s.paused = paused;
    }
    pub fn volume(&mut self, delta: f32) { let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner()); s.volume = (s.volume+delta).clamp(0.0, 1.0); }
    pub fn mute(&mut self) { let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner()); s.muted = !s.muted; }
}
fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(data: &mut [T], s: &mut State, rate: u32, channels: u16, latency: f64) {
    s.at_anchor = s.start+s.played as f64/rate as f64; s.anchor = Instant::now(); s.latency = latency;
    let mut consumed = 0;
    for out in data {
        let value = if s.paused { 0.0 } else if let Some(v) = s.samples.pop_front() { consumed += 1; v } else { 0.0 };
        *out = T::from_sample(if s.muted { 0.0 } else { value*s.volume });
    }
    s.played += consumed/channels as u64;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_clock_counts_samples_and_subtracts_latency() {
        let mut a = Audio::new(true); a.simulated = false;
        let mut s = a.state.lock().unwrap();
        s.samples.extend(vec![0.25; 960]);
        let mut out = [0f32; 960];
        fill(&mut out, &mut s, 48000, 2, 0.005);
        assert_eq!(out[0], 0.25); assert_eq!(s.played, 480);
        s.at_anchor = 0.1; s.start = 0.1; s.played = 4800; s.anchor = Instant::now();
        drop(s);
        assert!((a.clock()-0.095).abs() < 0.001);
    }
    #[test]
    fn pause_and_seek_do_not_advance_or_keep_stale_samples() {
        let mut a = Audio::new(true); a.reset(12.0); a.pause(true);
        assert!((a.clock()-12.0).abs() < 0.001);
        a.state.lock().unwrap().samples.push_back(1.0); a.reset(30.0);
        assert!(a.state.lock().unwrap().samples.is_empty());
        assert_eq!(a.clock(), 30.0);
    }
}
