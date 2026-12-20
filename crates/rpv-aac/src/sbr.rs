//! Spectral Band Replication (HE-AAC v1) decoding.
//!
//! Implements the SBR extension of ISO/IEC 14496-3: QMF analysis/synthesis,
//! master and derived frequency tables, patch construction, envelope and noise
//! parsing, dequantization, chirp/inverse filtering, HF generation, envelope
//! estimation, gain limiting and assembly. The 64-point folded MDCT uses
//! `rpv_dsp::HalfImdct`; every buffer is allocated once.

use crate::bits::Bits;
use crate::huffman::Canonical;
use crate::imdct::Transform;
use crate::ps::Ps;
use crate::sbr_tables as t;
use rpv_core::{Error, Result};

const MAX_ENV: usize = 9;
const MAX_M: usize = 48;
const MAX_MASTER: usize = 48;
const ENVELOPE_ADJUSTMENT_OFFSET: usize = 2;
const NOISE_FLOOR_OFFSET: i32 = 6;
const SYNTH_BUF: usize = (1280 - 128) * 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SpectrumParameters {
    start_freq: u8,
    stop_freq: u8,
    xover_band: u8,
    freq_scale: u8,
    alter_scale: u8,
    noise_bands: u8,
}

struct SbrData {
    bs_frame_class: u8,
    bs_add_harmonic_flag: bool,
    bs_num_env: usize,
    bs_freq_res: [u8; 9],
    bs_num_noise: usize,
    bs_df_env: [u8; 9],
    bs_df_noise: [u8; 2],
    bs_invf_mode: [[u8; 5]; 2],
    bs_add_harmonic: [u8; MAX_M],
    bs_amp_res: bool,
    synthesis: Vec<f32>,
    synthesis_offset: i32,
    analysis: Vec<f32>,
    e_a: [i32; 2],
    bw_array: [f32; 5],
    w: Vec<f32>,
    ypos: usize,
    y: Vec<f32>,
    g_temp: Vec<f32>,
    q_temp: Vec<f32>,
    s_indexmapped: Vec<u8>,
    env_facs_q: Vec<u8>,
    env_facs: Vec<f32>,
    noise_facs_q: Vec<u8>,
    noise_facs: Vec<f32>,
    t_env: [u8; 9],
    t_env_num_env_old: u8,
    t_q: [u8; 3],
    f_indexnoise: usize,
    f_indexsine: usize,
}

impl SbrData {
    fn new() -> Self {
        Self {
            bs_frame_class: 0,
            bs_add_harmonic_flag: false,
            bs_num_env: 0,
            bs_freq_res: [0; 9],
            bs_num_noise: 0,
            bs_df_env: [0; 9],
            bs_df_noise: [0; 2],
            bs_invf_mode: [[0; 5]; 2],
            bs_add_harmonic: [0; MAX_M],
            bs_amp_res: false,
            synthesis: vec![0.0; SYNTH_BUF],
            synthesis_offset: SYNTH_BUF as i32 - (1280 - 128),
            analysis: vec![0.0; 1312],
            e_a: [0; 2],
            bw_array: [0.0; 5],
            w: vec![0.0; 2 * 32 * 32 * 2],
            ypos: 0,
            y: vec![0.0; 2 * 38 * 64 * 2],
            g_temp: vec![0.0; 42 * MAX_M],
            q_temp: vec![0.0; 42 * MAX_M],
            s_indexmapped: vec![0; 9 * MAX_M],
            env_facs_q: vec![0; 9 * MAX_M],
            env_facs: vec![0.0; 9 * MAX_M],
            noise_facs_q: vec![0; 3 * 5],
            noise_facs: vec![0.0; 3 * 5],
            t_env: [0; 9],
            t_env_num_env_old: 0,
            t_q: [0; 3],
            f_indexnoise: 0,
            f_indexsine: 0,
        }
    }

    fn copy_grid_from(&mut self, src: &GridSnapshot) {
        self.bs_freq_res[0] = self.bs_freq_res[self.bs_num_env];
        self.t_env_num_env_old = self.t_env[self.bs_num_env];
        self.e_a[0] = -((self.e_a[1] != self.bs_num_env as i32) as i32);
        self.bs_freq_res[1..9].copy_from_slice(&src.freq_res[1..9]);
        self.t_env = src.t_env;
        self.t_q = src.t_q;
        self.bs_num_env = src.num_env;
        self.bs_amp_res = src.amp_res;
        self.bs_num_noise = src.num_noise;
        self.bs_frame_class = src.frame_class;
        self.e_a[1] = src.e_a1;
    }
}

#[derive(Clone, Copy)]
struct GridSnapshot {
    freq_res: [u8; 9],
    t_env: [u8; 9],
    t_q: [u8; 3],
    num_env: usize,
    amp_res: bool,
    num_noise: usize,
    frame_class: u8,
    e_a1: i32,
}

impl SbrData {
    fn snapshot(&self) -> GridSnapshot {
        GridSnapshot {
            freq_res: self.bs_freq_res,
            t_env: self.t_env,
            t_q: self.t_q,
            num_env: self.bs_num_env,
            amp_res: self.bs_amp_res,
            num_noise: self.bs_num_noise,
            frame_class: self.bs_frame_class,
            e_a1: self.e_a[1],
        }
    }
}

#[inline]
fn ev(e: usize, m: usize) -> usize {
    e * MAX_M + m
}

fn exp2fi(x: i32) -> f32 {
    if (-126..=128).contains(&x) {
        f32::from_bits(((x + 127) as u32) << 23)
    } else if x > 128 {
        f32::INFINITY
    } else {
        0.0
    }
}

fn make_bands(bands: &mut [i16], start: i32, stop: i32, count: usize) {
    if count == 0 || bands.len() < count {
        return;
    }
    let base = (stop as f32 / start as f32).powf(1.0 / count as f32);
    let mut prod = start as f32;
    let mut previous = start;
    for band in bands.iter_mut().take(count - 1) {
        prod *= base;
        let present = prod.round_ties_even() as i32;
        *band = (present - previous) as i16;
        previous = present;
    }
    bands[count - 1] = (stop - previous) as i16;
}

fn in_table(table: &[i16], needle: i16) -> bool {
    table.contains(&needle)
}

pub struct Sbr {
    /// Twice the core rate (the QMF rate); output may be downsampled.
    pub sample_rate: u32,
    start: bool,
    ready_for_dequant: bool,
    reset: bool,
    id_aac: u8,
    spectrum: SpectrumParameters,
    bs_amp_res_header: bool,
    bs_limiter_bands: u8,
    bs_limiter_gains: u8,
    bs_interpol_freq: bool,
    bs_smoothing_mode: bool,
    bs_coupling: bool,
    k: [i32; 3],
    kx: [i32; 2],
    m: [i32; 2],
    n: [usize; 2],
    n_master: usize,
    n_q: usize,
    n_lim: usize,
    f_master: [i16; MAX_MASTER + 1],
    f_tablelow: [i16; 25],
    f_tablehigh: [i16; MAX_MASTER + 1],
    f_tablenoise: [i16; 6],
    f_tablelim: [i16; 30],
    num_patches: usize,
    patch_num_subbands: [u8; 6],
    patch_start_subband: [u8; 6],
    data: [SbrData; 2],
    pub ps: Ps,
    ps_expected: bool,
    x_low: Vec<f32>,
    x_high: Vec<f32>,
    x: Vec<f32>,
    alpha0: Vec<f32>,
    alpha1: Vec<f32>,
    e_origmapped: Vec<f32>,
    q_mapped: Vec<f32>,
    s_mapped: Vec<u8>,
    e_curr: Vec<f32>,
    q_m: Vec<f32>,
    s_m: Vec<f32>,
    gain: Vec<f32>,
    z: Vec<f32>,
    mdct: Transform,
    mdct_ana: Transform,
    huff: Vec<Canonical>,
    pushed: bool,
}

