//! DTS-HD Master Audio lossless extension (XLL) decoder.
//!
//! XLL carries full-bandwidth PCM (or the residual of the core decoder's
//! integer PCM) in the extension substream that follows the core frame. The
//! reconstruction chain is: Rice/linear entropy decoding of per-segment
//! residuals, inverse adaptive or fixed prediction, pairwise channel
//! decorrelation, optional MSB/LSB assembly, residual combination with the
//! core, hierarchical downmix undo and (for 96 kHz streams) two-band
//! frequency assembly. Every step uses the reference decoder's fixed-point
//! arithmetic so the output is bit identical.

use crate::bits::Bits;
use crate::exss::Asset;
use crate::fixed::{clip23, mul15, mul16, mul22, mul23, norm};
use crate::fixed_tables as t;
use rpv_core::{Error, Result};

const CHSETS_MAX: usize = 3;
const CHANNELS_MAX: usize = 8;
const BANDS_MAX: usize = 2;
const PRED_ORDER_MAX: usize = 16;
const DECI_HISTORY: usize = 8;
const DMIX_SCALES_MAX: usize = (CHSETS_MAX - 1) * CHANNELS_MAX;
const DMIX_COEFFS_MAX: usize = DMIX_SCALES_MAX * CHANNELS_MAX;
const XLL_SYNC: u32 = 0x41A2_9547;

const DMIX_PRIMARY_NCH: [usize; 8] = [1, 2, 2, 3, 3, 4, 4, 0];
const DMIXTABLE_SIZE: usize = 242;
const INV_DMIXTABLE_SIZE: usize = 201;
const DMIXTABLE_OFFSET: usize = DMIXTABLE_SIZE - INV_DMIXTABLE_SIZE;

const SAMPLE_RATES: [u32; 16] = [
    8000, 16000, 32000, 64000, 128000, 22050, 44100, 88200, 176400, 352800, 12000, 24000, 48000,
    96000, 192000, 384000,
];

/// PCM produced by the fixed-point core decoder, indexed by DTS speaker.
pub struct CoreOutput {
    pub sample_rate: u32,
    pub nsamples: usize,
    pub ch_mask: u32,
    pub samples: [Option<Vec<i32>>; 28],
}

impl CoreOutput {
    pub fn new() -> Self {
        Self {
            sample_rate: 0,
            nsamples: 0,
            ch_mask: 0,
            samples: std::array::from_fn(|_| None),
        }
    }

    /// Output order (DTS speaker indices) for the reconstructed layout.
    pub fn channel_order(&self) -> Vec<usize> {
        channel_order(self.ch_mask)
    }

    /// Map a channel-set speaker to the matching core speaker, allowing the
    /// reference decoder's back-surround fallback.
    pub fn map_spkr(&self, spkr: usize) -> Option<usize> {
        if self.ch_mask & (1 << spkr) != 0 {
            return Some(spkr);
        }
        if spkr == 9 && self.ch_mask & (1 << 3) != 0 {
            return Some(3);
        }
        if spkr == 10 && self.ch_mask & (1 << 4) != 0 {
            return Some(4);
        }
        None
    }
}

impl Default for CoreOutput {
    fn default() -> Self {
        Self::new()
    }
}

/// One decoded lossless frame.
pub struct DecodedFrame {
    pub channel_mask: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub storage_bits: u32,
    pub pcm_bits: u32,
    /// Interleaved samples in FFmpeg's output scale: 16-bit (s16) for 16-bit
    /// streams and 24-bit left aligned (s32) otherwise.
    pub samples: Vec<i32>,
}

#[derive(Clone)]
struct Band {
    decor_enabled: bool,
    orig_order: [usize; CHANNELS_MAX],
    decor_coeff: [i32; CHANNELS_MAX / 2],
    adapt_pred_order: [usize; CHANNELS_MAX],
    highest_pred_order: usize,
    fixed_pred_order: [usize; CHANNELS_MAX],
    adapt_refl_coeff: [[i32; PRED_ORDER_MAX]; CHANNELS_MAX],
    dmix_embedded: bool,
    lsb_section_size: usize,
    nscalablelsbs: [usize; CHANNELS_MAX],
    bit_width_adjust: [usize; CHANNELS_MAX],
    msb: [Vec<i32>; CHANNELS_MAX],
    lsb: [Vec<i32>; CHANNELS_MAX],
}

impl Band {
    fn new() -> Self {
        Self {
            decor_enabled: false,
            orig_order: [0; CHANNELS_MAX],
            decor_coeff: [0; CHANNELS_MAX / 2],
            adapt_pred_order: [0; CHANNELS_MAX],
            highest_pred_order: 0,
            fixed_pred_order: [0; CHANNELS_MAX],
            adapt_refl_coeff: [[0; PRED_ORDER_MAX]; CHANNELS_MAX],
            dmix_embedded: false,
            lsb_section_size: 0,
            nscalablelsbs: [0; CHANNELS_MAX],
            bit_width_adjust: [0; CHANNELS_MAX],
            msb: std::array::from_fn(|_| Vec::new()),
            lsb: std::array::from_fn(|_| Vec::new()),
        }
    }
}

#[derive(Clone)]
struct ChSet {
    nchannels: usize,
    residual_encode: u32,
    pcm_bit_res: u32,
    storage_bit_res: u32,
    freq: u32,
    primary: bool,
    dmix_present: bool,
    dmix_embedded: bool,
    dmix_type: usize,
    hier: bool,
    hier_ofs: usize,
    dmix_coeff: [i32; DMIX_COEFFS_MAX],
    dmix_scale: [i32; DMIX_SCALES_MAX],
    dmix_scale_inv: [i32; DMIX_SCALES_MAX],
    ch_mask: u32,
    ch_remap: [usize; CHANNELS_MAX],
    nfreqbands: usize,
    nabits: u32,
    bands: [Band; BANDS_MAX],
    seg_common: bool,
    rice_code_flag: [bool; CHANNELS_MAX],
    bitalloc_hybrid_linear: [usize; CHANNELS_MAX],
    bitalloc_part_a: [i32; CHANNELS_MAX],
    bitalloc_part_b: [i32; CHANNELS_MAX],
    nsamples_part_a: [usize; CHANNELS_MAX],
    deci_history: [[i32; DECI_HISTORY]; CHANNELS_MAX],
}

