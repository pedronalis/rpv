//! Parametric Stereo (HE-AAC v2).
//!
//! Implements the PS decoder of ISO/IEC 14496-3: parameter parsing, hybrid
//! filterbank, decorrelation (transient-aware all-pass), stereo mixing with
//! IID/ICC and optional IPD/OPD, and hybrid synthesis back into the two QMF
//! banks. Tables are generated once from their closed forms.

use crate::bits::Bits;
use crate::huffman::Canonical;
use crate::sbr_tables as t;
use rpv_core::{Error, Result};

const MAX_ENV: usize = 5;
const MAX_PAR: usize = 34;
const MAX_SSB: usize = 91;
const MAX_AP: usize = 50;
const SLOTS: usize = 32;
const MAX_DELAY: usize = 14;
const AP_LINKS: usize = 3;
const AP_DELAY: usize = 5;

#[derive(Clone, Copy)]
struct Tables {
    pd_re: [f32; 512],
    pd_im: [f32; 512],
    ha: [[[f32; 4]; 8]; 46],
    hb: [[[f32; 4]; 8]; 46],
    f20: [[[f32; 2]; 8]; 8],
    f34_0: [[[f32; 2]; 8]; 12],
    f34_1: [[[f32; 2]; 8]; 8],
    f34_2: [[[f32; 2]; 8]; 4],
    q_fract: [[[[f32; 2]; 3]; MAX_AP]; 2],
    phi_fract: [[[f32; 2]; MAX_AP]; 2],
}

fn make_filters(filter: &mut [[[f32; 2]; 8]], proto: &[f32; 7], bands: usize) {
    for q in 0..bands {
        for n in 0..7 {
            let theta =
                2.0 * std::f64::consts::PI * (q as f64 + 0.5) * (n as f64 - 6.0) / bands as f64;
            filter[q][n][0] = proto[n] * theta.cos() as f32;
            filter[q][n][1] = proto[n] * -theta.sin() as f32;
        }
    }
}

fn build_tables() -> Tables {
    let mut out = Tables {
        pd_re: [0.0; 512],
        pd_im: [0.0; 512],
        ha: [[[0.0; 4]; 8]; 46],
        hb: [[[0.0; 4]; 8]; 46],
        f20: [[[0.0; 2]; 8]; 8],
        f34_0: [[[0.0; 2]; 8]; 12],
        f34_1: [[[0.0; 2]; 8]; 8],
        f34_2: [[[0.0; 2]; 8]; 4],
        q_fract: [[[[0.0; 2]; 3]; MAX_AP]; 2],
        phi_fract: [[[0.0; 2]; MAX_AP]; 2],
    };
    let ipdopd_sin = [
        0.0f64,
        std::f64::consts::FRAC_1_SQRT_2,
        1.0,
        std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        -std::f64::consts::FRAC_1_SQRT_2,
        -1.0,
        -std::f64::consts::FRAC_1_SQRT_2,
    ];
    let ipdopd_cos = [
        1.0f64,
        std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        -std::f64::consts::FRAC_1_SQRT_2,
        -1.0,
        -std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        std::f64::consts::FRAC_1_SQRT_2,
    ];
    for pd0 in 0..8 {
        for pd1 in 0..8 {
            for pd2 in 0..8 {
                let re = 0.25 * ipdopd_cos[pd0] + 0.5 * ipdopd_cos[pd1] + ipdopd_cos[pd2];
                let im = 0.25 * ipdopd_sin[pd0] + 0.5 * ipdopd_sin[pd1] + ipdopd_sin[pd2];
                let mag = 1.0 / (re * re + im * im).sqrt();
                let index = pd0 * 64 + pd1 * 8 + pd2;
                out.pd_re[index] = (re * mag) as f32;
                out.pd_im[index] = (im * mag) as f32;
            }
        }
    }
    const IID: [f32; 46] = [
        0.05623413251903,
        0.12589254117942,
        0.19952623149689,
        0.31622776601684,
        0.44668359215096,
        0.63095734448019,
        0.79432823472428,
        1.0,
        1.25892541179417,
        1.58489319246111,
        2.23872113856834,
        3.16227766016838,
        5.01187233627272,
        7.94328234724282,
        17.7827941003892,
        0.00316227766017,
        0.00562341325190,
        0.01,
        0.01778279410039,
        0.03162277660168,
        0.05623413251903,
        0.07943282347243,
        0.11220184543020,
        0.15848931924611,
        0.22387211385683,
        0.31622776601684,
        0.39810717055350,
        0.50118723362727,
        0.63095734448019,
        0.79432823472428,
        1.0,
        1.25892541179417,
        1.58489319246111,
        1.99526231496888,
        2.51188643150958,
        3.16227766016838,
        4.46683592150963,
        6.30957344480193,
        8.91250938133745,
        12.5892541179417,
        17.7827941003892,
        31.6227766016838,
        56.2341325190349,
        100.0,
        177.827941003892,
        316.227766016837,
    ];
    const ICC_INVQ: [f32; 8] = [1.0, 0.937, 0.84118, 0.60092, 0.36764, 0.0, -0.589, -1.0];
    const ACOS_ICC: [f32; 8] = [
        0.0,
        0.35685527,
        0.57133466,
        0.92614472,
        1.1943263,
        std::f32::consts::FRAC_PI_2,
        2.2006171,
        std::f32::consts::PI,
    ];
    let sqrt2 = std::f32::consts::SQRT_2;
    for iid in 0..46 {
        let c = IID[iid];
        let c1 = sqrt2 / (1.0 + c * c).sqrt();
        let c2 = c * c1;
        for icc in 0..8 {
            let alpha = 0.5 * ACOS_ICC[icc];
            let beta = alpha * (c1 - c2) * std::f32::consts::FRAC_1_SQRT_2;
            out.ha[iid][icc][0] = c2 * (beta + alpha).cos();
            out.ha[iid][icc][1] = c1 * (beta - alpha).cos();
            out.ha[iid][icc][2] = c2 * (beta + alpha).sin();
            out.ha[iid][icc][3] = c1 * (beta - alpha).sin();
            let rho = ICC_INVQ[icc].max(0.05);
            let mut alpha = 0.5 * (2.0 * c * rho).atan2(c * c - 1.0);
            let mu = c + 1.0 / c;
            let mu = (1.0 + (4.0 * rho * rho - 4.0) / (mu * mu)).sqrt();
            let gamma = ((1.0 - mu) / (1.0 + mu)).sqrt().atan();
            if alpha < 0.0 {
                alpha += std::f32::consts::FRAC_PI_2;
            }
            let (ac, as_) = (alpha.cos(), alpha.sin());
            let (gc, gs) = (gamma.cos(), gamma.sin());
            out.hb[iid][icc][0] = sqrt2 * ac * gc;
            out.hb[iid][icc][1] = sqrt2 * as_ * gc;
            out.hb[iid][icc][2] = -sqrt2 * as_ * gs;
            out.hb[iid][icc][3] = sqrt2 * ac * gs;
        }
    }
    const F20: [i8; 10] = [-3, -1, 1, 3, 5, 7, 10, 14, 18, 22];
    const F34: [i8; 32] = [
        2, 6, 10, 14, 18, 22, 26, 30, 34, -10, -6, -2, 51, 57, 15, 21, 27, 33, 39, 45, 54, 66, 78,
        42, 102, 66, 78, 90, 102, 114, 126, 90,
    ];
    let links = [0.43f64, 0.75, 0.347];
    let gain = 0.39f64;
    for k in 0..30 {
        let center = if k < F20.len() {
            F20[k] as f64 * 0.125
        } else {
            k as f64 - 6.5
        };
        for m in 0..3 {
            let theta = -std::f64::consts::PI * links[m] * center;
            out.q_fract[0][k][m][0] = theta.cos() as f32;
            out.q_fract[0][k][m][1] = theta.sin() as f32;
        }
        let theta = -std::f64::consts::PI * gain * center;
        out.phi_fract[0][k][0] = theta.cos() as f32;
        out.phi_fract[0][k][1] = theta.sin() as f32;
    }
    for k in 0..50 {
        let center = if k < F34.len() {
            F34[k] as f64 / 24.0
        } else {
            k as f64 - 26.5
        };
        for m in 0..3 {
            let theta = -std::f64::consts::PI * links[m] * center;
            out.q_fract[1][k][m][0] = theta.cos() as f32;
            out.q_fract[1][k][m][1] = theta.sin() as f32;
        }
        let theta = -std::f64::consts::PI * gain * center;
        out.phi_fract[1][k][0] = theta.cos() as f32;
        out.phi_fract[1][k][1] = theta.sin() as f32;
    }
    const G0_Q8: [f32; 7] = [
        0.00746082949812,
        0.02270420949825,
        0.04546865930473,
        0.07266113929591,
        0.09885108575264,
        0.11793710567217,
        0.125,
    ];
    const G0_Q12: [f32; 7] = [
        0.04081179924692,
        0.03812810994926,
        0.05144908135699,
        0.06399831151592,
        0.07428313801106,
        0.08100347892914,
        0.08333333333333,
    ];
    const G1_Q8: [f32; 7] = [
        0.01565675600122,
        0.03752716391991,
        0.05417891378782,
        0.08417044116767,
        0.10307344158036,
        0.12222452249753,
        0.125,
    ];
    const G2_Q4: [f32; 7] = [
        -0.05908211155639,
        -0.04871498374946,
        0.0,
        0.07778723915851,
        0.16486303567403,
        0.23279856662996,
        0.25,
    ];
    make_filters(&mut out.f20, &G0_Q8, 8);
    make_filters(&mut out.f34_0, &G0_Q12, 12);
    make_filters(&mut out.f34_1, &G1_Q8, 8);
    make_filters(&mut out.f34_2, &G2_Q4, 4);
    out
}

