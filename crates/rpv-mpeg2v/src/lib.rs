//! Software MPEG-1 and MPEG-2 video decoder.
//!
//! The decoder parses the elementary stream itself: sequence, GOP, picture and slice
//! headers, macroblocks with I/P/B prediction (frame and field pictures), and the exact
//! integer IDCT selected by FFmpeg for MPEG-2. Output frames are 8-bit 4:2:0 or 4:2:2
//! planes in presentation order.

#![forbid(unsafe_code)]

mod bits;
mod decode;
mod idct;
mod tables;
mod vlc;

use std::collections::VecDeque;
use std::sync::Arc;

use bits::{Bits, find_start_code};
use rpv_core::{
    Codec, ColorInfo, Error, Packet, PixelFormat, Plane, Rational, Result, VideoDecoder, VideoFrame,
};

pub(crate) const MAX_FRAME_BYTES: usize = 64 << 20;
const MAX_BUFFERED_BYTES: usize = 64 << 20;
const MAX_MARKERS: usize = 65536;
const MAX_OUTPUT_BYTES: usize = 64 << 20;
const MAX_OUTPUT_FRAMES: usize = 64;

#[derive(Clone)]
pub(crate) struct Seq {
    pub width: usize,
    pub height: usize,
    pub mb_width: usize,
    /// Frame macroblock rows: twice the number of rows of one field in an
    /// interlaced sequence, as in the reference decoder.
    pub mb_height: usize,
    pub chroma_format: u8,
    pub progressive_sequence: bool,
    pub mpeg2: bool,
    frame_ticks: f64,
    pub intra: [[u8; 64]; 2],
    pub inter: [[u8; 64]; 2],
}

impl Seq {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            mb_width: 0,
            mb_height: 0,
            chroma_format: 1,
            progressive_sequence: true,
            mpeg2: false,
            frame_ticks: 1.0,
            intra: [tables::DEFAULT_INTRA_MATRIX; 2],
            inter: [tables::DEFAULT_INTER_MATRIX; 2],
        }
    }

    fn dimensions(&mut self) {
        self.mb_width = self.width.div_ceil(16);
        self.mb_height = if self.mpeg2 && !self.progressive_sequence {
            self.height.div_ceil(32) * 2
        } else {
            self.height.div_ceil(16)
        };
    }

    fn chroma_width(&self) -> usize {
        self.mb_width * 8
    }

    fn chroma_height(&self) -> usize {
        let full = self.mb_height * 16;
        if self.chroma_format == 1 {
            full / 2
        } else {
            full
        }
    }
}

pub(crate) struct Frame {
    pub width: usize,
    pub height: usize,
    pub cwidth: usize,
    pub cheight: usize,
    pub chroma_format: u8,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub tr: u16,
    pub top: bool,
    pub bottom: bool,
    pub pts: Option<i64>,
    pub dummy: bool,
    pub scan_mode: rpv_core::ScanMode,
    pub mb_qscale: Vec<u8>,
    pub row_offset_mb: usize,
    pub band_mb_end: usize,
}

impl Frame {
    pub fn new(seq: &Seq) -> Option<Self> {
        let width = seq.mb_width * 16;
        let height = seq.mb_height * 16;
        let cwidth = seq.chroma_width();
        let cheight = seq.chroma_height();
        let bytes = width * height + 2 * cwidth * cheight;
        if width == 0 || height == 0 || bytes > MAX_FRAME_BYTES {
            return None;
        }
        Some(Self {
            width,
            height,
            cwidth,
            cheight,
            chroma_format: seq.chroma_format,
            y: vec![0; width * height],
            u: vec![0; cwidth * cheight],
            v: vec![0; cwidth * cheight],
            tr: 0,
            top: false,
            bottom: false,
            pts: None,
            dummy: false,
            scan_mode: rpv_core::ScanMode::Unknown,
            mb_qscale: vec![0; seq.mb_width * seq.mb_height],
            row_offset_mb: 0,
            band_mb_end: seq.mb_height,
        })
    }

    pub fn new_band(seq: &Seq, row_offset_mb: usize, band_mb_end: usize) -> Option<Self> {
        if row_offset_mb >= band_mb_end || band_mb_end > seq.mb_height {
            return None;
        }
        let width = seq.mb_width * 16;
        let height = seq.mb_height * 16;
        let cwidth = seq.chroma_width();
        let cheight = seq.chroma_height();
        let rows = band_mb_end - row_offset_mb;
        let c_rows_per_mb = if seq.chroma_format == 1 { 8 } else { 16 };
        Some(Self {
            width,
            height,
            cwidth,
            cheight,
            chroma_format: seq.chroma_format,
            y: vec![0; rows * 16 * width],
            u: vec![0; rows * c_rows_per_mb * cwidth],
            v: vec![0; rows * c_rows_per_mb * cwidth],
            tr: 0,
            top: false,
            bottom: false,
            pts: None,
            dummy: false,
            scan_mode: rpv_core::ScanMode::Unknown,
            mb_qscale: vec![0; seq.mb_width * rows],
            row_offset_mb,
            band_mb_end,
        })
    }

    pub fn stride(&self, plane: usize) -> usize {
        if plane == 0 { self.width } else { self.cwidth }
    }

    pub fn plane(&self, plane: usize) -> &[u8] {
        match plane {
            0 => &self.y,
            1 => &self.u,
            _ => &self.v,
        }
    }

    pub fn plane_mut(&mut self, plane: usize) -> &mut [u8] {
        match plane {
            0 => &mut self.y,
            1 => &mut self.u,
            _ => &mut self.v,
        }
    }

    fn dummy(seq: &Seq) -> Self {
        let mut frame = Self::new(seq).expect("dummy frame dimensions");
        frame.y.fill(0x80);
        frame.u.fill(0x80);
        frame.v.fill(0x80);
        frame.top = true;
        frame.bottom = true;
        frame.dummy = true;
        frame
    }

    fn clone_frame(&self) -> Self {
        Self {
            width: self.width,
            height: self.height,
            cwidth: self.cwidth,
            cheight: self.cheight,
            chroma_format: self.chroma_format,
            y: self.y.clone(),
            u: self.u.clone(),
            v: self.v.clone(),
            tr: self.tr,
            top: self.top,
            bottom: self.bottom,
            pts: self.pts,
            dummy: self.dummy,
            scan_mode: self.scan_mode,
            mb_qscale: self.mb_qscale.clone(),
            row_offset_mb: self.row_offset_mb,
            band_mb_end: self.band_mb_end,
        }
    }

    fn matches_sequence(&self, seq: &Seq) -> bool {
        self.width == seq.mb_width * 16
            && self.height == seq.mb_height * 16
            && self.chroma_format == seq.chroma_format
            && self.cwidth == seq.chroma_width()
            && self.cheight == seq.chroma_height()
    }
}

