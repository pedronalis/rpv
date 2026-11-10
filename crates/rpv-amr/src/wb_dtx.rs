//! AMR-WB comfort noise (3GPP TS 26.193 and the TS 26.173 reference decoder), evaluated in
//! floating point on top of the FFmpeg-style speech state.
//!
//! Energies are log2 of the mean excitation energy plus 2 (the reference's comfort noise
//! energy domain), ISFs are kept in the reference's Q15 scale as floats.

use super::{FRAME, Hb, MODE_23K85, MODE_SID, ORDER, SUBFRAME, SUBFRAME_16K, State};
use crate::celp;
use crate::wb_tables::ISF_INIT;

const HIST: usize = 8;
const HANG_CONST: i32 = 7;
const ELAPSED_FRAMES_THRESH: i32 = 24 + 7 - 1;
const MAX_EMPTY_THRESH: i32 = 50;
const RANDOM_INITSEED: i16 = 21845;
const ISF_GAP: f64 = 128.0;
const ISF_DITH_GAP: f64 = 448.0;
const ISF_FACTOR_LOW: i32 = 256;
const ISF_FACTOR_STEP: i32 = 2;
const GAIN_FACTOR: f64 = 75.0;

// SID quantiser of the noise ISFs (Q15, the last one at half scale).
const MEAN_ISF_NOISE: [i16; 16] = [
    478, 1100, 2213, 3267, 4219, 5222, 6198, 7240, 8229, 9153, 10098, 11108, 12144, 13184, 14165,
    3803,
];
const DICO1_ISF_NOISE: [[i16; 2]; 64] = [
    [-269, -673],
    [-222, -537],
    [-233, -430],
    [-138, -451],
    [-212, -331],
    [-192, -241],
    [-87, -231],
    [-191, -128],
    [-70, -106],
    [-164, -6],
    [74, -179],
    [27, -33],
    [-102, 74],
    [-162, 115],
    [-94, 172],
    [-6, 130],
    [-143, 234],
    [14, 218],
    [-65, 270],
    [88, 182],
    [-124, 341],
    [-44, 381],
    [38, 335],
    [117, 274],
    [-112, 454],
    [74, 431],
    [-5, 488],
    [175, 384],
    [-83, 561],
    [122, 529],
    [21, 601],
    [229, 481],
    [231, 303],
    [226, 608],
    [300, 372],
    [210, 187],
    [306, 265],
    [328, 473],
    [382, 331],
    [371, 132],
    [139, 58],
    [365, 21],
    [250, -82],
    [443, 218],
    [483, 110],
    [426, 415],
    [579, 222],
    [518, 333],
    [573, 448],
    [455, 529],
    [685, 329],
    [332, 580],
    [595, 593],
    [468, 645],
    [762, 517],
    [326, 709],
    [485, 793],
    [130, 684],
    [671, 737],
    [354, 876],
    [88, 806],
    [-65, 706],
    [-35, 1016],
    [266, 1123],
];
const DICO2_ISF_NOISE: [[i16; 3]; 64] = [
    [-824, -884, -949],
    [-805, -456, -418],
    [-442, -438, -541],
    [-217, -578, -793],
    [-168, -444, -582],
    [-287, -492, -274],
    [-552, -297, -300],
    [-163, -333, -358],
    [-370, -232, -232],
    [-175, -358, -159],
    [-381, -21, -357],
    [-184, -159, -162],
    [-53, -191, -280],
    [18, -267, -215],
    [-138, 61, -283],
    [71, -95, -294],
    [13, -156, -546],
    [0, -83, -79],
    [44, 97, -316],
    [178, -52, -213],
    [222, -261, -422],
    [237, -118, -44],
    [141, 145, -132],
    [363, 81, -287],
    [213, 65, 34],
    [-107, 94, -5],
    [91, -29, 126],
    [-355, 51, -41],
    [-219, -76, 145],
    [-63, 100, 244],
    [-719, 44, 27],
    [-572, -124, 155],
    [-423, 133, 315],
    [-917, 71, 224],
    [-268, 318, 131],
    [-93, -190, 420],
    [-97, 122, 491],
    [-79, 317, 355],
    [130, 100, 325],
    [86, -293, 210],
    [133, 258, 161],
    [176, -73, 465],
    [195, 300, 384],
    [348, 22, 221],
    [376, 183, 409],
    [377, 286, 202],
    [242, 213, 659],
    [257, 565, 248],
    [344, 408, -76],
    [405, 440, 509],
    [612, 385, 379],
    [536, 607, 216],
    [-56, 582, 192],
    [100, 517, 567],
    [-365, 448, 445],
    [728, 347, 10],
    [505, 357, 759],
    [636, 582, 658],
    [335, 517, 852],
    [378, 809, 572],
    [-195, 878, 829],
    [529, 707, 987],
    [918, 726, 392],
    [1250, 997, 1063],
];
const DICO3_ISF_NOISE: [[i16; 3]; 64] = [
    [-805, -838, -774],
    [-522, -627, -828],
    [-477, -486, -603],
    [-295, -481, -634],
    [-366, -384, -393],
    [-186, -414, -396],
    [-237, -394, -106],
    [-252, -202, -275],
    [-61, -177, -442],
    [-84, -198, -199],
    [-179, -125, -31],
    [-72, -47, -163],
    [-298, -220, 215],
    [-64, -168, 251],
    [-133, 156, -59],
    [-30, -2, 127],
    [54, 66, -61],
    [-233, 21, 251],
    [209, -50, 32],
    [33, 194, 136],
    [-117, -18, 475],
    [202, 46, 309],
    [256, 185, 53],
    [35, 200, 390],
    [200, 263, 242],
    [-216, 302, 294],
    [128, 358, 0],
    [19, 431, 287],
    [224, 447, 280],
    [367, 165, 213],
    [397, 314, 319],
    [383, 379, 75],
    [277, 325, 462],
    [394, 505, 334],
    [251, 98, -213],
    [450, 153, 448],
    [565, 226, 76],
    [470, 383, 502],
    [635, 390, 278],
    [237, 135, 620],
    [342, 401, 649],
    [331, 551, 518],
    [130, 418, 592],
    [531, 306, 737],
    [729, 389, 580],
    [497, 557, 699],
    [296, 383, 874],
    [283, 624, 759],
    [126, 622, 476],
    [559, 595, 472],
    [382, 770, 616],
    [719, 613, 745],
    [540, 639, 928],
    [517, 826, 801],
    [684, 811, 604],
    [752, 786, 857],
    [933, 661, 350],
    [694, 450, 1061],
    [562, 911, 1051],
    [824, 813, 1104],
    [758, 1047, 882],
    [1140, 917, 889],
    [1039, 1246, 1426],
    [1483, 1666, 1876],
];
const DICO4_ISF_NOISE: [[i16; 4]; 32] = [
    [-776, -854, -891, -920],
    [-552, -610, -663, -741],
    [-321, -370, -476, -565],
    [274, -160, -456, 201],
    [265, 67, -160, -306],
    [-8, -210, 79, 272],
    [163, 236, 307, 308],
    [578, 317, 64, 298],
    [-9, 197, 342, 620],
    [343, 232, 314, 622],
    [173, 149, 548, 527],
    [356, 370, 481, 376],
    [135, 444, 488, 556],
    [391, 471, 487, 653],
    [228, 424, 576, 835],
    [422, 372, 722, 682],
    [295, 673, 693, 635],
    [539, 596, 590, 449],
    [475, 618, 659, 818],
    [735, 517, 491, 673],
    [602, 346, 257, 877],
    [625, 635, 849, 720],
    [727, 818, 698, 595],
    [653, 481, 690, 1139],
    [814, 762, 704, 908],
    [507, 747, 898, 936],
    [848, 855, 924, 785],
    [646, 1037, 882, 795],
    [772, 845, 1024, 1151],
    [1133, 983, 818, 921],
    [940, 1068, 1252, 1302],
    [1588, 1767, 1718, 1513],
];
const DICO5_ISF_NOISE: [[i16; 4]; 32] = [
    [-810, -879, -945, -254],
    [248, 184, 671, 128],
    [288, 703, 918, 99],
    [658, 558, 662, 219],
    [552, 585, 910, 208],
    [559, 804, 759, 119],
    [606, 774, 921, -139],
    [782, 761, 748, 208],
    [756, 708, 983, 56],
    [544, 864, 1010, 152],
    [737, 698, 987, 299],
    [771, 924, 879, 103],
    [536, 785, 961, 405],
    [667, 916, 801, 328],
    [738, 705, 773, 439],
    [823, 871, 992, 355],
    [640, 1004, 1052, 369],
    [724, 822, 949, 597],
    [415, 655, 729, 482],
    [1009, 896, 793, 363],
    [908, 803, 687, -25],
    [1016, 838, 1011, 189],
    [947, 1112, 942, 222],
    [914, 1049, 981, 527],
    [956, 987, 1011, -120],
    [781, 1049, 1121, 92],
    [1178, 1053, 884, 47],
    [1123, 1059, 1182, 118],
    [933, 972, 1277, 357],
    [1109, 918, 1101, 503],
    [1039, 1286, 1220, 317],
    [1351, 1207, 1010, 326],
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Speech,
    Dtx,
    Mute,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rx {
    Speech,
    /// A speech frame with the quality bit cleared.
    SpeechBad,
    /// Frame type 14.
    SpeechLost,
    SidFirst,
    SidUpdate,
    SidBad,
    NoData,
}

/// The reference's 16-bit linear congruential generator.
fn noise(seed: &mut i16) -> i16 {
    *seed = (i32::from(*seed) * 31821 + 13849) as i16;
    *seed
}

/// `Reorder_isf` over the first 15 ISFs (Q15).
fn reorder(isf: &mut [f64; ORDER]) {
    let mut min = ISF_GAP;
    for v in &mut isf[..ORDER - 1] {
        if *v < min {
            *v = min;
        }
        min = *v + ISF_GAP;
    }
}

pub struct Dtx {
    since_last_sid: i32,
    true_sid_period_inv: f64,
    log_en: f64,
    old_log_en: f64,
    cng_seed: i16,
    dither_seed: i16,
    dither: bool,
    isf: [f64; ORDER],
    isf_old: [f64; ORDER],
    isf_hist: [[f64; ORDER]; HIST],
    log_en_hist: [f64; HIST],
    hist_ptr: usize,
    hangover_count: i32,
    elapsed_count: i32,
    sid_frame: bool,
    valid_data: bool,
    hangover_added: bool,
    pub phase: Phase,
    data_updated: bool,
}

impl Default for Dtx {
    fn default() -> Self {
        let isf = ISF_INIT.map(f64::from);
        let log_en = 3500.0 / 512.0;
        Self {
            since_last_sid: 0,
            true_sid_period_inv: 0.25,
            log_en,
            old_log_en: log_en,
            cng_seed: RANDOM_INITSEED,
            dither_seed: RANDOM_INITSEED,
            dither: false,
            isf,
            isf_old: isf,
            isf_hist: [isf; HIST],
            log_en_hist: [log_en; HIST],
            hist_ptr: 0,
            hangover_count: HANG_CONST,
            elapsed_count: 32767,
            sid_frame: false,
            valid_data: false,
            hangover_added: false,
            phase: Phase::Speech,
            data_updated: false,
        }
    }
}

impl Dtx {
    /// `rx_amr_wb_dtx_handler`: the state the frame is decoded in.
    pub fn handle(&mut self, rx: Rx) -> Phase {
        let sid = matches!(rx, Rx::SidFirst | Rx::SidUpdate | Rx::SidBad);
        let lost = matches!(rx, Rx::NoData | Rx::SpeechBad | Rx::SpeechLost);
        let next = if sid || (self.phase != Phase::Speech && lost) {
            let mut next = Phase::Dtx;
            if self.phase == Phase::Mute
                && matches!(rx, Rx::SidBad | Rx::SidFirst | Rx::SpeechLost | Rx::NoData)
            {
                next = Phase::Mute;
            }
            self.since_last_sid = (self.since_last_sid + 1).min(32767);
            if self.since_last_sid > MAX_EMPTY_THRESH {
                next = Phase::Mute;
            }
            next
        } else {
            self.since_last_sid = 0;
            Phase::Speech
        };
        if !self.data_updated && rx == Rx::SidUpdate {
            self.elapsed_count = 0;
        }
        self.elapsed_count = (self.elapsed_count + 1).min(32767);
        self.hangover_added = false;
        if !(sid || rx == Rx::NoData) {
            self.hangover_count = HANG_CONST;
        } else if self.elapsed_count > ELAPSED_FRAMES_THRESH {
            self.hangover_added = true;
            self.elapsed_count = 0;
            self.hangover_count = 0;
        } else if self.hangover_count == 0 {
            self.elapsed_count = 0;
        } else {
            self.hangover_count -= 1;
        }
        if next != Phase::Speech {
            self.sid_frame = sid;
            self.valid_data = rx == Rx::SidUpdate;
            if rx == Rx::SidBad {
                self.hangover_added = false;
            }
        }
        next
    }

    /// `dtx_dec_amr_wb_activity_update` after a speech frame.
    pub fn activity_update(&mut self, speech: &State) {
        self.hist_ptr = (self.hist_ptr + 1) % HIST;
        let mut isf = speech.isf_cur.map(|f| f64::from(f) * 32768.0);
        isf[ORDER - 1] *= 0.5;
        self.isf_hist[self.hist_ptr] = isf;
        let energy = speech.exc_energy.min(f64::from(i32::MAX));
        let log = if energy >= 1.0 { energy.log2() } else { 0.0 };
        self.log_en_hist[self.hist_ptr] = log - 8.0;
    }

    /// `dtx_dec_amr_wb` and the synthesis of a comfort noise frame into `out`. `sid` holds
    /// the 35 SID bits of a good SID update; `prev_mode` is the last speech mode, `vad_hist`
    /// the run of speech frames flagged inactive before the pause.
    #[allow(clippy::too_many_arguments)]
    pub fn decode(
        &mut self,
        speech: &mut State,
        next: Phase,
        sid: Option<&[u8; 35]>,
        prev_mode: u8,
        vad_hist: u32,
        bad: bool,
        out: &mut [f32; FRAME],
    ) {
        if self.hangover_added && self.sid_frame {
            let next_ptr = (self.hist_ptr + 1) % HIST;
            self.isf_hist[next_ptr] = self.isf_hist[self.hist_ptr];
            self.log_en_hist[next_ptr] = self.log_en_hist[self.hist_ptr];
            self.log_en = (self.log_en_hist.iter().sum::<f64>() / HIST as f64 + 2.0).max(0.0);
            for j in 0..ORDER {
                self.isf[j] = self.isf_hist.iter().map(|h| h[j]).sum::<f64>() / HIST as f64;
            }
        }
        if self.sid_frame {
            self.isf_old = self.isf;
            self.old_log_en = self.log_en;
            if let (true, Some(bits)) = (self.valid_data, sid) {
                let length = self.since_last_sid.min(32);
                self.true_sid_period_inv = if length >= 2 {
                    1.0 / f64::from(length)
                } else {
                    0.5
                };
                let field = |from: usize, len: usize| {
                    bits[from..from + len]
                        .iter()
                        .fold(0usize, |acc, bit| (acc << 1) | usize::from(*bit))
                };
                let mut isf = [0i16; ORDER];
                isf[..2].copy_from_slice(&DICO1_ISF_NOISE[field(0, 6)]);
                isf[2..5].copy_from_slice(&DICO2_ISF_NOISE[field(6, 6)]);
                isf[5..8].copy_from_slice(&DICO3_ISF_NOISE[field(12, 6)]);
                isf[8..12].copy_from_slice(&DICO4_ISF_NOISE[field(18, 5)]);
                isf[12..].copy_from_slice(&DICO5_ISF_NOISE[field(23, 5)]);
                for i in 0..ORDER {
                    self.isf[i] = f64::from(isf[i] + MEAN_ISF_NOISE[i]);
                }
                reorder(&mut self.isf);
                self.log_en = field(28, 6) as f64 * (12483.0 / 32768.0);
                self.dither = bits[34] != 0;
                if !self.data_updated || self.phase == Phase::Speech {
                    self.isf_old = self.isf;
                    self.old_log_en = self.log_en;
                }
            }
        }
        if self.sid_frame && self.valid_data {
            self.since_last_sid = 0;
        }
        let fac = (f64::from(self.since_last_sid) * self.true_sid_period_inv).min(1.0);
        let mut log_en = fac * self.log_en + (1.0 - fac) * self.old_log_en;
        let mut isf = [0.0; ORDER];
        for i in 0..ORDER {
            isf[i] = fac * self.isf[i] + (1.0 - fac) * self.isf_old[i];
        }
        if self.dither {
            self.dithering(&mut isf, &mut log_en);
        }

        // White noise at the interpolated excitation energy.
        let mut excitation = [0.0f32; 4 * SUBFRAME];
        let mut sum = 0.0f64;
        let mut raw = [0.0f64; 4 * SUBFRAME];
        for v in &mut raw {
            *v = f64::from(noise(&mut self.cng_seed) >> 4);
            sum += *v * *v;
        }
        let scale = if sum > 0.0 {
            ((log_en - 2.0).exp2() * raw.len() as f64 / sum).sqrt()
        } else {
            0.0
        };
        for (e, v) in excitation.iter_mut().zip(raw) {
            *e = (v * scale) as f32;
        }

        let mut isf32 = isf.map(|f| (f / 32768.0) as f32);
        isf32[ORDER - 1] *= 2.0;
        let mut isp = [0.0f64; ORDER];
        celp::lsf_to_lsp(&mut isp, &isf32);
        let mut lpc = [0.0f32; ORDER];
        celp::isp_to_lpc(&isp, &mut lpc, ORDER);
        // The high band follows the last speech mode; a good SID frame of a 23.85 kbit/s
        // stream reads gain index 1, as the reference passes it.
        let hb = Hb {
            gain_mode: if prev_mode == MODE_23K85 && !bad {
                MODE_23K85
            } else {
                MODE_SID
            },
            index: 1,
            vad: u16::from(vad_hist == 0),
            filter_mode: MODE_SID,
            lowpass: prev_mode == MODE_23K85,
        };
        for sub in 0..4 {
            let mut exc = [0.0f32; SUBFRAME];
            exc.copy_from_slice(&excitation[sub * SUBFRAME..(sub + 1) * SUBFRAME]);
            speech.lp_coef[sub] = lpc;
            celp::lp_synthesis(&mut speech.samples_az, ORDER, &lpc, &exc, SUBFRAME);
            let sub_out = &mut out[sub * SUBFRAME_16K..(sub + 1) * SUBFRAME_16K];
            speech.render_subframe(sub, sub_out, &exc, &hb);
        }

        if next == Phase::Mute {
            self.true_sid_period_inv = 1.0 / f64::from(self.since_last_sid.clamp(1, 32));
            self.since_last_sid = 0;
            self.old_log_en = self.log_en;
            self.log_en -= 64.0 / 512.0;
        }
        if self.sid_frame && (self.valid_data || self.hangover_added) {
            self.since_last_sid = 0;
            self.data_updated = true;
        }
        // pvDecoder_AmrWb_Reset(st, 0): the speech decoder restarts from the noise.
        speech.excitation.fill(0.0);
        speech.isf_q_past = [0.0; ORDER];
        speech.base_pitch_lag = 64;
        speech.pitch_lag_int = 64;
        speech.first_frame = true;
        speech.tilt_coef = 0.0;
        speech.prev_tr_gain = 0.0;
        speech.prev_ir_filter_nr = 0;
        speech.pitch_gain = [0.0; 6];
        speech.fixed_gain = [0.0; 2];
        speech.isf_past_final = isf32;
        self.phase = next;
    }

    /// `CN_dithering`: random walks of the energy and the ISFs.
    fn dithering(&mut self, isf: &mut [f64; ORDER], log_en: &mut f64) {
        let pair = |seed: &mut i16| i32::from(noise(seed) >> 1) + i32::from(noise(seed) >> 1);
        let r = pair(&mut self.dither_seed);
        // GAIN_FACTOR in the reference's Q24 energy domain.
        *log_en = (*log_en + f64::from(r) * GAIN_FACTOR * 2.0 / f64::from(1 << 24)).max(0.0);
        let mult_r = |r: i32, fac: i32| f64::from((r * fac + 0x4000) >> 15);
        let mut fac = ISF_FACTOR_LOW;
        let r = pair(&mut self.dither_seed);
        let first = isf[0] + mult_r(r, fac);
        isf[0] = if first < ISF_GAP { ISF_GAP } else { first };
        for i in 1..ORDER - 1 {
            fac += ISF_FACTOR_STEP;
            let r = pair(&mut self.dither_seed);
            let value = isf[i] + mult_r(r, fac);
            isf[i] = if value - isf[i - 1] < ISF_DITH_GAP {
                isf[i - 1] + ISF_DITH_GAP
            } else {
                value
            };
        }
        if isf[ORDER - 2] > 16384.0 {
            isf[ORDER - 2] = 16384.0;
        }
    }
}