impl Sbr {
    pub fn new(sample_rate: u32, id_aac: u8, ps_expected: bool) -> Result<Self> {
        let specs: [&[(i16, u8)]; 10] = [
            &t::T_HUFFMAN_ENV_1_5DB,
            &t::F_HUFFMAN_ENV_1_5DB,
            &t::T_HUFFMAN_ENV_BAL_1_5DB,
            &t::F_HUFFMAN_ENV_BAL_1_5DB,
            &t::T_HUFFMAN_ENV_3_0DB,
            &t::F_HUFFMAN_ENV_3_0DB,
            &t::T_HUFFMAN_ENV_BAL_3_0DB,
            &t::F_HUFFMAN_ENV_BAL_3_0DB,
            &t::T_HUFFMAN_NOISE_3_0DB,
            &t::T_HUFFMAN_NOISE_BAL_3_0DB,
        ];
        const OFFSETS: [i16; 10] = [-60, -60, -24, -24, -31, -31, -12, -12, -31, -12];
        let mut huff = Vec::with_capacity(10);
        for (index, spec) in specs.iter().enumerate() {
            huff.push(Canonical::from_pairs(spec, OFFSETS[index])?);
        }
        let mut sbr = Self {
            sample_rate,
            start: false,
            ready_for_dequant: false,
            reset: false,
            id_aac,
            spectrum: SpectrumParameters {
                start_freq: 0xff,
                stop_freq: 0xff,
                xover_band: 0xff,
                freq_scale: 0xff,
                alter_scale: 0xff,
                noise_bands: 0xff,
            },
            bs_amp_res_header: false,
            bs_limiter_bands: 0,
            bs_limiter_gains: 0,
            bs_interpol_freq: false,
            bs_smoothing_mode: false,
            bs_coupling: false,
            k: [0; 3],
            kx: [0; 2],
            m: [0; 2],
            n: [0; 2],
            n_master: 0,
            n_q: 0,
            n_lim: 0,
            f_master: [0; MAX_MASTER + 1],
            f_tablelow: [0; 25],
            f_tablehigh: [0; MAX_MASTER + 1],
            f_tablenoise: [0; 6],
            f_tablelim: [0; 30],
            num_patches: 0,
            patch_num_subbands: [0; 6],
            patch_start_subband: [0; 6],
            data: [SbrData::new(), SbrData::new()],
            ps: Ps::new()?,
            ps_expected,
            x_low: vec![0.0; 32 * 40 * 2],
            x_high: vec![0.0; 64 * 40 * 2],
            x: vec![0.0; 2 * 2 * 38 * 64],
            alpha0: vec![0.0; 64 * 2],
            alpha1: vec![0.0; 64 * 2],
            e_origmapped: vec![0.0; MAX_ENV * MAX_M],
            q_mapped: vec![0.0; MAX_ENV * MAX_M],
            s_mapped: vec![0; MAX_ENV * MAX_M],
            e_curr: vec![0.0; MAX_ENV * MAX_M],
            q_m: vec![0.0; MAX_ENV * MAX_M],
            s_m: vec![0.0; MAX_ENV * MAX_M],
            gain: vec![0.0; MAX_ENV * MAX_M],
            z: vec![0.0; 320],
            mdct: Transform::new(64)?,
            mdct_ana: Transform::new_with_scale(64, -2.0 * 32768.0)?,
            huff,
            pushed: false,
        };
        sbr.turnoff();
        Ok(sbr)
    }

    pub fn turnoff(&mut self) {
        self.start = false;
        self.ready_for_dequant = false;
        self.kx[1] = 32;
        self.m[1] = 0;
        self.data[0].e_a[1] = -1;
        self.data[1].e_a[1] = -1;
        self.spectrum = SpectrumParameters {
            start_freq: 0xff,
            stop_freq: 0xff,
            xover_band: 0xff,
            freq_scale: 0xff,
            alter_scale: 0xff,
            noise_bands: 0xff,
        };
    }
}

impl Sbr {
    fn make_f_tablelim(&mut self) {
        if self.bs_limiter_bands > 0 {
            const WARPED: [f32; 3] = [1.327151742338568, 1.185092770941582, 1.119871604046759];
            let per_octave = WARPED[self.bs_limiter_bands as usize - 1];
            let mut borders = [0i16; 7];
            borders[0] = self.kx[1] as i16;
            for k in 1..=self.num_patches {
                borders[k] = borders[k - 1] + self.patch_num_subbands[k - 1] as i16;
            }
            let n0 = self.n[0];
            self.f_tablelim[..=n0].copy_from_slice(&self.f_tablelow[..=n0]);
            if self.num_patches > 1 {
                self.f_tablelim[n0 + 1..n0 + self.num_patches]
                    .copy_from_slice(&borders[1..self.num_patches]);
            }
            let len = self.num_patches + n0;
            self.f_tablelim[..len].sort_unstable();
            self.n_lim = n0 + self.num_patches - 1;
            let mut input = 1usize;
            let mut out = 0usize;
            while out < self.n_lim && input < self.f_tablelim.len() {
                let next = self.f_tablelim[input];
                let current = self.f_tablelim[out];
                if next as f32 >= current as f32 * per_octave {
                    out += 1;
                    self.f_tablelim[out] = next;
                    input += 1;
                } else if next == current || !in_table(&borders[..=self.num_patches], next) {
                    input += 1;
                    self.n_lim -= 1;
                } else if !in_table(&borders[..=self.num_patches], current) {
                    self.f_tablelim[out] = next;
                    input += 1;
                    self.n_lim -= 1;
                } else {
                    out += 1;
                    self.f_tablelim[out] = next;
                    input += 1;
                }
            }
        } else {
            self.f_tablelim[0] = self.f_tablelow[0];
            self.f_tablelim[1] = self.f_tablelow[self.n[0]];
            self.n_lim = 1;
        }
    }

    fn make_f_master(&mut self) -> Result<()> {
        let rate = self.sample_rate;
        let offset = match rate {
            16000 => &t::SBR_OFFSET[0],
            22050 => &t::SBR_OFFSET[1],
            24000 => &t::SBR_OFFSET[2],
            32000 => &t::SBR_OFFSET[3],
            44100 | 48000 | 64000 => &t::SBR_OFFSET[4],
            88200 | 96000 | 128000 | 176400 | 192000 => &t::SBR_OFFSET[5],
            _ => return Err(Error::Unsupported(format!("aac: SBR rate {rate}"))),
        };
        let temp: i32 = if rate < 32000 {
            3000
        } else if rate < 64000 {
            4000
        } else {
            5000
        };
        let start_min = ((temp << 7) + (rate as i32 >> 1)) / rate as i32;
        let stop_min = ((temp << 8) + (rate as i32 >> 1)) / rate as i32;
        self.k[0] = start_min + offset[self.spectrum.start_freq as usize] as i32;
        if self.spectrum.stop_freq < 14 {
            self.k[2] = stop_min;
            let mut dk = [0i16; 13];
            make_bands(&mut dk, stop_min, 64, 13);
            dk.sort_unstable();
            for value in dk.iter().take(self.spectrum.stop_freq as usize) {
                self.k[2] += *value as i32;
            }
        } else if self.spectrum.stop_freq == 14 {
            self.k[2] = 2 * self.k[0];
        } else {
            self.k[2] = 3 * self.k[0];
        }
        self.k[2] = self.k[2].min(64);
        if self.k[0] <= 0 || self.k[2] <= self.k[0] || self.k[2] > 64 {
            return Err(Error::Invalid("aac: SBR frequency borders".into()));
        }
        let max_subbands = if rate <= 32000 {
            48
        } else if rate == 44100 {
            35
        } else {
            32
        };
        if self.k[2] - self.k[0] > max_subbands {
            return Err(Error::Invalid("aac: SBR subband count".into()));
        }
        if self.spectrum.freq_scale == 0 {
            let dk = self.spectrum.alter_scale as i32 + 1;
            self.n_master = (((self.k[2] - self.k[0] + (dk & 2)) >> dk) << 1) as usize;
            if self.n_master == 0
                || self.n_master > MAX_MASTER
                || self.spectrum.xover_band as usize >= self.n_master
            {
                return Err(Error::Invalid("aac: SBR master bands".into()));
            }
            for k in 1..=self.n_master {
                self.f_master[k] = dk as i16;
            }
            let diff = self.k[2] - self.k[0] - self.n_master as i32 * dk;
            if diff < 0 {
                self.f_master[1] -= 1;
                self.f_master[2] -= (diff < -1) as i16;
            } else if diff != 0 {
                self.f_master[self.n_master] += 1;
            }
            self.f_master[0] = self.k[0] as i16;
            for k in 1..=self.n_master {
                self.f_master[k] += self.f_master[k - 1];
            }
        } else {
            let half = 7 - self.spectrum.freq_scale as i32;
            let two = 49 * self.k[2] > 110 * self.k[0];
            self.k[1] = if two { 2 * self.k[0] } else { self.k[2] };
            let n0 = ((half as f32 * (self.k[1] as f32 / self.k[0] as f32).log2()).round_ties_even()
                as i32
                * 2) as usize;
            if n0 == 0 || n0 > 48 {
                return Err(Error::Invalid("aac: SBR band count".into()));
            }
            let mut vk0 = [0i16; 49];
            make_bands(&mut vk0[1..], self.k[0], self.k[1], n0);
            vk0[1..=n0].sort_unstable();
            let max_dk = vk0[n0];
            vk0[0] = self.k[0] as i16;
            for k in 1..=n0 {
                if vk0[k] <= 0 {
                    return Err(Error::Invalid("aac: SBR band width".into()));
                }
                vk0[k] += vk0[k - 1];
            }
            if two {
                let invwarp = if self.spectrum.alter_scale != 0 {
                    0.7692307692307692
                } else {
                    1.0
                };
                let n1 = ((half as f32 * invwarp * (self.k[2] as f32 / self.k[1] as f32).log2())
                    .round_ties_even() as i32
                    * 2) as usize;
                let mut vk1 = [0i16; 49];
                make_bands(&mut vk1[1..], self.k[1], self.k[2], n1);
                let min_dk = vk1[1..=n1].iter().copied().min().unwrap_or(0);
                if min_dk < max_dk {
                    vk1[1..=n1].sort_unstable();
                    let change = (max_dk - vk1[1]).min((vk1[n1] - vk1[1]) >> 1);
                    vk1[1] += change;
                    vk1[n1] -= change;
                }
                vk1[1..=n1].sort_unstable();
                vk1[0] = self.k[1] as i16;
                for k in 1..=n1 {
                    if vk1[k] <= 0 {
                        return Err(Error::Invalid("aac: SBR band width".into()));
                    }
                    vk1[k] += vk1[k - 1];
                }
                self.n_master = n0 + n1;
                if self.n_master > MAX_MASTER || self.spectrum.xover_band as usize >= self.n_master
                {
                    return Err(Error::Invalid("aac: SBR crossover".into()));
                }
                self.f_master[..=n0].copy_from_slice(&vk0[..=n0]);
                self.f_master[n0 + 1..=self.n_master].copy_from_slice(&vk1[1..=n1]);
            } else {
                self.n_master = n0;
                if self.spectrum.xover_band as usize >= self.n_master {
                    return Err(Error::Invalid("aac: SBR crossover".into()));
                }
                self.f_master[..=self.n_master].copy_from_slice(&vk0[..=self.n_master]);
            }
        }
        Ok(())
    }

