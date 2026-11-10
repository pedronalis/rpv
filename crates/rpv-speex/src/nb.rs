//! The narrowband layer: 160-sample frames of four 40-sample sub-frames at 8 kHz, LSP
//! quantisation, a three-tap (or forced) pitch predictor, split-codebook or noise
//! innovation, the 2.15 kbit/s vocoder mode, the perceptual enhancer and the output
//! high-pass. It is the whole decoder for 8 kHz streams and the lower band of wideband and
//! ultra-wideband ones.

use crate::bits::Bits;
use crate::dsp::{self, SplitCodebook};
use crate::tables::*;
use crate::{Stereo, invalid};
use rpv_core::Result;

pub(crate) const FRAME: usize = 160;
const SUBFRAME: usize = 40;
const SUBFRAMES: usize = 4;
pub(crate) const ORDER: usize = 10;
const PITCH_START: usize = 17;
const PITCH_END: usize = 144;
/// Excitation history: two maximal pitch periods, a sub-frame of look-back for the enhancer,
/// the frame and a few samples of interpolation reach.
const BUFFER: usize = FRAME + 2 * PITCH_END + SUBFRAME + 12;
/// Start of the current frame's excitation inside the history buffer.
const EXC: usize = 2 * PITCH_END + SUBFRAME + 6;

#[derive(Clone, Copy)]
enum Lsp {
    /// 18 bits: one 10-dimensional stage and two 5-dimensional refinements.
    Low,
    /// 30 bits: two refinement stages per half.
    Full,
}

#[derive(Clone, Copy)]
enum Pitch {
    /// The open-loop pitch and gain, repeated over the frame.
    Forced,
    /// Three-tap predictor: lag bits (0 means the open-loop lag) and a gain codebook.
    ThreeTap {
        gains: &'static [i8],
        gain_bits: u32,
        lag_bits: u32,
    },
}