pub struct Ps {
    pub start: bool,
    enable_iid: bool,
    iid_quant: bool,
    nr_iid_par: usize,
    nr_ipdopd_par: usize,
    enable_icc: bool,
    icc_mode: usize,
    nr_icc_par: usize,
    enable_ext: bool,
    frame_class: usize,
    num_env_old: usize,
    pub num_env: usize,
    enable_ipdopd: bool,
    border: [i32; MAX_ENV + 1],
    iid: [[i8; MAX_PAR]; MAX_ENV],
    icc: [[i8; MAX_PAR]; MAX_ENV],
    ipd: [[i8; MAX_PAR]; MAX_ENV],
    opd: [[i8; MAX_PAR]; MAX_ENV],
    is34: bool,
    is34_old: bool,
    in_buf: Vec<f32>,
    delay: Vec<f32>,
    ap_delay: Vec<f32>,
    peak_decay: [f32; 34],
    power_smooth: [f32; 34],
    peak_diff: [f32; 34],
    h11: Vec<f32>,
    h12: Vec<f32>,
    h21: Vec<f32>,
    h22: Vec<f32>,
    lbuf: Vec<f32>,
    rbuf: Vec<f32>,
    opd_hist: [i8; MAX_PAR],
    ipd_hist: [i8; MAX_PAR],
    tables: Tables,
    huff: Vec<Canonical>,
}

impl Ps {
    pub fn new() -> Result<Self> {
        let specs: [&[(i16, u8)]; 10] = [
            &t::HUFF_IID_DF0,
            &t::HUFF_IID_DF1,
            &t::HUFF_IID_DT0,
            &t::HUFF_IID_DT1,
            &t::HUFF_ICC_DF,
            &t::HUFF_ICC_DT,
            &t::HUFF_IPD_DF,
            &t::HUFF_IPD_DT,
            &t::HUFF_OPD_DF,
            &t::HUFF_OPD_DT,
        ];
        const OFFSETS: [i16; 10] = [-14, -30, -14, -30, -7, -7, 0, 0, 0, 0];
        let mut huff = Vec::with_capacity(10);
        for (index, spec) in specs.iter().enumerate() {
            huff.push(Canonical::from_pairs(spec, OFFSETS[index])?);
        }
        Ok(Self {
            start: false,
            enable_iid: false,
            iid_quant: false,
            nr_iid_par: 0,
            nr_ipdopd_par: 0,
            enable_icc: false,
            icc_mode: 0,
            nr_icc_par: 0,
            enable_ext: false,
            frame_class: 0,
            num_env_old: 0,
            num_env: 0,
            enable_ipdopd: false,
            border: [-1; MAX_ENV + 1],
            iid: [[0; MAX_PAR]; MAX_ENV],
            icc: [[0; MAX_PAR]; MAX_ENV],
            ipd: [[0; MAX_PAR]; MAX_ENV],
            opd: [[0; MAX_PAR]; MAX_ENV],
            is34: false,
            is34_old: false,
            in_buf: vec![0.0; 5 * 44 * 2],
            delay: vec![0.0; MAX_SSB * (SLOTS + MAX_DELAY) * 2],
            ap_delay: vec![0.0; MAX_AP * AP_LINKS * (SLOTS + AP_DELAY) * 2],
            peak_decay: [0.0; 34],
            power_smooth: [0.0; 34],
            peak_diff: [0.0; 34],
            h11: vec![0.0; 2 * (MAX_ENV + 1) * MAX_PAR],
            h12: vec![0.0; 2 * (MAX_ENV + 1) * MAX_PAR],
            h21: vec![0.0; 2 * (MAX_ENV + 1) * MAX_PAR],
            h22: vec![0.0; 2 * (MAX_ENV + 1) * MAX_PAR],
            lbuf: vec![0.0; MAX_SSB * SLOTS * 2],
            rbuf: vec![0.0; MAX_SSB * SLOTS * 2],
            opd_hist: [0; MAX_PAR],
            ipd_hist: [0; MAX_PAR],
            tables: build_tables(),
            huff,
        })
    }

