//! AAC decoder (LC, HE-AAC v1/v2, Main, LTP, SSR, ER AAC LC/LD).
//!
//! Implements the MPEG-4 AAC Low Complexity tool set used by MP4/MKV tracks
//! (`mp4a` with an AudioSpecificConfig) and by ADTS streams from MPEG-TS:
//! AudioSpecificConfig and program config elements, ADTS headers with CRC,
//! SCE/CPE/LFE/CCE/DSE/FIL elements, individual channel stream info, section
//! data, scalefactors, the eleven spectral Huffman codebooks with escapes,
//! mid/side and intensity stereo, perceptual noise substitution, TNS, pulse
//! data, long/start/short/stop window sequences with sine and KBD shapes,
//! IMDCT and overlap-add, and FFmpeg's channel order for layouts up to 7.1
//! plus PCE height-extension layers (top and bottom).
//!
//! The other general audio object types FFmpeg decodes share that core: AAC
//! Main (backward-adaptive frequency-domain prediction), AAC LTP (long-term
//! prediction through a forward MDCT of the past output), SSR (decoded as LC
//! with its gain control skipped, as FFmpeg does), and the error resilient
//! ER AAC LC and ER AAC LD (512-sample frames, low-overlap window) without
//! resilience tools. ADTS frames may carry several raw data blocks.
//!
//! HE-AAC v1/v2 are decoded by the SBR (`sbr`) and Parametric Stereo (`ps`)
//! modules: explicit and implicit signalling, QMF analysis/synthesis at the
//! doubled rate (or downsampled when the config asks for it), patches,
//! envelopes, noise, sinusoids and PS mixing. No input is allowed to panic.
//!
//! `#![forbid(unsafe_code)]`, no external dependencies.

#![forbid(unsafe_code)]
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]
#![allow(clippy::manual_memcpy, clippy::assign_op_pattern)]
#![allow(clippy::excessive_precision)]

use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

mod bits;
mod decode;
mod huffman;
mod imdct;
mod ps;
mod sbr;
mod sbr_tables;
mod tables;

use bits::Bits;
use decode::{
    AOT_ER_LC, AOT_ER_LD, AOT_LC, AOT_LTP, AOT_MAIN, Element, LtpTools, Params, Tables, is_er,
};
use huffman::Huffman;
use imdct::{Transform, WindowSet};
use tables::{NUM_SWB_128, NUM_SWB_960, NUM_SWB_1024, SWB_LONG, SWB_LONG960, SWB_SHORT};

pub const SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

pub const SCE: u8 = 0;
pub const CPE: u8 = 1;
pub const CCE: u8 = 2;
pub const LFE: u8 = 3;
pub const DSE: u8 = 4;
pub const PCE: u8 = 5;
pub const FIL: u8 = 6;
pub const END: u8 = 7;

pub const FRONT: u8 = 0;
pub const SIDE: u8 = 1;
pub const BACK: u8 = 2;
pub const LFE_POS: u8 = 3;
pub const CC_POS: u8 = 4;
pub const OFF: u8 = 5;

/// Element type/id/position/height-layer quads describing a channel layout.
/// Height layer 0 is the base plane, 1 is top and 2 is bottom (ISO 14496-3
/// `height_extension_element`).
type LayoutMap = Vec<(u8, u8, u8, u8)>;

/// Default channel layouts, as element type/id/position/height quads
/// (ISO table 1.17; every default layout sits on the base plane).
fn default_layout(config: u8) -> Result<LayoutMap> {
    let map: &[(u8, u8, u8, u8)] = match config {
        1 => &[(SCE, 0, FRONT, 0)],
        2 => &[(CPE, 0, FRONT, 0)],
        3 => &[(SCE, 0, FRONT, 0), (CPE, 0, FRONT, 0)],
        4 => &[(SCE, 0, FRONT, 0), (CPE, 0, FRONT, 0), (SCE, 1, BACK, 0)],
        5 => &[(SCE, 0, FRONT, 0), (CPE, 0, FRONT, 0), (CPE, 1, BACK, 0)],
        6 => &[
            (SCE, 0, FRONT, 0),
            (CPE, 0, FRONT, 0),
            (CPE, 1, BACK, 0),
            (LFE, 0, LFE_POS, 0),
        ],
        // FFmpeg assumes the common (mis-signalled) 7.1 layout: the second
        // front pair is treated as back channels.
        7 => &[
            (SCE, 0, FRONT, 0),
            (CPE, 0, FRONT, 0),
            (CPE, 1, BACK, 0),
            (CPE, 2, BACK, 0),
            (LFE, 0, LFE_POS, 0),
        ],
        11 => &[
            (SCE, 0, FRONT, 0),
            (CPE, 0, FRONT, 0),
            (CPE, 1, BACK, 0),
            (SCE, 1, BACK, 0),
            (LFE, 0, LFE_POS, 0),
        ],
        12 => &[
            (SCE, 0, FRONT, 0),
            (CPE, 0, FRONT, 0),
            (CPE, 1, BACK, 0),
            (CPE, 2, BACK, 0),
            (LFE, 0, LFE_POS, 0),
        ],
        14 => &[
            (SCE, 0, FRONT, 0),
            (CPE, 0, FRONT, 0),
            (CPE, 1, BACK, 0),
            (LFE, 0, LFE_POS, 0),
            (CPE, 2, FRONT, 0),
        ],
        _ => {
            return Err(Error::Unsupported(format!(
                "aac: default channel configuration {config}"
            )));
        }
    };
    Ok(map.to_vec())
}

/// Parsed AudioSpecificConfig.
struct AudioConfig {
    object_type: u8,
    sampling_index: usize,
    sample_rate: u32,
    frame_length_short: bool,
    layout: LayoutMap,
    /// An indexed channel configuration, whose elements FFmpeg maps by position.
    positional: bool,
    /// 1 = SBR signalled, -1 = implicit/possible, 0 = not present.
    sbr: i8,
    /// 1 = PS signalled, -1 = possible, 0 = not present.
    ps: i8,
    ext_sample_rate: u32,
}

/// Object types decoded natively: AAC Main (backward-adaptive prediction),
/// LC, SSR (decoded as LC without its gain control, as FFmpeg does), LTP,
/// and the error resilient ER AAC LC and ER AAC LD without resilience tools.
fn check_object_type(object_type: u8, frame_length_short: bool) -> Result<()> {
    match object_type {
        AOT_MAIN | AOT_LC | 3 | AOT_ER_LC => Ok(()),
        // FFmpeg's LTP transform assumes 1024-sample frames, and its LD
        // filterbank 512-sample ones (it runs the 512 MDCT on 480 frames).
        AOT_LTP | AOT_ER_LD if !frame_length_short => Ok(()),
        _ => Err(Error::Unsupported(format!(
            "aac: audio object type {object_type}{}",
            if frame_length_short { " (960)" } else { "" }
        ))),
    }
}

fn read_aot(bits: &mut Bits) -> Result<u8> {
    let value = bits.read(5)? as u8;
    if value == 31 {
        Ok(32 + bits.read(6)? as u8)
    } else {
        Ok(value)
    }
}

fn read_sampling(bits: &mut Bits) -> Result<(usize, u32)> {
    let index = bits.read(4)? as usize;
    if index == 15 {
        let rate = bits.read(24)?;
        if rate == 0 {
            return Err(Error::Invalid("aac: zero explicit sample rate".into()));
        }
        let index = SAMPLE_RATES.iter().position(|&r| r == rate).unwrap_or(13);
        Ok((index, rate))
    } else if index < 13 {
        Ok((index, SAMPLE_RATES[index]))
    } else {
        Err(Error::Invalid(format!("aac: sampling index {index}")))
    }
}

