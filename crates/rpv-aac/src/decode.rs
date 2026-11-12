//! Raw data block decoding: channel elements, spectral data and the filterbank.

use crate::bits::Bits;
use crate::huffman::{Huffman, Tree};
use crate::imdct::{self, Transform, WindowSet};
use crate::tables::{
    self, CODEBOOKS, Codebook, LTP_COEF, LTP_LONG_SFB, PRED_SFB_MAX, PREDICTORS, TNS_MAPS,
};
use crate::{CPE, SCE, swb_tables, swb_tables_960};
use rpv_core::{Error, Result};

pub const ONLY_LONG: u8 = 0;
pub const LONG_START: u8 = 1;
pub const EIGHT_SHORT: u8 = 2;
pub const LONG_STOP: u8 = 3;

/// Audio object types with their own decoding tools.
pub const AOT_MAIN: u8 = 1;
pub const AOT_LC: u8 = 2;
pub const AOT_LTP: u8 = 4;
pub const AOT_ER_LC: u8 = 17;
pub const AOT_ER_LD: u8 = 23;

/// Error resilient syntax: TNS data follows the gain control flag.
pub fn is_er(object_type: u8) -> bool {
    matches!(object_type, AOT_ER_LC | AOT_ER_LD)
}

pub const ZERO_BT: u8 = 0;
pub const NOISE_BT: u8 = 13;
pub const INTENSITY_BT2: u8 = 14;
pub const INTENSITY_BT: u8 = 15;

#[derive(Clone, Copy)]
pub struct Params {
    pub m: usize,
    pub frame_length_short: bool,
    pub sampling_index: usize,
    pub object_type: u8,
}

pub struct Tables<'a> {
    pub spectral: &'a Huffman,
    pub scalefactor: &'a Huffman,
    pub cbrt: &'a [f32],
}

pub struct Ics {
    pub sequence: u8,
    pub shape: bool,
    pub num_windows: usize,
    pub num_groups: usize,
    pub group_len: [usize; 8],
    pub max_sfb: usize,
    pub swb: Vec<u16>,
    pub num_swb: usize,
    pub tns_max_bands: usize,
    pub predictor_present: bool,
    /// AAC Main: predictor group reset this frame (1..=30), 0 for none.
    pub predictor_reset_group: u8,
    /// AAC Main: per-band prediction flags. Bands past `max_sfb` keep the
    /// value of an earlier frame, as in FFmpeg.
    pub prediction_used: [bool; 41],
    /// AAC Main: whether the predictors have been reset once.
    pub predictor_initialized: bool,
    /// AAC LTP: the last long-term prediction read for this channel.
    pub ltp: Ltp,
}

/// Long-term prediction side information (ISO/IEC 14496-3, table 4.50).
#[derive(Clone, Copy)]
pub struct Ltp {
    pub present: bool,
    pub lag: usize,
    pub coef: f32,
    pub used: [bool; LTP_LONG_SFB],
}

impl Clone for Ics {
    fn clone(&self) -> Self {
        Self {
            sequence: self.sequence,
            shape: self.shape,
            num_windows: self.num_windows,
            num_groups: self.num_groups,
            group_len: self.group_len,
            max_sfb: self.max_sfb,
            swb: self.swb.clone(),
            num_swb: self.num_swb,
            tns_max_bands: self.tns_max_bands,
            predictor_present: self.predictor_present,
            predictor_reset_group: self.predictor_reset_group,
            prediction_used: self.prediction_used,
            predictor_initialized: self.predictor_initialized,
            ltp: self.ltp,
        }
    }
}

impl Ics {
    fn new() -> Self {
        Self {
            sequence: ONLY_LONG,
            shape: false,
            num_windows: 1,
            num_groups: 1,
            group_len: [1, 0, 0, 0, 0, 0, 0, 0],
            max_sfb: 0,
            swb: Vec::new(),
            num_swb: 0,
            tns_max_bands: 0,
            predictor_present: false,
            predictor_reset_group: 0,
            prediction_used: [false; 41],
            predictor_initialized: false,
            ltp: Ltp {
                present: false,
                lag: 0,
                coef: 0.0,
                used: [false; LTP_LONG_SFB],
            },
        }
    }
}

#[derive(Clone)]
pub struct Pulse {
    pub num: usize,
    pub pos: [usize; 4],
    pub amp: [i32; 4],
}

#[derive(Clone)]
pub struct Tns {
    pub present: bool,
    pub n_filt: [usize; 8],
    pub length: [[u16; 3]; 8],
    pub order: [[u8; 3]; 8],
    pub direction: [[bool; 3]; 8],
    pub coef: [[[f32; 32]; 3]; 8],
}

impl Tns {
    fn new() -> Self {
        Self {
            present: false,
            n_filt: [0; 8],
            length: [[0; 3]; 8],
            order: [[0; 3]; 8],
            direction: [[false; 3]; 8],
            coef: [[[0.0; 32]; 3]; 8],
        }
    }
}

/// Channel coupling information (CCE, table 4.8).
pub struct Coupling {
    pub point: u8,
    pub num_coupled: usize,
    pub types: Vec<u8>,
    pub ids: Vec<u8>,
    pub ch_select: Vec<u8>,
    pub gain: Vec<Vec<f32>>,
}

pub struct Channel {
    pub coeffs: Vec<f32>,
    pub output: Vec<f32>,
    pub overlap: Vec<f32>,
    pub ics: Ics,
    pub band_type: Vec<u8>,
    pub sfo: Vec<i16>,
    pub sf: Vec<f32>,
    pub tns: Tns,
    pub pulse: Option<Pulse>,
    pub prev_sequence: u8,
    pub prev_shape: bool,
    /// AAC Main backward-adaptive predictors, allocated on first use.
    pub predictors: Vec<Predictor>,
    /// AAC LTP time signal: previous output, current output and the windowed
    /// half of the next overlap (3 x 1024), allocated on first use.
    pub ltp_state: Vec<f32>,
}

impl Channel {
    pub fn new(m: usize) -> Self {
        Self {
            coeffs: vec![0.0; m],
            output: vec![0.0; m],
            overlap: vec![0.0; m],
            ics: Ics::new(),
            band_type: Vec::new(),
            sfo: Vec::new(),
            sf: Vec::new(),
            tns: Tns::new(),
            pulse: None,
            prev_sequence: ONLY_LONG,
            prev_shape: false,
            predictors: Vec::new(),
            ltp_state: Vec::new(),
        }
    }

    fn reset_band(&mut self) {
        let count = self.ics.num_groups * self.ics.max_sfb;
        self.band_type.clear();
        self.band_type.resize(count, 0);
        self.sfo.clear();
        self.sfo.resize(count, 0);
        self.sf.clear();
        self.sf.resize(count, 0.0);
        self.tns = Tns::new();
        self.pulse = None;
    }
}

