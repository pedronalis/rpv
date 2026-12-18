//! Software MPEG-4 Part 2 (DivX/Xvid, Advanced Simple Profile) video decoder.
//!
//! The decoder reads the elementary stream itself: VOL/VOP headers, I/P/B macroblocks
//! with AC/DC prediction, H.263 and MPEG-4 quantization, half-pel and quarter-pel motion
//! compensation (including field motion), data partitioning with video packets, GMC
//! sprites, the H.263 short header and the integer IDCT FFmpeg uses by default. Packed
//! DivX B-frames (two VOPs in one container packet) are split internally.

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
pub mod msmpeg4;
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
    pub rvlc: bool,
    pub resync_marker: bool,
    pub quant_precision: u32,
    pub intra_matrix: [u16; 64],
    pub inter_matrix: [u16; 64],
    pub cplx_i: u32,
    pub cplx_p: u32,
    pub cplx_b: u32,
    pub vol_sprite_usage: u8,
    pub sprite_warping_accuracy: u8,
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
            rvlc: false,
            resync_marker: true,
            quant_precision: 5,
            intra_matrix: tables::DEFAULT_INTRA_MATRIX,
            inter_matrix: tables::DEFAULT_INTER_MATRIX,
            cplx_i: 0,
            cplx_p: 0,
            cplx_b: 0,
            vol_sprite_usage: 0,
            sprite_warping_accuracy: 0,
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
    pub gmc: Vec<bool>,
    pub interlaced_dct: Vec<bool>,
    pub field_motion: Vec<bool>,
    pub field_select: Vec<[bool; 2]>,
    pub field_mv: Vec<[[i16; 2]; 2]>,
    pub qscale: Vec<u8>,
    pub cbp: Vec<u8>,
    pub ac_pred: Vec<bool>,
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
            gmc: vec![false; mb_count],
            interlaced_dct: vec![false; mb_count],
            field_motion: vec![false; mb_count],
            field_select: vec![[false; 2]; mb_count],
            field_mv: vec![[[0; 2]; 2]; mb_count],
            qscale: vec![0; mb_count],
            cbp: vec![0; mb_count],
            ac_pred: vec![false; mb_count],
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
    pp_field_time: i64,
    pb_field_time: i64,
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
            pp_field_time: 0,
            pb_field_time: 0,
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
    /// Stamp for a picture without a PTS: FFmpeg's best effort, the DTS of the packet
    /// being decoded when the picture leaves the reorder queue (AVI gives I/P no PTS).
    output_dts: Option<i64>,
    packet_dts: Option<i64>,
    dts_step: i64,
    flushed: bool,
    draining: bool,
    decoded_pictures: usize,
    h263: bool,
    spark: bool,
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
            output_dts: None,
            packet_dts: None,
            dts_step: 1,
            flushed: false,
            draining: false,
            decoded_pictures: 0,
            h263: false,
            spark: false,
        }
    }

    /// FLV tags each contain one complete Sorenson Spark picture.
    pub fn spark() -> Self {
        Self {
            spark: true,
            ..Self::new()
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
        if seq.data_partitioning && seq.rvlc {
            return Err(Error::Unsupported("MPEG-4 RVLC".into()));
        }
        if seq.vol_sprite_usage == 1 {
            return Err(Error::Unsupported("MPEG-4 static sprite".into()));
        }
        let forward = if header.pict_type == 2 || header.pict_type == 4 {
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
        if seq.data_partitioning && header.pict_type != 3 {
            picture.decode_partitioned(&header, &mut br, forward)?;
        } else {
            picture.decode(&header, &mut br, forward, backward)?;
        }
        let frame = Arc::new(picture.finish());
        self.queue_frame(frame.clone())?;
        if header.pict_type != 3 {
            // Keep the two-reference pipeline: the previous future reference
            // becomes the past reference, and the new picture is the future
            // one. I pictures need this too because B pictures that follow the
            // new I picture in decode order still predict from the old P.
            self.ref_a = self.ref_b.take().or(self.ref_a.take());
            self.ref_b = Some(frame);
        }
        Ok(())
    }

    fn queue_frame(&mut self, frame: Arc<Frame>) -> Result<()> {
        let bytes = |f: &Frame| {
            f.y.len()
                + f.u.len()
                + f.v.len()
                + f.skip.len()
                + f.intra.len()
                + f.is_8x8.len()
                + f.gmc.len()
                + f.interlaced_dct.len()
                + f.field_motion.len()
                + f.qscale.len()
                + f.cbp.len()
                + f.ac_pred.len()
                + std::mem::size_of_val(f.field_select.as_slice())
                + std::mem::size_of_val(f.field_mv.as_slice())
                + std::mem::size_of_val(f.mv.as_slice())
        };
        let queued: usize = self.queue.iter().map(|f| bytes(f)).sum();
        if self.queue.len() >= 64 || queued.saturating_add(bytes(&frame)) > MAX_FRAME_BYTES {
            return Err(Error::Invalid("MPEG-4 unconsumed output limit".into()));
        }
        self.queue.push_back(frame);
        Ok(())
    }

    fn parse_buffer(&mut self) -> Result<()> {
        let data = std::mem::take(&mut self.buffer);
        self.parse_buffer_data(&data)
    }

    fn parse_buffer_data(&mut self, data: &[u8]) -> Result<()> {
        let mut pos = 0usize;
        while let Some((at, code)) = find_start_code(data, pos) {
            match code {
                0x20 => {
                    let end = find_next_marker(data, at + 4).unwrap_or(data.len());
                    self.parse_vol(&data[at + 4..end])?;
                    pos = end;
                }
                0xb6 => {
                    let end = find_next_marker(data, at + 4).unwrap_or(data.len());
                    self.decode_vop(&data[at + 4..end], self.buffer_pts)?;
                    pos = end;
                }
                _ => pos = at + 4,
            }
        }
        Ok(())
    }

    fn parse_h263_buffer(&mut self, data: &[u8]) -> Result<()> {
        let mut starts = Vec::new();
        let mut i = 0usize;
        while i + 3 < data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] & 0xfc == 0x80 {
                starts.push(i);
                i += 3;
            } else {
                i += 1;
            }
        }
        if starts.is_empty() {
            return Ok(());
        }
        for (index, &start) in starts.iter().enumerate() {
            let end = starts.get(index + 1).copied().unwrap_or(data.len());
            self.decode_h263_frame(&data[start..end])?;
        }
        Ok(())
    }

    fn decode_h263_frame(&mut self, data: &[u8]) -> Result<()> {
        let mut br = Bits::new(data);
        let (header, disposable, extended) = if self.spark {
            parse_spark_header(&mut br)?
        } else {
            (parse_h263_header(&mut br)?, false, false)
        };
        let width = header.width;
        let height = header.height;
        let resized = self
            .seq
            .as_ref()
            .is_none_or(|seq| seq.width != width || seq.height != height);
        if resized {
            let mut seq = Seq::new();
            seq.progressive = true;
            seq.quant_precision = 5;
            seq.resync_marker = false;
            seq.time_increment_resolution = 1;
            seq.set_size(width, height)?;
            self.seq = Some(seq);
            self.ref_a = None;
            self.ref_b = None;
        }
        let seq = self.seq.clone().expect("H.263 sequence");
        let forward = self.ref_b.as_deref().or(self.ref_a.as_deref());
        let time = self.time.picture_number as i64;
        self.time.picture_number += 1;
        self.time.last_non_b_time = time;
        let vop = VopHeader {
            pict_type: header.pict_type,
            time,
            no_rounding: header.no_rounding,
            qscale: header.qscale,
            f_code: 1,
            b_code: 1,
            intra_dc_threshold: 99,
            pp_time: 0,
            pb_time: 0,
            pp_field_time: 0,
            pb_field_time: 0,
            top_field_first: false,
            alternate_scan: false,
            sprite: None,
        };
        let mut picture = Picture::new(&seq, time, self.buffer_pts);
        picture.decode_h263(&vop, &mut br, forward, extended)?;
        if self.spark && br.position() > data.len() * 8 {
            return Err(Error::Invalid("truncated Spark picture".into()));
        }
        let frame = Arc::new(picture.finish());
        self.queue_frame(frame.clone())?;
        if !disposable && header.pict_type != 3 {
            self.ref_a = self.ref_b.take().or(self.ref_a.take());
            self.ref_b = Some(frame);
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
        Some(VideoFrame::new(rpv_core::VideoFrameParts {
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
        }))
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
        if !next.spark
            && !next.h263
            && next.seq.is_none()
            && pkt.data.len() >= 4
            && pkt.data[0] == 0
            && pkt.data[1] == 0
            && pkt.data[2] & 0xfc == 0x80
        {
            next.h263 = true;
        }
        next.buffer_pts = pkt.pts;
        if let Some(dts) = pkt.dts {
            if let Some(step) = next.packet_dts.map(|last| dts - last).filter(|&s| s > 0) {
                next.dts_step = step;
            }
            next.packet_dts = Some(dts);
            next.output_dts = Some(dts);
        }
        if next.spark {
            next.decode_h263_frame(&pkt.data)?;
        } else if next.h263 {
            next.parse_h263_buffer(&pkt.data)?;
        } else if next.buffer.is_empty() {
            next.parse_buffer_data(&pkt.data)?;
        } else {
            next.buffer.extend_from_slice(&pkt.data);
            next.parse_buffer()?;
        }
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
            if let Some(mut out) = Self::convert(&frame) {
                if let Some(dts) = self.output_dts {
                    if frame.pts.is_none() {
                        out.pts = dts;
                    }
                    self.output_dts = Some(dts.max(out.pts) + self.dts_step);
                }
                return Ok(Some(out));
            }
        }
    }

    fn flush(&mut self) {
        *self = if self.spark {
            Self::spark()
        } else {
            Self::new()
        };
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
        let rel = data[i..data.len() - 3].iter().position(|&b| b == 0)?;
        i += rel;
        if data[i + 1] == 0 && data[i + 2] == 1 {
            return Some((i, data[i + 3]));
        }
        i += 1;
    }
    None
}