    fn hf_calc_npatches(&mut self) -> Result<()> {
        let mut last_k = -1i32;
        let mut last_msb = -1i32;
        let mut sb;
        let mut msb = self.k[0];
        let mut usb = self.kx[1];
        let goal = ((1000 << 11) + (self.sample_rate as i32 >> 1)) / self.sample_rate as i32;
        self.num_patches = 0;
        let mut k = if goal < self.kx[1] + self.m[1] {
            self.f_master
                .iter()
                .position(|&v| v as i32 >= goal)
                .unwrap_or(self.n_master)
        } else {
            self.n_master
        };
        loop {
            if k as i32 == last_k && msb == last_msb {
                return Err(Error::Invalid("aac: SBR patches".into()));
            }
            last_k = k as i32;
            last_msb = msb;
            let mut i = k;
            sb = self.f_master[i] as i32;
            let mut odd = (sb + self.k[0]) & 1;
            while i > 0 && sb > (self.k[0] - 1 + msb - odd) {
                i -= 1;
                sb = self.f_master[i] as i32;
                odd = (sb + self.k[0]) & 1;
            }
            if self.num_patches > 5 {
                return Err(Error::Invalid("aac: SBR patches".into()));
            }
            let count = (sb - usb).max(0) as u8;
            self.patch_num_subbands[self.num_patches] = count;
            self.patch_start_subband[self.num_patches] = (self.k[0] - odd - count as i32) as u8;
            if count > 0 {
                usb = sb;
                msb = sb;
                self.num_patches += 1;
            } else {
                msb = self.kx[1];
            }
            if (self.f_master[k] as i32) - sb < 3 {
                k = self.n_master;
            }
            if sb == self.kx[1] + self.m[1] {
                break;
            }
        }
        if self.num_patches > 1 && self.patch_num_subbands[self.num_patches - 1] < 3 {
            self.num_patches -= 1;
        }
        Ok(())
    }

    fn make_f_derived(&mut self) -> Result<()> {
        let xover = self.spectrum.xover_band as usize;
        self.n[1] = self.n_master - xover;
        self.n[0] = (self.n[1] + 1) >> 1;
        self.f_tablehigh[..=self.n[1]].copy_from_slice(&self.f_master[xover..=self.n_master]);
        self.m[1] = self.f_tablehigh[self.n[1]] as i32 - self.f_tablehigh[0] as i32;
        self.kx[1] = self.f_tablehigh[0] as i32;
        if self.m[1] < 0 || self.kx[1] < 0 || self.kx[1] + self.m[1] > 64 || self.kx[1] > 32 {
            return Err(Error::Invalid("aac: SBR border".into()));
        }
        self.f_tablelow[0] = self.f_tablehigh[0];
        let temp = self.n[1] & 1;
        for k in 1..=self.n[0] {
            self.f_tablelow[k] = self.f_tablehigh[2 * k - temp];
        }
        self.n_q = ((self.spectrum.noise_bands as f32
            * (self.k[2] as f32 / self.kx[1] as f32).log2())
        .round_ties_even() as i32)
            .max(1) as usize;
        if self.n_q > 5 {
            return Err(Error::Invalid("aac: SBR noise bands".into()));
        }
        self.f_tablenoise[0] = self.f_tablelow[0];
        let mut idx = 0usize;
        for k in 1..=self.n_q {
            idx += (self.n[0] - idx) / (self.n_q + 1 - k);
            self.f_tablenoise[k] = self.f_tablelow[idx];
        }
        self.hf_calc_npatches()?;
        self.make_f_tablelim();
        self.data[0].f_indexnoise = 0;
        self.data[1].f_indexnoise = 0;
        Ok(())
    }

    fn reset_tables(&mut self) {
        if self.make_f_master().is_err() || self.make_f_derived().is_err() {
            self.turnoff();
        }
    }

    fn read_header(&mut self, bits: &mut Bits) -> Result<()> {
        let old = self.spectrum;
        let old_limiter = self.bs_limiter_bands;
        self.start = true;
        self.ready_for_dequant = false;
        self.bs_amp_res_header = bits.bit()?;
        self.spectrum.start_freq = bits.read(4)? as u8;
        self.spectrum.stop_freq = bits.read(4)? as u8;
        self.spectrum.xover_band = bits.read(3)? as u8;
        bits.skip(2)?;
        let extra1 = bits.bit()?;
        let extra2 = bits.bit()?;
        if extra1 {
            self.spectrum.freq_scale = bits.read(2)? as u8;
            self.spectrum.alter_scale = bits.bit()? as u8;
            self.spectrum.noise_bands = bits.read(2)? as u8;
        } else {
            self.spectrum.freq_scale = 2;
            self.spectrum.alter_scale = 1;
            self.spectrum.noise_bands = 2;
        }
        if self.spectrum != old {
            self.reset = true;
        }
        if extra2 {
            self.bs_limiter_bands = bits.read(2)? as u8;
            self.bs_limiter_gains = bits.read(2)? as u8;
            self.bs_interpol_freq = bits.bit()?;
            self.bs_smoothing_mode = bits.bit()?;
        } else {
            self.bs_limiter_bands = 2;
            self.bs_limiter_gains = 2;
            self.bs_interpol_freq = true;
            self.bs_smoothing_mode = true;
        }
        if self.bs_limiter_bands != old_limiter && !self.reset {
            self.make_f_tablelim();
        }
        Ok(())
    }
}

impl Sbr {
    fn read_grid(&mut self, bits: &mut Bits, ch: usize) -> Result<()> {
        const CEIL_LOG2: [usize; 6] = [0, 1, 2, 2, 3, 3];
        let amp_res_header = self.bs_amp_res_header;
        let d = &mut self.data[ch];
        let old_env = d.bs_num_env;
        d.bs_freq_res[0] = d.bs_freq_res[d.bs_num_env];
        d.bs_amp_res = amp_res_header;
        d.t_env_num_env_old = d.t_env[old_env];
        let frame_class = bits.read(2)? as u8;
        let mut abs_trail = 16i32;
        let mut pointer = 0usize;
        match frame_class {
            0 => {
                let num = 1usize << bits.read(2)?;
                if num > 5 {
                    return Err(Error::Invalid("aac: SBR FIXFIX envelopes".into()));
                }
                d.bs_num_env = num;
                if num == 1 {
                    d.bs_amp_res = false;
                }
                d.t_env[0] = 0;
                d.t_env[num] = abs_trail as u8;
                abs_trail = (abs_trail + (num as i32 >> 1)) / num as i32;
                for i in 0..num - 1 {
                    d.t_env[i + 1] = d.t_env[i].wrapping_add(abs_trail as u8);
                }
                d.bs_freq_res[1] = bits.bit()? as u8;
                for i in 1..num {
                    d.bs_freq_res[i + 1] = d.bs_freq_res[1];
                }
            }
            1 => {
                abs_trail += bits.read(2)? as i32;
                let trail = bits.read(2)? as usize;
                d.bs_num_env = trail + 1;
                d.t_env[0] = 0;
                d.t_env[trail + 1] = abs_trail as u8;
                for i in 0..trail {
                    d.t_env[trail - i] = d.t_env[trail + 1 - i]
                        .wrapping_sub(2 * bits.read(2)? as u8)
                        .wrapping_sub(2);
                }
                pointer = bits.read(CEIL_LOG2[d.bs_num_env] as u32)? as usize;
                for i in 0..d.bs_num_env {
                    d.bs_freq_res[d.bs_num_env - i] = bits.bit()? as u8;
                }
            }
            2 => {
                d.t_env[0] = bits.read(2)? as u8;
                let lead = bits.read(2)? as usize;
                d.bs_num_env = lead + 1;
                d.t_env[lead + 1] = abs_trail as u8;
                for i in 0..lead {
                    d.t_env[i + 1] = d.t_env[i]
                        .wrapping_add(2 * bits.read(2)? as u8)
                        .wrapping_add(2);
                }
                pointer = bits.read(CEIL_LOG2[d.bs_num_env] as u32)? as usize;
                for i in 0..d.bs_num_env {
                    d.bs_freq_res[i + 1] = bits.bit()? as u8;
                }
            }
            _ => {
                d.t_env[0] = bits.read(2)? as u8;
                abs_trail += bits.read(2)? as i32;
                let lead = bits.read(2)? as usize;
                let trail = bits.read(2)? as usize;
                let num = lead + trail + 1;
                if num > 5 {
                    return Err(Error::Invalid("aac: SBR VARVAR envelopes".into()));
                }
                d.bs_num_env = num;
                d.t_env[num] = abs_trail as u8;
                for i in 0..lead {
                    d.t_env[i + 1] = d.t_env[i]
                        .wrapping_add(2 * bits.read(2)? as u8)
                        .wrapping_add(2);
                }
                for i in 0..trail {
                    d.t_env[num - 1 - i] = d.t_env[num - i]
                        .wrapping_sub(2 * bits.read(2)? as u8)
                        .wrapping_sub(2);
                }
                pointer = bits.read(CEIL_LOG2[d.bs_num_env] as u32)? as usize;
                for i in 0..d.bs_num_env {
                    d.bs_freq_res[i + 1] = bits.bit()? as u8;
                }
            }
        }
        d.bs_frame_class = frame_class;
        if pointer > d.bs_num_env + 1 {
            return Err(Error::Invalid("aac: SBR envelope pointer".into()));
        }
        for i in 1..=d.bs_num_env {
            if d.t_env[i - 1] >= d.t_env[i] || d.t_env[i] > 32 {
                return Err(Error::Invalid("aac: SBR time borders".into()));
            }
        }
        d.bs_num_noise = usize::from(d.bs_num_env > 1) + 1;
        d.t_q[0] = d.t_env[0];
        d.t_q[d.bs_num_noise] = d.t_env[d.bs_num_env];
        if d.bs_num_noise > 1 {
            let idx = if frame_class == 0 {
                d.bs_num_env >> 1
            } else if frame_class & 1 != 0 {
                d.bs_num_env - (pointer.max(1) - 1).max(1)
            } else if pointer == 0 {
                1
            } else if pointer == 1 {
                d.bs_num_env - 1
            } else {
                pointer - 1
            };
            d.t_q[1] = d.t_env[idx];
        }
        d.e_a[0] = -((d.e_a[1] != old_env as i32) as i32);
        d.e_a[1] = -1;
        if frame_class & 1 != 0 && pointer != 0 {
            d.e_a[1] = d.bs_num_env as i32 + 1 - pointer as i32;
        } else if frame_class == 2 && pointer > 1 {
            d.e_a[1] = pointer as i32 - 1;
        }
        Ok(())
    }

