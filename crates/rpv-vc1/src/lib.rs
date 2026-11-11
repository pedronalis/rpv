//! Progressive VC-1 / WMV3 decoding and header parsing.
//!
//! Simple/Main and progressive Advanced pictures expose a bounded streaming
//! VideoDecoder over the proved low-level routines. Interlaced pictures remain
//! Unsupported in this adapter, with the player delegating them to the bridge.
#![forbid(unsafe_code)]

mod decoder;
pub use decoder::Decoder;

pub mod acdata;
pub mod advanced;
pub mod bframe;
mod bitplane;
mod bits;
pub mod dsp;
pub mod field;
pub mod inter;
mod interdata;
mod interlacedata;
pub mod intfr;
pub mod intra;
pub mod simple;
pub mod tables;
mod vlc;

use bits::BitReader;
use rpv_core::{Error, Result};

pub const PROFILE_SIMPLE: u8 = 0;
pub const PROFILE_MAIN: u8 = 1;
pub const PROFILE_COMPLEX: u8 = 2;
pub const PROFILE_ADVANCED: u8 = 3;

/// Advanced-profile sequence header (`0x0000010F`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceHeader {
    pub profile: u8,
    pub level: Option<u8>,
    pub chroma_format: u8,
    pub max_coded_width: u32,
    pub max_coded_height: u32,
    pub interlace: bool,
    pub tfcntrflag: bool,
    pub finterpflag: bool,
    pub postprocflag: bool,
    pub broadcast: bool,
    pub psf: bool,
    pub hrd_param_flag: bool,
    pub hrd_num_leaky_buckets: u8,
    pub display_width: Option<u32>,
    pub display_height: Option<u32>,
}

/// Advanced-profile entry point (`0x0000010E`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryPoint {
    pub broken_link: bool,
    pub closed_entry: bool,
    pub panscan: bool,
    pub refdist_flag: bool,
    pub coded_width: u32,
    pub coded_height: u32,
    pub loop_filter: bool,
    pub fastuvmc: bool,
    pub extended_mv: bool,
    pub extended_dmv: bool,
    pub dquant: u8,
    pub vstransform: bool,
    pub overlap: bool,
    pub quantizer_mode: u8,
    pub range_mapy: Option<u8>,
    pub range_mapuv: Option<u8>,
}

/// Remove Annex-G emulation-prevention bytes (`00 00 03` -> `00 00`).
pub fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut index = 0;
    while index < data.len() {
        // The escape is only removed when it is followed by a byte below 4;
        // a 00 00 03 followed by anything else is ordinary payload.
        if index >= 2
            && data[index] == 0x03
            && data[index - 1] == 0
            && data[index - 2] == 0
            && index + 1 < data.len()
            && data[index + 1] < 4
        {
            out.push(data[index + 1]);
            index += 2;
        } else {
            out.push(data[index]);
            index += 1;
        }
    }
    out
}

fn invalid(message: &'static str) -> Error {
    Error::Invalid(format!("vc1: {message}"))
}

/// Parse an Advanced-profile sequence header payload (without the start code).
pub fn parse_sequence_header(payload: &[u8]) -> Result<SequenceHeader> {
    let mut br = BitReader::new(payload);
    let profile = br.read(2)? as u8;
    if profile != PROFILE_ADVANCED {
        return parse_simple_sequence_header(&mut br, profile);
    }
    let level = br.read(3)? as u8;
    let chroma_format = br.read(2)? as u8;
    if chroma_format != 1 {
        return Err(Error::Unsupported(
            "vc1: only 4:2:0 chroma is supported".into(),
        ));
    }
    let _frmrtq = br.read(3)?;
    let _bitrtq = br.read(5)?;
    let postprocflag = br.read_bool()?;
    let max_coded_width = (br.read(12)? + 1) << 1;
    let max_coded_height = (br.read(12)? + 1) << 1;
    let broadcast = br.read_bool()?;
    let interlace = br.read_bool()?;
    let tfcntrflag = br.read_bool()?;
    let finterpflag = br.read_bool()?;
    let _reserved = br.read(1)?;
    let psf = br.read_bool()?;
    if psf {
        return Err(Error::Unsupported(
            "vc1: progressive segmented frame mode".into(),
        ));
    }
    let mut display_width = None;
    let mut display_height = None;
    if br.read_bool()? {
        let width = br.read(14)? + 1;
        let height = br.read(14)? + 1;
        display_width = Some(width);
        display_height = Some(height);
        if br.read_bool()? {
            let aspect = br.read(4)? as u8;
            if aspect == 15 {
                let _sar_w = br.read(8)? + 1;
                let _sar_h = br.read(8)? + 1;
            }
        }
        if br.read_bool()? {
            if br.read_bool()? {
                let _num = br.read(16)? + 1;
            } else {
                let _nr = br.read(8)?;
                let _dr = br.read(4)?;
            }
        }
        if br.read_bool()? {
            let _primaries = br.read(8)?;
            let _transfer = br.read(8)?;
            let _matrix = br.read(8)?;
        }
    }
    let hrd_param_flag = br.read_bool()?;
    let mut hrd_num_leaky_buckets = 0u8;
    if hrd_param_flag {
        let buckets = br.read(5)?;
        if buckets > 31 {
            return Err(invalid("too many HRD leaky buckets"));
        }
        hrd_num_leaky_buckets = buckets as u8;
        let _bitrate_exponent = br.read(4)?;
        let _buffer_exponent = br.read(4)?;
        for _ in 0..buckets {
            let _rate = br.read(16)?;
            let _buffer = br.read(16)?;
        }
    }
    Ok(SequenceHeader {
        profile,
        level: Some(level),
        chroma_format,
        max_coded_width,
        max_coded_height,
        interlace,
        tfcntrflag,
        finterpflag,
        postprocflag,
        broadcast,
        psf,
        hrd_param_flag,
        hrd_num_leaky_buckets,
        display_width,
        display_height,
    })
}