fn find_next_marker(data: &[u8], from: usize) -> Option<usize> {
    find_start_code(data, from).map(|(at, _)| at)
}

struct H263Header {
    width: usize,
    height: usize,
    pict_type: u8,
    qscale: u8,
    no_rounding: bool,
}

fn h263_format(format: u32) -> Option<(usize, usize)> {
    match format {
        1 => Some((128, 96)),
        2 => Some((176, 144)),
        3 => Some((352, 288)),
        4 => Some((704, 576)),
        5 => Some((1408, 1152)),
        _ => None,
    }
}

/// SWF File Format, Sorenson H.263 picture layer. A disposable P frame
/// displays normally but must not replace the last prediction reference.
fn parse_spark_header(br: &mut Bits<'_>) -> Result<(H263Header, bool, bool)> {
    if br.bits(17) != 1 {
        return Err(Error::Invalid("bad Spark start code".into()));
    }
    let version = br.bits(5);
    if version > 1 {
        return Err(Error::Unsupported("Spark version".into()));
    }
    br.skip(8); // temporal reference
    let (width, height) = match br.bits(3) {
        0 => (br.bits(8), br.bits(8)),
        1 => (br.bits(16), br.bits(16)),
        2 => (352, 288),
        3 => (176, 144),
        4 => (128, 96),
        5 => (320, 240),
        6 => (160, 120),
        _ => return Err(Error::Invalid("bad Spark size code".into())),
    };
    let kind = br.bits(2);
    br.skip(1); // advisory deblocking flag
    let qscale = br.bits(5) as u8;
    for i in 0..=1024 {
        if br.bit() == 0 {
            break;
        }
        if i == 1024 {
            return Err(Error::Invalid("runaway Spark PEI".into()));
        }
        br.skip(8);
    }
    if width == 0 || height == 0 || kind == 3 || qscale == 0 || br.position() >= br.byte_len() * 8 {
        return Err(Error::Invalid("invalid Spark picture header".into()));
    }
    Ok((
        H263Header {
            width: width as usize,
            height: height as usize,
            pict_type: if kind == 0 { 1 } else { 2 },
            qscale,
            no_rounding: false,
        },
        kind == 2,
        version == 1,
    ))
}