fn parse_audio_specific_config(data: &[u8]) -> Result<AudioConfig> {
    let mut bits = Bits::new(data);
    let mut object_type = read_aot(&mut bits)?;
    let mut explicit_sbr = false;
    let mut explicit_ps = false;
    let mut ext_index = 0usize;
    let mut ext_rate = 0u32;
    // ISO/IEC 14496-3 1.6.2.1: the core rate and channels come before the SBR extension.
    let (sampling_index, sample_rate) = read_sampling(&mut bits)?;
    let channel_config = bits.read(4)? as u8;
    if object_type == 5 || object_type == 29 {
        explicit_sbr = true;
        explicit_ps = object_type == 29;
        let (index, rate) = read_sampling(&mut bits)?;
        ext_index = index;
        ext_rate = rate;
        object_type = read_aot(&mut bits)?;
    }
    if bits.bits_left() < 1 {
        return Err(Error::Invalid("aac: truncated AudioSpecificConfig".into()));
    }
    let frame_length_short = bits.bit()?;
    let depends = bits.bit()?;
    if depends {
        bits.skip(14)?;
    }
    let extension = bits.bit()?;
    if object_type == 6 || object_type == 20 {
        bits.skip(3)?;
    }
    let layout = if channel_config == 0 {
        bits.skip(4)?;
        parse_pce(&mut bits, 0)?.0
    } else {
        default_layout(channel_config)?
    };
    if is_er(object_type) {
        // Error resilience tools (VCB11, RVLC, HCR) and the error protection
        // configuration are not decoded, by FFmpeg either.
        if extension {
            let resilience = bits.read(3)?;
            if resilience != 0 {
                return Err(Error::Unsupported(format!(
                    "aac: error resilience flags {resilience:#x}"
                )));
            }
            bits.skip(1)?; // extensionFlag3
        }
        let ep_config = bits.read(2)?;
        if ep_config != 0 {
            return Err(Error::Unsupported(format!("aac: epConfig {ep_config}")));
        }
        if !matches!(channel_config, 1..=7 | 11 | 12) {
            return Err(Error::Unsupported(format!(
                "aac: ER channel configuration {channel_config}"
            )));
        }
        if object_type == AOT_ER_LD && !(3..=7).contains(&sampling_index) {
            return Err(Error::Unsupported(format!(
                "aac: ER AAC LD at {sample_rate} Hz"
            )));
        }
    }
    let mut sbr = if explicit_sbr { 1i8 } else { -1i8 };
    let mut ps = if explicit_ps { 1i8 } else { -1i8 };
    if !extension {
        while bits.bits_left() > 15 {
            if bits.peek(11)? == 0x2b7 {
                bits.skip(11)?;
                let ext = read_aot(&mut bits)?;
                if ext == 5 {
                    sbr = bits.bit()? as i8;
                    if sbr == 1 {
                        let (index, rate) = read_sampling(&mut bits)?;
                        ext_index = index;
                        ext_rate = rate;
                        if rate == sample_rate {
                            sbr = -1;
                        }
                    }
                }
                if bits.bits_left() > 11 && bits.peek(11)? == 0x548 {
                    bits.skip(11)?;
                    ps = bits.bit()? as i8;
                }
                break;
            }
            bits.skip(1)?;
        }
    }
    check_object_type(object_type, frame_length_short)?;
    // Parametric Stereo only exists for a one-channel core; a CPE or any
    // multichannel layout carries real stereo and must not be folded into PS.
    let core_channels: usize = layout
        .iter()
        .map(|&(kind, _, _, _)| if kind == CPE { 2 } else { 1 })
        .sum();
    if ps == -1 && core_channels > 1 {
        ps = 0;
    }
    if ps == -1 && sbr == 1 && core_channels == 1 {
        ps = 1;
    }
    if sbr == 0 {
        ps = 0;
    }
    let _ = (ext_index, explicit_ps);
    Ok(AudioConfig {
        object_type,
        sampling_index,
        sample_rate,
        frame_length_short,
        layout,
        positional: channel_config != 0,
        sbr,
        ps,
        ext_sample_rate: ext_rate,
    })
}

/// Read the height extension carried by the PCE comment field.
///
/// ISO/IEC 14496-3 puts a `height_extension_element` in `comment_field_data`
/// when the comment starts with the 0xAC sync byte and is long enough for the
/// two-bit height of every front/side/back element. Height 0 is the base
/// plane, 1 is top and 2 is bottom. The extension groups the elements by
/// height layer, with LFE and coupling elements belonging to the base layer;
/// that is the order the channel allocator expects.
fn read_height_extension(
    bits: &mut Bits,
    comment_bits: usize,
    num_front: usize,
    num_side: usize,
    num_back: usize,
    front: &[(u8, u8, u8, u8)],
    side: &[(u8, u8, u8, u8)],
    back: &[(u8, u8, u8, u8)],
    lfe: &[(u8, u8, u8, u8)],
    cc: &[(u8, u8, u8, u8)],
) -> Result<(Option<LayoutMap>, usize)> {
    let height_bits = 2 * (num_front + num_side + num_back);
    if comment_bits < 16 + height_bits || bits.peek(8)? != 0xAC {
        return Ok((None, 0));
    }
    bits.skip(8)?;
    let mut heights = Vec::with_capacity(num_front + num_side + num_back);
    let mut valid = true;
    for _ in 0..num_front + num_side + num_back {
        let height = bits.read(2)? as u8;
        valid &= height <= 2;
        heights.push(height);
    }
    let consumed = 8 + height_bits;
    if !valid {
        // FFmpeg still consumes the extension bits but keeps the declaration
        // order when a height tag is outside 0..=2.
        return Ok((None, consumed));
    }
    let front_heights = &heights[..num_front];
    let side_heights = &heights[num_front..num_front + num_side];
    let back_heights = &heights[num_front + num_side..];
    let mut layout =
        Vec::with_capacity(front.len() + side.len() + back.len() + lfe.len() + cc.len());
    for layer in 0..3u8 {
        for (elements, layer_heights) in [
            (front, front_heights),
            (side, side_heights),
            (back, back_heights),
        ] {
            for (element, &height) in elements.iter().zip(layer_heights) {
                if height == layer {
                    layout.push((element.0, element.1, element.2, layer));
                }
            }
        }
        if layer == 0 {
            // LFE and coupling elements only exist on the base plane.
            for element in lfe.iter().chain(cc.iter()) {
                layout.push((element.0, element.1, element.2, 0));
            }
        }
    }
    Ok((Some(layout), consumed))
}

/// Parse a program config element. Returns the layout map and its sampling index.
fn parse_pce(bits: &mut Bits, align_ref: usize) -> Result<(LayoutMap, usize)> {
    bits.skip(2)?; // object_type
    let sampling_index = bits.read(4)? as usize;
    let num_front = bits.read(4)? as usize;
    let num_side = bits.read(4)? as usize;
    let num_back = bits.read(4)? as usize;
    let num_lfe = bits.read(2)? as usize;
    let num_assoc = bits.read(3)? as usize;
    let num_cc = bits.read(4)? as usize;
    if bits.bit()? {
        bits.skip(4)?;
    }
    if bits.bit()? {
        bits.skip(4)?;
    }
    if bits.bit()? {
        bits.skip(3)?;
    }
    let needed =
        5 * (num_front + num_side + num_back + num_cc) + 4 * (num_lfe + num_assoc + num_cc);
    if bits.bits_left() < needed as isize {
        return Err(Error::Invalid("aac: PCE overread".into()));
    }
    let mut front = Vec::with_capacity(num_front);
    let mut side = Vec::with_capacity(num_side);
    let mut back = Vec::with_capacity(num_back);
    let mut lfe = Vec::with_capacity(num_lfe);
    let mut cc = Vec::with_capacity(num_cc);
    for (count, pos, elements) in [
        (num_front, FRONT, &mut front),
        (num_side, SIDE, &mut side),
        (num_back, BACK, &mut back),
        (num_lfe, LFE_POS, &mut lfe),
    ] {
        for _ in 0..count {
            let kind = match pos {
                LFE_POS => LFE,
                _ => {
                    if bits.bit()? {
                        CPE
                    } else {
                        SCE
                    }
                }
            };
            let id = bits.read(4)? as u8;
            elements.push((kind, id, pos, 0));
        }
    }
    bits.skip(4 * num_assoc)?;
    for _ in 0..num_cc {
        bits.bit()?;
        let id = bits.read(4)? as u8;
        cc.push((CCE, id, CC_POS, 0));
    }
    bits.align(align_ref)?;
    let comment = bits.read(8)? as usize;
    let comment_bits = comment * 8;
    if bits.bits_left() < comment_bits as isize {
        return Err(Error::Invalid("aac: PCE comment overread".into()));
    }
    let mut layout: LayoutMap = front
        .iter()
        .chain(side.iter())
        .chain(back.iter())
        .chain(lfe.iter())
        .chain(cc.iter())
        .copied()
        .collect();
    let mut remaining = comment_bits;
    let (reordered, consumed) = read_height_extension(
        bits,
        comment_bits,
        num_front,
        num_side,
        num_back,
        &front,
        &side,
        &back,
        &lfe,
        &cc,
    )?;
    if let Some(reordered) = reordered {
        layout = reordered;
    }
    remaining -= consumed;
    bits.skip(remaining)?;
    Ok((layout, sampling_index))
}

/// ADTS header fields.
struct AdtsHeader {
    object_type: u8,
    sampling_index: usize,
    sample_rate: u32,
    channel_config: u8,
    crc_absent: bool,
    frame_length: usize,
    raw_blocks: usize,
    header_len: usize,
}

