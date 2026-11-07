//! AAC-LC decoder.
//!
//! Implements the MPEG-4 AAC Low Complexity tool set used by MP4/MKV tracks
//! (`mp4a` with an AudioSpecificConfig) and by ADTS streams from MPEG-TS:
//! AudioSpecificConfig and program config elements, ADTS headers with CRC,
//! SCE/CPE/LFE/CCE/DSE/FIL elements, individual channel stream info, section
//! data, scalefactors, the eleven spectral Huffman codebooks with escapes,
//! mid/side and intensity stereo, perceptual noise substitution, TNS, pulse
//! data, long/start/short/stop window sequences with sine and KBD shapes,
//! IMDCT and overlap-add, and FFmpeg's channel order for layouts up to 7.1.
//!
//! SBR and PS (HE-AAC) are detected and rejected with
//! [`rpv_core::Error::Unsupported`]; no input is allowed to panic. Channel
//! coupling (CCE) is parsed only far enough to report it as unsupported.
//!
//! `#![forbid(unsafe_code)]`, no external dependencies.

#![forbid(unsafe_code)]
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]
#![allow(clippy::manual_memcpy, clippy::assign_op_pattern)]

use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

mod bits;
mod decode;
mod huffman;
mod imdct;
mod tables;

use bits::Bits;
use decode::{Element, Params, Tables};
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

/// Element type/id/position triplets describing a channel layout.
type LayoutMap = Vec<(u8, u8, u8)>;

/// Default channel layouts, as element type/id/position triplets (ISO table 1.17).
fn default_layout(config: u8) -> Result<LayoutMap> {
    let map: &[(u8, u8, u8)] = match config {
        1 => &[(SCE, 0, FRONT)],
        2 => &[(CPE, 0, FRONT)],
        3 => &[(SCE, 0, FRONT), (CPE, 0, FRONT)],
        4 => &[(SCE, 0, FRONT), (CPE, 0, FRONT), (SCE, 1, BACK)],
        5 => &[(SCE, 0, FRONT), (CPE, 0, FRONT), (CPE, 1, BACK)],
        6 => &[
            (SCE, 0, FRONT),
            (CPE, 0, FRONT),
            (CPE, 1, BACK),
            (LFE, 0, LFE_POS),
        ],
        // FFmpeg assumes the common (mis-signalled) 7.1 layout: the second
        // front pair is treated as back channels.
        7 => &[
            (SCE, 0, FRONT),
            (CPE, 0, FRONT),
            (CPE, 1, BACK),
            (CPE, 2, BACK),
            (LFE, 0, LFE_POS),
        ],
        11 => &[
            (SCE, 0, FRONT),
            (CPE, 0, FRONT),
            (CPE, 1, BACK),
            (SCE, 1, BACK),
            (LFE, 0, LFE_POS),
        ],
        12 => &[
            (SCE, 0, FRONT),
            (CPE, 0, FRONT),
            (CPE, 1, BACK),
            (CPE, 2, BACK),
            (LFE, 0, LFE_POS),
        ],
        14 => &[
            (SCE, 0, FRONT),
            (CPE, 0, FRONT),
            (CPE, 1, BACK),
            (LFE, 0, LFE_POS),
            (CPE, 2, FRONT),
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
    sampling_index: usize,
    sample_rate: u32,
    frame_length_short: bool,
    layout: Vec<(u8, u8, u8)>,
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
    let mut sbr = false;
    let mut ps = false;
    if object_type == 5 || object_type == 29 {
        sbr = true;
        ps = object_type == 29;
        let (_i, _r) = read_sampling(&mut bits)?;
        object_type = read_aot(&mut bits)?;
    }
    let (sampling_index, sample_rate) = read_sampling(&mut bits)?;
    let channel_config = bits.read(4)? as u8;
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
        bits.skip(4)?; // element_instance_tag
        parse_pce(&mut bits, 0)?.0
    } else {
        default_layout(channel_config)?
    };
    // Optional synchronization extension (0x2b7) advertises SBR/PS. Like the
    // FFmpeg parser we scan forward bit by bit for the 11-bit sync word.
    if !extension {
        while bits.bits_left() > 15 {
            if bits.peek(11)? == 0x2b7 {
                bits.skip(11)?;
                let ext = read_aot(&mut bits)?;
                if ext == 5 {
                    sbr = bits.bit()?;
                    if sbr {
                        let (_i, rate) = read_sampling(&mut bits)?;
                        if rate == sample_rate {
                            sbr = false;
                        }
                    }
                }
                if bits.bits_left() > 11 && bits.peek(11)? == 0x548 {
                    bits.skip(11)?;
                    ps = bits.bit()?;
                }
                break;
            }
            bits.skip(1)?;
        }
    }
    if object_type != 2 {
        return Err(Error::Unsupported(format!(
            "aac: audio object type {object_type} (only AAC-LC)"
        )));
    }
    if sbr || ps {
        return Err(Error::Unsupported(
            "aac: SBR/PS (HE-AAC) is not supported".into(),
        ));
    }
    let _ = object_type;
    Ok(AudioConfig {
        sampling_index,
        sample_rate,
        frame_length_short,
        layout,
    })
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
    let mut layout = Vec::with_capacity(num_front + num_side + num_back + num_lfe);
    for (count, pos) in [
        (num_front, FRONT),
        (num_side, SIDE),
        (num_back, BACK),
        (num_lfe, LFE_POS),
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
            layout.push((kind, id, pos));
        }
    }
    bits.skip(4 * num_assoc)?;
    for _ in 0..num_cc {
        bits.bit()?;
        let id = bits.read(4)? as u8;
        layout.push((CCE, id, CC_POS));
    }
    bits.align(align_ref)?;
    let comment = bits.read(8)? as usize;
    bits.skip(comment * 8)?;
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
    /// Output channel -> (element kind, element id, channel in element).
    channels: Vec<(u8, u8, u8)>,
    /// Every allocated element.
    elements: Vec<(u8, u8)>,
}

