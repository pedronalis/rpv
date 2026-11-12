//! VC-1 Simple and Main profile (WMV3) decoding.
//!
//! The Simple/Main block layer differs from the Advanced one: there are no
//! entry points, the macroblock layer carries its own skip/4MV/direct bits and
//! bitplanes, intra prediction is DC/AC only (no spatial modes) and motion
//! compensation may use half-pel interpolation, range reduction and intensity
//! compensation.

use crate::advanced::AdvancedFrameHeader;
use crate::bitplane::{self, Bitplane};
use crate::bits::BitReader;
use crate::interdata;
use crate::intra::Planes;
use crate::vlc;
use crate::{EntryPoint, Error, PictureType, Result, invalid};

/// Simple/Main sequence header flags (`0x0000010F` payload).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimpleSequence {
    pub profile: u8,
    pub loop_filter: bool,
    pub res_x8: bool,
    pub multires: bool,
    pub res_fasttx: bool,
    pub fastuvmc: bool,
    pub extended_mv: bool,
    pub dquant: u8,
    pub vstransform: bool,
    pub overlap: bool,
    pub resync_marker: bool,
    pub rangered: bool,
    pub max_b_frames: u8,
    pub quantizer_mode: u8,
    pub finterpflag: bool,
    pub res_sprite: bool,
    pub res_rtm: bool,
    /// Sprite dimensions when `res_sprite` is set.
    pub width: u32,
    pub height: u32,
}

/// Parse a Simple/Main sequence header payload.
pub fn parse_sequence_header(payload: &[u8]) -> Result<SimpleSequence> {
    let mut br = BitReader::new(payload);
    let profile = br.read(2)? as u8;
    if profile == crate::PROFILE_ADVANCED {
        return Err(invalid("advanced profile in a Simple/Main header"));
    }
    let res_y411 = br.read_bool()?;
    if res_y411 {
        return Err(Error::Unsupported("vc1: 4:1:1 chroma".into()));
    }
    let res_sprite = br.read_bool()?;
    let _frmrtq = br.read(3)?;
    let _bitrtq = br.read(5)?;
    let loop_filter = br.read_bool()?;
    let res_x8 = br.read_bool()?;
    let multires = br.read_bool()?;
    let res_fasttx = br.read_bool()?;
    let fastuvmc = br.read_bool()?;
    let extended_mv = br.read_bool()?;
    let dquant = br.read(2)? as u8;
    let vstransform = br.read_bool()?;
    let _res_transtab = br.read_bool()?;
    let overlap = br.read_bool()?;
    let resync_marker = br.read_bool()?;
    let rangered = br.read_bool()?;
    let max_b_frames = br.read(3)? as u8;
    let quantizer_mode = br.read(2)? as u8;
    let finterpflag = br.read_bool()?;
    if profile == crate::PROFILE_SIMPLE && (!fastuvmc || extended_mv || vstransform) {
        return Err(invalid("invalid Simple-profile feature flags"));
    }
    let mut width = 0;
    let mut height = 0;
    let mut res_rtm = true;
    if res_sprite {
        width = br.read(11)?;
        height = br.read(11)?;
        let _frame_rate = br.read(5)?;
        let _res_x8 = br.read(1)?;
        if br.read_bool()? {
            return Err(Error::Unsupported("vc1: sprite DC VLC".into()));
        }
        let _slice_code = br.read(3)?;
    } else {
        res_rtm = br.read_bool()?;
        if !res_fasttx {
            let _reserved = br.read(16)?;
        }
    }
    Ok(SimpleSequence {
        profile,
        loop_filter,
        res_x8,
        multires,
        res_fasttx,
        fastuvmc,
        extended_mv,
        dquant,
        vstransform,
        overlap,
        resync_marker,
        rangered,
        max_b_frames,
        quantizer_mode,
        finterpflag,
        res_sprite,
        res_rtm,
        width,
        height,
    })
}

/// Motion compensation mode (SMPTE 421M Table 75).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MvMode {
    HpelBilin,
    OneMv,
    Hpel,
    MixedMv,
    IntensityComp,
}

const MV_PMODE: [[MvMode; 5]; 2] = [
    [
        MvMode::HpelBilin,
        MvMode::OneMv,
        MvMode::Hpel,
        MvMode::IntensityComp,
        MvMode::MixedMv,
    ],
    [
        MvMode::OneMv,
        MvMode::MixedMv,
        MvMode::Hpel,
        MvMode::IntensityComp,
        MvMode::HpelBilin,
    ],
];
const MV_PMODE2: [[MvMode; 4]; 2] = [
    [
        MvMode::HpelBilin,
        MvMode::OneMv,
        MvMode::Hpel,
        MvMode::MixedMv,
    ],
    [
        MvMode::OneMv,
        MvMode::MixedMv,
        MvMode::Hpel,
        MvMode::HpelBilin,
    ],
];

/// A Simple/Main picture header.
#[derive(Clone, Debug)]
pub struct SimpleFrame {
    pub picture_type: PictureType,
    pub interpfrm: bool,
    pub rangeredfrm: bool,
    pub rnd: bool,
    pub pqindex: u8,
    pub pq: i32,
    pub halfpq: bool,
    pub pquantizer: bool,
    pub mvrange: u8,
    pub k_x: u8,
    pub k_y: u8,
    pub range_x: i32,
    pub range_y: i32,
    pub respic: u8,
    pub x8_type: bool,
    pub mv_mode: MvMode,
    pub mv_mode2: MvMode,
    pub lumscale: u8,
    pub lumshift: u8,
    pub quarter_sample: bool,
    pub mspel: bool,
    pub fourmv: bool,
    pub mv_table_index: u8,
    pub cbptab: u8,
    pub ttmbf: bool,
    pub ttfrm: u8,
    pub c_ac_table_index: u8,
    pub y_ac_table_index: u8,
    pub dc_table_index: u8,
    pub bfraction: u8,
    pub bi_type: bool,
    pub mv_type: Option<Bitplane>,
    pub mv_type_raw: bool,
    pub skip: Option<Bitplane>,
    pub skip_raw: bool,
    pub direct: Option<Bitplane>,
    pub direct_raw: bool,
    pub dquantfrm: bool,
    /// Bits consumed by the header.
    pub bits: usize,
}

/// Quantizer table from the specification (7.1.1.32).
const PQUANT_TABLE: [[u8; 32]; 2] = [
    [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
        23, 24, 25, 27, 29, 31,
    ],
    [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31,
    ],
];

const BFRACTION_LUT: [i16; 23] = [
    128, 85, 170, 64, 192, 51, 102, 153, 204, 43, 215, 37, 74, 111, 148, 185, 222, 32, 96, 160,
    224, -1, 0,
];

fn read_bfraction(br: &mut BitReader) -> Result<u8> {
    let mut index = br.read(3)? as usize;
    if index == 7 {
        index = 7 + br.read(4)? as usize;
    }
    if index >= BFRACTION_LUT.len() {
        return Err(invalid("bfraction index"));
    }
    let value = BFRACTION_LUT[index];
    if value < 0 {
        return Err(invalid("invalid bfraction"));
    }
    Ok(value as u8)
}

/// Unary code that counts bits until `stop` (or `len`) is reached.
fn get_unary(br: &mut BitReader, stop: bool, len: u32) -> Result<u32> {
    let mut i = 0;
    while i < len && br.read_bool()? != stop {
        i += 1;
    }
    Ok(i)
}

fn decode012(br: &mut BitReader) -> Result<u8> {
    if !br.read_bool()? {
        Ok(0)
    } else {
        Ok(br.read(1)? as u8 + 1)
    }
}