fn parse_adts(data: &[u8]) -> Result<AdtsHeader> {
    if data.len() < 7 {
        return Err(Error::Eof);
    }
    let mut bits = Bits::new(data);
    if bits.read(12)? != 0xfff {
        return Err(Error::Invalid("aac: ADTS sync".into()));
    }
    bits.skip(1)?; // ID
    bits.skip(2)?; // layer
    let crc_absent = bits.bit()?;
    let profile = bits.read(2)? as u8;
    let sampling_index = bits.read(4)? as usize;
    if sampling_index >= 13 {
        return Err(Error::Invalid("aac: ADTS sample rate index".into()));
    }
    bits.skip(1)?; // private
    let channel_config = bits.read(3)? as u8;
    bits.skip(2)?; // original/home
    bits.skip(2)?; // copyright
    let frame_length = bits.read(13)? as usize;
    bits.skip(11)?; // fullness
    let raw_blocks = bits.read(2)? as usize + 1;
    let header_len = if crc_absent { 7 } else { 9 };
    if frame_length < header_len || frame_length > data.len() {
        return Err(Error::Invalid("aac: ADTS frame length".into()));
    }
    Ok(AdtsHeader {
        object_type: profile + 1,
        sampling_index,
        sample_rate: SAMPLE_RATES[sampling_index],
        channel_config,
        crc_absent,
        frame_length,
        raw_blocks,
        header_len,
    })
}