impl ChSet {
    fn new() -> Self {
        Self {
            nchannels: 0,
            residual_encode: 0,
            pcm_bit_res: 0,
            storage_bit_res: 0,
            freq: 0,
            primary: false,
            dmix_present: false,
            dmix_embedded: false,
            dmix_type: 0,
            hier: false,
            hier_ofs: 0,
            dmix_coeff: [0; DMIX_COEFFS_MAX],
            dmix_scale: [0; DMIX_SCALES_MAX],
            dmix_scale_inv: [0; DMIX_SCALES_MAX],
            ch_mask: 0,
            ch_remap: [0; CHANNELS_MAX],
            nfreqbands: 1,
            nabits: 0,
            bands: [Band::new(), Band::new()],
            seg_common: false,
            rice_code_flag: [false; CHANNELS_MAX],
            bitalloc_hybrid_linear: [0; CHANNELS_MAX],
            bitalloc_part_a: [0; CHANNELS_MAX],
            bitalloc_part_b: [0; CHANNELS_MAX],
            nsamples_part_a: [0; CHANNELS_MAX],
            deci_history: [[0; DECI_HISTORY]; CHANNELS_MAX],
        }
    }

    fn is_hier_dmix(&self) -> bool {
        !self.primary && self.dmix_embedded && self.hier
    }

    fn lsb_width(&self, fixed_lsb_width: usize, band: usize, ch: usize) -> usize {
        let adj = self.bands[band].bit_width_adjust[ch];
        let mut shift = self.bands[band].nscalablelsbs[ch];
        if fixed_lsb_width != 0 {
            shift = fixed_lsb_width;
        } else if shift != 0 && adj != 0 {
            shift += adj - 1;
        } else {
            shift += adj;
        }
        shift
    }

    fn clear_band(
        &mut self,
        band: usize,
        seg: Option<usize>,
        nframesamples: usize,
        nsegsamples: usize,
    ) {
        let (offset, nsamples) = match seg {
            Some(seg) => (seg * nsegsamples, nsegsamples),
            None => (0, nframesamples),
        };
        for ch in 0..CHANNELS_MAX {
            if self.bands[band].msb[ch].len() >= offset + nsamples {
                self.bands[band].msb[ch][offset..offset + nsamples].fill(0);
            }
            if self.bands[band].lsb_section_size != 0
                && self.bands[band].lsb[ch].len() >= offset + nsamples
            {
                self.bands[band].lsb[ch][offset..offset + nsamples].fill(0);
            }
        }
        if seg.is_none() {
            self.bands[band].nscalablelsbs = [0; CHANNELS_MAX];
            self.bands[band].bit_width_adjust = [0; CHANNELS_MAX];
        }
        if seg.is_none() && band != 0 {
            self.deci_history = [[0; DECI_HISTORY]; CHANNELS_MAX];
        }
    }
}

#[derive(Clone, Copy)]
struct Config {
    frame_size: usize,
    nchsets: usize,
    nframesegs: usize,
    nframesegs_log2: usize,
    nsegsamples_log2: usize,
    nsegsamples: usize,
    nframesamples: usize,
    seg_size_nbits: u32,
    band_crc_present: u32,
    scalable_lsbs: bool,
    ch_mask_nbits: u32,
    fixed_lsb_width: usize,
    nfreqbands: usize,
    nchannels: usize,
    nreschsets: usize,
    nactivechsets: usize,
}

/// Persistent state of the XLL decoder (only the stream identity matters).
pub struct XllDecoder {
    hd_stream_id: Option<u8>,
    /// First lossless frame after a stream change: the reference decoder
    /// forces lossy core output for this frame when a hierarchy is present.
    recovery_pending: bool,
    chsets: [ChSet; CHSETS_MAX],
    navi: Vec<usize>,
    assemble_a: Vec<i32>,
    assemble_b: Vec<i32>,
    assembled: [[Vec<i32>; CHANNELS_MAX]; CHSETS_MAX],
}

impl Default for XllDecoder {
    fn default() -> Self {
        Self {
            hd_stream_id: None,
            recovery_pending: true,
            chsets: std::array::from_fn(|_| ChSet::new()),
            navi: Vec::new(),
            assemble_a: Vec::new(),
            assemble_b: Vec::new(),
            assembled: std::array::from_fn(|_| std::array::from_fn(|_| Vec::new())),
        }
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("dts xll: {message}"))
}

fn get_linear(bits: &mut Bits, n: u32) -> Result<i32> {
    let v = bits.read(n)?;
    Ok(((v >> 1) as i32) ^ -((v & 1) as i32))
}

fn get_rice(bits: &mut Bits, k: u32) -> Result<i32> {
    let unary = bits.unary()?;
    let v = if k == 0 {
        unary
    } else {
        let tail = bits.read(k)?;
        (unary << k) | tail
    };
    Ok(((v >> 1) as i32) ^ -((v & 1) as i32))
}

fn get_linear_array(bits: &mut Bits, out: &mut [i32], n: u32) -> Result<()> {
    if n == 0 {
        out.fill(0);
        return Ok(());
    }
    for value in out.iter_mut() {
        *value = get_linear(bits, n)?;
    }
    Ok(())
}

fn get_rice_array(bits: &mut Bits, out: &mut [i32], k: u32) -> Result<()> {
    for value in out.iter_mut() {
        *value = get_rice(bits, k)?;
    }
    Ok(())
}

