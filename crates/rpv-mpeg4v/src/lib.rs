//! Software MPEG-4 Part 2 (DivX/Xvid, Advanced Simple Profile) video decoder.
//!
//! The decoder reads the elementary stream itself: VOL/VOP headers, I/P/B macroblocks
//! with AC/DC prediction, H.263 and MPEG-4 quantization, half-pel motion compensation
//! and the integer IDCT FFmpeg uses by default. Packed DivX B-frames (two VOPs in one
//! container packet) are split internally.

#![forbid(unsafe_code)]
#![allow(
    clippy::collapsible_if,
    clippy::explicit_counter_loop,
    clippy::manual_range_patterns,
    clippy::needless_range_loop,
    clippy::too_many_arguments
)]

mod bits;
mod decode;
mod idct;
mod tables;
mod vlc;

use std::collections::VecDeque;
use std::sync::Arc;

use bits::Bits;
use rpv_core::{
    Codec, ColorInfo, Error, Packet, PixelFormat, Plane, Result, VideoDecoder, VideoFrame,
};

use decode::Picture;

pub(crate) const MAX_FRAME_BYTES: usize = 64 << 20;

#[derive(Clone)]
pub(crate) struct Seq {
    pub width: usize,
    pub height: usize,
    pub mb_width: usize,
    pub mb_height: usize,
    pub time_increment_resolution: u32,
    pub time_increment_bits: u32,
    pub progressive: bool,
    pub mpeg_quant: bool,
    pub quarter_sample: bool,
    pub data_partitioning: bool,
    pub resync_marker: bool,
    pub quant_precision: u32,
    pub intra_matrix: [u16; 64],
    pub inter_matrix: [u16; 64],
    pub cplx_i: u32,
    pub cplx_p: u32,
    pub cplx_b: u32,
    pub vol_sprite_usage: u8,
    pub num_sprite_warping_points: u8,
    pub new_pred: bool,
    pub scalability: bool,
    pub low_delay: bool,
}

impl Seq {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            mb_width: 0,
            mb_height: 0,
            time_increment_resolution: 0,
            time_increment_bits: 4,
            progressive: true,
            mpeg_quant: false,
            quarter_sample: false,
            data_partitioning: false,
            resync_marker: true,
            quant_precision: 5,
            intra_matrix: tables::DEFAULT_INTRA_MATRIX,
            inter_matrix: tables::DEFAULT_INTER_MATRIX,
            cplx_i: 0,
            cplx_p: 0,
            cplx_b: 0,
            vol_sprite_usage: 0,
            num_sprite_warping_points: 0,
            new_pred: false,
            scalability: false,
            low_delay: false,
        }
    }

    fn set_size(&mut self, width: usize, height: usize) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::Invalid("zero picture size".into()));
        }
        self.width = width;
        self.height = height;
        self.mb_width = width.div_ceil(16);
        self.mb_height = height.div_ceil(16);
        let bytes =
            self.mb_width * 16 * self.mb_height * 16 + 2 * self.mb_width * 8 * self.mb_height * 8;
        if bytes > MAX_FRAME_BYTES {
            return Err(Error::Invalid("picture too large".into()));
        }
        Ok(())
    }
}

pub(crate) struct Frame {
    pub width: usize,
    pub height: usize,
    pub mb_width: usize,
    pub mb_height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub time: i64,
    pub pts: Option<i64>,
    pub skip: Vec<bool>,
    pub intra: Vec<bool>,
    pub is_8x8: Vec<bool>,
    pub qscale: Vec<u8>,
    /// Motion vectors in half-pel units, one per 8x8 block.
    pub mv: Vec<[i16; 2]>,
}