pub struct Element {
    pub kind: u8,
    pub id: u8,
    pub channels: [Channel; 2],
    pub present: bool,
    pub ms_mask: Vec<bool>,
    pub max_sfb_ste: usize,
    pub coupling: Option<Coupling>,
    /// SBR (and, for a mono SCE, PS) state when HE-AAC is signalled.
    pub sbr: Option<crate::sbr::Sbr>,
}

impl Element {
    pub fn new(kind: u8, id: u8, m: usize) -> Self {
        Self {
            kind,
            id,
            channels: [Channel::new(m), Channel::new(m)],
            present: false,
            ms_mask: Vec::new(),
            max_sfb_ste: 0,
            coupling: None,
            sbr: None,
        }
    }

    pub fn channel(&mut self, index: usize) -> &mut Channel {
        &mut self.channels[index]
    }
}

pub fn cbrt_table() -> Vec<f32> {
    let mut table = Vec::with_capacity(8192);
    for i in 0..8192 {
        table.push((i as f64).powf(4.0 / 3.0) as f32);
    }
    table
}

fn read_escape(bits: &mut Bits) -> Result<u32> {
    let mut count = 0u32;
    while bits.bit()? {
        count += 1;
        if count > 8 {
            return Err(Error::Invalid("aac: escape sequence overflow".into()));
        }
    }
    let width = count + 4;
    let rest = bits.read(width)?;
    Ok((1 << width) + rest)
}

/// Decode the individual channel stream info (table 4.6).
pub fn decode_ics_info(ch: &mut Channel, bits: &mut Bits, p: Params) -> Result<()> {
    let _reserved = bits.bit()?;
    ch.ics.sequence = bits.read(2)? as u8;
    if p.object_type == AOT_ER_LD && ch.ics.sequence != ONLY_LONG {
        ch.ics.sequence = ONLY_LONG;
        return Err(Error::Invalid("aac: ER AAC LD window sequence".into()));
    }
    ch.ics.shape = bits.bit()?;
    ch.ics.num_groups = 1;
    ch.ics.group_len = [1, 0, 0, 0, 0, 0, 0, 0];
    if ch.ics.sequence == EIGHT_SHORT {
        ch.ics.max_sfb = bits.read(4)? as usize;
        for _ in 0..7 {
            if bits.bit()? {
                ch.ics.group_len[ch.ics.num_groups - 1] += 1;
            } else {
                ch.ics.num_groups += 1;
                ch.ics.group_len[ch.ics.num_groups - 1] = 1;
            }
        }
        ch.ics.num_windows = 8;
        let (table, num, tns) = if p.frame_length_short {
            (
                tables::SWB_SHORT120[p.sampling_index],
                tables::NUM_SWB_128[p.sampling_index] as usize,
                tables::TNS_MAX_BANDS_128[p.sampling_index] as usize,
            )
        } else {
            swb_tables(true, p.sampling_index)
        };
        ch.ics.swb = table.to_vec();
        ch.ics.num_swb = num;
        ch.ics.tns_max_bands = tns;
        ch.ics.predictor_present = false;
    } else {
        ch.ics.max_sfb = bits.read(6)? as usize;
        ch.ics.num_windows = 1;
        let (table, num, tns) = if p.object_type == AOT_ER_LD {
            let (table, tns) = tables::swb_ld512(p.sampling_index)
                .ok_or_else(|| Error::Invalid("aac: ER AAC LD sampling rate".into()))?;
            (table, table.len() - 1, tns)
        } else if p.frame_length_short {
            swb_tables_960(p.sampling_index)
        } else {
            swb_tables(false, p.sampling_index)
        };
        ch.ics.swb = table.to_vec();
        ch.ics.num_swb = num;
        ch.ics.tns_max_bands = tns;
        ch.ics.predictor_present = bits.bit()?;
        ch.ics.predictor_reset_group = 0;
        if ch.ics.predictor_present {
            match p.object_type {
                AOT_MAIN => decode_prediction(&mut ch.ics, bits, p.sampling_index)?,
                AOT_LC | AOT_ER_LC => {
                    return Err(Error::Invalid("aac: prediction data in AAC-LC".into()));
                }
                AOT_ER_LD => {
                    return Err(Error::Unsupported("aac: LTP in ER AAC LD".into()));
                }
                // FFmpeg reads LTP side data for every other object type
                // (SSR included) but only applies it to AAC LTP.
                _ => {
                    ch.ics.ltp.present = bits.bit()?;
                    if ch.ics.ltp.present {
                        decode_ltp(&mut ch.ics.ltp, bits, ch.ics.max_sfb)?;
                    }
                }
            }
        }
    }
    if ch.ics.max_sfb > ch.ics.num_swb {
        return Err(Error::Invalid(format!(
            "aac: max_sfb {} exceeds {} bands",
            ch.ics.max_sfb, ch.ics.num_swb
        )));
    }
    Ok(())
}

/// AAC Main prediction side information (table 4.6, `predictor_data`).
fn decode_prediction(ics: &mut Ics, bits: &mut Bits, sampling_index: usize) -> Result<()> {
    if bits.bit()? {
        let group = bits.read(5)? as u8;
        if group == 0 || group > 30 {
            return Err(Error::Invalid(format!(
                "aac: predictor reset group {group}"
            )));
        }
        ics.predictor_reset_group = group;
    }
    let bands = ics.max_sfb.min(PRED_SFB_MAX[sampling_index.min(12)]);
    for used in &mut ics.prediction_used[..bands] {
        *used = bits.bit()?;
    }
    Ok(())
}

/// Long-term prediction side information (table 4.50).
fn decode_ltp(ltp: &mut Ltp, bits: &mut Bits, max_sfb: usize) -> Result<()> {
    ltp.lag = bits.read(11)? as usize;
    ltp.coef = LTP_COEF[bits.read(3)? as usize];
    for used in &mut ltp.used[..max_sfb.min(LTP_LONG_SFB)] {
        *used = bits.bit()?;
    }
    Ok(())
}

/// Section data (table 4.46).
fn decode_band_types(ch: &mut Channel, bits: &mut Bits) -> Result<()> {
    let width = if ch.ics.sequence == EIGHT_SHORT { 3 } else { 5 };
    for g in 0..ch.ics.num_groups {
        let mut k = 0;
        while k < ch.ics.max_sfb {
            let mut end = k;
            let band_type = bits.read(4)? as u8;
            if band_type == 12 {
                return Err(Error::Invalid("aac: invalid band type".into()));
            }
            loop {
                let increment = bits.read(width)? as usize;
                end += increment;
                if bits.bits_left() < 0 {
                    return Err(Error::Invalid("aac: band types overread".into()));
                }
                if end > ch.ics.max_sfb {
                    return Err(Error::Invalid("aac: section exceeds max_sfb".into()));
                }
                if increment != (1 << width) - 1 {
                    break;
                }
            }
            for slot in k..end {
                ch.band_type[g * ch.ics.max_sfb + slot] = band_type;
            }
            k = end;
        }
    }
    Ok(())
}