/// H.263 short header picture layer (ITU-T Recommendation H.263, 5.1).
fn parse_h263_header(br: &mut Bits<'_>) -> Result<H263Header> {
    if br.bits(22) != 0x20 {
        return Err(Error::Invalid("bad H.263 picture start code".into()));
    }
    let _temporal_reference = br.bits(8);
    if br.bit() != 1 || br.bit() != 0 {
        return Err(Error::Invalid("bad H.263 PTYPE".into()));
    }
    br.skip(3); // split screen, camera, freeze picture release
    let mut format = br.bits(3);
    let pict_type;
    let qscale;
    let mut no_rounding = false;
    if format != 6 && format != 7 {
        if format == 0 {
            return Err(Error::Invalid("forbidden H.263 source format".into()));
        }
        pict_type = 1 + br.bit() as u8;
        let _long_vectors = br.bit();
        if br.bit() != 0 {
            return Err(Error::Unsupported("H.263 arithmetic coding".into()));
        }
        let _advanced_prediction = br.bit();
        if br.bit() != 0 {
            return Err(Error::Unsupported("H.263 PB frames".into()));
        }
        qscale = br.bits(5) as u8;
        br.bit(); // continuous presence multipoint
    } else {
        let ufep = br.bits(3);
        let mut custom_pcf = false;
        let mut umvplus = false;
        let mut structured_slices = false;
        if ufep == 1 {
            format = br.bits(3);
            custom_pcf = br.bit() != 0;
            umvplus = br.bit() != 0;
            let _sac = br.bit();
            let _obmc = br.bit();
            let _aic = br.bit();
            let _loop_filter = br.bit();
            structured_slices = br.bit() != 0;
            let _rps = br.bit();
            let _isd = br.bit();
            let _aiv = br.bit();
            let _modq = br.bit();
            br.bit();
            br.skip(3);
        } else if ufep != 0 {
            return Err(Error::Invalid("bad H.263 UFEP".into()));
        }
        pict_type = match br.bits(3) {
            0 | 7 => 1,
            1 => 2,
            2 => return Err(Error::Unsupported("H.263 PB frames".into())),
            3 => 3,
            _ => return Err(Error::Invalid("bad H.263 picture type".into())),
        };
        br.skip(2);
        no_rounding = br.bit() != 0;
        br.skip(4);
        let mut width = 0usize;
        let mut height = 0usize;
        if ufep == 1 {
            if format == 6 {
                let aspect = br.bits(4);
                width = (br.bits(9) as usize + 1) * 4;
                br.bit();
                height = br.bits(9) as usize * 4;
                if aspect == 15 {
                    br.skip(16);
                }
            } else {
                let (w, h) = h263_format(format)
                    .ok_or_else(|| Error::Invalid("bad H.263 source format".into()))?;
                width = w;
                height = h;
            }
            if width == 0 || height == 0 {
                return Err(Error::Invalid("zero H.263 dimensions".into()));
            }
            if custom_pcf {
                br.skip(8);
            }
        }
        if custom_pcf {
            br.skip(2);
        }
        if ufep == 1 {
            if umvplus {
                if br.bit() == 0 {
                    br.bit();
                }
            }
            if structured_slices {
                let rectangular = br.bit();
                let unordered = br.bit();
                if rectangular != 0 || unordered != 0 {
                    return Err(Error::Unsupported("H.263 rectangular slices".into()));
                }
            }
            if pict_type == 3 {
                br.skip(8);
            }
        }
        if width == 0 {
            let (w, h) = h263_format(format)
                .ok_or_else(|| Error::Invalid("bad H.263 source format".into()))?;
            width = w;
            height = h;
        }
        qscale = br.bits(5) as u8;
        if qscale == 0 {
            return Err(Error::Invalid("zero H.263 qscale".into()));
        }
        let (width, height) = (width, height);
        let pei = br.bit();
        if pei != 0 {
            let mut guard = 0;
            while br.bit() != 0 {
                br.skip(8);
                guard += 1;
                if guard > 1024 {
                    return Err(Error::Invalid("runaway H.263 PEI".into()));
                }
            }
        }
        return Ok(H263Header {
            width,
            height,
            pict_type,
            qscale,
            no_rounding,
        });
    }
    let (width, height) =
        h263_format(format).ok_or_else(|| Error::Invalid("bad H.263 source format".into()))?;
    let pei = br.bit();
    if pei != 0 {
        let mut guard = 0;
        while br.bit() != 0 {
            br.skip(8);
            guard += 1;
            if guard > 1024 {
                return Err(Error::Invalid("runaway H.263 PEI".into()));
            }
        }
    }
    if qscale == 0 {
        return Err(Error::Invalid("zero H.263 qscale".into()));
    }
    Ok(H263Header {
        width,
        height,
        pict_type,
        qscale,
        no_rounding,
    })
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
        seq.sprite_warping_accuracy = br.bits(2) as u8;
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
        seq.rvlc = br.bit() != 0;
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
    pub pp_field_time: i64,
    pub pb_field_time: i64,
    pub top_field_first: bool,
    pub alternate_scan: bool,
    pub sprite: Option<Sprite>,
}