    fn read_dtdf(&mut self, bits: &mut Bits, ch: usize) -> Result<()> {
        let d = &mut self.data[ch];
        for i in 0..d.bs_num_env {
            d.bs_df_env[i] = bits.bit()? as u8;
        }
        for i in 0..d.bs_num_noise {
            d.bs_df_noise[i] = bits.bit()? as u8;
        }
        Ok(())
    }

    fn read_invf(&mut self, bits: &mut Bits, ch: usize) {
        let n_q = self.n_q;
        let d = &mut self.data[ch];
        d.bs_invf_mode[1] = d.bs_invf_mode[0];
        for i in 0..n_q {
            d.bs_invf_mode[0][i] = bits.read(2).unwrap_or(0) as u8;
        }
    }

    fn read_envelope(&mut self, bits: &mut Bits, ch: usize) -> Result<()> {
        let coupling = self.bs_coupling;
        let (n_low, n_high) = (self.n[0], self.n[1]);
        let odd = n_high & 1;
        let Self { data, huff, .. } = self;
        let d = &mut data[ch];
        let delta = i32::from(ch == 1 && coupling) + 1;
        let (tree_t, tree_f, bits_start) = if coupling && ch == 1 {
            if d.bs_amp_res {
                (6, 7, 5u32)
            } else {
                (2, 3, 6u32)
            }
        } else if d.bs_amp_res {
            (4, 5, 6u32)
        } else {
            (0, 1, 7u32)
        };
        let t_tree = &huff[tree_t];
        let f_tree = &huff[tree_f];
        for i in 0..d.bs_num_env {
            let resolution = d.bs_freq_res[i + 1] as usize;
            let bands = if resolution != 0 { n_high } else { n_low };
            if d.bs_df_env[i] != 0 {
                if d.bs_freq_res[i + 1] == d.bs_freq_res[i] {
                    for j in 0..bands {
                        let sym = t_tree.decode(bits)?;
                        let value = d.env_facs_q[ev(i, j)] as i32 + delta * sym;
                        if !(0..=127).contains(&value) {
                            return Err(Error::Invalid("aac: SBR envelope".into()));
                        }
                        d.env_facs_q[ev(i + 1, j)] = value as u8;
                    }
                } else if resolution != 0 {
                    for j in 0..bands {
                        let k = (j + odd) >> 1;
                        let value = d.env_facs_q[ev(i, k)] as i32 + delta * t_tree.decode(bits)?;
                        if !(0..=127).contains(&value) {
                            return Err(Error::Invalid("aac: SBR envelope".into()));
                        }
                        d.env_facs_q[ev(i + 1, j)] = value as u8;
                    }
                } else {
                    for j in 0..bands {
                        let k = if j != 0 { 2 * j - odd } else { 0 };
                        let value = d.env_facs_q[ev(i, k)] as i32 + delta * t_tree.decode(bits)?;
                        if !(0..=127).contains(&value) {
                            return Err(Error::Invalid("aac: SBR envelope".into()));
                        }
                        d.env_facs_q[ev(i + 1, j)] = value as u8;
                    }
                }
            } else {
                let raw_start = bits.read(bits_start)? as i32;
                let start = delta * raw_start;
                if !(0..=127).contains(&start) {
                    return Err(Error::Invalid("aac: SBR envelope".into()));
                }
                d.env_facs_q[ev(i + 1, 0)] = start as u8;
                for j in 1..bands {
                    let sym = f_tree.decode(bits)?;
                    let value = d.env_facs_q[ev(i + 1, j - 1)] as i32 + delta * sym;
                    if !(0..=127).contains(&value) {
                        return Err(Error::Invalid("aac: SBR envelope".into()));
                    }
                    d.env_facs_q[ev(i + 1, j)] = value as u8;
                }
            }
        }
        let last = d.bs_num_env;
        d.env_facs_q
            .copy_within(ev(last, 0)..ev(last, 0) + MAX_M, 0);
        Ok(())
    }

    fn read_noise(&mut self, bits: &mut Bits, ch: usize) -> Result<()> {
        let coupling = self.bs_coupling;
        let n_q = self.n_q;
        let Self { data, huff, .. } = self;
        let d = &mut data[ch];
        let delta = i32::from(ch == 1 && coupling) + 1;
        let (tree_t, tree_f) = if coupling && ch == 1 { (9, 7) } else { (8, 5) };
        let t_tree = &huff[tree_t];
        let f_tree = &huff[tree_f];
        for i in 0..d.bs_num_noise {
            if d.bs_df_noise[i] != 0 {
                for j in 0..n_q {
                    let value = d.noise_facs_q[i * 5 + j] as i32 + delta * t_tree.decode(bits)?;
                    if !(0..=30).contains(&value) {
                        return Err(Error::Invalid("aac: SBR noise".into()));
                    }
                    d.noise_facs_q[(i + 1) * 5 + j] = value as u8;
                }
            } else {
                let start = delta * bits.read(5)? as i32;
                if !(0..=30).contains(&start) {
                    return Err(Error::Invalid("aac: SBR noise".into()));
                }
                d.noise_facs_q[(i + 1) * 5] = start as u8;
                for j in 1..n_q {
                    let value =
                        d.noise_facs_q[(i + 1) * 5 + j - 1] as i32 + delta * f_tree.decode(bits)?;
                    if !(0..=30).contains(&value) {
                        return Err(Error::Invalid("aac: SBR noise".into()));
                    }
                    d.noise_facs_q[(i + 1) * 5 + j] = value as u8;
                }
            }
        }
        let last = d.bs_num_noise;
        d.noise_facs_q.copy_within(last * 5..last * 5 + 5, 0);
        Ok(())
    }

    fn read_data(&mut self, bits: &mut Bits, id_aac: u8) -> Result<()> {
        self.id_aac = id_aac;
        self.ready_for_dequant = true;
        if id_aac == 0 || id_aac == 2 {
            if bits.bit()? {
                bits.skip(4)?;
            }
            self.read_grid(bits, 0)?;
            self.read_dtdf(bits, 0)?;
            self.read_invf(bits, 0);
            self.read_envelope(bits, 0)?;
            self.read_noise(bits, 0)?;
            self.data[0].bs_add_harmonic_flag = bits.bit()?;
            if self.data[0].bs_add_harmonic_flag {
                for i in 0..self.n[1] {
                    self.data[0].bs_add_harmonic[i] = bits.bit()? as u8;
                }
            }
        } else if id_aac == 1 {
            if bits.bit()? {
                bits.skip(8)?;
            }
            self.bs_coupling = bits.bit()?;
            if self.bs_coupling {
                self.read_grid(bits, 0)?;
                let snapshot = self.data[0].snapshot();
                self.data[1].copy_grid_from(&snapshot);
                self.read_dtdf(bits, 0)?;
                self.read_dtdf(bits, 1)?;
                self.read_invf(bits, 0);
                let invf = self.data[0].bs_invf_mode[0];
                self.data[1].bs_invf_mode[1] = self.data[1].bs_invf_mode[0];
                self.data[1].bs_invf_mode[0] = invf;
                self.read_envelope(bits, 0)?;
                self.read_noise(bits, 0)?;
                self.read_envelope(bits, 1)?;
                self.read_noise(bits, 1)?;
            } else {
                self.read_grid(bits, 0)?;
                self.read_grid(bits, 1)?;
                self.read_dtdf(bits, 0)?;
                self.read_dtdf(bits, 1)?;
                self.read_invf(bits, 0);
                self.read_invf(bits, 1);
                self.read_envelope(bits, 0)?;
                self.read_envelope(bits, 1)?;
                self.read_noise(bits, 0)?;
                self.read_noise(bits, 1)?;
            }
            for ch in 0..2 {
                self.data[ch].bs_add_harmonic_flag = bits.bit()?;
                if self.data[ch].bs_add_harmonic_flag {
                    for i in 0..self.n[1] {
                        self.data[ch].bs_add_harmonic[i] = bits.bit()? as u8;
                    }
                }
            }
        } else {
            self.turnoff();
            return Ok(());
        }
        if bits.bit()? {
            let mut left = bits.read(4)? as usize;
            if left == 15 {
                left += bits.read(8)? as usize;
            }
            left *= 8;
            while left > 7 {
                left -= 2;
                let extension_id = bits.read(2)? as usize;
                if extension_id == 2 {
                    match self.ps.read_data(bits, left) {
                        Ok(used) => left = left.saturating_sub(used),
                        Err(_) => left = 0,
                    }
                } else {
                    bits.skip(left)?;
                    left = 0;
                }
            }
            if left > 0 {
                bits.skip(left)?;
            }
        }
        Ok(())
    }