    pub fn read_data(&mut self, bits: &mut Bits, bits_left: usize) -> Result<usize> {
        let start_pos = bits.bit_pos();
        let mut gb = bits.sub(bits_left);
        let header = gb.bit()?;
        if header {
            self.enable_iid = gb.bit()?;
            if self.enable_iid {
                let mode = gb.read(3)? as usize;
                if mode > 5 {
                    return self.fail(bits, bits_left);
                }
                const NR: [usize; 6] = [10, 20, 34, 10, 20, 34];
                const NR_IPD: [usize; 6] = [5, 11, 17, 5, 11, 17];
                self.nr_iid_par = NR[mode];
                self.iid_quant = mode > 2;
                self.nr_ipdopd_par = NR_IPD[mode];
            }
            self.enable_icc = gb.bit()?;
            if self.enable_icc {
                self.icc_mode = gb.read(3)? as usize;
                if self.icc_mode > 5 {
                    return self.fail(bits, bits_left);
                }
                const NR: [usize; 6] = [10, 20, 34, 10, 20, 34];
                self.nr_icc_par = NR[self.icc_mode];
            }
            self.enable_ext = gb.bit()?;
        }
        self.frame_class = gb.bit()? as usize;
        self.num_env_old = self.num_env;
        const NUM_ENV: [[usize; 4]; 2] = [[0, 1, 2, 4], [1, 2, 3, 4]];
        self.num_env = NUM_ENV[self.frame_class][gb.read(2)? as usize];
        self.border[0] = -1;
        if self.frame_class != 0 {
            for e in 1..=self.num_env {
                self.border[e] = gb.read(5)? as i32;
                if self.border[e] < self.border[e - 1] {
                    return self.fail(bits, bits_left);
                }
            }
        } else if self.num_env > 0 {
            let shift = self.num_env.trailing_zeros();
            for e in 1..=self.num_env {
                self.border[e] = ((e * 32) >> shift) as i32 - 1;
            }
        }
        if self.enable_iid {
            for e in 0..self.num_env {
                let dt = gb.bit()?;
                let index = 2 * dt as usize + self.iid_quant as usize;
                read_iid(
                    &mut gb,
                    &self.huff[index],
                    &mut self.iid,
                    e,
                    dt,
                    self.num_env_old,
                    self.nr_iid_par,
                    self.iid_quant,
                )?;
                for b in 0..self.nr_iid_par {
                    if self.iid[e][b].unsigned_abs() as usize > 7 + 8 * self.iid_quant as usize {
                        return self.fail(bits, bits_left);
                    }
                }
            }
        } else {
            self.iid = [[0; MAX_PAR]; MAX_ENV];
        }
        if self.enable_icc {
            for e in 0..self.num_env {
                let dt = gb.bit()?;
                let index = if dt { 5 } else { 4 };
                read_icc(
                    &mut gb,
                    &self.huff[index],
                    &mut self.icc,
                    e,
                    dt,
                    self.num_env_old,
                    self.nr_icc_par,
                )?;
                for b in 0..self.nr_icc_par {
                    if self.icc[e][b] > 7 {
                        return self.fail(bits, bits_left);
                    }
                }
            }
        } else {
            self.icc = [[0; MAX_PAR]; MAX_ENV];
        }
        if self.enable_ext {
            let mut count = gb.read(4)? as usize;
            if count == 15 {
                count += gb.read(8)? as usize;
            }
            let mut count = count * 8;
            while count > 7 {
                let id = gb.read(2)? as usize;
                count -= 2;
                if id == 0 {
                    let before = gb.bit_pos();
                    self.enable_ipdopd = gb.bit()?;
                    if self.enable_ipdopd {
                        for e in 0..self.num_env {
                            let dt = gb.bit()?;
                            let index = if dt { 7 } else { 6 };
                            read_ipdopd(
                                &mut gb,
                                &self.huff[index],
                                &mut self.ipd,
                                e,
                                dt,
                                self.num_env_old,
                                self.nr_ipdopd_par,
                            )?;
                            let dt = gb.bit()?;
                            let index = if dt { 9 } else { 8 };
                            read_ipdopd(
                                &mut gb,
                                &self.huff[index],
                                &mut self.opd,
                                e,
                                dt,
                                self.num_env_old,
                                self.nr_ipdopd_par,
                            )?;
                        }
                    }
                    gb.skip(1)?;
                    let used = gb.bit_pos() - before;
                    count = count.saturating_sub(used);
                } else {
                    gb.skip(count)?;
                    count = 0;
                }
            }
            gb.skip(count)?;
        }
        self.enable_ipdopd &= self.start || header;
        if self.num_env == 0 || self.border[self.num_env] < SLOTS as i32 - 1 {
            let source = if self.num_env > 0 {
                Some(self.num_env - 1)
            } else if self.num_env_old > 0 {
                Some(self.num_env_old - 1)
            } else {
                None
            };
            if let Some(source) = source {
                self.iid[self.num_env] = self.iid[source];
                self.icc[self.num_env] = self.icc[source];
                self.ipd[self.num_env] = self.ipd[source];
                self.opd[self.num_env] = self.opd[source];
            }
            for b in 0..self.nr_iid_par {
                if self.iid[self.num_env][b].unsigned_abs() as usize
                    > 7 + 8 * self.iid_quant as usize
                {
                    return self.fail(bits, bits_left);
                }
            }
            self.num_env += 1;
            self.border[self.num_env] = SLOTS as i32 - 1;
        }
        self.is34_old = self.is34;
        if self.enable_iid || self.enable_icc {
            self.is34 = (self.enable_iid && self.nr_iid_par == 34)
                || (self.enable_icc && self.nr_icc_par == 34);
        }
        if !self.enable_ipdopd {
            self.ipd = [[0; MAX_PAR]; MAX_ENV];
            self.opd = [[0; MAX_PAR]; MAX_ENV];
        }
        if header {
            self.start = true;
        }
        let used = gb.bit_pos() - start_pos;
        if used <= bits_left {
            bits.skip(used)?;
            Ok(used)
        } else {
            self.start = false;
            bits.skip(bits_left)?;
            Err(Error::Invalid("aac: PS overflow".into()))
        }
    }

    fn fail(&mut self, bits: &mut Bits, bits_left: usize) -> Result<usize> {
        self.start = false;
        bits.skip(bits_left)?;
        self.iid = [[0; MAX_PAR]; MAX_ENV];
        self.icc = [[0; MAX_PAR]; MAX_ENV];
        self.ipd = [[0; MAX_PAR]; MAX_ENV];
        self.opd = [[0; MAX_PAR]; MAX_ENV];
        Err(Error::Invalid("aac: PS payload".into()))
    }
}

fn read_iid(
    bits: &mut Bits,
    tree: &Canonical,
    par: &mut [[i8; MAX_PAR]; MAX_ENV],
    e: usize,
    dt: bool,
    num_env_old: usize,
    nr: usize,
    quant: bool,
) -> Result<()> {
    let limit = 7 + 8 * quant as i32;
    if dt {
        let prev = if e > 0 {
            e - 1
        } else {
            num_env_old.saturating_sub(1)
        };
        for b in 0..nr {
            let sym = tree.decode(bits)?;
            let value = par[prev][b] as i32 + sym;
            if value.abs() > limit {
                return Err(Error::Invalid("aac: PS iid".into()));
            }
            par[e][b] = value as i8;
        }
    } else {
        let mut value = 0i32;
        for b in 0..nr {
            let sym = tree.decode(bits)?;
            value += sym;
            if value.abs() > limit {
                return Err(Error::Invalid("aac: PS iid".into()));
            }
            par[e][b] = value as i8;
        }
    }
    Ok(())
}

fn read_icc(
    bits: &mut Bits,
    tree: &Canonical,
    par: &mut [[i8; MAX_PAR]; MAX_ENV],
    e: usize,
    dt: bool,
    num_env_old: usize,
    nr: usize,
) -> Result<()> {
    if dt {
        let prev = if e > 0 {
            e - 1
        } else {
            num_env_old.saturating_sub(1)
        };
        for b in 0..nr {
            let value = par[prev][b] as i32 + tree.decode(bits)?;
            if !(0..=7).contains(&value) {
                return Err(Error::Invalid("aac: PS icc".into()));
            }
            par[e][b] = value as i8;
        }
    } else {
        let mut value = 0i32;
        for b in 0..nr {
            value += tree.decode(bits)?;
            if !(0..=7).contains(&value) {
                return Err(Error::Invalid("aac: PS icc".into()));
            }
            par[e][b] = value as i8;
        }
    }
    Ok(())
}