pub(crate) struct Refs<'a> {
    pub last: Option<&'a Frame>,
    pub next: Option<&'a Frame>,
    /// First field of the frame currently being completed, when decoding its second field.
    pub current: Option<&'a Frame>,
}

#[derive(Clone)]
pub(crate) struct Picture {
    pub tr: u16,
    pub ptype: u8,
    pub structure: u8,
    pub top_field_first: bool,
    pub frame_pred_frame_dct: bool,
    pub concealment_motion_vectors: bool,
    pub q_scale_type: bool,
    pub intra_vlc_format: bool,
    pub alternate_scan: bool,
    pub repeat_first_field: bool,
    pub progressive_frame: bool,
    pub intra_dc_precision: u8,
    pub f_code: [[u8; 2]; 2],
    pub full_pel: [bool; 2],
}

impl Picture {
    fn new() -> Self {
        Self {
            tr: 0,
            ptype: 0,
            structure: 3,
            top_field_first: false,
            frame_pred_frame_dct: true,
            concealment_motion_vectors: false,
            q_scale_type: false,
            intra_vlc_format: false,
            alternate_scan: false,
            repeat_first_field: false,
            progressive_frame: true,
            intra_dc_precision: 0,
            f_code: [[1, 1], [1, 1]],
            full_pel: [false, false],
        }
    }
}

enum Flow {
    Done,
    NeedMore,
}

struct Decoded {
    frame: Frame,
    is_b: bool,
    second_field: bool,
    next: usize,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Times {
    pts: Option<i64>,
    dts: Option<i64>,
}

pub struct Decoder {
    buf: Vec<u8>,
    pos: usize,
    seq: Seq,
    /// Timestamps of the packet that introduced each buffered byte offset.
    markers: VecDeque<(usize, Times)>,
    time_base: Rational,
    output_dts: Option<i64>,
    fraction: f64,
    last_ref: Option<Arc<Frame>>,
    next_ref: Option<Arc<Frame>>,
    pending_field: Option<Arc<Frame>>,
    /// Completed frames in decode order, used to reconstruct the frame buffer
    /// reuse that a damaged field would otherwise leave undefined.
    completed: VecDeque<Arc<Frame>>,
    output: VecDeque<VideoFrame>,
    output_bytes: usize,
    limit_exceeded: bool,
    unsupported_chroma: bool,
    eof: bool,
    flushed: bool,
    synthetic_pts: i64,
    pool: Option<rpv_core::pool::WorkerPool>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self::with_time_base(Rational { num: 0, den: 1 })
    }