/// Scalefactor data (table 4.47).
fn decode_scalefactors(
    ch: &mut Channel,
    bits: &mut Bits,
    global_gain: u32,
    sf_tree: &Tree,
) -> Result<()> {
    let mut offset = [global_gain as i32, global_gain as i32 - 90, 0];
    let mut noise_flag = true;
    for g in 0..ch.ics.num_groups {
        for sfb in 0..ch.ics.max_sfb {
            let idx = g * ch.ics.max_sfb + sfb;
            match ch.band_type[idx] {
                ZERO_BT => ch.sfo[idx] = 0,
                INTENSITY_BT | INTENSITY_BT2 => {
                    offset[2] += sf_tree.decode(bits)? as i32 - 60;
                    let clipped = offset[2].clamp(-155, 100);
                    ch.sfo[idx] = (clipped - 100) as i16;
                }
                NOISE_BT => {
                    if noise_flag {
                        noise_flag = false;
                        offset[1] += bits.read(9)? as i32 - 256;
                    } else {
                        offset[1] += sf_tree.decode(bits)? as i32 - 60;
                    }
                    let clipped = offset[1].clamp(-100, 155);
                    ch.sfo[idx] = clipped as i16;
                }
                _ => {
                    offset[0] += sf_tree.decode(bits)? as i32 - 60;
                    if offset[0] > 255 {
                        return Err(Error::Invalid("aac: scalefactor out of range".into()));
                    }
                    ch.sfo[idx] = (offset[0] - 100) as i16;
                }
            }
        }
    }
    Ok(())
}

fn pow2sf(quarter: f32) -> f32 {
    (quarter / 4.0).exp2()
}

/// Convert integer scalefactors to the decoder's scaling values.  The signs
/// follow the FFmpeg float decoder: normal and noise bands are negative, which
/// its MDCT convention cancels; intensity positions stay positive.
fn dequant_scalefactors(ch: &mut Channel) {
    for idx in 0..ch.ics.num_groups * ch.ics.max_sfb {
        let sfo = ch.sfo[idx] as f32;
        ch.sf[idx] = match ch.band_type[idx] {
            ZERO_BT => 0.0,
            INTENSITY_BT | INTENSITY_BT2 => pow2sf(-(sfo + 100.0)),
            NOISE_BT => -pow2sf(sfo),
            _ => -pow2sf(sfo),
        };
    }
}

fn decode_pulses(ch: &mut Channel, bits: &mut Bits) -> Result<()> {
    let num = bits.read(2)? as usize + 1;
    let swb = bits.read(6)? as usize;
    if swb >= ch.ics.num_swb {
        return Err(Error::Invalid("aac: pulse band".into()));
    }
    let mut pulse = Pulse {
        num,
        pos: [0; 4],
        amp: [0; 4],
    };
    pulse.pos[0] = ch.ics.swb[swb] as usize + bits.read(5)? as usize;
    if pulse.pos[0] >= ch.ics.swb[ch.ics.num_swb] as usize {
        return Err(Error::Invalid("aac: pulse position".into()));
    }
    pulse.amp[0] = bits.read(4)? as i32;
    for i in 1..num {
        pulse.pos[i] = bits.read(5)? as usize + pulse.pos[i - 1];
        if pulse.pos[i] >= ch.ics.swb[ch.ics.num_swb] as usize {
            return Err(Error::Invalid("aac: pulse position".into()));
        }
        pulse.amp[i] = bits.read(4)? as i32;
    }
    ch.pulse = Some(pulse);
    Ok(())
}

/// TNS data (table 4.48).
fn decode_tns(ch: &mut Channel, bits: &mut Bits, object_type: u8) -> Result<()> {
    let is_short = ch.ics.sequence == EIGHT_SHORT;
    let max_order = if is_short {
        7
    } else if object_type == AOT_MAIN {
        20
    } else {
        12
    };
    for w in 0..ch.ics.num_windows {
        let n_filt = bits.read(if is_short { 1 } else { 2 })? as usize;
        ch.tns.n_filt[w] = n_filt;
        if n_filt == 0 {
            continue;
        }
        let coef_res = bits.bit()?;
        for filt in 0..n_filt {
            ch.tns.length[w][filt] = bits.read(if is_short { 4 } else { 6 })? as u16;
            let order = bits.read(if is_short { 3 } else { 5 })? as u8;
            if order as usize > max_order {
                return Err(Error::Invalid("aac: TNS order".into()));
            }
            ch.tns.order[w][filt] = order;
            if order == 0 {
                continue;
            }
            ch.tns.direction[w][filt] = bits.bit()?;
            let compress = bits.bit()?;
            let coef_len = coef_res as u32 + 3 - compress as u32;
            let map = 2 * compress as usize + coef_res as usize;
            for i in 0..order as usize {
                let value = bits.read(coef_len)? as usize;
                ch.tns.coef[w][filt][i] = TNS_MAPS[map][value];
            }
        }
    }
    Ok(())
}

fn decode_gain_control(ch: &mut Channel, bits: &mut Bits) -> Result<()> {
    const MODE: [[usize; 3]; 4] = [[1, 0, 5], [2, 1, 2], [8, 0, 2], [2, 1, 5]];
    let mode = ch.ics.sequence as usize;
    let max_band = bits.read(2)? as usize;
    for _ in 0..max_band {
        for wd in 0..MODE[mode][0] {
            let adjust = bits.read(3)? as usize;
            for _ in 0..adjust {
                bits.skip(
                    4 + if wd == 0 && MODE[mode][1] == 1 {
                        4
                    } else {
                        MODE[mode][2]
                    },
                )?;
            }
        }
    }
    Ok(())
}

/// Decode one individual channel stream (table 4.44).
pub fn decode_ics(
    ch: &mut Channel,
    bits: &mut Bits,
    common_window: bool,
    p: Params,
    tables: &Tables,
    rng: &mut u32,
) -> Result<()> {
    let global_gain = bits.read(8)?;
    if !common_window {
        decode_ics_info(ch, bits, p)?;
    }
    ch.reset_band();
    decode_band_types(ch, bits)?;
    decode_scalefactors(ch, bits, global_gain, &tables.scalefactor.scalefactor())?;
    dequant_scalefactors(ch);
    if bits.bit()? {
        if ch.ics.sequence == EIGHT_SHORT {
            return Err(Error::Invalid("aac: pulse tool in short windows".into()));
        }
        decode_pulses(ch, bits)?;
    }
    ch.tns.present = bits.bit()?;
    let er = is_er(p.object_type);
    if ch.tns.present && !er {
        decode_tns(ch, bits, p.object_type)?;
    }
    if bits.bit()? {
        decode_gain_control(ch, bits)?;
    }
    if ch.tns.present && er {
        decode_tns(ch, bits, p.object_type)?;
    }
    decode_spectrum(ch, bits, p, tables, rng)?;
    if p.object_type == AOT_MAIN && !common_window {
        apply_prediction(ch, p.sampling_index);
    }
    Ok(())
}