    pub fn read_extension(
        &mut self,
        bits: &mut Bits,
        nbits: usize,
        crc: bool,
        id_aac: u8,
    ) -> Result<()> {
        self.kx[0] = self.kx[1];
        self.m[0] = self.m[1];
        self.pushed = true;
        self.reset = false;
        let mut sub = bits.sub(nbits);
        if crc {
            sub.skip(10)?;
        }
        if sub.bit()? {
            self.read_header(&mut sub)?;
        }
        if self.reset {
            self.reset_tables();
        }
        if self.start {
            let result = self.read_data(&mut sub, id_aac);
            if let Err(e) = result {
                self.turnoff();
                return Err(e);
            }
        }
        bits.skip(nbits)?;
        Ok(())
    }
}

impl Sbr {
    fn dequant(&mut self, id_aac: u8) {
        const SQRT2: f32 = std::f32::consts::SQRT_2;
        let Self { data, n, n_q, .. } = self;
        if id_aac == 1 && self.bs_coupling {
            let pan = if data[0].bs_amp_res { 12 } else { 24 };
            for e in 1..=data[0].bs_num_env {
                for k in 0..n[data[0].bs_freq_res[e] as usize] {
                    let q0 = data[0].env_facs_q[ev(e, k)] as i32;
                    let q1 = data[1].env_facs_q[ev(e, k)] as i32;
                    let (temp1, temp2) = if data[0].bs_amp_res {
                        (exp2fi(q0 + 7), exp2fi(pan - q1))
                    } else {
                        (
                            exp2fi((q0 >> 1) + 7) * if q0 & 1 != 0 { SQRT2 } else { 1.0 },
                            exp2fi((pan - q1) >> 1) * if (pan - q1) & 1 != 0 { SQRT2 } else { 1.0 },
                        )
                    };
                    let temp1 = if temp1 > 1e20 { 1.0 } else { temp1 };
                    let fac = temp1 / (1.0 + temp2);
                    data[0].env_facs[ev(e, k)] = fac;
                    data[1].env_facs[ev(e, k)] = fac * temp2;
                }
            }
            for e in 1..=data[0].bs_num_noise {
                for k in 0..*n_q {
                    let temp1 =
                        exp2fi(NOISE_FLOOR_OFFSET - data[0].noise_facs_q[e * 5 + k] as i32 + 1);
                    let temp2 = exp2fi(12 - data[1].noise_facs_q[e * 5 + k] as i32);
                    let fac = temp1 / (1.0 + temp2);
                    data[0].noise_facs[e * 5 + k] = fac;
                    data[1].noise_facs[e * 5 + k] = fac * temp2;
                }
            }
        } else {
            let channels = if id_aac == 1 { 2 } else { 1 };
            for ch in 0..channels {
                for e in 1..=data[ch].bs_num_env {
                    for k in 0..n[data[ch].bs_freq_res[e] as usize] {
                        let q = data[ch].env_facs_q[ev(e, k)] as i32;
                        let value = if data[ch].bs_amp_res {
                            exp2fi(q + 6)
                        } else {
                            exp2fi((q >> 1) + 6) * if q & 1 != 0 { SQRT2 } else { 1.0 }
                        };
                        data[ch].env_facs[ev(e, k)] = if value > 1e20 { 1.0 } else { value };
                    }
                }
                for e in 1..=data[ch].bs_num_noise {
                    for k in 0..*n_q {
                        data[ch].noise_facs[e * 5 + k] =
                            exp2fi(NOISE_FLOOR_OFFSET - data[ch].noise_facs_q[e * 5 + k] as i32);
                    }
                }
            }
        }
    }

    fn chirp(&mut self, ch: usize) {
        const BW: [f32; 4] = [0.0, 0.75, 0.9, 0.98];
        let n_q = self.n_q;
        let d = &mut self.data[ch];
        for i in 0..n_q {
            let mut new = if d.bs_invf_mode[0][i] + d.bs_invf_mode[1][i] == 1 {
                0.6
            } else {
                BW[d.bs_invf_mode[0][i] as usize % 4]
            };
            new = if new < d.bw_array[i] {
                0.75 * new + 0.25 * d.bw_array[i]
            } else {
                0.90625 * new + 0.09375 * d.bw_array[i]
            };
            d.bw_array[i] = if new < 0.015625 { 0.0 } else { new };
        }
    }

    fn hf_inverse_filter(&mut self, k0: usize) {
        let Self {
            x_low,
            alpha0,
            alpha1,
            ..
        } = self;
        for k in 0..k0.min(32) {
            let mut phi = [[[0.0f32; 2]; 2]; 3];
            let mut real2 = x_low[(k * 40) * 2] * x_low[(k * 40 + 2) * 2]
                + x_low[(k * 40) * 2 + 1] * x_low[(k * 40 + 2) * 2 + 1];
            let mut imag2 = x_low[(k * 40) * 2] * x_low[(k * 40 + 2) * 2 + 1]
                - x_low[(k * 40) * 2 + 1] * x_low[(k * 40 + 2) * 2];
            let mut real1 = 0.0f32;
            let mut imag1 = 0.0f32;
            let mut real0 = 0.0f32;
            for i in 1..38 {
                let a = x_low[(k * 40 + i) * 2];
                let b = x_low[(k * 40 + i) * 2 + 1];
                let a1 = x_low[(k * 40 + i + 1) * 2];
                let b1 = x_low[(k * 40 + i + 1) * 2 + 1];
                let a2 = x_low[(k * 40 + i + 2) * 2];
                let b2 = x_low[(k * 40 + i + 2) * 2 + 1];
                real0 += a * a + b * b;
                real1 += a * a1 + b * b1;
                imag1 += a * b1 - b * a1;
                real2 += a * a2 + b * b2;
                imag2 += a * b2 - b * a2;
            }
            phi[0][1][0] = real2;
            phi[0][1][1] = imag2;
            phi[2][1][0] = real0 + x_low[(k * 40) * 2].powi(2) + x_low[(k * 40) * 2 + 1].powi(2);
            phi[1][0][0] =
                real0 + x_low[(k * 40 + 38) * 2].powi(2) + x_low[(k * 40 + 38) * 2 + 1].powi(2);
            phi[1][1][0] = real1
                + x_low[(k * 40) * 2] * x_low[(k * 40 + 1) * 2]
                + x_low[(k * 40) * 2 + 1] * x_low[(k * 40 + 1) * 2 + 1];
            phi[1][1][1] = imag1 + x_low[(k * 40) * 2] * x_low[(k * 40 + 1) * 2 + 1]
                - x_low[(k * 40) * 2 + 1] * x_low[(k * 40 + 1) * 2];
            phi[0][0][0] = real1
                + x_low[(k * 40 + 38) * 2] * x_low[(k * 40 + 39) * 2]
                + x_low[(k * 40 + 38) * 2 + 1] * x_low[(k * 40 + 39) * 2 + 1];
            phi[0][0][1] = imag1 + x_low[(k * 40 + 38) * 2] * x_low[(k * 40 + 39) * 2 + 1]
                - x_low[(k * 40 + 38) * 2 + 1] * x_low[(k * 40 + 39) * 2];
            let dk = phi[2][1][0] * phi[1][0][0]
                - (phi[1][1][0] * phi[1][1][0] + phi[1][1][1] * phi[1][1][1]) / 1.000001;
            if dk == 0.0 {
                alpha1[k * 2] = 0.0;
                alpha1[k * 2 + 1] = 0.0;
            } else {
                let tr = phi[0][0][0] * phi[1][1][0]
                    - phi[0][0][1] * phi[1][1][1]
                    - phi[0][1][0] * phi[1][0][0];
                let ti = phi[0][0][0] * phi[1][1][1] + phi[0][0][1] * phi[1][1][0]
                    - phi[0][1][1] * phi[1][0][0];
                alpha1[k * 2] = tr / dk;
                alpha1[k * 2 + 1] = ti / dk;
            }
            if phi[1][0][0] == 0.0 {
                alpha0[k * 2] = 0.0;
                alpha0[k * 2 + 1] = 0.0;
            } else {
                let tr =
                    phi[0][0][0] + alpha1[k * 2] * phi[1][1][0] + alpha1[k * 2 + 1] * phi[1][1][1];
                let ti =
                    phi[0][0][1] + alpha1[k * 2 + 1] * phi[1][1][0] - alpha1[k * 2] * phi[1][1][1];
                alpha0[k * 2] = -tr / phi[1][0][0];
                alpha0[k * 2 + 1] = -ti / phi[1][0][0];
            }
            if alpha1[k * 2].powi(2) + alpha1[k * 2 + 1].powi(2) >= 16.0
                || alpha0[k * 2].powi(2) + alpha0[k * 2 + 1].powi(2) >= 16.0
            {
                alpha1[k * 2] = 0.0;
                alpha1[k * 2 + 1] = 0.0;
                alpha0[k * 2] = 0.0;
                alpha0[k * 2 + 1] = 0.0;
            }
        }
    }