    /// The container clock is needed only for pictures without PTS or DTS.
    pub fn with_time_base(time_base: Rational) -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            seq: Seq::new(),
            markers: VecDeque::new(),
            time_base,
            output_dts: None,
            fraction: 0.0,
            last_ref: None,
            next_ref: None,
            pending_field: None,
            completed: VecDeque::new(),
            output: VecDeque::new(),
            output_bytes: 0,
            limit_exceeded: false,
            unsupported_chroma: false,
            eof: false,
            flushed: false,
            synthetic_pts: 0,
            pool: None,
        }
    }

    fn ensure_pool(&mut self) -> Option<&rpv_core::pool::WorkerPool> {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 4);
        if workers <= 1 {
            return None;
        }
        if self.pool.is_none() {
            self.pool = rpv_core::pool::WorkerPool::new("rpv-mpeg2v", workers).ok();
        }
        self.pool.as_ref()
    }

    fn times_at(&self, offset: usize) -> Times {
        let mut pts = Times::default();
        for &(at, value) in &self.markers {
            if at > offset {
                break;
            }
            pts = value;
        }
        pts
    }

    fn append(&mut self, data: &[u8], pts: Times) {
        let at = self.buf.len();
        if self
            .markers
            .back()
            .is_none_or(|&(_, previous)| previous != pts)
        {
            self.markers.push_back((at, pts));
        }
        self.buf.extend_from_slice(data);
    }

    fn compact(&mut self) {
        if self.pos < (1 << 20) {
            return;
        }
        let cut = self.pos;
        let pts = self.times_at(cut);
        self.buf.drain(..cut);
        self.pos = 0;
        while let Some(&(at, _)) = self.markers.front() {
            if at < cut {
                self.markers.pop_front();
            } else {
                break;
            }
        }
        for entry in &mut self.markers {
            entry.0 -= cut;
        }
        if self.markers.front().is_none_or(|&(at, _)| at != 0) {
            self.markers.push_front((0, pts));
        }
    }

    fn pump(&mut self) -> Flow {
        loop {
            if self.limit_exceeded || self.unsupported_chroma {
                return Flow::Done;
            }
            let Some((at, code)) = find_start_code(&self.buf, self.pos) else {
                self.pos = self.buf.len().saturating_sub(3);
                return Flow::NeedMore;
            };
            self.pos = at;
            match code {
                0x00 => match self.decode_picture(at) {
                    Ok(decoded) => {
                        // I and P pictures are held for one reference. For an unstamped
                        // picture use the DTS at output, never its own decode time.
                        if !decoded.second_field {
                            self.output_dts = self.times_at(at).dts;
                        }
                        self.pos = decoded.next;
                        self.commit(decoded);
                        if self.pending_field.is_none() {
                            self.output_dts = None;
                        }
                    }
                    Err(Flow::NeedMore) => return Flow::NeedMore,
                    Err(Flow::Done) => {
                        // Damaged picture: skip its start code and keep scanning.
                        self.pos = at + 4;
                    }
                },
                0xb3 => match self.parse_sequence(at) {
                    Some(next) => self.pos = next,
                    None => {
                        return Flow::NeedMore;
                    }
                },
                0xb5 => match self.parse_extension_at(at) {
                    Some(next) => self.pos = next,
                    None => return Flow::NeedMore,
                },
                0xb8 => {
                    if at + 8 <= self.buf.len() {
                        self.pos = at + 8;
                    } else {
                        return Flow::NeedMore;
                    }
                }
                0xb7 => {
                    self.pos = at + 4;
                    return Flow::Done;
                }
                _ => self.pos = at + 4,
            }
            self.compact();
        }
    }

    fn commit(&mut self, decoded: Decoded) {
        let Decoded {
            frame,
            is_b,
            second_field,
            ..
        } = decoded;
        let complete = second_field || (frame.top && frame.bottom);
        let frame = Arc::new(frame);
        if complete {
            self.completed.push_back(frame.clone());
            while self.completed.len() > 4 {
                self.completed.pop_front();
            }
        }
        if second_field {
            self.pending_field = None;
            if !is_b {
                self.next_ref = Some(frame.clone());
                if let Some(last) = self.last_ref.clone() {
                    self.push_output(last);
                }
            } else {
                self.push_output(frame);
            }
            return;
        }
        let structure = if frame.top && frame.bottom {
            3
        } else if frame.top {
            1
        } else {
            2
        };
        if structure == 3 {
            if !is_b {
                self.last_ref = self.next_ref.take();
                self.next_ref = Some(frame.clone());
                if let Some(last) = self.last_ref.clone() {
                    self.push_output(last);
                }
            } else {
                self.push_output(frame);
            }
        } else {
            if !is_b {
                self.last_ref = self.next_ref.take();
                self.next_ref = Some(frame.clone());
            }
            self.pending_field = Some(frame);
        }
    }

    fn push_output(&mut self, frame: Arc<Frame>) {
        if frame.dummy {
            return;
        }
        let seq = &self.seq;
        let width = seq.width.min(frame.width);
        let height = seq.height.min(frame.height);
        if width == 0 || height == 0 {
            return;
        }
        let chroma_format = frame.chroma_format;
        let (cw, ch) = if chroma_format == 1 {
            (width.div_ceil(2), height.div_ceil(2))
        } else {
            (width.div_ceil(2), height)
        };
        let bytes = width * height + 2 * cw * ch;
        if bytes > MAX_OUTPUT_BYTES.saturating_sub(self.output_bytes)
            || self.output.len() >= MAX_OUTPUT_FRAMES
        {
            self.limit_exceeded = true;
            return;
        }
        let mut planes = Vec::with_capacity(3);
        for (plane, pw, ph) in [(0usize, width, height), (1, cw, ch), (2, cw, ch)] {
            let source = frame.plane(plane);
            let stride = frame.stride(plane);
            let data = if stride == pw && ph * stride == source.len() {
                source.to_vec()
            } else {
                let mut data = Vec::with_capacity(pw * ph);
                for row in 0..ph {
                    let at = row * stride;
                    data.extend_from_slice(&source[at..at + pw]);
                }
                data
            };
            planes.push(Plane { stride: pw, data });
        }
        let pts = if let Some(value) = frame.pts.or(self.output_dts.take()) {
            self.fraction = 0.0;
            value
        } else {
            self.synthetic_pts
        };
        let step = seq.frame_ticks + self.fraction;
        self.synthetic_pts = pts.saturating_add(step.round() as i64);
        self.fraction = step - step.round();
        self.output_bytes += bytes;
        let mut vf = VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: width as u32,
            height: height as u32,
            format: if chroma_format == 1 {
                PixelFormat::Yuv420p
            } else {
                PixelFormat::Yuv422p
            },
            color: ColorInfo {
                matrix: if height > 576 { 1 } else { 5 },
                primaries: 5,
                transfer: 5,
                full_range: false,
            },
            planes,
        });
        vf.set_scan_mode(frame.scan_mode);
        let mb_width = frame.width / 16;
        let mb_height = frame.height / 16;
        let mut nonzero: Vec<u8> = frame
            .mb_qscale
            .iter()
            .copied()
            .filter(|&q| q != 0)
            .collect();
        if !nonzero.is_empty() && frame.mb_qscale.len() == mb_width * mb_height {
            nonzero.sort_unstable();
            let median_qs = nonzero[nonzero.len() / 2];
            let steps: Vec<f64> = frame
                .mb_qscale
                .iter()
                .map(|&q| 2.0 * f64::from(if q == 0 { median_qs } else { q }))
                .collect();
            let mut m = vf.metadata();
            m.cleanup_codec = Some(rpv_core::video_metadata::CleanupCodec::Mpeg2);
            m.quantizer = rpv_core::Quantizer::mpeg(
                rpv_core::video_metadata::CleanupCodec::Mpeg2,
                2.0 * f64::from(median_qs),
            );
            vf = vf.with_metadata(m);
            let map = rpv_core::video_metadata::BlockQpMap::from_steps(
                rpv_core::video_metadata::CleanupCodec::Mpeg2,
                mb_width as u32,
                mb_height as u32,
                &steps,
            )
            .and_then(|map| map.crop_luma(0, 0, width, height));
            vf.set_block_qp(map.map(std::sync::Arc::new));
        }
        self.output.push_back(vf);
    }

    /// Releases the delayed reference frames before a sequence change, so the last
    /// frame of the previous sequence is presented instead of being dropped.
    fn flush_references(&mut self) {
        self.last_ref = None;
        self.pending_field = None;
        if let Some(last) = self.next_ref.take() {
            self.push_output(last);
        }
    }

    fn parse_sequence(&mut self, at: usize) -> Option<usize> {
        let mut bits = Bits::at(&self.buf, at + 4);
        let width = bits.read(12)? as usize;
        let height = bits.read(12)? as usize;
        let _aspect = bits.read(4)?;
        let rate = bits.read(4)? as usize;
        let _bit_rate = bits.read(18)?;
        if bits.read_bit()? != 1 {
            return None;
        }
        let _vbv = bits.read(10)?;
        let _constrained = bits.read_bit()?;
        let mut seq = Seq::new();
        seq.width = width;
        seq.height = height;
        seq.mpeg2 = false;
        let rates = [
            0.0,
            24000.0 / 1001.0,
            24.0,
            25.0,
            30000.0 / 1001.0,
            30.0,
            50.0,
            60000.0 / 1001.0,
            60.0,
        ];
        if self.time_base.num > 0 && self.time_base.den > 0 && (1..rates.len()).contains(&rate) {
            seq.frame_ticks = self.time_base.den as f64 / self.time_base.num as f64 / rates[rate];
        }
        if bits.read_bit()? != 0 {
            load_matrix(&mut bits, &mut seq.intra, true)?;
            seq.intra[1] = seq.intra[0];
        }
        if bits.read_bit()? != 0 {
            load_matrix(&mut bits, &mut seq.inter, false)?;
            seq.inter[1] = seq.inter[0];
        }
        seq.dimensions();
        let align = (bits.bit_pos()).div_ceil(8);
        let next = find_start_code(&self.buf, align)?;
        // Only the coded size is known before the sequence extension arrives; the
        // extension refines chroma format and progressive_sequence, so comparing
        // those here would reset the reference frames on every new sequence header
        // (and silently drop the last delayed frame of the previous sequence).
        if self.seq.width != seq.width || self.seq.height != seq.height {
            self.flush_references();
        }
        self.seq = seq;
        Some(next.0)
    }

    fn parse_extension_at(&mut self, at: usize) -> Option<usize> {
        if at + 5 > self.buf.len() {
            return None;
        }
        let mut bits = Bits::at(&self.buf, at + 4);
        let id = bits.read(4)?;
        match id {
            1 => {
                let _profile_and_level = bits.read(8)?;
                let progressive = bits.read_bit()? != 0;
                let chroma = bits.read(2)?;
                if !matches!(chroma, 1 | 2) {
                    self.unsupported_chroma = true;
                    return None;
                }
                let h_ext = bits.read(2)? as usize;
                let v_ext = bits.read(2)? as usize;
                let _rate_ext = bits.read(12)?;
                if bits.read_bit()? != 1 {
                    return None;
                }
                let _vbv = bits.read(8)?;
                let _low_delay = bits.read_bit()?;
                let freq_num = bits.read(2)? + 1;
                let freq_den = bits.read(5)? + 1;
                // The extension can end at a packet boundary. Commit its
                // multiplier only once the parser can advance past it.
                let next = find_start_code(&self.buf, bits.bit_pos().div_ceil(8))?.0;
                if self.time_base.num > 0 && self.time_base.den > 0 {
                    self.seq.frame_ticks *= freq_den as f64 / freq_num as f64;
                }
                self.seq.mpeg2 = true;
                self.seq.progressive_sequence = progressive;
                self.seq.chroma_format = chroma as u8;
                self.seq.width |= h_ext << 12;
                self.seq.height |= v_ext << 12;
                self.seq.dimensions();
                return Some(next);
            }
            2 => {
                bits.skip(3)?;
                if bits.read_bit()? != 0 {
                    bits.skip(24)?;
                }
                bits.skip(14)?;
                bits.skip(1)?;
                bits.skip(14)?;
            }
            3 => {
                if bits.read_bit()? != 0 {
                    load_matrix(&mut bits, &mut self.seq.intra, true)?;
                }
                if bits.read_bit()? != 0 {
                    load_matrix(&mut bits, &mut self.seq.inter, false)?;
                }
                if bits.read_bit()? != 0 {
                    let mut matrix = [[0u8; 64]; 2];
                    load_matrix(&mut bits, &mut matrix, true)?;
                    self.seq.intra[1] = matrix[0];
                }
                if bits.read_bit()? != 0 {
                    let mut matrix = [[0u8; 64]; 2];
                    load_matrix(&mut bits, &mut matrix, false)?;
                    self.seq.inter[1] = matrix[0];
                }
            }
            _ => {}
        }
        let align = (bits.bit_pos()).div_ceil(8);
        Some(find_start_code(&self.buf, align)?.0)
    }

    fn decode_picture(&mut self, at: usize) -> std::result::Result<Decoded, Flow> {
        if [&self.last_ref, &self.next_ref, &self.pending_field]
            .into_iter()
            .flatten()
            .any(|frame| !frame.matches_sequence(&self.seq))
        {
            self.flush_references();
        }
        self.completed
            .retain(|frame| frame.matches_sequence(&self.seq));
        let mut bits = Bits::at(&self.buf, at + 4);
        let tr = bits.read(10).ok_or(Flow::Done)? as u16;
        let ptype = bits.read(3).ok_or(Flow::Done)? as u8;
        if ptype == 0 || ptype > 3 {
            return Err(Flow::Done);
        }
        let _vbv = bits.read(16).ok_or(Flow::Done)?;
        let mut pic = Picture::new();
        pic.tr = tr;
        pic.ptype = ptype;
        if ptype == 2 || ptype == 3 {
            pic.full_pel[0] = bits.read_bit().ok_or(Flow::Done)? != 0;
            let mut code = bits.read(3).ok_or(Flow::Done)? as u8;
            if code == 0 {
                code = 1;
            }
            pic.f_code[0] = [code, code];
        }
        if ptype == 3 {
            pic.full_pel[1] = bits.read_bit().ok_or(Flow::Done)? != 0;
            let mut code = bits.read(3).ok_or(Flow::Done)? as u8;
            if code == 0 {
                code = 1;
            }
            pic.f_code[1] = [code, code];
        }
        loop {
            let extra = bits.read_bit().ok_or(Flow::Done)?;
            if extra == 0 {
                break;
            }
            bits.skip(8).ok_or(Flow::Done)?;
        }
        bits.align();
        let mut cursor = find_start_code(&self.buf, bits.byte_pos()).ok_or(Flow::NeedMore)?;

        let is_b = ptype == 3;
        let mut seen_coding = false;
        if cursor.1 == 0xb5 {
            let mut ext = Bits::at(&self.buf, cursor.0 + 4);
            let id = ext.read(4).ok_or(Flow::NeedMore)?;
            if id == 8 {
                pic.f_code[0][0] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                pic.f_code[0][1] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                pic.f_code[1][0] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                pic.f_code[1][1] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                for row in &mut pic.f_code {
                    for v in row {
                        if *v == 0 {
                            *v = 1;
                        }
                    }
                }
                pic.intra_dc_precision = ext.read(2).ok_or(Flow::NeedMore)? as u8;
                pic.structure = ext.read(2).ok_or(Flow::NeedMore)? as u8;
                if pic.structure == 0 {
                    return Err(Flow::Done);
                }
                pic.top_field_first = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                pic.frame_pred_frame_dct = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                pic.concealment_motion_vectors = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                pic.q_scale_type = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                pic.intra_vlc_format = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                pic.alternate_scan = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                pic.repeat_first_field = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                let _chroma_420_type = ext.read_bit().ok_or(Flow::NeedMore)?;
                pic.progressive_frame = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                seen_coding = true;
            }
            let align = (ext.bit_pos()).div_ceil(8);
            cursor = find_start_code(&self.buf, align).ok_or(Flow::NeedMore)?;
        }
        if self.seq.progressive_sequence && pic.structure != 3 {
            pic.structure = 3;
        }
        if self.pending_field.is_some()
            && pic.structure == 3
            && let Some(pending) = self.pending_field.take()
        {
            self.push_output(pending);
        }
        let second_field = self.pending_field.is_some() && pic.structure != 3;
        let mut frame = if second_field {
            self.pending_field.as_ref().unwrap().clone_frame()
        } else if pic.structure != 3 {
            let mut fresh = Frame::new(&self.seq).ok_or(Flow::Done)?;
            // The reference decoder hands out recycled frame buffers, so a field
            // whose slices are cut short keeps pixels of the buffer used three
            // frames earlier. Recreate that reuse for byte-identical output.
            if let Some(stale) = self.completed.len().checked_sub(3)
                && let Some(source) = self.completed.get(stale)
                && source.width == fresh.width
                && source.height == fresh.height
                && source.chroma_format == fresh.chroma_format
                && source.cwidth == fresh.cwidth
                && source.cheight == fresh.cheight
            {
                fresh.y.copy_from_slice(&source.y);
                fresh.u.copy_from_slice(&source.u);
                fresh.v.copy_from_slice(&source.v);
            }
            fresh
        } else {
            Frame::new(&self.seq).ok_or(Flow::Done)?
        };
        frame.tr = tr;
        frame.pts = self.times_at(at).pts;
        if second_field {
            frame.pts = self.pending_field.as_ref().and_then(|f| f.pts);
        }

        let mut tried_parallel = false;
        loop {
            let (code_at, code) = cursor;
            match code {
                0xb5 => {
                    let mut ext = Bits::at(&self.buf, code_at + 4);
                    let id = ext.read(4).ok_or(Flow::NeedMore)?;
                    if id == 3 {
                        // Quantisation matrices can be redefined between the picture
                        // header and its slices; they apply to this picture.
                        if ext.read_bit().ok_or(Flow::NeedMore)? != 0 {
                            load_matrix(&mut ext, &mut self.seq.intra, true)
                                .ok_or(Flow::NeedMore)?;
                        }
                        if ext.read_bit().ok_or(Flow::NeedMore)? != 0 {
                            load_matrix(&mut ext, &mut self.seq.inter, false)
                                .ok_or(Flow::NeedMore)?;
                        }
                        if ext.read_bit().ok_or(Flow::NeedMore)? != 0 {
                            let mut matrix = [[0u8; 64]; 2];
                            load_matrix(&mut ext, &mut matrix, true).ok_or(Flow::NeedMore)?;
                            self.seq.intra[1] = matrix[0];
                        }
                        if ext.read_bit().ok_or(Flow::NeedMore)? != 0 {
                            let mut matrix = [[0u8; 64]; 2];
                            load_matrix(&mut ext, &mut matrix, false).ok_or(Flow::NeedMore)?;
                            self.seq.inter[1] = matrix[0];
                        }
                    }
                    if id == 8 {
                        pic.f_code[0][0] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                        pic.f_code[0][1] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                        pic.f_code[1][0] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                        pic.f_code[1][1] = ext.read(4).ok_or(Flow::NeedMore)? as u8;
                        for row in &mut pic.f_code {
                            for v in row {
                                if *v == 0 {
                                    *v = 1;
                                }
                            }
                        }
                        pic.intra_dc_precision = ext.read(2).ok_or(Flow::NeedMore)? as u8;
                        pic.structure = ext.read(2).ok_or(Flow::NeedMore)? as u8;
                        if pic.structure == 0 {
                            return Err(Flow::Done);
                        }
                        pic.top_field_first = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        pic.frame_pred_frame_dct = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        pic.concealment_motion_vectors = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        pic.q_scale_type = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        pic.intra_vlc_format = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        pic.alternate_scan = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        pic.repeat_first_field = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        let _chroma_420_type = ext.read_bit().ok_or(Flow::NeedMore)?;
                        pic.progressive_frame = ext.read_bit().ok_or(Flow::NeedMore)? != 0;
                        seen_coding = true;
                    }
                    let align = (ext.bit_pos()).div_ceil(8);
                    cursor = find_start_code(&self.buf, align).ok_or(Flow::NeedMore)?;
                }
                code if (1..=0xaf).contains(&code) => {
                    if !seen_coding {
                        pic.structure = 3;
                        pic.frame_pred_frame_dct = true;
                    }
                    if self.seq.progressive_sequence && pic.structure != 3 {
                        pic.structure = 3;
                    }
                    if pic.ptype != 1 {
                        if second_field && self.last_ref.is_none() {
                            self.last_ref = Some(Arc::new(Frame::dummy(&self.seq)));
                        } else if !second_field && !is_b && self.next_ref.is_none() {
                            self.next_ref = Some(Arc::new(Frame::dummy(&self.seq)));
                        }
                    }
                    if !tried_parallel {
                        tried_parallel = true;
                        if let Some(pic_end) = self.try_decode_bands(
                            (code_at, code),
                            &pic,
                            is_b,
                            second_field,
                            &mut frame,
                        )? {
                            return Ok(self.finish_picture(
                                frame,
                                pic,
                                is_b,
                                second_field,
                                pic_end,
                            ));
                        }
                    }
                    let refs = if !is_b && !second_field {
                        Refs {
                            last: self.next_ref.as_deref(),
                            next: None,
                            current: self.pending_field.as_deref(),
                        }
                    } else {
                        Refs {
                            last: self.last_ref.as_deref(),
                            next: self.next_ref.as_deref(),
                            current: self.pending_field.as_deref(),
                        }
                    };
                    // A damaged slice may have written part of a macroblock before
                    // the error; at end of stream restore the pixels so only fully
                    // decoded macroblocks are visible, as in the reference decoder.
                    let snapshot = self
                        .eof
                        .then(|| (frame.y.clone(), frame.u.clone(), frame.v.clone()));
                    let end = match decode::decode_slice(
                        &self.buf, code_at, code, &mut frame, &pic, &self.seq, &refs, self.eof,
                    ) {
                        Some(end) => end,
                        None => {
                            if let Some((y, u, v)) = snapshot {
                                frame.y = y;
                                frame.u = u;
                                frame.v = v;
                            }
                            // At an open GOP after a seek the previous reference may
                            // be gone. Once the slice is complete, reading more bytes
                            // cannot recover that reference. Skip this B picture.
                            if is_b
                                && refs.last.is_none()
                                && find_start_code(&self.buf, code_at + 4).is_some()
                            {
                                return Err(Flow::Done);
                            }
                            // A damaged slice at end of stream does not discard the
                            // whole picture: keep the slices already decoded and end
                            // the picture, leaving the rest of the buffer as it was.
                            if self.eof {
                                match find_start_code(&self.buf, code_at + 4) {
                                    Some(next) => {
                                        cursor = next;
                                        continue;
                                    }
                                    None => {
                                        return Ok(self.finish_picture(
                                            frame,
                                            pic,
                                            is_b,
                                            second_field,
                                            code_at,
                                        ));
                                    }
                                }
                            } else {
                                return Err(Flow::NeedMore);
                            }
                        }
                    };
                    match find_start_code(&self.buf, end) {
                        Some(next) => cursor = next,
                        None => {
                            if self.eof {
                                return Ok(self.finish_picture(
                                    frame,
                                    pic,
                                    is_b,
                                    second_field,
                                    end,
                                ));
                            }
                            return Err(Flow::NeedMore);
                        }
                    }
                }
                // User data (and other ancillary data) may sit between the picture
                // header and its slices; it does not end the picture.
                0xb2 => match find_start_code(&self.buf, code_at + 4) {
                    Some(next) => cursor = next,
                    None => {
                        if self.eof {
                            return Ok(self.finish_picture(
                                frame,
                                pic,
                                is_b,
                                second_field,
                                code_at,
                            ));
                        }
                        return Err(Flow::NeedMore);
                    }
                },
                _ => {
                    return Ok(self.finish_picture(frame, pic, is_b, second_field, code_at));
                }
            }
        }
    }

    fn try_decode_bands(
        &mut self,
        first_cursor: (usize, u8),
        pic: &Picture,
        is_b: bool,
        second_field: bool,
        frame: &mut Frame,
    ) -> std::result::Result<Option<usize>, Flow> {
        if self.eof
            || pic.structure != 3
            || self.seq.mb_height < 32
            || (self.seq.mpeg2 && self.seq.height > 2800)
            || (is_b && self.last_ref.is_none())
        {
            return Ok(None);
        }

        let mut slices: Vec<(usize, u8)> = Vec::with_capacity(self.seq.mb_height);
        let mut scan = first_cursor;
        let pic_end = loop {
            let (sc_at, sc) = scan;
            if (1..=0xaf).contains(&sc) {
                slices.push((sc_at, sc));
                scan = find_start_code(&self.buf, sc_at + 4).ok_or(Flow::NeedMore)?;
            } else if sc == 0xb2 {
                scan = find_start_code(&self.buf, sc_at + 4).ok_or(Flow::NeedMore)?;
            } else if sc == 0xb5 {
                return Ok(None);
            } else {
                break sc_at;
            }
        };

        if slices.len() < 4
            || slices.windows(2).any(|w| w[1].1 < w[0].1)
            || (slices.last().map_or(0, |s| s.1 as usize) > self.seq.mb_height)
        {
            return Ok(None);
        }

        let max_workers = self.ensure_pool().map_or(1, |p| p.len());
        let workers = max_workers.min(slices.len() / 2);
        if workers <= 1 {
            return Ok(None);
        }

        let target_rows = self.seq.mb_height.div_ceil(workers);
        let mut bands: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(workers);
        let mut band_start_idx = 0usize;
        let mut band_start_mb = 0usize;
        for i in 1..slices.len() {
            if bands.len() + 1 >= workers {
                break;
            }
            if slices[i].1 > slices[i - 1].1 {
                let next_mb = slices[i].1 as usize - 1;
                if next_mb >= (bands.len() + 1) * target_rows {
                    bands.push((band_start_idx, i, band_start_mb, next_mb));
                    band_start_idx = i;
                    band_start_mb = next_mb;
                }
            }
        }
        bands.push((
            band_start_idx,
            slices.len(),
            band_start_mb,
            self.seq.mb_height,
        ));
        if bands.len() <= 1 {
            return Ok(None);
        }

        let base = first_cursor.0;
        let end_with_next_sc = (pic_end + 4).min(self.buf.len());
        #[derive(Clone)]
        struct BandContext {
            bytes: Arc<[u8]>,
            seq: Seq,
            pic: Picture,
            ref_last: Option<Arc<Frame>>,
            ref_next: Option<Arc<Frame>>,
            ref_current: Option<Arc<Frame>>,
        }

        let (ref_last, ref_next) = if !is_b && !second_field {
            (self.next_ref.clone(), None)
        } else {
            (self.last_ref.clone(), self.next_ref.clone())
        };
        let ctx = BandContext {
            bytes: Arc::from(&self.buf[base..end_with_next_sc]),
            seq: self.seq.clone(),
            pic: pic.clone(),
            ref_last,
            ref_next,
            ref_current: self.pending_field.clone(),
        };

        fn run_band(
            ctx: BandContext,
            band_slices: Vec<(usize, u8)>,
            row_offset_mb: usize,
            band_mb_end: usize,
        ) -> Option<Frame> {
            let mut band_frame = Frame::new_band(&ctx.seq, row_offset_mb, band_mb_end)?;
            let refs = Refs {
                last: ctx.ref_last.as_deref(),
                next: ctx.ref_next.as_deref(),
                current: ctx.ref_current.as_deref(),
            };
            for (rel_at, sc) in band_slices {
                decode::decode_slice(
                    &ctx.bytes,
                    rel_at,
                    sc,
                    &mut band_frame,
                    &ctx.pic,
                    &ctx.seq,
                    &refs,
                    false,
                )?;
            }
            Some(band_frame)
        }

        let mut handles = Vec::with_capacity(bands.len() - 1);
        let Some(pool) = self.pool.as_ref() else {
            return Ok(None);
        };
        for &(s0, s1, mb0, mb1) in &bands[1..] {
            let band_slices: Vec<(usize, u8)> = slices[s0..s1]
                .iter()
                .map(|&(at, sc)| (at - base, sc))
                .collect();
            let ctx_c = ctx.clone();
            handles.push(pool.submit(move || run_band(ctx_c, band_slices, mb0, mb1)));
        }

        let (s0, s1, mb0, mb1) = bands[0];
        let first_slices: Vec<(usize, u8)> = slices[s0..s1]
            .iter()
            .map(|&(at, sc)| (at - base, sc))
            .collect();
        let mut results: Vec<Option<Frame>> = Vec::with_capacity(bands.len());
        results.push(run_band(ctx, first_slices, mb0, mb1));
        for handle in handles {
            results.push(handle.join().ok().flatten());
        }

        if results.iter().any(Option::is_none) {
            return Ok(None);
        }

        let c_rows_per_mb = if frame.chroma_format == 1 { 8 } else { 16 };
        for band in results.into_iter().flatten() {
            let y_off = band.row_offset_mb * 16 * frame.width;
            frame.y[y_off..y_off + band.y.len()].copy_from_slice(&band.y);
            let c_off = band.row_offset_mb * c_rows_per_mb * frame.cwidth;
            frame.u[c_off..c_off + band.u.len()].copy_from_slice(&band.u);
            frame.v[c_off..c_off + band.v.len()].copy_from_slice(&band.v);
            let mb_off = band.row_offset_mb * self.seq.mb_width;
            frame.mb_qscale[mb_off..mb_off + band.mb_qscale.len()].copy_from_slice(&band.mb_qscale);
        }
        Ok(Some(pic_end))
    }

    fn finish_picture(
        &self,
        mut frame: Frame,
        pic: Picture,
        is_b: bool,
        second_field: bool,
        next: usize,
    ) -> Decoded {
        if pic.structure == 3 {
            frame.top = true;
            frame.bottom = true;
        } else if pic.structure == 1 {
            frame.top = true;
        } else {
            frame.bottom = true;
        }
        if !second_field {
            frame.scan_mode = if self.seq.progressive_sequence {
                rpv_core::ScanMode::Progressive
            } else if pic.structure == 1 {
                rpv_core::ScanMode::InterlacedTff
            } else if pic.structure == 2 {
                rpv_core::ScanMode::InterlacedBff
            } else if !pic.progressive_frame {
                if pic.top_field_first {
                    rpv_core::ScanMode::InterlacedTff
                } else {
                    rpv_core::ScanMode::InterlacedBff
                }
            } else {
                rpv_core::ScanMode::Unknown
            };
        }
        Decoded {
            frame,
            is_b,
            second_field,
            next,
        }
    }

    fn finish_stream(&mut self) {
        if self.flushed {
            return;
        }
        self.eof = true;
        let _ = self.pump();
        // An incomplete field pair still has to present the previous complete
        // frame, which the normal field commit only releases when the second
        // field of the pair finishes.
        if self.pending_field.is_some()
            && let Some(last) = self.last_ref.take()
        {
            self.push_output(last);
        }
        self.pending_field = None;
        if let Some(last) = self.next_ref.take() {
            self.push_output(last);
        }
        self.last_ref = None;
        self.flushed = true;
    }

    /// Release delayed pictures at end of stream; call `flush` before reusing
    /// the decoder for another stream or a seek.
    pub fn drain(&mut self) -> Result<()> {
        self.finish_stream();
        self.check_status()
    }

    fn check_status(&mut self) -> Result<()> {
        if self.unsupported_chroma {
            self.flush();
            return Err(Error::Unsupported(
                "MPEG chroma format; only 4:2:0 and 4:2:2 are supported".into(),
            ));
        }
        if self.limit_exceeded {
            self.flush();
            return Err(Error::Invalid("MPEG decoded output limit exceeded".into()));
        }
        Ok(())
    }
}

