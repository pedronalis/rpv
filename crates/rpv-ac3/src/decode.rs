//! AC-3 and E-AC-3 frame decoding.
//!
//! The decoder keeps the fixed-point mantissas until the inverse transform,
//! as the reference implementation does, so coupling and rematrixing are
//! exact integer operations. Exponents, bit allocation and the grouping of
//! mantissas follow ATSC A/52 sections 7.1 to 7.5.

use crate::bits::Bits;
use crate::imdct::Transform;
use crate::tables::*;
use rpv_core::{Error, Result};

pub const CPL_CH: usize = 0;
pub const MAX_CHANNELS: usize = 8;
const MAX_COEFFS: usize = 256;
const MAX_CPL_BANDS: usize = 18;
const MAX_SPX_BANDS: usize = 17;

#[derive(Clone)]
struct Channel {
    exp: [i8; MAX_COEFFS],
    bap: [u8; MAX_COEFFS],
    psd: [i16; MAX_COEFFS],
    band_psd: [i16; 50],
    mask: [i16; 50],
    coeffs: [i32; MAX_COEFFS],
    transform: [f32; MAX_COEFFS],
    delay: [f32; MAX_COEFFS],
    pre_mantissa: Box<[[i32; 6]; MAX_COEFFS]>,
    start_freq: usize,
    end_freq: usize,
    num_exp_groups: usize,
    exp_strategy: [u8; 6],
    block_switch: bool,
    dither_flag: bool,
    channel_in_cpl: bool,
    channel_uses_spx: bool,
    channel_uses_aht: bool,
    first_spx_coords: bool,
    first_cpl_coords: bool,
    snr_offset: i32,
    fast_gain: i32,
    dba_mode: u8,
    dba_nsegs: usize,
    dba_offsets: [u8; 8],
    dba_lengths: [u8; 8],
    dba_values: [u8; 8],
    spx_noise_blend: [f32; MAX_SPX_BANDS],
    spx_signal_blend: [f32; MAX_SPX_BANDS],
    spx_atten_code: i32,
    cpl_coords: [i32; MAX_CPL_BANDS],
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            exp: [0; MAX_COEFFS],
            bap: [0; MAX_COEFFS],
            psd: [0; MAX_COEFFS],
            band_psd: [0; 50],
            mask: [0; 50],
            coeffs: [0; MAX_COEFFS],
            transform: [0.0; MAX_COEFFS],
            delay: [0.0; MAX_COEFFS],
            pre_mantissa: Box::new([[0; 6]; MAX_COEFFS]),
            start_freq: 0,
            end_freq: 0,
            num_exp_groups: 0,
            exp_strategy: [0; 6],
            block_switch: false,
            dither_flag: false,
            channel_in_cpl: false,
            channel_uses_spx: false,
            channel_uses_aht: false,
            first_spx_coords: true,
            first_cpl_coords: true,
            snr_offset: 0,
            fast_gain: 0,
            dba_mode: 2,
            dba_nsegs: 0,
            dba_offsets: [0; 8],
            dba_lengths: [0; 8],
            dba_values: [0; 8],
            spx_noise_blend: [0.0; MAX_SPX_BANDS],
            spx_signal_blend: [0.0; MAX_SPX_BANDS],
            spx_atten_code: -1,
            cpl_coords: [0; MAX_CPL_BANDS],
        }
    }
}

#[derive(Clone, Copy, Default)]
struct BitAllocParams {
    sr_code: usize,
    sr_shift: u8,
    slow_decay: i32,
    fast_decay: i32,
    slow_gain: i32,
    db_per_bit: i32,
    floor: i32,
    cpl_fast_leak: i32,
    cpl_slow_leak: i32,
}

struct MantGroups {
    b1: [i32; 2],
    b2: [i32; 2],
    b4: i32,
    b1_len: usize,
    b2_len: usize,
    b4_len: usize,
}

impl MantGroups {
    fn new() -> Self {
        Self {
            b1: [0; 2],
            b2: [0; 2],
            b4: 0,
            b1_len: 0,
            b2_len: 0,
            b4_len: 0,
        }
    }
}

/// Small lagged-Fibonacci generator matching `av_lfg_init(seed = 0)`.
struct Lfg {
    state: [u32; 64],
    index: u32,
}

impl Lfg {
    fn new() -> Self {
        // State after `av_lfg_init(&lfg, 0)` on a zeroed context: the first
        // eight entries are never written by the initialiser, and the other
        // 56 come from FFmpeg's MD5 loop. Reproducing it exactly keeps the
        // zero-bit-mantissa dither identical to the reference decoder.
        const STATE: [u32; 64] = [
            0, 0, 0, 0, 0, 0, 0, 0, 993487710, 4117489507, 3416434684, 2538713799, 1528817306,
            2248869295, 723931338, 2460581808, 1930815723, 2338490275, 769382579, 487165090,
            1785050232, 3383897524, 2520251343, 3561126196, 3012616885, 2460503346, 554741894,
            631838767, 596809201, 3338159863, 1549482577, 3869751860, 3596186405, 2771903455,
            3414222132, 3941397212, 2612751313, 782810385, 2349256288, 1750707997, 4049204814,
            3256073478, 710768517, 3860978772, 3100351118, 3869544952, 2245517093, 2440927982,
            2975253779, 1540958685, 4138326705, 3287047978, 1377116941, 3803609047, 1881028327,
            1409671879, 3721083618, 2511890154, 514931866, 879118018, 2342815014, 3005606335,
            703626569, 3381055288,
        ];
        Self {
            state: STATE,
            index: 0,
        }
    }

    fn get(&mut self) -> u32 {
        let i = (self.index & 63) as usize;
        let a = self.state[(self.index.wrapping_sub(24) & 63) as usize]
            .wrapping_add(self.state[(self.index.wrapping_sub(55) & 63) as usize]);
        self.state[i] = a;
        self.index = self.index.wrapping_add(1);
        a
    }
}

pub struct Decoder {
    sample_rate: u32,
    time_base: rpv_core::Rational,
    transform: Transform,
    dep_delay: Vec<[f32; MAX_COEFFS]>,
    mant: Mantissas,
    lfg: Lfg,

    channels: Vec<Channel>,
    chans: usize,
    fbw: usize,
    lfe_ch: usize,
    channel_mode: u8,
    eac3: bool,
    num_blocks: usize,
    frame_type: u8,
    substreamid: u8,
    bitstream_id: u8,
    bitstream_mode: u8,
    sr_shift: u8,
    params: BitAllocParams,
    cpl_in_use: [bool; 6],
    cpl_strategy_exists: [bool; 6],
    first_cpl_leak: bool,
    phase_flags_in_use: bool,
    phase_flags: [bool; MAX_CPL_BANDS],
    cpl_band_struct: [u8; MAX_CPL_BANDS],
    cpl_band_sizes: [usize; MAX_CPL_BANDS],
    num_cpl_bands: usize,
    rematrix_flags: [bool; 4],
    num_rematrix_bands: usize,
    dynamic_range: [f32; 2],

    spx_in_use: bool,
    spx_band_struct: [u8; MAX_SPX_BANDS],
    spx_band_sizes: [usize; MAX_SPX_BANDS],
    num_spx_bands: usize,
    spx_dst_start_freq: usize,
    spx_src_start_freq: usize,
    spx_dst_end_freq: usize,

    // E-AC-3 per-frame syntax
    snr_offset_strategy: u8,
    block_switch_syntax: bool,
    dither_flag_syntax: bool,
    bit_allocation_syntax: bool,
    fast_gain_syntax: bool,
    dba_syntax: bool,
    skip_syntax: bool,
    parse_aht_info: bool,
    channel_map: u16,

    queue: std::collections::VecDeque<(rpv_core::AudioFrame, u64)>,
    downmixed: bool,
    different_transforms: bool,
    next_pts: i64,
    frames_decoded: usize,
}