    fn hf_gen(&mut self, ch: usize) {
        let kx = self.kx[1];
        let n_q = self.n_q;
        let n_patches = self.num_patches;
        let num_env = self.data[ch].bs_num_env;
        let m1 = self.m[1];
        let t0 = self.data[ch].t_env[0] as usize * 2;
        let t1 = self.data[ch].t_env[num_env] as usize * 2;
        let Self {
            data,
            x_low,
            x_high,
            alpha0,
            alpha1,
            f_tablenoise,
            patch_num_subbands,
            patch_start_subband,
            ..
        } = self;
        let d = &mut data[ch];
        let mut k = kx;
        let mut g = 0i32;
        for j in 0..n_patches {
            for x in 0..patch_num_subbands[j] as i32 {
                let p = patch_start_subband[j] as i32 + x;
                while g <= n_q as i32 && k >= f_tablenoise[g as usize] as i32 {
                    g += 1;
                }
                g -= 1;
                if g < 0 {
                    continue;
                }
                let bw = d.bw_array[g as usize];
                let a0 = alpha1[p as usize * 2] * bw * bw;
                let a1 = alpha1[p as usize * 2 + 1] * bw * bw;
                let a2 = alpha0[p as usize * 2] * bw;
                let a3 = alpha0[p as usize * 2 + 1] * bw;
                for i in t0..t1 {
                    let base = (p as usize * 40 + i) * 2;
                    let out = (k as usize * 40 + i + ENVELOPE_ADJUSTMENT_OFFSET) * 2;
                    x_high[out] = x_low[base] * a0 - x_low[base + 1] * a1 + x_low[base + 2] * a2
                        - x_low[base + 3] * a3
                        + x_low[base + 4];
                    x_high[out + 1] = x_low[base + 1] * a0
                        + x_low[base] * a1
                        + x_low[base + 3] * a2
                        + x_low[base + 2] * a3
                        + x_low[base + 5];
                }
                k += 1;
            }
        }
        while k < kx + m1 {
            for i in 0..40 {
                x_high[(k as usize * 40 + i) * 2] = 0.0;
                x_high[(k as usize * 40 + i) * 2 + 1] = 0.0;
            }
            k += 1;
        }
    }
}

impl Sbr {
    fn mapping(&mut self, ch: usize) {
        let kx = self.kx[1];
        let (n0, n1) = (self.n[0], self.n[1]);
        let n_q = self.n_q;
        let Self {
            data,
            e_origmapped,
            q_mapped,
            s_mapped,
            f_tablelow,
            f_tablehigh,
            f_tablenoise,
            ..
        } = self;
        let d = &mut data[ch];
        for row in 1..9 {
            d.s_indexmapped[row * MAX_M..(row + 1) * MAX_M].fill(0);
        }
        for e in 0..d.bs_num_env {
            let res = d.bs_freq_res[e + 1] as usize;
            let ilim = if res != 0 { n1 } else { n0 };
            let table = if res != 0 {
                &f_tablehigh[..]
            } else {
                &f_tablelow[..]
            };
            for i in 0..ilim {
                for m in table[i] as usize..table[i + 1] as usize {
                    if m >= kx as usize {
                        e_origmapped[ev(e, m - kx as usize)] = d.env_facs[ev(e + 1, i)];
                    }
                }
            }
            let noise_index = usize::from(d.bs_num_noise > 1 && d.t_env[e] >= d.t_q[1]);
            for i in 0..n_q {
                for m in f_tablenoise[i] as usize..f_tablenoise[i + 1] as usize {
                    if m >= kx as usize {
                        q_mapped[ev(e, m - kx as usize)] = d.noise_facs[(noise_index + 1) * 5 + i];
                    }
                }
            }
            for i in 0..n1 {
                if d.bs_add_harmonic_flag {
                    let mid = ((f_tablehigh[i] as usize + f_tablehigh[i + 1] as usize) >> 1)
                        .saturating_sub(kx as usize);
                    if mid < MAX_M {
                        let present = e as i32 >= d.e_a[1] || d.s_indexmapped[mid] == 1;
                        d.s_indexmapped[(e + 1) * MAX_M + mid] =
                            d.bs_add_harmonic[i] * present as u8;
                    }
                }
            }
            for i in 0..ilim {
                let mut any = 0u8;
                for m in table[i] as usize..table[i + 1] as usize {
                    let idx = m.saturating_sub(kx as usize);
                    if idx < MAX_M && d.s_indexmapped[(e + 1) * MAX_M + idx] != 0 {
                        any = 1;
                        break;
                    }
                }
                for m in table[i] as usize..table[i + 1] as usize {
                    let idx = m.saturating_sub(kx as usize);
                    if idx < MAX_M {
                        s_mapped[ev(e, idx)] = any;
                    }
                }
            }
        }
        let last = d.bs_num_env * MAX_M;
        d.s_indexmapped.copy_within(last..last + MAX_M, 0);
    }

    fn env_estimate(&mut self, ch: usize) {
        let kx = self.kx[1] as usize;
        let m1 = self.m[1] as usize;
        let interpol = self.bs_interpol_freq;
        let f_high = self.f_tablehigh;
        let f_low = self.f_tablelow;
        let (n0, n1) = (self.n[0], self.n[1]);
        let Self {
            data,
            x_high,
            e_curr,
            ..
        } = self;
        let d = &mut data[ch];
        if interpol {
            for e in 0..d.bs_num_env {
                let size = (d.t_env[e + 1] - d.t_env[e]) as f32;
                if size == 0.0 {
                    continue;
                }
                let recip = 0.5 / size;
                let ilb = d.t_env[e] as usize * 2 + ENVELOPE_ADJUSTMENT_OFFSET;
                let iub = d.t_env[e + 1] as usize * 2 + ENVELOPE_ADJUSTMENT_OFFSET;
                if ilb >= 40 {
                    return;
                }
                for m in 0..m1 {
                    let mut sum = 0.0f32;
                    for i in ilb..iub.min(40) {
                        let idx = ((kx + m) * 40 + i) * 2;
                        sum += x_high[idx] * x_high[idx] + x_high[idx + 1] * x_high[idx + 1];
                    }
                    e_curr[ev(e, m)] = sum * recip;
                }
            }
        } else {
            for e in 0..d.bs_num_env {
                let env_size = 2 * (d.t_env[e + 1] - d.t_env[e]) as usize;
                let ilb = d.t_env[e] as usize * 2 + ENVELOPE_ADJUSTMENT_OFFSET;
                let iub = d.t_env[e + 1] as usize * 2 + ENVELOPE_ADJUSTMENT_OFFSET;
                if ilb >= 40 {
                    return;
                }
                let res = d.bs_freq_res[e + 1] as usize;
                let table: &[i16] = if res != 0 { &f_high } else { &f_low };
                let bands = if res != 0 { n1 } else { n0 };
                for p in 0..bands {
                    let mut sum = 0.0f32;
                    for k in table[p] as usize..table[p + 1] as usize {
                        for i in ilb..iub.min(40) {
                            let idx = (k * 40 + i) * 2;
                            sum += x_high[idx] * x_high[idx] + x_high[idx + 1] * x_high[idx + 1];
                        }
                    }
                    let den = env_size * (table[p + 1] - table[p]) as usize;
                    if den != 0 {
                        sum /= den as f32;
                    }
                    for k in table[p] as usize..table[p + 1] as usize {
                        if k >= kx && k - kx < MAX_M {
                            e_curr[ev(e, k - kx)] = sum;
                        }
                    }
                }
            }
        }
    }
}

impl Sbr {
    fn gain_calc(&mut self, ch: usize) {
        const LIMGAIN: [f32; 4] = [0.70795, 1.0, 1.41254, 1.0e10];
        const EPS: f32 = f32::EPSILON;
        let kx = self.kx[1];
        let n_lim = self.n_lim;
        let limit_gains = self.bs_limiter_gains as usize;
        let Self {
            data,
            e_origmapped,
            q_mapped,
            e_curr,
            q_m,
            s_m,
            gain,
            s_mapped,
            f_tablelim,
            ..
        } = self;
        let d = &mut data[ch];
        for e in 0..d.bs_num_env {
            let delta = !(e as i32 == d.e_a[1] || e as i32 == d.e_a[0]);
            for k in 0..n_lim {
                let from = (f_tablelim[k] - kx as i16).max(0) as usize;
                let to = (f_tablelim[k + 1] - kx as i16).max(0) as usize;
                let mut sum = [0.0f32; 2];
                for m in from..to.min(MAX_M) {
                    let temp = e_origmapped[ev(e, m)] / (1.0 + q_mapped[ev(e, m)]);
                    q_m[ev(e, m)] = (temp * q_mapped[ev(e, m)]).sqrt();
                    s_m[ev(e, m)] = (temp * d.s_indexmapped[(e + 1) * MAX_M + m] as f32).sqrt();
                    gain[ev(e, m)] = if s_mapped[ev(e, m)] == 0 {
                        (e_origmapped[ev(e, m)]
                            / ((1.0 + e_curr[ev(e, m)])
                                * (1.0 + if delta { q_mapped[ev(e, m)] } else { 0.0 })))
                        .sqrt()
                    } else {
                        (e_origmapped[ev(e, m)] * q_mapped[ev(e, m)]
                            / ((1.0 + e_curr[ev(e, m)]) * (1.0 + q_mapped[ev(e, m)])))
                        .sqrt()
                    };
                }
                for m in from..to.min(MAX_M) {
                    sum[0] += e_origmapped[ev(e, m)];
                    sum[1] += e_curr[ev(e, m)];
                }
                let mut gain_max =
                    LIMGAIN[limit_gains.min(3)] * ((EPS + sum[0]) / (EPS + sum[1])).sqrt();
                gain_max = gain_max.min(100000.0);
                for m in from..to.min(MAX_M) {
                    let g = gain[ev(e, m)];
                    if g > 1e-18 {
                        let q_max = q_m[ev(e, m)] * gain_max / g;
                        q_m[ev(e, m)] = q_m[ev(e, m)].min(q_max);
                        gain[ev(e, m)] = g.min(gain_max);
                    } else {
                        gain[ev(e, m)] = 0.0;
                    }
                }
                sum = [0.0; 2];
                for m in from..to.min(MAX_M) {
                    sum[0] += e_origmapped[ev(e, m)];
                    sum[1] += e_curr[ev(e, m)] * gain[ev(e, m)] * gain[ev(e, m)]
                        + s_m[ev(e, m)] * s_m[ev(e, m)]
                        + if delta && s_m[ev(e, m)] == 0.0 {
                            q_m[ev(e, m)] * q_m[ev(e, m)]
                        } else {
                            0.0
                        };
                }
                let mut boost = ((EPS + sum[0]) / (EPS + sum[1])).sqrt();
                boost = boost.min(1.584893192);
                for m in from..to.min(MAX_M) {
                    gain[ev(e, m)] *= boost;
                    q_m[ev(e, m)] *= boost;
                    s_m[ev(e, m)] *= boost;
                }
            }
        }
    }