impl XllDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// First frequency band sample rate of a frame, used to decide whether the
    /// core needs the 96 kHz synthesis bank before reconstruction.
    pub fn probe_frequency(&mut self, data: &[u8], asset: &Asset) -> Result<u32> {
        let mut data = data;
        if (data.len() < 4 || u32::from_be_bytes([data[0], data[1], data[2], data[3]]) != XLL_SYNC)
            && asset.xll_sync_present
            && asset.xll_sync_offset < data.len()
        {
            data = &data[asset.xll_sync_offset..];
        }
        if data.len() < 32 {
            return Err(invalid("short frame"));
        }
        let mut bits = Bits::new(data);
        let mut config = Self::parse_common_header(&mut bits)?;
        Self::parse_sub_headers(&mut bits, &mut config, &mut self.chsets, asset)?;
        Ok(self.chsets[0].freq)
    }

    /// Decode one XLL frame from `data`, which starts at the XLL component.
    pub fn decode(
        &mut self,
        data: &[u8],
        asset: &Asset,
        core: Option<&CoreOutput>,
    ) -> Result<DecodedFrame> {
        if self.hd_stream_id != Some(asset.hd_stream_id) {
            self.hd_stream_id = Some(asset.hd_stream_id);
            self.recovery_pending = true;
        }
        let mut data = data;
        if (data.len() < 4 || u32::from_be_bytes([data[0], data[1], data[2], data[3]]) != XLL_SYNC)
            && asset.xll_sync_present
            && asset.xll_sync_offset < data.len()
        {
            data = &data[asset.xll_sync_offset..];
        }
        if data.len() < 32 {
            return Err(invalid("short frame"));
        }
        let mut bits = Bits::new(data);
        let mut config = Self::parse_common_header(&mut bits)?;
        Self::parse_sub_headers(&mut bits, &mut config, &mut self.chsets, asset)?;
        Self::parse_band_data(&mut bits, &config, &mut self.chsets, &mut self.navi)?;
        if config.frame_size > data.len() {
            return Err(invalid("frame exceeds component"));
        }
        let recovery = self.recovery_pending && config.nreschsets > 0 && config.nchsets > 1;
        self.recovery_pending = false;
        Self::reconstruct(
            &config,
            &mut self.chsets,
            core,
            recovery,
            &mut self.assemble_a,
            &mut self.assemble_b,
            &mut self.assembled,
        )
    }

    fn parse_common_header(bits: &mut Bits) -> Result<Config> {
        if bits.read(32)? != XLL_SYNC {
            return Err(Error::Invalid("dts xll: no sync".into()));
        }
        let version = bits.read(4)? + 1;
        if version > 1 {
            return Err(Error::Unsupported("dts xll: stream version".into()));
        }
        let header_size = bits.read(8)? as usize + 1;
        let frame_size_nbits = bits.read(5)? + 1;
        let frame_size = bits.read(frame_size_nbits)? as usize + 1;
        if frame_size > 240 << 10 {
            return Err(invalid("frame size"));
        }
        let nchsets = bits.read(4)? as usize + 1;
        if nchsets > CHSETS_MAX {
            return Err(Error::Unsupported("dts xll: channel sets".into()));
        }
        let nframesegs_log2 = bits.read(4)? as usize;
        let nframesegs = 1usize << nframesegs_log2;
        if nframesegs > 1024 {
            return Err(invalid("segment count"));
        }
        let nsegsamples_log2 = bits.read(4)? as usize;
        if nsegsamples_log2 == 0 {
            return Err(invalid("segment samples"));
        }
        let nsegsamples = 1usize << nsegsamples_log2;
        if nsegsamples > 512 {
            return Err(invalid("segment samples"));
        }
        let nframesamples = 1usize << (nsegsamples_log2 + nframesegs_log2);
        if nframesamples > 65536 {
            return Err(invalid("frame samples"));
        }
        let seg_size_nbits = bits.read(5)? + 1;
        let band_crc_present = bits.read(2)?;
        let scalable_lsbs = bits.read(1)? != 0;
        let ch_mask_nbits = bits.read(5)? + 1;
        let fixed_lsb_width = if scalable_lsbs {
            bits.read(4)? as usize
        } else {
            0
        };
        if bits.pos() > header_size * 8 {
            return Err(invalid("common header overflow"));
        }
        bits.seek(header_size * 8)?;
        Ok(Config {
            frame_size,
            nchsets,
            nframesegs,
            nframesegs_log2,
            nsegsamples_log2,
            nsegsamples,
            nframesamples,
            seg_size_nbits,
            band_crc_present,
            scalable_lsbs,
            ch_mask_nbits,
            fixed_lsb_width,
            nfreqbands: 0,
            nchannels: 0,
            nreschsets: 0,
            nactivechsets: 0,
        })
    }

    fn parse_dmix_coeffs(bits: &mut Bits, c: &mut ChSet) -> Result<()> {
        let m = if c.primary {
            *DMIX_PRIMARY_NCH
                .get(c.dmix_type)
                .ok_or_else(|| invalid("downmix type"))?
        } else {
            c.hier_ofs
        };
        let mut coeff_ptr = 0usize;
        if m * c.nchannels + if c.primary { 0 } else { m } > DMIX_COEFFS_MAX {
            return Err(invalid("downmix coefficients"));
        }
        for i in 0..m {
            let mut scale_inv = 0i32;
            if !c.primary {
                let code = bits.read(9)?;
                let sign = (code >> 8) as i32 - 1;
                let index = (code & 0xff) as usize;
                if index < DMIXTABLE_OFFSET || index - DMIXTABLE_OFFSET >= INV_DMIXTABLE_SIZE {
                    return Err(invalid("downmix scale index"));
                }
                let idx = index - DMIXTABLE_OFFSET;
                let scale = t::DMIXTABLE[idx + DMIXTABLE_OFFSET];
                let inv = t::INV_DMIXTABLE[idx];
                // The coefficients are multiplied by the unsigned inverse
                // scale; only the stored scale carries the sign.
                scale_inv = inv;
                c.dmix_scale[i] = (scale ^ sign) - sign;
                c.dmix_scale_inv[i] = (inv ^ sign) - sign;
            }
            for _ in 0..c.nchannels {
                let code = bits.read(9)?;
                let sign = (code >> 8) as i32 - 1;
                let index = (code & 0xff) as usize;
                if index >= DMIXTABLE_SIZE {
                    return Err(invalid("downmix coefficient index"));
                }
                let mut coeff = t::DMIXTABLE[index];
                if !c.primary {
                    coeff = mul16(scale_inv, coeff);
                }
                c.dmix_coeff[coeff_ptr] = (coeff ^ sign) - sign;
                coeff_ptr += 1;
            }
        }
        Ok(())
    }

    fn parse_sub_headers(
        bits: &mut Bits,
        config: &mut Config,
        chsets: &mut [ChSet; CHSETS_MAX],
        asset: &Asset,
    ) -> Result<()> {
        for i in 0..config.nchsets {
            chsets[i].hier_ofs = config.nchannels;
            Self::parse_chset_header(bits, config, i, chsets, asset)?;
            let c = &chsets[i];
            if !c.hier && config.nchsets != 1 {
                return Err(Error::Unsupported(
                    "dts xll: channel set outside hierarchy".into(),
                ));
            }
            config.nfreqbands = config.nfreqbands.max(c.nfreqbands);
            if c.hier {
                config.nchannels += c.nchannels;
            }
            if c.residual_encode != (1 << c.nchannels) - 1 {
                config.nreschsets += 1;
            }
        }
        for i in 1..config.nchsets {
            let c = &chsets[i];
            let p = &chsets[0];
            if c.nfreqbands != p.nfreqbands
                || c.freq != p.freq
                || c.pcm_bit_res != p.pcm_bit_res
                || c.storage_bit_res != p.storage_bit_res
            {
                return Err(Error::Unsupported(
                    "dts xll: mixed audio characteristics".into(),
                ));
            }
        }
        for i in (1..config.nchsets).rev() {
            if chsets[i].is_hier_dmix() {
                let next = (i + 1..config.nchsets).find(|&j| chsets[j].is_hier_dmix());
                if let Some(o) = next {
                    let (before, after) = chsets.split_at_mut(o);
                    prescale_down_mix(&mut before[i], &after[0]);
                }
            }
        }
        config.nactivechsets = config.nchsets;
        Ok(())
    }

    fn parse_chset_header(
        bits: &mut Bits,
        config: &mut Config,
        index: usize,
        chsets: &mut [ChSet; CHSETS_MAX],
        asset: &Asset,
    ) -> Result<()> {
        let header_pos = bits.pos();
        let header_size = bits.read(10)? as usize + 1;
        let nchannels = bits.read(4)? as usize + 1;
        if nchannels > CHANNELS_MAX {
            return Err(Error::Unsupported("dts xll: channels".into()));
        }
        let mut c = ChSet {
            nchannels,
            hier_ofs: chsets[index].hier_ofs,
            bands: std::array::from_fn(|band| {
                let mut b = Band::new();
                for ch in 0..CHANNELS_MAX {
                    b.msb[ch] = std::mem::take(&mut chsets[index].bands[band].msb[ch]);
                    b.lsb[ch] = std::mem::take(&mut chsets[index].bands[band].lsb[ch]);
                }
                b
            }),
            ..ChSet::new()
        };
        c.residual_encode = bits.read(nchannels as u32)?;
        c.pcm_bit_res = bits.read(5)? + 1;
        c.storage_bit_res = bits.read(5)? + 1;
        if !matches!(c.storage_bit_res, 16 | 20 | 24) {
            return Err(Error::Unsupported("dts xll: storage resolution".into()));
        }
        if c.pcm_bit_res > c.storage_bit_res {
            return Err(invalid("PCM resolution above storage"));
        }
        let rate_code = bits.read(4)? as usize;
        c.freq = SAMPLE_RATES.get(rate_code).copied().unwrap_or(0);
        if c.freq > 192000 || c.freq == 0 {
            return Err(Error::Unsupported("dts xll: sampling frequency".into()));
        }
        if bits.read(2)? != 0 {
            return Err(Error::Unsupported("dts xll: frequency modifier".into()));
        }
        if bits.read(2)? != 0 {
            return Err(Error::Unsupported("dts xll: replacement set".into()));
        }

        if asset.one_to_one_map {
            c.primary = bits.read(1)? != 0;
            if index == 0 && !c.primary {
                return Err(invalid("first channel set not primary"));
            }
            c.dmix_present = bits.read(1)? != 0;
            if c.dmix_present {
                c.dmix_embedded = bits.read(1)? != 0;
            }
            if c.dmix_present && c.primary {
                c.dmix_type = bits.read(3)? as usize;
                if c.dmix_type >= DMIX_PRIMARY_NCH.len() {
                    return Err(invalid("downmix type"));
                }
            }
            c.hier = bits.read(1)? != 0;
            if c.dmix_present {
                Self::parse_dmix_coeffs(bits, &mut c)?;
            }
            if bits.read(1)? == 0 {
                return Err(Error::Unsupported("dts xll: disabled channel mask".into()));
            }
            c.ch_mask = bits.read(config.ch_mask_nbits)?;
            if c.ch_mask.count_ones() as usize != c.nchannels {
                return Err(invalid("channel mask"));
            }
            let mut slot = 0;
            for spkr in 0..config.ch_mask_nbits as usize {
                if c.ch_mask & (1 << spkr) != 0 {
                    c.ch_remap[slot] = spkr;
                    slot += 1;
                }
            }
        } else {
            if c.nchannels != 2 || config.nchsets != 1 || bits.read(1)? != 0 {
                return Err(Error::Unsupported("dts xll: custom channel mapping".into()));
            }
            c.primary = true;
            c.dmix_present = false;
            c.dmix_embedded = false;
            c.hier = false;
            c.ch_mask = 0x6;
            c.ch_remap[0] = 1;
            c.ch_remap[1] = 2;
        }

        if c.freq > 96000 {
            if bits.read(1)? != 0 {
                return Err(Error::Unsupported("dts xll: extra frequency bands".into()));
            }
            c.nfreqbands = 2;
        } else {
            c.nfreqbands = 1;
        }
        c.freq >>= c.nfreqbands - 1;
        c.nabits = if c.storage_bit_res > 16 {
            5
        } else if c.storage_bit_res > 8 {
            4
        } else {
            3
        };
        if (config.nchsets > 1 || c.nfreqbands > 1) && c.nabits < 5 {
            c.nabits += 1;
        }

        for band in 0..c.nfreqbands {
            let b = &mut c.bands[band];
            b.decor_enabled = bits.read(1)? != 0 && c.nchannels > 1;
            if b.decor_enabled {
                let ch_nbits = usize::BITS - (c.nchannels - 1).leading_zeros();
                for i in 0..c.nchannels {
                    b.orig_order[i] = bits.read(ch_nbits)? as usize;
                    if b.orig_order[i] >= c.nchannels {
                        return Err(invalid("original channel order"));
                    }
                }
                for i in 0..c.nchannels / 2 {
                    b.decor_coeff[i] = if bits.read(1)? != 0 {
                        get_linear(bits, 7)?
                    } else {
                        0
                    };
                }
            } else {
                for i in 0..c.nchannels {
                    b.orig_order[i] = i;
                }
                for i in 0..c.nchannels / 2 {
                    b.decor_coeff[i] = 0;
                }
            }
            b.highest_pred_order = 0;
            for i in 0..c.nchannels {
                b.adapt_pred_order[i] = bits.read(4)? as usize;
                b.highest_pred_order = b.highest_pred_order.max(b.adapt_pred_order[i]);
            }
            if b.highest_pred_order > config.nsegsamples {
                return Err(invalid("adaptive prediction order"));
            }
            for i in 0..c.nchannels {
                b.fixed_pred_order[i] = if b.adapt_pred_order[i] != 0 {
                    0
                } else {
                    bits.read(2)? as usize
                };
            }
            for i in 0..c.nchannels {
                for j in 0..b.adapt_pred_order[i] {
                    let k = get_linear(bits, 8)?;
                    if k == -128 {
                        return Err(invalid("reflection coefficient"));
                    }
                    let v = t::XLL_REFL_COEFF[k.unsigned_abs() as usize];
                    b.adapt_refl_coeff[i][j] = if k < 0 { -v } else { v };
                }
            }
            b.dmix_embedded = if band == 0 {
                c.dmix_embedded
            } else {
                c.dmix_embedded && bits.read(1)? != 0
            };
            let lsb_present = if band == 0 {
                config.scalable_lsbs
            } else {
                bits.read(1)? != 0
            };
            if lsb_present {
                b.lsb_section_size = bits.read(config.seg_size_nbits)? as usize;
                if b.lsb_section_size > config.frame_size {
                    return Err(invalid("LSB section size"));
                }
                if b.lsb_section_size != 0
                    && (config.band_crc_present > 2 || (band == 0 && config.band_crc_present > 1))
                {
                    b.lsb_section_size += 2;
                }
                for ch in 0..c.nchannels {
                    b.nscalablelsbs[ch] = bits.read(4)? as usize;
                    if b.nscalablelsbs[ch] != 0 && b.lsb_section_size == 0 {
                        return Err(invalid("LSB section missing"));
                    }
                }
            } else {
                b.lsb_section_size = 0;
                for ch in 0..c.nchannels {
                    b.nscalablelsbs[ch] = 0;
                }
            }
            let adjust_present = if band == 0 {
                config.scalable_lsbs
            } else {
                bits.read(1)? != 0
            };
            if adjust_present {
                for ch in 0..c.nchannels {
                    b.bit_width_adjust[ch] = bits.read(4)? as usize;
                }
            }
        }
        if bits.pos() > header_pos + header_size * 8 {
            return Err(invalid("channel set header overflow"));
        }
        bits.seek(header_pos + header_size * 8)?;
        chsets[index] = c;
        Ok(())
    }

    fn parse_band_data(
        bits: &mut Bits,
        config: &Config,
        chsets: &mut [ChSet; CHSETS_MAX],
        navi: &mut Vec<usize>,
    ) -> Result<()> {
        let count = config.nfreqbands * config.nframesegs * config.nchsets;
        if count > 4096 {
            return Err(invalid("NAVI entries"));
        }
        navi.resize(count, 0);
        navi.fill(0);
        let mut slot = 0;
        for band in 0..config.nfreqbands {
            for _ in 0..config.nframesegs {
                for c in 0..config.nchsets {
                    if chsets[c].nfreqbands > band {
                        let size = bits.read(config.seg_size_nbits)? as usize;
                        if size >= config.frame_size {
                            return Err(invalid("NAVI segment size"));
                        }
                        navi[slot] = size + 1;
                    }
                    slot += 1;
                }
            }
        }
        bits.align(8)?;
        bits.skip(16)?;

        for c in 0..config.nactivechsets {
            let chset = &mut chsets[c];
            for band in 0..chset.nfreqbands {
                let b = &mut chset.bands[band];
                for ch in 0..chset.nchannels {
                    b.msb[ch].resize(config.nframesamples, 0);
                    b.msb[ch].fill(0);
                    if b.lsb_section_size != 0 {
                        b.lsb[ch].resize(config.nframesamples, 0);
                        b.lsb[ch].fill(0);
                    }
                }
            }
        }

        let mut navi_pos = bits.pos();
        let mut slot = 0;
        for band in 0..config.nfreqbands {
            for seg in 0..config.nframesegs {
                for c in 0..config.nchsets {
                    if chsets[c].nfreqbands > band {
                        navi_pos += navi[slot] * 8;
                        if navi_pos > bits.total_bits() {
                            return Err(invalid("NAVI position"));
                        }
                        if c < config.nactivechsets
                            && Self::parse_band_segment(
                                bits,
                                config,
                                &mut chsets[c],
                                band,
                                seg,
                                navi_pos,
                            )
                            .is_err()
                        {
                            chsets[c].clear_band(
                                band,
                                Some(seg),
                                config.nframesamples,
                                config.nsegsamples,
                            );
                        }
                        bits.seek(navi_pos)?;
                    }
                    slot += 1;
                }
            }
        }
        Ok(())
    }

    fn parse_band_segment(
        bits: &mut Bits,
        config: &Config,
        c: &mut ChSet,
        band: usize,
        seg: usize,
        band_data_end: usize,
    ) -> Result<()> {
        let nch = c.nchannels;
        if !(seg != 0 && bits.read(1)? != 0) {
            c.seg_common = bits.read(1)? != 0;
            let k = if c.seg_common { 1 } else { nch };
            for i in 0..k {
                c.rice_code_flag[i] = bits.read(1)? != 0;
                if !c.seg_common && c.rice_code_flag[i] && bits.read(1)? != 0 {
                    c.bitalloc_hybrid_linear[i] = bits.read(c.nabits)? as usize + 1;
                } else {
                    c.bitalloc_hybrid_linear[i] = 0;
                }
            }
            for i in 0..k {
                if seg == 0 {
                    c.bitalloc_part_a[i] = bits.read(c.nabits)? as i32;
                    if !c.rice_code_flag[i] && c.bitalloc_part_a[i] != 0 {
                        c.bitalloc_part_a[i] += 1;
                    }
                    c.nsamples_part_a[i] = if c.seg_common {
                        c.bands[band].highest_pred_order
                    } else {
                        c.bands[band].adapt_pred_order[i]
                    };
                } else {
                    c.bitalloc_part_a[i] = 0;
                    c.nsamples_part_a[i] = 0;
                }
                c.bitalloc_part_b[i] = bits.read(c.nabits)? as i32;
                if !c.rice_code_flag[i] && c.bitalloc_part_b[i] != 0 {
                    c.bitalloc_part_b[i] += 1;
                }
            }
        }

        for i in 0..nch {
            let k = if c.seg_common { 0 } else { i };
            let base = seg * config.nsegsamples;
            let part_a_len = c.nsamples_part_a[k];
            let part_b_len = config.nsegsamples - part_a_len;
            let ba = c.bitalloc_part_a[k];
            let bb = c.bitalloc_part_b[k];
            let rice = c.rice_code_flag[k];
            let hybrid = c.bitalloc_hybrid_linear[k];
            if !rice {
                get_linear_array(
                    bits,
                    &mut c.bands[band].msb[i][base..base + part_a_len],
                    ba as u32,
                )?;
                get_linear_array(
                    bits,
                    &mut c.bands[band].msb[i][base + part_a_len..base + part_a_len + part_b_len],
                    bb as u32,
                )?;
            } else {
                get_rice_array(
                    bits,
                    &mut c.bands[band].msb[i][base..base + part_a_len],
                    ba as u32,
                )?;
                if hybrid != 0 {
                    let nisosamples = bits.read(config.nsegsamples_log2 as u32)? as usize;
                    let region = &mut c.bands[band].msb[i]
                        [base + part_a_len..base + part_a_len + part_b_len];
                    region.fill(0);
                    for _ in 0..nisosamples {
                        let loc = bits.read(config.nsegsamples_log2 as u32)? as usize;
                        if loc >= part_b_len {
                            return Err(invalid("isolated sample location"));
                        }
                        region[loc] = -1;
                    }
                    for value in region.iter_mut() {
                        if *value != 0 {
                            *value = get_linear(bits, hybrid as u32)?;
                        } else {
                            *value = get_rice(bits, bb as u32)?;
                        }
                    }
                } else {
                    get_rice_array(
                        bits,
                        &mut c.bands[band].msb[i]
                            [base + part_a_len..base + part_a_len + part_b_len],
                        bb as u32,
                    )?;
                }
            }
        }

        if seg == 0 && band == 1 {
            let nbits = bits.read(5)? + 1;
            for ch in 0..nch {
                for j in 1..DECI_HISTORY {
                    c.deci_history[ch][j] = bits.read_signed(nbits)?;
                }
            }
        }

        let lsb_size = c.bands[band].lsb_section_size;
        if lsb_size != 0 {
            if band_data_end < lsb_size * 8 {
                return Err(invalid("LSB section before frame"));
            }
            bits.seek(band_data_end - lsb_size * 8)?;
            let base = seg * config.nsegsamples;
            for ch in 0..nch {
                let width = c.bands[band].nscalablelsbs[ch];
                if width != 0 {
                    for n in 0..config.nsegsamples {
                        c.bands[band].lsb[ch][base + n] = bits.read(width as u32)? as i32;
                    }
                }
            }
        }
        bits.seek(band_data_end)?;
        Ok(())
    }

    fn reconstruct(
        config: &Config,
        chsets: &mut [ChSet; CHSETS_MAX],
        core: Option<&CoreOutput>,
        recovery: bool,
        assemble_a: &mut Vec<i32>,
        assemble_b: &mut Vec<i32>,
        assembled: &mut [[Vec<i32>; CHANNELS_MAX]; CHSETS_MAX],
    ) -> Result<DecodedFrame> {
        let nchsets = config.nchsets;
        let nactive = config.nactivechsets;
        let nsamples = config.nframesamples;
        let nfreqbands = config.nfreqbands;
        let mut output_mask = 0u32;
        if recovery {
            for i in 0..nactive {
                force_lossy_output(&mut chsets[i], config, core);
            }
            for chset in chsets.iter_mut().take(nchsets).skip(1) {
                chset.dmix_embedded = false;
            }
        }
        let cfg = Config {
            scalable_lsbs: config.scalable_lsbs && !recovery,
            fixed_lsb_width: if recovery { 0 } else { config.fixed_lsb_width },
            ..*config
        };
        let config = &cfg;

        for i in 0..nactive {
            filter_band_data(&mut chsets[i], 0, config);
            if chsets[i].residual_encode != (1 << chsets[i].nchannels) - 1 {
                let next_idx = (i + 1..nchsets).find(|&j| chsets[j].is_hier_dmix());
                if let Some(j) = next_idx {
                    let (lo, hi) = chsets.split_at_mut(j);
                    combine_residual(&mut lo[i], core, config, Some(&hi[0].dmix_scale_inv))?;
                } else {
                    combine_residual(&mut chsets[i], core, config, None)?;
                }
            }
            if config.scalable_lsbs {
                assemble_msbs_lsbs(&mut chsets[i], 0, config);
            }
            if chsets[i].nfreqbands > 1 {
                filter_band_data(&mut chsets[i], 1, config);
                assemble_msbs_lsbs(&mut chsets[i], 1, config);
            }
            output_mask |= chsets[i].ch_mask;
        }

        for i in 1..nchsets {
            if !chsets[i].is_hier_dmix() {
                continue;
            }
            if i >= nactive {
                for band in 0..chsets[i].nfreqbands {
                    if chsets[i].bands[band].dmix_embedded {
                        scale_down_mix(i, chsets, band, config, nactive);
                    }
                }
                break;
            }
            for band in 0..chsets[i].nfreqbands {
                if chsets[i].bands[band].dmix_embedded {
                    undo_down_mix(i, chsets, band, config, nactive);
                }
            }
        }

        if nfreqbands > 1 {
            for i in 0..nactive {
                assemble_freq_bands(
                    &chsets[i],
                    config,
                    &mut assembled[i],
                    assemble_a,
                    assemble_b,
                );
            }
        }

        let out_len = nsamples * (1 << (nfreqbands - 1));
        let mut speakers: [Option<(usize, usize)>; 28] = [None; 28];
        for i in 0..nactive {
            let c = &chsets[i];
            for ch in 0..c.nchannels {
                let spkr = c.ch_remap[ch];
                let data_len = if nfreqbands > 1 {
                    assembled[i][ch].len()
                } else {
                    c.bands[0].msb[ch].len()
                };
                if data_len < out_len {
                    return Err(invalid("short channel buffer"));
                }
                speakers[spkr] = Some((i, ch));
            }
        }

        let order = channel_order(output_mask);
        if order.is_empty() {
            return Err(invalid("empty output layout"));
        }
        let channels = order.len();
        let storage = chsets[0].storage_bit_res;
        let pcm = chsets[0].pcm_bit_res;
        let shift = if storage == 16 {
            16i32 - pcm as i32
        } else {
            24i32 - pcm as i32
        };
        let mut samples = Vec::with_capacity(out_len * channels);
        for n in 0..out_len {
            for &spkr in &order {
                let (cs_idx, ch) = speakers[spkr]
                    .ok_or_else(|| invalid("missing speaker samples"))?;
                let sample = if nfreqbands > 1 {
                    assembled[cs_idx][ch][n]
                } else {
                    chsets[cs_idx].bands[0].msb[ch][n]
                };
                if storage == 16 {
                    let scaled = sample.wrapping_mul(1 << shift);
                    samples.push(scaled.clamp(-32768, 32767));
                } else {
                    samples.push(clip23(sample.wrapping_mul(1 << shift)).wrapping_mul(256));
                }
            }
        }
        Ok(DecodedFrame {
            channel_mask: {
                let table =
                    if output_mask == LAYOUT_7POINT0_WIDE || output_mask == LAYOUT_7POINT1_WIDE {
                        &DCA2WAV_WIDE
                    } else {
                        &DCA2WAV_NORM
                    };
                order
                    .iter()
                    .fold(0, |mask, &speaker| mask | (1u64 << table[speaker]))
            },
            sample_rate: chsets[0].freq << (nfreqbands - 1),
            channels: channels as u16,
            storage_bits: storage,
            pcm_bits: pcm,
            samples,
        })
    }
}

