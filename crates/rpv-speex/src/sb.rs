//! A sub-band layer: the 4-8 kHz band of wideband (16 kHz) frames, or the 8-16 kHz band of
//! ultra-wideband (32 kHz) frames, on top of the layer below. Eighth-order LSPs, an
//! innovation that is either a split codebook scaled from the lower band's excitation or
//! the lower band's own innovation folded up in frequency, and the QMF synthesis that
//! merges both bands.

use crate::bits::Bits;
use crate::dsp::{self, SplitCodebook};
use crate::invalid;
use crate::tables::*;
use rpv_core::Result;

const ORDER: usize = 8;
const SUBFRAMES: usize = 4;

const HIGH: SplitCodebook = SplitCodebook {
    size: 8,
    count: 5,
    shapes: &HEXC_8_128,
    bits: 7,
    signed: true,
};
const HIGH_LBR: SplitCodebook = SplitCodebook {
    size: 10,
    count: 4,
    shapes: &HEXC_10_32,
    bits: 5,
    signed: false,
};

struct Submode {
    /// `None` folds the lower band's innovation instead.
    innovation: Option<&'static SplitCodebook>,
    double_codebook: bool,
}

/// Wideband sub-modes 1 to 4 (folding, 3.95, 7.75 and 11.75 kbit/s on top of the lower band).
static WIDE: [Submode; 4] = [
    Submode {
        innovation: None,
        double_codebook: false,
    },
    Submode {
        innovation: Some(&HIGH_LBR),
        double_codebook: false,
    },
    Submode {
        innovation: Some(&HIGH),
        double_codebook: false,
    },
    Submode {
        innovation: Some(&HIGH),
        double_codebook: true,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Band {
    Wide,
    Ultra,
}

impl Band {
    /// Samples of this band in one frame (half the merged frame).
    fn frame(self) -> usize {
        match self {
            Self::Wide => 160,
            Self::Ultra => 320,
        }
    }
    fn folding_gain(self) -> f32 {
        match self {
            Self::Wide => 0.9,
            Self::Ultra => 0.7,
        }
    }
    fn submode(self, id: usize) -> Option<&'static Submode> {
        match self {
            Self::Wide => WIDE.get(id.checked_sub(1)?),
            Self::Ultra => (id == 1).then_some(&WIDE[0]),
        }
    }
}

pub(crate) struct SubBand {
    band: Band,
    first: bool,
    pub submode: usize,
    exc: [f32; 80],
    old_qlsp: [f32; ORDER],
    interp_qlpc: [f32; ORDER],
    mem_sp: [f32; ORDER],
    g0_mem: [f32; 64],
    g1_mem: [f32; 64],
    /// Response of each sub-frame's LPC filter at the band's lower edge.
    pub pi_gain: [f32; SUBFRAMES],
    pub exc_rms: [f32; SUBFRAMES],
}

impl SubBand {
    pub fn new(band: Band) -> Self {
        Self {
            band,
            first: true,
            submode: match band {
                Band::Wide => 3,
                Band::Ultra => 1,
            },
            exc: [0.0; 80],
            old_qlsp: [0.0; ORDER],
            interp_qlpc: [0.0; ORDER],
            mem_sp: [0.0; ORDER],
            g0_mem: [0.0; 64],
            g1_mem: [0.0; 64],
            pi_gain: [0.0; SUBFRAMES],
            exc_rms: [0.0; SUBFRAMES],
        }
    }

    /// Decodes this band of a frame whose lower band is already in `out[..frame]` and whose
    /// lower-band innovation is in `out[frame..2 * frame]`, then merges both into
    /// `out[..2 * frame]`. `low_pi_gain` and `low_exc_rms` are the lower layer's. With
    /// `innov_save`, this band's innovation is stored there (interleaved with zeros, at the
    /// merged rate) for the band above.
    pub fn decode(
        &mut self,
        bits: &mut Bits,
        out: &mut [f32],
        mut innov_save: Option<&mut [f32]>,
        low_pi_gain: [f32; SUBFRAMES],
        low_exc_rms: [f32; SUBFRAMES],
    ) -> Result<()> {
        let frame = self.band.frame();
        let subframe = frame / SUBFRAMES;
        self.submode = if bits.left() > 0 && bits.show(1) == 1 {
            bits.read1();
            bits.read(3) as usize
        } else {
            0
        };
        let mode = match self.band.submode(self.submode) {
            Some(mode) => mode,
            None if self.submode == 0 => {
                // Nothing coded for this band: a near-silent excitation through the last filter.
                let high = &mut out[frame..2 * frame];
                high.fill(1e-15);
                self.first = true;
                dsp::iir_in_place(high, &self.interp_qlpc, &mut self.mem_sp);
                dsp::qmf_synth(out, 2 * frame, &H0, &mut self.g0_mem, &mut self.g1_mem);
                return Ok(());
            }
            None => return Err(invalid("reserved sub-band mode")),
        };

        let mut qlsp = [0f32; ORDER];
        for (i, v) in qlsp.iter_mut().enumerate() {
            *v = 0.3125 * i as f32 + 0.75;
        }
        let id = bits.read(6) as usize;
        for (v, &c) in qlsp.iter_mut().zip(&HIGH_LSP_CDBK[id * ORDER..]) {
            *v += 0.003_906_25 * f32::from(c);
        }
        let id = bits.read(6) as usize;
        for (v, &c) in qlsp.iter_mut().zip(&HIGH_LSP_CDBK2[id * ORDER..]) {
            *v += 0.001_953_125 * f32::from(c);
        }
        if self.first {
            self.old_qlsp = qlsp;
        }

        let mut interp = [0f32; ORDER];
        let mut ak = [0f32; ORDER];
        for sub in 0..SUBFRAMES {
            let offset = subframe * sub;
            if let Some(save) = innov_save.as_deref_mut() {
                save[2 * offset..2 * (offset + subframe)].fill(0.0);
            }
            dsp::lsp_interpolate(&self.old_qlsp, &qlsp, &mut interp, sub, SUBFRAMES, 0.05);
            dsp::lsp_to_lpc(&interp, &mut ak);
            // Filter responses at the band edge, for the gain relative to the lower band.
            self.pi_gain[sub] = 1.0;
            let mut rh = 1f32;
            for i in (0..ORDER).step_by(2) {
                rh += ak[i + 1] - ak[i];
                self.pi_gain[sub] += ak[i] + ak[i + 1];
            }
            let filter_ratio = (low_pi_gain[sub] + 0.01) / (rh + 0.01);

            let mut exc = [0f32; 80];
            match mode.innovation {
                None => {
                    let g = (0.125 * (bits.read(5) as i32 - 10) as f32).exp() / filter_ratio;
                    let folding = self.band.folding_gain();
                    let alias = &out[frame + offset..frame + offset + subframe];
                    for i in (0..subframe).step_by(2) {
                        exc[i] = folding * alias[i] * g;
                        exc[i + 1] = -folding * alias[i + 1] * g;
                    }
                }
                Some(codebook) => {
                    let mut gc = 0.87360 * GC_QUANT_BOUND[bits.read(4) as usize];
                    if subframe == 80 {
                        gc = (f64::from(gc) * std::f64::consts::SQRT_2) as f32;
                    }
                    let scale = (gc * low_exc_rms[sub]) / filter_ratio;
                    codebook.unquant(&mut exc[..subframe], bits);
                    for v in &mut exc[..subframe] {
                        *v *= scale;
                    }
                    if mode.double_codebook {
                        let mut innov2 = [0f32; 80];
                        codebook.unquant(&mut innov2[..subframe], bits);
                        let scale2 = 0.4 * scale;
                        for (v, w) in exc[..subframe].iter_mut().zip(innov2) {
                            *v += scale2 * w;
                        }
                    }
                }
            }
            if let Some(save) = innov_save.as_deref_mut() {
                for i in 0..subframe {
                    save[2 * (offset + i)] = exc[i];
                }
            }
            // As in the lower band, synthesis runs one sub-frame behind.
            dsp::iir(
                &self.exc[..subframe],
                &self.interp_qlpc,
                &mut out[frame + offset..frame + offset + subframe],
                &mut self.mem_sp,
            );
            self.exc[..subframe].copy_from_slice(&exc[..subframe]);
            self.interp_qlpc = ak;
            self.exc_rms[sub] = dsp::rms(&self.exc[..subframe]);
        }
        dsp::qmf_synth(out, 2 * frame, &H0, &mut self.g0_mem, &mut self.g1_mem);
        self.old_qlsp = qlsp;
        self.first = false;
        Ok(())
    }
}