fn read_ipdopd(
    bits: &mut Bits,
    tree: &Canonical,
    par: &mut [[i8; MAX_PAR]; MAX_ENV],
    e: usize,
    dt: bool,
    num_env_old: usize,
    nr: usize,
) -> Result<()> {
    if dt {
        let prev = if e > 0 {
            e - 1
        } else {
            num_env_old.saturating_sub(1)
        };
        for b in 0..nr {
            let value = (par[prev][b] as i32 + tree.decode(bits)?) & 7;
            par[e][b] = value as i8;
        }
    } else {
        let mut value = 0i32;
        for b in 0..nr {
            value = (value + tree.decode(bits)?) & 7;
            par[e][b] = value as i8;
        }
    }
    Ok(())
}

fn hybrid6(filter: &[[[f32; 2]; 8]], input: &[f32], in_base: usize, out: &mut [f32], slot: usize) {
    let mut temp = [[0.0f32; 2]; 8];
    for i in 0..8 {
        let mut re = filter[i][6][0] * input[in_base + 12];
        let mut im = filter[i][6][0] * input[in_base + 13];
        for j in 0..6 {
            let a0 = input[in_base + j * 2];
            let b0 = input[in_base + j * 2 + 1];
            let a1 = input[in_base + (12 - j) * 2];
            let b1 = input[in_base + (12 - j) * 2 + 1];
            re += filter[i][j][0] * (a0 + a1) - filter[i][j][1] * (b0 - b1);
            im += filter[i][j][0] * (b0 + b1) + filter[i][j][1] * (a0 - a1);
        }
        temp[i][0] = re;
        temp[i][1] = im;
    }
    let pairs = [(0usize, 6usize), (1, 7), (2, 0), (3, 1), (4, 2), (5, 3)];
    for (band, src) in pairs {
        if band == 4 {
            out[(band) * SLOTS * 2 + slot * 2] = temp[2][0] + temp[5][0];
            out[(band) * SLOTS * 2 + slot * 2 + 1] = temp[2][1] + temp[5][1];
        } else if band == 5 {
            out[(band) * SLOTS * 2 + slot * 2] = temp[3][0] + temp[4][0];
            out[(band) * SLOTS * 2 + slot * 2 + 1] = temp[3][1] + temp[4][1];
        } else {
            out[band * SLOTS * 2 + slot * 2] = temp[src][0];
            out[band * SLOTS * 2 + slot * 2 + 1] = temp[src][1];
        }
    }
}

fn hybrid2_re(
    input: &[f32],
    in_base: usize,
    out: &mut [f32],
    band: usize,
    slot: usize,
    reverse: bool,
) {
    const FILTER: [f32; 7] = [
        0.0,
        0.01899487526049,
        0.0,
        -0.07293139167538,
        0.0,
        0.30596630545168,
        0.5,
    ];
    let re_in = FILTER[6] * input[in_base + 12];
    let im_in = FILTER[6] * input[in_base + 13];
    let mut re_op = 0.0f32;
    let mut im_op = 0.0f32;
    for j in (0..6).step_by(2) {
        re_op += FILTER[j + 1] * (input[in_base + (j + 1) * 2] + input[in_base + (12 - j - 1) * 2]);
        im_op += FILTER[j + 1]
            * (input[in_base + (j + 1) * 2 + 1] + input[in_base + (12 - j - 1) * 2 + 1]);
    }
    let first = if reverse { 1 } else { 0 };
    let second = 1 - first;
    out[(band + first) * SLOTS * 2 + slot * 2] = re_in + re_op;
    out[(band + first) * SLOTS * 2 + slot * 2 + 1] = im_in + im_op;
    out[(band + second) * SLOTS * 2 + slot * 2] = re_in - re_op;
    out[(band + second) * SLOTS * 2 + slot * 2 + 1] = im_in - im_op;
}

impl Ps {
    fn hybrid_analysis(&mut self, x: &[f32], is34: bool) {
        let lb = &mut self.lbuf;
        for i in 0..5 {
            for j in 0..38 {
                let src0 = j * 64 + i;
                let src1 = 38 * 64 + j * 64 + i;
                self.in_buf[(i * 44 + j + 6) * 2] = x[src0];
                self.in_buf[(i * 44 + j + 6) * 2 + 1] = x[src1];
            }
        }
        let len = 32;
        if is34 {
            for slot in 0..len {
                let in_base = slot * 2;
                hybrid4_8_12(&self.tables.f34_0, 12, &self.in_buf, in_base, lb, 0, slot);
                let in_base = (44 + slot) * 2;
                hybrid4_8_12(&self.tables.f34_1, 8, &self.in_buf, in_base, lb, 12, slot);
                for band in 2..5 {
                    let in_base = (band * 44 + slot) * 2;
                    hybrid4_8_12(
                        &self.tables.f34_2,
                        4,
                        &self.in_buf,
                        in_base,
                        lb,
                        20 + (band - 2) * 4,
                        slot,
                    );
                }
            }
            for k in 5..64 {
                for slot in 0..len {
                    lb[(k + 27) * SLOTS * 2 + slot * 2] = x[slot * 64 + k];
                    lb[(k + 27) * SLOTS * 2 + slot * 2 + 1] = x[38 * 64 + slot * 64 + k];
                }
            }
        } else {
            for slot in 0..len {
                let in_base = slot * 2;
                hybrid6(&self.tables.f20, &self.in_buf, in_base, lb, slot);
                let in_base = (44 + slot) * 2;
                hybrid2_re(&self.in_buf, in_base, lb, 6, slot, true);
                let in_base = (88 + slot) * 2;
                hybrid2_re(&self.in_buf, in_base, lb, 8, slot, false);
            }
            for k in 3..64 {
                for slot in 0..len {
                    lb[(k + 7) * SLOTS * 2 + slot * 2] = x[slot * 64 + k];
                    lb[(k + 7) * SLOTS * 2 + slot * 2 + 1] = x[38 * 64 + slot * 64 + k];
                }
            }
        }
        for i in 0..5 {
            for j in 0..6 {
                self.in_buf[(i * 44 + j) * 2] = self.in_buf[(i * 44 + j + 32) * 2];
                self.in_buf[(i * 44 + j) * 2 + 1] = self.in_buf[(i * 44 + j + 32) * 2 + 1];
            }
        }
    }
}

fn hybrid4_8_12(
    filter: &[[[f32; 2]; 8]],
    n_filters: usize,
    input: &[f32],
    in_base: usize,
    out: &mut [f32],
    band: usize,
    slot: usize,
) {
    let mut temp = [[0.0f32; 2]; 12];
    for i in 0..n_filters {
        let mut re = filter[i][6][0] * input[in_base + 12];
        let mut im = filter[i][6][0] * input[in_base + 13];
        for j in 0..6 {
            let a0 = input[in_base + j * 2];
            let b0 = input[in_base + j * 2 + 1];
            let a1 = input[in_base + (12 - j) * 2];
            let b1 = input[in_base + (12 - j) * 2 + 1];
            re += filter[i][j][0] * (a0 + a1) - filter[i][j][1] * (b0 - b1);
            im += filter[i][j][0] * (b0 + b1) + filter[i][j][1] * (a0 - a1);
        }
        temp[i][0] = re;
        temp[i][1] = im;
    }
    for i in 0..n_filters {
        out[(band + i) * SLOTS * 2 + slot * 2] = temp[i][0];
        out[(band + i) * SLOTS * 2 + slot * 2 + 1] = temp[i][1];
    }
}

