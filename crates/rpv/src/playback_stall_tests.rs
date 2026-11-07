use super::*;
use std::{sync::mpsc, thread};

struct GatedDemux {
    inner: Box<dyn Demuxer>,
    entered: Option<mpsc::Sender<()>>,
    release: mpsc::Receiver<()>,
}
impl Demuxer for GatedDemux {
    fn streams(&self) -> &[StreamInfo] {
        self.inner.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }
    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
    fn seek(&mut self, time: Duration, mode: SeekMode) -> Result<()> {
        self.inner.seek(time, mode)
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(entered) = self.entered.take() {
            entered.send(()).unwrap();
            self.release.recv().unwrap();
        }
        self.inner.read_packet()
    }
}

#[test]
fn buffered_video_remains_presentable_while_read_ahead_is_blocked() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
    let mut media = Decoder::open(&path).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    assert!(media.pending.len() >= 2);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    media.demux = Box::new(GatedDemux {
        inner: media.demux,
        entered: Some(entered_tx),
        release: release_rx,
    });
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    let (presented_tx, presented_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let presentation = thread::spawn(move || {
        until(|| {
            media.advance(0.1).unwrap();
            media
                .current
                .as_ref()
                .is_some_and(|f| seconds(f.pts(), media.time_base) >= 0.075)
        });
        presented_tx
            .send(media.current.as_ref().unwrap().pts())
            .unwrap();
        while matches!(finish_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            media.advance(0.1).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let displayed = presented_rx.recv_timeout(Duration::from_secs(1));
    release_tx.send(()).unwrap();
    finish_tx.send(()).unwrap();
    presentation.join().unwrap();
    assert!(
        displayed.is_ok(),
        "reading ahead blocked presentation of already decoded video"
    );
}

fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv")
}

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "media worker did not make progress"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn buffered_output_preserves_every_frame_plane_pts_and_eof_duration() {
    use rpv_bridge::BridgeVideoDecoder;
    let mut demux = rpv_mkv::MkvDemuxer::open(&fixture()).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut oracle = BridgeVideoDecoder::new(&info).unwrap();
    let mut expected = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream == info.index {
            oracle.send(&packet).unwrap();
            while let Some(frame) = oracle.receive().unwrap() {
                expected.push(frame);
            }
        }
    }
    oracle.finish().unwrap();
    while let Some(frame) = oracle.receive().unwrap() {
        expected.push(frame);
    }
    assert_eq!(expected.len(), 48);
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.start_buffering().unwrap();
    for frame in expected {
        let at = seconds(frame.pts, info.time_base) + 0.000_001;
        until(|| {
            media.advance(at).unwrap();
            media.current.as_ref().is_some_and(|f| f.pts() >= frame.pts)
        });
        let Frame::Cpu(actual) = media.current.as_ref().unwrap() else {
            panic!("CPU fixture")
        };
        assert_eq!(actual.pts, frame.pts);
        assert_eq!((actual.width, actual.height), (frame.width, frame.height));
        assert_eq!(actual.planes.len(), frame.planes.len());
        for (actual, expected) in actual.planes.iter().zip(&frame.planes) {
            assert_eq!(actual.stride, expected.stride);
            assert_eq!(actual.data, expected.data);
        }
    }
    until(|| {
        media.advance(10.0).unwrap();
        media.eof
    });
    assert!((1.9..2.1).contains(&media.duration().unwrap().as_secs_f64()));
}

#[test]
fn buffered_seek_and_track_changes_discard_old_generation_without_deadlock() {
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    media.start_buffering().unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.pending.len() >= 2
    });
    media.seek(1.0).unwrap();
    assert!((media.audio.clock() - 1.0).abs() < 0.1);
    until(|| {
        media.advance(1.0).unwrap();
        media.current.is_some()
    });
    assert!((seconds(media.current.as_ref().unwrap().pts(), media.time_base) - 1.0).abs() < 0.05);
    let audio = media.audio_index;
    media.cycle_audio().unwrap();
    assert_eq!(media.audio_index, audio);
    assert_eq!(media.audio_index, Some(1));
    assert!((media.audio.clock() - 1.0).abs() < 0.1);
    let subtitle = media.subtitle_index;
    media.cycle_subtitle().unwrap();
    assert_ne!(media.subtitle_index, subtitle);
    media.seek(0.0).unwrap();
    assert_eq!(media.current.as_ref().unwrap().pts(), 0);
}

#[test]
fn dropping_buffered_playback_unblocks_a_full_output_queue() {
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.pending.len() >= 4
    });
    let (done, completed) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(media);
        done.send(()).unwrap();
    });
    completed
        .recv_timeout(Duration::from_secs(5))
        .expect("joining blocked on an undrained output queue");
    worker.join().unwrap();
}

#[test]
fn buffered_unknown_duration_includes_a_longer_audio_tail() {
    for (name, minimum, maximum) in [("no-duration.mkv", 1.9, 2.1), ("audio-tail.mkv", 3.0, 3.1)] {
        let path = fixture().with_file_name(name);
        let mut media = Playback::open(&path).unwrap();
        assert!(media.duration().is_none());
        media.audio.pause(true);
        media.start_buffering().unwrap();
        until(|| {
            media.advance(10.0).unwrap();
            media.eof
        });
        assert!((minimum..maximum).contains(&media.duration().unwrap().as_secs_f64()));
    }
}

#[test]
fn unchanged_five_thousand_cues_leave_four_frame_slots_available() {
    let mut media = Decoder::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    media.pending.truncate(4);
    assert_eq!(media.pending.len(), 4);
    media.subtitle_cues = (0..5000)
        .map(|i| crate::subtitle::Cue {
            start: 0.0,
            end: 10000.0,
            text: format!("Caption {i}"),
        })
        .collect();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    media.demux = Box::new(GatedDemux {
        inner: media.demux,
        entered: Some(entered_tx),
        release: release_rx,
    });
    let (commands, input) = mpsc::channel();
    let (frames_tx, frames_rx) = mpsc::sync_channel(READY);
    let (output, replies) = mpsc::channel();
    let worker = thread::spawn(move || decode(media, 0, input, frames_tx, output));
    // Reaching the next read proves that all four initial frames fit without consuming the channel.
    let entered = entered_rx.recv_timeout(Duration::from_secs(5));
    let messages: Vec<_> = replies.try_iter().collect();
    let frames = frames_rx.try_iter().count();
    let captions = messages
        .iter()
        .filter(|m| matches!(m, Output::Cues(_, _, _)))
        .count();
    drop(commands);
    drop(replies);
    drop(frames_rx);
    let _ = release_tx.send(());
    worker.join().unwrap();
    assert!(
        entered.is_ok(),
        "caption messages consumed the four frame slots"
    );
    assert_eq!(frames, 4);
    assert_eq!(captions, 1, "unchanged captions were cloned more than once");
    let Output::Cues(_, _, cues) = &messages[0] else {
        panic!("expected initial captions")
    };
    assert_eq!(cues.len(), 5000);
    assert_eq!(cues.first().unwrap().text, "Caption 0");
    assert_eq!(cues.last().unwrap().text, "Caption 4999");
}
