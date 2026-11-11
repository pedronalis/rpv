//! Streaming adapter over the proved progressive reconstruction routines.
use crate::field::{self, FieldGrid, FieldRef};
use crate::intfr::{self, IntfrFrame};
use crate::{
    EntryPoint, Esc3, PictureType, SequenceHeader, advanced, bframe, inter, intra, simple,
};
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
    Advanced(Box<AdvancedAnchor>),
}
/// An Advanced-profile reference picture with what later pictures read from
/// it: progressive direct vectors, or the interlaced motion bookkeeping.
struct AdvancedAnchor {
    planes: intra::Planes,
    /// Per-macroblock direct-mode vectors of a progressive picture.
    motion: Vec<[i16; 2]>,
    /// Frame-interlaced motion of an interlaced picture.
    frame: Option<IntfrFrame>,
    /// Field motion of an interlaced picture.
    field: Option<FieldRef>,
}
fn advanced_anchor(anchor: &Option<Anchor>) -> Option<&AdvancedAnchor> {
    match anchor {
        Some(Anchor::Advanced(a)) => Some(a),
        _ => None,
    }
}
impl AdvancedAnchor {
    fn progressive(planes: intra::Planes, motion: Vec<[i16; 2]>) -> Self {
        Self {
            planes,
            motion,
            frame: None,
            field: None,
        }
    }
    fn interlaced(frame: IntfrFrame) -> Self {
        let field = FieldRef {
            planes: frame.planes.clone(),
            mbw: frame.mbw,
            mbh: frame.mbh,
            mv: frame.mv_back.clone(),
            mv_f: frame.mv_f.clone(),
            mb_intra: frame.is_intra.clone(),
        };
        Self {
            planes: frame.planes.clone(),
            motion: Vec::new(),
            frame: Some(frame),
            field: Some(field),
        }
    }
    /// Direct-mode vectors for a progressive B; an interlaced anchor has none
    /// in the progressive layout, so its macroblocks predict from zero.
    fn motion(&self, count: usize) -> std::borrow::Cow<'_, [[i16; 2]]> {
        if self.motion.len() == count {
            std::borrow::Cow::Borrowed(&self.motion)
        } else {
            std::borrow::Cow::Owned(vec![[0, 0]; count])
        }
    }
    /// Interlaced bookkeeping; a progressive anchor reads as intra with zero
    /// motion, as an I picture does.
    fn frame(&self) -> IntfrFrame {
        self.frame.clone().unwrap_or_else(|| {
            let mbw = self.planes.width.div_ceil(16);
            let mbh = self.planes.height.div_ceil(16);
            IntfrFrame {
                planes: self.planes.clone(),
                mbw,
                mbh,
                mv_back: vec![[0, 0]; (mbw * 2 + 1) * mbh * 2],
                mv_back_stride: mbw * 2 + 1,
                mv_f: vec![0; (mbw * 2 + 1) * mbh * 2],
                fieldtx: Vec::new(),
                ttblk: Vec::new(),
                cbp: Vec::new(),
                is_intra: vec![1; mbw * mbh],
            }
        })
    }
    fn field(&self) -> FieldRef {
        self.field.clone().unwrap_or_else(|| {
            let frame = self.frame();
            FieldRef {
                planes: frame.planes,
                mbw: frame.mbw,
                mbh: frame.mbh,
                mv: frame.mv_back,
                mv_f: frame.mv_f,
                mb_intra: frame.is_intra,
            }
        })
    }
}
pub struct Decoder {
    info: StreamInfo,
    mode: Mode,
    previous: Option<Anchor>,
    next: Option<Anchor>,
    rnd: bool,
    esc3: Esc3,
    refdist: u32,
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
            refdist: 0,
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
        // Main-profile tools this reconstruction does not implement: refuse
        // them so the player uses the next decoder instead of wrong pictures.
        let missing = if sequence.dquant != 0 {
            Some("quantizer changes per macroblock")
        } else if header.rangeredfrm {
            Some("range reduction")
        } else if header.x8_type {
            Some("X8 intra pictures")
        } else if sequence.multires && header.respic != 0 {
            Some("multiresolution pictures")
        } else if sequence.overlap
            && header.pq >= 9
            && matches!(header.picture_type, PictureType::I | PictureType::P)
        {
            Some("overlap smoothing")
        } else {
            None
        };
        if let Some(tool) = missing {
            return Err(Error::Unsupported(format!("VC-1 Simple/Main {tool}")));
        }
        let kind = header.picture_type;
        // Macroblocks cover whole 16x16 tiles. Simple/Main references keep the
        // tiled size: motion reaches the decoded rows below the picture and the
        // edge extends from the last tiled row (FFmpeg's default v_edge_pos).
        let (coded_width, coded_height) = (width.next_multiple_of(16), height.next_multiple_of(16));
        let crop = |planes: &crate::intra::Planes| simple::crop(planes.clone(), width, height);
        let picture = match kind {
            PictureType::I => simple::PPicture {
                planes: simple::decode_i_frame(
                    &packet.data,
                    &sequence,
                    &header,
                    coded_width,
                    coded_height,
                )?,
                motion: vec![[0, 0]; width.div_ceil(16) * height.div_ceil(16)],
            },
            PictureType::P => {
                let Some(Anchor::Simple(next)) = &self.next else {
                    return Err(Error::Invalid("VC-1 P without reference".into()));
                };
                simple::decode_p_frame(
                    &packet.data,
                    &sequence,
                    &header,
                    &next.planes,
                    coded_width,
                    coded_height,
                )?
            }
            PictureType::B if self.previous.is_none() => {
                // No forward reference yet: dropped, as by the reference.
                return Ok(None);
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
                self.rnd = header.rnd;
                return Ok(Some((self.frame(&crop(&planes), packet.pts), kind, true)));
            }
            _ => return Err(Error::Unsupported("VC-1 Simple/Main picture type".into())),
        };
        let frame = self.frame(&crop(&picture.planes), packet.pts);
        self.previous = self.next.take();
        if kind == PictureType::P
            && header.mv_mode == simple::MvMode::IntensityComp
            && let Some(Anchor::Simple(previous)) = &mut self.previous
        {
            // B pictures between this P and its reference see the reference
            // through the same intensity compensation.
            previous.planes = simple::intensity_compensate(
                &previous.planes,
                header.lumscale.into(),
                header.lumshift.into(),
            );
        }
        self.next = Some(Anchor::Simple(picture));
        self.rnd = header.rnd;
        Ok(Some((frame, kind, sequence.max_b_frames > 0)))
    }
    fn advanced(&mut self, packet: &Packet) -> Result<Option<(VideoFrame, PictureType, bool)>> {
        // A packet without a leading start code is one picture's payload
        // (the frame start code is implied, as in ASF and Matroska).
        // A second-field start code may follow it (interlaced WVC1 in AVI/ASF).
        let pieces = if packet.data.starts_with(&[0, 0, 1]) {
            crate::split_start_codes(&packet.data)
        } else {
            let end = packet
                .data
                .windows(3)
                .position(|w| w == [0, 0, 1])
                .unwrap_or(packet.data.len());
            let mut pieces = vec![(0x0d, &packet.data[..end])];
            pieces.extend(crate::split_start_codes(&packet.data[end..]));
            pieces
        };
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
            let mut header = advanced::parse_advanced_frame_header(payload, &sequence, &entry)?;
            if header.picture_type == PictureType::B {
                // B pictures inherit the reference distance of the last anchor.
                header.set_refdist(self.refdist);
            } else if matches!(header.picture_type, PictureType::P | PictureType::I) {
                self.refdist = header.refdist;
            }
            let mut extra = Vec::new();
            while at < pieces.len() && pieces[at].0 == 0x0b {
                extra.push(pieces[at].1);
                at += 1;
            }
            let second = if header.fcm == advanced::FCM_FIELD_INTERLACE
                && at < pieces.len()
                && pieces[at].0 == 0x0c
            {
                at += 1;
                Some(pieces[at - 1].1)
            } else {
                None
            };
            if header.fcm == advanced::FCM_FIELD_INTERLACE
                && (!extra.is_empty() || pieces.get(at).is_some_and(|p| p.0 == 0x0b))
            {
                return Err(Error::Unsupported("VC-1 field picture slices".into()));
            }
            let slices = crate::parse_slices(&extra, &sequence, &entry, &header)?;
            let kind = header.picture_type;
            if matches!(kind, PictureType::B | PictureType::Bi) && self.previous.is_none() {
                // Like the reference, B pictures before a forward reference
                // exists (an open GOP at the start) are dropped.
                continue;
            }
            let anchor = advanced_picture(
                advanced_anchor(&self.previous),
                advanced_anchor(&self.next),
                &mut self.esc3,
                payload,
                second,
                &sequence,
                &entry,
                &header,
                &slices,
            )?;
            let frame = self.frame(&anchor.planes, packet.pts);
            if !matches!(kind, PictureType::B | PictureType::Bi) {
                self.previous = self.next.take();
                self.next = Some(Anchor::Advanced(Box::new(anchor)));
                if kind == PictureType::P
                    && header.fcm == advanced::FCM_PROGRESSIVE
                    && header.mv_mode == Some(advanced::MvMode::IntensityComp)
                    && let Some(Anchor::Advanced(previous)) = &mut self.previous
                {
                    // B pictures before this P see its reference through the
                    // same intensity compensation.
                    previous.planes = simple::intensity_compensate(
                        &previous.planes,
                        header.lumscale,
                        header.lumshift,
                    );
                }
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
            self.refdist = 0;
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
/// Decode one Advanced-profile picture: progressive, frame-interlaced or
/// a field pair.
#[allow(clippy::too_many_arguments)]
fn advanced_picture(
    last: Option<&AdvancedAnchor>,
    next: Option<&AdvancedAnchor>,
    esc3: &mut Esc3,
    payload: &[u8],
    second: Option<&[u8]>,
    sequence: &SequenceHeader,
    entry: &EntryPoint,
    header: &advanced::AdvancedFrameHeader,
    slices: &[crate::Slice],
) -> Result<AdvancedAnchor> {
    let kind = header.picture_type;
    let missing = || Error::Invalid(format!("VC-1 {kind:?} picture without reference"));
    if header.fcm != advanced::FCM_PROGRESSIVE
        && entry.overlap
        && (header.pq >= 9
            || (matches!(kind, PictureType::I | PictureType::Bi)
                && header.condover != advanced::CONDOVER_NONE))
    {
        // Interlaced overlap smoothing is not reconstructed: refuse instead
        // of showing unsmoothed pictures.
        return Err(Error::Unsupported(
            "VC-1 interlaced overlap smoothing".into(),
        ));
    }
    if header.fcm == advanced::FCM_FIELD_INTERLACE {
        let (ref_last, ref_next) = match kind {
            PictureType::P | PictureType::SkippedP => {
                (Some(next.ok_or_else(missing)?.field()), None)
            }
            PictureType::B => (
                Some(last.ok_or_else(missing)?.field()),
                Some(next.ok_or_else(missing)?.field()),
            ),
            _ => (None, None),
        };
        let (width, height) = (entry.coded_width as usize, entry.coded_height as usize);
        let mut planes = intra::Planes {
            width,
            height,
            y: vec![0; width * height],
            u: vec![0; width / 2 * (height / 2)],
            v: vec![0; width / 2 * (height / 2)],
        };
        let mut grid = FieldGrid::new(entry.coded_width, entry.coded_height);
        field::decode_field_picture(
            payload,
            header.bits,
            entry,
            header,
            &mut planes,
            u8::from(!header.tff),
            0,
            ref_last.as_ref(),
            ref_next.as_ref(),
            None,
            &mut grid,
            esc3,
        )?;
        let Some(second) = second else {
            return Err(Error::Invalid(
                "VC-1 field picture without second field".into(),
            ));
        };
        let second_header =
            advanced::parse_advanced_field_header(second, 0, sequence, entry, header)?;
        let woven = planes.clone();
        field::decode_field_picture(
            second,
            second_header.bits,
            entry,
            &second_header,
            &mut planes,
            u8::from(second_header.tff),
            1,
            ref_last.as_ref(),
            ref_next.as_ref(),
            Some(&woven),
            &mut grid,
            esc3,
        )?;
        let reference = field::finish_ref(planes.clone(), &grid);
        return Ok(AdvancedAnchor::interlaced(IntfrFrame {
            planes,
            mbw: grid.mbw,
            mbh: grid.full_mbh,
            mv_back: reference.mv,
            mv_back_stride: grid.b8stride,
            mv_f: reference.mv_f,
            fieldtx: Vec::new(),
            ttblk: Vec::new(),
            cbp: Vec::new(),
            is_intra: reference.mb_intra,
        }));
    }
    let interlaced = header.fcm == advanced::FCM_FRAME_INTERLACE;
    let mb_count =
        (entry.coded_width as usize).div_ceil(16) * (entry.coded_height as usize).div_ceil(16);
    Ok(match kind {
        PictureType::I | PictureType::Bi => {
            let planes =
                intra::decode_intra_frame_slices_state(payload, entry, header, slices, esc3)?;
            AdvancedAnchor::progressive(planes, vec![[0, 0]; mb_count])
        }
        PictureType::SkippedP => {
            let next = next.ok_or_else(missing)?;
            AdvancedAnchor::progressive(
                intra::decode_skipped_frame(&next.planes),
                vec![[0, 0]; mb_count],
            )
        }
        PictureType::P if interlaced => {
            let next = next.ok_or_else(missing)?;
            AdvancedAnchor::interlaced(intfr::decode_p_frame_intfr_slices_state(
                payload,
                entry,
                header,
                &next.planes,
                slices,
                esc3,
            )?)
        }
        PictureType::P => {
            let next = next.ok_or_else(missing)?;
            let (planes, motion) =
                inter::decode_p_frame_motion(payload, entry, header, &next.planes, slices, esc3)?;
            AdvancedAnchor::progressive(planes, motion)
        }
        PictureType::B if interlaced => {
            let (last, next) = (last.ok_or_else(missing)?, next.ok_or_else(missing)?);
            let following = next.frame();
            AdvancedAnchor::interlaced(intfr::decode_b_frame_intfr_slices_state(
                payload,
                entry,
                header,
                &last.planes,
                &next.planes,
                &following.mv_back,
                following.mv_back_stride,
                slices,
                esc3,
            )?)
        }
        PictureType::B => {
            let (last, next) = (last.ok_or_else(missing)?, next.ok_or_else(missing)?);
            let planes = bframe::decode_b_frame_slices_state(
                payload,
                entry,
                header,
                &last.planes,
                &next.planes,
                &next.motion(mb_count),
                slices,
                esc3,
            )?;
            AdvancedAnchor::progressive(planes, Vec::new())
        }
    })
}
