//! Microsoft MPEG-4 versions 1, 2 and 3 (MPG4/MP41, MP42/DIV2, MP43/DIV3 and
//! their DivX ;-) 3.11 relatives).
//!
//! The format is H.263-shaped: I and P pictures only, 16x16 half-pel motion,
//! no start codes after the picture header and no picture size in the
//! bitstream (the container supplies it). Texture coding follows MPEG-4
//! intra prediction with Microsoft's own code tables, escape scheme and DC
//! predictor. Motion compensation, the IDCT and the bit reader are this
//! crate's MPEG-4 ones.
//!
//! Damage inside a picture keeps what was decoded and fills the rest from
//! the reference, so a broken picture never stops playback; a picture whose
//! header is unusable produces no output, as in the reference decoder.

mod tables;
mod vlc;

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};

use rpv_core::{Codec, Error, Packet, Result, VideoDecoder, VideoFrame};

use crate::bits::Bits;
use crate::decode::Picture;
use crate::{Frame, MAX_FRAME_BYTES, Seq, idct};
use vlc::LongVlc;

/// Bitstream generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// MPG4/MP41: picture start code, no prediction across blocks.
    V1,
    /// MP42/DIV2.
    V2,
    /// MP43/DIV3 and the DivX ;-) 3.11 family.
    V3,
}

impl Version {
    /// The variant a demuxer's codec names, if any.
    pub fn from_codec(codec: &Codec) -> Option<Self> {
        match codec {
            Codec::Other(name) => match name.as_str() {
                "msmpeg4v1" => Some(Self::V1),
                "msmpeg4v2" => Some(Self::V2),
                "msmpeg4v3" | "msmpeg4" => Some(Self::V3),
                _ => None,
            },
            _ => None,
        }
    }
}

const DC_ESCAPE: u32 = 119;
/// FFmpeg's RL escape result for an escape or unknown code: a run that
/// overshoots the block.
const RUN_ESCAPE: i32 = 66;
const LEVEL_INVALID: i32 = 64;

struct Rl {
    vlc: LongVlc,
    run: Vec<u8>,
    level: Vec<i8>,
    last: usize,
    max_level: [[u8; 65]; 2],
    max_run: [[u8; 65]; 2],
}

impl Rl {
    fn new(table: &[(u16, u8, u8, i8)], escape: (u16, u8), last: usize) -> Self {
        let mut codes: Vec<(u32, u8)> = table
            .iter()
            .map(|&(code, len, _, _)| (u32::from(code), len))
            .collect();
        codes.push((u32::from(escape.0), escape.1));
        let mut max_level = [[0u8; 65]; 2];
        let mut max_run = [[0u8; 65]; 2];
        for (index, &(_, _, run, level)) in table.iter().enumerate() {
            let last = usize::from(index >= last);
            let level = level as u8;
            if level > max_level[last][run as usize] {
                max_level[last][run as usize] = level;
            }
            if run > max_run[last][level as usize] {
                max_run[last][level as usize] = run;
            }
        }
        Self {
            vlc: LongVlc::new(&codes),
            run: table.iter().map(|entry| entry.2).collect(),
            level: table.iter().map(|entry| entry.3).collect(),
            last,
            max_level,
            max_run,
        }
    }

    /// One code as the reference reads it: `run` already counts the
    /// coefficient itself and carries +192 on block-ending codes; `level` is
    /// `|level| * qmul + qadd`. Escape and unknown codes overshoot the block.
    fn symbol(&self, br: &mut Bits<'_>, qmul: i32, qadd: i32) -> (i32, i32) {
        match self.vlc.decode(br) {
            Some(index) if (index as usize) < self.run.len() => {
                let index = index as usize;
                let mut run = i32::from(self.run[index]) + 1;
                if index >= self.last {
                    run += 192;
                }
                (run, i32::from(self.level[index]) * qmul + qadd)
            }
            Some(_) => (RUN_ESCAPE, 0),
            None => (RUN_ESCAPE, LEVEL_INVALID),
        }
    }

    fn max_level(&self, run: i32) -> i32 {
        i32::from(self.max_level[((run >> 7) & 1) as usize][((run - 1) & 63) as usize])
    }

    fn max_run(&self, run: i32, level: i32) -> i32 {
        let level = level.clamp(0, 64) as usize;
        i32::from(self.max_run[((run >> 7) & 1) as usize][level])
    }
}

struct Tables {
    /// Intra luma low/high motion and mid rate, then the chroma/inter ones.
    rl: [Rl; 6],
    dc: [[LongVlc; 2]; 2],
    v2_dc: [LongVlc; 2],
    mb_i: LongVlc,
    mb_p: LongVlc,
    mv: [LongVlc; 2],
    mv_values: [Vec<(u8, u8)>; 2],
    v2_mb_type: LongVlc,
    v2_intra_cbpc: LongVlc,
    intra_mcbpc: LongVlc,
    inter_mcbpc: LongVlc,
    cbpy: LongVlc,
    h263_mv: LongVlc,
}