#[derive(Clone, Copy)]
enum Innovation {
    Noise,
    Split(&'static SplitCodebook),
}

struct Submode {
    /// The lag is the frame's open-loop pitch (no per-sub-frame search range).
    open_loop_pitch: bool,
    forced_gain: bool,
    /// 0, 1 or 3 bits of per-sub-frame innovation gain.
    subframe_gain: u8,
    double_codebook: bool,
    lsp: Lsp,
    pitch: Pitch,
    innovation: Innovation,
    comb_gain: f32,
}

const ULBR: SplitCodebook = SplitCodebook {
    size: 20,
    count: 2,
    shapes: &EXC_20_32,
    bits: 5,
    signed: false,
};
const VLBR: SplitCodebook = SplitCodebook {
    size: 10,
    count: 4,
    shapes: &EXC_10_16,
    bits: 4,
    signed: false,
};
const LBR: SplitCodebook = SplitCodebook {
    size: 10,
    count: 4,
    shapes: &EXC_10_32,
    bits: 5,
    signed: false,
};
const MED: SplitCodebook = SplitCodebook {
    size: 8,
    count: 5,
    shapes: &EXC_8_128,
    bits: 7,
    signed: false,
};
const NB: SplitCodebook = SplitCodebook {
    size: 5,
    count: 8,
    shapes: &EXC_5_64,
    bits: 6,
    signed: false,
};
const SB: SplitCodebook = SplitCodebook {
    size: 5,
    count: 8,
    shapes: &EXC_5_256,
    bits: 8,
    signed: false,
};

const LBR_PITCH: Pitch = Pitch::ThreeTap {
    gains: &GAIN_CDBK_LBR,
    gain_bits: 5,
    lag_bits: 7,
};
const NB_PITCH: Pitch = Pitch::ThreeTap {
    gains: &GAIN_CDBK_NB,
    gain_bits: 7,
    lag_bits: 7,
};

/// Sub-modes 1 to 8: 2.15, 5.95, 8, 11, 15, 18.2, 24.6 and 3.95 kbit/s.
static SUBMODES: [Submode; 8] = [
    Submode {
        open_loop_pitch: true,
        forced_gain: true,
        subframe_gain: 0,
        double_codebook: false,
        lsp: Lsp::Low,
        pitch: Pitch::Forced,
        innovation: Innovation::Noise,
        comb_gain: -1.0,
    },
    Submode {
        open_loop_pitch: true,
        forced_gain: false,
        subframe_gain: 0,
        double_codebook: false,
        lsp: Lsp::Low,
        pitch: Pitch::ThreeTap {
            gains: &GAIN_CDBK_LBR,
            gain_bits: 5,
            lag_bits: 0,
        },
        innovation: Innovation::Split(&VLBR),
        comb_gain: 0.6,
    },
    Submode {
        open_loop_pitch: false,
        forced_gain: false,
        subframe_gain: 1,
        double_codebook: false,
        lsp: Lsp::Low,
        pitch: LBR_PITCH,
        innovation: Innovation::Split(&LBR),
        comb_gain: 0.55,
    },
    Submode {
        open_loop_pitch: false,
        forced_gain: false,
        subframe_gain: 1,
        double_codebook: false,
        lsp: Lsp::Low,
        pitch: LBR_PITCH,
        innovation: Innovation::Split(&MED),
        comb_gain: 0.45,
    },
    Submode {
        open_loop_pitch: false,
        forced_gain: false,
        subframe_gain: 3,
        double_codebook: false,
        lsp: Lsp::Full,
        pitch: NB_PITCH,
        innovation: Innovation::Split(&NB),
        comb_gain: 0.25,
    },
    Submode {
        open_loop_pitch: false,
        forced_gain: false,
        subframe_gain: 3,
        double_codebook: false,
        lsp: Lsp::Full,
        pitch: NB_PITCH,
        innovation: Innovation::Split(&SB),
        comb_gain: 0.15,
    },
    Submode {
        open_loop_pitch: false,
        forced_gain: false,
        subframe_gain: 3,
        double_codebook: true,
        lsp: Lsp::Full,
        pitch: NB_PITCH,
        innovation: Innovation::Split(&NB),
        comb_gain: 0.05,
    },
    Submode {
        open_loop_pitch: true,
        forced_gain: true,
        subframe_gain: 0,
        double_codebook: false,
        lsp: Lsp::Low,
        pitch: Pitch::Forced,
        innovation: Innovation::Split(&ULBR),
        comb_gain: 0.5,
    },
];

fn lsp_unquant(kind: Lsp, lsp: &mut [f32; ORDER], bits: &mut Bits) {
    for (i, v) in lsp.iter_mut().enumerate() {
        *v = 0.25 * i as f32 + 0.25;
    }
    let mut stage = |table: &[i8], range: std::ops::Range<usize>, scale: f32, bits: &mut Bits| {
        let id = bits.read(6) as usize;
        let len = range.len();
        for (v, &c) in lsp[range].iter_mut().zip(&table[id * len..]) {
            *v += scale * f32::from(c);
        }
    };
    stage(&CDBK_NB, 0..10, 0.003_906_25, bits);
    stage(&CDBK_NB_LOW1, 0..5, 0.001_953_125, bits);
    if let Lsp::Full = kind {
        stage(&CDBK_NB_LOW2, 0..5, 0.000_976_562_5, bits);
    }
    stage(&CDBK_NB_HIGH1, 5..10, 0.001_953_125, bits);
    if let Lsp::Full = kind {
        stage(&CDBK_NB_HIGH2, 5..10, 0.000_976_562_5, bits);
    }
}

/// `|g1|` plus the positive outer taps, with negative outer taps at half weight.
fn one_tap(g: &[f32; 3]) -> f32 {
    let side = |v: f32| if v > 0.0 { v } else { -0.5 * v };
    g[1].abs() + side(g[0]) + side(g[2])
}

/// Skips in-band messages: 4-bit identifier, then a length implied by it. Identifier 9 is
/// the intensity stereo parameters, which update `stereo`.
fn inband(bits: &mut Bits, stereo: &mut Stereo) {
    let id = bits.read(4);
    if id == 9 {
        let sign = if bits.read1() { -1f32 } else { 1f32 };
        let exponent = sign * 0.25 * bits.read(5) as f32;
        // FFmpeg evaluates this one in double precision.
        stereo.balance = f64::from(exponent).exp() as f32;
        stereo.e_ratio = E_RATIO_QUANT[bits.read(2) as usize];
        return;
    }
    let skip = match id {
        0..2 => 1,
        2..8 => 4,
        8..10 => 8,
        10..12 => 16,
        12..14 => 32,
        _ => 64,
    };
    bits.skip(skip);
}

pub(crate) struct Narrowband {
    first: bool,
    pub submode: usize,
    exc: [f32; BUFFER],
    old_qlsp: [f32; ORDER],
    interp_qlpc: [f32; ORDER],
    mem_sp: [f32; ORDER],
    mem_hp: [f32; 2],
    /// Response of each sub-frame's LPC filter at half the sampling rate.
    pub pi_gain: [f32; SUBFRAMES],
    /// RMS of each sub-frame's excitation.
    pub exc_rms: [f32; SUBFRAMES],
    seed: u32,
    voc_m1: f32,
    voc_m2: f32,
    voc_mean: f32,
    voc_offset: usize,
}

impl Default for Narrowband {
    fn default() -> Self {
        Self {
            first: true,
            submode: 5,
            exc: [0.0; BUFFER],
            old_qlsp: [0.0; ORDER],
            interp_qlpc: [0.0; ORDER],
            mem_sp: [0.0; ORDER],
            mem_hp: [0.0; 2],
            pi_gain: [0.0; SUBFRAMES],
            exc_rms: [0.0; SUBFRAMES],
            seed: 1000,
            voc_m1: 0.0,
            voc_m2: 0.0,
            voc_mean: 0.0,
            voc_offset: 0,
        }
    }
}

impl Narrowband {
    /// Reads the sub-mode, skipping in-band requests and any wideband layers in front of it.
    fn read_submode(bits: &mut Bits, stereo: &mut Stereo) -> Result<usize> {
        loop {
            if bits.left() < 5 {
                return Err(invalid("frame truncated before its mode"));
            }
            if bits.read1() {
                // A wideband layer this decoder does not use (at most two of them).
                for layer in 0..2 {
                    let advance = WB_SKIP[bits.read(3) as usize] as isize - 4;
                    if advance < 0 {
                        return Err(invalid("reserved wideband sub-mode"));
                    }
                    bits.skip(advance as usize);
                    if layer == 0 && bits.left() < 5 {
                        return Err(invalid("frame truncated after a wideband layer"));
                    }
                    if !bits.read1() {
                        break;
                    }
                    if layer == 1 {
                        return Err(invalid("more than two wideband layers"));
                    }
                }
            }
            if bits.left() < 4 {
                return Err(invalid("frame truncated before its mode"));
            }
            match bits.read(4) {
                15 => return Err(invalid("terminator where a frame was expected")),
                14 => inband(bits, stereo),
                13 => {
                    let size = bits.read(4) as usize;
                    bits.skip(5 + 8 * size);
                }
                9..=12 => return Err(invalid("reserved narrowband mode")),
                mode => return Ok(mode as usize),
            }
        }
    }

