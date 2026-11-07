//! MPEG-1/2/2.5 Layer III (`MP3`) decoder.
//!
//! The decoder implements the complete Layer III path used by Matroska `A_MPEG/L3` tracks and
//! native `.mp3` streams: frame headers with CRC protection, side information, the bit
//! reservoir, scalefactors for both MPEG-1 and LSF streams, Huffman decoding with the big-value
//! and count1 tables, requantization, mid/side and intensity stereo, short-block reordering,
//! alias reduction, long/short/mixed inverse MDCT with overlap-add, and the 512-tap polyphase
//! synthesis bank. Gapless playback follows the Xing/Info and LAME/Lavc encoder-delay header,
//! trimming the same samples FFmpeg's MP3 demuxer trims.
//!
//! Layer I and Layer II are not implemented; a stream that declares them is rejected with
//! [`rpv_core::Error::Unsupported`].
//!
//! `#[forbid(unsafe_code)]`, no external dependencies.

#![forbid(unsafe_code)]
#![allow(clippy::excessive_precision, clippy::needless_range_loop, clippy::too_many_arguments)]
#![allow(clippy::manual_memcpy, clippy::assign_op_pattern, clippy::unnecessary_cast)]
#![allow(clippy::field_reassign_with_default)]

use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use std::collections::VecDeque;

mod decode;
mod tables;

use decode::{Bits, Granule};
use tables::SAMPLE_RATES;

use decode::dsp;

/// Number of decoded samples the synthesis bank delays at the start of a Layer III stream.
pub const DECODER_DELAY: u64 = 529;

const BITRATES_V1_L3: [u32; 15] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const BITRATES_V2_L3: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// Channel mode from the frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Stereo,
    Joint,
    Dual,
    Mono,
}

/// Parsed Layer III frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// MPEG version as `1`, `2` or `25`.
    pub version: u8,
    pub layer: u8,
    pub crc: bool,
    pub bitrate: u32,
    pub sample_rate: u32,
    /// Index into the nine-entry scalefactor band tables (0-2 MPEG-1, 3-5 MPEG-2, 6-8 2.5).
    pub sample_rate_index: usize,
    pub channels: u16,
    pub mode: Mode,
    pub mode_ext: u8,
    pub frame_size: usize,
    pub samples_per_frame: usize,
}

impl Header {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let word = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        if word >> 21 != 0x7ff {
            return None;
        }
        let version_bits = (word >> 19) & 3;
        let layer_bits = (word >> 17) & 3;
        if layer_bits != 1 {
            return None;
        }
        let crc = (word >> 16) & 1 == 0;
        let bitrate_index = ((word >> 12) & 15) as usize;
        let sample_rate_index = ((word >> 10) & 3) as usize;
        if bitrate_index == 0 || bitrate_index == 15 || sample_rate_index == 3 {
            return None;
        }
        let padding = ((word >> 9) & 1) as usize;
        let mode_bits = (word >> 6) & 3;
        let mode_ext = ((word >> 4) & 3) as u8;
        let (version, offset) = match version_bits {
            0 => (25u8, 6usize),
            2 => (2u8, 3usize),
            3 => (1u8, 0usize),
            _ => return None,
        };
        let sample_rate = SAMPLE_RATES[offset + sample_rate_index];
        let lsf = version != 1;
        let bitrate = if lsf {
            BITRATES_V2_L3[bitrate_index]
        } else {
            BITRATES_V1_L3[bitrate_index]
        };
        let frame_size =
            (if lsf { 72 } else { 144 }) * bitrate as usize * 1000 / sample_rate as usize + padding;
        let samples_per_frame = if lsf { 576 } else { 1152 };
        let channels = if mode_bits == 3 { 1 } else { 2 };
        let mode = match mode_bits {
            0 => Mode::Stereo,
            1 => Mode::Joint,
            2 => Mode::Dual,
            _ => Mode::Mono,
        };
        Some(Self {
            version,
            layer: 3,
            crc,
            bitrate,
            sample_rate,
            sample_rate_index: offset + sample_rate_index,
            channels,
            mode,
            mode_ext,
            frame_size,
            samples_per_frame,
        })
    }

    pub fn lsf(&self) -> bool {
        self.version != 1
    }

    pub fn side_info_len(&self) -> usize {
        match (self.lsf(), self.channels) {
            (true, 1) => 9,
            (true, _) => 17,
            (false, 1) => 17,
            (false, _) => 32,
        }
    }

    pub fn granules(&self) -> usize {
        if self.lsf() { 1 } else { 2 }
    }
}