fn parse_simple_sequence_header(br: &mut BitReader, profile: u8) -> Result<SequenceHeader> {
    let _res_y411 = br.read_bool()?;
    let res_sprite = br.read_bool()?;
    let _frmrtq = br.read(3)?;
    let _bitrtq = br.read(5)?;
    let _loop_filter = br.read_bool()?;
    let _res_x8 = br.read_bool()?;
    let _multires = br.read_bool()?;
    let res_fasttx = br.read_bool()?;
    let fastuvmc = br.read_bool()?;
    let extended_mv = br.read_bool()?;
    let _dquant = br.read(2)?;
    let vstransform = br.read_bool()?;
    let _res_transtab = br.read_bool()?;
    let _overlap = br.read_bool()?;
    let _resync_marker = br.read_bool()?;
    let _rangered = br.read_bool()?;
    let _max_b_frames = br.read(3)?;
    let _quantizer_mode = br.read(2)?;
    let _finterpflag = br.read_bool()?;
    if profile == PROFILE_SIMPLE && (!fastuvmc || extended_mv || vstransform) {
        return Err(invalid("invalid Simple-profile feature flags"));
    }
    let mut width = 0;
    let mut height = 0;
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
        let _res_rtm_flag = br.read_bool()?;
        if !res_fasttx {
            let _reserved = br.read(16)?;
        }
    }
    Ok(SequenceHeader {
        profile,
        level: None,
        chroma_format: 1,
        max_coded_width: width,
        max_coded_height: height,
        interlace: false,
        tfcntrflag: false,
        finterpflag: false,
        postprocflag: false,
        broadcast: false,
        psf: false,
        hrd_param_flag: false,
        hrd_num_leaky_buckets: 0,
        display_width: None,
        display_height: None,
    })
}

/// Parse an Advanced-profile entry point payload (without the start code).
pub fn parse_entry_point(payload: &[u8], sequence: &SequenceHeader) -> Result<EntryPoint> {
    if sequence.profile != PROFILE_ADVANCED {
        return Err(invalid("entry point only exists for Advanced profile"));
    }
    let mut br = BitReader::new(payload);
    let broken_link = br.read_bool()?;
    let closed_entry = br.read_bool()?;
    let panscan = br.read_bool()?;
    let refdist_flag = br.read_bool()?;
    let loop_filter = br.read_bool()?;
    let fastuvmc = br.read_bool()?;
    let extended_mv = br.read_bool()?;
    let dquant = br.read(2)? as u8;
    let vstransform = br.read_bool()?;
    let overlap = br.read_bool()?;
    let quantizer_mode = br.read(2)? as u8;
    for _ in 0..sequence.hrd_num_leaky_buckets {
        let _hrd_full = br.read(8)?;
    }
    let (coded_width, coded_height) = if br.read_bool()? {
        ((br.read(12)? + 1) << 1, (br.read(12)? + 1) << 1)
    } else {
        (sequence.max_coded_width, sequence.max_coded_height)
    };
    let extended_dmv = if extended_mv { br.read_bool()? } else { false };
    let range_mapy = if br.read_bool()? {
        Some(br.read(3)? as u8)
    } else {
        None
    };
    let range_mapuv = if br.read_bool()? {
        Some(br.read(3)? as u8)
    } else {
        None
    };
    Ok(EntryPoint {
        broken_link,
        closed_entry,
        panscan,
        refdist_flag,
        coded_width,
        coded_height,
        loop_filter,
        fastuvmc,
        extended_mv,
        extended_dmv,
        dquant,
        vstransform,
        overlap,
        quantizer_mode,
        range_mapy,
        range_mapuv,
    })
}