const NR_BANDS: [usize; 2] = [71, 91];
const NR_PAR_BANDS: [usize; 2] = [20, 34];
const NR_IPDOPD_BANDS: [usize; 2] = [11, 17];
const DECAY_CUTOFF: [i32; 2] = [10, 32];
const NR_ALLPASS_BANDS: [usize; 2] = [30, 50];
const SHORT_DELAY_BAND: [usize; 2] = [42, 62];

impl Ps {
    fn k_to_i(&self, k: usize, is34: bool) -> usize {
        if is34 {
            t::K_TO_I_34[k] as usize
        } else {
            t::K_TO_I_20[k] as usize
        }
    }

    fn decorrelation(&mut self, is34: bool) {
        let n_bands = NR_BANDS[is34 as usize];
        let n_par = NR_PAR_BANDS[is34 as usize];
        let mut power = [[0.0f32; SLOTS]; 34];
        let mut transient_gain = [[1.0f32; SLOTS]; 34];
        if is34 != self.is34_old {
            self.peak_decay = [0.0; 34];
            self.power_smooth = [0.0; 34];
            self.peak_diff = [0.0; 34];
            self.delay.fill(0.0);
            self.ap_delay.fill(0.0);
        }
        for k in 0..n_bands {
            let i = self.k_to_i(k, is34);
            for n in 0..SLOTS {
                let base = k * SLOTS * 2 + n * 2;
                power[i][n] +=
                    self.lbuf[base] * self.lbuf[base] + self.lbuf[base + 1] * self.lbuf[base + 1];
            }
        }
        let decay = 0.76592833836465f32;
        for i in 0..n_par {
            for n in 0..SLOTS {
                let decayed = decay * self.peak_decay[i];
                self.peak_decay[i] = decayed.max(power[i][n]);
                self.power_smooth[i] += 0.25 * (power[i][n] - self.power_smooth[i]);
                self.peak_diff[i] += 0.25 * (self.peak_decay[i] - power[i][n] - self.peak_diff[i]);
                let denom = 1.5 * self.peak_diff[i];
                transient_gain[i][n] = if denom > self.power_smooth[i] {
                    self.power_smooth[i] / denom
                } else {
                    1.0
                };
            }
        }
        for k in 0..NR_ALLPASS_BANDS[is34 as usize] {
            let b = self.k_to_i(k, is34);
            let g = (1.0 - 0.05 * (k as f32 - DECAY_CUTOFF[is34 as usize] as f32)).clamp(0.0, 1.0);
            self.delay
                .copy_within(k * 46 * 2 + 32 * 2..k * 46 * 2 + 46 * 2, k * 46 * 2);
            self.delay[k * 46 * 2 + 14 * 2..k * 46 * 2 + 46 * 2]
                .copy_from_slice(&self.lbuf[k * SLOTS * 2..(k + 1) * SLOTS * 2]);
            for m in 0..AP_LINKS {
                let base = (k * AP_LINKS + m) * 37 * 2;
                self.ap_delay
                    .copy_within(base + 32 * 2..base + 37 * 2, base);
            }
            let mut out = [0.0f32; SLOTS * 2];
            {
                let phi = self.tables.phi_fract[is34 as usize][k];
                let q = self.tables.q_fract[is34 as usize][k];
                decorrelate_slot(
                    &mut out,
                    &self.delay[k * 46 * 2 + 12 * 2..],
                    &mut self.ap_delay[k * AP_LINKS * 37 * 2..],
                    phi,
                    q,
                    &transient_gain[b],
                    g,
                );
            }
            self.rbuf[k * SLOTS * 2..(k + 1) * SLOTS * 2].copy_from_slice(&out);
        }
        for k in NR_ALLPASS_BANDS[is34 as usize]..SHORT_DELAY_BAND[is34 as usize] {
            let b = self.k_to_i(k, is34);
            self.delay
                .copy_within(k * 46 * 2 + 32 * 2..k * 46 * 2 + 46 * 2, k * 46 * 2);
            self.delay[k * 46 * 2 + 14 * 2..k * 46 * 2 + 46 * 2]
                .copy_from_slice(&self.lbuf[k * SLOTS * 2..(k + 1) * SLOTS * 2]);
            for n in 0..SLOTS {
                let src = k * 46 * 2 + n * 2;
                let dst = k * SLOTS * 2 + n * 2;
                self.rbuf[dst] = self.delay[src] * transient_gain[b][n];
                self.rbuf[dst + 1] = self.delay[src + 1] * transient_gain[b][n];
            }
        }
        for k in SHORT_DELAY_BAND[is34 as usize]..n_bands {
            let b = self.k_to_i(k, is34);
            self.delay
                .copy_within(k * 46 * 2 + 32 * 2..k * 46 * 2 + 46 * 2, k * 46 * 2);
            self.delay[k * 46 * 2 + 14 * 2..k * 46 * 2 + 46 * 2]
                .copy_from_slice(&self.lbuf[k * SLOTS * 2..(k + 1) * SLOTS * 2]);
            let src = k * 46 * 2 + 13 * 2;
            for n in 0..SLOTS {
                let dst = k * SLOTS * 2 + n * 2;
                self.rbuf[dst] = self.delay[src + n * 2] * transient_gain[b][n];
                self.rbuf[dst + 1] = self.delay[src + n * 2 + 1] * transient_gain[b][n];
            }
        }
    }