/// Decode a channel pair element (table 4.4).
pub fn decode_cpe(
    el: &mut Element,
    bits: &mut Bits,
    p: Params,
    tables: &Tables,
    rng: &mut u32,
) -> Result<()> {
    let common_window = bits.bit()?;
    let mut ms_present = 0u8;
    if common_window {
        decode_ics_info(&mut el.channels[0], bits, p)?;
        el.channels[1].ics = el.channels[0].ics.clone();
        if el.channels[1].ics.predictor_present && p.object_type != AOT_MAIN {
            el.channels[1].ics.ltp.present = bits.bit()?;
            if el.channels[1].ics.ltp.present {
                let max_sfb = el.channels[1].ics.max_sfb;
                decode_ltp(&mut el.channels[1].ics.ltp, bits, max_sfb)?;
            }
        }
        ms_present = bits.read(2)? as u8;
        if ms_present == 3 {
            return Err(Error::Invalid("aac: ms_present 3 is reserved".into()));
        }
        el.max_sfb_ste = el.channels[0].ics.max_sfb;
        let count = el.channels[0].ics.num_groups * el.max_sfb_ste;
        el.ms_mask.clear();
        el.ms_mask.resize(count, false);
        match ms_present {
            1 => {
                for slot in el.ms_mask.iter_mut() {
                    *slot = bits.bit()?;
                }
            }
            2 => el.ms_mask.iter_mut().for_each(|slot| *slot = true),
            _ => {}
        }
    }
    decode_ics(&mut el.channels[0], bits, common_window, p, tables, rng)?;
    decode_ics(&mut el.channels[1], bits, common_window, p, tables, rng)?;
    if common_window && ms_present > 0 {
        apply_mid_side(el);
    }
    if common_window && p.object_type == AOT_MAIN {
        apply_prediction(&mut el.channels[0], p.sampling_index);
        apply_prediction(&mut el.channels[1], p.sampling_index);
    }
    apply_intensity(el, ms_present > 0);
    Ok(())
}

/// Decode a coupling channel element (table 4.8).
pub fn decode_cce(
    el: &mut Element,
    bits: &mut Bits,
    p: Params,
    tables: &Tables,
    rng: &mut u32,
) -> Result<()> {
    const CCE_SCALE: [f32; 4] = [1.090_507_7, 1.189_207_1, std::f32::consts::SQRT_2, 2.0];
    let mut point = 2 * bits.read(1)? as u8;
    let num_coupled = bits.read(3)? as usize;
    let mut types = Vec::with_capacity(num_coupled + 1);
    let mut ids = Vec::with_capacity(num_coupled + 1);
    let mut ch_select = Vec::with_capacity(num_coupled + 1);
    let mut num_gain = 0usize;
    for _ in 0..=num_coupled {
        num_gain += 1;
        let kind = if bits.bit()? { CPE } else { SCE };
        types.push(kind);
        ids.push(bits.read(4)? as u8);
        if kind == CPE {
            let select = bits.read(2)? as u8;
            ch_select.push(select);
            if select == 3 {
                num_gain += 1;
            }
        } else {
            ch_select.push(2);
        }
    }
    point += u8::from(bits.bit()? || point >> 1 != 0);
    let sign = bits.bit()?;
    let scale = CCE_SCALE[bits.read(2)? as usize];
    decode_ics(&mut el.channels[0], bits, false, p, tables, rng)?;
    let num_groups = el.channels[0].ics.num_groups;
    let max_sfb = el.channels[0].ics.max_sfb;
    let bands = (num_groups * max_sfb).max(1);
    let mut gain = vec![vec![0.0f32; bands]; num_gain];
    for c in 0..num_gain {
        let mut idx = 0usize;
        let mut cge = true;
        let mut g = 0i32;
        let mut gain_cache = 1.0f32;
        if c > 0 {
            cge = point == 3 || bits.bit()?;
            if cge {
                g = tables.scalefactor.scalefactor().decode(bits)? as i32 - 60;
            }
            gain_cache = get_gain(scale, g);
        }
        if point == 3 {
            gain[c][0] = gain_cache;
        } else {
            for _group in 0..num_groups {
                for _sfb in 0..max_sfb {
                    if el.channels[0].band_type[idx] != ZERO_BT {
                        if !cge {
                            let t = tables.scalefactor.scalefactor().decode(bits)? as i32 - 60;
                            if t != 0 {
                                let mut sign_mul = 1i32;
                                g += t;
                                if sign {
                                    sign_mul -= 2 * (g & 1);
                                    g >>= 1;
                                }
                                gain_cache = get_gain(scale, g) * sign_mul as f32;
                            }
                        }
                        gain[c][idx] = gain_cache;
                    }
                    idx += 1;
                }
            }
        }
    }
    el.coupling = Some(Coupling {
        point,
        num_coupled,
        types,
        ids,
        ch_select,
        gain,
    });
    Ok(())
}

fn get_gain(scale: f32, gain: i32) -> f32 {
    scale.powf(-(gain as f32))
}

/// Dependent coupling applied to the spectral coefficients before the IMDCT.
pub fn apply_dependent_coupling(
    target: &mut Element,
    target_ch: usize,
    cce: &Element,
    index: usize,
) {
    let Some(coupling) = &cce.coupling else {
        return;
    };
    let Some(row) = coupling.gain.get(index) else {
        return;
    };
    let Some(cce_channel) = cce.channels.first() else {
        return;
    };
    if target_ch >= target.channels.len() {
        return;
    }
    let ics = &cce_channel.ics;
    if ics.num_groups > ics.group_len.len() {
        return;
    }
    let bands = ics.num_groups.saturating_mul(ics.max_sfb);
    let stride = cce_channel.coeffs.len() / ics.num_windows.max(1);
    let coverage: usize = (0..ics.num_groups)
        .map(|group| ics.group_len[group].saturating_mul(stride))
        .sum();
    if cce_channel.band_type.len() < bands
        || ics.swb.len() <= ics.max_sfb
        || usize::from(ics.swb[ics.max_sfb]) > stride
        || coverage > cce_channel.coeffs.len()
        || target.channels[target_ch].coeffs.len() < cce_channel.coeffs.len()
    {
        return;
    }
    let swb = &ics.swb;
    let mut idx = 0usize;
    let mut base = 0usize;
    for g in 0..ics.num_groups {
        let group_len = ics.group_len[g];
        for sfb in 0..ics.max_sfb {
            if cce_channel.band_type[idx] != ZERO_BT {
                let g_value = row.get(idx).copied().unwrap_or(0.0);
                let offset = swb[sfb] as usize;
                let length = swb[sfb + 1] as usize - offset;
                for window in 0..group_len {
                    let start = base + window * stride + offset;
                    for k in 0..length {
                        target.channels[target_ch].coeffs[start + k] +=
                            g_value * cce_channel.coeffs[start + k];
                    }
                }
            }
            idx += 1;
        }
        base += group_len * stride;
    }
}