fn force_lossy_output(c: &mut ChSet, config: &Config, core: Option<&CoreOutput>) {
    for band in 0..c.nfreqbands {
        c.clear_band(band, None, config.nframesamples, config.nsegsamples);
    }
    let Some(core) = core else { return };
    for ch in 0..c.nchannels {
        if c.residual_encode & (1 << ch) == 0 {
            continue;
        }
        if core.map_spkr(c.ch_remap[ch]).is_none() {
            continue;
        }
        c.residual_encode &= !(1 << ch);
    }
}

fn prescale_down_mix(c: &mut ChSet, o: &ChSet) {
    let mut coeff_ptr = 0usize;
    for i in 0..c.hier_ofs {
        let scale = o.dmix_scale[i];
        let scale_inv = o.dmix_scale_inv[i];
        c.dmix_scale[i] = mul15(c.dmix_scale[i], scale);
        c.dmix_scale_inv[i] = mul16(c.dmix_scale_inv[i], scale_inv);
        for j in 0..c.nchannels {
            let coeff = mul16(c.dmix_coeff[coeff_ptr], scale_inv);
            c.dmix_coeff[coeff_ptr] = mul15(coeff, o.dmix_scale[c.hier_ofs + j]);
            coeff_ptr += 1;
        }
    }
}