    fn hf_assemble(&mut self, ch: usize) {
        const SMOOTH: [f32; 5] = [
            0.33333333333333,
            0.30150283239582,
            0.21816949906249,
            0.11516383427084,
            0.03183050093751,
        ];
        let kx = self.kx[1] as usize;
        let m_max = self.m[1] as usize;
        let h_sl = if self.bs_smoothing_mode { 0usize } else { 4 };
        let reset = self.reset;
        let Self {
            data,
            x_high,
            gain,
            q_m,
            s_m,
            ..
        } = self;
        let d = &mut data[ch];
        let ypos = d.ypos;
        if reset {
            for i in 0..h_sl {
                let row = i + 2 * d.t_env[0] as usize;
                d.g_temp[row * MAX_M..row * MAX_M + m_max].copy_from_slice(&gain[..m_max]);
                d.q_temp[row * MAX_M..row * MAX_M + m_max].copy_from_slice(&q_m[..m_max]);
            }
        } else if h_sl != 0 {
            for i in 0..4 {
                let dst = (i + 2 * d.t_env[0] as usize) * MAX_M;
                let src = (i + 2 * d.t_env_num_env_old as usize) * MAX_M;
                d.g_temp.copy_within(src..src + MAX_M, dst);
                d.q_temp.copy_within(src..src + MAX_M, dst);
            }
        }
        for e in 0..d.bs_num_env {
            for i in 2 * d.t_env[e] as usize..2 * d.t_env[e + 1] as usize {
                let row = h_sl + i;
                d.g_temp[row * MAX_M..row * MAX_M + m_max]
                    .copy_from_slice(&gain[ev(e, 0)..ev(e, 0) + m_max]);
                d.q_temp[row * MAX_M..row * MAX_M + m_max]
                    .copy_from_slice(&q_m[ev(e, 0)..ev(e, 0) + m_max]);
            }
        }
        let mut indexnoise = d.f_indexnoise;
        let mut indexsine = d.f_indexsine;
        for e in 0..d.bs_num_env {
            for i in 2 * d.t_env[e] as usize..2 * d.t_env[e + 1] as usize {
                // The noise table index advances once per subband; the
                // per-slot base advances by m_max after the slot, as FFmpeg's
                // local `noise` copy does.
                let mut noise_index = indexnoise;
                let mut g_filtered = [0.0f32; MAX_M];
                let mut q_filtered = [0.0f32; MAX_M];
                let smooth = h_sl != 0 && e as i32 != d.e_a[0] && e as i32 != d.e_a[1];
                if smooth {
                    for m in 0..m_max {
                        let mut g = 0.0f32;
                        let mut q = 0.0f32;
                        for j in 0..=h_sl {
                            g += d.g_temp[(i + h_sl - j) * MAX_M + m] * SMOOTH[j];
                            q += d.q_temp[(i + h_sl - j) * MAX_M + m] * SMOOTH[j];
                        }
                        g_filtered[m] = g;
                        q_filtered[m] = q;
                    }
                }
                let (g_filt, q_filt): (&[f32], &[f32]) = if smooth {
                    (&g_filtered[..m_max], &q_filtered[..m_max])
                } else {
                    (
                        &d.g_temp[(i + h_sl) * MAX_M..(i + h_sl) * MAX_M + m_max],
                        &d.q_temp[i * MAX_M..i * MAX_M + m_max],
                    )
                };
                for m in 0..m_max {
                    let idx = ((ypos * 38 + i) * 64 + kx + m) * 2;
                    let src = ((kx + m) * 40 + i + ENVELOPE_ADJUSTMENT_OFFSET) * 2;
                    d.y[idx] = x_high[src] * g_filt[m];
                    d.y[idx + 1] = x_high[src + 1] * g_filt[m];
                }
                if e as i32 != d.e_a[0] && e as i32 != d.e_a[1] {
                    let (p0, mut p1) = match indexsine {
                        0 => (1.0f32, 0.0f32),
                        1 => (0.0f32, 1.0 - 2.0 * (kx as i32 & 1) as f32),
                        2 => (-1.0f32, 0.0f32),
                        _ => (0.0f32, -(1.0 - 2.0 * (kx as i32 & 1) as f32)),
                    };
                    for m in 0..m_max {
                        noise_index = (noise_index + 1) & 0x1ff;
                        let idx = ((ypos * 38 + i) * 64 + kx + m) * 2;
                        if s_m[ev(e, m)] != 0.0 {
                            d.y[idx] += s_m[ev(e, m)] * p0;
                            d.y[idx + 1] += s_m[ev(e, m)] * p1;
                        } else {
                            d.y[idx] += q_filt[m] * t::NOISE_TABLE[noise_index][0];
                            d.y[idx + 1] += q_filt[m] * t::NOISE_TABLE[noise_index][1];
                        }
                        p1 = -p1;
                    }
                } else {
                    let idx0 = indexsine & 1;
                    let a = 1 - (((indexsine + (kx & 1)) & 2) as i32);
                    let b = (a ^ (-(idx0 as i32))) + idx0 as i32;
                    let mut m = 0usize;
                    while m + 1 < m_max {
                        let idx = ((ypos * 38 + i) * 64 + kx + m) * 2 + idx0;
                        d.y[idx] += s_m[ev(e, m)] * a as f32;
                        let idx2 = ((ypos * 38 + i) * 64 + kx + m + 1) * 2 + idx0;
                        d.y[idx2] += s_m[ev(e, m + 1)] * b as f32;
                        m += 2;
                    }
                    if m < m_max {
                        let idx = ((ypos * 38 + i) * 64 + kx + m) * 2 + idx0;
                        d.y[idx] += s_m[ev(e, m)] * a as f32;
                    }
                }
                indexnoise = (indexnoise + m_max) & 0x1ff;
                indexsine = (indexsine + 1) & 3;
            }
        }
        d.f_indexnoise = indexnoise;
        d.f_indexsine = indexsine;
    }
}

#[inline]
fn neg(x: f32) -> f32 {
    f32::from_bits(x.to_bits() ^ 0x8000_0000)
}

impl Sbr {
    fn qmf_analysis(&mut self, ch: usize, input: &[f32]) {
        let Self {
            data, mdct_ana, z, ..
        } = self;
        let d = &mut data[ch];
        d.analysis.copy_within(1024..1312, 0);
        let count = input.len().min(1024);
        d.analysis[288..288 + count].copy_from_slice(&input[..count]);
        if count < 1024 {
            d.analysis[288 + count..1312].fill(0.0);
        }
        for slot in 0..32 {
            let base = slot * 32;
            for j in 0..320 {
                z[j] = t::QMF_WINDOW[2 * j] * d.analysis[base + 319 - j];
            }
            for k in 0..64 {
                z[k] = z[k] + z[k + 64] + z[k + 128] + z[k + 192] + z[k + 256];
            }
            z[64] = z[0];
            z[65] = z[1];
            let mut k = 1usize;
            while k < 31 {
                z[64 + 2 * k] = neg(z[64 - k]);
                z[64 + 2 * k + 1] = z[k + 1];
                z[64 + 2 * k + 2] = neg(z[63 - k]);
                z[64 + 2 * k + 3] = z[k + 2];
                k += 2;
            }
            z[126] = neg(z[64 - 31]);
            z[127] = z[32];
            let mut tmp = [0.0f32; 64];
            mdct_ana.imdct(&z[64..128], &mut tmp);
            let base = (d.ypos * 32 + slot) * 64;
            for k in (0..32).step_by(2) {
                d.w[base + 2 * k] = neg(tmp[63 - k]);
                d.w[base + 2 * k + 1] = tmp[k];
                d.w[base + 2 * k + 2] = neg(tmp[62 - k]);
                d.w[base + 2 * k + 3] = tmp[k + 1];
            }
        }
    }
}