/// Independent coupling applied to the time-domain output after the IMDCT.
pub fn apply_independent_coupling(
    target: &mut Element,
    target_ch: usize,
    cce: &Element,
    index: usize,
    m: usize,
) {
    let Some(coupling) = &cce.coupling else {
        return;
    };
    let Some(row) = coupling.gain.get(index) else {
        return;
    };
    let g_value = row.first().copied().unwrap_or(0.0);
    for n in 0..m {
        target.channels[target_ch].output[n] += g_value * cce.channels[0].output[n];
    }
}

fn apply_mid_side(el: &mut Element) {
    let max_sfb = el.max_sfb_ste;
    let num_groups = el.channels[0].ics.num_groups;
    let swb = el.channels[0].ics.swb.clone();
    let stride = el.channels[0].coeffs.len() / el.channels[0].ics.num_windows;
    let mut base = 0usize;
    for g in 0..num_groups {
        let group_len = el.channels[0].ics.group_len[g];
        for sfb in 0..max_sfb {
            let idx = g * max_sfb + sfb;
            if !el.ms_mask.get(idx).copied().unwrap_or(false)
                || el.channels[0].band_type[idx] >= NOISE_BT
                || el.channels[1].band_type[idx] >= NOISE_BT
            {
                continue;
            }
            let offset = swb[sfb] as usize;
            let length = swb[sfb + 1] as usize - offset;
            for window in 0..group_len {
                let start = base + window * stride + offset;
                let (left, right) = el.channels.split_at_mut(1);
                let a = &mut left[0].coeffs[start..start + length];
                let b = &mut right[0].coeffs[start..start + length];
                for k in 0..length {
                    let mid = a[k];
                    let side = b[k];
                    a[k] = mid + side;
                    b[k] = mid - side;
                }
            }
        }
        base += group_len * stride;
    }
}

pub fn apply_intensity(el: &mut Element, ms_present: bool) {
    let num_groups = el.channels[1].ics.num_groups;
    let max_sfb = el.channels[1].ics.max_sfb;
    let swb = el.channels[1].ics.swb.clone();
    let stride = el.channels[1].coeffs.len() / el.channels[1].ics.num_windows;
    let mut base = 0usize;
    for g in 0..num_groups {
        let group_len = el.channels[1].ics.group_len[g];
        for sfb in 0..max_sfb {
            let idx = g * max_sfb + sfb;
            let band_type = el.channels[1].band_type[idx];
            if band_type != INTENSITY_BT && band_type != INTENSITY_BT2 {
                continue;
            }
            let mut c = -1 + 2 * (band_type as i32 - INTENSITY_BT2 as i32);
            if ms_present {
                let mask = el.ms_mask.get(idx).copied().unwrap_or(false);
                c *= 1 - 2 * mask as i32;
            }
            let scale = c as f32 * el.channels[1].sf[idx];
            let offset = swb[sfb] as usize;
            let length = swb[sfb + 1] as usize - offset;
            for window in 0..group_len {
                let start = base + window * stride + offset;
                let (left, right) = el.channels.split_at_mut(1);
                let src = &left[0].coeffs[start..start + length];
                let dst = &mut right[0].coeffs[start..start + length];
                for k in 0..length {
                    dst[k] = src[k] * scale;
                }
            }
        }
        base += group_len * stride;
    }
}

fn decode_spectrum(
    ch: &mut Channel,
    bits: &mut Bits,
    p: Params,
    tables: &Tables,
    rng: &mut u32,
) -> Result<()> {
    ch.coeffs.iter_mut().for_each(|v| *v = 0.0);
    let stride = p.m / ch.ics.num_windows;
    let swb = ch.ics.swb.clone();
    let max_sfb = ch.ics.max_sfb;
    let mut group_base = 0usize;
    for g in 0..ch.ics.num_groups {
        let group_len = ch.ics.group_len[g];
        for sfb in 0..max_sfb {
            let idx = g * max_sfb + sfb;
            let band_type = ch.band_type[idx];
            let offset = swb[sfb] as usize;
            let length = swb[sfb + 1] as usize - offset;
            match band_type {
                ZERO_BT | INTENSITY_BT | INTENSITY_BT2 => {}
                NOISE_BT => {
                    for window in 0..group_len {
                        let start = group_base + window * stride + offset;
                        let mut energy = 0.0f32;
                        for k in 0..length {
                            *rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            let value = *rng as i32 as f32;
                            ch.coeffs[start + k] = value;
                            energy += value * value;
                        }
                        let scale = ch.sf[idx] / energy.sqrt();
                        for k in 0..length {
                            ch.coeffs[start + k] *= scale;
                        }
                    }
                }
                _ => {
                    let book = &CODEBOOKS[band_type as usize - 1];
                    let tree = tables.spectral.spectral(band_type as usize - 1);
                    let vector_len = if band_type <= 4 { 4 } else { 2 };
                    if !length.is_multiple_of(vector_len) {
                        return Err(Error::Invalid("aac: band length".into()));
                    }
                    for window in 0..group_len {
                        let start = group_base + window * stride + offset;
                        let mut at = start;
                        for _ in 0..length / vector_len {
                            let symbol = tree.decode(bits)?;
                            at = decode_vector(
                                &mut ch.coeffs,
                                at,
                                band_type,
                                symbol,
                                bits,
                                book,
                                tables.cbrt,
                                ch.sf[idx],
                            )?;
                        }
                    }
                }
            }
        }
        group_base += group_len * stride;
    }
    if let Some(pulse) = ch.pulse.clone() {
        apply_pulses(ch, &pulse);
    }
    Ok(())
}

fn apply_pulses(ch: &mut Channel, pulse: &Pulse) {
    let swb = &ch.ics.swb;
    let mut sfb = 0usize;
    for i in 0..pulse.num {
        let pos = pulse.pos[i];
        if pos >= ch.coeffs.len() {
            continue;
        }
        let co = ch.coeffs[pos];
        while sfb + 1 < swb.len() && swb[sfb + 1] as usize <= pos {
            sfb += 1;
        }
        let band_type = ch.band_type.get(sfb).copied().unwrap_or(ZERO_BT);
        let sf = ch.sf.get(sfb).copied().unwrap_or(0.0);
        if band_type != NOISE_BT && sf != 0.0 {
            let mut ico = -(pulse.amp[i] as f32);
            if co != 0.0 {
                let normalized = co / sf;
                ico = normalized / normalized.abs().sqrt().sqrt()
                    + if normalized > 0.0 { -ico } else { ico };
            }
            ch.coeffs[pos] = ico.abs().cbrt() * ico * sf;
        }
    }
}