    fn stereo_processing(&mut self, is34: bool) {
        let n_par = NR_PAR_BANDS[is34 as usize];
        let n_bands = NR_BANDS[is34 as usize];
        let n_ipd = NR_IPDOPD_BANDS[is34 as usize];
        let mut iid_map = [[0i8; MAX_PAR]; MAX_ENV];
        let mut icc_map = [[0i8; MAX_PAR]; MAX_ENV];
        let mut ipd_map = [[0i8; MAX_PAR]; MAX_ENV];
        let mut opd_map = [[0i8; MAX_PAR]; MAX_ENV];
        let (iid_ptr, icc_ptr, ipd_ptr, opd_ptr) = if is34 {
            remap34(&mut iid_map, &self.iid, self.nr_iid_par, self.num_env, true);
            remap34(&mut icc_map, &self.icc, self.nr_icc_par, self.num_env, true);
            if self.enable_ipdopd {
                remap34(
                    &mut ipd_map,
                    &self.ipd,
                    self.nr_ipdopd_par,
                    self.num_env,
                    false,
                );
                remap34(
                    &mut opd_map,
                    &self.opd,
                    self.nr_ipdopd_par,
                    self.num_env,
                    false,
                );
            }
            (&iid_map, &icc_map, &ipd_map, &opd_map)
        } else {
            remap20(&mut iid_map, &self.iid, self.nr_iid_par, self.num_env, true);
            remap20(&mut icc_map, &self.icc, self.nr_icc_par, self.num_env, true);
            if self.enable_ipdopd {
                remap20(
                    &mut ipd_map,
                    &self.ipd,
                    self.nr_ipdopd_par,
                    self.num_env,
                    false,
                );
                remap20(
                    &mut opd_map,
                    &self.opd,
                    self.nr_ipdopd_par,
                    self.num_env,
                    false,
                );
            }
            (&iid_map, &icc_map, &ipd_map, &opd_map)
        };
        if self.num_env_old > 0 {
            for s in 0..2 {
                let dst = s * 6 * MAX_PAR;
                let src = (s * 6 + self.num_env_old) * MAX_PAR;
                for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                    h.copy_within(src..src + MAX_PAR, dst);
                }
            }
        }
        if is34 {
            if !self.is34_old {
                for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                    for s in 0..2 {
                        let base = (s * 6) * MAX_PAR;
                        map_val_20_to_34(&mut h[base..base + MAX_PAR]);
                    }
                }
                self.ipd_hist = [0; MAX_PAR];
                self.opd_hist = [0; MAX_PAR];
            }
        } else if self.is34_old {
            for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                for s in 0..2 {
                    let base = (s * 6) * MAX_PAR;
                    map_val_34_to_20(&mut h[base..base + MAX_PAR]);
                }
            }
            self.ipd_hist = [0; MAX_PAR];
            self.opd_hist = [0; MAX_PAR];
        }
        let h_lut: &[[[f32; 4]; 8]; 46] = if self.icc_mode < 3 {
            &self.tables.ha
        } else {
            &self.tables.hb
        };
        for e in 0..self.num_env {
            for b in 0..n_par {
                let iid = iid_ptr[e][b] as i32 + 7 + 23 * self.iid_quant as i32;
                let icc = icc_ptr[e][b] as usize;
                let mut h11 = h_lut[iid as usize][icc][0];
                let mut h12 = h_lut[iid as usize][icc][1];
                let mut h21 = h_lut[iid as usize][icc][2];
                let mut h22 = h_lut[iid as usize][icc][3];
                if self.enable_ipdopd && b < n_ipd {
                    let opd_idx = self.opd_hist[b] as i32 * 8 + opd_ptr[e][b] as i32;
                    let ipd_idx = self.ipd_hist[b] as i32 * 8 + ipd_ptr[e][b] as i32;
                    let opd_re = self.tables.pd_re[(opd_idx & 0x1ff) as usize];
                    let opd_im = self.tables.pd_im[(opd_idx & 0x1ff) as usize];
                    let ipd_re = self.tables.pd_re[(ipd_idx & 0x1ff) as usize];
                    let ipd_im = self.tables.pd_im[(ipd_idx & 0x1ff) as usize];
                    self.opd_hist[b] = (opd_idx & 0x3f) as i8;
                    self.ipd_hist[b] = (ipd_idx & 0x3f) as i8;
                    // FFmpeg's MADD30/MSUB30 give opd * conj(ipd) here: the
                    // imaginary cross term subtracts.
                    let adj_re = opd_re * ipd_re + opd_im * ipd_im;
                    let adj_im = opd_im * ipd_re - opd_re * ipd_im;
                    let h11i = h11 * opd_im;
                    h11 *= opd_re;
                    let h12i = h12 * adj_im;
                    h12 *= adj_re;
                    let h21i = h21 * opd_im;
                    h21 *= opd_re;
                    let h22i = h22 * adj_im;
                    h22 *= adj_re;
                    self.h11[(6 + e + 1) * MAX_PAR + b] = h11i;
                    self.h12[(6 + e + 1) * MAX_PAR + b] = h12i;
                    self.h21[(6 + e + 1) * MAX_PAR + b] = h21i;
                    self.h22[(6 + e + 1) * MAX_PAR + b] = h22i;
                }
                self.h11[(e + 1) * MAX_PAR + b] = h11;
                self.h12[(e + 1) * MAX_PAR + b] = h12;
                self.h21[(e + 1) * MAX_PAR + b] = h21;
                self.h22[(e + 1) * MAX_PAR + b] = h22;
            }
            for k in 0..n_bands {
                let b = self.k_to_i(k, is34);
                let start = self.border[e];
                let stop = self.border[e + 1];
                let width = 1.0 / ((stop - start).max(1) as f32);
                let mut h = [[0.0f32; 4]; 2];
                let prev = e * MAX_PAR + b;
                h[0][0] = self.h11[prev];
                h[0][1] = self.h12[prev];
                h[0][2] = self.h21[prev];
                h[0][3] = self.h22[prev];
                if self.enable_ipdopd {
                    let special = (is34 && (9..=13).contains(&k)) || (!is34 && k <= 1);
                    let sign = if special { -1.0 } else { 1.0 };
                    h[1][0] = sign * self.h11[(6 + e) * MAX_PAR + b];
                    h[1][1] = sign * self.h12[(6 + e) * MAX_PAR + b];
                    h[1][2] = sign * self.h21[(6 + e) * MAX_PAR + b];
                    h[1][3] = sign * self.h22[(6 + e) * MAX_PAR + b];
                }
                let mut step = [[0.0f32; 4]; 2];
                step[0][0] = (self.h11[(e + 1) * MAX_PAR + b] - h[0][0]) * width;
                step[0][1] = (self.h12[(e + 1) * MAX_PAR + b] - h[0][1]) * width;
                step[0][2] = (self.h21[(e + 1) * MAX_PAR + b] - h[0][2]) * width;
                step[0][3] = (self.h22[(e + 1) * MAX_PAR + b] - h[0][3]) * width;
                if self.enable_ipdopd {
                    step[1][0] = (self.h11[(6 + e + 1) * MAX_PAR + b] - h[1][0]) * width;
                    step[1][1] = (self.h12[(6 + e + 1) * MAX_PAR + b] - h[1][1]) * width;
                    step[1][2] = (self.h21[(6 + e + 1) * MAX_PAR + b] - h[1][2]) * width;
                    step[1][3] = (self.h22[(6 + e + 1) * MAX_PAR + b] - h[1][3]) * width;
                }
                if stop > start {
                    let len = (stop - start) as usize;
                    let off = (start + 1) as usize * 2;
                    let l = &mut self.lbuf[k * SLOTS * 2 + off..k * SLOTS * 2 + off + len * 2];
                    let r = &mut self.rbuf[k * SLOTS * 2 + off..k * SLOTS * 2 + off + len * 2];
                    if self.enable_ipdopd {
                        stereo_interpolate_ipdopd(l, r, h, step, len);
                    } else {
                        stereo_interpolate(l, r, h, step, len);
                    }
                }
            }
        }
    }

    pub fn apply(&mut self, x: &mut [f32], top: usize) {
        let is34 = self.is34;
        let top = top + NR_BANDS[is34 as usize] - 64;
        if top < NR_BANDS[is34 as usize] {
            for k in top..NR_BANDS[is34 as usize] {
                self.delay[k * 46 * 2..(k + 1) * 46 * 2].fill(0.0);
            }
        }
        if top < NR_ALLPASS_BANDS[is34 as usize] {
            for k in top..NR_ALLPASS_BANDS[is34 as usize] {
                let base = k * AP_LINKS * 37 * 2;
                self.ap_delay[base..base + AP_LINKS * 37 * 2].fill(0.0);
            }
        }
        self.hybrid_analysis(x, is34);
        self.decorrelation(is34);
        self.stereo_processing(is34);
        hybrid_synthesis(&mut self.lbuf, &mut self.rbuf, x, is34);
    }
}