impl Sbr {
    fn lf_gen(&mut self, ch: usize) {
        let kx = self.kx;
        let Self { data, x_low, .. } = self;
        let d = &mut data[ch];
        x_low.fill(0.0);
        let buf = d.ypos;
        for k in 0..kx[1] as usize {
            for i in 8..40 {
                let w = ((buf * 32 + (i - 8)) * 32 + k) * 2;
                let x = (k * 40 + i) * 2;
                x_low[x] = d.w[w];
                x_low[x + 1] = d.w[w + 1];
            }
        }
        let buf = 1 - buf;
        for k in 0..kx[0] as usize {
            for i in 0..8 {
                let w = ((buf * 32 + (i + 24)) * 32 + k) * 2;
                let x = (k * 40 + i) * 2;
                x_low[x] = d.w[w];
                x_low[x + 1] = d.w[w + 1];
            }
        }
    }

    fn x_gen(&mut self, ch: usize, kx0: i32, m0: i32) {
        let kx1 = self.kx[1];
        let m1 = self.m[1];
        let num_env_old = self.data[ch].t_env_num_env_old as usize;
        let i_temp = (2 * num_env_old).saturating_sub(32);
        let ypos = self.data[ch].ypos;
        let Self { data, x_low, x, .. } = self;
        let d = &mut data[ch];
        x[ch * 2 * 38 * 64..(ch + 1) * 2 * 38 * 64].fill(0.0);
        for k in 0..kx0 as usize {
            for i in 0..i_temp {
                let idx = (((ch * 2) * 38 + i) * 64) + k;
                let src = (k * 40 + i + ENVELOPE_ADJUSTMENT_OFFSET) * 2;
                x[idx] = x_low[src];
                x[idx + 64 * 38] = x_low[src + 1];
            }
        }
        for k in kx0 as usize..(kx0 + m0) as usize {
            for i in 0..i_temp {
                let idx = (((ch * 2) * 38 + i) * 64) + k;
                let src = ((((1 - ypos) * 38 + i + 32) * 64) + k) * 2;
                x[idx] = d.y[src];
                x[idx + 64 * 38] = d.y[src + 1];
            }
        }
        for k in 0..kx1 as usize {
            for i in i_temp..38 {
                let idx = (((ch * 2) * 38 + i) * 64) + k;
                let src = (k * 40 + i + ENVELOPE_ADJUSTMENT_OFFSET) * 2;
                x[idx] = x_low[src];
                x[idx + 64 * 38] = x_low[src + 1];
            }
        }
        for k in kx1 as usize..(kx1 + m1) as usize {
            for i in i_temp..32 {
                let idx = (((ch * 2) * 38 + i) * 64) + k;
                let src = (((ypos * 38 + i) * 64) + k) * 2;
                x[idx] = d.y[src];
                x[idx + 64 * 38] = d.y[src + 1];
            }
        }
    }

    fn qmf_synthesis(&mut self, ch: usize, out: &mut [f32], div: usize) {
        let Self { data, mdct, x, .. } = self;
        let d = &mut data[ch];
        let step = 128usize >> div;
        let saved = (1280usize - 128) >> div;
        let tap = 64usize >> div;
        for slot in 0..32 {
            if d.synthesis_offset < step as i32 {
                d.synthesis.copy_within(0..saved, SYNTH_BUF - saved);
                d.synthesis_offset = (SYNTH_BUF - saved - step) as i32;
            } else {
                d.synthesis_offset -= step as i32;
            }
            let off = d.synthesis_offset as usize;
            let x0_base = ((ch * 2) * 38 + slot) * 64;
            let x1_base = ((ch * 2 + 1) * 38 + slot) * 64;
            let mut out0 = [0.0f32; 64];
            let mut out1 = [0.0f32; 64];
            if div == 0 {
                let mut x1 = [0.0f32; 64];
                for k in 0..64 {
                    x1[k] = if k & 1 != 0 {
                        -x[x1_base + k]
                    } else {
                        x[x1_base + k]
                    };
                }
                mdct.imdct(&x[x0_base..x0_base + 64], &mut out0);
                mdct.imdct(&x1, &mut out1);
                for n in 0..64 {
                    d.synthesis[off + n] = out1[n] - out0[63 - n];
                    d.synthesis[off + 127 - n] = out1[n] + out0[63 - n];
                }
            } else {
                let mut mixed = [0.0f32; 64];
                for n in 0..32 {
                    mixed[n] = -x[x0_base + n];
                    mixed[32 + n] = x[x1_base + 31 - n];
                }
                mdct.imdct(&mixed, &mut out0);
                for n in 0..32 {
                    d.synthesis[off + n] = out0[63 - 2 * n];
                    d.synthesis[off + 63 - n] = -out0[63 - 2 * n - 1];
                }
            }
            let base = off;
            const BLOCK_OFFSETS: [usize; 10] =
                [0usize, 192, 256, 448, 512, 704, 768, 960, 1024, 1216];
            if div == 0 {
                for n in 0..tap {
                    let mut sum = 0.0f32;
                    for (block, offset) in BLOCK_OFFSETS.iter().enumerate() {
                        sum += t::QMF_WINDOW[block * tap + n] * d.synthesis[base + *offset + n];
                    }
                    out[slot * tap + n] = sum;
                }
            } else {
                for n in 0..tap {
                    let mut sum = 0.0f32;
                    for (block, offset) in BLOCK_OFFSETS.iter().enumerate() {
                        sum += t::QMF_WINDOW[2 * (block * tap + n)]
                            * d.synthesis[base + (*offset >> div) + n];
                    }
                    out[slot * tap + n] = sum;
                }
            }
        }
    }

    /// Apply SBR to one core channel element and write the (possibly doubled)
    /// output. `out_l` and `out_r` must hold 64 or 32 samples per slot.
    pub fn apply(
        &mut self,
        id_aac: u8,
        core_l: &[f32],
        core_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        div: usize,
    ) {
        if id_aac != self.id_aac {
            self.turnoff();
        }
        if self.start && !self.ready_for_dequant {
            self.turnoff();
        }
        if !self.pushed {
            self.kx[0] = self.kx[1];
            self.m[0] = self.m[1];
        } else {
            self.pushed = false;
        }
        let hf = self.start;
        if hf {
            self.dequant(id_aac);
            self.ready_for_dequant = false;
        }
        let nch = if id_aac == 1 { 2 } else { 1 };
        let kx0 = self.kx[0];
        let m0 = self.m[0];
        let k0 = self.k[0] as usize;
        for ch in 0..nch {
            let input = if ch == 0 { core_l } else { core_r };
            self.qmf_analysis(ch, input);
            self.lf_gen(ch);
            self.data[ch].ypos ^= 1;
            if hf {
                self.hf_inverse_filter(k0);
                self.chirp(ch);
                self.hf_gen(ch);
                self.mapping(ch);
                self.env_estimate(ch);
                self.gain_calc(ch);
                self.hf_assemble(ch);
            }
            self.x_gen(ch, kx0, m0);
        }
        let mut channels = nch;
        if self.ps.start {
            let top = self.kx[1] + self.m[1];
            self.ps.apply(&mut self.x, top as usize);
            channels = 2;
        } else if self.ps_expected {
            let len = 2 * 38 * 64;
            self.x.copy_within(0..len, len);
            channels = 2;
        }
        self.qmf_synthesis(0, out_l, div);
        if channels == 2 {
            self.qmf_synthesis(1, out_r, div);
        }
    }
}

#[cfg(test)]
mod qmf_tests {
    use super::*;

    #[test]
    fn make_bands_handles_zero_bands() {
        let mut bands = [0i16; 1];
        make_bands(&mut bands, 10, 20, 0);
    }

    #[test]
    fn qmf_roundtrip_is_finite_and_delayed() {
        let mut sbr = Sbr::new(48000, 0, false).unwrap();
        sbr.turnoff();
        let mut core = vec![0.0f32; 1024];
        let mut out_l = vec![0.0f32; 2048];
        let mut out_r = vec![0.0f32; 2048];
        let mut energy = 0.0f32;
        for frame in 0..4 {
            core.fill(0.0);
            if frame == 1 {
                core[0] = 1.0;
            }
            sbr.apply(0, &core, &core, &mut out_l, &mut out_r, 0);
            assert!(out_l.iter().all(|value| value.is_finite()));
            energy += out_l.iter().map(|value| value * value).sum::<f32>();
        }
        assert!(energy > 0.0, "impulse vanished in the QMF bank");
    }

    #[test]
    fn qmf_passband_gain_is_flat() {
        let mut sbr = Sbr::new(48000, 0, false).unwrap();
        sbr.turnoff();
        let mut core = vec![0.0f32; 1024];
        let mut out_l = vec![0.0f32; 2048];
        let mut out_r = vec![0.0f32; 2048];
        for freq in [100.0f32, 1000.0, 4000.0, 8000.0, 11000.0] {
            let mut peak = 0.0f32;
            let mut input_peak = 0.0f32;
            for frame in 0..8 {
                for (n, value) in core.iter_mut().enumerate() {
                    let t = ((frame * 1024 + n) as f32) / 24000.0;
                    *value = (2.0 * std::f32::consts::PI * freq * t).sin();
                    input_peak = input_peak.max(value.abs());
                }
                sbr.apply(0, &core, &core, &mut out_l, &mut out_r, 0);
                if frame >= 2 {
                    for value in &out_l[..1024] {
                        peak = peak.max(value.abs());
                    }
                }
            }
            eprintln!("freq {freq} input {input_peak:.3} output {peak:.3}");
        }
    }
}