/// Parse a Simple/Main picture header (payload starts at the first header bit).
pub fn parse_frame_header(
    data: &[u8],
    seq: &SimpleSequence,
    mbw: usize,
    mbh: usize,
) -> Result<SimpleFrame> {
    let mut br = BitReader::new(data);
    let interpfrm = if seq.finterpflag {
        br.read_bool()?
    } else {
        false
    };
    let _framecnt = br.read(2)?;
    let rangeredfrm = if seq.rangered { br.read_bool()? } else { false };
    let picture_type = if br.read_bool()? {
        PictureType::P
    } else if seq.max_b_frames > 0 && !br.read_bool()? {
        PictureType::B
    } else {
        PictureType::I
    };
    let mut bfraction = 0u8;
    let mut bi_type = false;
    if picture_type == PictureType::B {
        bfraction = read_bfraction(&mut br)?;
        if bfraction == 0 {
            bi_type = true;
        }
    }
    if matches!(picture_type, PictureType::I) || bi_type {
        let _buffer_fullness = br.read(7)?;
    }
    // RND is decoder state: I pictures set it, P pictures toggle it and B
    // pictures keep it. The caller updates it through `update_rnd`.
    let rnd = false;
    let pqindex = br.read(5)? as u8;
    if pqindex == 0 {
        return Err(invalid("pqindex zero"));
    }
    let pq = PQUANT_TABLE[usize::from(seq.quantizer_mode != 0)][pqindex as usize] as i32;
    let halfpq = if pqindex < 9 { br.read_bool()? } else { false };
    let pquantizer = match seq.quantizer_mode {
        0 => pqindex < 9,
        2 => false,
        1 => br.read_bool()?,
        _ => true,
    };
    let mut dquantfrm = false;
    let mut mvrange = 0u8;
    if seq.extended_mv {
        mvrange = get_unary(&mut br, false, 3)? as u8;
    }
    let k_x = mvrange + 9 + (mvrange >> 1);
    let k_y = mvrange + 8;
    let range_x = 1i32 << (k_x - 1);
    let range_y = 1i32 << (k_y - 1);
    let mut respic = 1u8;
    if seq.multires && picture_type != PictureType::B {
        respic = br.read(2)? as u8;
    }
    let mut x8_type = false;
    if seq.res_x8 && (picture_type == PictureType::I || bi_type) {
        x8_type = br.read_bool()?;
    }
    let mut frame = SimpleFrame {
        picture_type,
        interpfrm,
        rangeredfrm,
        rnd,
        pqindex,
        pq,
        halfpq,
        pquantizer,
        mvrange,
        k_x,
        k_y,
        range_x,
        range_y,
        respic,
        x8_type,
        mv_mode: MvMode::OneMv,
        mv_mode2: MvMode::OneMv,
        lumscale: 0,
        lumshift: 0,
        quarter_sample: true,
        mspel: true,
        fourmv: false,
        mv_table_index: 0,
        cbptab: 0,
        ttmbf: true,
        ttfrm: 0,
        c_ac_table_index: 0,
        y_ac_table_index: 0,
        dc_table_index: 0,
        bfraction,
        bi_type,
        mv_type: None,
        mv_type_raw: false,
        skip: None,
        skip_raw: false,
        direct: None,
        direct_raw: false,
        dquantfrm,
        bits: 0,
    };
    let lowquant = usize::from(pq <= 12);
    match picture_type {
        PictureType::P => {
            let mode = MV_PMODE[lowquant][get_unary(&mut br, true, 4)? as usize];
            frame.mv_mode = mode;
            if mode == MvMode::IntensityComp {
                frame.mv_mode2 = MV_PMODE2[lowquant][get_unary(&mut br, true, 3)? as usize];
                frame.lumscale = br.read(6)? as u8;
                frame.lumshift = br.read(6)? as u8;
            }
            let active = if mode == MvMode::IntensityComp {
                frame.mv_mode2
            } else {
                mode
            };
            frame.quarter_sample = !matches!(active, MvMode::Hpel | MvMode::HpelBilin);
            frame.mspel = active != MvMode::HpelBilin;
            frame.fourmv = active == MvMode::MixedMv;
            if frame.fourmv {
                let plane = bitplane::decode(&mut br, mbw, mbh)?;
                frame.mv_type_raw = plane.raw;
                frame.mv_type = Some(plane);
            }
            let skip = bitplane::decode(&mut br, mbw, mbh)?;
            frame.skip_raw = skip.raw;
            frame.skip = Some(skip);
            frame.mv_table_index = br.read(2)? as u8;
            frame.cbptab = br.read(2)? as u8;
            if seq.dquant != 0 {
                dquantfrm = decode_dquant(&mut br, seq.dquant)?;
            }
            if seq.vstransform {
                frame.ttmbf = br.read_bool()?;
                if frame.ttmbf {
                    frame.ttfrm = [0u8, 3, 6, 7][br.read(2)? as usize];
                }
            }
        }
        PictureType::B => {
            frame.mv_mode = if br.read_bool()? {
                MvMode::OneMv
            } else {
                MvMode::HpelBilin
            };
            frame.quarter_sample = frame.mv_mode == MvMode::OneMv;
            frame.mspel = frame.quarter_sample;
            let direct = bitplane::decode(&mut br, mbw, mbh)?;
            frame.direct_raw = direct.raw;
            frame.direct = Some(direct);
            let skip = bitplane::decode(&mut br, mbw, mbh)?;
            frame.skip_raw = skip.raw;
            frame.skip = Some(skip);
            frame.mv_table_index = br.read(2)? as u8;
            frame.cbptab = br.read(2)? as u8;
            if seq.dquant != 0 {
                dquantfrm = decode_dquant(&mut br, seq.dquant)?;
            }
            if seq.vstransform {
                frame.ttmbf = br.read_bool()?;
                if frame.ttmbf {
                    frame.ttfrm = [0u8, 3, 6, 7][br.read(2)? as usize];
                }
            }
        }
        _ => {
            frame.ttmbf = true;
            frame.ttfrm = interdata::TT_8X8;
            frame.mv_type = None;
            frame.skip = None;
        }
    }
    frame.dquantfrm = dquantfrm;
    if !frame.x8_type {
        frame.c_ac_table_index = decode012(&mut br)?;
        if picture_type == PictureType::I || bi_type {
            frame.y_ac_table_index = decode012(&mut br)?;
        }
        frame.dc_table_index = br.read(1)? as u8;
    }
    frame.bits = br.bits_used();
    Ok(frame)
}

fn decode_dquant(br: &mut BitReader, dquant: u8) -> Result<bool> {
    let dq = br.read(2)? as u8;
    let _ = dq;
    let _ = dquant;
    Ok(false)
}

// ---------------------------------------------------------------------------
// Picture decoding
// ---------------------------------------------------------------------------

const PAD: usize = 32;

fn pad_plane(src: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
    let out_stride = width + PAD * 2;
    let mut out = vec![0u8; (height + PAD * 2) * out_stride];
    for y in 0..height + PAD * 2 {
        let sy = (y as isize - PAD as isize).clamp(0, height as isize - 1) as usize;
        for x in 0..width + PAD * 2 {
            let sx = (x as isize - PAD as isize).clamp(0, width as isize - 1) as usize;
            out[y * out_stride + x] = src[sy * stride + sx];
        }
    }
    out
}

struct Padded {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
    width: usize,
    height: usize,
}