impl Frame {
    fn new(seq: &Seq, time: i64, pts: Option<i64>) -> Option<Self> {
        let width = seq.mb_width * 16;
        let height = seq.mb_height * 16;
        if width == 0 || height == 0 || width * height > MAX_FRAME_BYTES {
            return None;
        }
        let cwidth = seq.mb_width * 8;
        let cheight = seq.mb_height * 8;
        let mb_count = seq.mb_width * seq.mb_height;
        Some(Self {
            width: seq.width,
            height: seq.height,
            mb_width: seq.mb_width,
            mb_height: seq.mb_height,
            y: vec![0; width * height],
            u: vec![0; cwidth * cheight],
            v: vec![0; cwidth * cheight],
            time,
            pts,
            skip: vec![false; mb_count],
            intra: vec![false; mb_count],
            is_8x8: vec![false; mb_count],
            qscale: vec![0; mb_count],
            mv: vec![[0, 0]; (seq.mb_width * 2) * (seq.mb_height * 2)],
        })
    }

    #[inline]
    pub fn stride(&self) -> usize {
        self.mb_width * 16
    }

    #[inline]
    pub fn cstride(&self) -> usize {
        self.mb_width * 8
    }

    #[inline]
    pub fn mb_index(&self, x: usize, y: usize) -> usize {
        x + y * self.mb_width
    }

    #[inline]
    pub fn mv_index(&self, x: usize, y: usize) -> usize {
        x + y * (self.mb_width * 2)
    }

    #[inline]
    pub fn mv_at(&self, x: isize, y: isize) -> [i16; 2] {
        if x < 0 || y < 0 || x >= (self.mb_width * 2) as isize || y >= (self.mb_height * 2) as isize
        {
            [0, 0]
        } else {
            self.mv[self.mv_index(x as usize, y as usize)]
        }
    }
}

#[derive(Clone)]
struct TimeState {
    time_increment_bits: u32,
    time_base: u32,
    last_time_base: u32,
    last_non_b_time: i64,
    pp_time: i64,
    pb_time: i64,
    t_frame: i64,
    picture_number: u64,
}

impl TimeState {
    fn new() -> Self {
        Self {
            time_increment_bits: 0,
            time_base: 0,
            last_time_base: 0,
            last_non_b_time: 0,
            pp_time: 0,
            pb_time: 0,
            t_frame: 0,
            picture_number: 0,
        }
    }
}