#[derive(Clone, Copy)]
pub(crate) struct Sprite {
    pub offset: [[i64; 2]; 2],
    pub delta: [[i64; 2]; 2],
    pub shift: [i32; 2],
    pub real_points: u8,
    pub accuracy: u8,
}

fn rounded_div(a: i64, b: i64) -> i64 {
    if b == 0 {
        return 0;
    }
    (a + (b >> 1)) / b
}

/// Trajectory of a GMC sprite for the current VOP (ISO/IEC 14496-2 7.8.4).
fn decode_sprite_trajectory(br: &mut Bits<'_>, seq: &Seq) -> Result<Sprite> {
    let accuracy = seq.sprite_warping_accuracy;
    let points = seq.num_sprite_warping_points.min(3) as usize;
    let a = 2i64 << accuracy;
    let rho = 3i64 - i64::from(accuracy);
    let r = 16 / a;
    let width = seq.width as i64;
    let height = seq.height as i64;
    let vop_ref = [[0i64, 0], [width, 0], [0, height], [width, height]];
    let mut d = [[0i64; 2]; 4];
    for entry in d.iter_mut().take(points) {
        let length = vlc::SPRITE_TRAJECTORY
            .decode(br)
            .ok_or_else(|| Error::Invalid("bad sprite trajectory VLC".into()))?;
        let x = if length > 0 {
            i64::from(br.xbits(length as u32))
        } else {
            0
        };
        let _ = br.bit();
        let length = vlc::SPRITE_TRAJECTORY
            .decode(br)
            .ok_or_else(|| Error::Invalid("bad sprite trajectory VLC".into()))?;
        let y = if length > 0 {
            i64::from(br.xbits(length as u32))
        } else {
            0
        };
        let _ = br.bit();
        *entry = [x, y];
    }
    let mut alpha = 1i64;
    while (1i64 << alpha) < width {
        alpha += 1;
    }
    let mut beta = 0i64;
    while (1i64 << beta) < height {
        beta += 1;
    }
    let w2 = 1i64 << alpha;
    let h2 = 1i64 << beta;
    let mut sprite_ref = [[0i64; 2]; 3];
    for i in 0..3 {
        sprite_ref[i][0] =
            (a >> 1) * (2 * vop_ref[i][0] + d[0][0] + if i >= 1 { d[i][0] } else { 0 });
        sprite_ref[i][1] =
            (a >> 1) * (2 * vop_ref[i][1] + d[0][1] + if i >= 1 { d[i][1] } else { 0 });
    }
    let virtual_ref = [
        [
            16 * (vop_ref[0][0] + w2)
                + rounded_div(
                    (width - w2) * (r * sprite_ref[0][0] - 16 * vop_ref[0][0])
                        + w2 * (r * sprite_ref[1][0] - 16 * vop_ref[1][0]),
                    width,
                ),
            16 * vop_ref[0][1]
                + rounded_div(
                    (width - w2) * (r * sprite_ref[0][1] - 16 * vop_ref[0][1])
                        + w2 * (r * sprite_ref[1][1] - 16 * vop_ref[1][1]),
                    width,
                ),
        ],
        [
            16 * vop_ref[0][0]
                + rounded_div(
                    (height - h2) * (r * sprite_ref[0][0] - 16 * vop_ref[0][0])
                        + h2 * (r * sprite_ref[2][0] - 16 * vop_ref[2][0]),
                    height,
                ),
            16 * (vop_ref[0][1] + h2)
                + rounded_div(
                    (height - h2) * (r * sprite_ref[0][1] - 16 * vop_ref[0][1])
                        + h2 * (r * sprite_ref[2][1] - 16 * vop_ref[2][1]),
                    height,
                ),
        ],
    ];
    let mut offset = [[0i64; 2]; 2];
    let mut delta = [[0i64; 2]; 2];
    let mut shift = [0i32; 2];
    match points {
        0 => {
            delta[0][0] = a;
            delta[1][1] = a;
        }
        1 => {
            offset[0][0] = sprite_ref[0][0] - a * vop_ref[0][0];
            offset[0][1] = sprite_ref[0][1] - a * vop_ref[0][1];
            offset[1][0] =
                ((sprite_ref[0][0] >> 1) | (sprite_ref[0][0] & 1)) - a * (vop_ref[0][0] / 2);
            offset[1][1] =
                ((sprite_ref[0][1] >> 1) | (sprite_ref[0][1] & 1)) - a * (vop_ref[0][1] / 2);
            delta[0][0] = a;
            delta[1][1] = a;
        }
        2 => {
            offset[0][0] = sprite_ref[0][0] * (1 << (alpha + rho))
                + (-r * sprite_ref[0][0] + virtual_ref[0][0]) * (-vop_ref[0][0])
                + (r * sprite_ref[0][1] - virtual_ref[0][1]) * (-vop_ref[0][1])
                + (1 << (alpha + rho - 1));
            offset[0][1] = sprite_ref[0][1] * (1 << (alpha + rho))
                + (-r * sprite_ref[0][1] + virtual_ref[0][1]) * (-vop_ref[0][0])
                + (-r * sprite_ref[0][0] + virtual_ref[0][0]) * (-vop_ref[0][1])
                + (1 << (alpha + rho - 1));
            offset[1][0] = (-r * sprite_ref[0][0] + virtual_ref[0][0]) * (-2 * vop_ref[0][0] + 1)
                + (r * sprite_ref[0][1] - virtual_ref[0][1]) * (-2 * vop_ref[0][1] + 1)
                + 2 * w2 * r * sprite_ref[0][0]
                - 16 * w2
                + (1 << (alpha + rho + 1));
            offset[1][1] = (-r * sprite_ref[0][1] + virtual_ref[0][1]) * (-2 * vop_ref[0][0] + 1)
                + (-r * sprite_ref[0][0] + virtual_ref[0][0]) * (-2 * vop_ref[0][1] + 1)
                + 2 * w2 * r * sprite_ref[0][1]
                - 16 * w2
                + (1 << (alpha + rho + 1));
            delta[0][0] = -r * sprite_ref[0][0] + virtual_ref[0][0];
            delta[0][1] = r * sprite_ref[0][1] - virtual_ref[0][1];
            delta[1][0] = -r * sprite_ref[0][1] + virtual_ref[0][1];
            delta[1][1] = -r * sprite_ref[0][0] + virtual_ref[0][0];
            shift[0] = (alpha + rho) as i32;
            shift[1] = (alpha + rho + 2) as i32;
        }
        _ => {
            let min_ab = alpha.min(beta);
            let w3 = w2 >> min_ab;
            let h3 = h2 >> min_ab;
            offset[0][0] = sprite_ref[0][0] * (1 << (alpha + beta + rho - min_ab))
                + (-r * sprite_ref[0][0] + virtual_ref[0][0]) * h3 * (-vop_ref[0][0])
                + (-r * sprite_ref[0][0] + virtual_ref[1][0]) * w3 * (-vop_ref[0][1])
                + (1 << (alpha + beta + rho - min_ab - 1));
            offset[0][1] = sprite_ref[0][1] * (1 << (alpha + beta + rho - min_ab))
                + (-r * sprite_ref[0][1] + virtual_ref[0][1]) * h3 * (-vop_ref[0][0])
                + (-r * sprite_ref[0][1] + virtual_ref[1][1]) * w3 * (-vop_ref[0][1])
                + (1 << (alpha + beta + rho - min_ab - 1));
            offset[1][0] =
                (-r * sprite_ref[0][0] + virtual_ref[0][0]) * h3 * (-2 * vop_ref[0][0] + 1)
                    + (-r * sprite_ref[0][0] + virtual_ref[1][0]) * w3 * (-2 * vop_ref[0][1] + 1)
                    + 2 * w2 * h3 * r * sprite_ref[0][0]
                    - 16 * w2 * h3
                    + (1 << (alpha + beta + rho - min_ab + 1));
            offset[1][1] =
                (-r * sprite_ref[0][1] + virtual_ref[0][1]) * h3 * (-2 * vop_ref[0][0] + 1)
                    + (-r * sprite_ref[0][1] + virtual_ref[1][1]) * w3 * (-2 * vop_ref[0][1] + 1)
                    + 2 * w2 * h3 * r * sprite_ref[0][1]
                    - 16 * w2 * h3
                    + (1 << (alpha + beta + rho - min_ab + 1));
            delta[0][0] = (-r * sprite_ref[0][0] + virtual_ref[0][0]) * h3;
            delta[0][1] = (-r * sprite_ref[0][0] + virtual_ref[1][0]) * w3;
            delta[1][0] = (-r * sprite_ref[0][1] + virtual_ref[0][1]) * h3;
            delta[1][1] = (-r * sprite_ref[0][1] + virtual_ref[1][1]) * w3;
            shift[0] = (alpha + beta + rho - min_ab) as i32;
            shift[1] = (alpha + beta + rho - min_ab + 2) as i32;
        }
    }
    let mut real_points = points as u8;
    if delta[0][0] == a << shift[0]
        && delta[0][1] == 0
        && delta[1][0] == 0
        && delta[1][1] == a << shift[0]
    {
        offset[0][0] >>= shift[0];
        offset[0][1] >>= shift[0];
        offset[1][0] >>= shift[1];
        offset[1][1] >>= shift[1];
        delta[0][0] = a;
        delta[0][1] = 0;
        delta[1][0] = 0;
        delta[1][1] = a;
        shift = [0, 0];
        real_points = 1;
    } else {
        let shift_y = 16 - shift[0];
        let shift_c = 16 - shift[1];
        if shift_y < 0 || shift_c < 0 {
            return Err(Error::Invalid("sprite shift overflow".into()));
        }
        for plane in 0..2 {
            offset[0][plane] *= 1 << shift_y;
            offset[1][plane] *= 1 << shift_c;
            delta[0][plane] *= 1 << shift_y;
            delta[1][plane] *= 1 << shift_y;
        }
        shift = [16, 16];
    }
    Ok(Sprite {
        offset,
        delta,
        shift,
        real_points,
        accuracy,
    })
}