/// AVChannel indices used by FFmpeg's AAC channel map (layer 0).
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
const AV_LOW_FREQUENCY_2: i32 = 35;
const AV_NONE: i32 = -1;
const AV_UNUSED: i32 = -2;

fn channel_map(pos: u8) -> [i32; 6] {
    match pos {
        FRONT => [
            AV_FRONT_CENTER,
            AV_FRONT_LEFT_OF_CENTER,
            AV_FRONT_RIGHT_OF_CENTER,
            AV_FRONT_LEFT,
            AV_FRONT_RIGHT,
            AV_NONE,
        ],
        SIDE | BACK => [
            AV_UNUSED,
            AV_SIDE_LEFT,
            AV_SIDE_RIGHT,
            AV_BACK_LEFT,
            AV_BACK_RIGHT,
            AV_BACK_CENTER,
        ],
        LFE_POS => [
            AV_LOW_FREQUENCY,
            AV_LOW_FREQUENCY_2,
            AV_NONE,
            AV_NONE,
            AV_NONE,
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

/// Rewrite the layout in FFmpeg's native channel order (`sniff_channel_order`
/// with the normal channel map). Output channels then follow the AVChannel
/// enum order rather than the order elements appear in the bitstream.
fn sniff_order(map: &[(u8, u8, u8)]) -> Vec<(u8, u8, u8)> {
    let mut mapped: Vec<Mapped> = Vec::new();
    let mut i = 0;
    for pos in [FRONT, SIDE, BACK, LFE_POS] {
        while i < map.len() && map[i].2 == pos {
            let start = i;
            while i < map.len() && map[i].2 == pos {
                i += 1;
            }
            let run = &map[start..i];
            let positions = channel_map(pos);
            let mut nb: usize = run
                .iter()
                .map(|&(k, _, _)| if k == CPE { 2 } else { 1 })
                .sum();
            let mut at = 0usize;
            if pos == LFE_POS {
                let mut j = 0;
                while nb > 0 && j < positions.len() {
                    mapped.push(Mapped {
                        av: bit(positions[j]),
                        kind: run[at].0,
                        id: run[at].1,
                    });
                    at += 1;
                    nb -= 1;
                    j += 1;
                }
            } else {
                while nb & 1 == 1 {
                    if positions[0] < 0 || at >= run.len() {
                        break;
                    }
                    mapped.push(Mapped {
                        av: bit(positions[0]),
                        kind: run[at].0,
                        id: run[at].1,
                    });
                    at += 1;
                    nb -= 1;
                }
                let mut j = if pos != SIDE && nb <= 3 { 3 } else { 1 };
                while nb >= 2 {
                    if at >= run.len()
                        || j + 1 >= positions.len()
                        || positions[j] < 0
                        || positions[j + 1] < 0
                        || (run[at].0 != CPE && at + 1 >= run.len())
                    {
                        // Malformed layout: keep the remaining channels in
                        // declaration order with an unknown position.
                        while at < run.len() {
                            mapped.push(Mapped {
                                av: 0,
                                kind: run[at].0,
                                id: run[at].1,
                            });
                            at += 1;
                        }
                        break;
                    }
                    let left = positions[j];
                    let right = positions[j + 1];
                    if run[at].0 == CPE {
                        mapped.push(Mapped {
                            av: bit(left) | bit(right),
                            kind: CPE,
                            id: run[at].1,
                        });
                        at += 1;
                    } else {
                        mapped.push(Mapped {
                            av: bit(left),
                            kind: SCE,
                            id: run[at].1,
                        });
                        mapped.push(Mapped {
                            av: bit(right),
                            kind: SCE,
                            id: run[at + 1].1,
                        });
                        at += 2;
                    }
                    nb -= 2;
                    j += 2;
                }
                while nb & 1 == 1 {
                    if at >= run.len() {
                        break;
                    }
                    mapped.push(Mapped {
                        av: bit(positions[5]),
                        kind: run[at].0,
                        id: run[at].1,
                    });
                    at += 1;
                    nb -= 1;
                }
            }
        }
    }
    // Stable sort by channel position, exactly like FFmpeg's bubble pass.
    mapped.sort_by_key(|entry| entry.av);
    mapped
        .into_iter()
        .map(|entry| (entry.kind, entry.id, 0))
        .collect()
}

fn build_layout(map: &[(u8, u8, u8)]) -> Result<Layout> {
    let ordered = sniff_order(map);
    let mut channels = Vec::new();
    let mut elements: Vec<(u8, u8)> = Vec::new();
    // Coupling elements produce no output channel but must be allocated so the
    // CCE payload can be decoded and applied to its targets.
    for &(kind, id, pos) in map {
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
    Ok(Layout { channels, elements })
}

/// Decoder state.
pub struct Decoder {
    sample_rate: u32,
    sampling_index: usize,
    frame_length_short: bool,
    m: usize,
    adts: bool,
    layout: Layout,
    configured: bool,
    elements: Vec<Option<Element>>,
    transforms: (Transform, Transform),
    synthesis_buf: Vec<f32>,
    synthesis_out: Vec<f32>,
    windows: WindowSet,
    random_state: u32,
    queue: VecDeque<AudioFrame>,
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
        let config = if stream.extradata.is_empty() {
            None
        } else {
            Some(parse_audio_specific_config(&stream.extradata)?)
        };
        let sample_rate = config
            .as_ref()
            .map_or(stream.sample_rate, |c| c.sample_rate);
        let sampling_index = config.as_ref().map_or_else(
            || {
                SAMPLE_RATES
                    .iter()
                    .position(|&r| r == sample_rate)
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
        let m = if frame_length_short { 960 } else { 1024 };
        let layout = match &config {
            Some(c) => build_layout(&c.layout)?,
            None => build_layout(&[(SCE, 0, FRONT)])?,
        };
        let mut decoder = Self {
            sample_rate,
            sampling_index,
            frame_length_short,
            m,
            adts: config.is_none(),
            layout,
            configured: config.is_some(),
            elements: Vec::new(),
            transforms: (Transform::new(m)?, Transform::new(m / 8)?),
            synthesis_buf: vec![0.0; m],
            synthesis_out: vec![0.0; m],
            windows: WindowSet::new(m),
            random_state: 0x1f2e_3d4c,
            queue: VecDeque::new(),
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
        decoder.reset_elements();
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

    pub fn channels(&self) -> usize {
        self.layout.channels.len()
    }

    fn reset_elements(&mut self) {
        let mut elements: Vec<Option<Element>> = (0..4 * 16).map(|_| None).collect();
        for &(kind, id) in &self.layout.elements {
            let index = kind as usize * 16 + id as usize;
            elements[index] = Some(Element::new(kind, id, self.m));
        }
        self.elements = elements;
    }

    fn apply_audio_config(&mut self, config: AudioConfig) -> Result<()> {
        if config.sampling_index >= 13 {
            return Err(Error::Unsupported(format!(
                "aac: sampling index {}",
                config.sampling_index
            )));
        }
        self.sample_rate = config.sample_rate;
        self.sampling_index = config.sampling_index;
        self.frame_length_short = config.frame_length_short;
        self.m = if self.frame_length_short { 960 } else { 1024 };
        self.transforms = (Transform::new(self.m)?, Transform::new(self.m / 8)?);
        self.synthesis_buf = vec![0.0; self.m];
        self.synthesis_out = vec![0.0; self.m];
        self.windows = WindowSet::new(self.m);
        self.layout = build_layout(&config.layout)?;
        self.configured = true;
        self.reset_elements();
        Ok(())
    }

    fn adts_configure(&mut self, header: &AdtsHeader) -> Result<()> {
        if header.object_type != 2 {
            return Err(Error::Unsupported(format!(
                "aac: ADTS profile {} (only AAC-LC)",
                header.object_type
            )));
        }
        if header.channel_config == 0 {
            return Ok(());
        }
        self.apply_audio_config(AudioConfig {
            sampling_index: header.sampling_index,
            sample_rate: header.sample_rate,
            frame_length_short: false,
            layout: default_layout(header.channel_config)?,
        })
    }

    fn params(&self) -> Params {
        Params {
            m: self.m,
            frame_length_short: self.frame_length_short,
            sampling_index: self.sampling_index,
        }
    }

    fn decode_raw_block(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        let mut bits = Bits::new(data);
        let mut touched: Vec<(u8, u8)> = Vec::new();
        let mut saw_audio = false;
        loop {
            let kind = bits.read(3)? as u8;
            if kind == END {
                break;
            }
            let id = bits.read(4)? as u8;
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
                        .filter(|&(_, _, pos)| pos != OFF)
                        .collect();
                    let sample_rate = if sampling_index < 13 {
                        SAMPLE_RATES[sampling_index]
                    } else {
                        self.sample_rate
                    };
                    self.apply_audio_config(AudioConfig {
                        sampling_index,
                        sample_rate,
                        frame_length_short: self.frame_length_short,
                        layout,
                    })?;
                }
                FIL => {
                    let mut count = id as usize;
                    if id == 15 {
                        let extra = bits.read(8)? as usize;
                        count = count + extra - 1;
                    }
                    if decode::skip_fill(&mut bits, count)? {
                        // libfaac prepends one priming frame (1024 samples).
                        self.trim_start += self.m.min(1024);
                    }
                }
                _ => {
                    return Err(Error::Invalid(format!("aac: element type {kind}")));
                }
            }
        }
        if !saw_audio {
            return Err(Error::Invalid("aac: raw block without audio".into()));
        }
        let channels = self.layout.channels.len();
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
                    decode::synthesize_element(
                        element, transforms, windows, self.m, do_imdct, buf, out,
                    );
                }
                if kind <= CCE {
                    self.apply_coupling(index, kind, id, 3);
                }
            }
        }
        let mut samples = vec![0.0f32; self.m * channels];
        for kind in [LFE, CCE, CPE, SCE] {
            for id in 0..16u8 {
                let index = kind as usize * 16 + id as usize;
                let Some(Some(element)) = self.elements.get_mut(index) else {
                    continue;
                };
                if !element.present {
                    continue;
                }
                let count = if element.kind == CPE { 2 } else { 1 };
                let id = element.id;
                for ch in 0..count {
                    if let Some(position) = self
                        .layout
                        .channels
                        .iter()
                        .position(|&(k, i, c)| k == kind && i == id && c as usize == ch)
                    {
                        let output = element.channel_ref(ch);
                        for n in 0..self.m {
                            samples[n * channels + position] = output.output[n];
                        }
                    }
                }
            }
        }
        for &(kind, id) in &touched {
            let index = kind as usize * 16 + id as usize;
            if let Some(Some(element)) = self.elements.get_mut(index) {
                element.present = false;
            }
        }
        Ok(samples)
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
        let channels = self.layout.channels.len().max(1);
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
        let pts = base + offset as i64 * self.time_base.den / self.sample_rate as i64;
        self.queue.push_back(AudioFrame {
            pts,
            sample_rate: self.sample_rate,
            channels: channels as u16,
            samples: samples[begin..stop].to_vec(),
        });
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        let base = pkt.pts.unwrap_or(self.next_pts);
        let mut consumed = 0usize;
        if self.adts {
            let data = &pkt.data;
            let mut pos = 0;
            while pos < data.len() {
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
                if header.raw_blocks != 1 {
                    return Err(Error::Unsupported(
                        "aac: multiple raw data blocks in one ADTS frame".into(),
                    ));
                }
                if !self.configured || header.sample_rate != self.sample_rate {
                    self.adts_configure(&header)?;
                }
                let payload = &data[pos + header.header_len..pos + header.frame_length];
                let samples = self.decode_raw_block(payload)?;
                self.push_frame(samples, base, consumed);
                consumed += self.m;
                pos += header.frame_length;
            }
            if consumed > 0 {
                self.next_pts =
                    base + consumed as i64 * self.time_base.den / self.sample_rate as i64;
            }
        } else {
            let samples = self.decode_raw_block(&pkt.data)?;
            self.push_frame(samples, base, 0);
            self.next_pts = base + self.m as i64 * self.time_base.den / self.sample_rate as i64;
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.queue.pop_front())
    }

    fn flush(&mut self) {
        // Every raw data block is decoded completely by `send`; AAC-LC keeps no
        // delayed samples beyond the overlap already held in the channel state.
        self.next_pts = 0;
    }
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
    fn al04_asc_pce_is_mono() {
        let data = [0x12, 0x00, 0x05, 0x04, 0x00, 0x20, 0x01, 0xe0, 0x00];
        let config = parse_audio_specific_config(&data).unwrap();
        assert_eq!(config.sample_rate, 44100);
        assert_eq!(config.layout, vec![(SCE, 0, FRONT)]);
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
}
