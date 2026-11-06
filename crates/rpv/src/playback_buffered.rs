//! Bounded media read-ahead; the presentation thread never waits for a packet or decode fence.
use super::*;
use std::{sync::mpsc, thread};

#[cfg(test)]
#[path = "playback_stall_tests.rs"]
mod stall_tests;

const READY: usize = 4;

pub struct Metadata {
    attachments: Vec<Attachment>,
}
impl Metadata {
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
        }
    }
}
enum Output {
    Frame(Frame),
    Cues(Vec<crate::subtitle::Cue>),
    End(Option<Duration>),
    Reply(Result<Snapshot>),
    Error(Error),
}
struct Pump {
    commands: Option<mpsc::Sender<Command>>,
    output: Option<mpsc::Receiver<Output>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Pump {
    fn drop(&mut self) {
        self.commands.take();
        // Unblock a full output queue before joining; old image leases stay with the renderer.
        self.output.take();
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
        let (output, replies) = mpsc::sync_channel(READY);
        let worker = thread::Builder::new()
            .name("rpv-media".into())
            .spawn(move || decode(media, input, output))?;
        self.worker = Some(Pump {
            commands: Some(commands),
            output: Some(replies),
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
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        if let Some(media) = &mut self.direct {
            media.current = self.current.take();
            media.advance(time)?;
            let state = Snapshot::take(media);
            self.apply(state);
            return Ok(());
        }
        loop {
            while self
                .pending
                .front()
                .is_some_and(|f| self.current.is_none() || seconds(f.pts(), self.time_base) <= time)
            {
                self.current = self.pending.pop_front();
            }
            if self.pending.len() >= READY {
                return Ok(());
            }
            match self
                .worker
                .as_ref()
                .ok_or_else(disconnected)?
                .output
                .as_ref()
                .unwrap()
                .try_recv()
            {
                Ok(Output::Frame(frame)) => self.pending.push_back(frame),
                Ok(Output::Cues(cues)) => self.cues = cues,
                Ok(Output::End(duration)) => {
                    self.eof = true;
                    self.duration = duration;
                }
                Ok(Output::Error(error)) => return Err(error),
                Ok(Output::Reply(_)) => {
                    return Err(Error::Invalid("unexpected media reply".into()));
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
            }
        }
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
        let worker = self.worker.as_mut().ok_or_else(disconnected)?;
        worker
            .commands
            .as_ref()
            .unwrap()
            .send(command)
            .map_err(|_| disconnected())?;
        // Consume the old bounded output before awaiting the acknowledged new generation.
        loop {
            match worker
                .output
                .as_ref()
                .unwrap()
                .recv()
                .map_err(|_| disconnected())?
            {
                Output::Reply(state) => {
                    let state = state?;
                    self.apply(state);
                    return Ok(());
                }
                Output::Error(error) => return Err(error),
                _ => (),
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
    pub fn subtitle(&self, time: f64) -> String {
        if !self.subtitles_visible {
            return String::new();
        }
        crate::subtitle::active(
            if self.sidecar.is_empty() {
                &self.cues
            } else {
                &self.sidecar
            },
            time,
        )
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
fn decode(mut media: Decoder, commands: mpsc::Receiver<Command>, output: mpsc::SyncSender<Output>) {
    let mut ended = false;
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
        if let Some(command) = command {
            let state = execute(&mut media, command).map(|()| Snapshot::take(&mut media));
            if output.send(Output::Reply(state)).is_err() {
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
        if output
            .send(Output::Cues(media.subtitle_cues.clone()))
            .is_err()
        {
            return;
        }
        if let Some(frame) = media.pending.pop_front() {
            if output.send(Output::Frame(frame)).is_err() {
                return;
            }
        } else if media.eof {
            if output.send(Output::End(media.duration())).is_err() {
                return;
            }
            ended = true;
        }
    }
}
