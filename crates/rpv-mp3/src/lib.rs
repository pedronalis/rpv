//! MPEG-1/2/2.5 audio decoder for Layers I, II and III (`MP1`, `MP2`, `MP3`).
//!
//! Layer III is the complete path used by Matroska `A_MPEG/L3` tracks and native `.mp3`
//! streams: frame headers with CRC protection, side information, the bit reservoir,
//! scalefactors for both MPEG-1 and LSF streams, Huffman decoding with the big-value and
//! count1 tables, requantization, mid/side and intensity stereo, short-block reordering,
//! alias reduction, long/short/mixed inverse MDCT with overlap-add, and the 512-tap polyphase
//! synthesis bank. Gapless playback follows the Xing/Info and LAME/Lavc encoder-delay header,
//! trimming the same samples FFmpeg's MP3 demuxer trims.
//!
//! Layers I and II (MPEG-1 and MPEG-2 LSF) decode every allocation table, uniform and grouped
//! quantizer, joint/intensity stereo and the protected header; Layer I and II share the same
//! synthesis bank. Free-format streams (bitrate index zero) get their frame size from the next
//! sync word, bounded by [`FREE_FORMAT_LIMIT`], for every layer.
//!
//! `#[forbid(unsafe_code)]`, no external dependencies.

#![forbid(unsafe_code)]
#![allow(
    clippy::excessive_precision,
    clippy::needless_range_loop,
    clippy::too_many_arguments
)]
#![allow(
    clippy::manual_memcpy,
    clippy::assign_op_pattern,
    clippy::unnecessary_cast
)]
#![allow(clippy::field_reassign_with_default)]

use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use std::collections::VecDeque;

mod decode;
mod demux;
pub mod layer12;
mod tables;

use decode::{Bits, Granule};
use tables::SAMPLE_RATES;

use decode::dsp;
pub use demux::{Mp3Demuxer, probe};

/// Number of decoded samples the synthesis bank delays at the start of a Layer III stream.
pub const DECODER_DELAY: u64 = 529;

/// Largest frame accepted for a free-format stream: the longest standardized MPEG audio frame
/// is 5760 bytes (Layer III at 320 kbit/s and 8 kHz), so this leaves headroom without ever
/// allocating from an untrusted length.
pub const FREE_FORMAT_LIMIT: usize = 8192;

/// Output gain of the synthesis bank for Layer I/II subband samples, which are already in the
/// reference decoder's 23-bit fixed-point scale.
const LAYER12_OUTPUT_GAIN: f32 = 1.0;

const BITRATES_V1_L1: [u32; 15] = [
    0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
];
const BITRATES_V1_L2: [u32; 15] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
];
const BITRATES_V2_L1: [u32; 15] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
];
const BITRATES_V2_L2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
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