fn widen(codes: &[(u16, u8)]) -> Vec<(u32, u8)> {
    codes
        .iter()
        .map(|&(code, len)| (u32::from(code), len))
        .collect()
}

/// Version 1/2 DC: the MPEG-4 size prefix with its bits inverted, the
/// magnitude bits, and a marker bit for sizes above 8. Symbol `level + 256`.
fn v2_dc_codes(sizes: &[(u16, u8)]) -> Vec<(u32, u8)> {
    let mut codes = Vec::with_capacity(512);
    for level in -256i32..256 {
        let size = 32 - level.unsigned_abs().leading_zeros();
        let bits = if level < 0 {
            level.unsigned_abs() ^ ((1 << size) - 1)
        } else {
            level as u32
        };
        let (prefix, prefix_len) = sizes[size as usize];
        let mut code = u32::from(prefix) ^ ((1 << prefix_len) - 1);
        let mut len = u32::from(prefix_len);
        if size > 0 {
            code = (code << size) | bits;
            len += size;
            if size > 8 {
                code = (code << 1) | 1;
                len += 1;
            }
        }
        codes.push((code, len as u8));
    }
    codes
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    use crate::tables as h263;
    let rl = [
        Rl::new(
            &tables::RL_INTRA_LOW,
            tables::RL_INTRA_LOW_ESCAPE,
            tables::RL_INTRA_LOW_LAST,
        ),
        Rl::new(
            &tables::RL_INTRA_HIGH,
            tables::RL_INTRA_HIGH_ESCAPE,
            tables::RL_INTRA_HIGH_LAST,
        ),
        Rl::new(&h263::INTRA_RL, (0x3, 7), 67),
        Rl::new(
            &tables::RL_INTER_LOW,
            tables::RL_INTER_LOW_ESCAPE,
            tables::RL_INTER_LOW_LAST,
        ),
        Rl::new(
            &tables::RL_INTER_HIGH,
            tables::RL_INTER_HIGH_ESCAPE,
            tables::RL_INTER_HIGH_LAST,
        ),
        Rl::new(&h263::INTER_RL, (0x3, 7), 58),
    ];
    let dc = [0, 1].map(|t| [0, 1].map(|c| LongVlc::new(&tables::DC[t][c])));
    let mv = [&tables::MV0, &tables::MV1].map(|table| {
        let codes: Vec<(u32, u8)> = table.iter().map(|&(c, l, _, _)| (c, l)).collect();
        LongVlc::new(&codes)
    });
    let mv_values = [&tables::MV0, &tables::MV1]
        .map(|table| table.iter().map(|&(_, _, x, y)| (x, y)).collect::<Vec<_>>());
    Tables {
        rl,
        dc,
        v2_dc: [
            LongVlc::new(&v2_dc_codes(&h263::DC_LUM)),
            LongVlc::new(&v2_dc_codes(&h263::DC_CHROM)),
        ],
        mb_i: LongVlc::new(&widen(&tables::MB_I)),
        mb_p: LongVlc::new(&tables::MB_P),
        mv,
        mv_values,
        v2_mb_type: LongVlc::new(&widen(&tables::V2_MB_TYPE)),
        v2_intra_cbpc: LongVlc::new(&widen(&tables::V2_INTRA_CBPC)),
        intra_mcbpc: LongVlc::new(&widen(&h263::INTRA_MCBPC)),
        inter_mcbpc: LongVlc::new(&widen(&h263::INTER_MCBPC)),
        cbpy: LongVlc::new(&widen(&h263::CBPY)),
        h263_mv: LongVlc::new(&widen(&h263::MV)),
    }
});

/// Per-picture coding choices from the picture header.
#[derive(Clone, Copy)]
struct Header {
    intra: bool,
    qscale: i32,
    use_skip: bool,
    rl_luma: usize,
    rl_chroma: usize,
    dc_table: usize,
    mv_table: usize,
    no_rounding: bool,
}

#[derive(Clone)]
pub struct Decoder {
    version: Version,
    seq: Seq,
    reference: Option<Arc<Frame>>,
    queue: VecDeque<Arc<Frame>>,
    slice_height: usize,
    flipflop_rounding: bool,
    no_rounding: bool,
    pictures: i64,
}

impl Decoder {
    /// `width`/`height` come from the container: the bitstream has none.
    pub fn new(version: Version, width: u32, height: u32) -> Result<Self> {
        let mut seq = Seq::new();
        seq.set_size(width as usize, height as usize)?;
        seq.resync_marker = false;
        seq.low_delay = true;
        LazyLock::force(&TABLES);
        Ok(Self {
            version,
            slice_height: seq.mb_height,
            seq,
            reference: None,
            queue: VecDeque::new(),
            flipflop_rounding: false,
            no_rounding: false,
            pictures: 0,
        })
    }