fn decorrelate_slot(
    out: &mut [f32],
    delay: &[f32],
    ap: &mut [f32],
    phi: [f32; 2],
    q: [[f32; 2]; 3],
    transient: &[f32],
    g: f32,
) {
    const A: [f32; 3] = [0.65143905753106, 0.56471812200776, 0.48954165955695];
    let ag = [A[0] * g, A[1] * g, A[2] * g];
    for n in 0..SLOTS {
        let mut re = delay[n * 2] * phi[0] - delay[n * 2 + 1] * phi[1];
        let mut im = delay[n * 2] * phi[1] + delay[n * 2 + 1] * phi[0];
        for m in 0..AP_LINKS {
            let a_re = ag[m] * re;
            let a_im = ag[m] * im;
            let link = (m * 37 + n + 2 - m) * 2;
            let link_re = ap[link];
            let link_im = ap[link + 1];
            let apd_re = re;
            let apd_im = im;
            re = link_re * q[m][0] - link_im * q[m][1] - a_re;
            im = link_re * q[m][1] + link_im * q[m][0] - a_im;
            ap[(m * 37 + n + 5) * 2] = apd_re + ag[m] * re;
            ap[(m * 37 + n + 5) * 2 + 1] = apd_im + ag[m] * im;
        }
        out[n * 2] = transient[n] * re;
        out[n * 2 + 1] = transient[n] * im;
    }
}

fn stereo_interpolate(
    l: &mut [f32],
    r: &mut [f32],
    h: [[f32; 4]; 2],
    step: [[f32; 4]; 2],
    len: usize,
) {
    let mut h0 = h[0][0];
    let mut h1 = h[0][1];
    let mut h2 = h[0][2];
    let mut h3 = h[0][3];
    for n in 0..len {
        let l_re = l[n * 2];
        let l_im = l[n * 2 + 1];
        let r_re = r[n * 2];
        let r_im = r[n * 2 + 1];
        h0 += step[0][0];
        h1 += step[0][1];
        h2 += step[0][2];
        h3 += step[0][3];
        l[n * 2] = h0 * l_re + h2 * r_re;
        l[n * 2 + 1] = h0 * l_im + h2 * r_im;
        r[n * 2] = h1 * l_re + h3 * r_re;
        r[n * 2 + 1] = h1 * l_im + h3 * r_im;
    }
}

fn stereo_interpolate_ipdopd(
    l: &mut [f32],
    r: &mut [f32],
    h: [[f32; 4]; 2],
    step: [[f32; 4]; 2],
    len: usize,
) {
    let mut h00 = h[0][0];
    let mut h01 = h[0][1];
    let mut h02 = h[0][2];
    let mut h03 = h[0][3];
    let mut h10 = h[1][0];
    let mut h11 = h[1][1];
    let mut h12 = h[1][2];
    let mut h13 = h[1][3];
    for n in 0..len {
        let l_re = l[n * 2];
        let l_im = l[n * 2 + 1];
        let r_re = r[n * 2];
        let r_im = r[n * 2 + 1];
        h00 += step[0][0];
        h01 += step[0][1];
        h02 += step[0][2];
        h03 += step[0][3];
        h10 += step[1][0];
        h11 += step[1][1];
        h12 += step[1][2];
        h13 += step[1][3];
        l[n * 2] = h00 * l_re + h02 * r_re - h10 * l_im - h12 * r_im;
        l[n * 2 + 1] = h00 * l_im + h02 * r_im + h10 * l_re + h12 * r_re;
        r[n * 2] = h01 * l_re + h03 * r_re - h11 * l_im - h13 * r_im;
        r[n * 2 + 1] = h01 * l_im + h03 * r_im + h11 * l_re + h13 * r_re;
    }
}

fn map_idx_10_to_20(dst: &mut [i8; MAX_PAR], src: &[i8; MAX_PAR], full: bool) {
    if !full {
        dst[10] = 0;
    }
    let start = if full { 9 } else { 4 };
    for b in (0..=start).rev() {
        dst[2 * b + 1] = src[b];
        dst[2 * b] = src[b];
    }
}

fn map_idx_34_to_20(dst: &mut [i8; MAX_PAR], src: &[i8; MAX_PAR], full: bool) {
    dst[0] = ((2 * src[0] as i32 + src[1] as i32) / 3) as i8;
    dst[1] = ((src[1] as i32 + 2 * src[2] as i32) / 3) as i8;
    dst[2] = ((2 * src[3] as i32 + src[4] as i32) / 3) as i8;
    dst[3] = ((src[4] as i32 + 2 * src[5] as i32) / 3) as i8;
    dst[4] = ((src[6] as i32 + src[7] as i32) / 2) as i8;
    dst[5] = ((src[8] as i32 + src[9] as i32) / 2) as i8;
    dst[6] = src[10];
    dst[7] = src[11];
    dst[8] = ((src[12] as i32 + src[13] as i32) / 2) as i8;
    dst[9] = ((src[14] as i32 + src[15] as i32) / 2) as i8;
    dst[10] = src[16];
    if full {
        dst[11] = src[17];
        dst[12] = src[18];
        dst[13] = src[19];
        dst[14] = ((src[20] as i32 + src[21] as i32) / 2) as i8;
        dst[15] = ((src[22] as i32 + src[23] as i32) / 2) as i8;
        dst[16] = ((src[24] as i32 + src[25] as i32) / 2) as i8;
        dst[17] = ((src[26] as i32 + src[27] as i32) / 2) as i8;
        dst[18] = ((src[28] as i32 + src[29] as i32 + src[30] as i32 + src[31] as i32) / 4) as i8;
        dst[19] = ((src[32] as i32 + src[33] as i32) / 2) as i8;
    }
}

fn map_idx_10_to_34(dst: &mut [i8; MAX_PAR], src: &[i8; MAX_PAR], full: bool) {
    if full {
        for (i, s) in [
            (33, 9),
            (32, 9),
            (31, 9),
            (30, 9),
            (29, 9),
            (28, 9),
            (27, 8),
            (26, 8),
            (25, 8),
            (24, 8),
            (23, 7),
            (22, 7),
            (21, 7),
            (20, 7),
            (19, 6),
            (18, 6),
            (17, 5),
            (16, 5),
        ] {
            dst[i] = src[s];
        }
    } else {
        dst[16] = 0;
    }
    dst[15] = src[4];
    dst[14] = src[4];
    dst[13] = src[4];
    dst[12] = src[4];
    dst[11] = src[3];
    dst[10] = src[3];
    dst[9] = src[2];
    dst[8] = src[2];
    dst[7] = src[2];
    dst[6] = src[2];
    dst[5] = src[1];
    dst[4] = src[1];
    dst[3] = src[1];
    dst[2] = src[0];
    dst[1] = src[0];
    dst[0] = src[0];
}