#[derive(Clone)]
pub struct Decoder {
    seq: Option<Seq>,
    time: TimeState,
    ref_a: Option<Arc<Frame>>,
    ref_b: Option<Arc<Frame>>,
    queue: VecDeque<Arc<Frame>>,
    buffer: Vec<u8>,
    buffer_pts: Option<i64>,
    flushed: bool,
    draining: bool,
    decoded_pictures: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            seq: None,
            time: TimeState::new(),
            ref_a: None,
            ref_b: None,
            queue: VecDeque::new(),
            buffer: Vec::new(),
            buffer_pts: None,
            flushed: false,
            draining: false,
            decoded_pictures: 0,
        }
    }

    fn parse_vol(&mut self, data: &[u8]) -> Result<()> {
        let seq = parse_vol_header(data)?;
        // A repeated VOL (AVI keyframes store one per packet) must not reset
        // the VOP time base: FFmpeg keeps the picture clock across headers.
        self.time.time_increment_bits = seq.time_increment_bits;
        if !self
            .seq
            .as_ref()
            .is_some_and(|old| old.width == seq.width && old.height == seq.height)
        {
            self.ref_a = None;
            self.ref_b = None;
        }
        self.seq = Some(seq);
        Ok(())
    }

    fn decode_vop(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        let Some(seq) = self.seq.clone() else {
            return Ok(());
        };
        let mut br = Bits::new(data);
        let header = match parse_vop_header(&mut br, &seq, &mut self.time) {
            Ok(header) => header,
            Err(Error::Unsupported(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        let Some(header) = header else {
            return Ok(());
        };
        if seq.data_partitioning {
            return Err(Error::Unsupported("MPEG-4 data partitioning".into()));
        }
        if seq.quarter_sample {
            return Err(Error::Unsupported("MPEG-4 quarter-pel motion".into()));
        }
        if seq.num_sprite_warping_points != 0 {
            return Err(Error::Unsupported("MPEG-4 GMC sprite".into()));
        }
        if !seq.progressive {
            return Err(Error::Unsupported("MPEG-4 interlaced picture".into()));
        }
        let forward = if header.pict_type == 2 {
            self.ref_b.as_deref().or(self.ref_a.as_deref())
        } else if header.pict_type == 3 {
            self.ref_a.as_deref()
        } else {
            None
        };
        let backward = if header.pict_type == 3 {
            self.ref_b.as_deref()
        } else {
            None
        };
        if header.pict_type == 3 && (forward.is_none() || backward.is_none()) {
            return Ok(());
        }
        self.decoded_pictures += 1;
        let mut picture = Picture::new(&seq, header.time, pts);
        picture.decode(&header, &mut br, forward, backward)?;
        let frame = Arc::new(picture.finish());
        let bytes = |f: &Frame| {
            f.y.len()
                + f.u.len()
                + f.v.len()
                + f.skip.len()
                + f.intra.len()
                + f.is_8x8.len()
                + f.qscale.len()
                + f.mv.len() * std::mem::size_of::<[i16; 2]>()
        };
        let queued: usize = self.queue.iter().map(|f| bytes(f)).sum();
        if self.queue.len() >= 64 || queued.saturating_add(bytes(&frame)) > MAX_FRAME_BYTES {
            return Err(Error::Invalid("MPEG-4 unconsumed output limit".into()));
        }
        self.queue.push_back(frame.clone());
        if header.pict_type != 3 {
            self.ref_a = self.ref_b.take().or(self.ref_a.take());
            self.ref_b = Some(frame);
        }
        Ok(())
    }

    fn parse_buffer(&mut self) -> Result<()> {
        let data = std::mem::take(&mut self.buffer);
        let mut pos = 0usize;
        while let Some((at, code)) = find_start_code(&data, pos) {
            match code {
                0x20 => {
                    let end = find_next_marker(&data, at + 4).unwrap_or(data.len());
                    self.parse_vol(&data[at + 4..end])?;
                    pos = end;
                }
                0xb6 => {
                    let end = find_next_marker(&data, at + 4).unwrap_or(data.len());
                    self.decode_vop(&data[at + 4..end], self.buffer_pts)?;
                    pos = end;
                }
                _ => pos = at + 4,
            }
        }
        Ok(())
    }

    fn convert(frame: &Frame) -> Option<VideoFrame> {
        let width = frame.width;
        let height = frame.height;
        if width == 0 || height == 0 {
            return None;
        }
        let cwidth = width.div_ceil(2);
        let cheight = height.div_ceil(2);
        let stride = frame.stride();
        let cstride = frame.cstride();
        let mut y = Vec::with_capacity(width * height);
        for row in 0..height {
            y.extend_from_slice(&frame.y[row * stride..row * stride + width]);
        }
        let mut u = Vec::with_capacity(cwidth * cheight);
        let mut v = Vec::with_capacity(cwidth * cheight);
        for row in 0..cheight {
            u.extend_from_slice(&frame.u[row * cstride..row * cstride + cwidth]);
            v.extend_from_slice(&frame.v[row * cstride..row * cstride + cwidth]);
        }
        Some(VideoFrame {
            pts: frame.pts.unwrap_or(frame.time),
            width: width as u32,
            height: height as u32,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            },
            planes: vec![
                Plane {
                    stride: width,
                    data: y,
                },
                Plane {
                    stride: cwidth,
                    data: u,
                },
                Plane {
                    stride: cwidth,
                    data: v,
                },
            ],
        })
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.len() > MAX_FRAME_BYTES
            || self.buffer.len().saturating_add(pkt.data.len()) > MAX_FRAME_BYTES
        {
            return Err(Error::Invalid("MPEG-4 input limit".into()));
        }
        // References and queued pictures are Arc-backed; rollback copies no pixels.
        let mut next = self.clone();
        next.flushed = false;
        next.buffer.extend_from_slice(&pkt.data);
        next.buffer_pts = pkt.pts;
        next.parse_buffer()?;
        *self = next;
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        loop {
            let index = if self.seq.as_ref().is_some_and(|seq| seq.low_delay) {
                if self.queue.is_empty() { None } else { Some(0) }
            } else if self.draining {
                self.queue
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, frame)| frame.time)
                    .map(|(index, _)| index)
            } else {
                let limit = self.time.last_non_b_time;
                self.queue
                    .iter()
                    .enumerate()
                    .filter(|(_, frame)| frame.time < limit)
                    .min_by_key(|(_, frame)| frame.time)
                    .map(|(index, _)| index)
            };
            let Some(index) = index else {
                return Ok(None);
            };
            let frame = self.queue.remove(index).expect("index in range");
            if let Some(frame) = Self::convert(&frame) {
                return Ok(Some(frame));
            }
        }
    }

    fn flush(&mut self) {
        *self = Self::new();
    }
}