fn filter_band_data(c: &mut ChSet, band: usize, config: &Config) {
    let nsamples = config.nframesamples;
    for ch in 0..c.nchannels {
        let order = c.bands[band].adapt_pred_order[ch];
        let fixed = c.bands[band].fixed_pred_order[ch];
        if order > 0 {
            let mut coeff = [0i32; PRED_ORDER_MAX];
            for j in 0..order {
                let rc = c.bands[band].adapt_refl_coeff[ch][j];
                for k in 0..j.div_ceil(2) {
                    let tmp1 = coeff[k];
                    let tmp2 = coeff[j - k - 1];
                    coeff[k] = tmp1.wrapping_add(mul16(rc, tmp2));
                    coeff[j - k - 1] = tmp2.wrapping_add(mul16(rc, tmp1));
                }
                coeff[j] = rc;
            }
            let buf = &mut c.bands[band].msb[ch];
            for j in 0..nsamples - order {
                let mut err = 0i64;
                for k in 0..order {
                    err += buf[j + k] as i64 * coeff[order - k - 1] as i64;
                }
                buf[j + order] = buf[j + order].wrapping_sub(clip23(norm(err, 16)));
            }
        } else {
            let buf = &mut c.bands[band].msb[ch];
            for _ in 0..fixed {
                for k in 1..nsamples {
                    buf[k] = buf[k].wrapping_add(buf[k - 1]);
                }
            }
        }
    }

    if c.bands[band].decor_enabled {
        {
            let b = &mut c.bands[band];
            for i in 0..c.nchannels / 2 {
                let coeff = b.decor_coeff[i];
                if coeff != 0 {
                    let (lo, hi) = b.msb.split_at_mut(i * 2 + 1);
                    let src = &lo[i * 2];
                    let dst = &mut hi[0];
                    for n in 0..nsamples {
                        let v = src[n].wrapping_mul(coeff).wrapping_add(1 << 2) >> 3;
                        dst[n] = dst[n].wrapping_add(v);
                    }
                }
            }
            let mut tmp: [Vec<i32>; CHANNELS_MAX] = std::array::from_fn(|_| Vec::new());
            for i in 0..c.nchannels {
                tmp[i] = std::mem::take(&mut b.msb[i]);
            }
            for i in 0..c.nchannels {
                b.msb[b.orig_order[i]] = std::mem::take(&mut tmp[i]);
            }
        }
    }
}