fn map_idx_20_to_34(dst: &mut [i8; MAX_PAR], src: &[i8; MAX_PAR], full: bool) {
    if full {
        for (i, s) in [
            (33, 19),
            (32, 19),
            (31, 18),
            (30, 18),
            (29, 18),
            (28, 18),
            (27, 17),
            (26, 17),
            (25, 16),
            (24, 16),
            (23, 15),
            (22, 15),
            (21, 14),
            (20, 14),
            (19, 13),
            (18, 12),
            (17, 11),
        ] {
            dst[i] = src[s];
        }
    }
    dst[16] = src[10];
    dst[15] = src[9];
    dst[14] = src[9];
    dst[13] = src[8];
    dst[12] = src[8];
    dst[11] = src[7];
    dst[10] = src[6];
    dst[9] = src[5];
    dst[8] = src[5];
    dst[7] = src[4];
    dst[6] = src[4];
    dst[5] = src[3];
    dst[4] = ((src[2] as i32 + src[3] as i32) / 2) as i8;
    dst[3] = src[2];
    dst[2] = src[1];
    dst[1] = ((src[0] as i32 + src[1] as i32) / 2) as i8;
    dst[0] = src[0];
}

fn remap34(
    dst: &mut [[i8; MAX_PAR]; MAX_ENV],
    src: &[[i8; MAX_PAR]; MAX_ENV],
    num_par: usize,
    num_env: usize,
    full: bool,
) {
    if num_par == 20 || num_par == 11 {
        for e in 0..num_env {
            map_idx_20_to_34(&mut dst[e], &src[e], full);
        }
    } else if num_par == 10 || num_par == 5 {
        for e in 0..num_env {
            map_idx_10_to_34(&mut dst[e], &src[e], full);
        }
    } else {
        for e in 0..num_env {
            dst[e] = src[e];
        }
    }
}

fn remap20(
    dst: &mut [[i8; MAX_PAR]; MAX_ENV],
    src: &[[i8; MAX_PAR]; MAX_ENV],
    num_par: usize,
    num_env: usize,
    full: bool,
) {
    if num_par == 34 || num_par == 17 {
        for e in 0..num_env {
            map_idx_34_to_20(&mut dst[e], &src[e], full);
        }
    } else if num_par == 10 || num_par == 5 {
        for e in 0..num_env {
            map_idx_10_to_20(&mut dst[e], &src[e], full);
        }
    } else {
        for e in 0..num_env {
            dst[e] = src[e];
        }
    }
}

fn map_val_20_to_34(par: &mut [f32]) {
    par[33] = par[19];
    par[32] = par[19];
    par[31] = par[18];
    par[30] = par[18];
    par[29] = par[18];
    par[28] = par[18];
    par[27] = par[17];
    par[26] = par[17];
    par[25] = par[16];
    par[24] = par[16];
    par[23] = par[15];
    par[22] = par[15];
    par[21] = par[14];
    par[20] = par[14];
    par[19] = par[13];
    par[18] = par[12];
    par[17] = par[11];
    par[16] = par[10];
    par[15] = par[9];
    par[14] = par[9];
    par[13] = par[8];
    par[12] = par[8];
    par[11] = par[7];
    par[10] = par[6];
    par[9] = par[5];
    par[8] = par[5];
    par[7] = par[4];
    par[6] = par[4];
    par[5] = par[3];
    par[4] = (par[2] + par[3]) * 0.5;
    par[3] = par[2];
    par[2] = par[1];
    par[1] = (par[0] + par[1]) * 0.5;
}

fn map_val_34_to_20(par: &mut [f32]) {
    par[0] = (2.0 * par[0] + par[1]) * 0.33333333;
    par[1] = (par[1] + 2.0 * par[2]) * 0.33333333;
    par[2] = (2.0 * par[3] + par[4]) * 0.33333333;
    par[3] = (par[4] + 2.0 * par[5]) * 0.33333333;
    par[4] = (par[6] + par[7]) * 0.5;
    par[5] = (par[8] + par[9]) * 0.5;
    par[6] = par[10];
    par[7] = par[11];
    par[8] = (par[12] + par[13]) * 0.5;
    par[9] = (par[14] + par[15]) * 0.5;
    par[10] = par[16];
    par[11] = par[17];
    par[12] = par[18];
    par[13] = par[19];
    par[14] = (par[20] + par[21]) * 0.5;
    par[15] = (par[22] + par[23]) * 0.5;
    par[16] = (par[24] + par[25]) * 0.5;
    par[17] = (par[26] + par[27]) * 0.5;
    par[18] = (par[28] + par[29] + par[30] + par[31]) * 0.25;
    par[19] = (par[32] + par[33]) * 0.5;
}

fn hybrid_synth_one(input: &[f32], x: &mut [f32], ch: usize, is34: bool) {
    let base0 = ch * 2 * 38 * 64;
    let base1 = base0 + 38 * 64;
    if is34 {
        for n in 0..SLOTS {
            for c in 0..5 {
                x[base0 + n * 64 + c] = 0.0;
                x[base1 + n * 64 + c] = 0.0;
            }
            for i in 0..12 {
                x[base0 + n * 64] += input[i * SLOTS * 2 + n * 2];
                x[base1 + n * 64] += input[i * SLOTS * 2 + n * 2 + 1];
            }
            for i in 0..8 {
                x[base0 + n * 64 + 1] += input[(12 + i) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + 1] += input[(12 + i) * SLOTS * 2 + n * 2 + 1];
            }
            for i in 0..4 {
                x[base0 + n * 64 + 2] += input[(20 + i) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + 2] += input[(20 + i) * SLOTS * 2 + n * 2 + 1];
                x[base0 + n * 64 + 3] += input[(24 + i) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + 3] += input[(24 + i) * SLOTS * 2 + n * 2 + 1];
                x[base0 + n * 64 + 4] += input[(28 + i) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + 4] += input[(28 + i) * SLOTS * 2 + n * 2 + 1];
            }
        }
        // QMF bands 5..63 take hybrid bands 32..90 (the 27 lower hybrid
        // bands fold into QMF 0..4).
        for k in 5..64 {
            for n in 0..SLOTS {
                x[base0 + n * 64 + k] = input[(k + 27) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + k] = input[(k + 27) * SLOTS * 2 + n * 2 + 1];
            }
        }
    } else {
        for n in 0..SLOTS {
            for c in 0..3 {
                x[base0 + n * 64 + c] = 0.0;
                x[base1 + n * 64 + c] = 0.0;
            }
            for i in 0..6 {
                x[base0 + n * 64] += input[i * SLOTS * 2 + n * 2];
                x[base1 + n * 64] += input[i * SLOTS * 2 + n * 2 + 1];
            }
            for i in 0..2 {
                x[base0 + n * 64 + 1] += input[(6 + i) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + 1] += input[(6 + i) * SLOTS * 2 + n * 2 + 1];
                x[base0 + n * 64 + 2] += input[(8 + i) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + 2] += input[(8 + i) * SLOTS * 2 + n * 2 + 1];
            }
        }
        // QMF bands 3..63 take hybrid bands 10..70 (the 10 lower hybrid
        // bands fold into QMF 0..2).
        for k in 3..64 {
            for n in 0..SLOTS {
                x[base0 + n * 64 + k] = input[(k + 7) * SLOTS * 2 + n * 2];
                x[base1 + n * 64 + k] = input[(k + 7) * SLOTS * 2 + n * 2 + 1];
            }
        }
    }
}

fn hybrid_synthesis(lbuf: &mut [f32], rbuf: &mut [f32], x: &mut [f32], is34: bool) {
    hybrid_synth_one(lbuf, x, 0, is34);
    hybrid_synth_one(rbuf, x, 1, is34);
}