/// Information from an `Xing`/`Info` frame, including the LAME encoder delays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gapless {
    /// Samples to drop at the very start of the decoded stream (encoder delay).
    pub delay: u64,
    /// Samples to drop at the very end of the decoded stream (encoder padding).
    pub padding: u64,
}

/// Streaming Layer III decoder implementing [`rpv_core::AudioDecoder`].
///
/// Every packet may hold one or more complete MP3 frames. Timestamps come from the packet, so
/// the demuxer remains the authority; a missing timestamp continues from the previous frame.
pub struct Decoder {
    sample_rate: u32,
    channels: u16,
    time_base: Rational,
    next_pts: Option<i64>,
    reservoir: Vec<u8>,
    main_data_begin: usize,
    granules: [[Granule; 2]; 2],
    overlap: [[[f32; 18]; 32]; 2],
    synth: [[f32; 1024]; 2],
    synth_offset: [usize; 2],
    dither: [f32; 2],
    pending: VecDeque<AudioFrame>,
    started: bool,
    skip: u64,
    limit: Option<u64>,
    emitted: u64,
    gapless: Option<Gapless>,
    enabled: bool,
}

impl Decoder {
    /// Builds a decoder for an MP3 stream. The sample rate and channel count are taken from the
    /// track when present and otherwise from the first frame.
    pub fn new(stream: &rpv_core::StreamInfo) -> Result<Self> {
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(Error::Invalid("invalid MP3 time base".into()));
        }
        Ok(Self {
            sample_rate: stream.sample_rate,
            channels: stream.channels.max(1),
            time_base: stream.time_base,
            next_pts: None,
            reservoir: Vec::new(),
            main_data_begin: 0,
            granules: [
                [Granule::default(), Granule::default()],
                [Granule::default(), Granule::default()],
            ],
            overlap: [[[0.0; 18]; 32]; 2],
            synth: [[0.0; 1024]; 2],
            synth_offset: [0; 2],
            dither: [0.0; 2],
            pending: VecDeque::new(),
            started: false,
            skip: 0,
            limit: None,
            emitted: 0,
            gapless: None,
            enabled: true,
        })
    }

    /// Enables or disables the Xing/LAME gapless trimming. Enabled by default; containers that
    /// carry their own `CodecDelay`/`DiscardPadding` can turn it off.
    pub fn set_gapless(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Gapless information discovered in the first frame, if any.
    pub fn gapless(&self) -> Option<Gapless> {
        self.gapless
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Decodes every frame contained in `data` and queues the resulting PCM.
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        let mut offset = 0usize;
        if data.len() >= 10 && &data[..3] == b"ID3" {
            let size = ((data[6] as usize) << 21)
                | ((data[7] as usize) << 14)
                | ((data[8] as usize) << 7)
                | data[9] as usize;
            offset = (10 + size).min(data.len());
        }
        let mut packet_pts = pts;
        while offset + 4 <= data.len() {
            let Some(header) = Header::parse(&data[offset..]) else {
                if !self.started {
                    offset += 1;
                    continue;
                }
                break;
            };
            if offset + header.frame_size > data.len() {
                break;
            }
            let frame = &data[offset..offset + header.frame_size];
            offset += header.frame_size;

            if !self.started {
                self.started = true;
                self.sample_rate = header.sample_rate;
                self.channels = header.channels;
                if self.enabled
                    && let Some(xing) = parse_xing(frame, &header)
                {
                    self.skip = DECODER_DELAY + xing.delay;
                    if xing.frames > 0 {
                        let total = xing.frames * header.samples_per_frame as u64;
                        self.limit = Some(total.saturating_sub(xing.padding));
                    }
                    self.gapless = Some(Gapless {
                        delay: xing.delay,
                        padding: xing.padding,
                    });
                    continue;
                }
            }
            if header.sample_rate != self.sample_rate || header.channels != self.channels {
                continue;
            }

            let frame_pts = packet_pts.or(self.next_pts).unwrap_or(0);
            let samples = self.decode_frame(frame, &header)?;
            packet_pts = None;
            let decoded = (samples.len() / self.channels as usize) as u64;

            // Xing/LAME gapless trimming: drop the decoder and encoder delay at the start and
            // stop at the end-padding boundary. FFmpeg's MP3 demuxer trims the same samples.
            let mut start = 0usize;
            let mut total = decoded as usize;
            let mut pts = frame_pts;
            if self.skip > 0 {
                let dropped = self.skip.min(decoded) as usize;
                start = dropped * self.channels as usize;
                total -= dropped;
                self.skip -= dropped as u64;
                pts = advance_pts(frame_pts, dropped, self.sample_rate, self.time_base);
            }
            let mut emit = total;
            if let Some(limit) = self.limit {
                emit = emit.min(limit.saturating_sub(self.emitted) as usize);
            }
            if emit > 0 {
                let end = start + emit * self.channels as usize;
                self.pending.push_back(AudioFrame {
                    pts,
                    sample_rate: self.sample_rate,
                    channels: self.channels,
                    samples: samples[start..end].to_vec(),
                });
                self.emitted += emit as u64;
            }
            self.next_pts = Some(advance_pts(frame_pts, decoded as usize, self.sample_rate, self.time_base));
        }
        Ok(())
    }

    fn decode_frame(&mut self, frame: &[u8], header: &Header) -> Result<Vec<f32>> {
        let side_info_len = header.side_info_len();
        let header_len = 4 + usize::from(header.crc) * 2;
        let main_start = header_len + side_info_len;
        if main_start > frame.len() {
            return Err(Error::Invalid("short MP3 frame".into()));
        }
        let mut reader = Bits::new(frame, (4 + usize::from(header.crc) * 2) * 8);
        self.parse_side_info(&mut reader, header)?;

        let main_len = frame.len() - main_start;
        // The bit reservoir only carries the unused tail of the previous frame, exactly like the
        // reference decoder. When `main_data_begin` reaches further back than that tail, the
        // missing bytes are zeros instead of older stream data.
        let main_data_begin = self.main_data_begin;
        let old_len = self.reservoir.len();
        let mut buffer = Vec::with_capacity(old_len + main_len + main_data_begin);
        let start_byte = if main_data_begin > old_len {
            buffer.resize(main_data_begin - old_len, 0);
            0
        } else {
            old_len - main_data_begin
        };
        buffer.extend_from_slice(&self.reservoir);
        buffer.extend_from_slice(&frame[main_start..]);

        let dsp = dsp();
        let lsf = header.lsf();
        let sample_rate_index = header.sample_rate_index;

        let mut decoded_any = false;
        let consumed_bits;
        {
            let mut bits = Bits::new(&buffer, start_byte * 8);
            for gr in 0..header.granules() {
                for ch in 0..self.channels as usize {
                    let start = bits.pos;
                    let intensity = self.channels == 2
                        && ch == 1
                        && header.mode == Mode::Joint
                        && header.mode_ext & 1 != 0;
                    let previous = if gr == 1 {
                        let mut copy = [0u8; 40];
                        copy.copy_from_slice(&self.granules[ch][0].scale_factors);
                        copy
                    } else {
                        [0u8; 40]
                    };
                    let mut granule = self.granules[ch][gr].clone();
                    dsp.decode_granule(
                        &mut bits,
                        &mut granule,
                        &previous,
                        lsf,
                        sample_rate_index,
                        intensity,
                        start,
                    );
                    self.granules[ch][gr] = granule;
                }
                decoded_any = true;
            }
            consumed_bits = bits.pos;
        }

        // Keep the whole concatenated main data so a `main_data_begin` inside the previous
        // frames finds the bytes the encoder wrote there.
        self.reservoir = buffer;
        if self.reservoir.len() > 4096 {
            let drain = self.reservoir.len() - 4096;
            self.reservoir.drain(..drain);
        }
        let _ = consumed_bits;

        let channels = self.channels as usize;
        let mut samples = Vec::with_capacity(header.samples_per_frame * channels);
        for gr in 0..header.granules() {
            if channels == 2 && header.mode == Mode::Joint && decoded_any {
                let (left, right) = self.granules.split_at_mut(1);
                let g0 = &left[0][gr];
                let g1 = &right[0][gr];
                let mut a = g0.sb_hybrid;
                let mut b = g1.sb_hybrid;
                decode::stereo(
                    dsp,
                    &mut a,
                    &mut b,
                    g0,
                    g1,
                    header.mode_ext,
                    lsf,
                    sample_rate_index,
                );
                self.granules[0][gr].sb_hybrid = a;
                self.granules[1][gr].sb_hybrid = b;
            }

            let mut pcm: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
            for ch in 0..channels {
                let mut granule = self.granules[ch][gr].clone();
                let mut blocks = [[0.0f32; 32]; 18];
                if decoded_any {
                    dsp.reorder(&mut granule, sample_rate_index);
                    dsp.antialias(&mut granule);
                    dsp.imdct(&granule, &mut self.overlap[ch], &mut blocks);
                } else {
                    for band in 0..32 {
                        for i in 0..18 {
                            blocks[i][band] = self.overlap[ch][band][i];
                            self.overlap[ch][band][i] = 0.0;
                        }
                    }
                }
                self.granules[ch][gr] = granule;
                pcm[ch].reserve(576);
                for block in &blocks {
                    let mut out = [0.0f32; 32];
                    dsp.synthesize(
                        &mut self.synth[ch],
                        &mut self.synth_offset[ch],
                        &mut self.dither[ch],
                        block,
                        &mut out,
                    );
                    pcm[ch].extend_from_slice(&out);
                }
            }
            if channels == 1 {
                samples.extend_from_slice(&pcm[0]);
            } else {
                for i in 0..576 {
                    samples.push(pcm[0][i]);
                    samples.push(pcm[1][i]);
                }
            }
        }

        Ok(samples)
    }

    fn parse_side_info(&mut self, bits: &mut Bits<'_>, header: &Header) -> Result<()> {
        let channels = header.channels as usize;
        let main_data_begin = if header.lsf() {
            let value = bits.read(8) as usize;
            bits.skip(channels);
            value
        } else {
            let value = bits.read(9) as usize;
            bits.skip(if channels == 2 { 3 } else { 5 });
            value
        };
        self.main_data_begin = main_data_begin;
        if !header.lsf() {
            for ch in 0..channels {
                self.granules[ch][0].scfsi = 0;
                self.granules[ch][1].scfsi = bits.read(4) as u8;
            }
        }
        for gr in 0..header.granules() {
            for ch in 0..channels {
                let mut g = Granule::default();
                g.part2_3_length = bits.read(12) as u16;
                g.big_values = bits.read(9) as u16;
                if g.big_values > 288 {
                    return Err(Error::Invalid("MP3 big_values too big".into()));
                }
                g.global_gain = bits.read(8) as u8;
                if header.mode == Mode::Joint && header.mode_ext == 2 {
                    g.global_gain = g.global_gain.wrapping_sub(2);
                }
                g.scalefac_compress = if header.lsf() {
                    bits.read(9) as u16
                } else {
                    bits.read(4) as u16
                };
                if bits.read(1) != 0 {
                    g.block_type = bits.read(2) as u8;
                    if g.block_type == 0 {
                        return Err(Error::Invalid("invalid MP3 block type".into()));
                    }
                    g.switch_point = bits.read(1) != 0;
                    for i in 0..2 {
                        g.table_select[i] = bits.read(5) as u8;
                    }
                    for i in 0..3 {
                        g.subblock_gain[i] = bits.read(3) as u8;
                    }
                    // `block_type == 2` here: only Layer III short blocks reach this branch.
                    let (r0, r1) = short_region(header.sample_rate_index, g.block_type == 2);
                    g.region_size[0] = r0;
                    g.region_size[1] = r1;
                } else {
                    g.block_type = 0;
                    g.switch_point = false;
                    for i in 0..3 {
                        g.table_select[i] = bits.read(5) as u8;
                    }
                    let region1 = bits.read(4) as usize;
                    let region2 = bits.read(3) as usize;
                    let dsp = dsp();
                    g.region_size[0] = dsp.band_index_long(header.sample_rate_index, region1 + 1);
                    g.region_size[1] = dsp
                        .band_index_long(header.sample_rate_index, (region1 + region2 + 2).min(22));
                }
                let offsets = [g.region_size[0], g.region_size[1], 288];
                let mut sizes = [0u16; 3];
                let mut previous = 0u16;
                for i in 0..3 {
                    let end = offsets[i].min(g.big_values);
                    sizes[i] = end.saturating_sub(previous);
                    previous = end;
                }
                g.region_size = sizes;
                if g.block_type == 2 {
                    if g.switch_point {
                        g.long_end = if header.sample_rate_index <= 2 { 8 } else { 6 };
                        g.short_start = 3;
                    } else {
                        g.long_end = 0;
                        g.short_start = 0;
                    }
                } else {
                    g.short_start = 13;
                    g.long_end = 22;
                }
                g.preflag = 0;
                if !header.lsf() {
                    g.preflag = bits.read(1) as u8;
                }
                g.scalefac_scale = bits.read(1) as u8;
                g.count1table_select = bits.read(1) as u8;
                self.granules[ch][gr] = g;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.reservoir.clear();
        self.main_data_begin = 0;
        self.granules = [
            [Granule::default(), Granule::default()],
            [Granule::default(), Granule::default()],
        ];
        for channel in &mut self.overlap {
            for band in channel {
                band.fill(0.0);
            }
        }
        for channel in &mut self.synth {
            channel.fill(0.0);
        }
        self.synth_offset = [0; 2];
        self.dither = [0.0; 2];
        self.pending.clear();
        self.next_pts = None;
        self.started = false;
        self.skip = 0;
        self.limit = None;
        self.emitted = 0;
        self.gapless = None;
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        self.decode_packet(&packet.data, packet.pts)
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.reset();
    }
}

fn advance_pts(pts: i64, samples: usize, sample_rate: u32, time_base: Rational) -> i64 {
    if sample_rate == 0 {
        return pts;
    }
    let ticks = samples as i128 * time_base.den as i128 / (sample_rate as i128 * time_base.num as i128);
    pts + ticks as i64
}

fn short_region(sample_rate_index: usize, short: bool) -> (u16, u16) {
    if short {
        let first = if sample_rate_index != 8 { 18 } else { 36 };
        (first, 288)
    } else {
        let first = if sample_rate_index <= 2 {
            18
        } else if sample_rate_index != 8 {
            27
        } else {
            54
        };
        (first, 288)
    }
}

struct Xing {
    frames: u64,
    delay: u64,
    padding: u64,
}

fn parse_xing(frame: &[u8], header: &Header) -> Option<Xing> {
    let offsets = [4 + header.side_info_len(), 6 + header.side_info_len()];
    for &start in &offsets {
        if start + 8 > frame.len() {
            continue;
        }
        let magic = &frame[start..start + 4];
        if magic != b"Xing" && magic != b"Info" {
            continue;
        }
        let flags = u32::from_be_bytes([
            frame[start + 4],
            frame[start + 5],
            frame[start + 6],
            frame[start + 7],
        ]);
        let mut position = start + 8;
        let mut frames = 0u64;
        if flags & 1 != 0 {
            if position + 4 > frame.len() {
                return None;
            }
            frames = u32::from_be_bytes([
                frame[position],
                frame[position + 1],
                frame[position + 2],
                frame[position + 3],
            ]) as u64;
            position += 4;
        }
        if flags & 2 != 0 {
            position += 4;
        }
        if flags & 4 != 0 {
            position += 100;
        }
        if flags & 8 != 0 {
            position += 4;
        }
        if position + 9 + 1 + 1 + 4 + 2 + 2 + 1 + 1 + 3 > frame.len() {
            return Some(Xing {
                frames,
                delay: 0,
                padding: 0,
            });
        }
        let version = &frame[position..position + 9];
        position += 9 + 1 + 1 + 4 + 2 + 2 + 1 + 1;
        let encoder = &version[..4];
        let lame = encoder == b"LAME" || encoder == b"Lavf" || encoder == b"Lavc";
        let value = ((frame[position] as u32) << 16)
            | ((frame[position + 1] as u32) << 8)
            | frame[position + 2] as u32;
        let (delay, padding) = if lame {
            ((value >> 12) as u64, (value & 0xfff) as u64)
        } else {
            (0, 0)
        };
        return Some(Xing {
            frames,
            delay,
            padding,
        });
    }
    None
}