fn decode_vector(
    out: &mut [f32],
    at: usize,
    band_type: u8,
    symbol: usize,
    bits: &mut Bits,
    book: &Codebook,
    cbrt: &[f32],
    sf: f32,
) -> Result<usize> {
    let values = &book.values[symbol];
    if band_type == 11 {
        let escapes = book.escape[symbol];
        let nnz = book.nnz[symbol] as usize;
        let mut signs = 0u32;
        for _ in 0..nnz {
            signs = (signs << 1) | bits.read(1)?;
        }
        let mut sign_index = 0usize;
        let mut at = at;
        for j in 0..2 {
            let q = if escapes & (1 << j) != 0 {
                read_escape(bits)? as i32
            } else {
                values[j] as i32
            };
            let mut value = cbrt[q as usize] * sf;
            if q != 0 {
                let bit = (signs >> (nnz - 1 - sign_index)) & 1;
                sign_index += 1;
                if bit != 0 {
                    value = -value;
                }
            }
            out[at] = value;
            at += 1;
        }
        return Ok(at);
    }
    let vector_len = if band_type <= 4 { 4 } else { 2 };
    if book.unsigned {
        let nnz = book.nnz[symbol] as usize;
        let mut signs = 0u32;
        for _ in 0..nnz {
            signs = (signs << 1) | bits.read(1)?;
        }
        let mut sign_index = 0usize;
        let mut at = at;
        for j in 0..vector_len {
            let q = values[j] as i32;
            let mut value = cbrt[q as usize] * sf;
            if q != 0 {
                let bit = (signs >> (nnz - 1 - sign_index)) & 1;
                sign_index += 1;
                if bit != 0 {
                    value = -value;
                }
            }
            out[at] = value;
            at += 1;
        }
        Ok(at)
    } else {
        let mut at = at;
        for j in 0..vector_len {
            let q = values[j] as i32;
            out[at] = cbrt[q.unsigned_abs() as usize] * q.signum() as f32 * sf;
            at += 1;
        }
        Ok(at)
    }
}

fn compute_lpc(autoc: &[f32], order: usize) -> [f32; 32] {
    let mut lpc = [0.0f32; 32];
    for i in 0..order {
        // TNS calls the Levinson recursion with normalize=0: the reflection
        // coefficients are only expanded by the step-up update.
        let r = -autoc[i];
        lpc[i] = r;
        for j in 0..(i / 2 + (i & 1)) {
            let f = lpc[j];
            let b = lpc[i - 1 - j];
            lpc[j] = f + r * b;
            lpc[i - 1 - j] = b + r * f;
        }
    }
    lpc
}

fn apply_tns(ch: &mut Channel, m: usize) {
    if !ch.tns.present {
        return;
    }
    tns_filter(&mut ch.coeffs, &ch.ics, &ch.tns, m, true);
}

/// Run the TNS filters of one channel over `coeffs`: the all-pole synthesis
/// filter when decoding, or the all-zero analysis filter that LTP applies to
/// its predicted spectrum.
fn tns_filter(coeffs: &mut [f32], ics: &Ics, tns: &Tns, m: usize, decode: bool) {
    let mmm = ics.tns_max_bands.min(ics.max_sfb);
    if mmm == 0 {
        return;
    }
    let stride = m / ics.num_windows;
    let swb = &ics.swb;
    for w in 0..ics.num_windows {
        let mut bottom = ics.num_swb;
        for filt in 0..tns.n_filt[w] {
            let top = bottom;
            bottom = top.saturating_sub(tns.length[w][filt] as usize);
            let order = tns.order[w][filt] as usize;
            if order == 0 {
                continue;
            }
            let lpc = compute_lpc(&tns.coef[w][filt], order);
            let start_sfb = bottom.min(mmm);
            let end_sfb = top.min(mmm);
            let mut start = swb[start_sfb] as usize;
            let end = swb[end_sfb] as usize;
            if end <= start {
                continue;
            }
            let size = end - start;
            let inc: isize = if tns.direction[w][filt] {
                start = end - 1;
                -1
            } else {
                1
            };
            start += w * stride;
            if decode {
                for sample in 0..size {
                    let pos = (start as isize + sample as isize * inc) as usize;
                    let count = sample.min(order);
                    for i in 1..=count {
                        let prev = (pos as isize - i as isize * inc) as usize;
                        coeffs[pos] -= coeffs[prev] * lpc[i - 1];
                    }
                }
            } else {
                // Moving-average filter over the unfiltered input.
                let mut history = [0.0f32; 33];
                for sample in 0..size {
                    let pos = (start as isize + sample as isize * inc) as usize;
                    history[0] = coeffs[pos];
                    for i in 1..=sample.min(order) {
                        coeffs[pos] += history[i] * lpc[i - 1];
                    }
                    history.copy_within(0..order, 1);
                }
            }
        }
    }
}

/// One backward-adaptive lattice predictor of AAC Main (ISO/IEC 14496-3,
/// 4.6.7), kept at the reduced 16-bit mantissa precision the standard asks for.
#[derive(Clone, Copy)]
pub struct Predictor {
    r0: f32,
    r1: f32,
    cor0: f32,
    cor1: f32,
    var0: f32,
    var1: f32,
}

impl Predictor {
    const RESET: Self = Self {
        r0: 0.0,
        r1: 0.0,
        cor0: 0.0,
        cor1: 0.0,
        var0: 1.0,
        var1: 1.0,
    };
}

/// Round to the nearest 16-bit-mantissa float, ties away from zero.
fn round16(value: f32) -> f32 {
    f32::from_bits(value.to_bits().wrapping_add(0x8000) & 0xffff_0000)
}

/// FFmpeg's "round to even" variant: it adds the lowest mantissa bit rather
/// than bit 16, so ties are broken by bit 0.
fn even16(value: f32) -> f32 {
    let bits = value.to_bits();
    f32::from_bits(bits.wrapping_add(0x7fff).wrapping_add(bits & 1) & 0xffff_0000)
}

fn trunc16(value: f32) -> f32 {
    f32::from_bits(value.to_bits() & 0xffff_0000)
}

fn predict(state: &mut Predictor, coef: &mut f32, output: bool) {
    const A: f32 = 0.953_125;
    const ALPHA: f32 = 0.906_25;
    let Predictor {
        r0,
        r1,
        cor0,
        cor1,
        var0,
        var1,
    } = *state;
    let k1 = if var0 > 1.0 {
        cor0 * even16(A / var0)
    } else {
        0.0
    };
    let k2 = if var1 > 1.0 {
        cor1 * even16(A / var1)
    } else {
        0.0
    };
    let estimate = round16(k1 * r0 + k2 * r1);
    if output {
        *coef += estimate;
    }
    let e0 = *coef;
    let e1 = e0 - k1 * r0;
    state.cor1 = trunc16(ALPHA * cor1 + r1 * e1);
    state.var1 = trunc16(ALPHA * var1 + 0.5 * (r1 * r1 + e1 * e1));
    state.cor0 = trunc16(ALPHA * cor0 + r0 * e0);
    state.var0 = trunc16(ALPHA * var0 + 0.5 * (r0 * r0 + e0 * e0));
    state.r1 = trunc16(A * (r0 - k1 * e0));
    state.r0 = trunc16(A * e0);
}