    pub fn version(&self) -> Version {
        self.version
    }

    fn parse_header(&mut self, br: &mut Bits<'_>, bytes: usize) -> Option<Header> {
        let mb_count = self.seq.mb_width * self.seq.mb_height;
        // Like the reference, drop pictures with less than one bit per eight
        // macroblocks: nothing recoverable, most work per byte.
        if bytes * 8 * 8 < mb_count {
            return None;
        }
        if self.version == Version::V1 {
            if br.bits(32) != 0x100 {
                return None;
            }
            br.skip(5);
        }
        let pict_type = br.bits(2) + 1;
        if pict_type != 1 && pict_type != 2 {
            return None;
        }
        let qscale = br.bits(5) as i32;
        if qscale == 0 {
            return None;
        }
        let mut header = Header {
            intra: pict_type == 1,
            qscale,
            use_skip: false,
            rl_luma: 2,
            rl_chroma: 2,
            dc_table: 0,
            mv_table: 0,
            no_rounding: false,
        };
        if header.intra {
            let code = br.bits(5) as usize;
            if self.version == Version::V1 {
                if code == 0 || code > self.seq.mb_height {
                    return None;
                }
                self.slice_height = code;
            } else {
                // 0x17 is one slice, 0x18 two, ...
                if code < 0x17 {
                    return None;
                }
                self.slice_height = self.seq.mb_height / (code - 0x16);
            }
            if self.version == Version::V3 {
                header.rl_chroma = decode012(br);
                header.rl_luma = decode012(br);
                header.dc_table = br.bit() as usize;
            }
            self.no_rounding = true;
        } else {
            match self.version {
                Version::V1 => header.use_skip = true,
                Version::V2 => header.use_skip = br.bit() != 0,
                Version::V3 => {
                    header.use_skip = br.bit() != 0;
                    header.rl_luma = decode012(br);
                    header.rl_chroma = header.rl_luma;
                    header.dc_table = br.bit() as usize;
                    header.mv_table = br.bit() as usize;
                }
            }
            self.no_rounding = self.flipflop_rounding && !self.no_rounding;
        }
        header.no_rounding = self.no_rounding;
        Some(header)
    }

    /// Bit rate and rounding mode trail I pictures.
    fn parse_extension(&mut self, br: &mut Bits<'_>, bytes: usize) {
        let left = (bytes * 8) as isize - br.position() as isize;
        let length = if self.version == Version::V3 { 17 } else { 16 };
        if left >= length && left < length + 8 {
            br.skip(5 + 11);
            self.flipflop_rounding = self.version == Version::V3 && br.bit() != 0;
        } else if left < length + 8 {
            self.flipflop_rounding = false;
        }
    }

    fn decode_picture(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        let mut br = Bits::new(data);
        let Some(header) = self.parse_header(&mut br, data.len()) else {
            return Ok(());
        };
        if !header.intra && self.reference.is_none() {
            // A P picture without a reference predicts from mid-gray, as the
            // reference decoder's placeholder picture does.
            let mut gray = Frame::new(&self.seq, -1, None)
                .ok_or_else(|| Error::Invalid("MS-MPEG-4 picture too large".into()))?;
            gray.y.fill(0x80);
            gray.u.fill(0x80);
            gray.v.fill(0x80);
            self.reference = Some(Arc::new(gray));
        }
        let time = self.pictures;
        self.pictures += 1;
        let reference = self.reference.clone();
        let seq = self.seq.clone();
        let mut picture = MsPicture::new(&seq, self.version, header, time, pts);
        let complete = picture.decode(&mut br, self.slice_height, reference.as_deref());
        if !complete && let Some(reference) = reference.as_deref() {
            picture.conceal(reference);
        }
        if header.intra {
            self.parse_extension(&mut br, data.len());
        }
        let frame = Arc::new(picture.finish());
        self.queue_frame(frame.clone())?;
        self.reference = Some(frame);
        Ok(())
    }