fn combine_residual(
    c: &mut ChSet,
    core: Option<&CoreOutput>,
    config: &Config,
    next_scale_inv: Option<&[i32; DMIX_SCALES_MAX]>,
) -> Result<()> {
    let core = core.ok_or_else(|| invalid("residual channels without core"))?;
    if c.freq != core.sample_rate {
        return Err(invalid("sample rate mismatch with core"));
    }
    if config.nframesamples != core.nsamples {
        return Err(invalid("sample count mismatch with core"));
    }
    let nsamples = config.nframesamples;
    for ch in 0..c.nchannels {
        if c.residual_encode & (1 << ch) != 0 {
            continue;
        }
        let spkr = c.ch_remap[ch];
        let src_idx = core
            .map_spkr(spkr)
            .ok_or_else(|| invalid("residual channel not in core"))?;
        let src = core.samples[src_idx]
            .as_ref()
            .ok_or_else(|| invalid("missing core channel"))?;
        let shift = 24i32 - c.pcm_bit_res as i32 + c.lsb_width(0, 0, ch) as i32;
        if shift > 24 {
            return Err(invalid("core shift"));
        }
        let round = if shift > 0 { 1i32 << (shift - 1) } else { 0 };
        let scale_inv = next_scale_inv.map(|s| s[c.hier_ofs + ch]);
        let dst = &mut c.bands[0].msb[ch];
        if let Some(scale_inv) = scale_inv {
            for n in 0..nsamples {
                let v = clip23(mul16(src[n], scale_inv).wrapping_add(round) >> shift);
                dst[n] = dst[n].wrapping_add(v);
            }
        } else {
            for n in 0..nsamples {
                dst[n] = dst[n].wrapping_add(src[n].wrapping_add(round) >> shift);
            }
        }
    }
    Ok(())
}