impl Decoder {
    /// Finish the current stream without retaining its delayed output after a seek.
    pub fn drain(&mut self) -> Result<()> {
        if self.flushed {
            return Ok(());
        }
        self.flushed = true;
        if !self.buffer.is_empty() {
            self.parse_buffer()?;
        }
        self.draining = true;
        Ok(())
    }
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, u8)> {
    let mut i = from;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            return Some((i, data[i + 3]));
        }
        i += 1;
    }
    None
}

fn find_next_marker(data: &[u8], from: usize) -> Option<usize> {
    find_start_code(data, from).map(|(at, _)| at)
}

fn parse_vol_header(data: &[u8]) -> Result<Seq> {
    let mut seq = Seq::new();
    let mut br = Bits::new(data);
    br.skip(1);
    let vo_type = br.bits(8);
    if matches!(vo_type, 14 | 15) {
        return Err(Error::Unsupported("MPEG-4 studio profile".into()));
    }
    let ver = if br.bit() != 0 {
        let ver = br.bits(4);
        br.skip(3);
        ver
    } else {
        1
    };
    let aspect = br.bits(4);
    if aspect == 15 {
        br.skip(16);
    }
    let control = br.bit() != 0;
    if control {
        br.bits(2);
        seq.low_delay = br.bit() != 0;
        if br.bit() != 0 {
            br.skip(15);
            br.bit();
            br.skip(15);
            br.bit();
            br.skip(15);
            br.bit();
            br.skip(3);
            br.skip(11);
            br.bit();
            br.skip(15);
            br.bit();
        }
    } else {
        seq.low_delay = matches!(vo_type, 1 | 17);
    }
    let shape = br.bits(2);
    if shape != 0 {
        return Err(Error::Unsupported("MPEG-4 non-rectangular shape".into()));
    }
    br.skip(1);
    let resolution = br.bits(16);
    if resolution == 0 {
        return Err(Error::Invalid("zero vop_time_increment_resolution".into()));
    }
    seq.time_increment_resolution = resolution;
    seq.time_increment_bits = (32 - (resolution - 1).leading_zeros()).max(1);
    br.skip(1);
    if br.bit() != 0 {
        br.bits(seq.time_increment_bits);
    }
    br.skip(1);
    let width = br.bits(13) as usize;
    br.skip(1);
    let height = br.bits(13) as usize;
    br.skip(1);
    seq.set_size(width, height)?;
    seq.progressive = br.bit() == 0;
    br.bit();
    seq.vol_sprite_usage = if ver == 1 {
        br.bit() as u8
    } else {
        br.bits(2) as u8
    };
    if seq.vol_sprite_usage == 1 || seq.vol_sprite_usage == 2 {
        if seq.vol_sprite_usage == 1 {
            br.skip(13);
            br.skip(1);
            br.skip(13);
            br.skip(1);
            br.skip(13);
            br.skip(1);
            br.skip(13);
            br.skip(1);
        }
        seq.num_sprite_warping_points = br.bits(6) as u8;
        br.bits(2);
        br.bit();
        if seq.vol_sprite_usage == 1 {
            br.bit();
        }
    }
    if br.bit() != 0 {
        seq.quant_precision = br.bits(4);
        br.bits(4);
        if !(3..=9).contains(&seq.quant_precision) {
            seq.quant_precision = 5;
        }
    }
    seq.mpeg_quant = br.bit() != 0;
    if seq.mpeg_quant {
        if br.bit() != 0 {
            let mut last = 0u16;
            for &scan in &tables::ZIGZAG {
                let value = br.bits(8) as u16;
                if value == 0 {
                    break;
                }
                last = value;
                seq.intra_matrix[scan as usize] = last;
            }
            for &scan in &tables::ZIGZAG {
                if seq.intra_matrix[scan as usize] == 0 {
                    seq.intra_matrix[scan as usize] = last;
                }
            }
        }
        if br.bit() != 0 {
            let mut last = 0u16;
            for &scan in &tables::ZIGZAG {
                let value = br.bits(8) as u16;
                if value == 0 {
                    break;
                }
                last = value;
                seq.inter_matrix[scan as usize] = last;
            }
            for &scan in &tables::ZIGZAG {
                if seq.inter_matrix[scan as usize] == 0 {
                    seq.inter_matrix[scan as usize] = last;
                }
            }
        }
    }
    if ver != 1 {
        seq.quarter_sample = br.bit() != 0;
    }
    if br.bit() == 0 {
        let pos = br.position();
        let method = br.bits(2);
        let mut valid = true;
        if method < 2 {
            if br.bit() == 0 {
                for _ in 0..6 {
                    seq.cplx_i += 8 * br.bit();
                }
            }
            if br.bit() == 0 {
                seq.cplx_i += 8 * br.bit();
                seq.cplx_p += 8 * br.bit();
                seq.cplx_p += 8 * br.bit();
                seq.cplx_i += 8 * br.bit();
            }
            if br.bit() == 0 {
                valid = false;
            } else {
                if br.bit() == 0 {
                    for _ in 0..4 {
                        seq.cplx_i += 8 * br.bit();
                    }
                }
                if br.bit() == 0 {
                    seq.cplx_p += 8 * br.bit();
                    seq.cplx_p += 8 * br.bit();
                    seq.cplx_b += 8 * br.bit();
                    seq.cplx_p += 8 * br.bit();
                    seq.cplx_p += 8 * br.bit();
                    seq.cplx_p += 8 * br.bit();
                }
                if br.bit() == 0 {
                    valid = false;
                } else if method == 1 {
                    seq.cplx_i += 8 * br.bit();
                    seq.cplx_p += 8 * br.bit();
                }
            }
        }
        if !valid {
            seq.cplx_i = 0;
            seq.cplx_p = 0;
            seq.cplx_b = 0;
            br.set_position(pos);
        }
    }
    seq.resync_marker = br.bit() == 0;
    seq.data_partitioning = br.bit() != 0;
    if seq.data_partitioning {
        br.bit();
    }
    if ver != 1 {
        seq.new_pred = br.bit() != 0;
        if seq.new_pred {
            br.bits(2);
            br.bit();
        }
        br.bit();
    }
    seq.scalability = br.bit() != 0;
    if seq.scalability {
        br.skip(1);
        br.skip(4);
        br.skip(1);
        br.skip(20);
        br.bit();
    }
    Ok(seq)
}

