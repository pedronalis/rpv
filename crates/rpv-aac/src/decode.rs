//! Raw data block decoding: channel elements, spectral data and the filterbank.

use crate::bits::Bits;
use crate::huffman::{Huffman, Tree};
use crate::imdct::{self, Transform, WindowSet};
use crate::tables::{self, CODEBOOKS, Codebook, TNS_MAPS};
use crate::{CPE, SCE, swb_tables, swb_tables_960};
use rpv_core::{Error, Result};

pub const ONLY_LONG: u8 = 0;
pub const LONG_START: u8 = 1;
pub const EIGHT_SHORT: u8 = 2;
pub const LONG_STOP: u8 = 3;

pub const ZERO_BT: u8 = 0;
pub const NOISE_BT: u8 = 13;
pub const INTENSITY_BT2: u8 = 14;
pub const INTENSITY_BT: u8 = 15;

#[derive(Clone, Copy)]
pub struct Params {
    pub m: usize,
    pub frame_length_short: bool,
    pub sampling_index: usize,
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
        }
    }

    pub fn channel(&mut self, index: usize) -> &mut Channel {
        &mut self.channels[index]
    }

    pub fn channel_ref(&self, index: usize) -> &Channel {
        &self.channels[index]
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
        let (table, num, tns) = if p.frame_length_short {
            swb_tables_960(p.sampling_index)
        } else {
            swb_tables(false, p.sampling_index)
        };
        ch.ics.swb = table.to_vec();
        ch.ics.num_swb = num;
        ch.ics.tns_max_bands = tns;
        ch.ics.predictor_present = bits.bit()?;
        if ch.ics.predictor_present {
            return Err(Error::Invalid("aac: prediction data in AAC-LC".into()));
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
fn decode_tns(ch: &mut Channel, bits: &mut Bits) -> Result<()> {
    let is_short = ch.ics.sequence == EIGHT_SHORT;
    let max_order = if is_short { 7 } else { 12 };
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
    if ch.tns.present {
        decode_tns(ch, bits)?;
    }
    if bits.bit()? {
        decode_gain_control(ch, bits)?;
    }
    decode_spectrum(ch, bits, p, tables, rng)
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
    let mmm = ch.ics.tns_max_bands.min(ch.ics.max_sfb);
    if mmm == 0 {
        return;
    }
    let stride = m / ch.ics.num_windows;
    let swb = &ch.ics.swb;
    for w in 0..ch.ics.num_windows {
        let mut bottom = ch.ics.num_swb;
        for filt in 0..ch.tns.n_filt[w] {
            let top = bottom;
            bottom = top.saturating_sub(ch.tns.length[w][filt] as usize);
            let order = ch.tns.order[w][filt] as usize;
            if order == 0 {
                continue;
            }
            let lpc = compute_lpc(&ch.tns.coef[w][filt], order);
            let start_sfb = bottom.min(mmm);
            let end_sfb = top.min(mmm);
            let mut start = swb[start_sfb] as usize;
            let end = swb[end_sfb] as usize;
            if end <= start {
                continue;
            }
            let size = end - start;
            let inc: isize = if ch.tns.direction[w][filt] {
                start = end - 1;
                -1
            } else {
                1
            };
            start += w * stride;
            for sample in 0..size {
                let pos = (start as isize + sample as isize * inc) as usize;
                let count = sample.min(order);
                for i in 1..=count {
                    let prev = (pos as isize - i as isize * inc) as usize;
                    ch.coeffs[pos] -= ch.coeffs[prev] * lpc[i - 1];
                }
            }
        }
    }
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
) {
    let h = m / 8;
    let half = m / 2;
    let copy_len = half - h / 2;
    let count = if el.kind == CPE { 2 } else { 1 };
    for c in 0..count {
        let ch = &mut el.channels[c];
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
        ch.prev_sequence = sequence;
        ch.prev_shape = shape;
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

/// Skip a fill element, rejecting SBR/PS extension payloads. Returns `true`
/// when the payload carries the libfaac encoder signature, which signals a
/// 1024-sample encoder delay exactly like FFmpeg's decoder does.
pub fn skip_fill(bits: &mut Bits, count: usize) -> Result<bool> {
    if count == 0 {
        return Ok(false);
    }
    let total = count * 8 - 4;
    let extension = bits.read(4)?;
    if extension == 13 || extension == 14 {
        return Err(Error::Unsupported(
            "aac: SBR extension payload (HE-AAC) is not supported".into(),
        ));
    }
    let mut libfaac = false;
    if extension == 0 && total >= 13 + 7 * 8 {
        bits.skip(13)?;
        let bytes = ((total - 13) / 8).min(255);
        let mut signature = Vec::with_capacity(bytes);
        for _ in 0..bytes {
            signature.push(bits.read(8)? as u8);
        }
        libfaac = signature.windows(7).any(|window| window == b"libfaac");

        bits.skip(total - 13 - bytes * 8)?;
    } else {
        bits.skip(total)?;
    }
    Ok(libfaac)
}