fn assemble_msbs_lsbs(c: &mut ChSet, band: usize, config: &Config) {
    let nsamples = config.nframesamples;
    for ch in 0..c.nchannels {
        let shift = c.lsb_width(config.fixed_lsb_width, band, ch);
        if shift == 0 {
            continue;
        }
        let b = &mut c.bands[band];
        if b.nscalablelsbs[ch] != 0 {
            let adj = b.bit_width_adjust[ch];
            for n in 0..nsamples {
                let msb = b.msb[ch][n].wrapping_mul(1i32 << shift);
                b.msb[ch][n] = msb.wrapping_add(b.lsb[ch][n] << adj);
            }
        } else {
            for n in 0..nsamples {
                b.msb[ch][n] = b.msb[ch][n].wrapping_mul(1i32 << shift);
            }
        }
    }
}

fn undo_down_mix(
    index: usize,
    chsets: &mut [ChSet; CHSETS_MAX],
    band: usize,
    config: &Config,
    nactive: usize,
) {
    let (before, after) = chsets.split_at_mut(index);
    let o = &after[0];
    let nsamples = config.nframesamples;
    let mut coeff_ptr = 0usize;
    let mut nchannels = 0usize;
    for c in before.iter_mut().take(nactive) {
        if !c.hier {
            continue;
        }
        for j in 0..c.nchannels {
            for k in 0..o.nchannels {
                let coeff = o.dmix_coeff[coeff_ptr];
                coeff_ptr += 1;
                if coeff != 0 {
                    for n in 0..nsamples {
                        let v = mul15(o.bands[band].msb[k][n], coeff);
                        c.bands[band].msb[j][n] = c.bands[band].msb[j][n].wrapping_sub(v);
                    }
                    if band != 0 {
                        for n in 0..DECI_HISTORY {
                            let v = mul15(o.deci_history[k][n], coeff);
                            c.deci_history[j][n] = c.deci_history[j][n].wrapping_sub(v);
                        }
                    }
                }
            }
        }
        nchannels += c.nchannels;
        if nchannels >= o.hier_ofs {
            break;
        }
    }
}