pub(crate) struct VopHeader {
    pub pict_type: u8,
    pub time: i64,
    pub no_rounding: bool,
    pub qscale: u8,
    pub f_code: u8,
    pub b_code: u8,
    pub intra_dc_threshold: u8,
    pub pp_time: i64,
    pub pb_time: i64,
}

fn parse_vop_header(
    br: &mut Bits<'_>,
    seq: &Seq,
    state: &mut TimeState,
) -> Result<Option<VopHeader>> {
    let pict_type = br.bits(2) as u8 + 1;
    let mut time_incr = 0u32;
    while br.bit() != 0 {
        time_incr += 1;
        if time_incr > 1_000_000 {
            return Err(Error::Invalid("runaway vop time increment".into()));
        }
    }
    br.bit();
    let mut tib = if state.time_increment_bits != 0 {
        state.time_increment_bits
    } else {
        seq.time_increment_bits
    };
    if tib == 0 || (br.peek(tib + 1) & 1) == 0 {
        let mut found = 16u32;
        for candidate in 1..16 {
            let ok = if pict_type == 2 || (pict_type == 4 && seq.vol_sprite_usage == 2) {
                (br.peek(candidate + 6) & 0x37) == 0x30
            } else {
                (br.peek(candidate + 5) & 0x1f) == 0x18
            };
            if ok {
                found = candidate;
                break;
            }
        }
        tib = found;
        state.time_increment_bits = tib;
    }
    let time_increment = br.bits(tib);
    let time = if pict_type != 3 {
        state.last_time_base = state.time_base;
        state.time_base += time_incr;
        let time =
            state.time_base as i64 * seq.time_increment_resolution as i64 + time_increment as i64;
        state.pp_time = time - state.last_non_b_time;
        state.last_non_b_time = time;
        time
    } else {
        let time = (state.last_time_base as i64 + time_incr as i64)
            * seq.time_increment_resolution as i64
            + time_increment as i64;
        state.pb_time = state.pp_time - (state.last_non_b_time - time);
        if state.pp_time <= state.pb_time
            || state.pp_time <= state.pp_time - state.pb_time
            || state.pp_time <= 0
        {
            return Ok(None);
        }
        if state.t_frame == 0 {
            state.t_frame = state.pb_time;
        }
        if state.t_frame == 0 {
            state.t_frame = 1;
        }
        time
    };
    br.bit();
    let coded = br.bit() != 0;
    if !coded {
        state.picture_number += 1;
        return Ok(None);
    }
    if seq.new_pred {
        let _ = br.bits(1);
    }
    let no_rounding = if pict_type == 2 || (pict_type == 4 && seq.vol_sprite_usage == 2) {
        br.bit() != 0
    } else {
        false
    };
    br.skip(seq.cplx_i);
    if pict_type != 1 {
        br.skip(seq.cplx_p);
    }
    if pict_type == 3 {
        br.skip(seq.cplx_b);
    }
    let threshold = br.bits(3) as usize & 7;
    let intra_dc_threshold = tables::DC_THRESHOLD[threshold];
    if !seq.progressive {
        br.bit();
        br.bit();
    }
    let qscale = br.bits(seq.quant_precision) as u8;
    if qscale == 0 {
        return Err(Error::Invalid("zero MPEG-4 qscale".into()));
    }
    let mut f_code = 1;
    let mut b_code = 1;
    if pict_type != 1 {
        f_code = br.bits(3) as u8;
        if f_code == 0 {
            return Err(Error::Invalid("zero f_code".into()));
        }
    }
    if pict_type == 3 {
        b_code = br.bits(3) as u8;
        if b_code == 0 {
            return Err(Error::Invalid("zero b_code".into()));
        }
    }
    state.picture_number += 1;
    Ok(Some(VopHeader {
        pict_type,
        time,
        no_rounding,
        qscale,
        f_code,
        b_code,
        intra_dc_threshold,
        pp_time: state.pp_time,
        pb_time: state.pb_time,
    }))
}

pub fn codecs() -> [Codec; 1] {
    [Codec::Mpeg4Asp]
}