/// Locate the payload of the first start code with the given value.
pub fn find_start_code(data: &[u8], code: u8) -> Option<&[u8]> {
    let mut index = 0;
    while index + 4 <= data.len() {
        if data[index] == 0
            && data[index + 1] == 0
            && data[index + 2] == 1
            && data[index + 3] == code
        {
            return Some(&data[index + 4..]);
        }
        index += 1;
    }
    None
}

/// Picture type from an Advanced-profile frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureType {
    I,
    P,
    B,
    Bi,
    SkippedP,
}

/// Fields of the Advanced-profile frame header that do not need the block
/// layer: frame coding mode and picture type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// 0 progressive, 1 frame-interlace, 2 field-interlace.
    pub fcm: u8,
    pub field_mode: bool,
    pub picture_type: PictureType,
}

fn decode012(br: &mut BitReader) -> Result<u8> {
    if !br.read_bool()? {
        Ok(0)
    } else {
        Ok(br.read(1)? as u8 + 1)
    }
}

fn get_unary(br: &mut BitReader, len: u32) -> Result<u32> {
    let mut i = 0;
    while i < len && br.read_bool()? {
        i += 1;
    }
    Ok(i)
}

/// Parse an Advanced-profile frame header payload (without the start code).
pub fn parse_frame_header(payload: &[u8], sequence: &SequenceHeader) -> Result<FrameHeader> {
    if sequence.profile != PROFILE_ADVANCED {
        return Err(invalid(
            "frame headers are only parsed for Advanced profile",
        ));
    }
    let mut br = BitReader::new(payload);
    let (fcm, field_mode) = if sequence.interlace {
        let fcm = decode012(&mut br)?;
        (fcm, fcm == 2)
    } else {
        (0, false)
    };
    let picture_type = if field_mode {
        let fptype = br.read(3)? as u8;
        if fptype & 4 != 0 {
            if fptype & 2 != 0 {
                PictureType::Bi
            } else {
                PictureType::B
            }
        } else if fptype & 2 != 0 {
            PictureType::P
        } else {
            PictureType::I
        }
    } else {
        match get_unary(&mut br, 4)? {
            0 => PictureType::P,
            1 => PictureType::B,
            2 => PictureType::I,
            3 => PictureType::Bi,
            4 => PictureType::SkippedP,
            _ => return Err(invalid("invalid picture type")),
        }
    };
    Ok(FrameHeader {
        fcm,
        field_mode,
        picture_type,
    })
}

/// Escape-3 run/level widths, which the reference keeps for the lifetime of
/// the decoder rather than resetting per picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Esc3 {
    pub level_length: u32,
    pub run_length: u32,
}

/// One resync-marker slice (`0x0000010B`) of an Advanced-profile picture.
///
/// The payload is already unescaped and `bit_offset` points at the first
/// macroblock bit after the slice start position and optional slice header.
#[derive(Clone, Debug)]
pub struct Slice {
    pub mby_start: usize,
    pub payload: Vec<u8>,
    pub bit_offset: usize,
}

/// Parse the `0x0B` slices that follow a frame start code.
///
/// Slice headers are accepted when they repeat the picture parameters of the
/// frame header; a slice that changes them is reported as unsupported because
/// the macroblock state of the picture would have to be rebuilt.
pub fn parse_slices(
    extras: &[&[u8]],
    sequence: &SequenceHeader,
    entry: &EntryPoint,
    first: &advanced::AdvancedFrameHeader,
) -> Result<Vec<Slice>> {
    let mut slices = Vec::with_capacity(extras.len());
    for extra in extras {
        let payload = unescape(extra);
        let mut br = BitReader::new(&payload);
        let mby_start = br.read(9)? as usize;
        let has_header = br.read_bool()?;
        let bit_offset = if has_header {
            let header = advanced::parse_advanced_frame_header_at(&payload, 10, sequence, entry)?;
            if header.picture_type != first.picture_type
                || header.pq != first.pq
                || header.ttmbf != first.ttmbf
                || header.ttfrm != first.ttfrm
                || header.condover != first.condover
            {
                return Err(Error::Unsupported(
                    "vc1: slice headers that change picture parameters".into(),
                ));
            }
            header.bits
        } else {
            10
        };
        slices.push(Slice {
            mby_start,
            payload,
            bit_offset,
        });
    }
    Ok(slices)
}

/// Split an Annex-G elementary stream into `(start code, payload)` pieces.
pub fn split_start_codes(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut pieces = Vec::new();
    let mut index = 0;
    let mut current: Option<(u8, usize)> = None;
    while index + 4 <= data.len() {
        if data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1 {
            if let Some((code, start)) = current.take() {
                pieces.push((code, &data[start..index]));
            }
            current = Some((data[index + 3], index + 4));
            index += 4;
        } else {
            index += 1;
        }
    }
    if let Some((code, start)) = current {
        pieces.push((code, &data[start..]));
    }
    pieces
}