    /// Decodes one frame into `out[..160]`. `innov_save`, when a wideband layer follows,
    /// receives the frame's innovation for the high band's spectral folding.
    pub fn decode(
        &mut self,
        bits: &mut Bits,
        out: &mut [f32],
        mut innov_save: Option<&mut [f32]>,
        stereo: &mut Stereo,
    ) -> Result<()> {
        self.submode = Self::read_submode(bits, stereo)?;
        self.exc.copy_within(FRAME.., 0);

        let Some(mode) = self.submode.checked_sub(1).map(|i| &SUBMODES[i]) else {
            // No transmission: noise at the last level through a widened last filter.
            let mut lpc = [0f32; ORDER];
            dsp::bw_lpc(0.93, &self.interp_qlpc, &mut lpc);
            let gain = dsp::rms(&self.exc[EXC..EXC + FRAME]);
            for v in &mut self.exc[EXC..EXC + FRAME] {
                *v = dsp::rand(gain, &mut self.seed);
            }
            dsp::iir(
                &self.exc[EXC..EXC + FRAME],
                &lpc,
                &mut out[..FRAME],
                &mut self.mem_sp,
            );
            return Ok(());
        };

        let mut qlsp = [0f32; ORDER];
        lsp_unquant(mode.lsp, &mut qlsp, bits);
        if self.first {
            self.old_qlsp = qlsp;
        }
        let ol_pitch = if mode.open_loop_pitch {
            PITCH_START + bits.read(7) as usize
        } else {
            0
        };
        let ol_pitch_coef = if mode.forced_gain {
            0.066667 * bits.read(4) as f32
        } else {
            0.0
        };
        let ol_gain = (bits.read(5) as f32 / 3.5).exp();
        if self.submode == 1 {
            // DTX flag: no effect on decoding.
            bits.read(4);
        }

        let mut best_pitch = 40usize;
        let mut best_pitch_gain = 0f32;
        let mut pitch_gain = [0f32; 3];
        for sub in 0..SUBFRAMES {
            let offset = SUBFRAME * sub;
            let base = EXC + offset;
            self.exc[base..base + SUBFRAME].fill(0.0);
            let mut exc32 = [0f32; SUBFRAME];
            let pitch = match mode.pitch {
                Pitch::Forced => {
                    let coef = ol_pitch_coef.min(0.99);
                    for i in 0..SUBFRAME {
                        exc32[i] = self.exc[base + i - ol_pitch] * coef;
                        self.exc[base + i] = exc32[i];
                    }
                    pitch_gain = [0.0, coef, 0.0];
                    ol_pitch
                }
                Pitch::ThreeTap {
                    gains,
                    gain_bits,
                    lag_bits,
                } => {
                    let start = if mode.open_loop_pitch {
                        ol_pitch
                    } else {
                        PITCH_START
                    };
                    let pitch = start + bits.read(lag_bits) as usize;
                    let index = bits.read(gain_bits) as usize * 4;
                    for (k, g) in pitch_gain.iter_mut().enumerate() {
                        *g = 0.015625 * f32::from(gains[index + k]) + 0.5;
                    }
                    for i in 0..3 {
                        let pp = pitch + 1 - i;
                        let gain = pitch_gain[2 - i];
                        let near = SUBFRAME.min(pp);
                        for j in 0..near {
                            exc32[j] += gain * self.exc[base + j - pp];
                        }
                        for j in near..SUBFRAME.min(pp + pitch) {
                            exc32[j] += gain * self.exc[base + j - pp - pitch];
                        }
                    }
                    pitch
                }
            };
            dsp::sanitize(&mut exc32, -32000.0, 32000.0);

            let tmp = one_tap(&pitch_gain);
            let (p, b) = (pitch as i64, best_pitch as i64);
            let multiple = (2 * b - p).abs() < 3 || (3 * b - p).abs() < 4 || (4 * b - p).abs() < 5;
            let divisor = (b - 2 * p).abs() < 3 || (b - 3 * p).abs() < 4 || (b - 4 * p).abs() < 5;
            if (tmp > best_pitch_gain && !multiple)
                || (tmp > 0.6 * best_pitch_gain && divisor)
                || (0.67 * tmp > best_pitch_gain && multiple)
            {
                best_pitch = pitch;
                if tmp > best_pitch_gain {
                    best_pitch_gain = tmp;
                }
            }

            let ener = match mode.subframe_gain {
                3 => EXC_GAIN_SCAL3[bits.read(3) as usize] * ol_gain,
                1 => EXC_GAIN_SCAL1[bits.read(1) as usize] * ol_gain,
                _ => ol_gain,
            };
            let mut innov = [0f32; SUBFRAME];
            match mode.innovation {
                Innovation::Noise => {
                    for v in &mut innov {
                        *v = dsp::rand(1.0, &mut self.seed);
                    }
                }
                Innovation::Split(codebook) => codebook.unquant(&mut innov, bits),
            }
            for v in &mut innov {
                *v *= ener;
            }
            if mode.double_codebook
                && let Innovation::Split(codebook) = mode.innovation
            {
                let mut innov2 = [0f32; SUBFRAME];
                codebook.unquant(&mut innov2, bits);
                let scale = 0.454545 * ener;
                for (v, w) in innov.iter_mut().zip(innov2) {
                    *v += scale * w;
                }
            }
            for i in 0..SUBFRAME {
                self.exc[base + i] = exc32[i] + innov[i];
            }
            if let Some(save) = innov_save.as_deref_mut() {
                save[offset..offset + SUBFRAME].copy_from_slice(&innov);
            }

            if self.submode == 1 {
                // Vocoder: a pulse train at the open-loop pitch mixed with the noise.
                let g = (1.5 * (ol_pitch_coef - 0.2)).clamp(0.0, 1.0);
                let exc = &mut self.exc[base..base + SUBFRAME];
                exc.fill(0.0);
                while self.voc_offset < SUBFRAME {
                    exc[self.voc_offset] = (2.0 * ol_pitch as f32).sqrt() * (g * ol_gain);
                    self.voc_offset += ol_pitch;
                }
                self.voc_offset -= SUBFRAME;
                for i in 0..SUBFRAME {
                    let pulse = exc[i];
                    exc[i] = (0.7 * exc[i] + 0.3 * self.voc_m1) + ((1.0 - 0.85 * g) * innov[i])
                        - 0.15 * g * self.voc_m2;
                    self.voc_m1 = pulse;
                    self.voc_m2 = innov[i];
                    self.voc_mean = 0.8 * self.voc_mean + 0.2 * exc[i];
                    exc[i] -= self.voc_mean;
                }
            }
        }

        // The output runs one sub-frame behind the excitation.
        if mode.comb_gain > 0.0 {
            dsp::multicomb(
                &self.exc,
                EXC - SUBFRAME,
                &mut out[..80],
                best_pitch,
                40,
                mode.comb_gain,
            );
            dsp::multicomb(
                &self.exc,
                EXC + SUBFRAME,
                &mut out[80..FRAME],
                best_pitch,
                40,
                mode.comb_gain,
            );
        } else {
            out[..FRAME].copy_from_slice(&self.exc[EXC - SUBFRAME..EXC - SUBFRAME + FRAME]);
        }

        let mut interp = [0f32; ORDER];
        let mut ak = [0f32; ORDER];
        for sub in 0..SUBFRAMES {
            let offset = SUBFRAME * sub;
            dsp::lsp_interpolate(&self.old_qlsp, &qlsp, &mut interp, sub, SUBFRAMES, 0.002);
            dsp::lsp_to_lpc(&interp, &mut ak);
            let mut pi = 1f32;
            for i in (0..ORDER).step_by(2) {
                pi += ak[i + 1] - ak[i];
            }
            self.pi_gain[sub] = pi;
            self.exc_rms[sub] = dsp::rms(&self.exc[EXC + offset..EXC + offset + SUBFRAME]);
            dsp::iir_in_place(
                &mut out[offset..offset + SUBFRAME],
                &self.interp_qlpc,
                &mut self.mem_sp,
            );
            self.interp_qlpc = ak;
        }
        dsp::highpass(&mut out[..FRAME], &mut self.mem_hp);
        self.old_qlsp = qlsp;
        self.first = false;
        Ok(())
    }
}
