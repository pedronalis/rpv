//! Streaming adapter over the proved progressive reconstruction routines.
use crate::{EntryPoint, Esc3, PictureType, SequenceHeader, advanced, inter, intra, simple};
use rpv_core::*;
use std::collections::VecDeque;

const MAX_PACKET: usize = 16 << 20;
const MAX_OUTPUT: usize = 64 << 20;
#[derive(Clone)]
enum Mode {
    Simple(simple::SimpleSequence),
    Advanced {
        sequence: Option<SequenceHeader>,
        entry: Option<EntryPoint>,
    },
}
enum Anchor {
    Simple(simple::PPicture),
    Advanced(intra::Planes),
}
pub struct Decoder {
    info: StreamInfo,
    mode: Mode,
    previous: Option<Anchor>,
    next: Option<Anchor>,
    rnd: bool,
    esc3: Esc3,
    first: bool,
    held: Option<VideoFrame>,
    output: VecDeque<VideoFrame>,
    output_bytes: usize,
    next_pts: i64,
    step: i64,
    drained: bool,
}
fn geometry(width: u32, height: u32) -> Result<()> {
    if width == 0
        || height == 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || width > 8192
        || height > 8192
        || u64::from(width) * u64::from(height) > 4096 * 2160
    {
        return Err(Error::Unsupported(
            "VC-1 progressive picture geometry".into(),
        ));
    }
    Ok(())
}
fn bytes(frame: &VideoFrame) -> usize {
    frame.planes.iter().map(|p| p.data.len()).sum()
}
impl Decoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        let mode = match &info.codec {
            Codec::Other(name) if name == "wmv3" => {
                geometry(info.width, info.height)?;
                Mode::Simple(simple::parse_sequence_header(&info.extradata)?)
            }
            Codec::Vc1 => Mode::Advanced {
                sequence: None,
                entry: None,
            },
            _ => return Err(Error::Unsupported("not VC-1/WMV3".into())),
        };
        let mut decoder = Self {
            info: info.clone(),
            mode,
            previous: None,
            next: None,
            rnd: false,
            esc3: Esc3::default(),
            first: true,
            held: None,
            output: VecDeque::new(),
            output_bytes: 0,
            next_pts: 0,
            step: 1,
            drained: false,
        };
        if matches!(decoder.mode, Mode::Advanced { .. }) {
            decoder.headers(&info.extradata)?;
        }
        Ok(decoder)
    }
    fn headers(&mut self, data: &[u8]) -> Result<()> {
        Self::check_input(data)?;
        for (code, payload) in crate::split_start_codes(data) {
            self.header(code, payload)?;
        }
        Ok(())
    }
    fn header(&mut self, code: u8, payload: &[u8]) -> Result<()> {
        match code {
            0x0f => {
                let sequence = crate::parse_sequence_header(&crate::unescape(payload))?;
                geometry(sequence.max_coded_width, sequence.max_coded_height)?;
                if let Mode::Advanced {
                    sequence: stored, ..
                } = &mut self.mode
                {
                    *stored = Some(sequence);
                }
            }
            0x0e => {
                if let Mode::Advanced {
                    sequence: Some(sequence),
                    entry,
                } = &mut self.mode
                {
                    let parsed = crate::parse_entry_point(&crate::unescape(payload), sequence)?;
                    geometry(parsed.coded_width, parsed.coded_height)?;
                    if entry.as_ref().is_some_and(|e| {
                        (e.coded_width, e.coded_height) != (parsed.coded_width, parsed.coded_height)
                    }) {
                        return Err(Error::Unsupported("VC-1 coded size changed".into()));
                    }
                    *entry = Some(parsed);
                }
            }
            _ => (),
        }
        Ok(())
    }
    fn check_input(data: &[u8]) -> Result<()> {
        if data.len() > MAX_PACKET
            || data
                .windows(3)
                .filter(|w| *w == [0, 0, 1])
                .take(65537)
                .count()
                > 65536
        {
            return Err(Error::Unsupported(
                "VC-1 packet/configuration budget".into(),
            ));
        }
        Ok(())
    }
    fn frame(&self, planes: &intra::Planes, pts: Option<i64>) -> VideoFrame {
        VideoFrame::new(VideoFrameParts {
            pts: pts.unwrap_or(i64::MIN),
            width: planes.width as u32,
            height: planes.height as u32,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            },
            planes: vec![
                Plane {
                    stride: planes.width,
                    data: planes.y.clone(),
                },
                Plane {
                    stride: planes.width / 2,
                    data: planes.u.clone(),
                },
                Plane {
                    stride: planes.width / 2,
                    data: planes.v.clone(),
                },
            ],
        })
    }
    fn emit(&mut self, mut frame: VideoFrame) -> Result<()> {
        let size = bytes(&frame);
        if self.output.len() >= 64 || size > MAX_OUTPUT.saturating_sub(self.output_bytes) {
            return Err(Error::Invalid("VC-1 output budget".into()));
        }
        if frame.pts == i64::MIN {
            frame.pts = self.next_pts;
        }
        self.next_pts = frame.pts.saturating_add(self.step);
        self.output_bytes += size;
        self.output.push_back(frame);
        Ok(())
    }
    fn order(&mut self, frame: VideoFrame, kind: PictureType, reorder: bool) -> Result<()> {
        let immediate = matches!(kind, PictureType::B | PictureType::Bi) || !reorder;
        let count = if immediate {
            1
        } else {
            usize::from(self.held.is_some()) + usize::from(self.first)
        };
        let size = if immediate {
            bytes(&frame)
        } else {
            self.held.as_ref().map_or(0, bytes) + if self.first { bytes(&frame) } else { 0 }
        };
        if count > 64usize.saturating_sub(self.output.len())
            || size > MAX_OUTPUT.saturating_sub(self.output_bytes)
        {
            return Err(Error::Invalid("VC-1 output budget".into()));
        }
        if immediate {
            return self.emit(frame);
        }
        if let Some(previous) = self.held.take() {
            self.emit(previous)?;
        }
        if self.first {
            self.first = false;
            self.emit(frame)
        } else {
            self.held = Some(frame);
            Ok(())
        }
    }
    fn simple(
        &mut self,
        packet: &Packet,
        sequence: simple::SimpleSequence,
    ) -> Result<Option<(VideoFrame, PictureType, bool)>> {
        let width = self.info.width as usize;
        let height = self.info.height as usize;
        let mut header = simple::parse_frame_header(
            &packet.data,
            &sequence,
            width.div_ceil(16),
            height.div_ceil(16),
        )?;
        header.update_rnd(self.rnd);
        let kind = header.picture_type;
        // Macroblocks cover whole 16x16 tiles; decode into the tiled size and keep the
        // picture size, so references extend from the last visible row as in FFmpeg.
        let (coded_width, coded_height) = (width.next_multiple_of(16), height.next_multiple_of(16));
        let crop = |planes| simple::crop(planes, width, height);
        let picture = match kind {
            PictureType::I => simple::PPicture {
                planes: crop(simple::decode_i_frame(
                    &packet.data,
                    &sequence,
                    &header,
                    coded_width,
                    coded_height,
                )?),
                motion: vec![[0, 0]; width.div_ceil(16) * height.div_ceil(16)],
            },
            PictureType::P => {
                let Some(Anchor::Simple(next)) = &self.next else {
                    return Err(Error::Invalid("VC-1 P without reference".into()));
                };
                let mut picture = simple::decode_p_frame(
                    &packet.data,
                    &sequence,
                    &header,
                    &next.planes,
                    coded_width,
                    coded_height,
                )?;
                picture.planes = crop(picture.planes);
                picture
            }
            PictureType::B => {
                let (Some(Anchor::Simple(previous)), Some(Anchor::Simple(next))) =
                    (&self.previous, &self.next)
                else {
                    return Err(Error::Invalid("VC-1 B without references".into()));
                };
                let planes = simple::decode_b_frame(
                    &packet.data,
                    &sequence,
                    &header,
                    previous,
                    next,
                    coded_width,
                    coded_height,
                )?;
                let planes = crop(planes);
                self.rnd = header.rnd;
                return Ok(Some((self.frame(&planes, packet.pts), kind, true)));
            }
            _ => return Err(Error::Unsupported("VC-1 Simple/Main picture type".into())),
        };
        let frame = self.frame(&picture.planes, packet.pts);
        self.previous = self.next.take();
        self.next = Some(Anchor::Simple(picture));
        self.rnd = header.rnd;
        Ok(Some((frame, kind, sequence.max_b_frames > 0)))
    }
    fn advanced(&mut self, packet: &Packet) -> Result<Option<(VideoFrame, PictureType, bool)>> {
        let pieces = crate::split_start_codes(&packet.data);
        let mut at = 0;
        let mut decoded = None;
        while at < pieces.len() {
            let (code, payload) = pieces[at];
            at += 1;
            if matches!(code, 0x0f | 0x0e) {
                self.header(code, payload)?;
                continue;
            }
            if code != 0x0d {
                continue;
            }
            let Mode::Advanced {
                sequence: Some(sequence),
                entry: Some(entry),
            } = &self.mode
            else {
                return Err(Error::Invalid("VC-1 sequence/entry point missing".into()));
            };
            let sequence = sequence.clone();
            let entry = entry.clone();
            let header = advanced::parse_advanced_frame_header(payload, &sequence, &entry)?;
            if header.fcm != advanced::FCM_PROGRESSIVE {
                return Err(Error::Unsupported("VC-1 interlaced picture".into()));
            }
            let mut extra = Vec::new();
            while at < pieces.len() && pieces[at].0 == 0x0b {
                extra.push(pieces[at].1);
                at += 1;
            }
            let slices = crate::parse_slices(&extra, &sequence, &entry, &header)?;
            let kind = header.picture_type;
            let planes = match kind {
                PictureType::I | PictureType::Bi => intra::decode_intra_frame_slices_state(
                    payload,
                    &entry,
                    &header,
                    &slices,
                    &mut self.esc3,
                )?,
                PictureType::P => {
                    let Some(Anchor::Advanced(next)) = &self.next else {
                        return Err(Error::Invalid("VC-1 P without reference".into()));
                    };
                    inter::decode_p_frame_slices_state(
                        payload,
                        &entry,
                        &header,
                        next,
                        &slices,
                        &mut self.esc3,
                    )?
                }
                PictureType::SkippedP => {
                    let Some(Anchor::Advanced(next)) = &self.next else {
                        return Err(Error::Invalid("VC-1 skipped without reference".into()));
                    };
                    intra::decode_skipped_frame(next)
                }
                PictureType::B => {
                    return Err(Error::Unsupported("VC-1 progressive Advanced B".into()));
                }
            };
            let frame = self.frame(&planes, packet.pts);
            if kind != PictureType::Bi {
                self.previous = self.next.take();
                self.next = Some(Anchor::Advanced(planes));
            }
            decoded = Some((frame, kind, true));
        }
        Ok(decoded)
    }
    pub fn drain(&mut self) -> Result<()> {
        if let Some(frame) = &self.held
            && (self.output.len() >= 64
                || bytes(frame) > MAX_OUTPUT.saturating_sub(self.output_bytes))
        {
            return Err(Error::Invalid("VC-1 output budget".into()));
        }
        if let Some(frame) = self.held.take() {
            self.emit(frame)?;
        }
        self.drained = true;
        Ok(())
    }
}
impl VideoDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        if self.drained {
            return Err(Error::Invalid("VC-1 packet after drain".into()));
        }
        Self::check_input(&packet.data)?;
        if matches!(self.mode, Mode::Advanced { .. })
            && packet
                .data
                .windows(4)
                .filter(|w| *w == [0, 0, 1, 0x0d])
                .take(2)
                .count()
                > 1
        {
            return Err(Error::Unsupported(
                "VC-1 requires one access unit per packet".into(),
            ));
        }
        let old_mode = self.mode.clone();
        let old_step = self.step;
        let old_pts = self.next_pts;
        let queued = self.output.len();
        let queued_bytes = self.output_bytes;
        if let Some(duration) = packet.duration.filter(|d| *d > 0) {
            self.step = duration;
        } else if packet.pts.is_none() {
            return Err(Error::Unsupported("VC-1 packet without timing".into()));
        }
        let result = match &self.mode {
            Mode::Simple(sequence) => self.simple(packet, sequence.clone()),
            Mode::Advanced { .. } => self.advanced(packet),
        }
        .and_then(|decoded| match decoded {
            Some((frame, kind, reorder)) => self.order(frame, kind, reorder),
            None => Ok(()),
        });
        if result.is_err() {
            // Preserve previously published output, discard every side effect of this AU.
            self.mode = old_mode;
            self.step = old_step;
            self.next_pts = old_pts;
            self.previous = None;
            self.next = None;
            self.first = true;
            self.rnd = false;
            self.esc3 = Esc3::default();
            self.output.truncate(queued);
            self.output_bytes = queued_bytes;
        }
        result
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        let frame = self.output.pop_front();
        if let Some(f) = &frame {
            self.output_bytes -= bytes(f);
        }
        Ok(frame)
    }
    fn flush(&mut self) {
        *self = Self::new(&self.info).expect("previously validated VC-1 configuration");
    }
}
