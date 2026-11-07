//! Bounded media read-ahead; the presentation thread never waits for a packet or decode fence.
use super::*;
use std::{sync::mpsc, thread};

#[cfg(test)]
#[path = "playback_stall_tests.rs"]
mod stall_tests;

const READY: usize = 4;

pub struct Metadata {
    attachments: Vec<Attachment>,
    streams: Vec<StreamInfo>,
}
impl Metadata {
    pub fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
}

enum Command {
    Seek(f64),
    Restore(crate::controls::Position),
    Audio,
    Subtitle,
}
struct Snapshot {
    current: Option<Frame>,
    duration: Option<Duration>,
    eof: bool,
    audio_index: Option<u32>,
    subtitle_index: Option<u32>,
    cues: Vec<crate::subtitle::Cue>,
    cues_version: u64,
}
impl Snapshot {
    fn take(media: &mut Decoder) -> Self {
        Self {
            current: media.current.take(),
            duration: media.duration(),
            eof: media.eof,
            audio_index: media.audio_index,
            subtitle_index: media.subtitle_index,
            cues: media.subtitle_cues.clone(),
            cues_version: media.cues_version,
        }
    }
}
enum Output {
    Cues(u64, u64, Vec<crate::subtitle::Cue>),
    End(u64, Option<Duration>),
    Reply(u64, Result<Snapshot>),
    Error(Error),
}
struct ReadyFrame {
    generation: u64,
    frame: Frame,
}
struct Pump {
    commands: Option<mpsc::Sender<(u64, Command)>>,
    output: Option<mpsc::Receiver<Output>>,
    frames: Option<mpsc::Receiver<ReadyFrame>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Pump {
    fn drop(&mut self) {
        self.commands.take();
        // Unblock a full output queue before joining; old image leases stay with the renderer.
        self.output.take();
        self.frames.take();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

pub struct Playback {
    direct: Option<Decoder>,
    worker: Option<Pump>,
    pub demux: Metadata,
    pub audio: crate::audio::AudioControl,
    pub current: Option<Frame>,
    pending: VecDeque<Frame>,
    pub time_base: Rational,
    pub eof: bool,
    pub audio_index: Option<u32>,
    pub subtitle_index: Option<u32>,
    pub subtitles_visible: bool,
    duration: Option<Duration>,
    cues: Vec<crate::subtitle::Cue>,
    cues_version: u64,
    generation: u64,
    sidecar: Vec<crate::subtitle::Cue>,
}
impl Playback {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self::from_decoder(Decoder::open(path)?))
    }
    pub(super) fn from_decoder(mut media: Decoder) -> Self {
        Self {
            demux: Metadata {
                attachments: media.demux.attachments().to_vec(),
                streams: media.demux.streams().to_vec(),
            },
            audio: media.audio.control(),
            current: media.current.take(),
            pending: VecDeque::new(),
            time_base: media.time_base,
            eof: media.eof,
            audio_index: media.audio_index,
            subtitle_index: media.subtitle_index,
            subtitles_visible: media.subtitles_visible,
            duration: media.duration(),
            cues: media.subtitle_cues.clone(),
            cues_version: media.cues_version,
            generation: 0,
            sidecar: media.sidecar.clone(),
            direct: Some(media),
            worker: None,
        }
    }
    pub fn use_device(&mut self, ctx: &Arc<DeviceContext>) -> Result<()> {
        if self.current.is_some() {
            return Err(Error::Invalid(
                "cannot replace a running video decoder".into(),
            ));
        }
        self.direct
            .as_mut()
            .ok_or_else(disconnected)?
            .use_device(ctx)
    }
    /// Call after preroll/restore, while the media clock is paused.
    pub fn start_buffering(&mut self) -> Result<()> {
        let Some(media) = self.direct.take() else {
            return Ok(());
        };
        let (commands, input) = mpsc::channel();
        let (frames, ready) = mpsc::sync_channel(READY);
        // Only frames consume capacity. Frame backpressure also bounds pending notices;
        // the single presentation consumer drains notices before and after receiving frames.
        let (output, replies) = mpsc::channel();
        let generation = self.generation;
        let worker = thread::Builder::new()
            .name("rpv-media".into())
            .spawn(move || decode(media, generation, input, frames, output))?;
        self.worker = Some(Pump {
            commands: Some(commands),
            output: Some(replies),
            frames: Some(ready),
            thread: Some(worker),
        });
        Ok(())
    }
    fn apply(&mut self, state: Snapshot) {
        self.current = state.current;
        self.duration = state.duration;
        self.eof = state.eof;
        self.audio_index = state.audio_index;
        self.subtitle_index = state.subtitle_index;
        self.cues = state.cues;
        self.cues_version = state.cues_version;
    }
    fn notice(&mut self, output: Output) -> Result<()> {
        match output {
            Output::Cues(generation, version, cues) if generation == self.generation => {
                if version != self.cues_version {
                    self.cues = cues;
                    self.cues_version = version;
                }
            }
            Output::End(generation, duration) if generation == self.generation => {
                self.eof = true;
                self.duration = duration;
            }
            Output::Error(error) => return Err(error),
            Output::Reply(_, _) => return Err(Error::Invalid("unexpected media reply".into())),
            _ => (),
        }
        Ok(())
    }
    fn drain_notices(&mut self) -> Result<()> {
        loop {
            let output = self
                .worker
                .as_ref()
                .ok_or_else(disconnected)?
                .output
                .as_ref()
                .unwrap()
                .try_recv();
            match output {
                Ok(output) => self.notice(output)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
            }
        }
    }
    fn select_current(&mut self, time: f64) {
        while self
            .pending
            .front()
            .is_some_and(|f| self.current.is_none() || seconds(f.pts(), self.time_base) <= time)
        {
            self.current = self.pending.pop_front();
        }
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        if let Some(media) = &mut self.direct {
            media.current = self.current.take();
            media.advance(time)?;
            let state = Snapshot::take(media);
            self.apply(state);
            return Ok(());
        }
        self.drain_notices()?;
        for _ in 0..READY {
            self.select_current(time);
            if self.pending.len() >= READY {
                return Ok(());
            }
            match self
                .worker
                .as_ref()
                .ok_or_else(disconnected)?
                .frames
                .as_ref()
                .unwrap()
                .try_recv()
            {
                Ok(ReadyFrame { generation, frame }) => {
                    if generation == self.generation {
                        self.pending.push_back(frame);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
            }
            self.drain_notices()?;
        }
        self.select_current(time);
        Ok(())
    }
    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn command(&mut self, command: Command) -> Result<()> {
        self.pending.clear();
        self.current = None;
        if let Some(media) = &mut self.direct {
            execute(media, command)?;
            let state = Snapshot::take(media);
            self.apply(state);
            return Ok(());
        }
        self.generation = self.generation.wrapping_add(1);
        self.worker
            .as_ref()
            .ok_or_else(disconnected)?
            .commands
            .as_ref()
            .unwrap()
            .send((self.generation, command))
            .map_err(|_| disconnected())?;
        // Consume the old bounded output before awaiting the acknowledged new generation.
        loop {
            // Draining frames unblocks a producer that was already publishing the old generation.
            for _ in 0..READY {
                if self.pending.len() >= READY {
                    break;
                }
                match self
                    .worker
                    .as_ref()
                    .unwrap()
                    .frames
                    .as_ref()
                    .unwrap()
                    .try_recv()
                {
                    Ok(ReadyFrame { generation, frame }) if generation == self.generation => {
                        self.pending.push_back(frame)
                    }
                    Ok(_) => (),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
                }
            }
            let output = self
                .worker
                .as_ref()
                .unwrap()
                .output
                .as_ref()
                .unwrap()
                .recv_timeout(Duration::from_millis(1));
            match output {
                Ok(Output::Reply(generation, state)) if generation == self.generation => {
                    let state = state?;
                    self.apply(state);
                    return Ok(());
                }
                Ok(output) => self.notice(output)?,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(disconnected()),
            }
        }
    }
    pub fn seek(&mut self, time: f64) -> Result<()> {
        self.command(Command::Seek(time))
    }
    pub fn restore(&mut self, saved: &crate::controls::Position) -> Result<()> {
        self.command(Command::Restore(saved.clone()))
    }
    pub fn cycle_audio(&mut self) -> Result<()> {
        self.command(Command::Audio)
    }
    pub fn cycle_subtitle(&mut self) -> Result<()> {
        self.command(Command::Subtitle)
    }
    /// Selected subtitle data, retaining rich ASS events for the compositor.
    pub fn subtitle_cues(&self) -> &[crate::subtitle::Cue] {
        if !self.subtitles_visible {
            &[]
        } else if self.sidecar.is_empty() {
            &self.cues
        } else {
            &self.sidecar
        }
    }
    pub fn subtitle(&self, time: f64) -> String {
        crate::subtitle::active(self.subtitle_cues(), time)
    }
}
fn disconnected() -> Error {
    Error::Invalid("media worker stopped".into())
}
fn execute(media: &mut Decoder, command: Command) -> Result<()> {
    match command {
        Command::Seek(time) => media.seek(time),
        Command::Restore(position) => media.restore(&position),
        Command::Audio => media.cycle_audio(),
        Command::Subtitle => media.cycle_subtitle(),
    }
}
fn decode(
    mut media: Decoder,
    mut generation: u64,
    commands: mpsc::Receiver<(u64, Command)>,
    frames: mpsc::SyncSender<ReadyFrame>,
    output: mpsc::Sender<Output>,
) {
    let mut ended = false;
    let mut cues_version = None;
    loop {
        let command = if ended {
            match commands.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        } else {
            match commands.try_recv() {
                Ok(c) => Some(c),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        };
        if let Some((next, command)) = command {
            generation = next;
            let state = execute(&mut media, command).map(|()| Snapshot::take(&mut media));
            cues_version = Some(media.cues_version);
            if output.send(Output::Reply(generation, state)).is_err() {
                return;
            }
            ended = false;
            continue;
        }
        if media.pending.is_empty()
            && let Err(error) = media.fill_one()
        {
            let _ = output.send(Output::Error(error));
            return;
        }
        if cues_version != Some(media.cues_version) {
            if output
                .send(Output::Cues(
                    generation,
                    media.cues_version,
                    media.subtitle_cues.clone(),
                ))
                .is_err()
            {
                return;
            }
            cues_version = Some(media.cues_version);
        }
        if let Some(frame) = media.pending.pop_front() {
            if frames.send(ReadyFrame { generation, frame }).is_err() {
                return;
            }
        } else if media.eof {
            if output
                .send(Output::End(generation, media.duration()))
                .is_err()
            {
                return;
            }
            ended = true;
        }
    }
}