impl Decoder {
    pub fn new(stream: &rpv_core::StreamInfo) -> Result<Self> {
        let time_base = if stream.time_base.num != 0 && stream.time_base.den != 0 {
            stream.time_base
        } else {
            rpv_core::Rational {
                num: 1,
                den: stream.sample_rate.max(1) as i64,
            }
        };
        let rate = if stream.sample_rate != 0 {
            stream.sample_rate
        } else {
            48000
        };
        Ok(Self {
            sample_rate: rate,
            time_base,
            transform: Transform::new(),
            dep_delay: vec![[0.0; MAX_COEFFS]; MAX_CHANNELS + 2],
            mant: Mantissas::new(),
            lfg: Lfg::new(),
            channels: vec![Channel::default(); MAX_CHANNELS + 1],
            chans: 2,
            fbw: 2,
            lfe_ch: 3,
            channel_mode: 2,
            eac3: false,
            num_blocks: 6,
            frame_type: 0,
            substreamid: 0,
            bitstream_id: 8,
            bitstream_mode: 0,
            sr_shift: 0,
            params: BitAllocParams::default(),
            cpl_in_use: [false; 6],
            cpl_strategy_exists: [false; 6],
            first_cpl_leak: false,
            phase_flags_in_use: false,
            phase_flags: [false; MAX_CPL_BANDS],
            cpl_band_struct: [0; MAX_CPL_BANDS],
            cpl_band_sizes: [0; MAX_CPL_BANDS],
            num_cpl_bands: 0,
            rematrix_flags: [false; 4],
            num_rematrix_bands: 0,
            dynamic_range: [1.0; 2],
            spx_in_use: false,
            spx_band_struct: [0; MAX_SPX_BANDS],
            spx_band_sizes: [0; MAX_SPX_BANDS],
            num_spx_bands: 0,
            spx_dst_start_freq: 0,
            spx_src_start_freq: 0,
            spx_dst_end_freq: 0,
            snr_offset_strategy: 2,
            block_switch_syntax: true,
            dither_flag_syntax: true,
            bit_allocation_syntax: true,
            fast_gain_syntax: false,
            dba_syntax: true,
            skip_syntax: true,
            parse_aht_info: false,
            channel_map: 0,
            queue: std::collections::VecDeque::new(),
            downmixed: true,
            different_transforms: false,
            next_pts: 0,
            frames_decoded: 0,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn take_frames_with_layout(&mut self) -> Vec<(rpv_core::AudioFrame, u64)> {
        self.queue.drain(..).collect()
    }
    pub fn take_frames(&mut self) -> Vec<rpv_core::AudioFrame> {
        self.queue.drain(..).map(|(frame, _)| frame).collect()
    }

    pub fn flush(&mut self) {
        self.queue.clear();
        self.next_pts = 0;
        for ch in &mut self.channels {
            ch.delay = [0.0; MAX_COEFFS];
            ch.coeffs = [0; MAX_COEFFS];
        }
        for delay in &mut self.dep_delay {
            delay.fill(0.0);
        }
        self.downmixed = false;
        self.different_transforms = false;
    }

    /// Decode every complete frame in a packet.
    ///
    /// A dependent E-AC-3 substream that follows an independent frame in the
    /// same packet is merged into it, as FFmpeg's superframe handling does.
    pub fn send_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        let base = pts.unwrap_or(self.next_pts);
        let Some(mut pos) = find_sync(data) else {
            return Ok(());
        };
        let mut consumed = 0i64;
        let mut pending: Option<AudioFrameParts> = None;
        while pos + 7 <= data.len() {
            if self.queue.len() + usize::from(pending.is_some()) >= 64
                || self
                    .queue
                    .iter()
                    .map(|(frame, _)| frame.samples.len())
                    .sum::<usize>()
                    >= 16 * 1024 * 1024
            {
                return Err(Error::Invalid("AC-3 output queue limit".into()));
            }
            let frame = &data[pos..];
            let header = match parse_header(frame) {
                Ok(header) => header,
                Err(_) => break,
            };
            if frame.len() < header.frame_size {
                break;
            }
            let frame = &frame[..header.frame_size];
            pos += frame.len();
            if header.frame_type == 1 {
                // Dependent substream: only valid after a compatible
                // independent frame in the same packet.
                if header.eac3
                    && let Some(ind) = pending.take()
                {
                    if ind.num_blocks == header.num_blocks && ind.sample_rate == header.sample_rate
                    {
                        let dep = self.decode_substream(frame, &header, true)?;
                        pending = Some(merge_dependent(ind, dep));
                    } else {
                        self.flush_parts(ind, base, &mut consumed);
                    }
                }
                continue;
            }
            if let Some(ind) = pending.take() {
                self.flush_parts(ind, base, &mut consumed);
            }
            pending = Some(self.decode_substream(frame, &header, false)?);
        }
        if let Some(ind) = pending.take() {
            self.flush_parts(ind, base, &mut consumed);
        }
        self.next_pts = scale_pts(base, consumed, self.time_base, self.sample_rate);
        Ok(())
    }

    fn flush_parts(&mut self, parts: AudioFrameParts, base: i64, consumed: &mut i64) {
        let count = parts.num_blocks * 256;
        self.push_parts(parts, base, *consumed, count);
        *consumed += count as i64;
    }

    fn push_parts(&mut self, parts: AudioFrameParts, base: i64, consumed: i64, count: usize) {
        let channels = parts.order.len();
        let mut samples = vec![0.0f32; count * channels];
        for (c, &src) in parts.order.iter().enumerate() {
            let channel = &parts.channels[src];
            for i in 0..count {
                samples[i * channels + c] = channel[i];
            }
        }
        let pts = scale_pts(base, consumed, self.time_base, self.sample_rate);
        self.queue.push_back((
            rpv_core::AudioFrame {
                pts,
                sample_rate: parts.sample_rate,
                channels: channels as u16,
                samples,
            },
            parts.layout,
        ));
    }

    /// Decode one substream frame.
    fn decode_substream(
        &mut self,
        data: &[u8],
        header: &Header,
        dependent: bool,
    ) -> Result<AudioFrameParts> {
        self.frames_decoded += 1;
        let mut bits = Bits::new(data);
        bits.skip(header.header_bits)?;
        self.begin_frame(&mut bits, header)?;
        let mut blocks = vec![vec![0.0f32; header.num_blocks * 256]; header.channels];
        for blk in 0..header.num_blocks {
            self.decode_audio_block(&mut bits, blk)?;
            if self.different_transforms && self.downmixed {
                self.upmix_delay();
                self.downmixed = false;
            }
            let (channels, dep_delay, transform) =
                (&mut self.channels, &mut self.dep_delay, &mut self.transform);
            for ch in 1..=header.channels {
                let dst = &mut blocks[ch - 1][blk * 256..blk * 256 + 256];
                let channel = &mut channels[ch];
                let delay = if dependent {
                    &mut dep_delay[ch]
                } else {
                    &mut channel.delay
                };
                transform.block(&channel.transform, channel.block_switch, delay, dst);
            }
        }
        let order = output_order(header.channel_mode, header.lfe_on);
        Ok(AudioFrameParts {
            layout: AC3_LAYOUT[header.channel_mode as usize & 7]
                | if header.lfe_on { 8 } else { 0 },
            channels: blocks,
            num_blocks: header.num_blocks,
            sample_rate: self.sample_rate,
            order,
            channel_mode: header.channel_mode,
            lfe_on: header.lfe_on,
            channel_map: self.channel_map,
        })
    }

    fn begin_frame(&mut self, bits: &mut Bits, header: &Header) -> Result<()> {
        self.eac3 = header.eac3;
        self.num_blocks = header.num_blocks;
        self.frame_type = header.frame_type;
        self.substreamid = header.substreamid;
        self.channel_mode = header.channel_mode;
        self.bitstream_id = header.bitstream_id;
        self.bitstream_mode = header.bitstream_mode;
        self.sr_shift = header.sr_shift;
        self.sample_rate = header.sample_rate;
        self.chans = header.channels;
        self.fbw = header.channels - header.lfe_on as usize;
        self.lfe_ch = self.fbw + 1;
        self.channel_map = header.channel_map;
        self.params.sr_code = header.sr_code as usize;
        self.params.sr_shift = header.sr_shift;
        if self.channels.len() < self.chans + 2 {
            self.channels.resize(self.chans + 2, Channel::default());
        }
        if self.lfe_ch > 0 {
            let ch = &mut self.channels[self.lfe_ch];
            ch.start_freq = 0;
            ch.end_freq = 7;
            ch.num_exp_groups = 2;
            ch.channel_in_cpl = false;
        }
        if header.eac3 {
            self.parse_eac3_frame_info(bits, header)?;
        } else {
            self.parse_ac3_bsi(bits, header)?;
        }
        Ok(())
    }

    fn parse_ac3_bsi(&mut self, bits: &mut Bits, header: &Header) -> Result<()> {
        self.snr_offset_strategy = 2;
        self.block_switch_syntax = true;
        self.dither_flag_syntax = true;
        self.bit_allocation_syntax = true;
        self.fast_gain_syntax = false;
        self.dba_syntax = true;
        self.skip_syntax = true;
        self.parse_aht_info = false;
        self.first_cpl_leak = false;
        self.cpl_strategy_exists = [false; 6];
        for _ in 0..(if header.channel_mode == 0 { 2 } else { 1 }) {
            let _dialnorm = -(bits.read(5)? as i32);
            let compre = bits.bit()?;
            if compre {
                let _ = bits.read(8)?;
            }
            if bits.bit()? {
                bits.skip(8)?;
            }
            if bits.bit()? {
                bits.skip(7)?;
            }
        }
        bits.skip(2)?;
        if header.bitstream_id != 6 {
            if bits.bit()? {
                bits.skip(14)?;
            }
            if bits.bit()? {
                bits.skip(14)?;
            }
        } else {
            let alternate = bits.bit()?;
            if alternate {
                let _ = bits.read(2)?;
                let _ = bits.read(3)?;
                let _ = bits.read(3)?;
                let _ = bits.read(3)?;
                let _ = bits.read(3)?;
            }
            if bits.bit()? {
                let _ = bits.read(2)?;
                let _ = bits.read(2)?;
                bits.skip(10)?;
            }
        }
        if bits.bit()? {
            let count = bits.read(6)?;
            for _ in 0..=count {
                bits.skip(8)?;
            }
        }
        Ok(())
    }

    fn parse_eac3_frame_info(&mut self, bits: &mut Bits, header: &Header) -> Result<()> {
        // E-AC-3 bit stream information (ETSI TS 102 366 E.1.2): volume
        // control, dependent channel map, mixing and informational metadata.
        bits.skip(5)?; // bitstream id
        for _ in 0..(if header.channel_mode == 0 { 2 } else { 1 }) {
            let _dialnorm = bits.read(5)?;
            if bits.bit()? {
                bits.skip(8)?;
            }
        }
        if header.frame_type == 1 {
            let present = bits.bit()?;
            if present {
                self.channel_map = bits.read(16)? as u16;
            }
        }
        if bits.bit()? {
            if header.channel_mode > 2 {
                let _preferred = bits.read(2)?;
                if header.channel_mode & 1 != 0 {
                    let _ = bits.read(3)?;
                    let _ = bits.read(3)?;
                }
                if header.channel_mode & 4 != 0 {
                    let _ = bits.read(3)?;
                    let _ = bits.read(3)?;
                }
            }
            if header.lfe_on && bits.bit()? {
                let _ = bits.read(5)?;
            }
            if header.frame_type == 0 {
                for _ in 0..(if header.channel_mode == 0 { 2 } else { 1 }) {
                    if bits.bit()? {
                        bits.skip(6)?;
                    }
                }
                if bits.bit()? {
                    bits.skip(6)?;
                }
                match bits.read(2)? {
                    1 => bits.skip(5)?,
                    2 => bits.skip(12)?,
                    3 => {
                        let size = (bits.read(5)? as usize + 2) * 8;
                        bits.skip(size)?;
                    }
                    _ => {}
                }
                if header.channel_mode < 2 {
                    for _ in 0..(if header.channel_mode == 0 { 2 } else { 1 }) {
                        if bits.bit()? {
                            bits.skip(8)?;
                            bits.skip(6)?;
                        }
                    }
                }
                if bits.bit()? {
                    for _ in 0..header.num_blocks {
                        if header.num_blocks == 1 || bits.bit()? {
                            bits.skip(5)?;
                        }
                    }
                }
            }
        }
        if bits.bit()? {
            self.bitstream_mode = bits.read(3)? as u8;
            bits.skip(2)?;
            if header.channel_mode == 2 {
                let _ = bits.read(2)?;
                let _ = bits.read(2)?;
            }
            if header.channel_mode >= 6 {
                let _ = bits.read(2)?;
            }
            for _ in 0..(if header.channel_mode == 0 { 2 } else { 1 }) {
                if bits.bit()? {
                    bits.skip(8)?;
                }
            }
            if header.sr_code != 3 {
                bits.skip(1)?;
            }
        }
        if header.frame_type == 0 && header.num_blocks != 6 {
            bits.skip(1)?;
        }
        if header.frame_type == 2 && (header.num_blocks == 6 || bits.bit()?) {
            bits.skip(6)?;
        }
        if bits.bit()? {
            let add = bits.read(6)? as usize;
            let mut i = 0;
            while i <= add {
                if i == 0 {
                    bits.skip(7)?;
                    if bits.bit()? {
                        bits.skip(8)?;
                        i += 1;
                    }
                } else {
                    bits.skip(8)?;
                }
                i += 1;
            }
        }
        let ac3_exponent_strategy;
        if self.num_blocks == 6 {
            ac3_exponent_strategy = bits.bit()?;
            self.parse_aht_info = bits.bit()?;
        } else {
            ac3_exponent_strategy = true;
            self.parse_aht_info = false;
        }
        self.snr_offset_strategy = bits.read(2)? as u8;
        let parse_transient = bits.bit()?;
        self.block_switch_syntax = bits.bit()?;
        if !self.block_switch_syntax {
            for ch in &mut self.channels {
                ch.block_switch = false;
            }
        }
        self.dither_flag_syntax = bits.bit()?;
        if !self.dither_flag_syntax {
            for ch in 1..=self.fbw {
                self.channels[ch].dither_flag = true;
            }
        }
        self.channels[CPL_CH].dither_flag = false;
        self.channels[self.lfe_ch].dither_flag = false;
        self.bit_allocation_syntax = bits.bit()?;
        if !self.bit_allocation_syntax {
            self.params.slow_decay = SLOW_DECAY[2] as i32;
            self.params.fast_decay = FAST_DECAY[1] as i32;
            self.params.slow_gain = SLOW_GAIN[1];
            self.params.db_per_bit = DB_PER_BIT[2];
            self.params.floor = FLOOR[7];
        }
        self.fast_gain_syntax = bits.bit()?;
        self.dba_syntax = bits.bit()?;
        self.skip_syntax = bits.bit()?;
        let parse_spx_atten = bits.bit()?;
        // Coupling strategy occurrence and per-block coupling use.
        let mut num_cpl_blocks = 0;
        if self.channel_mode > 1 {
            for blk in 0..self.num_blocks {
                self.cpl_strategy_exists[blk] = blk == 0 || bits.bit()?;
                if self.cpl_strategy_exists[blk] {
                    self.cpl_in_use[blk] = bits.bit()?;
                } else {
                    self.cpl_in_use[blk] = self.cpl_in_use[blk - 1];
                }
                num_cpl_blocks += self.cpl_in_use[blk] as usize;
            }
        } else {
            self.cpl_in_use = [false; 6];
        }
        // Exponent strategies.
        if ac3_exponent_strategy {
            for blk in 0..self.num_blocks {
                let start = if self.cpl_in_use[blk] { 0 } else { 1 };
                for ch in start..=self.fbw {
                    self.channels[ch].exp_strategy[blk] = bits.read(2)? as u8;
                }
            }
        } else {
            let start = if (self.channel_mode > 1) && num_cpl_blocks > 0 {
                0
            } else {
                1
            };
            for ch in start..=self.fbw {
                let code = bits.read(5)? as usize;
                for blk in 0..6 {
                    self.channels[ch].exp_strategy[blk] = EAC3_FRM_EXPSTR[code][blk];
                }
            }
        }
        if header.lfe_on {
            for blk in 0..self.num_blocks {
                self.channels[self.lfe_ch].exp_strategy[blk] = bits.bit()? as u8;
            }
        }
        if self.frame_type == 0 && (self.num_blocks == 6 || bits.bit()?) {
            bits.skip(5 * self.fbw)?;
        }
        if self.parse_aht_info {
            self.channels[CPL_CH].channel_uses_aht = false;
            let start = if num_cpl_blocks != 6 { 1 } else { 0 };
            for ch in start..=self.chans {
                let mut use_aht = true;
                for blk in 1..6 {
                    if self.channels[ch].exp_strategy[blk] != 0
                        || (ch == 0 && self.cpl_strategy_exists[blk])
                    {
                        use_aht = false;
                        break;
                    }
                }
                self.channels[ch].channel_uses_aht = use_aht && bits.bit()?;
            }
        } else {
            for ch in &mut self.channels {
                ch.channel_uses_aht = false;
            }
        }
        if self.snr_offset_strategy == 0 {
            let csnroffst = ((bits.read(6)? as i32) - 15) << 4;
            let snroffst = (csnroffst + bits.read(4)? as i32) << 2;
            for ch in 0..=self.chans {
                self.channels[ch].snr_offset = snroffst;
            }
        }
        if parse_transient {
            for _ in 1..=self.fbw {
                if bits.bit()? {
                    bits.skip(10)?;
                    bits.skip(8)?;
                }
            }
        }
        for ch in 1..=self.fbw {
            if parse_spx_atten && bits.bit()? {
                self.channels[ch].spx_atten_code = bits.read(5)? as i32;
            } else {
                self.channels[ch].spx_atten_code = -1;
            }
        }
        if self.num_blocks > 1 && bits.bit()? {
            let words = header.frame_size.saturating_sub(2).max(1);
            let nbits =
                (self.num_blocks - 1) * (4 + (usize::BITS - 1 - words.leading_zeros()) as usize);
            bits.skip(nbits)?;
        }
        for ch in 1..=self.fbw {
            self.channels[ch].first_spx_coords = true;
            self.channels[ch].first_cpl_coords = true;
        }
        self.first_cpl_leak = true;
        Ok(())
    }

    /// Mirror the reference decoder's `ac3_upmix_delay`, which it runs the
    /// first time a block mixes long and short transforms while `downmixed`
    /// is still set (it starts set, so this happens once per stream).
    fn upmix_delay(&mut self) {
        match self.channel_mode {
            0 | 2 => {
                self.channels[2].delay = self.channels[1].delay;
            }
            3 => {
                self.channels[3].delay = self.channels[2].delay;
                self.channels[2].delay = [0.0; MAX_COEFFS];
            }
            4 => {
                self.channels[3].delay = [0.0; MAX_COEFFS];
            }
            5 => {
                self.channels[4].delay = [0.0; MAX_COEFFS];
                self.channels[3].delay = self.channels[2].delay;
                self.channels[2].delay = [0.0; MAX_COEFFS];
            }
            6 => {
                self.channels[4].delay = [0.0; MAX_COEFFS];
                self.channels[3].delay = [0.0; MAX_COEFFS];
            }
            7 => {
                self.channels[5].delay = [0.0; MAX_COEFFS];
                self.channels[4].delay = [0.0; MAX_COEFFS];
                self.channels[3].delay = self.channels[2].delay;
                self.channels[2].delay = [0.0; MAX_COEFFS];
            }
            _ => {}
        }
    }

    fn decode_audio_block(&mut self, bits: &mut Bits, blk: usize) -> Result<()> {
        let mut bit_alloc_stages = [0u8; MAX_CHANNELS + 1];
        let mut different_transforms = false;
        if self.block_switch_syntax {
            for ch in 1..=self.fbw {
                self.channels[ch].block_switch = bits.bit()?;
                if ch > 1 && self.channels[ch].block_switch != self.channels[1].block_switch {
                    different_transforms = true;
                }
            }
        }
        if self.dither_flag_syntax {
            for ch in 1..=self.fbw {
                self.channels[ch].dither_flag = bits.bit()?;
            }
        }
        let mut i = if self.channel_mode == 0 { 1 } else { 0 };
        loop {
            if bits.bit()? {
                let range_bits = bits.read(8)? as usize;
                self.dynamic_range[i] = dynamic_range(range_bits);
            } else if blk == 0 {
                self.dynamic_range[i] = 1.0;
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        // Spectral extension (E-AC-3).
        if self.eac3 && (blk == 0 || bits.bit()?) {
            self.spx_in_use = bits.bit()?;
            if self.spx_in_use {
                self.spx_strategy(bits, blk)?;
            }
        }
        if !self.eac3 || !self.spx_in_use {
            self.spx_in_use = false;
            for ch in 1..=self.fbw {
                self.channels[ch].channel_uses_spx = false;
                self.channels[ch].first_spx_coords = true;
            }
        }
        if self.spx_in_use {
            self.spx_coordinates(bits)?;
        }
        // Coupling strategy.
        let strategy_present = if self.eac3 {
            self.cpl_strategy_exists[blk]
        } else {
            bits.bit()?
        };
        if strategy_present {
            self.coupling_strategy(bits, blk, &mut bit_alloc_stages)?;
        } else if !self.eac3 {
            if blk == 0 {
                return Err(Error::Invalid("ac3: coupling strategy missing".into()));
            }
            self.cpl_in_use[blk] = self.cpl_in_use[blk - 1];
        }
        let cpl_in_use = self.cpl_in_use[blk];
        if cpl_in_use {
            self.coupling_coordinates(bits, blk)?;
        }
        // Stereo rematrixing.
        if self.channel_mode == 2 {
            if (self.eac3 && blk == 0) || bits.bit()? {
                self.num_rematrix_bands = 4;
                if cpl_in_use && self.channels[CPL_CH].start_freq <= 61 {
                    self.num_rematrix_bands -=
                        1 + (self.channels[CPL_CH].start_freq == 37) as usize;
                } else if self.spx_in_use && self.spx_src_start_freq <= 61 {
                    self.num_rematrix_bands -= 1;
                }
                for bnd in 0..self.num_rematrix_bands {
                    self.rematrix_flags[bnd] = bits.bit()?;
                }
            } else if blk == 0 {
                self.num_rematrix_bands = 0;
            }
        }
        // Exponent strategies.
        let start_ch = if cpl_in_use { 0 } else { 1 };
        for ch in start_ch..=self.chans {
            if !self.eac3 {
                let nbits = if ch == self.lfe_ch { 1 } else { 2 };
                self.channels[ch].exp_strategy[blk] = bits.read(nbits)? as u8;
            }
            if self.channels[ch].exp_strategy[blk] != 0 {
                bit_alloc_stages[ch] = 3;
            }
        }
        // Channel bandwidth.
        for ch in 1..=self.fbw {
            self.channels[ch].start_freq = 0;
            if self.channels[ch].exp_strategy[blk] != 0 {
                let prev = self.channels[ch].end_freq;
                if self.channels[ch].channel_in_cpl {
                    self.channels[ch].end_freq = self.channels[CPL_CH].start_freq;
                } else if self.channels[ch].channel_uses_spx {
                    self.channels[ch].end_freq = self.spx_src_start_freq;
                } else {
                    let bandwidth_code = bits.read(6)? as usize;
                    if bandwidth_code > 60 {
                        return Err(Error::Invalid("ac3: bandwidth code".into()));
                    }
                    self.channels[ch].end_freq = bandwidth_code * 3 + 73;
                }
                let strategy = self.channels[ch].exp_strategy[blk];
                let group_size = 3usize << (strategy - 1);
                self.channels[ch].num_exp_groups =
                    (self.channels[ch].end_freq + group_size - 4) / group_size;
                if blk > 0 && self.channels[ch].end_freq != prev {
                    bit_alloc_stages = [3; MAX_CHANNELS + 1];
                }
            }
        }
        if cpl_in_use && self.channels[CPL_CH].exp_strategy[blk] != 0 {
            let strategy = self.channels[CPL_CH].exp_strategy[blk] as usize;
            self.channels[CPL_CH].num_exp_groups = (self.channels[CPL_CH].end_freq
                - self.channels[CPL_CH].start_freq)
                / (3 << (strategy - 1));
        }
        // Exponents.
        for ch in start_ch..=self.chans {
            if self.channels[ch].exp_strategy[blk] != 0 {
                let first = bits.read(4)? as i32;
                self.channels[ch].exp[0] = (if ch == CPL_CH { first << 1 } else { first }) as i8;
                let strategy = self.channels[ch].exp_strategy[blk];
                let ngrps = self.channels[ch].num_exp_groups;
                let start = self.channels[ch].start_freq + usize::from(ch != CPL_CH);
                let abs = self.channels[ch].exp[0];
                decode_exponents(
                    bits,
                    strategy,
                    ngrps,
                    abs,
                    &mut self.channels[ch].exp,
                    start,
                )?;
                if ch != CPL_CH && ch != self.lfe_ch {
                    bits.skip(2)?;
                }
            }
        }
        // Bit allocation information.
        if self.bit_allocation_syntax {
            if bits.bit()? {
                self.params.slow_decay =
                    (SLOW_DECAY[bits.read(2)? as usize] as i32) >> self.params.sr_shift;
                self.params.fast_decay =
                    (FAST_DECAY[bits.read(2)? as usize] as i32) >> self.params.sr_shift;
                self.params.slow_gain = SLOW_GAIN[bits.read(2)? as usize];
                self.params.db_per_bit = DB_PER_BIT[bits.read(2)? as usize];
                self.params.floor = FLOOR[bits.read(3)? as usize];
                for stage in bit_alloc_stages
                    .iter_mut()
                    .take(self.chans + 1)
                    .skip(start_ch)
                {
                    *stage = (*stage).max(2);
                }
            } else if blk == 0 {
                return Err(Error::Invalid("ac3: bit allocation missing".into()));
            }
        }
        // SNR offsets / fast gains.
        if !self.eac3 || blk == 0 {
            if self.snr_offset_strategy != 0 && bits.bit()? {
                let csnr = ((bits.read(6)? as i32) - 15) << 4;
                let mut snr = 0i32;
                let first_ch = start_ch;
                for ch in first_ch..=self.chans {
                    if ch == first_ch || self.snr_offset_strategy == 2 {
                        snr = (csnr + bits.read(4)? as i32) << 2;
                    }
                    if blk != 0 && self.channels[ch].snr_offset != snr {
                        bit_alloc_stages[ch] = bit_alloc_stages[ch].max(1);
                    }
                    self.channels[ch].snr_offset = snr;
                    if !self.eac3 {
                        let prev = self.channels[ch].fast_gain;
                        self.channels[ch].fast_gain = FAST_GAIN[bits.read(3)? as usize];
                        if blk != 0 && prev != self.channels[ch].fast_gain {
                            bit_alloc_stages[ch] = bit_alloc_stages[ch].max(2);
                        }
                    }
                }
            } else if !self.eac3 && blk == 0 {
                return Err(Error::Invalid("ac3: snr offset missing".into()));
            }
        }
        if self.fast_gain_syntax && bits.bit()? {
            for ch in start_ch..=self.chans {
                let prev = self.channels[ch].fast_gain;
                self.channels[ch].fast_gain = FAST_GAIN[bits.read(3)? as usize];
                if blk != 0 && prev != self.channels[ch].fast_gain {
                    bit_alloc_stages[ch] = bit_alloc_stages[ch].max(2);
                }
            }
        } else if self.eac3 && blk == 0 {
            for ch in start_ch..=self.chans {
                self.channels[ch].fast_gain = FAST_GAIN[4];
            }
        }
        if self.frame_type == 0 && bits.bit()? {
            bits.skip(10)?;
        }
        if cpl_in_use {
            if self.first_cpl_leak || bits.bit()? {
                let fl = bits.read(3)? as i32;
                let sl = bits.read(3)? as i32;
                if blk != 0 && (fl != self.params.cpl_fast_leak || sl != self.params.cpl_slow_leak)
                {
                    bit_alloc_stages[CPL_CH] = bit_alloc_stages[CPL_CH].max(2);
                }
                self.params.cpl_fast_leak = fl;
                self.params.cpl_slow_leak = sl;
            } else if !self.eac3 && blk == 0 {
                return Err(Error::Invalid("ac3: coupling leak missing".into()));
            }
            self.first_cpl_leak = false;
        }
        // Delta bit allocation.
        if self.dba_syntax && bits.bit()? {
            for ch in start_ch..=self.fbw {
                self.channels[ch].dba_mode = bits.read(2)? as u8;
                if self.channels[ch].dba_mode == 3 {
                    return Err(Error::Invalid("ac3: reserved dba mode".into()));
                }
                bit_alloc_stages[ch] = bit_alloc_stages[ch].max(2);
            }
            for ch in start_ch..=self.fbw {
                if self.channels[ch].dba_mode == 1 {
                    let n = bits.read(3)? as usize + 1;
                    self.channels[ch].dba_nsegs = n;
                    for seg in 0..n {
                        self.channels[ch].dba_offsets[seg] = bits.read(5)? as u8;
                        self.channels[ch].dba_lengths[seg] = bits.read(4)? as u8;
                        self.channels[ch].dba_values[seg] = bits.read(3)? as u8;
                    }
                    bit_alloc_stages[ch] = bit_alloc_stages[ch].max(2);
                }
            }
        } else if blk == 0 {
            for ch in 0..=self.chans {
                self.channels[ch].dba_mode = 2;
            }
        }
        // Bit allocation.
        for ch in start_ch..=self.chans {
            if bit_alloc_stages[ch] > 2 {
                let exp = self.channels[ch].exp;
                let start = self.channels[ch].start_freq;
                let end = self.channels[ch].end_freq;
                let mut psd = self.channels[ch].psd;
                let mut band_psd = self.channels[ch].band_psd;
                calc_psd(&exp, start, end, &mut psd, &mut band_psd);
                self.channels[ch].psd = psd;
                self.channels[ch].band_psd = band_psd;
            }
            if bit_alloc_stages[ch] > 1 {
                self.calc_mask(ch)?;
            }
            if bit_alloc_stages[ch] > 0 {
                let mask = self.channels[ch].mask;
                let psd = self.channels[ch].psd;
                let start = self.channels[ch].start_freq;
                let end = self.channels[ch].end_freq;
                let snr = self.channels[ch].snr_offset;
                let mut bap = self.channels[ch].bap;
                calc_bap(
                    &mask,
                    &psd,
                    start,
                    end,
                    snr,
                    self.params.floor,
                    if self.channels[ch].channel_uses_aht {
                        &EAC3_HEBAP
                    } else {
                        &BAP
                    },
                    &mut bap,
                );
                self.channels[ch].bap = bap;
            }
        }
        if self.skip_syntax && bits.bit()? {
            let skip = bits.read(9)? as usize;
            bits.skip(8 * skip)?;
        }
        self.decode_transform_coeffs(bits, blk)?;
        if self.channel_mode == 2 {
            self.do_rematrixing();
        }
        // Scale coefficients and apply spectral extension.
        for ch in 1..=self.chans {
            let audio_channel = if self.channel_mode == 0 && ch <= 2 {
                2 - ch
            } else {
                0
            };
            let gain = self.dynamic_range[audio_channel] / 4_194_304.0;
            for bin in 0..MAX_COEFFS {
                self.channels[ch].transform[bin] = self.channels[ch].coeffs[bin] as f32 * gain;
            }
        }
        if self.spx_in_use {
            self.apply_spectral_extension();
        }
        self.different_transforms = different_transforms;
        Ok(())
    }

    fn calc_mask(&mut self, ch: usize) -> Result<()> {
        let c = &mut self.channels[ch];
        if c.end_freq == 0 {
            return Ok(());
        }
        let is_lfe = ch == self.lfe_ch;
        let start = c.start_freq;
        let end = c.end_freq;
        let mut excite = [0i16; 50];
        let band_start = bin_to_band(start);
        let band_end = bin_to_band(end - 1) + 1;
        let mut begin;
        let mut fastleak;
        let mut slowleak;
        if band_start == 0 {
            let mut lowcomp = 0i32;
            lowcomp = calc_lowcomp1(lowcomp, c.band_psd[0] as i32, c.band_psd[1] as i32, 384);
            excite[0] = (c.band_psd[0] as i32 - c.fast_gain - lowcomp) as i16;
            lowcomp = calc_lowcomp1(lowcomp, c.band_psd[1] as i32, c.band_psd[2] as i32, 384);
            excite[1] = (c.band_psd[1] as i32 - c.fast_gain - lowcomp) as i16;
            begin = 7;
            fastleak = 0;
            slowleak = 0;
            for band in 2..7 {
                if !(is_lfe && band == 6) {
                    lowcomp = calc_lowcomp1(
                        lowcomp,
                        c.band_psd[band] as i32,
                        c.band_psd[band + 1] as i32,
                        384,
                    );
                }
                fastleak = c.band_psd[band] as i32 - c.fast_gain;
                slowleak = c.band_psd[band] as i32 - self.params.slow_gain;
                excite[band] = (fastleak - lowcomp) as i16;
                if !(is_lfe && band == 6) && c.band_psd[band] <= c.band_psd[band + 1] {
                    begin = band + 1;
                    break;
                }
            }
            let end1 = band_end.min(22);
            for band in begin..end1 {
                if !(is_lfe && band == 6) {
                    lowcomp = calc_lowcomp(
                        lowcomp,
                        c.band_psd[band] as i32,
                        c.band_psd[band + 1] as i32,
                        band,
                    );
                }
                fastleak =
                    (fastleak - self.params.fast_decay).max(c.band_psd[band] as i32 - c.fast_gain);
                slowleak = (slowleak - self.params.slow_decay)
                    .max(c.band_psd[band] as i32 - self.params.slow_gain);
                excite[band] = (fastleak - lowcomp).max(slowleak) as i16;
            }
            begin = 22;
        } else {
            begin = band_start;
            fastleak = (self.params.cpl_fast_leak << 8) + 768;
            slowleak = (self.params.cpl_slow_leak << 8) + 768;
        }
        for band in begin..band_end {
            fastleak =
                (fastleak - self.params.fast_decay).max(c.band_psd[band] as i32 - c.fast_gain);
            slowleak = (slowleak - self.params.slow_decay)
                .max(c.band_psd[band] as i32 - self.params.slow_gain);
            excite[band] = fastleak.max(slowleak) as i16;
        }
        for band in band_start..band_end {
            let tmp = self.params.db_per_bit - c.band_psd[band] as i32;
            let mut e = excite[band] as i32;
            if tmp > 0 {
                e += tmp >> 2;
            }
            let threshold =
                HEARING_THRESHOLD[band >> self.params.sr_shift][self.params.sr_code.min(2)] as i32;
            c.mask[band] = e.max(threshold) as i16;
        }
        if c.dba_mode == 0 || c.dba_mode == 1 {
            if c.dba_nsegs > 8 {
                return Err(Error::Invalid("ac3: too many dba segments".into()));
            }
            let mut band = band_start;
            for seg in 0..c.dba_nsegs {
                band += c.dba_offsets[seg] as usize;
                if band >= 50 || c.dba_lengths[seg] as usize > 50 - band {
                    return Err(Error::Invalid("ac3: dba range".into()));
                }
                let value = c.dba_values[seg] as i32;
                let delta = if value >= 4 {
                    (value - 3) * 128
                } else {
                    (value - 4) * 128
                };
                for _ in 0..c.dba_lengths[seg] {
                    c.mask[band] = (c.mask[band] as i32 + delta) as i16;
                    band += 1;
                }
            }
        }
        Ok(())
    }

    fn coupling_strategy(
        &mut self,
        bits: &mut Bits,
        blk: usize,
        bit_alloc_stages: &mut [u8; MAX_CHANNELS + 1],
    ) -> Result<()> {
        *bit_alloc_stages = [3; MAX_CHANNELS + 1];
        if !self.eac3 {
            self.cpl_in_use[blk] = bits.bit()?;
        }
        if self.cpl_in_use[blk] {
            if self.channel_mode < 2 {
                return Err(Error::Invalid("ac3: coupling in mono".into()));
            }
            if self.eac3 && bits.bit()? {
                return Err(Error::Unsupported("eac3: enhanced coupling".into()));
            }
            if self.eac3 && self.channel_mode == 2 {
                self.channels[1].channel_in_cpl = true;
                self.channels[2].channel_in_cpl = true;
            } else {
                for ch in 1..=self.fbw {
                    self.channels[ch].channel_in_cpl = bits.bit()?;
                }
            }
            if self.channel_mode == 2 {
                self.phase_flags_in_use = bits.bit()?;
            }
            let cpl_start = bits.read(4)? as usize;
            let cpl_end = if self.spx_in_use {
                (self.spx_src_start_freq - 37) / 12
            } else {
                bits.read(4)? as usize + 3
            };
            if cpl_start >= cpl_end {
                return Err(Error::Invalid("ac3: coupling range".into()));
            }
            self.channels[CPL_CH].start_freq = cpl_start * 12 + 37;
            self.channels[CPL_CH].end_freq = cpl_end * 12 + 37;
            let mut cpl_struct = self.cpl_band_struct;
            let mut cpl_sizes = self.cpl_band_sizes;
            let mut cpl_bands = self.num_cpl_bands;
            Self::decode_band_structure(
                self.eac3,
                bits,
                blk,
                cpl_start,
                cpl_end,
                &EAC3_DEFAULT_CPL_BAND_STRUCT,
                false,
                &mut cpl_struct,
                &mut cpl_sizes,
                &mut cpl_bands,
            )?;
            self.cpl_band_struct = cpl_struct;
            self.cpl_band_sizes = cpl_sizes;
            self.num_cpl_bands = cpl_bands;
        } else {
            for ch in 1..=self.fbw {
                self.channels[ch].channel_in_cpl = false;
                self.channels[ch].first_cpl_coords = true;
            }
            self.first_cpl_leak = self.eac3;
            self.phase_flags_in_use = false;
        }
        Ok(())
    }

    fn coupling_coordinates(&mut self, bits: &mut Bits, blk: usize) -> Result<()> {
        let mut coords_exist = false;
        for ch in 1..=self.fbw {
            if self.channels[ch].channel_in_cpl {
                if (self.eac3 && self.channels[ch].first_cpl_coords) || bits.bit()? {
                    self.channels[ch].first_cpl_coords = false;
                    coords_exist = true;
                    let master = 3 * bits.read(2)? as i32;
                    for bnd in 0..self.num_cpl_bands {
                        let exp = bits.read(4)? as i32;
                        let mant = bits.read(4)? as i32;
                        let value = if exp == 15 {
                            mant << 22
                        } else {
                            (mant + 16) << 21
                        };
                        self.channels[ch].cpl_coords[bnd] =
                            value >> ((exp + master) as u32).min(31);
                    }
                } else if blk == 0 {
                    return Err(Error::Invalid("ac3: coupling coords missing".into()));
                }
            } else {
                self.channels[ch].first_cpl_coords = true;
            }
        }
        if self.channel_mode == 2 && coords_exist {
            for bnd in 0..self.num_cpl_bands {
                self.phase_flags[bnd] = self.phase_flags_in_use && bits.bit()?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_band_structure(
        eac3: bool,
        bits: &mut Bits,
        blk: usize,
        start_subband: usize,
        end_subband: usize,
        default: &[u8],
        ecpl: bool,
        band_struct: &mut [u8],
        band_sizes: &mut [usize],
        num_bands: &mut usize,
    ) -> Result<()> {
        let n_subbands = end_subband - start_subband;
        if blk == 0 {
            for (i, value) in default
                .iter()
                .enumerate()
                .take(band_struct.len().min(default.len()))
            {
                band_struct[i] = *value;
            }
        }
        if !eac3 || bits.bit()? {
            for i in 0..n_subbands.saturating_sub(1) {
                band_struct[start_subband + 1 + i] = bits.bit()? as u8;
            }
        }
        let mut n = n_subbands;
        let mut sizes = [0usize; 22];
        sizes[0] = if ecpl { 6 } else { 12 };
        let mut bnd = 0;
        for sub in 1..n_subbands {
            let size = if ecpl && sub < 4 { 6 } else { 12 };
            if band_struct[start_subband + sub] != 0 {
                n -= 1;
                sizes[bnd] += size;
            } else {
                bnd += 1;
                sizes[bnd] = size;
            }
        }
        *num_bands = n;
        band_sizes[..n].copy_from_slice(&sizes[..n]);
        Ok(())
    }

    fn spx_strategy(&mut self, bits: &mut Bits, blk: usize) -> Result<()> {
        if self.channel_mode == 1 {
            self.channels[1].channel_uses_spx = true;
        } else {
            let mut uses = bits.read(self.fbw as u32)?;
            for ch in (1..=self.fbw).rev() {
                self.channels[ch].channel_uses_spx = uses & 1 != 0;
                uses >>= 1;
            }
        }
        let dst_start = bits.read(2)? as usize;
        let mut start_sub = bits.read(3)? as usize + 2;
        if start_sub > 7 {
            start_sub += start_sub - 7;
        }
        let mut end_sub = bits.read(3)? as usize + 5;
        if end_sub > 7 {
            end_sub += end_sub - 7;
        }
        let dst_start_freq = dst_start * 12 + 25;
        let src_start_freq = start_sub * 12 + 25;
        let dst_end_freq = end_sub * 12 + 25;
        if start_sub >= end_sub || dst_start_freq >= src_start_freq {
            return Err(Error::Invalid("eac3: spx range".into()));
        }
        self.spx_dst_start_freq = dst_start_freq;
        self.spx_src_start_freq = src_start_freq;
        self.spx_dst_end_freq = dst_end_freq;
        let mut spx_struct = self.spx_band_struct;
        let mut spx_sizes = self.spx_band_sizes;
        let mut spx_bands = self.num_spx_bands;
        Self::decode_band_structure(
            self.eac3,
            bits,
            blk,
            start_sub,
            end_sub,
            &EAC3_DEFAULT_SPX_BAND_STRUCT,
            false,
            &mut spx_struct,
            &mut spx_sizes,
            &mut spx_bands,
        )?;
        self.spx_band_struct = spx_struct;
        self.spx_band_sizes = spx_sizes;
        self.num_spx_bands = spx_bands;
        Ok(())
    }

    fn spx_coordinates(&mut self, bits: &mut Bits) -> Result<()> {
        for ch in 1..=self.fbw {
            if self.channels[ch].channel_uses_spx {
                if self.channels[ch].first_spx_coords || bits.bit()? {
                    self.channels[ch].first_spx_coords = false;
                    let spx_blend = bits.read(5)? as f32 * (1.0 / 32.0);
                    let master = 3 * bits.read(2)? as i32;
                    let mut bin = self.spx_src_start_freq;
                    for bnd in 0..self.num_spx_bands {
                        let bandsize = self.spx_band_sizes[bnd];
                        let nratio = (((bin + (bandsize >> 1)) as f32)
                            / self.spx_dst_end_freq as f32
                            - spx_blend)
                            .clamp(0.0, 1.0);
                        let nblend = (3.0 * nratio).sqrt();
                        let sblend = (1.0 - nratio).sqrt();
                        bin += bandsize;
                        let mut exp = bits.read(4)? as i32;
                        let mut mant = bits.read(2)? as i32;
                        if exp == 15 {
                            mant <<= 1;
                        } else {
                            mant += 4;
                        }
                        exp += master;
                        mant <<= (25 - exp).clamp(0, 31);
                        let coord = mant as f32 * (1.0 / (1 << 23) as f32);
                        self.channels[ch].spx_noise_blend[bnd] = nblend * coord;
                        self.channels[ch].spx_signal_blend[bnd] = sblend * coord;
                    }
                }
            } else {
                self.channels[ch].first_spx_coords = true;
            }
        }
        Ok(())
    }

    fn decode_transform_coeffs(&mut self, bits: &mut Bits, blk: usize) -> Result<()> {
        let mut groups = MantGroups::new();
        let mut got_cpl = false;
        for ch in 1..=self.chans {
            self.decode_transform_coeffs_ch(bits, blk, ch, &mut groups)?;
            let end = if self.channels[ch].channel_in_cpl {
                if !got_cpl {
                    self.decode_transform_coeffs_ch(bits, blk, CPL_CH, &mut groups)?;
                    self.calc_transform_coeffs_cpl();
                    got_cpl = true;
                }
                self.channels[CPL_CH].end_freq
            } else {
                self.channels[ch].end_freq
            };
            for bin in end..MAX_COEFFS {
                self.channels[ch].coeffs[bin] = 0;
            }
        }
        // Zero dithered coefficients for coupled channels that disabled dither.
        for ch in 1..=self.fbw {
            if !self.channels[ch].dither_flag && self.channels[ch].channel_in_cpl {
                for bin in self.channels[CPL_CH].start_freq..self.channels[CPL_CH].end_freq {
                    if self.channels[CPL_CH].bap[bin] == 0 {
                        self.channels[ch].coeffs[bin] = 0;
                    }
                }
            }
        }
        Ok(())
    }

    fn decode_transform_coeffs_ch(
        &mut self,
        bits: &mut Bits,
        blk: usize,
        ch: usize,
        groups: &mut MantGroups,
    ) -> Result<()> {
        if self.channels[ch].channel_uses_aht {
            if blk == 0 {
                self.decode_aht_ch(bits, ch)?;
            }
            for bin in self.channels[ch].start_freq..self.channels[ch].end_freq {
                let exp = self.channels[ch].exp[bin] as i32;
                self.channels[ch].coeffs[bin] = self.channels[ch].pre_mantissa[bin][blk] >> exp;
            }
            return Ok(());
        }
        let start = self.channels[ch].start_freq;
        let end = self.channels[ch].end_freq;
        let dither = ch == CPL_CH || self.channels[ch].dither_flag;
        for freq in start..end {
            let bap = self.channels[ch].bap[freq];
            let mantissa = match bap {
                0 => {
                    if dither {
                        let v = self.lfg.get() >> 8;
                        (v.wrapping_mul(181) >> 8) as i32 - 5_931_008
                    } else {
                        0
                    }
                }
                1 => {
                    if groups.b1_len > 0 {
                        groups.b1_len -= 1;
                        groups.b1[groups.b1_len]
                    } else {
                        let code = bits.read(5)? as usize;
                        groups.b1[1] = self.mant.bap1[code][1];
                        groups.b1[0] = self.mant.bap1[code][2];
                        groups.b1_len = 2;
                        self.mant.bap1[code][0]
                    }
                }
                2 => {
                    if groups.b2_len > 0 {
                        groups.b2_len -= 1;
                        groups.b2[groups.b2_len]
                    } else {
                        let code = bits.read(7)? as usize;
                        groups.b2[1] = self.mant.bap2[code][1];
                        groups.b2[0] = self.mant.bap2[code][2];
                        groups.b2_len = 2;
                        self.mant.bap2[code][0]
                    }
                }
                3 => self.mant.bap3[bits.read(3)? as usize],
                4 => {
                    if groups.b4_len > 0 {
                        groups.b4_len = 0;
                        groups.b4
                    } else {
                        let code = bits.read(7)? as usize;
                        groups.b4 = self.mant.bap4[code][1];
                        groups.b4_len = 1;
                        self.mant.bap4[code][0]
                    }
                }
                5 => self.mant.bap5[bits.read(4)? as usize],
                _ => {
                    let mut bap = bap;
                    if bap > 15 {
                        bap = 15;
                    }
                    let qbits = QUANTIZATION[bap as usize] as u32;
                    bits.read_signed(qbits)? << (24 - qbits)
                }
            };
            let exp = self.channels[ch].exp[freq] as u32;
            self.channels[ch].coeffs[freq] = mantissa >> exp.min(31);
        }
        Ok(())
    }

    fn calc_transform_coeffs_cpl(&mut self) {
        let start = self.channels[CPL_CH].start_freq;
        let mut bin = start;
        for band in 0..self.num_cpl_bands {
            let band_start = bin;
            let band_end = bin + self.cpl_band_sizes[band];
            for ch in 1..=self.fbw {
                if self.channels[ch].channel_in_cpl {
                    let coord = self.channels[ch].cpl_coords[band].wrapping_shl(5);
                    for b in band_start..band_end {
                        let value = self.channels[CPL_CH].coeffs[b].wrapping_mul(16);
                        self.channels[ch].coeffs[b] = ((value as i64 * coord as i64) >> 32) as i32;
                    }
                    if ch == 2 && self.phase_flags[band] {
                        for b in band_start..band_end {
                            self.channels[2].coeffs[b] = -self.channels[2].coeffs[b];
                        }
                    }
                }
            }
            bin = band_end;
        }
    }

    fn apply_spectral_extension(&mut self) {
        let mut copy_sizes = [0usize; MAX_SPX_BANDS + 2];
        let mut wrapflag = [false; MAX_SPX_BANDS];
        wrapflag[0] = true;
        let mut num_copy_sections = 0usize;
        let mut bin = self.spx_dst_start_freq;
        for bnd in 0..self.num_spx_bands {
            let bandsize = self.spx_band_sizes[bnd];
            if bin + bandsize > self.spx_src_start_freq {
                copy_sizes[num_copy_sections] = bin - self.spx_dst_start_freq;
                num_copy_sections += 1;
                bin = self.spx_dst_start_freq;
                wrapflag[bnd] = true;
            }
            let mut i = 0;
            while i < bandsize {
                if bin == self.spx_src_start_freq {
                    copy_sizes[num_copy_sections] = bin - self.spx_dst_start_freq;
                    num_copy_sections += 1;
                    bin = self.spx_dst_start_freq;
                }
                let copysize = (bandsize - i).min(self.spx_src_start_freq - bin);
                bin += copysize;
                i += copysize;
            }
        }
        copy_sizes[num_copy_sections] = bin - self.spx_dst_start_freq;
        num_copy_sections += 1;
        for ch in 1..=self.fbw {
            if !self.channels[ch].channel_uses_spx {
                continue;
            }
            let mut bin = self.spx_src_start_freq;
            for i in 0..num_copy_sections {
                let size = copy_sizes[i];
                let src = self.spx_dst_start_freq;
                for j in 0..size {
                    self.channels[ch].transform[bin + j] = self.channels[ch].transform[src + j];
                }
                bin += size;
            }
            let mut rms = [0.0f32; MAX_SPX_BANDS];
            let mut bin = self.spx_src_start_freq;
            for bnd in 0..self.num_spx_bands {
                let mut acc = 0.0f32;
                for _ in 0..self.spx_band_sizes[bnd] {
                    let c = self.channels[ch].transform[bin];
                    acc += c * c;
                    bin += 1;
                }
                rms[bnd] = (acc / self.spx_band_sizes[bnd] as f32).sqrt();
            }
            if self.channels[ch].spx_atten_code >= 0 {
                let table = spx_atten(self.channels[ch].spx_atten_code as usize);
                let mut bin = self.spx_src_start_freq - 2;
                for bnd in 0..self.num_spx_bands {
                    if wrapflag[bnd] {
                        let coeffs = &mut self.channels[ch].transform;
                        coeffs[bin] *= table[0];
                        coeffs[bin + 1] *= table[1];
                        coeffs[bin + 2] *= table[2];
                        coeffs[bin + 3] *= table[1];
                        coeffs[bin + 4] *= table[0];
                    }
                    bin += self.spx_band_sizes[bnd];
                }
            }
            let mut bin = self.spx_src_start_freq;
            for bnd in 0..self.num_spx_bands {
                let nscale = self.channels[ch].spx_noise_blend[bnd] * rms[bnd] / i32::MIN as f32;
                let sscale = self.channels[ch].spx_signal_blend[bnd];
                for _ in 0..self.spx_band_sizes[bnd] {
                    let noise = nscale * self.lfg.get() as i32 as f32;
                    self.channels[ch].transform[bin] =
                        self.channels[ch].transform[bin] * sscale + noise;
                    bin += 1;
                }
            }
        }
    }

    fn decode_aht_ch(&mut self, bits: &mut Bits, ch: usize) -> Result<()> {
        let gaq_mode = bits.read(2)? as usize;
        let end_bap = if gaq_mode < 2 { 12 } else { 17 };
        let mut gaq_gain = [0i32; MAX_COEFFS];
        let mut gs = 0;
        if gaq_mode == 1 || gaq_mode == 2 {
            for bin in self.channels[ch].start_freq..self.channels[ch].end_freq {
                let bap = self.channels[ch].bap[bin];
                if bap > 7 && (bap as usize) < end_bap {
                    gaq_gain[gs] = (bits.bit()? as i32) << (gaq_mode - 1);
                    gs += 1;
                }
            }
        } else if gaq_mode == 3 {
            let mut gc = 2;
            for bin in self.channels[ch].start_freq..self.channels[ch].end_freq {
                let bap = self.channels[ch].bap[bin];
                if bap > 7 && (bap as usize) < 17 {
                    if gc == 2 {
                        let group = bits.read(5)? as usize;
                        let group = group.min(26);
                        gaq_gain[gs] = ungroup5(group)[0] as i32;
                        gaq_gain[gs + 1] = ungroup5(group)[1] as i32;
                        gaq_gain[gs + 2] = ungroup5(group)[2] as i32;
                        gs += 3;
                        gc = 0;
                    } else {
                        gc += 1;
                    }
                }
            }
        }
        gs = 0;
        for bin in self.channels[ch].start_freq..self.channels[ch].end_freq {
            let hebap = self.channels[ch].bap[bin];
            let bits_needed = EAC3_BITS_VS_HEBAP[hebap as usize] as u32;
            if hebap == 0 {
                for blk in 0..6 {
                    self.channels[ch].pre_mantissa[bin][blk] =
                        (self.lfg.get() & 0x7f_ffff) as i32 - 0x40_0000;
                }
            } else if hebap < 8 {
                let v = bits.read(bits_needed)? as usize;
                let table = &crate::eac3_tables::VQ[hebap as usize - 1];
                for blk in 0..6 {
                    self.channels[ch].pre_mantissa[bin][blk] = table[v][blk] as i32 * (1 << 8);
                }
            } else {
                let log_gain = if gaq_mode != 0 && (hebap as usize) < end_bap {
                    let g = gaq_gain[gs];
                    gs += 1;
                    g
                } else {
                    0
                };
                let gbits = bits_needed as i32 - log_gain;
                for blk in 0..6 {
                    let mut mant = bits.read_signed(gbits as u32)?;
                    if log_gain != 0 && mant == -(1 << (gbits - 1)) {
                        let mbits = bits_needed as i32 - (2 - log_gain);
                        mant = bits.read_signed(mbits as u32)?;
                        mant = ((mant as u32) << (23 - (mbits - 1))) as i32;
                        let b = if mant >= 0 {
                            1 << (23 - log_gain)
                        } else {
                            EAC3_GAQ_REMAP_2_4_B[hebap as usize - 8][log_gain as usize - 1] as i32
                                * (1 << 8)
                        };
                        mant += ((EAC3_GAQ_REMAP_2_4_A[hebap as usize - 8][log_gain as usize - 1]
                            as i64
                            * mant as i64)
                            >> 15) as i32
                            + b;
                    } else {
                        mant *= 1 << (24 - bits_needed as i32);
                        if log_gain == 0 {
                            mant += ((EAC3_GAQ_REMAP_1[hebap as usize - 8] as i64 * mant as i64)
                                >> 15) as i32;
                        }
                    }
                    self.channels[ch].pre_mantissa[bin][blk] = mant;
                }
            }
            idct6(&mut self.channels[ch].pre_mantissa[bin]);
        }
        Ok(())
    }
}

pub struct AudioFrameParts {
    pub layout: u64,
    pub channels: Vec<Vec<f32>>,
    pub num_blocks: usize,
    pub sample_rate: u32,
    /// Output slot -> coded channel index.
    pub order: Vec<usize>,
    pub channel_mode: u8,
    pub lfe_on: bool,
    pub channel_map: u16,
}

/// AC-3 channel layout mask per audio coding mode, in FFmpeg's AVChannel
/// order (ATSC A/52 Table 5.8).
const AC3_LAYOUT: [u64; 8] = [0x3, 0x4, 0x3, 0x7, 0x103, 0x107, 0x603, 0x607];

/// `ff_eac3_custom_channel_map_locations`: for each E-AC-3 dependent
/// substream channel-map bit, whether it names one channel and the AVChannel
/// mask it contributes.
const CUSTOM_CHANNEL_MAP: [(bool, u64); 16] = [
    (true, 1 << 0),                       // front left
    (true, 1 << 2),                       // front centre
    (true, 1 << 1),                       // front right
    (true, 1 << 9),                       // side left
    (true, 1 << 10),                      // side right
    (false, (1 << 6) | (1 << 7)),         // front left/right of centre
    (false, (1 << 4) | (1 << 5)),         // back left/right
    (false, 1 << 8),                      // back centre
    (false, 1 << 11),                     // top centre
    (false, (1u64 << 33) | (1u64 << 34)), // surround direct left/right
    (false, (1u64 << 31) | (1u64 << 32)), // wide left/right
    (false, (1 << 12) | (1 << 14)),       // top front left/right
    (false, 1 << 13),                     // top front centre
    (false, (1 << 15) | (1 << 17)),       // top back left/right
    (false, 1u64 << 35),                  // low frequency 2
    (true, 1 << 3),                       // low frequency
];

fn scale_pts(base: i64, consumed: i64, time_base: rpv_core::Rational, sample_rate: u32) -> i64 {
    if sample_rate == 0 || time_base.num <= 0 || time_base.den <= 0 {
        return base;
    }
    let denom = i128::from(sample_rate) * i128::from(time_base.num);
    let delta = (i128::from(consumed) * i128::from(time_base.den)) / denom;
    let delta = delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    base.saturating_add(delta)
}

/// Merge a dependent E-AC-3 substream into its independent frame using the
/// custom channel map, exactly like the reference decoder builds
/// `extended_channel_map`.
fn merge_dependent(ind: AudioFrameParts, dep: AudioFrameParts) -> AudioFrameParts {
    let ind_layout =
        AC3_LAYOUT[ind.channel_mode as usize & 7] | if ind.lfe_on { 1 << 3 } else { 0 };
    let mut layout = ind_layout;
    for (i, &(_, mask)) in CUSTOM_CHANNEL_MAP.iter().enumerate() {
        if dep.channel_map & (1 << (15 - i)) != 0 {
            layout |= mask;
        }
    }
    let count = layout.count_ones() as usize;
    let samples = ind.num_blocks * 256;
    let mut buffers: Vec<Vec<f32>> = (0..count).map(|_| vec![0.0; samples]).collect();
    let mut ind_slot = 0usize;
    for bit in 0..64u32 {
        let channel = 1u64 << bit;
        if ind_layout & channel == 0 {
            continue;
        }
        if let Some(&coded) = ind.order.get(ind_slot)
            && let Some(src) = ind.channels.get(coded)
        {
            let index = (layout & (channel - 1)).count_ones() as usize;
            if index < count {
                let n = samples.min(src.len());
                buffers[index][..n].copy_from_slice(&src[..n]);
            }
        }
        ind_slot += 1;
    }
    let mut extend = 0usize;
    'map: for (i, &(single, mask)) in CUSTOM_CHANNEL_MAP.iter().enumerate() {
        if dep.channel_map & (1 << (15 - i)) == 0 {
            continue;
        }
        if single {
            let index = (layout & (mask - 1)).count_ones() as usize;
            let Some(src) = dep.channels.get(extend) else {
                break;
            };
            if index < count {
                let n = samples.min(src.len());
                buffers[index][..n].copy_from_slice(&src[..n]);
            }
            extend += 1;
        } else {
            for bit in 0..64u32 {
                let channel = 1u64 << bit;
                if mask & channel == 0 {
                    continue;
                }
                let index = (layout & (channel - 1)).count_ones() as usize;
                let Some(src) = dep.channels.get(extend) else {
                    break 'map;
                };
                if index < count {
                    let n = samples.min(src.len());
                    buffers[index][..n].copy_from_slice(&src[..n]);
                }
                extend += 1;
            }
        }
    }
    AudioFrameParts {
        layout,
        order: (0..count).collect(),
        channels: buffers,
        num_blocks: ind.num_blocks,
        sample_rate: ind.sample_rate,
        channel_mode: ind.channel_mode,
        lfe_on: ind.lfe_on,
        channel_map: ind.channel_map,
    }
}

#[derive(Clone, Debug)]
pub struct Header {
    pub eac3: bool,
    pub frame_size: usize,
    pub sample_rate: u32,
    pub sr_code: u8,
    pub sr_shift: u8,
    pub bitstream_id: u8,
    pub bitstream_mode: u8,
    pub channel_mode: u8,
    pub lfe_on: bool,
    pub channels: usize,
    pub num_blocks: usize,
    pub frame_type: u8,
    pub substreamid: u8,
    pub channel_map: u16,
    pub frame_size_code: u8,
    pub header_bits: usize,
}

impl Header {
    fn dummy() -> Self {
        Self {
            eac3: false,
            frame_size: 0,
            sample_rate: 48000,
            sr_code: 0,
            sr_shift: 0,
            bitstream_id: 8,
            bitstream_mode: 0,
            channel_mode: 2,
            lfe_on: false,
            channels: 2,
            num_blocks: 6,
            frame_type: 0,
            substreamid: 0,
            channel_map: 0,
            frame_size_code: 0,
            header_bits: 56,
        }
    }
}

pub fn find_sync(data: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i + 1 < data.len() {
        if data[i] == 0x0b && data[i + 1] == 0x77 {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub fn parse_header(data: &[u8]) -> Result<Header> {
    if data.len() < 7 {
        return Err(Error::Eof);
    }
    let mut bits = Bits::new(data);
    let sync = bits.read(16)?;
    if sync != 0x0b77 {
        return Err(Error::Invalid("ac3: sync".into()));
    }
    let bsid = (bits.peek(29)? & 0x1f) as u8;
    if bsid > 16 {
        return Err(Error::Invalid("ac3: bitstream id".into()));
    }
    let mut header = Header::dummy();
    header.bitstream_id = bsid;
    if bsid <= 10 {
        let _crc1 = bits.read(16)?;
        let sr_code = bits.read(2)? as u8;
        if sr_code == 3 {
            return Err(Error::Invalid("ac3: sample rate".into()));
        }
        let frame_size_code = bits.read(6)? as u8;
        if frame_size_code > 37 {
            return Err(Error::Invalid("ac3: frame size".into()));
        }
        bits.skip(5)?;
        header.bitstream_mode = bits.read(3)? as u8;
        header.channel_mode = bits.read(3)? as u8;
        if header.channel_mode == 2 {
            let _ = bits.read(2)?;
        } else {
            if header.channel_mode & 1 != 0 && header.channel_mode != 1 {
                let _ = bits.read(2)?;
            }
            if header.channel_mode & 4 != 0 {
                let _ = bits.read(2)?;
            }
        }
        header.lfe_on = bits.bit()?;
        header.sr_code = sr_code;
        header.sr_shift = bsid.max(8) - 8;
        header.sample_rate = SAMPLE_RATES[sr_code as usize] >> header.sr_shift;
        header.channels = CHANNELS[header.channel_mode as usize] + header.lfe_on as usize;
        header.frame_size = FRAME_SIZE[frame_size_code as usize][sr_code as usize] as usize * 2;
        header.frame_size_code = frame_size_code;
        header.num_blocks = 6;
        header.frame_type = 2;
        header.eac3 = false;
        let mut header_bits = 51;
        if header.channel_mode == 2 {
            header_bits += 2;
        } else {
            if header.channel_mode & 1 != 0 && header.channel_mode != 1 {
                header_bits += 2;
            }
            if header.channel_mode & 4 != 0 {
                header_bits += 2;
            }
        }
        header_bits += 1;
        header.header_bits = header_bits;
    } else {
        // E-AC-3 has no crc1 field: the syncinfo is only 40 bits (42 when
        // the reduced sample-rate form carries an extra fscod2).
        header.frame_type = bits.read(2)? as u8;
        if header.frame_type == 3 {
            return Err(Error::Invalid("eac3: reserved frame type".into()));
        }
        header.substreamid = bits.read(3)? as u8;
        header.frame_size = (bits.read(11)? as usize + 1) * 2;
        if header.frame_size < 7 {
            return Err(Error::Invalid("eac3: frame size".into()));
        }
        header.sr_code = bits.read(2)? as u8;
        if header.sr_code == 3 {
            let sr2 = bits.read(2)? as u8;
            if sr2 == 3 {
                return Err(Error::Invalid("eac3: sample rate".into()));
            }
            header.sample_rate = SAMPLE_RATES[sr2 as usize] / 2;
            header.sr_shift = 1;
        } else {
            header.num_blocks = [1usize, 2, 3, 6][bits.read(2)? as usize];
            header.sample_rate = SAMPLE_RATES[header.sr_code as usize];
            header.sr_shift = 0;
        }
        header.channel_mode = bits.read(3)? as u8;
        header.lfe_on = bits.bit()?;
        header.channels = CHANNELS[header.channel_mode as usize] + header.lfe_on as usize;
        header.eac3 = true;
        header.header_bits = 40;
    }
    Ok(header)
}

fn dynamic_range(code: usize) -> f32 {
    let value = (code >> 5) as i32 - ((code >> 7) as i32) * 8 - 5;
    2.0f32.powi(value) * ((code & 0x1f) | 0x20) as f32
}

fn calc_lowcomp1(mut a: i32, b0: i32, b1: i32, c: i32) -> i32 {
    if b0 + 256 == b1 {
        a = c;
    } else if b0 > b1 {
        a = (a - 64).max(0);
    }
    a
}

fn calc_lowcomp(a: i32, b0: i32, b1: i32, bin: usize) -> i32 {
    if bin < 7 {
        calc_lowcomp1(a, b0, b1, 384)
    } else if bin < 20 {
        calc_lowcomp1(a, b0, b1, 320)
    } else {
        (a - 128).max(0)
    }
}

fn decode_exponents(
    bits: &mut Bits,
    strategy: u8,
    ngrps: usize,
    absexp: i8,
    out: &mut [i8],
    start: usize,
) -> Result<()> {
    let group_size = if strategy == 3 { 4 } else { strategy as usize };
    let mut dexp = [0i32; 256];
    for grp in 0..ngrps {
        let code = bits.read(7)? as usize;
        if code >= 125 {
            return Err(Error::Invalid("ac3: exponent code".into()));
        }
        dexp[grp * 3] = (code / 25) as i32;
        dexp[grp * 3 + 1] = ((code % 25) / 5) as i32;
        dexp[grp * 3 + 2] = ((code % 25) % 5) as i32;
    }
    let mut prevexp = absexp as i32;
    let mut j = 0usize;
    for i in 0..ngrps * 3 {
        prevexp += dexp[i] - 2;
        if !(0..=24).contains(&prevexp) {
            return Err(Error::Invalid("ac3: exponent range".into()));
        }
        for _ in 0..group_size {
            if start + j < out.len() {
                out[start + j] = prevexp as i8;
            }
            j += 1;
        }
    }
    Ok(())
}

fn calc_psd(exp: &[i8], start: usize, end: usize, psd: &mut [i16], band_psd: &mut [i16]) {
    for bin in start..end {
        psd[bin] = (3072 - (exp[bin] as i32) * 128) as i16;
    }
    let mut bin = start;
    let mut band = bin_to_band(start);
    loop {
        let mut v = psd[bin] as i32;
        bin += 1;
        let band_end = BAND_START[band + 1].min(end);
        while bin < band_end {
            let max = v.max(psd[bin] as i32);
            let adr = (max - ((v + psd[bin] as i32 + 1) >> 1)).clamp(0, 255);
            v = max + LOG_ADD[adr as usize] as i32;
            bin += 1;
        }
        band_psd[band] = v as i16;
        band += 1;
        if end <= BAND_START[band] {
            break;
        }
    }
}

fn calc_bap(
    mask: &[i16],
    psd: &[i16],
    start: usize,
    end: usize,
    snr_offset: i32,
    floor: i32,
    bap_tab: &[u8],
    bap: &mut [u8],
) {
    if snr_offset == -960 {
        bap.fill(0);
        return;
    }
    let mut bin = start;
    let mut band = bin_to_band(start);
    loop {
        let m = (mask[band] as i32 - snr_offset - floor).max(0) & 0x1fe0;
        let m = m + floor;
        band += 1;
        let band_end = BAND_START[band].min(end);
        while bin < band_end {
            let address = ((psd[bin] as i32 - m) >> 5).clamp(0, 63) as usize;
            bap[bin] = bap_tab[address];
            bin += 1;
        }
        if end <= band_end {
            break;
        }
    }
}

impl Decoder {
    fn do_rematrixing(&mut self) {
        let end = self.channels[1].end_freq.min(self.channels[2].end_freq);
        for bnd in 0..self.num_rematrix_bands {
            if self.rematrix_flags[bnd] {
                let bndend = end.min(REMATRIX_BAND[bnd + 1]);
                for i in REMATRIX_BAND[bnd]..bndend {
                    let l = self.channels[1].coeffs[i];
                    let r = self.channels[2].coeffs[i];
                    self.channels[1].coeffs[i] = l + r;
                    self.channels[2].coeffs[i] = l - r;
                }
            }
        }
    }
}

fn ungroup5(code: usize) -> [usize; 3] {
    [code / 9, (code % 9) / 3, (code % 9) % 3]
}

fn idct6(m: &mut [i32; 6]) {
    const C0: i64 = 10_273_905;
    const C1: i64 = 11_863_283;
    const C2: i64 = 3_070_444;
    let odd1 = m[1] - m[3] - m[5];
    let mut even2 = ((m[2] as i64 * C0) >> 23) as i32;
    let tmp = ((m[4] as i64 * C1) >> 23) as i32;
    let odd0 = (((m[1] + m[5]) as i64 * C2) >> 23) as i32;
    let mut even0 = m[0] + (tmp >> 1);
    let even1 = m[0] - tmp;
    let t = even0;
    even0 = t + even2;
    even2 = t - even2;
    let t = odd0;
    let odd0 = t + m[1] + m[3];
    let odd2 = t + m[5] - m[3];
    m[0] = even0 + odd0;
    m[1] = even1 + odd1;
    m[2] = even2 + odd2;
    m[3] = even2 - odd2;
    m[4] = even1 - odd1;
    m[5] = even0 - odd0;
}

fn spx_atten(code: usize) -> [f32; 3] {
    let code = code.min(31);
    let mut out = [0.0f32; 3];
    for (i, value) in out.iter_mut().enumerate() {
        *value = 2.0f32.powf(((i + 1) * (code + 1)) as f32 / -15.0);
    }
    out
}

/// Internal channel order for a frame, in output channel order.
///
/// These are the AC-3 channel permutations from the specification: the coded
/// order is left/centre/right/surrounds/LFE, while the output order follows
/// the canonical layout (front pair, centre, LFE, surrounds).
fn output_order(channel_mode: u8, lfe: bool) -> Vec<usize> {
    let map: &[usize] = match (channel_mode, lfe) {
        (0, false) => &[0, 1],
        (0, true) => &[0, 1, 2],
        (1, false) => &[0],
        (1, true) => &[0, 1],
        (2, false) => &[0, 1],
        (2, true) => &[0, 1, 2],
        (3, false) => &[0, 2, 1],
        (3, true) => &[0, 2, 1, 3],
        (4, false) => &[0, 1, 2],
        (4, true) => &[0, 1, 3, 2],
        (5, false) => &[0, 2, 1, 3],
        (5, true) => &[0, 2, 1, 4, 3],
        (6, false) => &[0, 1, 2, 3],
        (6, true) => &[0, 1, 4, 2, 3],
        (7, false) => &[0, 2, 1, 3, 4],
        (7, true) => &[0, 2, 1, 5, 3, 4],
        _ => &[0],
    };
    map.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponents_outside_0_to_24_are_rejected() {
        // Groups of three deltas, 7 bits: 0 is -2 each, 62 is 0 each, 124 is +2 each.
        let run = |code: u8, absexp: i8| {
            let data = [code << 1, 0, 0, 0];
            let mut out = [0i8; 8];
            decode_exponents(&mut Bits::new(&data), 1, 1, absexp, &mut out, 0).map(|()| out)
        };
        assert!(run(0, 0).is_err());
        assert!(run(124, 20).is_err());
        assert_eq!(run(62, 0).unwrap()[..3], [0, 0, 0]);
        assert_eq!(run(0, 6).unwrap()[..3], [4, 2, 0]);
        assert_eq!(run(124, 18).unwrap()[..3], [20, 22, 24]);
    }

    #[test]
    fn merge_dependent_7_1_preserves_side_surrounds_and_places_back_surrounds() {
        // Independent 5.1 (acmod=7, lfe=true): coded order is [L, C, R, Ls, Rs, LFE].
        let ind = AudioFrameParts {
            layout: 0x60f,
            channels: vec![
                vec![1.0; 256], // L
                vec![3.0; 256], // C
                vec![2.0; 256], // R
                vec![5.0; 256], // SL
                vec![6.0; 256], // SR
                vec![4.0; 256], // LFE
            ],
            num_blocks: 1,
            sample_rate: 48_000,
            order: output_order(7, true),
            channel_mode: 7,
            lfe_on: true,
            channel_map: 0,
        };
        // Dependent 2.0 adding BL/BR (CUSTOM_CHANNEL_MAP[6] -> bit 15 - 6 = 9).
        let dep = AudioFrameParts {
            layout: 0x30,
            channels: vec![vec![7.0; 256], vec![8.0; 256]],
            num_blocks: 1,
            sample_rate: 48_000,
            order: output_order(2, false),
            channel_mode: 2,
            lfe_on: false,
            channel_map: 1 << 9,
        };
        let merged = merge_dependent(ind, dep);
        assert_eq!(merged.layout, 0x63f);
        assert_eq!(merged.channels.len(), 8);
        // Canonical WAVE 7.1 order: FL, FR, FC, LFE, BL, BR, SL, SR.
        let got: Vec<f32> = merged.channels.iter().map(|c| c[0]).collect();
        assert_eq!(got, vec![1.0, 2.0, 3.0, 4.0, 7.0, 8.0, 5.0, 6.0]);
    }

    #[test]
    fn merge_dependent_non_involutive_substream_does_not_double_index() {
        // Dependent substream carrying 3 channels (BL, BR, TC -> bits 9 and 7) with acmod=6, lfe=true
        // whose output_order [0, 1, 4, 2, 3] is not an involution.
        let ind = AudioFrameParts {
            layout: 0x3,
            channels: vec![vec![1.0; 256], vec![2.0; 256]],
            num_blocks: 1,
            sample_rate: 48_000,
            order: output_order(2, false),
            channel_mode: 2,
            lfe_on: false,
            channel_map: 0,
        };
        let dep = AudioFrameParts {
            layout: 0,
            channels: vec![vec![10.0; 256], vec![20.0; 256], vec![30.0; 256]],
            num_blocks: 1,
            sample_rate: 48_000,
            order: output_order(6, true),
            channel_mode: 6,
            lfe_on: true,
            channel_map: (1 << 9) | (1 << 7),
        };
        let merged = merge_dependent(ind, dep);
        let got: Vec<f32> = merged.channels.iter().map(|c| c[0]).collect();
        assert_eq!(got, vec![1.0, 2.0, 10.0, 20.0, 30.0]);
    }

    #[test]
    fn scale_pts_honors_time_base_num_and_avoids_overflow() {
        let tb = rpv_core::Rational {
            num: 1001,
            den: 90_000,
        };
        assert_eq!(scale_pts(100, 48_000, tb, 48_000), 100 + 90_000 / 1001);
        assert_eq!(scale_pts(i64::MAX - 5, 48_000, tb, 48_000), i64::MAX);
        assert_eq!(
            scale_pts(
                42,
                1536,
                rpv_core::Rational {
                    num: 0,
                    den: 90_000
                },
                48_000
            ),
            42
        );
    }
}