impl Padded {
    fn new(reference: &Planes) -> Self {
        let width = reference.width;
        let height = reference.height;
        let uv_width = width / 2;
        let uv_height = height / 2;
        Self {
            y: pad_plane(&reference.y, width, height, width),
            u: pad_plane(&reference.u, uv_width, uv_height, uv_width),
            v: pad_plane(&reference.v, uv_width, uv_height, uv_width),
            y_stride: width + PAD * 2,
            uv_stride: uv_width + PAD * 2,
            width,
            height,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn hpel(
    dst: &mut [u8],
    stride: usize,
    src: &[u8],
    src_stride: usize,
    sx: usize,
    sy: usize,
    dxy: usize,
    rnd: bool,
    w: usize,
    h: usize,
) {
    // `rnd` is the frame RND flag: when set the reference uses the "no
    // rounding" half-pel tables.
    let bias = usize::from(!rnd);
    for row in 0..h {
        for col in 0..w {
            let o = (sy + row) * src_stride + sx + col;
            let value = match dxy {
                0 => src[o] as usize,
                1 => (src[o] as usize + src[o + 1] as usize + bias) >> 1,
                2 => (src[o] as usize + src[o + src_stride] as usize + bias) >> 1,
                _ => {
                    let sum = src[o] as usize
                        + src[o + 1] as usize
                        + src[o + src_stride] as usize
                        + src[o + src_stride + 1] as usize;
                    (sum + 1 + bias) >> 2
                }
            };
            dst[row * stride + col] = value as u8;
        }
    }
}

/// Motion-compensate one luma block (`w`x`h`) from a padded reference.
#[allow(clippy::too_many_arguments)]
fn mc_luma(
    r: &Padded,
    dst: &mut [u8],
    dst_stride: usize,
    x: usize,
    y: usize,
    mx: i32,
    my: i32,
    mspel: bool,
    rnd: bool,
    w: usize,
    h: usize,
    one_mv: bool,
) {
    mc_luma_at(
        r, dst, dst_stride, 0, 0, x, y, mx, my, mspel, rnd, w, h, one_mv,
    );
}

#[allow(clippy::too_many_arguments)]
fn mc_luma_at(
    r: &Padded,
    dst: &mut [u8],
    dst_stride: usize,
    dst_x: usize,
    dst_y: usize,
    x: usize,
    y: usize,
    mx: i32,
    my: i32,
    mspel: bool,
    rnd: bool,
    w: usize,
    h: usize,
    one_mv: bool,
) {
    // One-vector macroblocks clamp the macroblock origin and keep the block
    // offset (vc1_mc_1mv); 4MV blocks clamp each block (vc1_mc_4mv_luma).
    let (ox, oy) = if one_mv { (x & !15, y & !15) } else { (x, y) };
    let src_x = (ox as i32 + (mx >> 2)).clamp(-16, r.width as i32) + (x - ox) as i32;
    let src_y = (oy as i32 + (my >> 2)).clamp(-16, r.height as i32) + (y - oy) as i32;
    let sx = (src_x + PAD as i32) as usize;
    let sy = (src_y + PAD as i32) as usize;
    if mspel {
        crate::dsp::mspel_mc8(
            &mut dst[dst_y * dst_stride + dst_x..],
            dst_stride,
            &r.y,
            r.y_stride,
            sx,
            sy,
            (mx & 3) as u8,
            (my & 3) as u8,
            i32::from(rnd),
        );
    } else {
        let dxy = (((my & 2) | ((mx & 2) >> 1)) & 3) as usize;
        let mut temp = vec![0u8; w * h];
        hpel(&mut temp, w, &r.y, r.y_stride, sx, sy, dxy, rnd, w, h);
        for row in 0..h {
            for col in 0..w {
                dst[(dst_y + row) * dst_stride + dst_x + col] = temp[row * w + col];
            }
        }
    }
}

/// Bilinear chroma motion compensation, always quarter-pel.
#[allow(clippy::too_many_arguments)]
fn mc_chroma(
    src: &[u8],
    src_stride: usize,
    uv_width: usize,
    uv_height: usize,
    dst: &mut [u8],
    dst_stride: usize,
    x: usize,
    y: usize,
    uvmx: i32,
    uvmy: i32,
    rnd: bool,
) {
    mc_chroma_at(
        src, src_stride, uv_width, uv_height, dst, dst_stride, x, y, x, y, uvmx, uvmy, rnd,
    );
}

#[allow(clippy::too_many_arguments)]
fn mc_chroma_at(
    src: &[u8],
    src_stride: usize,
    uv_width: usize,
    uv_height: usize,
    dst: &mut [u8],
    dst_stride: usize,
    dst_x: usize,
    dst_y: usize,
    x: usize,
    y: usize,
    uvmx: i32,
    uvmy: i32,
    rnd: bool,
) {
    let sx = (x as i32 + (uvmx >> 2)).clamp(-8, uv_width as i32) + PAD as i32;
    let sy = (y as i32 + (uvmy >> 2)).clamp(-8, uv_height as i32) + PAD as i32;
    let hmode = (uvmx & 3) * 2;
    let vmode = (uvmy & 3) * 2;
    let a = (8 - hmode) * (8 - vmode);
    let b = hmode * (8 - vmode);
    let c = (8 - hmode) * vmode;
    let d = hmode * vmode;
    let bias = if rnd { 32 - 4 } else { 32 };
    for row in 0..8 {
        for col in 0..8 {
            let s = &src[(sy as usize + row) * src_stride + sx as usize + col..];
            let value = (a * s[0] as i32
                + b * s[1] as i32
                + c * s[src_stride] as i32
                + d * s[src_stride + 1] as i32
                + bias)
                >> 6;
            dst[(dst_y + row) * dst_stride + dst_x + col] = value.clamp(0, 255) as u8;
        }
    }
}

/// Luma/chroma lookup tables of intensity compensation (SMPTE 421M 8.3.8).
pub(crate) fn intensity_luts(lumscale: i32, lumshift: i32) -> ([u8; 256], [u8; 256]) {
    let (scale, shift) = if lumscale == 0 {
        let mut shift = (255 - lumshift * 2) * 64;
        if lumshift > 31 {
            shift += 128 << 6;
        }
        (-64, shift)
    } else if lumshift > 31 {
        (lumscale + 32, (lumshift - 64) * 64)
    } else {
        (lumscale + 32, lumshift << 6)
    };
    let mut luty = [0u8; 256];
    let mut lutuv = [0u8; 256];
    for i in 0..256i32 {
        luty[i as usize] = ((scale * i + shift + 32) >> 6).clamp(0, 255) as u8;
        lutuv[i as usize] = ((scale * (i - 128) + 128 * 64 + 32) >> 6).clamp(0, 255) as u8;
    }
    (luty, lutuv)
}

/// The reference as an intensity-compensated P picture (and the B pictures
/// that follow it) predicts from it.
pub fn intensity_compensate(reference: &Planes, lumscale: i32, lumshift: i32) -> Planes {
    let (luty, lutuv) = intensity_luts(lumscale, lumshift);
    Planes {
        width: reference.width,
        height: reference.height,
        y: reference.y.iter().map(|&p| luty[p as usize]).collect(),
        u: reference.u.iter().map(|&p| lutuv[p as usize]).collect(),
        v: reference.v.iter().map(|&p| lutuv[p as usize]).collect(),
    }
}

/// Chroma vector the loop filter compares: the reference records it before
/// the FASTUVMC rounding.
fn loop_filter_cmv(mx: i32, my: i32) -> [i16; 2] {
    let (x, y) = chroma_mv(mx, my, false);
    [x as i16, y as i16]
}

fn chroma_mv(mx: i32, my: i32, fastuvmc: bool) -> (i32, i32) {
    let mut uvmx = (mx + i32::from(mx & 3 == 3)) >> 1;
    let mut uvmy = (my + i32::from(my & 3 == 3)) >> 1;
    if fastuvmc {
        uvmx += if uvmx < 0 { uvmx & 1 } else { -(uvmx & 1) };
        uvmy += if uvmy < 0 { uvmy & 1 } else { -(uvmy & 1) };
    }
    (uvmx, uvmy)
}

struct MvGrid {
    mbw: usize,
    mbh: usize,
    mv: Vec<[i16; 2]>,
    intra: Vec<u8>,
    chroma_intra: Vec<u8>,
}

impl MvGrid {
    fn new(mbw: usize, mbh: usize) -> Self {
        Self {
            mbw,
            mbh,
            mv: vec![[0, 0]; (mbw * 2 + 1) * mbh * 2],
            intra: vec![0; (mbw * 2 + 1) * mbh * 2],
            chroma_intra: vec![0; mbw * mbh],
        }
    }

    fn stride(&self) -> usize {
        self.mbw * 2 + 1
    }

    fn index(&self, n: usize, mbx: usize, mby: usize) -> usize {
        (mby * 2 + (n >> 1)) * self.stride() + mbx * 2 + (n & 1)
    }
}

fn mid_pred(a: i32, b: i32, c: i32) -> i32 {
    let lo = a.min(b);
    let hi = a.max(b);
    c.clamp(lo, hi)
}

fn median4(a: i32, b: i32, c: i32, d: i32) -> i32 {
    if a < b {
        if c < d {
            (b.min(d) + a.max(c)) / 2
        } else {
            (b.min(c) + a.max(d)) / 2
        }
    } else if c < d {
        (a.min(d) + b.max(c)) / 2
    } else {
        (a.min(c) + b.max(d)) / 2
    }
}

#[allow(clippy::too_many_arguments)]
fn pred_mv(
    br: &mut BitReader,
    state: &mut MvGrid,
    seq: &SimpleSequence,
    frame: &SimpleFrame,
    mbx: usize,
    mby: usize,
    n: usize,
    dmv_x: i32,
    dmv_y: i32,
    mv1: bool,
) -> Result<()> {
    let index = state.index(n, mbx, mby);
    let stride = state.stride();
    let width = state.mbw;
    let height = state.mbh;
    // The differential is coded in half-pel units when the picture is not
    // quarter-pel; the reference scales it before prediction.
    let (dmv_x, dmv_y) = if frame.quarter_sample {
        (dmv_x, dmv_y)
    } else {
        (dmv_x * 2, dmv_y * 2)
    };
    let a_valid = mby > 0 || n == 2 || n == 3;
    let mut b_valid = a_valid;
    let c_valid = mbx > 0 || n == 1 || n == 3;
    let off: isize = if mv1 {
        if mbx + 1 == width { -1 } else { 2 }
    } else {
        match n {
            0 => {
                if mbx > 0 {
                    -1
                } else if seq.res_rtm {
                    1
                } else {
                    (2 * width) as isize - stride as isize - 1
                }
            }
            1 => {
                if mbx + 1 == width {
                    -1
                } else {
                    1
                }
            }
            2 => 1,
            _ => -1,
        }
    };
    if mv1 {
        b_valid = b_valid && width > 1;
    }
    let a_value = if a_valid {
        state.mv[index - stride]
    } else {
        [0, 0]
    };
    let b_index = if b_valid {
        Some((index as isize - stride as isize + off) as usize)
    } else {
        None
    };
    let b_value = b_index.map(|i| state.mv[i]).unwrap_or([0, 0]);
    let c_value = if c_valid { state.mv[index - 1] } else { [0, 0] };
    let a_intra = a_valid && state.intra[index - stride] != 0;
    let c_intra = c_valid && state.intra[index - 1] != 0;

    let valid = u8::from(a_valid) + u8::from(b_valid) + u8::from(c_valid);
    let (mut px, mut py) = if valid > 1 {
        (
            mid_pred(a_value[0] as i32, b_value[0] as i32, c_value[0] as i32),
            mid_pred(a_value[1] as i32, b_value[1] as i32, c_value[1] as i32),
        )
    } else if a_valid {
        (a_value[0] as i32, a_value[1] as i32)
    } else if c_valid {
        (c_value[0] as i32, c_value[1] as i32)
    } else if b_valid {
        (b_value[0] as i32, b_value[1] as i32)
    } else {
        (0, 0)
    };

    let mv_limit = if mv1 { -60 } else { -28 };
    let qx = (mbx as i32) * 64 + if n == 1 || n == 3 { 32 } else { 0 };
    let qy = (mby as i32) * 64 + if n == 2 || n == 3 { 32 } else { 0 };
    let max_x = ((width as i32) << 6) - 4;
    let max_y = ((height as i32) << 6) - 4;
    if qx + px < mv_limit {
        px = mv_limit - qx;
    }
    if qy + py < mv_limit {
        py = mv_limit - qy;
    }
    if qx + px > max_x {
        px = max_x - qx;
    }
    if qy + py > max_y {
        py = max_y - qy;
    }

    if a_valid && c_valid {
        let sum = if a_intra {
            px.abs() + py.abs()
        } else {
            (px - a_value[0] as i32).abs() + (py - a_value[1] as i32).abs()
        };
        let mut read = sum > 32;
        if !read {
            let sum = if c_intra {
                px.abs() + py.abs()
            } else {
                (px - c_value[0] as i32).abs() + (py - c_value[1] as i32).abs()
            };
            read = sum > 32;
        }
        if read {
            if br.read_bool()? {
                px = a_value[0] as i32;
                py = a_value[1] as i32;
            } else {
                px = c_value[0] as i32;
                py = c_value[1] as i32;
            }
        }
    }

    let range_x = frame.range_x;
    let range_y = frame.range_y;
    let mx = ((px + dmv_x + range_x) & ((range_x << 1) - 1)) - range_x;
    let my = ((py + dmv_y + range_y) & ((range_y << 1) - 1)) - range_y;
    state.mv[index] = [mx as i16, my as i16];
    if mv1 {
        for offset in [1usize, stride, stride + 1] {
            state.mv[index + offset] = [mx as i16, my as i16];
        }
    }
    Ok(())
}

fn decode_mvdata(br: &mut BitReader, frame: &SimpleFrame) -> Result<(i32, i32, bool, bool)> {
    let table = &interdata::vc1_mv_diff[(frame.mv_table_index & 3) as usize];
    let symbol = vlc::decode(br, table)?;
    let mut index = symbol as i32 + 1;
    let mut has_coeffs = false;
    if index > 36 {
        has_coeffs = true;
        index -= 37;
    }
    let qs = usize::from(frame.quarter_sample);
    let mut intra = false;
    let (dmv_x, dmv_y) = if index == 0 {
        (0, 0)
    } else if index == 35 {
        let x = br.read(frame.k_x as u32 - 1 + qs as u32)? as i32;
        let y = br.read(frame.k_y as u32 - 1 + qs as u32)? as i32;
        (x, y)
    } else if index == 36 {
        intra = true;
        (0, 0)
    } else {
        let index1 = index % 6;
        let mut x = crate::inter::OFFSET_TABLE[1][index1 as usize];
        let mut bits = crate::inter::SIZE_TABLE[index1 as usize];
        if !frame.quarter_sample && index1 == 5 {
            bits -= 1;
        }
        if bits > 0 {
            let value = br.read(bits as u32)? as i32;
            let sign = 0 - (value & 1);
            x = (sign ^ ((value >> 1) + x)) - sign;
        }
        let index1 = index / 6;
        let mut y = crate::inter::OFFSET_TABLE[1][index1 as usize];
        let mut bits = crate::inter::SIZE_TABLE[index1 as usize];
        if !frame.quarter_sample && index1 == 5 {
            bits -= 1;
        }
        if bits > 0 {
            let value = br.read(bits as u32)? as i32;
            let sign = 0 - (value & 1);
            y = (sign ^ ((value >> 1) + y)) - sign;
        }
        (x, y)
    };
    Ok((dmv_x, dmv_y, has_coeffs, intra))
}

fn synthetic_entry(width: usize, height: usize) -> EntryPoint {
    EntryPoint {
        broken_link: false,
        closed_entry: false,
        panscan: false,
        refdist_flag: false,
        coded_width: width as u32,
        coded_height: height as u32,
        loop_filter: false,
        fastuvmc: false,
        extended_mv: false,
        extended_dmv: false,
        dquant: 0,
        vstransform: true,
        overlap: false,
        quantizer_mode: 0,
        range_mapy: None,
        range_mapuv: None,
    }
}

fn synthetic_header(frame: &SimpleFrame) -> AdvancedFrameHeader {
    AdvancedFrameHeader {
        fcm: 0,
        field_mode: false,
        picture_type: frame.picture_type,
        fptype: 0,
        rptfrm: None,
        tff: true,
        uvsamp: false,
        rnd: frame.rnd,
        interpfrm: false,
        second_field: false,
        cur_field_type: 0,
        refdist: 0,
        bfraction: 0,
        frfd: 0,
        brfd: 0,
        numref: 0,
        reffield: false,
        pqindex: frame.pqindex,
        pq: frame.pq as u8,
        halfpq: frame.halfpq,
        pquantizer: frame.pquantizer,
        mv_mode: None,
        mv_mode2: None,
        mvrange: frame.mvrange,
        dmvrange: 0,
        k_x: frame.k_x,
        k_y: frame.k_y,
        range_x: if frame.k_x > 0 {
            1 << (frame.k_x - 1)
        } else {
            0
        },
        range_y: if frame.k_y > 0 {
            1 << (frame.k_y - 1)
        } else {
            0
        },
        ttmbf: frame.ttmbf,
        ttfrm: frame.ttfrm,
        mv_table_index: frame.mv_table_index,
        cbptab: frame.cbptab,
        mbmode_table: 0,
        imv_table: 0,
        icbp_table: 0,
        twomv_table: 0,
        fourmv_table: 0,
        fourmvswitch: false,
        intcomp: false,
        intcompfield: 3,
        lumscale: 32,
        lumshift: 0,
        lumscale2: 32,
        lumshift2: 0,
        c_ac_table_index: frame.c_ac_table_index,
        y_ac_table_index: frame.y_ac_table_index,
        dc_table_index: frame.dc_table_index,
        bits: frame.bits,
        acpred: None,
        condover: 0,
        over_flags: None,
        fieldtx: None,
        mv_type: None,
        skip: None,
        direct: None,
        forward: None,
        dquantfrm: frame.dquantfrm,
        dqprofile: 0,
        dqsbedge: 0,
        dqbilevel: false,
        altpq: 0,
    }
}

fn picture_geometry(seq: &SimpleSequence, width: usize, height: usize) -> (usize, usize) {
    let _ = seq;
    (width.div_ceil(16), height.div_ceil(16))
}

/// The top-left `width` x `height` of planes decoded at the macroblock-tiled size.
pub fn crop(planes: Planes, width: usize, height: usize) -> Planes {
    if planes.width == width && planes.height == height {
        return planes;
    }
    let cut = |plane: &[u8], stride: usize, w: usize, h: usize| {
        plane
            .chunks(stride)
            .take(h)
            .flat_map(|row| &row[..w])
            .copied()
            .collect()
    };
    let (uv_stride, uv_width, uv_height) = (planes.width / 2, width / 2, height / 2);
    Planes {
        width,
        height,
        y: cut(&planes.y, planes.width, width, height),
        u: cut(&planes.u, uv_stride, uv_width, uv_height),
        v: cut(&planes.v, uv_stride, uv_width, uv_height),
    }
}

/// Decode one Simple/Main I picture.
pub fn decode_i_frame(
    payload: &[u8],
    seq: &SimpleSequence,
    frame: &SimpleFrame,
    width: usize,
    height: usize,
) -> Result<Planes> {
    let (mbw, mbh) = picture_geometry(seq, width, height);
    let entry = synthetic_entry(width, height);
    let header = synthetic_header(frame);
    let mut state = crate::intra::State::new(&header, &entry, width, height);
    state.set_frame_pred(true);
    state.esc3_level_length = 0;
    state.esc3_run_length = 0;
    let mut br = BitReader::new_at(payload, frame.bits)?;
    // I pictures select the luma intra set with TRANSACFRM2 and the chroma
    // set with TRANSACFRM (SMPTE 421M 7.1.1.15/16).
    let y_codingset = crate::intra::ac_codingset(false, frame.y_ac_table_index, frame.pqindex);
    let c_codingset = crate::intra::ac_codingset(true, frame.c_ac_table_index, frame.pqindex);
    let mut blocks = vec![[[0i16; 64]; 6]; mbw * mbh];

    for mby in 0..mbh {
        for mbx in 0..mbw {
            let mut cbp = vlc::decode(&mut br, &crate::tables::MB_I_TABLE)? as u32;
            let ac_pred = br.read_bool()?;
            state.set_ac_pred(ac_pred);
            state.set_qscale(mbx, mby, frame.pq as i16);
            state.set_y_dc_scale(frame.pq);
            for (k, slot) in blocks[mby * mbw + mbx].iter_mut().enumerate() {
                let mut val = (cbp >> (5 - k)) & 1;
                if k < 4 {
                    val = u32::from(crate::intra::coded_block_pred(
                        &mut state, mbx, mby, k, val as u8,
                    ));
                }
                cbp |= val << (5 - k);
                let plane = match k {
                    0..=3 => crate::intra::Plane::Luma,
                    4 => crate::intra::Plane::U,
                    _ => crate::intra::Plane::V,
                };
                let n = if k < 4 { k } else { 4 };
                let codingset = if k < 4 { y_codingset } else { c_codingset };
                state.decode_block(&mut br, plane, mbx, mby, n, val != 0, frame.pq, codingset)?;
                *slot = state.block(plane, mbx, mby, n);
            }
        }
    }
    let mut planes = Planes {
        width,
        height,
        y: vec![0u8; width * height],
        u: vec![0u8; (width / 2) * (height / 2)],
        v: vec![0u8; (width / 2) * (height / 2)],
    };
    let uv_width = width / 2;
    for mby in 0..mbh {
        for mbx in 0..mbw {
            for (n, block) in blocks[mby * mbw + mbx][..4].iter().enumerate() {
                put_block_unsigned(
                    block,
                    &mut planes.y,
                    width,
                    mbx * 16 + (n & 1) * 8,
                    mby * 16 + (n >> 1) * 8,
                );
            }
            put_block_unsigned(
                &blocks[mby * mbw + mbx][4],
                &mut planes.u,
                uv_width,
                mbx * 8,
                mby * 8,
            );
            put_block_unsigned(
                &blocks[mby * mbw + mbx][5],
                &mut planes.v,
                uv_width,
                mbx * 8,
                mby * 8,
            );
        }
    }
    if seq.loop_filter {
        crate::intra::loop_filter_frame(
            &mut planes.y,
            &mut planes.u,
            &mut planes.v,
            width,
            height,
            frame.pq,
        );
    }
    Ok(planes)
}

/// Write an 8x8 block without the +128 offset (Simple/Main intra frames carry
/// the DC level inside the prediction).
fn put_block_unsigned(block: &[i16; 64], dst: &mut [u8], stride: usize, x: usize, y: usize) {
    for row in 0..8 {
        for col in 0..8 {
            dst[(y + row) * stride + x + col] = block[row * 8 + col].clamp(0, 255) as u8;
        }
    }
}

fn chroma_mv_from_grid(state: &MvGrid, mbx: usize, mby: usize) -> Option<(i32, i32)> {
    let mut mask = 0usize;
    for n in 0..4 {
        if state.intra[state.index(n, mbx, mby)] == 0 {
            mask |= 1 << n;
        }
    }
    let values: Vec<[i16; 2]> = (0..4).map(|n| state.mv[state.index(n, mbx, mby)]).collect();
    let get = |i: usize| values[i];
    let count = (mask & 1) + ((mask >> 1) & 1) + ((mask >> 2) & 1) + ((mask >> 3) & 1);
    let result = match count {
        4 => (
            median4(
                get(0)[0] as i32,
                get(1)[0] as i32,
                get(2)[0] as i32,
                get(3)[0] as i32,
            ),
            median4(
                get(0)[1] as i32,
                get(1)[1] as i32,
                get(2)[1] as i32,
                get(3)[1] as i32,
            ),
        ),
        3 => (
            mid_pred(
                get(usize::from(mask > 0xd))[0] as i32,
                get(1 + usize::from(mask > 0xb))[0] as i32,
                get(2 + usize::from(mask > 0x7))[0] as i32,
            ),
            mid_pred(
                get(usize::from(mask > 0xd))[1] as i32,
                get(1 + usize::from(mask > 0xb))[1] as i32,
                get(2 + usize::from(mask > 0x7))[1] as i32,
            ),
        ),
        2 => {
            const INDEX2: [u8; 16] = [
                0, 0, 0, 0x01, 0, 0x02, 0x12, 0, 0, 0x03, 0x13, 0, 0x23, 0, 0, 0,
            ];
            let pair = INDEX2[mask];
            (
                (get((pair >> 4) as usize)[0] as i32 + get((pair & 0xf) as usize)[0] as i32) / 2,
                (get((pair >> 4) as usize)[1] as i32 + get((pair & 0xf) as usize)[1] as i32) / 2,
            )
        }
        _ => return None,
    };
    Some(result)
}

fn block_avail(state: &MvGrid, mbx: usize, mby: usize, i: usize) -> (bool, bool) {
    if i < 4 {
        let index = state.index(i, mbx, mby);
        let above = mby > 0 || i == 2 || i == 3;
        let left = mbx > 0 || i == 1 || i == 3;
        (
            above && state.intra[index - state.stride()] != 0,
            left && state.intra[index - 1] != 0,
        )
    } else {
        (
            mby > 0 && state.chroma_intra[(mby - 1) * state.mbw + mbx] != 0,
            mbx > 0 && state.chroma_intra[mby * state.mbw + mbx - 1] != 0,
        )
    }
}

fn decode_cbp(br: &mut BitReader, frame: &SimpleFrame) -> Result<u32> {
    let table = &interdata::vc1_cbpcy_p[(frame.cbptab & 3) as usize];
    vlc::decode(br, table).map(|v| v as u32)
}

/// Decode one Simple/Main P picture.
pub fn decode_p_frame(
    payload: &[u8],
    seq: &SimpleSequence,
    frame: &SimpleFrame,
    reference: &Planes,
    width: usize,
    height: usize,
) -> Result<PPicture> {
    let (mbw, mbh) = picture_geometry(seq, width, height);
    let uv_width = width / 2;
    let uv_height = height / 2;
    let compensated;
    let reference = if frame.mv_mode == MvMode::IntensityComp {
        compensated = intensity_compensate(reference, frame.lumscale.into(), frame.lumshift.into());
        &compensated
    } else {
        reference
    };
    let padded = Padded::new(reference);
    let entry = synthetic_entry(width, height);
    let header = synthetic_header(frame);
    let mut intra_state = crate::intra::State::new(&header, &entry, width, height);
    intra_state.esc3_level_length = 0;
    intra_state.esc3_run_length = 0;
    // A P picture has no TRANSACFRM2: intra luma blocks use TRANSACFRM too.
    let y_codingset = crate::intra::ac_codingset(false, frame.c_ac_table_index, frame.pqindex);
    let c_codingset = crate::intra::ac_codingset(true, frame.c_ac_table_index, frame.pqindex);
    let mut state = MvGrid::new(mbw, mbh);
    let mut output = Planes {
        width,
        height,
        y: vec![0u8; width * height],
        u: vec![0u8; uv_width * uv_height],
        v: vec![0u8; uv_width * uv_height],
    };
    let mut br = BitReader::new_at(payload, frame.bits)?;
    let mut cbp_rec = vec![0u32; mbw * mbh];
    let mut intra_rec = vec![0u8; mbw * mbh];
    let mut tt_rec = vec![0u32; mbw * mbh];
    let mut mv_rec = vec![[[0i16; 2]; 4]; mbw * mbh];
    let mut cmv_rec = vec![[0i16; 2]; mbw * mbh];
    let mut fourmv_rec = vec![false; mbw * mbh];
    let mut luma_cmv_rec = vec![[0i16; 2]; mbw * mbh];

    for mby in 0..mbh {
        for mbx in 0..mbw {
            let mb_pos = mby * mbw + mbx;
            let skipped = match frame.skip.as_ref() {
                Some(plane) if frame.skip_raw => {
                    let _ = plane;
                    br.read_bool()?
                }
                Some(plane) => plane.get(mbx, mby, mbw),
                None => false,
            };
            let fourmv = if frame.fourmv {
                if frame.mv_type_raw {
                    br.read_bool()?
                } else {
                    frame
                        .mv_type
                        .as_ref()
                        .map(|p| p.get(mbx, mby, mbw))
                        .unwrap_or(false)
                }
            } else {
                false
            };
            fourmv_rec[mb_pos] = fourmv;
            let cbp;
            let mut intra_mask = 0u8;
            let mut tt = 0u32;
            if !fourmv {
                if !skipped {
                    let (dmv_x, dmv_y, has_coeffs, is_intra) = decode_mvdata(&mut br, frame)?;
                    let mquant = frame.pq;
                    let mut ac_pred = false;
                    if is_intra {
                        for n in 0..4 {
                            let index = state.index(n, mbx, mby);
                            state.mv[index] = [0, 0];
                            state.intra[index] = 1;
                        }
                        intra_state.set_qscale(mbx, mby, mquant as i16);
                        intra_state.set_y_dc_scale(mquant);
                        ac_pred = br.read_bool()?;
                        cbp = if has_coeffs {
                            decode_cbp(&mut br, frame)?
                        } else {
                            0
                        };
                    } else {
                        pred_mv(
                            &mut br, &mut state, seq, frame, mbx, mby, 0, dmv_x, dmv_y, true,
                        )?;
                        cbp = if has_coeffs {
                            decode_cbp(&mut br, frame)?
                        } else {
                            0
                        };
                        intra_state.set_qscale(mbx, mby, mquant as i16);
                        intra_state.set_y_dc_scale(mquant);
                    }
                    let mut ttmb = frame.ttfrm as i32;
                    if !frame.ttmbf && !is_intra && has_coeffs {
                        ttmb = vlc::decode(&mut br, &interdata::vc1_ttmb[frame.tt_index()])? as i32;
                    }
                    state.chroma_intra[mby * mbw + mbx] = u8::from(is_intra);
                    if is_intra {
                        intra_state.set_ac_pred(ac_pred);
                        intra_mask = 0x3F;
                    } else {
                        let mv = state.mv[state.index(0, mbx, mby)];
                        for n in 0..4usize {
                            let x = mbx * 16 + (n & 1) * 8;
                            let y = mby * 16 + (n >> 1) * 8;
                            mc_luma(
                                &padded,
                                &mut output.y[y * width + x..],
                                width,
                                x,
                                y,
                                mv[0] as i32,
                                mv[1] as i32,
                                frame.mspel,
                                frame.rnd,
                                8,
                                8,
                                true,
                            );
                        }
                        let (uvmx, uvmy) = chroma_mv(mv[0] as i32, mv[1] as i32, seq.fastuvmc);
                        cmv_rec[mb_pos] = loop_filter_cmv(mv[0] as i32, mv[1] as i32);
                        mc_chroma(
                            &padded.u,
                            padded.uv_stride,
                            uv_width,
                            uv_height,
                            &mut output.u,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            frame.rnd,
                        );
                        mc_chroma(
                            &padded.v,
                            padded.uv_stride,
                            uv_width,
                            uv_height,
                            &mut output.v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            frame.rnd,
                        );
                        mv_rec[mb_pos] = [mv; 4];
                    }
                    let mut first_block = true;
                    let mut block_cbp = 0u32;
                    for i in 0..6usize {
                        let coded = (cbp >> (5 - i)) & 1 != 0;
                        if !coded && !is_intra {
                            continue;
                        }
                        let (pat, ttblk) = if is_intra {
                            let plane = match i {
                                0..=3 => crate::intra::Plane::Luma,
                                4 => crate::intra::Plane::U,
                                _ => crate::intra::Plane::V,
                            };
                            let n = if i < 4 { i } else { 4 };
                            let (a, c) = block_avail(&state, mbx, mby, i);
                            intra_state.set_avail(a, c);
                            let codingset = if i < 4 { y_codingset } else { c_codingset };
                            intra_state.decode_block(
                                &mut br, plane, mbx, mby, n, coded, mquant, codingset,
                            )?;
                            intra_state.clear_avail();
                            (0xF, 0u8)
                        } else {
                            let dst = match i {
                                0..=3 => {
                                    let x = mbx * 16 + (i & 1) * 8;
                                    let y = mby * 16 + (i >> 1) * 8;
                                    &mut output.y[y * width + x..]
                                }
                                4 => &mut output.u[(mby * 8) * uv_width + mbx * 8..],
                                _ => &mut output.v[(mby * 8) * uv_width + mbx * 8..],
                            };
                            let stride = if i < 4 { width } else { uv_width };
                            let (pat, ttblk) = crate::inter::decode_inter_block(
                                &mut br,
                                true,
                                false,
                                &header,
                                &mut intra_state.esc3_level_length,
                                &mut intra_state.esc3_run_length,
                                mquant,
                                c_codingset,
                                ttmb,
                                first_block,
                                dst,
                                stride,
                                frame.tt_index(),
                            )?;
                            if !frame.ttmbf && ttmb < 8 {
                                ttmb = -1;
                            }
                            first_block = false;
                            (pat, ttblk)
                        };
                        block_cbp |= pat << (i * 4);
                        tt |= u32::from(ttblk) << (i * 4);
                    }
                    if is_intra {
                        for n in 0..4usize {
                            let block = intra_state.block(crate::intra::Plane::Luma, mbx, mby, n);
                            crate::intra::put_block(
                                &block,
                                &mut output.y,
                                width,
                                mbx * 16 + (n & 1) * 8,
                                mby * 16 + (n >> 1) * 8,
                            );
                        }
                        let block = intra_state.block(crate::intra::Plane::U, mbx, mby, 4);
                        crate::intra::put_block(&block, &mut output.u, uv_width, mbx * 8, mby * 8);
                        let block = intra_state.block(crate::intra::Plane::V, mbx, mby, 4);
                        crate::intra::put_block(&block, &mut output.v, uv_width, mbx * 8, mby * 8);
                    }
                    cbp_rec[mb_pos] = block_cbp;
                    intra_rec[mb_pos] = intra_mask;
                    tt_rec[mb_pos] = tt;
                } else {
                    pred_mv(&mut br, &mut state, seq, frame, mbx, mby, 0, 0, 0, true)?;
                    for n in 0..4 {
                        let idx = state.index(n, mbx, mby);
                        state.intra[idx] = 0;
                    }
                    let mv = state.mv[state.index(0, mbx, mby)];
                    for n in 0..4usize {
                        let x = mbx * 16 + (n & 1) * 8;
                        let y = mby * 16 + (n >> 1) * 8;
                        mc_luma(
                            &padded,
                            &mut output.y[y * width + x..],
                            width,
                            x,
                            y,
                            mv[0] as i32,
                            mv[1] as i32,
                            frame.mspel,
                            frame.rnd,
                            8,
                            8,
                            true,
                        );
                    }
                    let (uvmx, uvmy) = chroma_mv(mv[0] as i32, mv[1] as i32, seq.fastuvmc);
                    cmv_rec[mb_pos] = loop_filter_cmv(mv[0] as i32, mv[1] as i32);
                    mc_chroma(
                        &padded.u,
                        padded.uv_stride,
                        uv_width,
                        uv_height,
                        &mut output.u,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        frame.rnd,
                    );
                    mc_chroma(
                        &padded.v,
                        padded.uv_stride,
                        uv_width,
                        uv_height,
                        &mut output.v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        frame.rnd,
                    );
                    mv_rec[mb_pos] = [mv; 4];
                }
            } else {
                // 4MV macroblock.
                if !skipped {
                    cbp = decode_cbp(&mut br, frame)?;
                    let mquant = frame.pq;
                    let mut intra_count = 0usize;
                    let mut is_intra = [false; 6];
                    let mut is_coded = [false; 6];
                    for i in 0..6usize {
                        let val = (cbp >> (5 - i)) & 1 != 0;
                        if i < 4 {
                            let (dmv_x, dmv_y, has_coeffs, is_intra_block) = if val {
                                decode_mvdata(&mut br, frame)?
                            } else {
                                (0, 0, false, false)
                            };
                            let idx_i = state.index(i, mbx, mby);
                            if is_intra_block {
                                // An intra block has no motion data and reads no
                                // hybrid-prediction bit.
                                state.mv[idx_i] = [0, 0];
                            } else {
                                pred_mv(
                                    &mut br, &mut state, seq, frame, mbx, mby, i, dmv_x, dmv_y,
                                    false,
                                )?;
                            }
                            state.intra[idx_i] = u8::from(is_intra_block);
                            if !is_intra_block {
                                let mv = state.mv[state.index(i, mbx, mby)];
                                let x = mbx * 16 + (i & 1) * 8;
                                let y = mby * 16 + (i >> 1) * 8;
                                mc_luma(
                                    &padded,
                                    &mut output.y[y * width + x..],
                                    width,
                                    x,
                                    y,
                                    mv[0] as i32,
                                    mv[1] as i32,
                                    frame.mspel,
                                    frame.rnd,
                                    8,
                                    8,
                                    false,
                                );
                            }
                            intra_count += usize::from(is_intra_block);
                            is_intra[i] = is_intra_block;
                            is_coded[i] = has_coeffs;
                        }
                        if i & 4 != 0 {
                            is_intra[i] = intra_count >= 3;
                            is_coded[i] = val;
                        }
                        if i == 4
                            && let Some((tx, ty)) = chroma_mv_from_grid(&state, mbx, mby)
                        {
                            let (uvmx, uvmy) = chroma_mv(tx, ty, seq.fastuvmc);
                            cmv_rec[mb_pos] = loop_filter_cmv(tx, ty);
                            luma_cmv_rec[mb_pos] = [tx as i16, ty as i16];
                            mc_chroma(
                                &padded.u,
                                padded.uv_stride,
                                uv_width,
                                uv_height,
                                &mut output.u,
                                uv_width,
                                mbx * 8,
                                mby * 8,
                                uvmx,
                                uvmy,
                                frame.rnd,
                            );
                            mc_chroma(
                                &padded.v,
                                padded.uv_stride,
                                uv_width,
                                uv_height,
                                &mut output.v,
                                uv_width,
                                mbx * 8,
                                mby * 8,
                                uvmx,
                                uvmy,
                                frame.rnd,
                            );
                        }
                    }
                    for (n, slot) in mv_rec[mb_pos].iter_mut().enumerate() {
                        *slot = state.mv[state.index(n, mbx, mby)];
                    }
                    state.chroma_intra[mby * mbw + mbx] = u8::from(is_intra[4]);
                    let coded_inter = (0..6).any(|i| !is_intra[i] && is_coded[i]);
                    if intra_count == 0 && !coded_inter {
                        continue;
                    }
                    let mut ac_pred = false;
                    if intra_count > 0 {
                        let mut intrapred = false;
                        for (i, &intra) in is_intra.iter().enumerate() {
                            if !intra {
                                continue;
                            }
                            let (a, c) = block_avail(&state, mbx, mby, i);
                            if a || c {
                                intrapred = true;
                                break;
                            }
                        }
                        if intrapred {
                            ac_pred = br.read_bool()?;
                        }
                    }
                    intra_state.set_qscale(mbx, mby, mquant as i16);
                    intra_state.set_y_dc_scale(mquant);
                    intra_state.set_ac_pred(ac_pred);
                    let mut ttmb = frame.ttfrm as i32;
                    if !frame.ttmbf && coded_inter {
                        ttmb = vlc::decode(&mut br, &interdata::vc1_ttmb[frame.tt_index()])? as i32;
                    }
                    let mut first_block = true;
                    let mut block_cbp = 0u32;
                    for i in 0..6usize {
                        if !is_intra[i] && !is_coded[i] {
                            continue;
                        }
                        if is_intra[i] {
                            let plane = match i {
                                0..=3 => crate::intra::Plane::Luma,
                                4 => crate::intra::Plane::U,
                                _ => crate::intra::Plane::V,
                            };
                            let n = if i < 4 { i } else { 4 };
                            let (a, c) = block_avail(&state, mbx, mby, i);
                            intra_state.set_avail(a, c);
                            let codingset = if i < 4 { y_codingset } else { c_codingset };
                            intra_state.decode_block(
                                &mut br,
                                plane,
                                mbx,
                                mby,
                                n,
                                is_coded[i],
                                mquant,
                                codingset,
                            )?;
                            intra_state.clear_avail();
                            intra_mask |= 1 << i;
                        } else {
                            let dst = match i {
                                0..=3 => {
                                    let x = mbx * 16 + (i & 1) * 8;
                                    let y = mby * 16 + (i >> 1) * 8;
                                    &mut output.y[y * width + x..]
                                }
                                4 => &mut output.u[(mby * 8) * uv_width + mbx * 8..],
                                _ => &mut output.v[(mby * 8) * uv_width + mbx * 8..],
                            };
                            let stride = if i < 4 { width } else { uv_width };
                            let (pat, ttblk) = crate::inter::decode_inter_block(
                                &mut br,
                                true,
                                false,
                                &header,
                                &mut intra_state.esc3_level_length,
                                &mut intra_state.esc3_run_length,
                                mquant,
                                c_codingset,
                                ttmb,
                                first_block,
                                dst,
                                stride,
                                frame.tt_index(),
                            )?;
                            if !frame.ttmbf && ttmb < 8 {
                                ttmb = -1;
                            }
                            first_block = false;
                            block_cbp |= pat << (i * 4);
                            tt |= u32::from(ttblk) << (i * 4);
                        }
                    }
                    cbp_rec[mb_pos] = block_cbp;
                    intra_rec[mb_pos] = intra_mask;
                    tt_rec[mb_pos] = tt;
                } else {
                    for (i, slot) in mv_rec[mb_pos].iter_mut().enumerate() {
                        pred_mv(&mut br, &mut state, seq, frame, mbx, mby, i, 0, 0, false)?;
                        let idx_i = state.index(i, mbx, mby);
                        state.intra[idx_i] = 0;
                        let mv = state.mv[state.index(i, mbx, mby)];
                        let x = mbx * 16 + (i & 1) * 8;
                        let y = mby * 16 + (i >> 1) * 8;
                        mc_luma(
                            &padded,
                            &mut output.y[y * width + x..],
                            width,
                            x,
                            y,
                            mv[0] as i32,
                            mv[1] as i32,
                            frame.mspel,
                            frame.rnd,
                            8,
                            8,
                            false,
                        );
                        *slot = mv;
                    }
                    if let Some((tx, ty)) = chroma_mv_from_grid(&state, mbx, mby) {
                        let (uvmx, uvmy) = chroma_mv(tx, ty, seq.fastuvmc);
                        cmv_rec[mb_pos] = loop_filter_cmv(tx, ty);
                        luma_cmv_rec[mb_pos] = [tx as i16, ty as i16];
                        mc_chroma(
                            &padded.u,
                            padded.uv_stride,
                            uv_width,
                            uv_height,
                            &mut output.u,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            frame.rnd,
                        );
                        mc_chroma(
                            &padded.v,
                            padded.uv_stride,
                            uv_width,
                            uv_height,
                            &mut output.v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            frame.rnd,
                        );
                    }
                }
            }
            // Intra blocks are written once the whole macroblock is decoded.
            for n in 0..4usize {
                if intra_rec[mb_pos] & (1 << n) != 0 {
                    let block = intra_state.block(crate::intra::Plane::Luma, mbx, mby, n);
                    crate::intra::put_block(
                        &block,
                        &mut output.y,
                        width,
                        mbx * 16 + (n & 1) * 8,
                        mby * 16 + (n >> 1) * 8,
                    );
                }
            }
            if intra_rec[mb_pos] & (1 << 4) != 0 {
                let block = intra_state.block(crate::intra::Plane::U, mbx, mby, 4);
                crate::intra::put_block(&block, &mut output.u, uv_width, mbx * 8, mby * 8);
            }
            if intra_rec[mb_pos] & (1 << 5) != 0 {
                let block = intra_state.block(crate::intra::Plane::V, mbx, mby, 4);
                crate::intra::put_block(&block, &mut output.v, uv_width, mbx * 8, mby * 8);
            }
        }
    }
    if seq.loop_filter {
        crate::inter::p_loop_filter_frame(
            &mut output.y,
            &mut output.u,
            &mut output.v,
            width,
            uv_width,
            mbw,
            mbh,
            frame.pq,
            &cbp_rec,
            &intra_rec,
            &tt_rec,
            &mv_rec,
            &cmv_rec,
            None,
            None,
            None,
        );
    }
    let mut vectors = vec![[0i16; 2]; mbw * mbh];
    for mby in 0..mbh {
        for mbx in 0..mbw {
            let pos = mby * mbw + mbx;
            // FFmpeg stores the 1MV luma vector, but for a 4MV macroblock the
            // chroma motion vector overwrites the top-left entry, even when
            // some of the four luma blocks are intra, and B direct prediction
            // reads that entry.
            if fourmv_rec[pos] {
                vectors[pos] = luma_cmv_rec[pos];
            } else if intra_rec[pos] == 0 {
                vectors[pos] = state.mv[state.index(0, mbx, mby)];
            }
        }
    }
    Ok(PPicture {
        planes: output,
        motion: vectors,
    })
}

/// A decoded P picture together with the per-macroblock motion vectors that a
/// following B picture uses for direct prediction.
pub struct PPicture {
    pub planes: Planes,
    pub motion: Vec<[i16; 2]>,
}

impl SimpleFrame {
    /// Update the persisted RND flag for this picture (SMPTE 421M 7.1.2).
    pub fn update_rnd(&mut self, previous: bool) {
        let rnd = match self.picture_type {
            PictureType::I | PictureType::Bi => true,
            PictureType::P => !previous,
            _ => previous,
        };
        self.rnd = rnd;
    }

    fn tt_index(&self) -> usize {
        usize::from(self.pq > 4) + usize::from(self.pq > 12)
    }
}

/// Bidirectional prediction used by B pictures.
fn scale_mv(value: i32, bfrac: i32, inverse: bool, quarter_sample: bool) -> i32 {
    let mut n = bfrac;
    if inverse {
        n -= 256;
    }
    if !quarter_sample {
        2 * ((value * n + 255) >> 9)
    } else {
        (value * n + 128) >> 8
    }
}

/// 0 = backward (next reference), 1 = forward (last reference),
/// 2 = interpolated (SMPTE 421M 7.1.2.3).
fn bmv_type(code: u8, bfrac: u8) -> u8 {
    match code {
        0 => u8::from(bfrac < 128),
        1 => u8::from(bfrac >= 128),
        _ => 2,
    }
}

#[allow(clippy::too_many_arguments)]
fn pred_b_mv(
    state: &mut MvGrid,
    mv0: &mut [[i16; 2]],
    mv1: &mut [[i16; 2]],
    next_motion: &[[i16; 2]],
    frame: &SimpleFrame,
    mbx: usize,
    mby: usize,
    dmv: [i32; 2],
    dmv1: [i32; 2],
    direct: bool,
    mvtype: u8,
    intra: bool,
) -> Result<()> {
    let mbw = state.mbw;
    let mbh = state.mbh;
    let pos = mby * mbw + mbx;
    if intra {
        mv0[pos] = [0, 0];
        mv1[pos] = [0, 0];
        return Ok(());
    }
    let (mut dmv_x, mut dmv_y) = (dmv[0], dmv[1]);
    let (mut dmv1_x, mut dmv1_y) = (dmv1[0], dmv1[1]);
    if !frame.quarter_sample {
        dmv_x *= 2;
        dmv_y *= 2;
        dmv1_x *= 2;
        dmv1_y *= 2;
    }
    // Every B macroblock seeds both directions with the direct prediction
    // derived from the next picture's motion vector. A direction the block
    // does not code keeps that seeded value, and the value is visible to the
    // neighbours' predictor (SMPTE 421M 8.4.5.4).
    let bfrac = i32::from(frame.bfraction);
    let (qx, qy) = ((mbx as i32) << 6, (mby as i32) << 6);
    let (max_x, max_y) = (((mbw as i32) << 6) - 4, ((mbh as i32) << 6) - 4);
    let seed = |inverse: bool| {
        let x = scale_mv(
            next_motion[pos][0] as i32,
            bfrac,
            inverse,
            frame.quarter_sample,
        );
        let y = scale_mv(
            next_motion[pos][1] as i32,
            bfrac,
            inverse,
            frame.quarter_sample,
        );
        [
            x.clamp(-60 - qx, max_x - qx) as i16,
            y.clamp(-60 - qy, max_y - qy) as i16,
        ]
    };
    let seed0 = seed(false);
    let seed1 = seed(true);
    mv0[pos] = seed0;
    mv1[pos] = seed1;
    if direct {
        let idx = state.index(0, mbx, mby);
        state.mv[idx] = seed0;
        return Ok(());
    }
    let stride = state.stride();
    let index = mby * 2 * stride + mbx * 2;
    for direction in 0..2usize {
        // direction 0 is the forward (last) prediction, 1 the backward one.
        if (direction == 0 && mvtype == 0) || (direction == 1 && mvtype == 1) {
            continue;
        }
        let motion = if direction == 0 { &*mv0 } else { &*mv1 };
        let a = if mby > 0 {
            motion[(mby - 1) * mbw + mbx]
        } else {
            [0, 0]
        };
        let b = if mby > 0 {
            if mbx + 1 < mbw {
                motion[(mby - 1) * mbw + mbx + 1]
            } else {
                motion[(mby - 1) * mbw + mbx - 1]
            }
        } else {
            [0, 0]
        };
        let c = if mbx > 0 {
            motion[mby * mbw + mbx - 1]
        } else {
            [0, 0]
        };
        let (mut px, mut py) = if mby > 0 {
            if mbw == 1 {
                (a[0] as i32, a[1] as i32)
            } else {
                (
                    mid_pred(a[0] as i32, b[0] as i32, c[0] as i32),
                    mid_pred(a[1] as i32, b[1] as i32, c[1] as i32),
                )
            }
        } else if mbx > 0 {
            (c[0] as i32, c[1] as i32)
        } else {
            (0, 0)
        };
        let (qx, qy) = ((mbx as i32) << 5, (mby as i32) << 5);
        let (max_x, max_y) = (((mbw as i32) << 5) - 4, ((mbh as i32) << 5) - 4);
        if qx + px < -28 {
            px = -28 - qx;
        }
        if qy + py < -28 {
            py = -28 - qy;
        }
        if qx + px > max_x {
            px = max_x - qx;
        }
        if qy + py > max_y {
            py = max_y - qy;
        }
        let range_x = frame.range_x;
        let range_y = frame.range_y;
        let (dx, dy) = if direction == 0 {
            (dmv_x, dmv_y)
        } else {
            (dmv1_x, dmv1_y)
        };
        let mx = ((px + dx + range_x) & ((range_x << 1) - 1)) - range_x;
        let my = ((py + dy + range_y) & ((range_y << 1) - 1)) - range_y;
        if direction == 0 {
            mv0[pos] = [mx as i16, my as i16];
        } else {
            mv1[pos] = [mx as i16, my as i16];
        }
        state.mv[index] = [mx as i16, my as i16];
    }
    Ok(())
}

/// Put one luma half-block and both chroma blocks with a single macroblock
/// motion vector.
#[allow(clippy::too_many_arguments)]
fn mc_1mv(
    padded: &Padded,
    output: &mut Planes,
    mbx: usize,
    mby: usize,
    mv: [i16; 2],
    seq: &SimpleSequence,
    frame: &SimpleFrame,
    uv_width: usize,
    uv_height: usize,
    average: bool,
) {
    let (uvmx, uvmy) = chroma_mv(mv[0] as i32, mv[1] as i32, seq.fastuvmc);
    for n in 0..4usize {
        let x = mbx * 16 + (n & 1) * 8;
        let y = mby * 16 + (n >> 1) * 8;
        if average {
            let mut temp = [0u8; 64];
            mc_luma_at(
                padded,
                &mut temp,
                8,
                0,
                0,
                mbx * 16 + (n & 1) * 8,
                mby * 16 + (n >> 1) * 8,
                mv[0] as i32,
                mv[1] as i32,
                frame.mspel,
                frame.rnd,
                8,
                8,
                true,
            );
            for row in 0..8 {
                for col in 0..8 {
                    let at = (y + row) * output.width + x + col;
                    let value = temp[row * 8 + col];
                    if x + col < output.width && y + row < output.height {
                        output.y[at] = ((output.y[at] as u16 + value as u16 + 1u16) >> 1) as u8;
                    }
                }
            }
        } else {
            mc_luma(
                padded,
                &mut output.y[y * output.width + x..],
                output.width,
                x,
                y,
                mv[0] as i32,
                mv[1] as i32,
                frame.mspel,
                frame.rnd,
                8,
                8,
                true,
            );
        }
    }
    for plane in 0..2usize {
        let (src, dst) = if plane == 0 {
            (&padded.u, &mut output.u)
        } else {
            (&padded.v, &mut output.v)
        };
        if average {
            let mut temp = [0u8; 64];
            mc_chroma_at(
                src,
                padded.uv_stride,
                uv_width,
                uv_height,
                &mut temp,
                8,
                0,
                0,
                mbx * 8,
                mby * 8,
                uvmx,
                uvmy,
                frame.rnd,
            );
            for row in 0..8 {
                for col in 0..8 {
                    let at = (mby * 8 + row) * uv_width + mbx * 8 + col;
                    let value = temp[row * 8 + col];
                    dst[at] = ((dst[at] as u16 + value as u16 + 1u16) >> 1) as u8;
                }
            }
        } else {
            mc_chroma(
                src,
                padded.uv_stride,
                uv_width,
                uv_height,
                dst,
                uv_width,
                mbx * 8,
                mby * 8,
                uvmx,
                uvmy,
                frame.rnd,
            );
        }
    }
}

/// Decode one Simple/Main B picture.
#[allow(clippy::too_many_arguments)]
pub fn decode_b_frame(
    payload: &[u8],
    seq: &SimpleSequence,
    frame: &SimpleFrame,
    previous: &PPicture,
    next: &PPicture,
    width: usize,
    height: usize,
) -> Result<Planes> {
    let (mbw, mbh) = picture_geometry(seq, width, height);
    let uv_width = width / 2;
    let uv_height = height / 2;
    let last = Padded::new(&previous.planes);
    let upcoming = Padded::new(&next.planes);
    let entry = synthetic_entry(width, height);
    let header = synthetic_header(frame);
    let mut intra_state = crate::intra::State::new(&header, &entry, width, height);
    intra_state.esc3_level_length = 0;
    intra_state.esc3_run_length = 0;
    let y_codingset = crate::intra::ac_codingset(false, frame.c_ac_table_index, frame.pqindex);
    let c_codingset = crate::intra::ac_codingset(true, frame.c_ac_table_index, frame.pqindex);
    let mut state = MvGrid::new(mbw, mbh);
    let mut output = Planes {
        width,
        height,
        y: vec![0u8; width * height],
        u: vec![0u8; uv_width * uv_height],
        v: vec![0u8; uv_width * uv_height],
    };
    let mut br = BitReader::new_at(payload, frame.bits)?;
    let mut mv0 = vec![[0i16; 2]; mbw * mbh];
    let mut mv1 = vec![[0i16; 2]; mbw * mbh];
    let mut cbp_rec = vec![0u32; mbw * mbh];
    let mut intra_rec = vec![0u8; mbw * mbh];
    let mut tt_rec = vec![0u32; mbw * mbh];
    let mut mv_rec = vec![[[0i16; 2]; 4]; mbw * mbh];
    let mut cmv_rec = vec![[0i16; 2]; mbw * mbh];

    for mby in 0..mbh {
        for mbx in 0..mbw {
            let mb_pos = mby * mbw + mbx;
            let direct = match frame.direct.as_ref() {
                Some(plane) if frame.direct_raw => {
                    let _ = plane;
                    br.read_bool()?
                }
                Some(plane) => plane.get(mbx, mby, mbw),
                None => false,
            };
            let skipped = match frame.skip.as_ref() {
                Some(plane) if frame.skip_raw => {
                    let _ = plane;
                    br.read_bool()?
                }
                Some(plane) => plane.get(mbx, mby, mbw),
                None => false,
            };
            let mut dmv = [0i32; 2];
            let mut dmv1 = [0i32; 2];
            let mut has_coeffs = false;
            let mut intra = false;
            let mut mvtype = 0u8; // backward
            if !direct {
                if !skipped {
                    let (dx, dy, coeffs, is_intra) = decode_mvdata(&mut br, frame)?;
                    dmv = [dx, dy];
                    dmv1 = [dx, dy];
                    has_coeffs = coeffs;
                    intra = is_intra;
                }
                if skipped || !intra {
                    let code = decode012(&mut br)?;
                    mvtype = bmv_type(code, frame.bfraction);
                    if mvtype == 2 {
                        dmv = [0, 0];
                    }
                }
            }
            if skipped {
                pred_b_mv(
                    &mut state,
                    &mut mv0,
                    &mut mv1,
                    &next.motion,
                    frame,
                    mbx,
                    mby,
                    dmv,
                    dmv1,
                    direct,
                    mvtype,
                    intra,
                )?;
                b_motion(
                    &mut output,
                    &last,
                    &upcoming,
                    mbx,
                    mby,
                    &mv0,
                    &mv1,
                    seq,
                    frame,
                    uv_width,
                    uv_height,
                    direct,
                    mvtype,
                    mb_pos,
                );
                let idx = state.index(0, mbx, mby);
                state.intra[idx] = 0;
                continue;
            }
            let cbp;
            let mut ac_pred = false;
            let mquant = frame.pq;
            let mut ttmb = frame.ttfrm as i32;
            if direct {
                cbp = decode_cbp(&mut br, frame)?;
                if !frame.ttmbf {
                    ttmb = vlc::decode(&mut br, &interdata::vc1_ttmb[frame.tt_index()])? as i32;
                }
                dmv = [0, 0];
                pred_b_mv(
                    &mut state,
                    &mut mv0,
                    &mut mv1,
                    &next.motion,
                    frame,
                    mbx,
                    mby,
                    dmv,
                    dmv1,
                    true,
                    mvtype,
                    false,
                )?;
                b_motion(
                    &mut output,
                    &last,
                    &upcoming,
                    mbx,
                    mby,
                    &mv0,
                    &mv1,
                    seq,
                    frame,
                    uv_width,
                    uv_height,
                    true,
                    mvtype,
                    mb_pos,
                );
            } else if !has_coeffs && !intra {
                pred_b_mv(
                    &mut state,
                    &mut mv0,
                    &mut mv1,
                    &next.motion,
                    frame,
                    mbx,
                    mby,
                    dmv,
                    dmv1,
                    false,
                    mvtype,
                    false,
                )?;
                b_motion(
                    &mut output,
                    &last,
                    &upcoming,
                    mbx,
                    mby,
                    &mv0,
                    &mv1,
                    seq,
                    frame,
                    uv_width,
                    uv_height,
                    false,
                    mvtype,
                    mb_pos,
                );
                continue;
            } else if intra && !has_coeffs {
                intra_state.set_qscale(mbx, mby, mquant as i16);
                intra_state.set_y_dc_scale(mquant);
                ac_pred = br.read_bool()?;
                cbp = 0;
                pred_b_mv(
                    &mut state,
                    &mut mv0,
                    &mut mv1,
                    &next.motion,
                    frame,
                    mbx,
                    mby,
                    dmv,
                    dmv1,
                    false,
                    mvtype,
                    true,
                )?;
            } else {
                if mvtype == 2 {
                    let (dx, dy, coeffs, _) = decode_mvdata(&mut br, frame)?;
                    dmv = [dx, dy];
                    has_coeffs = coeffs;
                    if !has_coeffs {
                        pred_b_mv(
                            &mut state,
                            &mut mv0,
                            &mut mv1,
                            &next.motion,
                            frame,
                            mbx,
                            mby,
                            dmv,
                            dmv1,
                            false,
                            mvtype,
                            false,
                        )?;
                        b_motion(
                            &mut output,
                            &last,
                            &upcoming,
                            mbx,
                            mby,
                            &mv0,
                            &mv1,
                            seq,
                            frame,
                            uv_width,
                            uv_height,
                            false,
                            mvtype,
                            mb_pos,
                        );
                        continue;
                    }
                }
                pred_b_mv(
                    &mut state,
                    &mut mv0,
                    &mut mv1,
                    &next.motion,
                    frame,
                    mbx,
                    mby,
                    dmv,
                    dmv1,
                    false,
                    mvtype,
                    intra,
                )?;
                if !intra {
                    b_motion(
                        &mut output,
                        &last,
                        &upcoming,
                        mbx,
                        mby,
                        &mv0,
                        &mv1,
                        seq,
                        frame,
                        uv_width,
                        uv_height,
                        false,
                        mvtype,
                        mb_pos,
                    );
                } else {
                    ac_pred = br.read_bool()?;
                }
                cbp = decode_cbp(&mut br, frame)?;
                if !frame.ttmbf && !intra && has_coeffs {
                    ttmb = vlc::decode(&mut br, &interdata::vc1_ttmb[frame.tt_index()])? as i32;
                }
            }
            let _ = &mut dmv;
            intra_state.set_qscale(mbx, mby, mquant as i16);
            intra_state.set_y_dc_scale(mquant);
            let mut block_cbp = 0u32;
            let mut tt = 0u32;
            let mut intra_mask = 0u8;
            state.chroma_intra[mby * mbw + mbx] = u8::from(intra);
            if intra {
                intra_mask = 0x3F;
                // The block availability of the DC/AC predictor is based on
                // the neighbour's intra flag, including the blocks of this
                // macroblock decoded earlier in the same loop.
                for n in 0..4 {
                    let idx = state.index(n, mbx, mby);
                    state.intra[idx] = 1;
                }
                intra_state.set_ac_pred(ac_pred);
                for (i, _) in [0usize; 6].iter().enumerate() {
                    let coded = (cbp >> (5 - i)) & 1 != 0;
                    let plane = match i {
                        0..=3 => crate::intra::Plane::Luma,
                        4 => crate::intra::Plane::U,
                        _ => crate::intra::Plane::V,
                    };
                    let n = if i < 4 { i } else { 4 };
                    let (a, c) = block_avail(&state, mbx, mby, i);
                    intra_state.set_avail(a, c);
                    let codingset = if i < 4 { y_codingset } else { c_codingset };
                    intra_state
                        .decode_block(&mut br, plane, mbx, mby, n, coded, mquant, codingset)?;
                    intra_state.clear_avail();
                }
                for n in 0..4usize {
                    let block = intra_state.block(crate::intra::Plane::Luma, mbx, mby, n);
                    crate::intra::put_block(
                        &block,
                        &mut output.y,
                        width,
                        mbx * 16 + (n & 1) * 8,
                        mby * 16 + (n >> 1) * 8,
                    );
                }
                let block = intra_state.block(crate::intra::Plane::U, mbx, mby, 4);
                crate::intra::put_block(&block, &mut output.u, uv_width, mbx * 8, mby * 8);
                let block = intra_state.block(crate::intra::Plane::V, mbx, mby, 4);
                crate::intra::put_block(&block, &mut output.v, uv_width, mbx * 8, mby * 8);
            } else {
                let mut first_block = true;
                for i in 0..6usize {
                    if (cbp >> (5 - i)) & 1 == 0 {
                        continue;
                    }
                    let dst = match i {
                        0..=3 => {
                            let x = mbx * 16 + (i & 1) * 8;
                            let y = mby * 16 + (i >> 1) * 8;
                            &mut output.y[y * width + x..]
                        }
                        4 => &mut output.u[(mby * 8) * uv_width + mbx * 8..],
                        _ => &mut output.v[(mby * 8) * uv_width + mbx * 8..],
                    };
                    let stride = if i < 4 { width } else { uv_width };
                    let (pat, ttblk) = crate::inter::decode_inter_block(
                        &mut br,
                        true,
                        false,
                        &header,
                        &mut intra_state.esc3_level_length,
                        &mut intra_state.esc3_run_length,
                        mquant,
                        c_codingset,
                        ttmb,
                        first_block,
                        dst,
                        stride,
                        frame.tt_index(),
                    )?;
                    if !frame.ttmbf && ttmb < 8 {
                        ttmb = -1;
                    }
                    first_block = false;
                    block_cbp |= pat << (i * 4);
                    tt |= u32::from(ttblk) << (i * 4);
                }
            }
            let motion = if intra {
                [0, 0]
            } else {
                [mv0[mb_pos][0], mv0[mb_pos][1]]
            };
            mv_rec[mb_pos].fill(motion);
            cmv_rec[mb_pos] = [0, 0];
            cbp_rec[mb_pos] = block_cbp;
            intra_rec[mb_pos] = intra_mask;
            tt_rec[mb_pos] = tt;
        }
    }
    let _ = (&cbp_rec, &tt_rec, &mv_rec, &cmv_rec);
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
fn b_motion(
    output: &mut Planes,
    last: &Padded,
    upcoming: &Padded,
    mbx: usize,
    mby: usize,
    mv0: &[[i16; 2]],
    mv1: &[[i16; 2]],
    seq: &SimpleSequence,
    frame: &SimpleFrame,
    uv_width: usize,
    uv_height: usize,
    direct: bool,
    mvtype: u8,
    mb_pos: usize,
) {
    if direct {
        mc_1mv(
            last,
            output,
            mbx,
            mby,
            mv0[mb_pos],
            seq,
            frame,
            uv_width,
            uv_height,
            false,
        );
        mc_1mv(
            upcoming,
            output,
            mbx,
            mby,
            mv1[mb_pos],
            seq,
            frame,
            uv_width,
            uv_height,
            true,
        );
        return;
    }
    match mvtype {
        1 => mc_1mv(
            last,
            output,
            mbx,
            mby,
            mv0[mb_pos],
            seq,
            frame,
            uv_width,
            uv_height,
            false,
        ),
        0 => mc_1mv(
            upcoming,
            output,
            mbx,
            mby,
            mv1[mb_pos],
            seq,
            frame,
            uv_width,
            uv_height,
            false,
        ),
        _ => {
            mc_1mv(
                last,
                output,
                mbx,
                mby,
                mv0[mb_pos],
                seq,
                frame,
                uv_width,
                uv_height,
                false,
            );
            mc_1mv(
                upcoming,
                output,
                mbx,
                mby,
                mv1[mb_pos],
                seq,
                frame,
                uv_width,
                uv_height,
                true,
            );
        }
    }
}