    fn queue_frame(&mut self, frame: Arc<Frame>) -> Result<()> {
        let bytes = |f: &Frame| f.y.len() + f.u.len() + f.v.len();
        let queued: usize = self.queue.iter().map(|f| bytes(f)).sum();
        if self.queue.len() >= 64 || queued.saturating_add(bytes(&frame)) > MAX_FRAME_BYTES {
            return Err(Error::Invalid("MS-MPEG-4 unconsumed output limit".into()));
        }
        self.queue.push_back(frame);
        Ok(())
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.len() > MAX_FRAME_BYTES {
            return Err(Error::Invalid("MS-MPEG-4 input limit".into()));
        }
        self.decode_picture(&pkt.data, pkt.pts)
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        while let Some(frame) = self.queue.pop_front() {
            if let Some(frame) = crate::Decoder::convert(&frame) {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    fn flush(&mut self) {
        self.reference = None;
        self.queue.clear();
        self.slice_height = self.seq.mb_height;
        self.flipflop_rounding = false;
        self.no_rounding = false;
    }
}

fn decode012(br: &mut Bits<'_>) -> usize {
    if br.bit() == 0 {
        0
    } else {
        br.bit() as usize + 1
    }
}

/// `x / scale` exactly as the reference's reciprocal multiply computes it,
/// including its rounding toward minus infinity for negative values.
fn div_scale(x: i32, scale: i32) -> i32 {
    let scale = i64::from(scale);
    let inverse = ((1i64 << 32) + scale - 1) / scale;
    ((i64::from(x) * inverse) >> 32) as i32
}

/// Prediction state of one picture. Luma arrays have one 8x8 block per entry
/// with a border row on top and a border column on the left; chroma has one
/// entry per macroblock with the same borders.
struct MsPicture<'a> {
    picture: Picture<'a>,
    version: Version,
    header: Header,
    mb_width: usize,
    mb_height: usize,
    y_scale: i32,
    c_scale: i32,
    luma_stride: usize,
    chroma_stride: usize,
    dc_luma: Vec<i16>,
    dc_chroma: [Vec<i16>; 2],
    ac_luma: Vec<[i16; 16]>,
    ac_chroma: [Vec<[i16; 16]>; 2],
    coded: Vec<u8>,
    last_dc: [i32; 3],
    first_slice_line: bool,
    resync_mb_y: usize,
    mb_x: usize,
    mb_y: usize,
    ac_pred: bool,
    /// Macroblocks fully decoded, in raster order.
    decoded: usize,
}

struct Mb {
    intra: bool,
    mv: [i16; 2],
    cbp: u32,
    blocks: [[i16; 64]; 6],
    last: [i32; 6],
}

impl<'a> MsPicture<'a> {
    fn new(seq: &'a Seq, version: Version, header: Header, time: i64, pts: Option<i64>) -> Self {
        let mb_width = seq.mb_width;
        let mb_height = seq.mb_height;
        let luma_stride = mb_width * 2 + 1;
        let chroma_stride = mb_width + 1;
        let luma = luma_stride * (mb_height * 2 + 1);
        let chroma = chroma_stride * (mb_height + 1);
        let (y_scale, c_scale) = match version {
            Version::V3 => (
                i32::from(tables::V3_Y_DC_SCALE[header.qscale as usize]),
                i32::from(tables::V3_C_DC_SCALE[header.qscale as usize]),
            ),
            _ => (8, 8),
        };
        Self {
            picture: Picture::new(seq, time, pts),
            version,
            header,
            mb_width,
            mb_height,
            y_scale,
            c_scale,
            luma_stride,
            chroma_stride,
            dc_luma: vec![1024; luma],
            dc_chroma: [vec![1024; chroma], vec![1024; chroma]],
            ac_luma: vec![[0; 16]; luma],
            ac_chroma: [vec![[0; 16]; chroma], vec![[0; 16]; chroma]],
            coded: vec![0; luma],
            last_dc: [128; 3],
            first_slice_line: true,
            resync_mb_y: 0,
            mb_x: 0,
            mb_y: 0,
            ac_pred: false,
            decoded: 0,
        }
    }

    fn finish(self) -> Frame {
        self.picture.finish()
    }

    /// Index of an 8x8 luma block (or a chroma macroblock when `n >= 4`) in
    /// the bordered prediction arrays.
    fn index(&self, n: usize) -> usize {
        if n < 4 {
            let bx = self.mb_x * 2 + (n & 1);
            let by = self.mb_y * 2 + (n >> 1);
            (by + 1) * self.luma_stride + bx + 1
        } else {
            (self.mb_y + 1) * self.chroma_stride + self.mb_x + 1
        }
    }

    /// Returns whether every macroblock decoded.
    fn decode(
        &mut self,
        br: &mut Bits<'_>,
        slice_height: usize,
        reference: Option<&Frame>,
    ) -> bool {
        let bytes = br_len(br);
        self.mb_x = 0;
        self.mb_y = 0;
        let mut ok = self.decode_slice(br, slice_height, reference);
        while self.mb_y < self.mb_height {
            if slice_height == 0
                || self.mb_x != 0
                || !ok
                || !self.mb_y.is_multiple_of(slice_height)
                || (br.position() as isize) > (bytes * 8) as isize
            {
                break;
            }
            self.clean_slice_start();
            ok = self.decode_slice(br, slice_height, reference);
        }
        self.decoded == self.mb_width * self.mb_height
    }

    /// AC prediction never reaches into the previous slice.
    fn clean_slice_start(&mut self) {
        let row = self.mb_y * 2; // bordered row index of luma block row 2*mb_y - 1
        let start = row * self.luma_stride;
        for entry in &mut self.ac_luma[start..start + self.luma_stride] {
            *entry = [0; 16];
        }
        let start = self.mb_y * self.chroma_stride;
        for plane in &mut self.ac_chroma {
            for entry in &mut plane[start..start + self.chroma_stride] {
                *entry = [0; 16];
            }
        }
    }

    fn decode_slice(
        &mut self,
        br: &mut Bits<'_>,
        slice_height: usize,
        reference: Option<&Frame>,
    ) -> bool {
        self.first_slice_line = true;
        self.resync_mb_y = self.mb_y;
        while self.mb_y < self.mb_height {
            if self.resync_mb_y + slice_height == self.mb_y {
                return true;
            }
            if self.version == Version::V1 {
                self.last_dc = [128; 3];
            }
            while self.mb_x < self.mb_width {
                if self.mb_x == 0 && self.resync_mb_y + 1 == self.mb_y {
                    self.first_slice_line = false;
                }
                let Some(mb) = self.decode_mb(br) else {
                    return false;
                };
                self.reconstruct(&mb, reference);
                self.decoded += 1;
                self.mb_x += 1;
            }
            self.mb_x = 0;
            self.mb_y += 1;
        }
        true
    }

    fn decode_mb(&mut self, br: &mut Bits<'_>) -> Option<Mb> {
        let mut mb = Mb {
            intra: false,
            mv: [0, 0],
            cbp: 0,
            blocks: [[0; 64]; 6],
            last: [-1; 6],
        };
        let tables = &*TABLES;
        let p = !self.header.intra;
        if self.version == Version::V3 && (br.position() as isize) >= (br_len(br) * 8) as isize {
            return None;
        }
        if p && self.header.use_skip && br.bit() != 0 {
            self.store_mv(&mb);
            return Some(mb);
        }
        if self.version == Version::V3 {
            if p {
                let code = tables.mb_p.decode(br)?;
                mb.intra = code & 0x40 == 0;
                mb.cbp = code & 0x3f;
            } else {
                mb.intra = true;
                let code = tables.mb_i.decode(br)?;
                for n in 0..6 {
                    let mut value = (code >> (5 - n)) & 1;
                    if n < 4 {
                        let xy = self.index(n);
                        let a = self.coded[xy - 1];
                        let b = self.coded[xy - 1 - self.luma_stride];
                        let c = self.coded[xy - self.luma_stride];
                        let pred = if b == c { a } else { c };
                        value ^= u32::from(pred);
                        self.coded[xy] = value as u8;
                    }
                    mb.cbp |= value << (5 - n);
                }
            }
            if mb.intra {
                self.ac_pred = br.bit() != 0;
            } else {
                let (px, py) = self.pred_motion();
                let index = self.header.mv_table;
                let symbol = tables.mv[index].decode(br)? as usize;
                let (mut x, mut y) = tables.mv_values[index][symbol];
                if (x, y) == (0, 0) {
                    x = br.bits(6) as u8;
                    y = br.bits(6) as u8;
                }
                mb.mv = [
                    wrap_mv(i32::from(x) + i32::from(px) - 32),
                    wrap_mv(i32::from(y) + i32::from(py) - 32),
                ];
            }
        } else {
            let v2 = self.version == Version::V2;
            if p {
                let code = if v2 {
                    tables.v2_mb_type.decode(br)?
                } else {
                    tables.inter_mcbpc.decode(br)?
                };
                if code > 7 {
                    return None;
                }
                mb.intra = code & 4 != 0;
                mb.cbp = code & 3;
            } else {
                mb.intra = true;
                mb.cbp = if v2 {
                    tables.v2_intra_cbpc.decode(br)?
                } else {
                    tables.intra_mcbpc.decode(br)?
                };
                if mb.cbp > 3 {
                    return None;
                }
            }
            if !mb.intra {
                let cbpy = tables.cbpy.decode(br)?;
                mb.cbp |= cbpy << 2;
                if !v2 || mb.cbp & 3 != 3 {
                    mb.cbp ^= 0x3c;
                }
                let (px, py) = self.pred_motion();
                let mx = decode_v2_motion(br, px)?;
                let my = decode_v2_motion(br, py)?;
                mb.mv = [mx, my];
            } else if v2 {
                self.ac_pred = br.bit() != 0;
                mb.cbp |= tables.cbpy.decode(br)? << 2;
            } else {
                self.ac_pred = false;
                mb.cbp |= tables.cbpy.decode(br)? << 2;
                if p {
                    mb.cbp ^= 0x3c;
                }
            }
        }
        for n in 0..6 {
            let coded = (mb.cbp >> (5 - n)) & 1 != 0;
            mb.last[n] = self.decode_block(br, &mut mb.blocks[n], n, coded, mb.intra)?;
        }
        self.store_mv(&mb);
        Some(mb)
    }

    fn store_mv(&mut self, mb: &Mb) {
        let frame = self.picture.frame_mut();
        let value = if mb.intra { [0, 0] } else { mb.mv };
        for i in 0..4 {
            let index = frame.mv_index(self.mb_x * 2 + (i & 1), self.mb_y * 2 + (i >> 1));
            frame.mv[index] = value;
        }
    }

    /// H.263 median prediction of the 16x16 vector; slices start at column 0.
    fn pred_motion(&mut self) -> (i16, i16) {
        let frame = self.picture.frame_mut();
        let bx = (self.mb_x * 2) as isize;
        let by = (self.mb_y * 2) as isize;
        let a = frame.mv_at(bx - 1, by);
        if self.first_slice_line {
            if self.mb_x == 0 {
                return (0, 0);
            }
            return (a[0], a[1]);
        }
        let b = frame.mv_at(bx, by - 1);
        let c = frame.mv_at(bx + 2, by - 1);
        (median(a[0], b[0], c[0]), median(a[1], b[1], c[1]))
    }

    /// Quantized DC level and the prediction direction (0 left, 1 top).
    fn decode_dc(&mut self, br: &mut Bits<'_>, n: usize) -> Option<(i32, i32)> {
        let tables = &*TABLES;
        let chroma = usize::from(n >= 4);
        let mut level = if self.version == Version::V3 {
            let magnitude = tables.dc[self.header.dc_table][chroma].decode(br)?;
            if magnitude == DC_ESCAPE {
                let value = br.bits(8) as i32;
                if br.bit() != 0 { -value } else { value }
            } else if magnitude != 0 && br.bit() != 0 {
                -(magnitude as i32)
            } else {
                magnitude as i32
            }
        } else {
            tables.v2_dc[chroma].decode(br)? as i32 - 256
        };
        if self.version == Version::V1 {
            let i = if n < 4 { 0 } else { n - 3 };
            level += self.last_dc[i];
            self.last_dc[i] = level;
            return Some((level, -1));
        }
        let scale = if n < 4 { self.y_scale } else { self.c_scale };
        let xy = self.index(n);
        let (values, stride) = if n < 4 {
            (&mut self.dc_luma, self.luma_stride)
        } else {
            (&mut self.dc_chroma[n - 4], self.chroma_stride)
        };
        let mut a = i32::from(values[xy - 1]);
        let mut b = i32::from(values[xy - 1 - stride]);
        let mut c = i32::from(values[xy - stride]);
        if self.first_slice_line && n & 2 == 0 {
            b = 1024;
            c = 1024;
        }
        let half = scale >> 1;
        a = div_scale(a + half, scale);
        b = div_scale(b + half, scale);
        c = div_scale(c + half, scale);
        let (pred, dir) = if (a - b).abs() <= (b - c).abs() {
            (c, 1)
        } else {
            (a, 0)
        };
        level += pred;
        values[xy] = level.wrapping_mul(scale) as i16;
        Some((level, dir))
    }

    /// Returns the last coefficient position, -1 for an empty inter block.
    fn decode_block(
        &mut self,
        br: &mut Bits<'_>,
        block: &mut [i16; 64],
        n: usize,
        coded: bool,
        intra: bool,
    ) -> Option<i32> {
        let tables = &*TABLES;
        let qscale = self.header.qscale;
        let (qmul, qadd, mut i, rl, run_diff, scan, dir);
        if intra {
            let (level, direction) = self.decode_dc(br, n)?;
            let scale = if n < 4 { self.y_scale } else { self.c_scale };
            if level > 256 * scale {
                return None;
            }
            block[0] = level as i16;
            dir = direction;
            i = 0;
            if !coded {
                self.pred_ac(block, n, dir);
                return Some(i);
            }
            qmul = 1;
            qadd = 0;
            rl = if n < 4 {
                &tables.rl[self.header.rl_luma]
            } else {
                &tables.rl[3 + self.header.rl_chroma]
            };
            run_diff = 0;
            scan = if self.ac_pred {
                if dir == 0 {
                    &crate::tables::ALTERNATE_VERTICAL
                } else {
                    &crate::tables::ALTERNATE_HORIZONTAL
                }
            } else {
                &crate::tables::ZIGZAG
            };
        } else {
            if !coded {
                return Some(-1);
            }
            dir = -1;
            qmul = qscale << 1;
            qadd = (qscale - 1) | 1;
            i = -1;
            rl = &tables.rl[3 + self.header.rl_luma];
            run_diff = i32::from(self.version != Version::V2);
            scan = &crate::tables::ZIGZAG;
        }
        let v1 = self.version == Version::V1;
        loop {
            let (mut run, mut level) = rl.symbol(br, qmul, qadd);
            if level == 0 {
                // Escape: 1 = level offset, 01 = run offset, 00 = fixed length.
                if v1 || br.peek(1) == 0 {
                    if v1 || br.peek(2) == 0 {
                        if !v1 {
                            br.skip(2);
                        }
                        let last = br.bit();
                        run = br.bits(6) as i32;
                        level = br.sbits(8);
                        level = if level > 0 {
                            level * qmul + qadd
                        } else {
                            level * qmul - qadd
                        };
                        i += run + 1;
                        if last != 0 {
                            i += 192;
                        }
                    } else {
                        br.skip(2);
                        (run, level) = rl.symbol(br, qmul, qadd);
                        i += run + rl.max_run(run, level / qmul) + run_diff;
                        if br.bit() != 0 {
                            level = -level;
                        }
                    }
                } else {
                    br.skip(1);
                    (run, level) = rl.symbol(br, qmul, qadd);
                    i += run;
                    level += rl.max_level(run) * qmul;
                    if br.bit() != 0 {
                        level = -level;
                    }
                }
            } else {
                i += run;
                if br.bit() != 0 {
                    level = -level;
                }
            }
            if i > 62 {
                i -= 192;
                if i & !63 != 0 {
                    // The reference keeps the block when the stream has not
                    // run out, dropping the overshooting coefficient.
                    if (br.position() as isize) <= (br_len(br) * 8) as isize {
                        i = 63;
                        break;
                    }
                    return None;
                }
                block[scan[i as usize] as usize] = level as i16;
                break;
            }
            block[scan[i as usize] as usize] = level as i16;
        }
        if intra {
            self.pred_ac(block, n, dir);
        }
        Some(i)
    }

    /// MPEG-4 AC prediction from the DC direction, then the block's first
    /// row and column are kept for its neighbours. Quantizers never differ
    /// inside a picture, so no rescaling.
    fn pred_ac(&mut self, block: &mut [i16; 64], n: usize, dir: i32) {
        let xy = self.index(n);
        let (values, stride) = if n < 4 {
            (&mut self.ac_luma, self.luma_stride)
        } else {
            (&mut self.ac_chroma[n - 4], self.chroma_stride)
        };
        if self.ac_pred {
            if dir == 0 {
                let left = values[xy - 1];
                for i in 1..8 {
                    block[i << 3] = block[i << 3].wrapping_add(left[i]);
                }
            } else {
                let top = values[xy - stride];
                for i in 1..8 {
                    block[i] = block[i].wrapping_add(top[i + 8]);
                }
            }
        }
        let own = &mut values[xy];
        for i in 1..8 {
            own[i] = block[i << 3];
            own[i + 8] = block[i];
        }
    }

    fn reconstruct(&mut self, mb: &Mb, reference: Option<&Frame>) {
        let (mb_x, mb_y) = (self.mb_x, self.mb_y);
        if !mb.intra {
            let reference = reference.expect("P pictures always have a reference");
            let mvs = [mb.mv; 4];
            self.picture.motion(
                reference,
                mb_x,
                mb_y,
                &mvs,
                false,
                false,
                self.header.no_rounding,
                None,
                false,
            );
        }
        let qmul = self.header.qscale << 1;
        let qadd = (self.header.qscale - 1) | 1;
        let frame = self.picture.frame_mut();
        for n in 0..6 {
            let (plane, offset, stride) = block_target(frame, mb_x, mb_y, n);
            let mut block = mb.blocks[n];
            if mb.intra {
                let scale = if n < 4 { self.y_scale } else { self.c_scale };
                block[0] = i32::from(block[0]).wrapping_mul(scale) as i16;
                for value in &mut block[1..] {
                    let level = i32::from(*value);
                    if level != 0 {
                        *value = if level < 0 {
                            (level * qmul - qadd) as i16
                        } else {
                            (level * qmul + qadd) as i16
                        };
                    }
                }
                idct::put(&mut block, &mut plane_mut(frame, plane)[offset..], stride);
            } else if mb.last[n] >= 0 {
                idct::add(&mut block, &mut plane_mut(frame, plane)[offset..], stride);
            }
        }
    }

    /// Macroblocks after a damaged one copy the reference (I pictures keep
    /// the mid-gray they never reached).
    fn conceal(&mut self, reference: &Frame) {
        let total = self.mb_width * self.mb_height;
        let frame = self.picture.frame_mut();
        for index in self.decoded..total {
            let mb_x = index % self.mb_width;
            let mb_y = index / self.mb_width;
            for n in [0, 1, 2, 3, 4, 5] {
                let (plane, offset, stride) = block_target(frame, mb_x, mb_y, n);
                let source = match plane {
                    0 => &reference.y,
                    1 => &reference.u,
                    _ => &reference.v,
                };
                let target = plane_mut(frame, plane);
                for row in 0..8 {
                    let at = offset + row * stride;
                    target[at..at + 8].copy_from_slice(&source[at..at + 8]);
                }
            }
        }
    }
}

fn br_len(br: &Bits<'_>) -> usize {
    br.byte_len()
}

fn block_target(frame: &Frame, mb_x: usize, mb_y: usize, n: usize) -> (usize, usize, usize) {
    if n < 4 {
        let stride = frame.stride();
        (
            0,
            (mb_y * 16 + (n >> 1) * 8) * stride + mb_x * 16 + (n & 1) * 8,
            stride,
        )
    } else {
        let stride = frame.cstride();
        (n - 3, mb_y * 8 * stride + mb_x * 8, stride)
    }
}

fn plane_mut(frame: &mut Frame, plane: usize) -> &mut [u8] {
    match plane {
        0 => &mut frame.y,
        1 => &mut frame.u,
        _ => &mut frame.v,
    }
}

fn median(a: i16, b: i16, c: i16) -> i16 {
    a.max(b).min(a.min(b).max(c))
}

/// Motion vectors live in [-63, 63] half pels and wrap, not exactly modulo.
fn wrap_mv(value: i32) -> i16 {
    (if value <= -64 {
        value + 64
    } else if value >= 64 {
        value - 64
    } else {
        value
    }) as i16
}

/// H.263 motion VLC with twice its range, versions 1 and 2.
fn decode_v2_motion(br: &mut Bits<'_>, pred: i16) -> Option<i16> {
    let code = TABLES.h263_mv.decode(br)? as i32;
    if code == 0 {
        return Some(pred);
    }
    let value = if br.bit() != 0 { -code } else { code };
    Some(wrap_mv(value + i32::from(pred)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reciprocal_division_matches_the_reference() {
        for scale in [8, 9, 10, 13, 22, 39] {
            for x in 0..4096 {
                assert_eq!(div_scale(x, scale), x / scale, "{x}/{scale}");
            }
        }
        // Negative values round down, and an exact multiple of a scale that
        // is not a power of two lands one lower.
        assert_eq!(div_scale(-8, 8), -1);
        assert_eq!(div_scale(-10, 10), -2);
    }

    #[test]
    fn v2_dc_codes_are_a_prefix_code() {
        for sizes in [&crate::tables::DC_LUM, &crate::tables::DC_CHROM] {
            let codes = v2_dc_codes(sizes);
            let vlc = LongVlc::new(&codes);
            for (symbol, &(code, len)) in codes.iter().enumerate() {
                let aligned = (u64::from(code) << (64 - u32::from(len))).to_be_bytes();
                let mut br = Bits::new(&aligned);
                assert_eq!(vlc.decode(&mut br), Some(symbol as u32));
                assert_eq!(br.position(), usize::from(len));
            }
        }
    }

    #[test]
    fn tables_shared_with_vc1_match_smpte_421m() {
        // VC-1 inherited the DC differential, intra CBPCY and the four
        // Microsoft AC coding sets; rpv-vc1 transcribed them from SMPTE 421M.
        for t in 0..2 {
            for c in 0..2 {
                assert_eq!(tables::DC[t][c], rpv_vc1::tables::DC_TABLES[t][c]);
            }
        }
        let mb_i: Vec<(u32, u8)> = widen(&tables::MB_I);
        assert_eq!(mb_i, rpv_vc1::tables::MB_I_TABLE.to_vec());
        // SMPTE 421M coding sets: 0 high motion intra, 1 high motion inter,
        // 2 low motion intra, 3 low motion inter.
        let sets = [
            (
                2,
                &tables::RL_INTRA_LOW[..],
                tables::RL_INTRA_LOW_ESCAPE,
                tables::RL_INTRA_LOW_LAST,
            ),
            (
                0,
                &tables::RL_INTRA_HIGH[..],
                tables::RL_INTRA_HIGH_ESCAPE,
                tables::RL_INTRA_HIGH_LAST,
            ),
            (
                3,
                &tables::RL_INTER_LOW[..],
                tables::RL_INTER_LOW_ESCAPE,
                tables::RL_INTER_LOW_LAST,
            ),
            (
                1,
                &tables::RL_INTER_HIGH[..],
                tables::RL_INTER_HIGH_ESCAPE,
                tables::RL_INTER_HIGH_LAST,
            ),
        ];
        use rpv_vc1::acdata;
        for (set, table, escape, last) in sets {
            let n = table.len();
            assert_eq!(acdata::AC_SIZES[set], n + 1);
            assert_eq!(acdata::LAST_DECODE[set], last);
            for (index, &(code, len, run, level)) in table.iter().enumerate() {
                assert_eq!(acdata::AC_TABLES[set][index], (u32::from(code), len));
                assert_eq!(acdata::INDEX_DECODE[set][index], (run, level as u8));
            }
            assert_eq!(acdata::AC_TABLES[set][n], (u32::from(escape.0), escape.1));
        }
    }

    #[test]
    fn header_rejects_pictures_too_small_for_their_macroblocks() {
        let mut decoder = Decoder::new(Version::V3, 640, 480).unwrap();
        let packet = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: false,
            data: vec![0; 4],
        };
        decoder.send(&packet).unwrap();
        assert!(decoder.receive().unwrap().is_none());
    }
}