/// Average motion vector of a GMC macroblock (ISO/IEC 14496-2 7.6.4).
pub(crate) fn sprite_amv(
    sprite: &Sprite,
    f_code: u8,
    mb_x: usize,
    mb_y: usize,
    n: usize,
    quarter_sample: bool,
) -> i16 {
    let a = i32::from(sprite.accuracy);
    let len = 1i64 << (f_code + 4);
    let mut sum: i64;
    if sprite.real_points == 1 {
        sum = (sprite.offset[0][n] * (1 << i32::from(quarter_sample))) >> a;
    } else {
        let mut dx = sprite.delta[n][0];
        let mut dy = sprite.delta[n][1];
        let shift = sprite.shift[0];
        if n == 1 {
            dy -= 1i64 << (shift + a + 1);
        } else {
            dx -= 1i64 << (shift + a + 1);
        }
        let mut mb_v = sprite.offset[0][n] + dx * (mb_x as i64) * 16 + dy * (mb_y as i64) * 16;
        sum = 0;
        for _y in 0..16 {
            let mut v = mb_v;
            for _x in 0..16 {
                sum += v >> shift;
                v += dx;
            }
            mb_v += dy;
        }
        sum >>= a + 8;
    }
    if sum < -len {
        sum = -len;
    } else if sum >= len {
        sum = len - 1;
    }
    sum as i16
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
        state.pp_field_time = (rounded_div(state.last_non_b_time, state.t_frame)
            - rounded_div(state.last_non_b_time - state.pp_time, state.t_frame))
            * 2;
        state.pb_field_time = (rounded_div(time, state.t_frame)
            - rounded_div(state.last_non_b_time - state.pp_time, state.t_frame))
            * 2;
        if state.pp_field_time <= state.pb_field_time || state.pb_field_time <= 1 {
            state.pb_field_time = 2;
            state.pp_field_time = 4;
            if !seq.progressive {
                return Ok(None);
            }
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
    let mut top_field_first = false;
    let mut alternate_scan = false;
    if !seq.progressive {
        top_field_first = br.bit() != 0;
        alternate_scan = br.bit() != 0;
    }
    let sprite = if pict_type == 4 && (seq.vol_sprite_usage == 1 || seq.vol_sprite_usage == 2) {
        Some(decode_sprite_trajectory(br, seq)?)
    } else {
        None
    };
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
        pp_field_time: state.pp_field_time,
        pb_field_time: state.pb_field_time,
        top_field_first,
        alternate_scan,
        sprite,
    }))
}

pub fn codecs() -> [Codec; 1] {
    [Codec::Mpeg4Asp]
}