/// Parsed MPEG audio frame header (Layers I, II and III).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// MPEG version as `1`, `2` or `25`.
    pub version: u8,
    pub layer: u8,
    pub crc: bool,
    pub bitrate: u32,
    pub sample_rate: u32,
    /// Index into the nine-entry scalefactor band tables (0-2 MPEG-1, 3-5 MPEG-2, 6-8 2.5).
    /// Layer I/II only use it to report the stream parameters.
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
        let layer = match (word >> 17) & 3 {
            3 => 1u8,
            2 => 2u8,
            1 => 3u8,
            _ => return None,
        };
        let crc = (word >> 16) & 1 == 0;
        let bitrate_index = ((word >> 12) & 15) as usize;
        let sample_rate_index = ((word >> 10) & 3) as usize;
        if bitrate_index == 15 || sample_rate_index == 3 {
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
        let (bitrate, frame_size, samples_per_frame) = if bitrate_index == 0 {
            // Free format: the frame size comes from the distance to the next sync word.
            let samples = match layer {
                1 => 384,
                2 => 1152,
                _ => {
                    if lsf {
                        576
                    } else {
                        1152
                    }
                }
            };
            (0, 0, samples)
        } else {
            let bitrate = match (layer, lsf) {
                (1, false) => BITRATES_V1_L1[bitrate_index],
                (1, true) => BITRATES_V2_L1[bitrate_index],
                (2, false) => BITRATES_V1_L2[bitrate_index],
                (2, true) => BITRATES_V2_L2[bitrate_index],
                (_, false) => BITRATES_V1_L3[bitrate_index],
                (_, true) => BITRATES_V2_L3[bitrate_index],
            };
            let frame_size = match layer {
                1 => (12 * bitrate as usize * 1000 / sample_rate as usize + padding) * 4,
                2 => 144 * bitrate as usize * 1000 / sample_rate as usize + padding,
                _ => {
                    (if lsf { 72 } else { 144 }) * bitrate as usize * 1000 / sample_rate as usize
                        + padding
                }
            };
            let samples = match layer {
                1 => 384,
                2 => 1152,
                _ => {
                    if lsf {
                        576
                    } else {
                        1152
                    }
                }
            };
            (bitrate, frame_size, samples)
        };
        let channels = if mode_bits == 3 { 1 } else { 2 };
        let mode = match mode_bits {
            0 => Mode::Stereo,
            1 => Mode::Joint,
            2 => Mode::Dual,
            _ => Mode::Mono,
        };
        Some(Self {
            version,
            layer,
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

    /// True when the header uses the free-format bitrate index and the frame length must be
    /// found from the next sync word.
    pub fn is_free(&self) -> bool {
        self.bitrate == 0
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
    main_buffer: Vec<u8>,
    main_data_begin: usize,
    granules: [[Granule; 2]; 2],
    overlap: [[[f32; 18]; 32]; 2],
    synth: [[f32; 1024]; 2],
    synth_offset: [usize; 2],
    dither: [f32; 2],
    pending: VecDeque<AudioFrame>,
    started: bool,
    layer: u8,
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
            main_buffer: Vec::new(),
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
            layer: 0,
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
            if self.pending.len() >= 64
                || self
                    .pending
                    .iter()
                    .map(|frame| frame.samples.len())
                    .sum::<usize>()
                    >= 16 * 1024 * 1024
            {
                return Err(Error::Invalid("MPEG audio output queue limit".into()));
            }
            let Some(mut header) = Header::parse(&data[offset..]) else {
                // Like the MP3 demuxer, resynchronize on the next valid header instead of
                // giving up on a corrupt or tagged tail.
                offset += 1;
                continue;
            };
            // A packet may end in a partial frame: the reference decoder decodes the bytes it
            // has and treats the missing main data as zeros, so the final frame is not lost.
            let available = data.len() - offset;
            let size = if header.is_free() {
                free_frame_size(&data[offset..], &header).min(available)
            } else {
                header.frame_size.min(available)
            };
            let side_info = if header.layer == 3 {
                header.side_info_len()
            } else {
                0
            };
            if size < 4 + usize::from(header.crc) * 2 + side_info {
                // Too short even for the side information: nothing decodable is left.
                break;
            }
            if header.is_free() {
                header.bitrate = free_bitrate(header.layer, size, header.sample_rate);
            }
            let frame = &data[offset..offset + size];
            offset += size;

            if self.layer != 0 && self.layer != header.layer {
                self.reset_layer_state();
            }
            self.layer = header.layer;

            if !self.started {
                self.started = true;
                self.sample_rate = header.sample_rate;
                self.channels = header.channels;
                if header.layer == 3
                    && self.enabled
                    && let Some(xing) = parse_xing(frame, &header)
                {
                    if xing.lame {
                        self.skip = DECODER_DELAY + xing.delay;
                        if xing.frames > 0 {
                            // The Xing frame itself is dropped, so the audio timeline is
                            // `frames * samples_per_frame`. The start delay is skipped and the
                            // end padding is cut, exactly like the FFmpeg MP3 demuxer.
                            let total = xing.frames * header.samples_per_frame as u64;
                            self.limit =
                                Some(total.saturating_sub(xing.padding.saturating_add(xing.delay)));
                        }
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
            let samples = match header.layer {
                1 | 2 => self.decode_layer12_frame(frame, &header)?,
                _ => self.decode_frame(frame, &header)?,
            };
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
            self.next_pts = Some(advance_pts(
                frame_pts,
                decoded as usize,
                self.sample_rate,
                self.time_base,
            ));
        }
        Ok(())
    }

    /// Decodes one Layer I or Layer II frame and interleaves the synthesis output.
    fn decode_layer12_frame(&mut self, frame: &[u8], header: &Header) -> Result<Vec<f32>> {
        let header_len = 4 + usize::from(header.crc) * 2;
        if header_len > frame.len() {
            return Err(Error::Invalid("short MPEG audio frame".into()));
        }
        let mut bits = Bits::new(frame, header_len * 8);
        let channels = self.channels as usize;
        let blocks = if header.layer == 1 { 12 } else { 36 };
        let mut subbands = [[[0.0f32; 32]; 36]; 2];
        if header.layer == 1 {
            layer12::decode_layer1(&mut bits, header, &mut subbands);
        } else {
            layer12::decode_layer2(&mut bits, header, &mut subbands);
        }
        let dsp = dsp();
        let mut pcm: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for channel in 0..channels {
            pcm[channel].reserve(blocks * 32);
            for block in 0..blocks {
                let mut out = [0.0f32; 32];
                dsp.synthesize_gain(
                    &mut self.synth[channel],
                    &mut self.synth_offset[channel],
                    &mut self.dither[channel],
                    &subbands[channel][block],
                    &mut out,
                    LAYER12_OUTPUT_GAIN,
                );
                pcm[channel].extend_from_slice(&out);
            }
        }
        let mut samples = Vec::with_capacity(blocks * 32 * channels);
        if channels == 1 {
            samples.extend_from_slice(&pcm[0]);
        } else {
            for index in 0..blocks * 32 {
                samples.push(pcm[0][index]);
                samples.push(pcm[1][index]);
            }
        }
        Ok(samples)
    }

    /// Drops decoder state when a stream switches between audio layers. A pure Layer III
    /// stream never reaches this path.
    fn reset_layer_state(&mut self) {
        self.reservoir.clear();
        self.main_buffer.clear();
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
        self.skip = 0;
        self.limit = None;
        self.emitted = 0;
        self.gapless = None;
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
        let mut buffer = std::mem::take(&mut self.main_buffer);
        buffer.clear();
        buffer.reserve(old_len + main_len + main_data_begin);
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
                    dsp.decode_granule(
                        &mut bits,
                        &mut self.granules[ch][gr],
                        &previous,
                        lsf,
                        sample_rate_index,
                        intensity,
                        start,
                    );
                }
                decoded_any = true;
            }
            consumed_bits = bits.pos;
        }

        // Keep the whole concatenated main data so a `main_data_begin` inside the previous
        // frames finds the bytes the encoder wrote there.
        self.main_buffer = std::mem::replace(&mut self.reservoir, buffer);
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

            let mut pcm = [[0.0f32; 576]; 2];
            for ch in 0..channels {
                let granule = &mut self.granules[ch][gr];
                let mut blocks = [[0.0f32; 32]; 18];
                if decoded_any {
                    dsp.reorder(granule, sample_rate_index);
                    dsp.antialias(granule);
                    dsp.imdct(granule, &mut self.overlap[ch], &mut blocks);
                } else {
                    for band in 0..32 {
                        for i in 0..18 {
                            blocks[i][band] = self.overlap[ch][band][i];
                            self.overlap[ch][band][i] = 0.0;
                        }
                    }
                }
                for (step, block) in blocks.iter().enumerate() {
                    let out: &mut [f32; 32] = (&mut pcm[ch][step * 32..step * 32 + 32])
                        .try_into()
                        .unwrap();
                    dsp.synthesize(
                        &mut self.synth[ch],
                        &mut self.synth_offset[ch],
                        &mut self.dither[ch],
                        block,
                        out,
                    );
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
                // `scfsi` was parsed before this loop; keep it when the rest of the fields are
                // rebuilt.
                let mut g = Granule {
                    scfsi: self.granules[ch][gr].scfsi,
                    ..Granule::default()
                };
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
        self.layer = 0;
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

/// Finds the end of a free-format frame from the next header with the same stream parameters.
/// The scan is bounded by [`FREE_FORMAT_LIMIT`]; a packet that ends before the next sync is
/// treated as a final (possibly partial) frame, exactly like the reference decoder tolerates a
/// truncated tail.
fn free_frame_size(data: &[u8], header: &Header) -> usize {
    let minimum = 4 + usize::from(header.crc) * 2;
    let limit = data.len().min(FREE_FORMAT_LIMIT);
    let mut position = minimum;
    while position + 4 <= limit {
        if let Some(candidate) = Header::parse(&data[position..])
            && candidate.version == header.version
            && candidate.layer == header.layer
            && candidate.sample_rate == header.sample_rate
            && candidate.mode == header.mode
            && candidate.mode_ext == header.mode_ext
            && candidate.is_free() == header.is_free()
        {
            // Reject a false sync inside the payload by requiring that the candidate header
            // can carry its own side information and that it fits in the remaining bytes.
            let side_info = if candidate.layer == 3 {
                candidate.side_info_len()
            } else {
                0
            };
            if position + 4 + side_info <= data.len()
                && (candidate.is_free() || position + candidate.frame_size <= data.len())
            {
                return position;
            }
        }
        position += 1;
    }
    limit
}

/// Nominal bitrate in kbit/s implied by a free-format frame length, used to select the Layer II
/// allocation table.
fn free_bitrate(layer: u8, frame_size: usize, sample_rate: u32) -> u32 {
    let divisor = match layer {
        1 => 48_000u64,
        2 => 144_000,
        _ => 144_000,
    };
    (frame_size as u64 * sample_rate as u64 / divisor) as u32
}

fn advance_pts(pts: i64, samples: usize, sample_rate: u32, time_base: Rational) -> i64 {
    if sample_rate == 0 {
        return pts;
    }
    let ticks =
        samples as i128 * time_base.den as i128 / (sample_rate as i128 * time_base.num as i128);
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
    /// True when the tag carries the LAME/Lavf/Lavc encoder delay; only those tags make the
    /// reference demuxer trim the stream.
    lame: bool,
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
                lame: false,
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
            lame,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn stream(sample_rate: u32, channels: u16) -> rpv_core::StreamInfo {
        rpv_core::StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Audio,
            codec: rpv_core::Codec::Mp3,
            time_base: Rational {
                num: 1,
                den: sample_rate as i64,
            },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: Vec::new(),
            width: 0,
            height: 0,
            sample_rate,
            channels,
        }
    }

    struct BitWriter {
        bytes: Vec<u8>,
        bit: usize,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bit: 0,
            }
        }

        fn put(&mut self, value: u32, count: u32) {
            for index in (0..count).rev() {
                if self.bit.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= (((value >> index) & 1) as u8) << (7 - self.bit % 8);
                self.bit += 1;
            }
        }
    }

    /// Regression: `scfsi` is parsed before the granule fields and must survive the rebuild of
    /// the granule structs; otherwise granule 1 loses its scale-factor reuse flags.
    #[test]
    fn scfsi_survives_side_info() {
        let header = Header::parse(&[0xff, 0xfb, 0x90, 0x00]).expect("MPEG-1 stereo header");
        assert_eq!(header.channels, 2);
        let mut writer = BitWriter::new();
        writer.put(0, 9); // main_data_begin
        writer.put(0, 3); // private bits
        writer.put(0b1001, 4); // scfsi, channel 0
        writer.put(0b0110, 4); // scfsi, channel 1
        for _ in 0..2 {
            for _ in 0..2 {
                writer.put(0, 12); // part2_3_length
                writer.put(0, 9); // big_values
                writer.put(0, 8); // global_gain
                writer.put(0, 4); // scalefac_compress
                writer.put(0, 1); // window switching
                writer.put(0, 15); // table_select
                writer.put(0, 4); // region0
                writer.put(0, 3); // region1
                writer.put(0, 1); // preflag
                writer.put(0, 1); // scalefac_scale
                writer.put(0, 1); // count1table_select
            }
        }
        let mut decoder = Decoder::new(&stream(44100, 2)).expect("decoder");
        let mut bits = Bits::new(&writer.bytes, 0);
        decoder
            .parse_side_info(&mut bits, &header)
            .expect("side info");
        assert_eq!(decoder.granules[0][0].scfsi, 0);
        assert_eq!(decoder.granules[1][0].scfsi, 0);
        assert_eq!(decoder.granules[0][1].scfsi, 0b1001);
        assert_eq!(decoder.granules[1][1].scfsi, 0b0110);
    }

    /// Regression: the LAME end padding and the start delay both shorten the output; the
    /// Xing frame itself is dropped, so the timeline is `frames * samples_per_frame`.
    #[test]
    fn lame_tag_trims_delay_and_padding() {
        let data =
            fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sine.mp3")).expect("fixture");
        let mut frames = Vec::new();
        let mut offset = 0;
        while offset + 4 <= data.len() {
            let Some(header) = Header::parse(&data[offset..]) else {
                offset += 1;
                continue;
            };
            if offset + header.frame_size > data.len() {
                break;
            }
            frames.push((offset, header.frame_size));
            offset += header.frame_size;
        }
        assert!(frames.len() >= 6, "fixture has enough frames");
        let header = Header::parse(&data[frames[0].0..]).expect("first header");
        let audio_frames = 4u64;
        let delay = 100u64;
        let padding = 1000u64;

        // Turn the first frame into a Xing/Info frame with a LAME encoder-delay field.
        let mut packet = data[frames[0].0..frames[0].0 + frames[0].1].to_vec();
        let tag = 4 + header.side_info_len();
        assert!(tag + 36 <= packet.len(), "frame has room for the tag");
        packet[tag..tag + 4].copy_from_slice(b"Info");
        packet[tag + 4..tag + 8].copy_from_slice(&1u32.to_be_bytes());
        packet[tag + 8..tag + 12].copy_from_slice(&(audio_frames as u32).to_be_bytes());
        packet[tag + 12..tag + 16].copy_from_slice(b"LAME");
        let value = ((delay as u32) << 12) | padding as u32;
        let at = tag + 12 + 9 + 12;
        packet[at..at + 3].copy_from_slice(&value.to_be_bytes()[1..]);
        for &(start, size) in &frames[1..1 + audio_frames as usize] {
            packet.extend_from_slice(&data[start..start + size]);
        }

        let mut decoder = Decoder::new(&stream(44100, header.channels)).expect("decoder");
        decoder.decode_packet(&packet, Some(0)).expect("decode");
        let mut samples = 0usize;
        while let Some(frame) = decoder.receive().expect("receive") {
            samples += frame.samples.len();
        }
        let expected = (audio_frames * 1152 - delay - padding) as usize * header.channels as usize;
        assert_eq!(samples, expected);
    }

    /// Regression: a trailing byte before the last sync must not stop the scan, and a partial
    /// final frame must still be decoded (FFmpeg decodes the 23-byte tail packet of `compl`).
    #[test]
    fn resynchronizes_and_decodes_partial_final_frame() {
        let data =
            fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sine.mp3")).expect("fixture");
        let mut frames = Vec::new();
        let mut offset = 0;
        while offset + 4 <= data.len() {
            let Some(header) = Header::parse(&data[offset..]) else {
                offset += 1;
                continue;
            };
            if offset + header.frame_size > data.len() {
                break;
            }
            frames.push((offset, header.frame_size));
            offset += header.frame_size;
        }
        assert!(frames.len() >= 2, "fixture has at least two frames");
        let header = Header::parse(&data[frames[0].0..]).expect("first header");
        let partial = 4 + header.side_info_len() + 2;

        let mut packet = Vec::new();
        for &(start, size) in &frames[..2] {
            packet.extend_from_slice(&data[start..start + size]);
        }
        packet.push(0x45); // stray byte before the next sync, as in the FATE tail packet
        packet.extend_from_slice(&data[frames[0].0..frames[0].0 + partial]);

        let mut decoder = Decoder::new(&stream(44100, header.channels)).expect("decoder");
        decoder.set_gapless(false);
        decoder.decode_packet(&packet, Some(0)).expect("decode");
        let mut decoded = 0;
        while decoder.receive().expect("receive").is_some() {
            decoded += 1;
        }
        assert_eq!(decoded, 3, "two full frames plus the partial final frame");
    }

    fn header_word(
        version_bits: u8,
        layer_bits: u8,
        bitrate_index: u8,
        sample_rate_index: u8,
        padding: u8,
        mode: u8,
        mode_ext: u8,
        protection: bool,
    ) -> [u8; 4] {
        let word = (0x7ffu32 << 21)
            | ((version_bits as u32) << 19)
            | ((layer_bits as u32) << 17)
            | ((!protection as u32) << 16)
            | ((bitrate_index as u32) << 12)
            | ((sample_rate_index as u32) << 10)
            | ((padding as u32) << 9)
            | ((mode as u32) << 6)
            | ((mode_ext as u32) << 4);
        word.to_be_bytes()
    }

    #[test]
    fn header_parses_all_three_layers() {
        let layer1 = Header::parse(&header_word(3, 3, 14, 0, 0, 3, 0, true)).expect("Layer I");
        assert_eq!((layer1.layer, layer1.version), (1, 1));
        assert_eq!(layer1.bitrate, 448);
        assert_eq!(layer1.frame_size, 484);
        assert_eq!(layer1.samples_per_frame, 384);
        assert_eq!(layer1.channels, 1);

        let layer2 = Header::parse(&header_word(3, 2, 14, 1, 0, 0, 0, true)).expect("Layer II");
        assert_eq!((layer2.layer, layer2.version), (2, 1));
        assert_eq!(layer2.bitrate, 384);
        assert_eq!(layer2.sample_rate, 48000);
        assert_eq!(layer2.frame_size, 1152);
        assert_eq!(layer2.samples_per_frame, 1152);

        let lsf = Header::parse(&header_word(2, 2, 8, 0, 0, 0, 0, true)).expect("LSF Layer II");
        assert_eq!((lsf.layer, lsf.version), (2, 2));
        assert_eq!(lsf.bitrate, 64);
        assert_eq!(lsf.sample_rate, 22050);
        assert_eq!(lsf.frame_size, 417);

        let quarter = Header::parse(&header_word(0, 3, 1, 2, 0, 3, 0, true)).expect("2.5 Layer I");
        assert_eq!(quarter.layer, 1);
        assert_eq!(quarter.version, 25);
        assert_eq!(quarter.sample_rate, 8000);
        assert_eq!(quarter.frame_size, 192);
    }

    #[test]
    fn free_format_frame_size_is_bounded_and_uses_the_next_sync() {
        let header = Header::parse(&header_word(3, 1, 0, 0, 0, 0, 0, true)).expect("free MP3");
        assert!(header.is_free());
        assert_eq!(header.frame_size, 0);
        assert_eq!(header.samples_per_frame, 1152);

        let mut pair = vec![0u8; 200];
        pair[..4].copy_from_slice(&header_word(3, 1, 0, 0, 0, 0, 0, true));
        pair[100..104].copy_from_slice(&header_word(3, 1, 0, 0, 0, 0, 0, true));
        assert_eq!(free_frame_size(&pair, &header), 100);

        let tail = vec![0u8; 54];
        assert_eq!(free_frame_size(&tail, &header), 54);

        let mut far = vec![0u8; FREE_FORMAT_LIMIT + 900];
        far[..4].copy_from_slice(&header_word(3, 1, 0, 0, 0, 0, 0, true));
        far[FREE_FORMAT_LIMIT + 100..FREE_FORMAT_LIMIT + 104]
            .copy_from_slice(&header_word(3, 1, 0, 0, 0, 0, 0, true));
        assert_eq!(free_frame_size(&far, &header), FREE_FORMAT_LIMIT);
    }

    #[test]
    fn crc_covers_header_and_layer_one_allocation() {
        let mut frame = vec![0u8; 6 + 16];
        frame[..4].copy_from_slice(&header_word(3, 3, 14, 0, 0, 3, 0, false));
        for (index, byte) in frame.iter_mut().enumerate().skip(6) {
            *byte = (index as u8).wrapping_mul(37);
        }
        let protected_bits = 16 * 8;
        let crc = layer12::crc16(&frame, protected_bits);
        frame[4..6].copy_from_slice(&crc.to_be_bytes());
        assert!(layer12::crc_ok(&frame, protected_bits));
        frame[8] ^= 0x40;
        assert!(!layer12::crc_ok(&frame, protected_bits));
    }
}