fn scale_down_mix(
    index: usize,
    chsets: &mut [ChSet; CHSETS_MAX],
    band: usize,
    config: &Config,
    nactive: usize,
) {
    let (before, after) = chsets.split_at_mut(index);
    let o = &after[0];
    let nsamples = config.nframesamples;
    let mut nchannels = 0usize;
    for c in before.iter_mut().take(nactive) {
        if !c.hier {
            continue;
        }
        for j in 0..c.nchannels {
            let scale = o.dmix_scale[nchannels];
            nchannels += 1;
            if scale != 1 << 15 {
                for n in 0..nsamples {
                    c.bands[band].msb[j][n] = mul15(c.bands[band].msb[j][n], scale);
                }
                if band != 0 {
                    for n in 0..DECI_HISTORY {
                        c.deci_history[j][n] = mul15(c.deci_history[j][n], scale);
                    }
                }
            }
        }
        if nchannels >= o.hier_ofs {
            break;
        }
    }
}

fn assemble_freq_bands(
    c: &ChSet,
    config: &Config,
    planes: &mut [Vec<i32>; CHANNELS_MAX],
    a: &mut Vec<i32>,
    b: &mut Vec<i32>,
) {
    let len = config.nframesamples;
    let coeff = &t::XLL_BAND_COEFF;
    for ch in 0..c.nchannels {
        a.resize(len + DECI_HISTORY, 0);
        a[..DECI_HISTORY].copy_from_slice(&c.deci_history[ch]);
        a[DECI_HISTORY..].copy_from_slice(&c.bands[0].msb[ch]);
        b.resize(len, 0);
        b.copy_from_slice(&c.bands[1].msb[ch][..len]);
        filter0_at(&mut a[DECI_HISTORY..], b, coeff[0], len);
        filter0_at(b, &a[DECI_HISTORY..], coeff[1], len);
        filter0_at(&mut a[DECI_HISTORY..], b, coeff[2], len);
        filter0_at(b, &a[DECI_HISTORY..], coeff[3], len);
        for i in 0..8 {
            let start = DECI_HISTORY - i;
            filter1_at(&mut a[start..start + len], b, coeff[i + 4], len);
            filter1_at(b, &a[start..start + len], coeff[i + 12], len);
            filter1_at(&mut a[start..start + len], b, coeff[i + 4], len);
        }
        planes[ch].resize(len * 2, 0);
        let merged = &mut planes[ch];
        for i in 0..len {
            merged[2 * i] = b[i];
            merged[2 * i + 1] = a[i + 1];
        }
    }
}

fn filter0_at(dst: &mut [i32], src: &[i32], coeff: i32, len: usize) {
    for i in 0..len {
        dst[i] = dst[i].wrapping_sub(mul22(src[i], coeff));
    }
}

fn filter1_at(dst: &mut [i32], src: &[i32], coeff: i32, len: usize) {
    for i in 0..len {
        dst[i] = dst[i].wrapping_sub(mul23(src[i], coeff));
    }
}

const DCA2WAV_NORM: [usize; 28] = [
    2, 0, 1, 9, 10, 3, 8, 4, 5, 9, 10, 6, 7, 12, 13, 14, 3, 6, 7, 11, 12, 14, 16, 15, 17, 8, 4, 5,
];

const DCA2WAV_WIDE: [usize; 28] = [
    2, 0, 1, 4, 5, 3, 8, 4, 5, 9, 10, 6, 7, 12, 13, 14, 3, 9, 10, 11, 12, 14, 16, 15, 17, 8, 4, 5,
];

const LAYOUT_7POINT0_WIDE: u32 = 0x6001f;
const LAYOUT_7POINT1_WIDE: u32 = 0x6003f;

fn channel_order(dca_mask: u32) -> Vec<usize> {
    let table = if dca_mask == LAYOUT_7POINT0_WIDE || dca_mask == LAYOUT_7POINT1_WIDE {
        &DCA2WAV_WIDE
    } else {
        &DCA2WAV_NORM
    };
    let mut wav_map = [0usize; 18];
    let mut wav_mask = 0u32;
    for dca_ch in 0..28 {
        if dca_mask & (1 << dca_ch) != 0 {
            let wav_ch = table[dca_ch];
            if wav_mask & (1 << wav_ch) == 0 {
                wav_map[wav_ch] = dca_ch;
                wav_mask |= 1 << wav_ch;
            }
        }
    }
    let mut order = Vec::new();
    for wav_ch in 0..18 {
        if wav_mask & (1 << wav_ch) != 0 {
            order.push(wav_map[wav_ch]);
        }
    }
    order
}