/// CRC-16/ANSI (poly 0x8005, init 0xffff, no final xor) over an ADTS frame with
/// the CRC field omitted. A valid frame leaves a zero remainder.
pub fn adts_crc(frame: &[u8], header_len: usize) -> u16 {
    let mut crc = 0xffffu16;
    for (i, byte) in frame.iter().enumerate() {
        if header_len == 9 && (i == 3 || i == 4) {
            continue;
        }
        crc ^= (*byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

struct Layout {
    mask: u64,
    /// Output channel -> (element kind, element id, channel in element).
    channels: Vec<(u8, u8, u8)>,
    /// Every allocated element.
    elements: Vec<(u8, u8)>,
}

/// AVChannel indices used by FFmpeg's AAC channel map, per height layer.
const AV_FRONT_LEFT: i32 = 0;
const AV_FRONT_RIGHT: i32 = 1;
const AV_FRONT_CENTER: i32 = 2;
const AV_LOW_FREQUENCY: i32 = 3;
const AV_BACK_LEFT: i32 = 4;
const AV_BACK_RIGHT: i32 = 5;
const AV_FRONT_LEFT_OF_CENTER: i32 = 6;
const AV_FRONT_RIGHT_OF_CENTER: i32 = 7;
const AV_BACK_CENTER: i32 = 8;
const AV_SIDE_LEFT: i32 = 9;
const AV_SIDE_RIGHT: i32 = 10;
const AV_TOP_CENTER: i32 = 12;
const AV_TOP_FRONT_LEFT: i32 = 13;
const AV_TOP_FRONT_CENTER: i32 = 14;
const AV_TOP_FRONT_RIGHT: i32 = 15;
const AV_TOP_BACK_LEFT: i32 = 16;
const AV_TOP_BACK_CENTER: i32 = 17;
const AV_TOP_BACK_RIGHT: i32 = 18;
const AV_LOW_FREQUENCY_2: i32 = 35;
const AV_TOP_SIDE_LEFT: i32 = 36;
const AV_TOP_SIDE_RIGHT: i32 = 37;
const AV_BOTTOM_FRONT_CENTER: i32 = 38;
const AV_BOTTOM_FRONT_LEFT: i32 = 39;
const AV_BOTTOM_FRONT_RIGHT: i32 = 40;
const AV_NONE: i32 = -1;
const AV_UNUSED: i32 = -2;

/// FFmpeg's channel tables: [height layer][position - 1][channel in run].
fn channel_map(layer: u8, pos: u8) -> [i32; 6] {
    match (layer, pos) {
        (0, FRONT) => [
            AV_FRONT_CENTER,
            AV_FRONT_LEFT_OF_CENTER,
            AV_FRONT_RIGHT_OF_CENTER,
            AV_FRONT_LEFT,
            AV_FRONT_RIGHT,
            AV_NONE,
        ],
        (0, SIDE) | (0, BACK) => [
            AV_UNUSED,
            AV_SIDE_LEFT,
            AV_SIDE_RIGHT,
            AV_BACK_LEFT,
            AV_BACK_RIGHT,
            AV_BACK_CENTER,
        ],
        (0, LFE_POS) => [
            AV_LOW_FREQUENCY,
            AV_LOW_FREQUENCY_2,
            AV_NONE,
            AV_NONE,
            AV_NONE,
            AV_NONE,
        ],
        (1, FRONT) => [
            AV_TOP_FRONT_CENTER,
            AV_NONE,
            AV_NONE,
            AV_TOP_FRONT_LEFT,
            AV_TOP_FRONT_RIGHT,
            AV_NONE,
        ],
        (1, SIDE) => [
            AV_UNUSED,
            AV_TOP_SIDE_LEFT,
            AV_TOP_SIDE_RIGHT,
            AV_NONE,
            AV_NONE,
            AV_TOP_CENTER,
        ],
        (1, BACK) => [
            AV_UNUSED,
            AV_NONE,
            AV_NONE,
            AV_TOP_BACK_LEFT,
            AV_TOP_BACK_RIGHT,
            AV_TOP_BACK_CENTER,
        ],
        (2, FRONT) => [
            AV_BOTTOM_FRONT_CENTER,
            AV_NONE,
            AV_NONE,
            AV_BOTTOM_FRONT_LEFT,
            AV_BOTTOM_FRONT_RIGHT,
            AV_NONE,
        ],
        _ => [AV_NONE; 6],
    }
}

struct Mapped {
    av: u64,
    kind: u8,
    id: u8,
}

fn bit(position: i32) -> u64 {
    if position < 0 { 0 } else { 1u64 << position }
}

fn count_paired_channels(
    map: &[(u8, u8, u8, u8)],
    layer: u8,
    pos: u8,
    start: usize,
) -> Option<usize> {
    let mut channels = 0usize;
    let mut first_cpe = false;
    let mut sce_parity = false;
    for &(kind, _, element_pos, element_layer) in &map[start..] {
        if element_pos != pos || element_layer != layer {
            break;
        }
        if kind == CPE {
            if sce_parity {
                if pos == FRONT && !first_cpe {
                    sce_parity = false;
                } else {
                    return None;
                }
            }
            channels += 2;
            first_cpe = true;
        } else {
            channels += 1;
            if pos != LFE_POS {
                sce_parity = !sce_parity;
            }
        }
    }
    if sce_parity && pos == FRONT && first_cpe {
        return None;
    }
    Some(channels)
}

/// Consume one position run of the current height layer, exactly like FFmpeg's
/// `assign_channels`. Returns false when the run is malformed or empty.
fn assign_channels(
    map: &[(u8, u8, u8, u8)],
    mapped: &mut Vec<Mapped>,
    layer: u8,
    pos: u8,
    cursor: &mut usize,
) -> bool {
    let Some(mut channels) = count_paired_channels(map, layer, pos, *cursor) else {
        return false;
    };
    if channels > 5 {
        return false;
    }
    let positions = channel_map(layer, pos);
    if pos == LFE_POS {
        let mut j = 0;
        while channels > 0 {
            if positions[j] == AV_NONE {
                return false;
            }
            mapped.push(Mapped {
                av: bit(positions[j]),
                kind: map[*cursor].0,
                id: map[*cursor].1,
            });
            *cursor += 1;
            channels -= 1;
            j += 1;
        }
        return true;
    }
    while channels & 1 == 1 {
        if positions[0] == AV_NONE {
            return false;
        }
        if positions[0] == AV_UNUSED {
            break;
        }
        mapped.push(Mapped {
            av: bit(positions[0]),
            kind: map[*cursor].0,
            id: map[*cursor].1,
        });
        *cursor += 1;
        channels -= 1;
    }
    let mut j = if pos != SIDE && channels <= 3 { 3 } else { 1 };
    while channels >= 2 {
        if positions[j] == AV_NONE || positions[j + 1] == AV_NONE {
            return false;
        }
        let kind = map[*cursor].0;
        if kind == CPE {
            mapped.push(Mapped {
                av: bit(positions[j]) | bit(positions[j + 1]),
                kind: CPE,
                id: map[*cursor].1,
            });
            *cursor += 1;
        } else {
            mapped.push(Mapped {
                av: bit(positions[j]),
                kind: SCE,
                id: map[*cursor].1,
            });
            mapped.push(Mapped {
                av: bit(positions[j + 1]),
                kind: SCE,
                id: map[*cursor + 1].1,
            });
            *cursor += 2;
        }
        channels -= 2;
        j += 2;
    }
    while channels & 1 == 1 {
        if positions[5] == AV_NONE {
            return false;
        }
        mapped.push(Mapped {
            av: bit(positions[5]),
            kind: map[*cursor].0,
            id: map[*cursor].1,
        });
        *cursor += 1;
        channels -= 1;
    }
    true
}

/// Rewrite the layout in FFmpeg's native channel order (`sniff_channel_order`
/// with the normal channel map). Output channels then follow the AVChannel
/// enum order rather than the order elements appear in the bitstream.
fn sniff_order(map: &[(u8, u8, u8, u8)]) -> Vec<(u8, u8, u8)> {
    let mut mapped: Vec<Mapped> = Vec::new();
    let mut cursor = 0usize;
    for layer in 0..3u8 {
        for pos in [FRONT, SIDE, BACK, LFE_POS] {
            if !assign_channels(map, &mut mapped, layer, pos, &mut cursor) {
                // Malformed layout: keep the declaration order with an unknown
                // position instead of dropping channels. Coupling elements do
                // not produce an output channel.
                return map
                    .iter()
                    .filter(|&&(_, _, pos, _)| pos != CC_POS && pos != OFF)
                    .map(|&(kind, id, _, _)| (kind, id, 0))
                    .collect();
            }
        }
        // PCE coupling elements belong to the base layer but have no output
        // channels. Allocation below still retains them for CCE decoding.
        while map
            .get(cursor)
            .is_some_and(|&(_, _, pos, height)| pos == CC_POS && height == layer)
        {
            cursor += 1;
        }
    }
    // Stable sort by channel position, exactly like FFmpeg's bubble pass.
    mapped.sort_by_key(|entry| entry.av);
    mapped
        .into_iter()
        .map(|entry| (entry.kind, entry.id, 0))
        .collect()
}

fn build_layout(map: &[(u8, u8, u8, u8)]) -> Result<Layout> {
    let ordered = sniff_order(map);
    let mut channels = Vec::new();
    let mut elements: Vec<(u8, u8)> = Vec::new();
    // Coupling elements produce no output channel but must be allocated so the
    // CCE payload can be decoded and applied to its targets.
    for &(kind, id, pos, _) in map {
        if pos != OFF && !elements.contains(&(kind, id)) {
            elements.push((kind, id));
        }
    }
    for &(kind, id, _) in &ordered {
        if !elements.contains(&(kind, id)) {
            elements.push((kind, id));
        }
        let count = if kind == CPE { 2 } else { 1 };
        for ch in 0..count {
            channels.push((kind, id, ch));
        }
    }
    if channels.is_empty() || channels.len() > 8 {
        return Err(Error::Unsupported(format!(
            "aac: {} output channels",
            channels.len()
        )));
    }
    let mut mapped = Vec::new();
    let mut cursor = 0;
    for layer in 0..3u8 {
        for position in [FRONT, SIDE, BACK, LFE_POS] {
            if !assign_channels(map, &mut mapped, layer, position, &mut cursor) {
                return Ok(Layout {
                    channels,
                    elements,
                    mask: 0,
                });
            }
        }
        while map
            .get(cursor)
            .is_some_and(|&(_, _, pos, height)| pos == CC_POS && height == layer)
        {
            cursor += 1;
        }
    }
    let mask = mapped.iter().fold(0, |mask, entry| mask | entry.av);
    Ok(Layout {
        channels,
        elements,
        mask,
    })
}

/// Decoder state.
pub struct Decoder {
    object_type: u8,
    ltp: Option<LtpTools>,
    /// ER AAC LD low-overlap slope (sine, 128 samples).
    ld_short: Vec<f32>,
    /// Element order of an error resilient frame (empty otherwise).
    er_elements: Vec<(u8, u8)>,
    sample_rate: u32,
    core_sample_rate: u32,
    ext_sample_rate: u32,
    sbr_signalled: i8,
    sbr_enabled: bool,
    downsampled: bool,
    ps_enabled: bool,
    output_channels: usize,
    sbr_l: Vec<f32>,
    sbr_r: Vec<f32>,
    sampling_index: usize,
    frame_length_short: bool,
    m: usize,
    adts: bool,
    layout: Layout,
    /// See `AudioConfig::positional`.
    positional: bool,
    configured: bool,
    elements: Vec<Option<Element>>,
    transforms: (Transform, Transform),
    synthesis_buf: Vec<f32>,
    synthesis_out: Vec<f32>,
    windows: WindowSet,
    random_state: u32,
    queue: VecDeque<(AudioFrame, u64)>,
    received_mask: u64,
    next_pts: i64,
    time_base: Rational,
    trim_start: usize,
    trim_end: Option<usize>,
    delivered: usize,
    /// ADTS CRC mismatches observed. Decoding continues, as FFmpeg does.
    pub crc_errors: u64,
    huffman: Huffman,
    sf_huffman: Huffman,
    cbrt: Vec<f32>,
}

impl Decoder {
    /// Create a decoder from the container stream description. A non-empty
    /// `extradata` is an AudioSpecificConfig; otherwise the input is ADTS.
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(Error::Invalid(format!(
                "aac: invalid time_base {}/{}",
                stream.time_base.num, stream.time_base.den
            )));
        }
        let config = if stream.extradata.is_empty() {
            None
        } else {
            Some(parse_audio_specific_config(&stream.extradata)?)
        };
        if config.as_ref().is_some_and(|c| c.sample_rate == 0) {
            return Err(Error::Unsupported("aac: sample rate 0".into()));
        }
        let core_sample_rate = config
            .as_ref()
            .map_or(stream.sample_rate, |c| c.sample_rate);
        let sbr_signalled = config.as_ref().map_or(-1, |c| c.sbr);
        let ext_sample_rate = config.as_ref().map_or(0, |c| c.ext_sample_rate);
        let ps_signalled = config.as_ref().map_or(0, |c| c.ps);
        let sbr_enabled = sbr_signalled == 1;
        let ps_enabled = sbr_enabled && ps_signalled == 1;
        let qmf_rate = 2 * core_sample_rate;
        let sample_rate = if sbr_enabled {
            if ext_sample_rate == 0 {
                qmf_rate
            } else {
                ext_sample_rate
            }
        } else {
            core_sample_rate
        };
        let downsampled = sbr_enabled && sample_rate < qmf_rate;
        let sampling_index = config.as_ref().map_or_else(
            || {
                SAMPLE_RATES
                    .iter()
                    .position(|&r| r == core_sample_rate)
                    .unwrap_or(4)
            },
            |c| c.sampling_index,
        );
        if sampling_index >= 13 {
            return Err(Error::Unsupported(format!(
                "aac: sample rate {sample_rate}"
            )));
        }
        let frame_length_short = config.as_ref().is_some_and(|c| c.frame_length_short);
        let m = frame_samples(
            config.as_ref().map_or(AOT_LC, |c| c.object_type),
            frame_length_short,
        );
        let layout = match &config {
            Some(c) => build_layout(&c.layout)?,
            None => build_layout(&[(SCE, 0, FRONT, 0)])?,
        };
        let output_channels = if ps_enabled { 2 } else { layout.channels.len() };
        let object_type = config.as_ref().map_or(AOT_LC, |c| c.object_type);
        let er_elements = match &config {
            Some(c) if is_er(c.object_type) => c.layout.iter().map(|e| (e.0, e.1)).collect(),
            _ => Vec::new(),
        };
        let mut decoder = Self {
            object_type,
            ltp: None,
            ld_short: Vec::new(),
            er_elements,
            sample_rate,
            core_sample_rate,
            ext_sample_rate,
            sbr_signalled,
            sbr_enabled,
            downsampled,
            ps_enabled,
            output_channels,
            sbr_l: vec![0.0; 2048],
            sbr_r: vec![0.0; 2048],
            sampling_index,
            frame_length_short,
            m,
            adts: config.is_none(),
            layout,
            positional: config.as_ref().is_none_or(|c| c.positional),
            configured: config.is_some(),
            elements: Vec::new(),
            transforms: (Transform::new(m)?, Transform::new(m / 8)?),
            synthesis_buf: vec![0.0; m],
            synthesis_out: vec![0.0; m],
            windows: WindowSet::new(m),
            random_state: 0x1f2e_3d4c,
            queue: VecDeque::new(),
            received_mask: 0,
            next_pts: 0,
            time_base: stream.time_base,
            trim_start: 0,
            trim_end: None,
            delivered: 0,
            crc_errors: 0,
            huffman: Huffman::new_spectral(),
            sf_huffman: Huffman::new_scalefactors(),
            cbrt: decode::cbrt_table(),
        };
        decoder.reset_elements()?;
        decoder.set_object_type(object_type)?;
        Ok(decoder)
    }

    /// Drop the first `samples` decoded samples and stop after `end` samples.
    /// Containers that carry an edit list or `iTunSMPB` pass that priming here.
    pub fn set_trim(&mut self, start: usize, end: Option<usize>) {
        self.trim_start = start;
        self.trim_end = end;
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Speaker mask in the same native order as the decoded samples.
    pub fn channel_mask(&self) -> u64 {
        self.received_mask
    }

    pub fn channels(&self) -> usize {
        self.output_channels
    }

    fn reset_elements(&mut self) -> Result<()> {
        let mut elements: Vec<Option<Element>> = (0..4 * 16).map(|_| None).collect();
        for &(kind, id) in &self.layout.elements {
            let index = kind as usize * 16 + id as usize;
            let mut element = Element::new(kind, id, self.m);
            if self.sbr_enabled {
                element.sbr = Some(crate::sbr::Sbr::new(
                    2 * self.core_sample_rate,
                    kind,
                    self.ps_enabled,
                )?);
            }
            elements[index] = Some(element);
        }
        self.elements = elements;
        Ok(())
    }

    /// Select the object type's tools; LTP keeps a forward MDCT and scratch.
    fn set_object_type(&mut self, object_type: u8) -> Result<()> {
        check_object_type(object_type, self.frame_length_short)?;
        if frame_samples(object_type, self.frame_length_short) != self.m {
            return Err(Error::Unsupported(format!(
                "aac: object type {object_type} changes the frame length"
            )));
        }
        self.object_type = object_type;
        self.ld_short = if object_type == AOT_ER_LD {
            imdct::HalfWindow::new(128).sine
        } else {
            Vec::new()
        };
        if object_type == AOT_LTP {
            if self.ltp.is_none() {
                self.ltp = Some(LtpTools::new()?);
            }
        } else {
            self.ltp = None;
        }
        Ok(())
    }

    fn apply_audio_config(&mut self, config: AudioConfig) -> Result<()> {
        if config.sampling_index >= 13 || config.sample_rate == 0 {
            return Err(Error::Unsupported(format!(
                "aac: sampling index {} rate {}",
                config.sampling_index, config.sample_rate
            )));
        }
        self.core_sample_rate = config.sample_rate;
        if !self.sbr_enabled {
            self.sample_rate = config.sample_rate;
        }
        self.sampling_index = config.sampling_index;
        self.frame_length_short = config.frame_length_short;
        self.m = frame_samples(config.object_type, self.frame_length_short);
        self.er_elements = if is_er(config.object_type) {
            config.layout.iter().map(|e| (e.0, e.1)).collect()
        } else {
            Vec::new()
        };
        self.transforms = (Transform::new(self.m)?, Transform::new(self.m / 8)?);
        self.synthesis_buf = vec![0.0; self.m];
        self.synthesis_out = vec![0.0; self.m];
        self.windows = WindowSet::new(self.m);
        self.layout = build_layout(&config.layout)?;
        self.positional = config.positional;
        self.output_channels = if self.ps_enabled {
            2
        } else {
            self.layout.channels.len()
        };
        self.configured = true;
        self.reset_elements()?;
        self.set_object_type(config.object_type)
    }

    fn adts_configure(&mut self, header: &AdtsHeader) -> Result<()> {
        // Profiles 0-3 are AAC Main, LC, SSR and LTP.
        if header.channel_config == 0 {
            if header.sampling_index >= 13 || header.sample_rate == 0 {
                return Err(Error::Unsupported(format!(
                    "aac: adts sampling index {} rate {}",
                    header.sampling_index, header.sample_rate
                )));
            }
            self.core_sample_rate = header.sample_rate;
            if !self.sbr_enabled {
                self.sample_rate = header.sample_rate;
            }
            self.sampling_index = header.sampling_index;
            return self.set_object_type(header.object_type);
        }
        self.apply_audio_config(AudioConfig {
            object_type: header.object_type,
            sampling_index: header.sampling_index,
            sample_rate: header.sample_rate,
            frame_length_short: false,
            layout: default_layout(header.channel_config)?,
            positional: true,
            sbr: -1,
            ps: -1,
            ext_sample_rate: 0,
        })
    }

    fn params(&self) -> Params {
        Params {
            m: self.m,
            frame_length_short: self.frame_length_short,
            sampling_index: self.sampling_index,
            object_type: self.object_type,
        }
    }

    /// Turn SBR on for implicit HE-AAC (ADTS or an equal-rate sync extension).
    fn enable_sbr(&mut self) -> Result<()> {
        self.sbr_enabled = true;
        let qmf_rate = 2 * self.core_sample_rate;
        let rate = if self.ext_sample_rate != 0 {
            self.ext_sample_rate
        } else {
            qmf_rate
        };
        self.sample_rate = rate;
        self.downsampled = rate < qmf_rate;
        // FFmpeg treats implicit HE-AAC mono as parametric stereo.
        self.ps_enabled = self.layout.channels.len() == 1;
        self.output_channels = if self.ps_enabled {
            2
        } else {
            self.layout.channels.len()
        };
        for element in self.elements.iter_mut().flatten() {
            if element.sbr.is_none() {
                element.sbr = Some(crate::sbr::Sbr::new(
                    qmf_rate,
                    element.kind,
                    self.ps_enabled,
                )?);
            }
        }
        Ok(())
    }

    /// Parse one TYPE_FIL payload. Returns whether it carried the libfaac
    /// priming signature.
    fn parse_fill(
        &mut self,
        bits: &mut Bits,
        count: usize,
        previous: Option<(u8, u8)>,
    ) -> Result<bool> {
        let total = count * 8;
        if total < 4 {
            bits.skip(total)?;
            return Ok(false);
        }
        let extension = bits.read(4)? as u8;
        let remaining = total - 4;
        if extension == 13 || extension == 14 {
            if self.frame_length_short
                || self.sbr_signalled == 0
                || previous.is_none()
                || self.m != 1024
            {
                bits.skip(remaining)?;
                return Ok(false);
            }
            if !self.sbr_enabled {
                self.enable_sbr()?;
            }
            let (kind, id) = previous.unwrap();
            let index = kind as usize * 16 + id as usize;
            let Some(element) = self.elements.get_mut(index).and_then(|slot| slot.as_mut()) else {
                bits.skip(remaining)?;
                return Ok(false);
            };
            let Some(sbr) = element.sbr.as_mut() else {
                bits.skip(remaining)?;
                return Ok(false);
            };
            let ps_start = {
                sbr.read_extension(bits, remaining, extension == 14, kind)?;
                sbr.ps.start
            };
            if ps_start && !self.ps_enabled {
                self.ps_enabled = true;
                self.output_channels = 2;
            }
            return Ok(false);
        }
        let mut libfaac = false;
        if extension == 0 && remaining >= 13 + 7 * 8 {
            bits.skip(13)?;
            let bytes = ((remaining - 13) / 8).min(255);
            let mut signature = Vec::with_capacity(bytes);
            for _ in 0..bytes {
                signature.push(bits.read(8)? as u8);
            }
            libfaac = signature.windows(7).any(|window| window == b"libfaac");
            bits.skip(remaining - 13 - bytes * 8)?;
        } else {
            bits.skip(remaining)?;
        }
        Ok(libfaac)
    }

    /// The allocated element a coded SCE, CPE or LFE decodes into. An indexed channel
    /// configuration maps the n-th coded element of a kind to the n-th of the layout,
    /// whatever its instance tag, and trades a missing SCE for LFE (or back), as
    /// FFmpeg's `get_che` does for streams that code 5.1 or 4.0 with the wrong tags.
    fn slot(&self, kind: u8, id: u8, taken: &[(u8, u8)]) -> (u8, u8) {
        if !self.positional || !matches!(kind, SCE | CPE | LFE) {
            return (kind, id);
        }
        let free = |want: u8| {
            self.layout
                .elements
                .iter()
                .copied()
                .find(|&(k, i)| k == want && !taken.contains(&(k, i)))
        };
        let other = match kind {
            SCE => Some(LFE),
            LFE => Some(SCE),
            _ => None,
        };
        free(kind)
            .or_else(|| other.and_then(free))
            .unwrap_or((kind, id))
    }

    fn decode_raw_block(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        Ok(self.decode_raw_block_len(data)?.0)
    }

    /// Decode one raw data block and also return its byte-aligned length,
    /// for ADTS frames that carry several blocks.
    fn decode_raw_block_len(&mut self, data: &[u8]) -> Result<(Vec<f32>, usize)> {
        let mut bits = Bits::new(data);
        let mut touched: Vec<(u8, u8)> = Vec::new();
        let mut previous: Option<(u8, u8)> = None;
        let mut saw_audio = false;
        loop {
            let kind = bits.read(3)? as u8;
            if kind == END {
                break;
            }
            let (kind, id) = self.slot(kind, bits.read(4)? as u8, &touched);
            match kind {
                SCE | LFE => {
                    let index = kind as usize * 16 + id as usize;
                    let params = self.params();
                    let tables = Tables {
                        spectral: &self.huffman,
                        scalefactor: &self.sf_huffman,
                        cbrt: &self.cbrt,
                    };
                    let mut rng = self.random_state;
                    let element = self
                        .elements
                        .get_mut(index)
                        .and_then(|slot| slot.as_mut())
                        .ok_or_else(|| {
                            Error::Invalid(format!("aac: unexpected element {kind}.{id}"))
                        })?;
                    decode::decode_ics(
                        element.channel(0),
                        &mut bits,
                        false,
                        params,
                        &tables,
                        &mut rng,
                    )?;
                    self.random_state = rng;
                    element.present = true;
                    element.kind = kind;
                    touched.push((kind, id));
                    saw_audio = true;
                }
                CPE => {
                    let params = self.params();
                    let tables = Tables {
                        spectral: &self.huffman,
                        scalefactor: &self.sf_huffman,
                        cbrt: &self.cbrt,
                    };
                    let mut rng = self.random_state;
                    let index = CPE as usize * 16 + id as usize;
                    let element = self
                        .elements
                        .get_mut(index)
                        .and_then(|slot| slot.as_mut())
                        .ok_or_else(|| Error::Invalid(format!("aac: unexpected CPE {id}")))?;
                    decode::decode_cpe(element, &mut bits, params, &tables, &mut rng)?;
                    self.random_state = rng;
                    element.present = true;
                    touched.push((kind, id));
                    saw_audio = true;
                }
                CCE => {
                    let params = self.params();
                    let tables = Tables {
                        spectral: &self.huffman,
                        scalefactor: &self.sf_huffman,
                        cbrt: &self.cbrt,
                    };
                    let mut rng = self.random_state;
                    let index = CCE as usize * 16 + id as usize;
                    let element = self
                        .elements
                        .get_mut(index)
                        .and_then(|slot| slot.as_mut())
                        .ok_or_else(|| Error::Invalid(format!("aac: unexpected CCE {id}")))?;
                    decode::decode_cce(element, &mut bits, params, &tables, &mut rng)?;
                    self.random_state = rng;
                    element.present = true;
                    element.kind = CCE;
                    touched.push((kind, id));
                }
                DSE => decode::skip_dse(&mut bits)?,
                PCE => {
                    let (layout, sampling_index) = parse_pce(&mut bits, 0)?;
                    let layout: Vec<_> = layout
                        .into_iter()
                        .filter(|&(_, _, pos, _)| pos != OFF)
                        .collect();
                    if sampling_index >= 13 {
                        return Err(Error::Unsupported(format!(
                            "aac: pce sampling index {sampling_index}"
                        )));
                    }
                    let sample_rate = SAMPLE_RATES[sampling_index];
                    self.apply_audio_config(AudioConfig {
                        object_type: self.object_type,
                        sampling_index,
                        sample_rate,
                        frame_length_short: self.frame_length_short,
                        layout,
                        positional: false,
                        sbr: self.sbr_signalled,
                        ps: if self.ps_enabled { 1 } else { 0 },
                        ext_sample_rate: self.ext_sample_rate,
                    })?;
                }
                FIL => {
                    let mut count = id as usize;
                    if id == 15 {
                        let extra = bits.read(8)? as usize;
                        count = count + extra - 1;
                    }
                    if self.parse_fill(&mut bits, count, previous)? {
                        // libfaac prepends one priming frame (1024 samples).
                        self.trim_start += self.m.min(1024);
                    }
                }
                _ => {
                    return Err(Error::Invalid(format!("aac: element type {kind}")));
                }
            }
            if kind < DSE {
                previous = Some((kind, id));
            }
        }
        if !saw_audio {
            return Err(Error::Invalid("aac: raw block without audio".into()));
        }
        let length = bits.bit_pos().div_ceil(8);
        Ok((self.render(&touched), length))
    }

    /// Error resilient frame (ER AAC LC/LD): the elements of the indexed
    /// channel configuration in order, each after its 4-bit instance tag,
    /// with no element types and no terminator.
    fn decode_er_block(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        let mut bits = Bits::new(data);
        let params = self.params();
        let tables = Tables {
            spectral: &self.huffman,
            scalefactor: &self.sf_huffman,
            cbrt: &self.cbrt,
        };
        let mut rng = self.random_state;
        let mut touched = Vec::with_capacity(self.er_elements.len());
        for &(kind, id) in &self.er_elements {
            let index = kind as usize * 16 + id as usize;
            let element = self
                .elements
                .get_mut(index)
                .and_then(|slot| slot.as_mut())
                .ok_or_else(|| Error::Invalid(format!("aac: unexpected element {kind}.{id}")))?;
            element.present = true;
            touched.push((kind, id));
            bits.skip(4)?;
            if kind == CPE {
                decode::decode_cpe(element, &mut bits, params, &tables, &mut rng)?;
            } else {
                decode::decode_ics(
                    element.channel(0),
                    &mut bits,
                    false,
                    params,
                    &tables,
                    &mut rng,
                )?;
            }
        }
        self.random_state = rng;
        Ok(self.render(&touched))
    }

    /// Run the filterbank of every present element and interleave the output.
    fn render(&mut self, touched: &[(u8, u8)]) -> Vec<f32> {
        for kind in [LFE, CCE, CPE, SCE] {
            for id in 0..16u8 {
                let index = kind as usize * 16 + id as usize;
                let Some(Some(element)) = self.elements.get(index) else {
                    continue;
                };
                if !element.present {
                    continue;
                }
                let point = element.coupling.as_ref().map_or(4, |c| c.point);
                if kind <= CPE {
                    self.apply_coupling(index, kind, id, 0);
                }
                let elements = &mut self.elements;
                let transforms = &mut self.transforms;
                let windows = &self.windows;
                let buf = &mut self.synthesis_buf;
                let out = &mut self.synthesis_out;
                if let Some(Some(element)) = elements.get_mut(index) {
                    let do_imdct = kind != CCE || point == 3;
                    if self.object_type == AOT_ER_LD {
                        decode::synthesize_ld(
                            element,
                            &mut transforms.0,
                            windows.long.get(false),
                            &self.ld_short,
                            buf,
                            out,
                        );
                        continue;
                    }
                    decode::synthesize_element(
                        element,
                        transforms,
                        windows,
                        self.m,
                        do_imdct,
                        buf,
                        out,
                        self.ltp.as_mut(),
                    );
                }
                if kind <= CCE {
                    self.apply_coupling(index, kind, id, 3);
                }
            }
        }
        let out_m = if self.sbr_enabled {
            if self.downsampled { self.m } else { 2 * self.m }
        } else {
            self.m
        };
        let out_channels = self.output_channels;
        let ps_enabled = self.ps_enabled;
        let sbr_enabled = self.sbr_enabled;
        let div = usize::from(self.downsampled);
        let mut samples = vec![0.0f32; out_m * out_channels];
        {
            let Decoder {
                elements,
                sbr_l,
                sbr_r,
                layout,
                ..
            } = self;
            for kind in [LFE, CCE, CPE, SCE] {
                for id in 0..16u8 {
                    let index = kind as usize * 16 + id as usize;
                    let Some(Some(element)) = elements.get_mut(index) else {
                        continue;
                    };
                    if !element.present || kind == CCE {
                        continue;
                    }
                    let Element {
                        sbr,
                        channels: ech,
                        kind: element_kind,
                        id: element_id,
                        ..
                    } = element;
                    let count = if *element_kind == CPE || (ps_enabled && *element_kind == SCE) {
                        2
                    } else {
                        1
                    };
                    let mut positions = [usize::MAX; 2];
                    if ps_enabled && *element_kind == SCE {
                        positions = [0, 1];
                    } else {
                        for ch in 0..count {
                            if let Some(position) = layout.channels.iter().position(|&(k, i, c)| {
                                k == *element_kind && i == *element_id && c as usize == ch
                            }) {
                                positions[ch] = position;
                            }
                        }
                    }
                    let sbr_state = if sbr_enabled { sbr.as_mut() } else { None };
                    if let Some(sbr) = sbr_state {
                        {
                            sbr.apply(
                                *element_kind,
                                &ech[0].output,
                                &ech[1].output,
                                sbr_l,
                                sbr_r,
                                div,
                            );
                            for n in 0..out_m {
                                if positions[0] < out_channels {
                                    samples[n * out_channels + positions[0]] = sbr_l[n];
                                }
                                if count == 2 && positions[1] < out_channels {
                                    samples[n * out_channels + positions[1]] = sbr_r[n];
                                }
                            }
                            continue;
                        }
                    }
                    for ch in 0..count {
                        if positions[ch] >= out_channels {
                            continue;
                        }
                        for n in 0..out_m {
                            samples[n * out_channels + positions[ch]] = ech[ch].output[n];
                        }
                    }
                }
            }
        }
        for &(kind, id) in touched {
            let index = kind as usize * 16 + id as usize;
            if let Some(Some(element)) = self.elements.get_mut(index) {
                element.present = false;
            }
        }
        samples
    }

    /// Apply every coupling channel that targets `kind.id` at `point`.
    fn apply_coupling(&mut self, target_index: usize, kind: u8, id: u8, point: u8) {
        let mut applications: Vec<(usize, usize, usize)> = Vec::new();
        for cce_index in CCE as usize * 16..CCE as usize * 16 + 16 {
            let Some(Some(cce)) = self.elements.get(cce_index) else {
                continue;
            };
            let Some(coupling) = &cce.coupling else {
                continue;
            };
            if coupling.point != point {
                continue;
            }
            let mut index = 0usize;
            for c in 0..=coupling.num_coupled {
                if coupling.types[c] == kind && coupling.ids[c] == id {
                    if coupling.ch_select[c] != 1 {
                        applications.push((cce_index, index, 0));
                        if coupling.ch_select[c] != 0 {
                            index += 1;
                        }
                    }
                    if coupling.ch_select[c] != 2 {
                        applications.push((cce_index, index, 1));
                        index += 1;
                    }
                } else {
                    index += 1 + usize::from(coupling.ch_select[c] == 3);
                }
            }
        }
        for (cce_index, gain_index, target_ch) in applications {
            if cce_index == target_index {
                continue;
            }
            let (cce_ref, target_ref) = if cce_index < target_index {
                let (left, right) = self.elements.split_at_mut(target_index);
                (&left[cce_index], &mut right[0])
            } else {
                let (left, right) = self.elements.split_at_mut(cce_index);
                (&right[0], &mut left[target_index])
            };
            let (Some(cce), Some(target)) = (cce_ref.as_ref(), target_ref.as_mut()) else {
                continue;
            };
            if point == 3 {
                decode::apply_independent_coupling(target, target_ch, cce, gain_index, self.m);
            } else {
                decode::apply_dependent_coupling(target, target_ch, cce, gain_index);
            }
        }
    }

    fn push_frame(&mut self, samples: Vec<f32>, base: i64, offset: usize) {
        let channels = self.output_channels.max(1);
        let total = samples.len() / channels;
        let start = self.trim_start;
        let end = self.trim_end.unwrap_or(usize::MAX);
        let first = self.delivered;
        let last = first + total;
        let from = start.max(first);
        let to = end.min(last);
        self.delivered = last;
        if from >= to {
            return;
        }
        let begin = (from - first) * channels;
        let stop = (to - first) * channels;
        let pts = scale_pts(
            base,
            offset + from - first,
            self.time_base,
            self.sample_rate,
        );
        self.queue.push_back((
            AudioFrame {
                pts,
                sample_rate: self.sample_rate,
                channels: channels as u16,
                samples: samples[begin..stop].to_vec(),
            },
            if self.ps_enabled { 3 } else { self.layout.mask },
        ));
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if self.queue.len() >= 64
            || self
                .queue
                .iter()
                .map(|(frame, _)| frame.samples.len())
                .sum::<usize>()
                >= 16 * 1024 * 1024
        {
            return Err(Error::Invalid("AAC output queue limit".into()));
        }
        let base = pkt.pts.unwrap_or(self.next_pts);
        let mut consumed = 0usize;
        if self.adts {
            let data = &pkt.data;
            let mut pos = 0;
            while pos < data.len() {
                if self.queue.len() >= 64
                    || self
                        .queue
                        .iter()
                        .map(|(frame, _)| frame.samples.len())
                        .sum::<usize>()
                        >= 16 * 1024 * 1024
                {
                    return Err(Error::Invalid("AAC output queue limit".into()));
                }
                if data.len() - pos < 7 || data[pos] != 0xff || data[pos + 1] & 0xf6 != 0xf0 {
                    pos += 1;
                    continue;
                }
                let header = parse_adts(&data[pos..])?;
                if !header.crc_absent {
                    let crc = adts_crc(&data[pos..pos + header.frame_length], header.header_len);
                    if crc != 0 {
                        self.crc_errors += 1;
                    }
                }
                // With CRC protection the header lists the block positions
                // and every block carries its own CRC; FFmpeg misreads that
                // layout, so it stays with the bridge.
                if header.raw_blocks != 1 && !header.crc_absent {
                    return Err(Error::Unsupported(
                        "aac: multiple CRC-protected raw data blocks in one ADTS frame".into(),
                    ));
                }
                if !self.configured || header.sample_rate != self.core_sample_rate {
                    self.adts_configure(&header)?;
                }
                let payload = &data[pos + header.header_len..pos + header.frame_length];
                if header.raw_blocks == 1 {
                    let samples = self.decode_raw_block(payload)?;
                    let frame_samples = samples.len() / self.output_channels.max(1);
                    self.push_frame(samples, base, consumed);
                    consumed += frame_samples;
                } else {
                    // Byte-aligned raw data blocks back to back (VLB audio in
                    // NSV carries two per frame).
                    let mut offset = 0;
                    for _ in 0..header.raw_blocks {
                        if offset >= payload.len() {
                            return Err(Error::Invalid("aac: ADTS raw block overread".into()));
                        }
                        let (samples, length) = self.decode_raw_block_len(&payload[offset..])?;
                        let frame_samples = samples.len() / self.output_channels.max(1);
                        self.push_frame(samples, base, consumed);
                        consumed += frame_samples;
                        offset += length;
                    }
                }
                pos += header.frame_length;
            }
            if consumed > 0 {
                self.next_pts = scale_pts(base, consumed, self.time_base, self.sample_rate);
            }
        } else {
            let samples = if self.er_elements.is_empty() {
                self.decode_raw_block(&pkt.data)?
            } else {
                self.decode_er_block(&pkt.data)?
            };
            let frame_samples = samples.len() / self.output_channels.max(1);
            self.push_frame(samples, base, 0);
            self.next_pts = scale_pts(base, frame_samples, self.time_base, self.sample_rate);
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.queue.pop_front().map(|(frame, mask)| {
            self.received_mask = mask;
            frame
        }))
    }

    fn flush(&mut self) {
        // Every raw data block is decoded completely by `send`; AAC-LC keeps no
        // delayed samples beyond the overlap already held in the channel state.
        self.next_pts = 0;
    }
}

fn scale_pts(base: i64, samples: usize, time_base: Rational, sample_rate: u32) -> i64 {
    if sample_rate == 0 || time_base.num <= 0 || time_base.den <= 0 {
        return base;
    }
    let denom = i128::from(sample_rate) * i128::from(time_base.num);
    let delta = (samples as i128 * i128::from(time_base.den)) / denom;
    let delta = delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    base.saturating_add(delta)
}

/// Samples per frame: 1024 or 960, halved for the low-delay coder.
fn frame_samples(object_type: u8, frame_length_short: bool) -> usize {
    let m = if frame_length_short { 960 } else { 1024 };
    if object_type == AOT_ER_LD { m / 2 } else { m }
}

/// Check whether a byte slice looks like ADTS.
pub fn is_adts(data: &[u8]) -> bool {
    data.len() >= 7 && data[0] == 0xff && data[1] & 0xf6 == 0xf0
}

/// Number of output channels for a default configuration (diagnostics/tests).
pub fn channel_count(config: u8) -> Result<usize> {
    Ok(build_layout(&default_layout(config)?)?.channels.len())
}

pub(crate) fn swb_tables(
    frame_length_short: bool,
    sampling_index: usize,
) -> (&'static [u16], usize, usize) {
    let sampling_index = sampling_index.min(12);
    if frame_length_short {
        (
            SWB_SHORT[sampling_index],
            NUM_SWB_128[sampling_index] as usize,
            tables::TNS_MAX_BANDS_128[sampling_index] as usize,
        )
    } else {
        (
            SWB_LONG[sampling_index],
            NUM_SWB_1024[sampling_index] as usize,
            tables::TNS_MAX_BANDS_1024[sampling_index] as usize,
        )
    }
}

pub(crate) fn swb_tables_960(sampling_index: usize) -> (&'static [u16], usize, usize) {
    let sampling_index = sampling_index.min(12);
    (
        SWB_LONG960[sampling_index],
        NUM_SWB_960[sampling_index] as usize,
        tables::TNS_MAX_BANDS_1024[sampling_index] as usize,
    )
}

#[cfg(test)]
mod asc_tests {
    use super::*;

    #[test]
    fn indexed_5_1_maps_elements_by_position_whatever_their_tags() {
        let stream = StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Audio,
            codec: rpv_core::Codec::Aac,
            time_base: Rational { num: 1, den: 48000 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: vec![0x11, 0xb0], // LC, 48 kHz, channel configuration 6
            width: 0,
            height: 0,
            sample_rate: 48000,
            channels: 6,
        };
        let decoder = Decoder::new(&stream).unwrap();
        // A 5.1 stream coded SCE 0, CPE 0, CPE 2, SCE 1.
        assert_eq!(decoder.slot(CPE, 2, &[(SCE, 0), (CPE, 0)]), (CPE, 1));
        assert_eq!(
            decoder.slot(SCE, 1, &[(SCE, 0), (CPE, 0), (CPE, 1)]),
            (LFE, 0)
        );
        assert_eq!(decoder.slot(CPE, 0, &[]), (CPE, 0));
        // Instance tags of a program config element are kept.
        let mut pce = decoder;
        pce.positional = false;
        assert_eq!(pce.slot(CPE, 2, &[(SCE, 0), (CPE, 0)]), (CPE, 2));
    }

    #[test]
    fn explicit_he_aac_reads_the_core_rate_and_channels_before_the_extension() {
        // Instagram MP4: AOT 5, core 22.05 kHz stereo, SBR at 44.1 kHz, core AAC-LC.
        let config = parse_audio_specific_config(&[0x2b, 0x92, 0x08, 0x00]).unwrap();
        assert_eq!(config.object_type, AOT_LC);
        assert_eq!(config.sample_rate, 22050);
        assert_eq!(config.ext_sample_rate, 44100);
        assert_eq!(config.sbr, 1);
        assert_eq!(config.layout, vec![(CPE, 0, FRONT, 0)]);
    }

    #[test]
    fn al04_asc_pce_is_mono() {
        let data = [0x12, 0x00, 0x05, 0x04, 0x00, 0x20, 0x01, 0xe0, 0x00];
        let config = parse_audio_specific_config(&data).unwrap();
        assert_eq!(config.sample_rate, 44100);
        assert_eq!(config.layout, vec![(SCE, 0, FRONT, 0)]);
    }

    #[test]
    fn al22_pce_height_extension_moves_the_third_front_pair_to_top() {
        // AudioSpecificConfig of FATE al22_chCfg0PCE_44.mp4: a base 5.1 layout
        // plus a top front pair signalled by the PCE height extension.
        let data = [
            0x12, 0x00, 0x05, 0x0c, 0x05, 0x20, 0x01, 0x09, 0x44, 0x00, 0x03, 0xac, 0x04, 0x2f,
        ];
        let config = parse_audio_specific_config(&data).unwrap();
        assert_eq!(config.layout.len(), 5);
        assert_eq!(config.layout[4], (CPE, 2, FRONT, 1));
        let layout = build_layout(&config.layout).unwrap();
        assert_eq!(
            layout.channels,
            vec![
                (CPE, 0, 0),
                (CPE, 0, 1),
                (SCE, 0, 0),
                (LFE, 0, 0),
                (CPE, 1, 0),
                (CPE, 1, 1),
                (CPE, 2, 0),
                (CPE, 2, 1),
            ]
        );
    }

    #[test]
    fn adjacent_height_layers_keep_their_channel_pairs_in_layer_order() {
        for pos in [FRONT, SIDE, BACK] {
            let layout = build_layout(&[(CPE, 0, pos, 0), (CPE, 1, pos, 1)]).unwrap();
            assert_eq!(
                layout.channels,
                [(CPE, 0, 0), (CPE, 0, 1), (CPE, 1, 0), (CPE, 1, 1)],
                "position {pos}"
            );
        }
        let layout = build_layout(&[(CPE, 0, FRONT, 1), (CPE, 1, FRONT, 2)]).unwrap();
        assert_eq!(
            layout.channels,
            [(CPE, 0, 0), (CPE, 0, 1), (CPE, 1, 0), (CPE, 1, 1)]
        );
    }

    #[test]
    fn coupling_at_the_base_layer_does_not_hide_height_channels() {
        let layout =
            build_layout(&[(CPE, 0, FRONT, 0), (CCE, 0, CC_POS, 0), (CPE, 1, FRONT, 1)]).unwrap();
        assert_eq!(
            layout.channels,
            [(CPE, 0, 0), (CPE, 0, 1), (CPE, 1, 0), (CPE, 1, 1)]
        );
        assert!(
            layout.elements.contains(&(CCE, 0)),
            "coupling must still be decoded"
        );
    }

    #[test]
    fn asc_and_pce_mutations_do_not_panic() {
        let mut state = 0x1234_5678_9abc_def0u64;
        for case in 0..20_000usize {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let len = (state as usize % 17).max(1);
            let mut data = vec![0u8; len];
            for byte in &mut data {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *byte = state as u8;
            }
            let _ = parse_audio_specific_config(&data);
            if case % 7 == 0 {
                let mut bits = Bits::new(&data);
                let _ = parse_pce(&mut bits, 0);
            }
        }
    }

    #[test]
    fn adts_sync_detection() {
        assert!(is_adts(&[0xff, 0xf1, 0x50, 0x80, 0x00, 0x1f, 0xfc]));
        assert!(!is_adts(&[0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]));
    }

    #[test]
    fn imdct_matches_direct_definition() {
        let mut transform = imdct::Transform::new(16).expect("folded MDCT plan");
        let mut input = vec![0.0f32; 16];
        input[0] = 1.0;
        input[3] = -2.0;
        input[15] = 0.5;
        let mut out = vec![0.0f32; 16];
        transform.imdct(&input, &mut out);
        let half = 8;
        let phase = std::f64::consts::PI / (4.0 * 16.0);
        for i in 0..half {
            let mut down = 0.0f64;
            let mut up = 0.0f64;
            let i_d = phase * (4 * half - 2 * i - 1) as f64;
            let i_u = phase * (3 * 16 + 2 * i + 1) as f64;
            for j in 0..16 {
                let a = (2 * j + 1) as f64;
                down += input[j] as f64 * (a * i_d).cos();
                up += input[j] as f64 * (a * i_u).cos();
            }
            let scale = 1.0 / (16.0 * 32768.0);
            assert!((out[i] - (down * scale) as f32).abs() < 1e-9);
            assert!((out[i + half] - (-up * scale) as f32).abs() < 1e-9);
        }
    }

    #[test]
    fn zero_sample_rate_or_non_positive_time_base_never_panics() {
        let bad_tb = StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Audio,
            codec: rpv_core::Codec::Aac,
            time_base: Rational {
                num: 0,
                den: 90_000,
            },
            extradata: Vec::new(),
            width: 0,
            height: 0,
            sample_rate: 48_000,
            channels: 2,
            language: None,
            title: None,
            default: false,
            forced: false,
        };
        assert!(Decoder::new(&bad_tb).is_err());
        let mut neg_tb = bad_tb.clone();
        neg_tb.time_base.num = -1;
        assert!(Decoder::new(&neg_tb).is_err());

        // ADTS mode with stream.sample_rate == 0 and channel_config == 0 must populate sample_rate.
        let mut adts_zero = bad_tb;
        adts_zero.time_base = Rational {
            num: 1,
            den: 90_000,
        };
        adts_zero.sample_rate = 0;
        let mut dec = Decoder::new(&adts_zero).unwrap();
        let hdr = AdtsHeader {
            object_type: AOT_LC,
            sampling_index: 3, // 48 kHz
            sample_rate: 48_000,
            channel_config: 0,
            crc_absent: true,
            header_len: 7,
            frame_length: 7,
            raw_blocks: 1,
        };
        dec.adts_configure(&hdr).unwrap();
        assert_eq!(dec.sample_rate, 48_000);
        assert_eq!(
            scale_pts(
                100,
                1024,
                Rational {
                    num: 1,
                    den: 90_000
                },
                0
            ),
            100
        );
    }
}