fn load_matrix(bits: &mut Bits<'_>, matrices: &mut [[u8; 64]; 2], intra: bool) -> Option<()> {
    for i in 0..64 {
        let value = bits.read(8)? as u8;
        if value == 0 {
            return None;
        }
        let value = if intra && i == 0 { 8 } else { value };
        matrices[0][tables::ZIGZAG[i]] = value;
        matrices[1][tables::ZIGZAG[i]] = value;
    }
    Some(())
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if self.flushed {
            return Err(Error::Invalid(
                "MPEG packet after drain; flush first".into(),
            ));
        }
        if pkt.data.is_empty() {
            return Ok(());
        }
        if pkt.data.len() > MAX_BUFFERED_BYTES.saturating_sub(self.buf.len())
            || self.markers.len() >= MAX_MARKERS
        {
            self.flush();
            return Err(Error::Invalid("MPEG buffered input limit exceeded".into()));
        }
        self.append(
            &pkt.data,
            Times {
                pts: pkt.pts,
                dts: pkt.dts,
            },
        );
        let _ = self.pump();
        self.compact();
        self.check_status()
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        self.check_status()?;
        let frame = self.output.pop_front();
        if let Some(frame) = &frame {
            self.output_bytes -= frame.planes.iter().map(|p| p.data.len()).sum::<usize>();
        }
        Ok(frame)
    }

    fn flush(&mut self) {
        *self = Self::with_time_base(self.time_base);
    }
}