/// AAC Main frequency-domain prediction of one channel's spectrum.
fn apply_prediction(ch: &mut Channel, sampling_index: usize) {
    if ch.predictors.len() != PREDICTORS {
        ch.predictors = vec![Predictor::RESET; PREDICTORS];
    }
    if !ch.ics.predictor_initialized {
        ch.predictors.fill(Predictor::RESET);
        ch.ics.predictor_initialized = true;
    }
    if ch.ics.sequence == EIGHT_SHORT {
        ch.predictors.fill(Predictor::RESET);
        return;
    }
    let bands = PRED_SFB_MAX[sampling_index.min(12)].min(ch.ics.swb.len().saturating_sub(1));
    for sfb in 0..bands {
        let output = ch.ics.predictor_present && ch.ics.prediction_used[sfb];
        let start = ch.ics.swb[sfb] as usize;
        let end = (ch.ics.swb[sfb + 1] as usize)
            .min(PREDICTORS)
            .min(ch.coeffs.len());
        for k in start..end {
            predict(&mut ch.predictors[k], &mut ch.coeffs[k], output);
        }
    }
    let group = ch.ics.predictor_reset_group as usize;
    if group != 0 {
        for state in ch.predictors.iter_mut().skip(group - 1).step_by(30) {
            *state = Predictor::RESET;
        }
    }
}

/// Scratch space and the forward MDCT for AAC LTP (1024-sample frames only).
pub struct LtpTools {
    dct: Transform,
    time: Vec<f32>,
    folded: Vec<f32>,
    spectrum: Vec<f32>,
    saved: Vec<f32>,
}

impl LtpTools {
    pub fn new() -> Result<Self> {
        Ok(Self {
            dct: Transform::new(1024)?,
            time: vec![0.0; 2048],
            folded: vec![0.0; 1024],
            spectrum: vec![0.0; 1024],
            saved: vec![0.0; 1024],
        })
    }

    /// Forward MDCT of `self.time` (2048 samples) into `self.spectrum`,
    /// scaled by -65536 like FFmpeg's LTP transform:
    /// `X[k] = -65536 * sum x[n] cos(pi/N (n + 1/2 + N/2)(k + 1/2))`.
    ///
    /// The time signal is folded into an `N`-point DCT-IV, which the folded
    /// inverse transform evaluates in reverse order with a `1/(N*32768)`
    /// scale; the input is pre-scaled by an exact power of two to cancel it.
    fn forward_mdct(&mut self) {
        const N: usize = 1024;
        const H: usize = N / 2;
        // -65536 * 1024 * 32768 = -2^41.
        let scale = -(2.0f32.powi(41));
        let x = &self.time;
        for n in 0..H {
            self.folded[n] = (-x[N + H - 1 - n] - x[N + H + n]) * scale;
            self.folded[H + n] = (x[n] - x[N - 1 - n]) * scale;
        }
        self.dct.imdct(&self.folded, &mut self.saved);
        for k in 0..N {
            self.spectrum[k] = self.saved[N - 1 - k];
        }
    }
}

/// Add the long-term prediction of the current frame to its spectrum.
fn apply_ltp(ch: &mut Channel, tools: &mut LtpTools, windows: &WindowSet) {
    if ch.ltp_state.len() != 3072 {
        ch.ltp_state = vec![0.0; 3072];
    }
    let ltp = ch.ics.ltp;
    let count = if ltp.lag < 1024 { ltp.lag + 1024 } else { 2048 };
    for i in 0..count {
        tools.time[i] = ch.ltp_state[i + 2048 - ltp.lag] * ltp.coef;
    }
    tools.time[count..].fill(0.0);
    let sequence = ch.ics.sequence;
    let long = windows.long.get(ch.ics.shape);
    let short = windows.short.get(ch.ics.shape);
    let long_prev = windows.long.get(ch.prev_shape);
    let short_prev = windows.short.get(ch.prev_shape);
    let time = &mut tools.time;
    if sequence != LONG_STOP {
        for i in 0..1024 {
            time[i] *= long_prev[i];
        }
    } else {
        time[..448].fill(0.0);
        for i in 0..128 {
            time[448 + i] *= short_prev[i];
        }
    }
    if sequence != LONG_START {
        for i in 0..1024 {
            time[1024 + i] *= long[1023 - i];
        }
    } else {
        for i in 0..128 {
            time[1472 + i] *= short[127 - i];
        }
        time[1600..].fill(0.0);
    }
    tools.forward_mdct();
    if ch.tns.present {
        tns_filter(&mut tools.spectrum, &ch.ics, &ch.tns, 1024, false);
    }
    let bands = ch.ics.max_sfb.min(LTP_LONG_SFB);
    for sfb in 0..bands {
        if !ltp.used[sfb] {
            continue;
        }
        let start = ch.ics.swb[sfb] as usize;
        let end = (ch.ics.swb[sfb + 1] as usize).min(1024);
        for k in start..end {
            ch.coeffs[k] += tools.spectrum[k];
        }
    }
}

/// Shift the LTP time signal by one frame after the IMDCT of `buf`.
fn update_ltp(ch: &mut Channel, tools: &mut LtpTools, windows: &WindowSet, buf: &[f32]) {
    if ch.ltp_state.len() != 3072 {
        ch.ltp_state = vec![0.0; 3072];
    }
    let long = windows.long.get(ch.ics.shape);
    let short = windows.short.get(ch.ics.shape);
    let saved = &mut tools.saved;
    match ch.ics.sequence {
        EIGHT_SHORT | LONG_START => {
            if ch.ics.sequence == EIGHT_SHORT {
                saved[..448].copy_from_slice(&ch.overlap[..448]);
            } else {
                saved[..448].copy_from_slice(&buf[512..960]);
            }
            for i in 0..64 {
                saved[448 + i] = buf[960 + i] * short[127 - i];
                saved[512 + i] = buf[1023 - i] * short[63 - i];
            }
            saved[576..].fill(0.0);
        }
        _ => {
            for i in 0..512 {
                saved[i] = buf[512 + i] * long[1023 - i];
                saved[512 + i] = buf[1023 - i] * long[511 - i];
            }
        }
    }
    ch.ltp_state.copy_within(1024..2048, 0);
    ch.ltp_state[1024..2048].copy_from_slice(&ch.output[..1024]);
    ch.ltp_state[2048..].copy_from_slice(saved);
}