/// Runs the internal IDCT on one block. Used by the transform's tests.
#[doc(hidden)]
pub fn debug_idct(block: &mut [i16; 64], dest: &mut [u8], stride: usize) {
    idct::put(block, dest, stride);
}

/// The codec identifiers this decoder accepts.
pub fn codecs() -> [Codec; 2] {
    [Codec::Mpeg1, Codec::Mpeg2]
}

/// Parses the dimensions of an MPEG-1/2 sequence header without decoding pictures.
pub fn sequence_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let (at, code) = find_start_code(data, 0)?;
    if code != 0xb3 {
        return None;
    }
    let mut bits = Bits::at(data, at + 4);
    Some((bits.read(12)?, bits.read(12)?))
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    fn packet(data: Vec<u8>, pts: i64) -> Packet {
        Packet {
            stream: 0,
            pts: Some(pts),
            dts: None,
            duration: None,
            keyframe: true,
            data,
        }
    }

    fn assert_fresh_picture(decoder: &mut Decoder) {
        decoder
            .send(&packet(
                include_bytes!("../tests/data/syn.m2v").to_vec(),
                42,
            ))
            .unwrap();
        decoder.finish_stream();
        let frame = decoder
            .receive()
            .unwrap()
            .expect("fresh keyframe after reset");
        assert_eq!(frame.pts, 42);
        let pixels: Vec<_> = frame
            .planes
            .iter()
            .flat_map(|p| p.data.iter().copied())
            .collect();
        assert_eq!(pixels, include_bytes!("../tests/data/syn.yuv"));
        assert!(decoder.receive().unwrap().is_none());
    }

    #[test]
    fn a_split_rate_extension_applies_its_factor_once() {
        let mut data = include_bytes!("../tests/data/syn.m2v").to_vec();
        assert_eq!(data[12..16], [0, 0, 1, 0xb5]);
        data[21] = 1; // 25 fps / 2
        let mut decoder = Decoder::with_time_base(Rational {
            num: 1,
            den: 90_000,
        });
        decoder.send(&packet(data[..22].to_vec(), 0)).unwrap();
        decoder.send(&packet(data[22..].to_vec(), 0)).unwrap();
        assert_eq!(decoder.seq.frame_ticks, 7200.0);
    }

    #[test]
    fn missing_b_timestamps_continue_in_presentation_order() {
        let raw = include_bytes!("../tests/data/tiny.m1v");
        let mut starts: Vec<_> = raw
            .windows(4)
            .enumerate()
            .filter_map(|(i, w)| (w == [0, 0, 1, 0]).then_some(i))
            .collect();
        starts[0] = 0;
        starts.push(raw.len());
        let mut decoder = Decoder::with_time_base(Rational {
            num: 1,
            den: 90_000,
        });
        decoder.flush();
        for (i, range) in starts.windows(2).enumerate() {
            let mut p = packet(raw[range[0]..range[1]].to_vec(), 0);
            p.pts = [Some(90000), Some(100800), None, None][i];
            p.dts = [Some(86400), Some(90000), None, None][i];
            decoder.send(&p).unwrap();
        }
        decoder.drain().unwrap();
        for expected in [90000, 93600, 97200, 100800] {
            assert_eq!(decoder.receive().unwrap().unwrap().pts, expected);
        }
    }

    #[test]
    fn a_leading_b_picture_without_its_past_reference_cannot_stall_the_gop() {
        let raw = include_bytes!("../tests/data/tiny.m1v");
        let starts: Vec<_> = raw
            .windows(4)
            .enumerate()
            .filter_map(|(i, w)| (w == [0, 0, 1, 0]).then_some(i))
            .collect();
        assert_eq!(starts.len(), 4);
        let mut decoder = Decoder::new();
        // Start at an I picture followed by B pictures needing a previous GOP.
        let mut data = raw[..starts[1]].to_vec();
        data.extend_from_slice(&raw[starts[2]..]);
        data.extend_from_slice(raw);
        decoder.send(&packet(data, 42)).unwrap();
        assert!(decoder.receive().unwrap().is_some());
    }

    #[test]
    fn flush_discards_output_and_allows_a_new_keyframe() {
        let mut decoder = Decoder::new();
        decoder
            .send(&packet(include_bytes!("../tests/data/syn.m2v").to_vec(), 0))
            .unwrap();
        decoder.finish_stream();
        decoder.flush();
        decoder.flush();
        assert!(
            decoder.receive().unwrap().is_none(),
            "pre-seek output survived flush"
        );
        assert_fresh_picture(&mut decoder);
    }

    #[test]
    fn junk_packets_do_not_accumulate_consumed_input() {
        let mut decoder = Decoder::new();
        for pts in 0..8 {
            decoder.send(&packet(vec![0xff; 1 << 20], pts)).unwrap();
            assert!(decoder.buf.len() <= 1 << 20, "consumed junk retained");
        }
    }

    #[test]
    fn stalled_header_is_bounded_and_can_recover() {
        let mut decoder = Decoder::new();
        let mut chunk = vec![0; 1 << 20];
        chunk[..4].copy_from_slice(&[0, 0, 1, 0xb3]);
        let mut rejected = false;
        for pts in 0..66 {
            if decoder.send(&packet(chunk.clone(), pts)).is_err() {
                rejected = true;
                break;
            }
        }
        assert!(rejected, "invalid header retained unlimited input");
        assert_fresh_picture(&mut decoder);
    }
    #[test]
    fn sequence_dimensions_accepts_a_leading_prefix() {
        let mut data = vec![0xff; 7];
        data.extend_from_slice(include_bytes!("../tests/data/syn.m2v"));
        assert_eq!(sequence_dimensions(&data), Some((64, 64)));
    }

    #[test]
    fn field_buffer_reuse_requires_matching_chroma_geometry() {
        let mut decoder = Decoder::new();
        let mut old = Seq::new();
        old.width = 64;
        old.height = 64;
        old.dimensions();
        for _ in 0..3 {
            decoder
                .completed
                .push_back(Arc::new(Frame::new(&old).unwrap()));
        }
        decoder.seq = old;
        decoder.seq.chroma_format = 2;
        decoder.seq.progressive_sequence = false;
        decoder.seq.mpeg2 = true;
        decoder.seq.dimensions();
        decoder.buf = include_bytes!("../tests/data/syn.m2v").to_vec();
        let picture = find_start_code(&decoder.buf, 0).unwrap();
        let mut cursor = picture.0 + 4;
        let mut picture_at = None;
        while let Some((at, code)) = find_start_code(&decoder.buf, cursor) {
            if code == 0 {
                picture_at = Some(at);
            }
            if code == 0xb5 && decoder.buf[at + 4] >> 4 == 8 {
                let bit = (at + 4) * 8 + 22;
                decoder.buf[bit / 8] &= !(3 << (6 - bit % 8));
                decoder.buf[bit / 8] |= 1 << (6 - bit % 8);
                break;
            }
            cursor = at + 4;
        }
        // Damaged 4:2:2 slices may be rejected, but recycling a 4:2:0 frame
        // must never panic before the slice decoder can validate them.
        let _ = decoder.decode_picture(picture_at.expect("picture header"));
    }
    #[test]
    fn compaction_preserves_the_timestamp_covering_retained_bytes() {
        let mut decoder = Decoder::new();
        decoder.append(
            &vec![0xff; (1 << 20) + 16],
            Times {
                pts: Some(99),
                dts: Some(91),
            },
        );
        decoder.pos = 1 << 20;
        decoder.compact();
        assert_eq!(decoder.times_at(0).pts, Some(99));
        assert_eq!(decoder.times_at(15).dts, Some(91));
    }

    #[test]
    fn aggregate_output_is_bounded_and_can_recover() {
        let mut decoder = Decoder::new();
        decoder.seq.width = 4096;
        decoder.seq.height = 2160;
        decoder.seq.dimensions();
        let frame = Arc::new(Frame::new(&decoder.seq).unwrap());
        for _ in 0..8 {
            decoder.push_output(frame.clone());
        }
        assert!(decoder.receive().is_err(), "unbounded output accepted");
        assert_fresh_picture(&mut decoder);
    }
    #[test]
    fn incompatible_pending_fields_and_references_are_not_reused() {
        let mut decoder = Decoder::new();
        let mut old = Seq::new();
        old.width = 64;
        old.height = 64;
        old.dimensions();
        let frame = Arc::new(Frame::new(&old).unwrap());
        decoder.pending_field = Some(frame.clone());
        decoder.last_ref = Some(frame.clone());
        decoder.next_ref = Some(frame.clone());
        decoder.completed.push_back(frame);
        decoder.seq = old;
        decoder.seq.chroma_format = 2;
        // Reaching the picture boundary validates every retained surface even
        // when its packet is truncated before the picture header is complete.
        decoder.buf = vec![0, 0, 1, 0];
        let _ = decoder.decode_picture(0);
        assert!(decoder.pending_field.is_none());
        assert!(decoder.last_ref.is_none());
        assert!(decoder.next_ref.is_none());
        assert!(decoder.completed.is_empty());
    }

    fn reserved_picture_structure_is_discarded(ancillary_before_coding: bool) {
        let mut data = include_bytes!("../tests/data/syn.m2v").to_vec();
        let mut cursor = 0;
        while let Some((at, code)) = find_start_code(&data, cursor) {
            if code == 0xb5 {
                match data[at + 4] >> 4 {
                    1 => data[at + 5] &= !8,
                    8 => {
                        let bit = (at + 4) * 8 + 22;
                        data[bit / 8] &= !(3 << (6 - bit % 8));
                        if ancillary_before_coding {
                            data.splice(at..at, [0, 0, 1, 0xb2, 0xff]);
                        }
                        break;
                    }
                    _ => {}
                }
            }
            cursor = at + 4;
        }
        let mut decoder = Decoder::new();
        decoder.send(&packet(data, 0)).unwrap();
        decoder.drain().unwrap();
        assert!(
            decoder.receive().unwrap().is_none(),
            "reserved picture structure accepted"
        );
    }

    #[test]
    fn reserved_structure_in_leading_coding_extension_is_discarded() {
        reserved_picture_structure_is_discarded(false);
    }

    #[test]
    fn reserved_structure_after_user_data_is_discarded() {
        reserved_picture_structure_is_discarded(true);
    }
    #[test]
    fn unsupported_sequence_chroma_is_rejected_before_output() {
        for chroma in [0, 3] {
            let mut data = include_bytes!("../tests/data/syn.m2v").to_vec();
            let mut cursor = 0;
            while let Some((at, code)) = find_start_code(&data, cursor) {
                if code == 0xb5 && data[at + 4] >> 4 == 1 {
                    let bit = (at + 4) * 8 + 13;
                    data[bit / 8] &= !(3 << (6 - bit % 8));
                    data[bit / 8] |= chroma << (6 - bit % 8);
                    break;
                }
                cursor = at + 4;
            }
            let mut decoder = Decoder::new();
            assert!(matches!(
                decoder.send(&packet(data, 0)),
                Err(Error::Unsupported(_))
            ));
            assert!(decoder.receive().unwrap().is_none());
            assert_fresh_picture(&mut decoder);
        }
    }
    #[test]
    fn tiny_output_frames_have_a_count_limit() {
        let mut decoder = Decoder::new();
        decoder.seq.width = 1;
        decoder.seq.height = 1;
        decoder.seq.dimensions();
        let frame = Arc::new(Frame::new(&decoder.seq).unwrap());
        for _ in 0..65 {
            decoder.push_output(frame.clone());
        }
        assert!(
            decoder.receive().is_err(),
            "tiny-frame metadata bypassed output budget"
        );
        assert_fresh_picture(&mut decoder);
    }
}