/// Run TNS and the IMDCT with overlap-add for every channel of an element.
pub fn synthesize_element(
    el: &mut Element,
    transforms: &mut (Transform, Transform),
    windows: &WindowSet,
    m: usize,
    do_imdct: bool,
    buf: &mut [f32],
    out: &mut [f32],
    mut ltp: Option<&mut LtpTools>,
) {
    let h = m / 8;
    let half = m / 2;
    let copy_len = half - h / 2;
    let count = if el.kind == CPE { 2 } else { 1 };
    // FFmpeg gates both channels of a pair on the first one's predictor flag.
    let ltp_gate = el.channels[0].ics.predictor_present;
    for c in 0..count {
        let ch = &mut el.channels[c];
        if let Some(tools) = ltp.as_deref_mut()
            && ltp_gate
            && ch.ics.ltp.present
            && ch.ics.sequence != EIGHT_SHORT
        {
            apply_ltp(ch, tools, windows);
        }
        apply_tns(ch, m);
        if !do_imdct {
            continue;
        }
        let prev_sequence = ch.prev_sequence;
        let prev_shape = ch.prev_shape;
        let sequence = ch.ics.sequence;
        let shape = ch.ics.shape;
        if sequence == EIGHT_SHORT {
            for b in 0..8 {
                transforms
                    .1
                    .imdct(&ch.coeffs[b * h..(b + 1) * h], &mut buf[b * h..(b + 1) * h]);
            }
        } else {
            transforms.0.imdct(&ch.coeffs, buf);
        }
        let prev_long = prev_sequence == ONLY_LONG || prev_sequence == LONG_STOP;
        let cur_long = sequence == ONLY_LONG || sequence == LONG_START;
        if prev_long && cur_long {
            imdct::fmul_window(out, 0, &ch.overlap, buf, windows.long.get(prev_shape), half);
            ch.overlap[..half].copy_from_slice(&buf[half..m]);
        } else {
            out[..copy_len].copy_from_slice(&ch.overlap[..copy_len]);
            if sequence == EIGHT_SHORT {
                debug_assert!(h <= 128);
                let mut temp = [0.0f32; 128];
                let sw_prev = windows.short.get(prev_shape);
                let sw = windows.short.get(shape);
                imdct::fmul_window(out, copy_len, &ch.overlap[copy_len..], buf, sw_prev, h / 2);
                for b in 1..4 {
                    imdct::fmul_window(
                        out,
                        copy_len + b * h,
                        &buf[(b - 1) * h + h / 2..],
                        &buf[b * h..],
                        sw,
                        h / 2,
                    );
                }
                imdct::fmul_window(
                    &mut temp,
                    0,
                    &buf[3 * h + h / 2..],
                    &buf[4 * h..],
                    sw,
                    h / 2,
                );
                out[copy_len + 4 * h..copy_len + 4 * h + h / 2].copy_from_slice(&temp[..h / 2]);
                ch.overlap[..h / 2].copy_from_slice(&temp[h / 2..h]);
                for b in 5..8 {
                    imdct::fmul_window(
                        &mut ch.overlap,
                        h / 2 + (b - 5) * h,
                        &buf[(b - 1) * h + h / 2..],
                        &buf[b * h..],
                        sw,
                        h / 2,
                    );
                }
                ch.overlap[copy_len..copy_len + h / 2].copy_from_slice(&buf[7 * h + h / 2..m]);
            } else {
                imdct::fmul_window(
                    out,
                    copy_len,
                    &ch.overlap[copy_len..],
                    buf,
                    windows.short.get(prev_shape),
                    h / 2,
                );
                out[copy_len + h..m].copy_from_slice(&buf[h / 2..half]);
                ch.overlap[..half].copy_from_slice(&buf[half..m]);
            }
        }
        ch.output.copy_from_slice(out);
        if let Some(tools) = ltp.as_deref_mut() {
            update_ltp(ch, tools, windows, buf);
        }
        ch.prev_sequence = sequence;
        ch.prev_shape = shape;
    }
}

/// ER AAC LD filterbank: a 512-point IMDCT with the sine window, or the
/// low-overlap window (128-sample sine slope) when the previous frame
/// signalled window shape 1.
pub fn synthesize_ld(
    el: &mut Element,
    transform: &mut Transform,
    sine512: &[f32],
    sine128: &[f32],
    buf: &mut [f32],
    out: &mut [f32],
) {
    let count = if el.kind == CPE { 2 } else { 1 };
    for c in 0..count {
        let ch = &mut el.channels[c];
        apply_tns(ch, 512);
        transform.imdct(&ch.coeffs[..512], &mut buf[..512]);
        if ch.prev_shape {
            out[..192].copy_from_slice(&ch.overlap[..192]);
            imdct::fmul_window(out, 192, &ch.overlap[192..], buf, sine128, 64);
            out[320..512].copy_from_slice(&buf[64..256]);
        } else {
            imdct::fmul_window(out, 0, &ch.overlap, buf, sine512, 256);
        }
        ch.overlap[..256].copy_from_slice(&buf[256..512]);
        ch.output[..512].copy_from_slice(&out[..512]);
        ch.prev_sequence = ch.ics.sequence;
        ch.prev_shape = ch.ics.shape;
    }
}

pub fn skip_dse(bits: &mut Bits) -> Result<()> {
    let align = bits.bit()?;
    let mut count = bits.read(8)? as usize;
    if count == 255 {
        count += bits.read(8)? as usize;
    }
    if align {
        bits.align(0)?;
    }
    if bits.bits_left() < count as isize * 8 {
        return Err(Error::Invalid("aac: data stream element overread".into()));
    }
    bits.skip(count * 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ltp_forward_mdct_matches_the_direct_definition() {
        let mut tools = LtpTools::new().unwrap();
        for (n, slot) in tools.time.iter_mut().enumerate() {
            let t = n as f32;
            *slot =
                (t * 0.37).sin() * 1e-3 + (t * t * 1e-4).cos() * 2e-4 + f32::from(n == 3) * 1e-3;
        }
        let input = tools.time.clone();
        tools.forward_mdct();
        let n_half = 1024.0f64;
        let mut peak = 0.0f64;
        let mut worst = 0.0f64;
        for k in (0..1024).step_by(7) {
            let mut sum = 0.0f64;
            for (n, &x) in input.iter().enumerate() {
                let phase = std::f64::consts::PI / n_half
                    * (n as f64 + 0.5 + n_half / 2.0)
                    * (k as f64 + 0.5);
                sum += x as f64 * phase.cos();
            }
            let expected = -65536.0 * sum;
            peak = peak.max(expected.abs());
            worst = worst.max((tools.spectrum[k] as f64 - expected).abs());
        }
        assert!(worst < peak * 1e-5, "worst {worst}, peak {peak}");
    }

    #[test]
    fn predictor_rounding_follows_the_16_bit_mantissa() {
        assert_eq!(trunc16(1.000_123), 1.0);
        assert_eq!(
            round16(f32::from_bits(0x3f80_8000)),
            f32::from_bits(0x3f81_0000)
        );
        assert_eq!(round16(f32::from_bits(0x3f80_7fff)), 1.0);
        // The even variant breaks the tie on mantissa bit 0.
        assert_eq!(even16(f32::from_bits(0x3f80_8000)), 1.0);
        assert_eq!(
            even16(f32::from_bits(0x3f80_8001)),
            f32::from_bits(0x3f81_0000)
        );
    }
}
