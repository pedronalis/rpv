//! VP9 probability contexts, compressed-header updates and count adaptation.
use crate::tables;

pub(crate) const BANDS: usize = 6;
pub(crate) const CTXS: usize = 6;

#[derive(Clone, Copy, Default)]
pub(crate) struct MvProbs {
    pub sign: u8,
    pub classes: [u8; 10],
    pub class0: u8,
    pub bits: [u8; 10],
    pub class0_fp: [[u8; 3]; 2],
    pub fp: [u8; 3],
    pub class0_hp: u8,
    pub hp: u8,
}

#[derive(Clone)]
pub(crate) struct Probs {
    pub y_mode: [[u8; 9]; 4],
    pub uv_mode: [[u8; 9]; 10],
    pub filter: [[u8; 2]; 4],
    pub mv_mode: [[u8; 3]; 7],
    pub intra: [u8; 4],
    pub comp: [u8; 5],
    pub single_ref: [[u8; 2]; 5],
    pub comp_ref: [u8; 5],
    pub tx32p: [[u8; 3]; 2],
    pub tx16p: [[u8; 2]; 2],
    pub tx8p: [u8; 2],
    pub skip: [u8; 3],
    pub mv_joint: [u8; 3],
    pub mv_comp: [MvProbs; 2],
    pub partition: [[[u8; 3]; 4]; 4],
    /// `[tx_size][plane][intra][band][context][3]`, flattened.
    pub coef: Vec<u8>,
}

#[inline]
pub(crate) fn coef_index(tx: usize, plane: usize, intra: bool, band: usize, ctx: usize) -> usize {
    ((((tx * 2 + plane) * 2 + usize::from(!intra)) * BANDS + band) * CTXS + ctx) * 11
}

impl Default for Probs {
    fn default() -> Self {
        Self::defaults()
    }
}

impl Probs {
    pub(crate) fn defaults() -> Self {
        let d = &tables::DEFAULT_PROBS;
        let mut p = Self {
            y_mode: [[0; 9]; 4],
            uv_mode: [[0; 9]; 10],
            filter: [[0; 2]; 4],
            mv_mode: [[0; 3]; 7],
            intra: [0; 4],
            comp: [0; 5],
            single_ref: [[0; 2]; 5],
            comp_ref: [0; 5],
            tx32p: [[0; 3]; 2],
            tx16p: [[0; 2]; 2],
            tx8p: [0; 2],
            skip: [0; 3],
            mv_joint: [0; 3],
            mv_comp: [MvProbs::default(); 2],
            partition: [[[0; 3]; 4]; 4],
            coef: vec![0; 4 * 2 * 2 * BANDS * CTXS * 11],
        };
        let mut at = 0;
        for row in &mut p.y_mode {
            row.copy_from_slice(&d[at..at + 9]);
            at += 9;
        }
        for row in &mut p.uv_mode {
            row.copy_from_slice(&d[at..at + 9]);
            at += 9;
        }
        for row in &mut p.filter {
            row.copy_from_slice(&d[at..at + 2]);
            at += 2;
        }
        for row in &mut p.mv_mode {
            row.copy_from_slice(&d[at..at + 3]);
            at += 3;
        }
        p.intra.copy_from_slice(&d[at..at + 4]);
        at += 4;
        p.comp.copy_from_slice(&d[at..at + 5]);
        at += 5;
        for row in &mut p.single_ref {
            row.copy_from_slice(&d[at..at + 2]);
            at += 2;
        }
        p.comp_ref.copy_from_slice(&d[at..at + 5]);
        at += 5;
        for row in &mut p.tx32p {
            row.copy_from_slice(&d[at..at + 3]);
            at += 3;
        }
        for row in &mut p.tx16p {
            row.copy_from_slice(&d[at..at + 2]);
            at += 2;
        }
        p.tx8p.copy_from_slice(&d[at..at + 2]);
        at += 2;
        p.skip.copy_from_slice(&d[at..at + 3]);
        at += 3;
        p.mv_joint.copy_from_slice(&d[at..at + 3]);
        at += 3;
        for m in &mut p.mv_comp {
            m.sign = d[at];
            m.classes.copy_from_slice(&d[at + 1..at + 11]);
            m.class0 = d[at + 11];
            m.bits.copy_from_slice(&d[at + 12..at + 22]);
            for j in 0..2 {
                m.class0_fp[j].copy_from_slice(&d[at + 22 + j * 3..at + 25 + j * 3]);
            }
            m.fp.copy_from_slice(&d[at + 28..at + 31]);
            m.class0_hp = d[at + 31];
            m.hp = d[at + 32];
            at += 33;
        }
        for i in 0..4 * 2 * 2 * BANDS * CTXS {
            let src = i * 3;
            let dst = i * 11;
            p.coef[dst..dst + 3].copy_from_slice(&tables::DEFAULT_COEF_PROBS[src..src + 3]);
            let ti = tables::DEFAULT_COEF_PROBS[src + 2] as usize * 8;
            let tail = &tables::MODEL_PARETO8[ti..ti + 8];
            p.coef[dst + 3..dst + 11].copy_from_slice(tail);
        }
        for a in &mut p.partition {
            for row in a {
                row.copy_from_slice(&d[at..at + 3]);
                at += 3;
            }
        }
        debug_assert_eq!(at, d.len());
        p
    }
}

#[derive(Clone, Default)]
pub(crate) struct MvCounts {
    pub sign: [u32; 2],
    pub classes: [u32; 11],
    pub class0: [u32; 2],
    pub bits: [[u32; 2]; 10],
    pub class0_fp: [[u32; 4]; 2],
    pub fp: [u32; 4],
    pub class0_hp: [u32; 2],
    pub hp: [u32; 2],
}

#[derive(Clone)]
pub(crate) struct Counts {
    pub partition: [[[u32; 4]; 4]; 4],
    pub skip: [[u32; 2]; 3],
    pub intra: [[u32; 2]; 4],
    pub comp: [[u32; 2]; 5],
    pub comp_ref: [[u32; 2]; 5],
    pub single_ref: [[[u32; 2]; 2]; 5],
    pub mv_mode: [[u32; 4]; 7],
    pub filter: [[u32; 3]; 4],
    pub tx8p: [[u32; 2]; 2],
    pub tx16p: [[u32; 3]; 2],
    pub tx32p: [[u32; 4]; 2],
    pub y_mode: [[u32; 10]; 4],
    pub uv_mode: [[u32; 10]; 10],
    pub mv_joint: [u32; 4],
    pub mv_comp: [MvCounts; 2],
    pub coef: Vec<u32>,
    pub eob: Vec<u32>,
}

impl Default for Counts {
    fn default() -> Self {
        Self {
            partition: Default::default(),
            skip: Default::default(),
            intra: Default::default(),
            comp: Default::default(),
            comp_ref: Default::default(),
            single_ref: Default::default(),
            mv_mode: Default::default(),
            filter: Default::default(),
            tx8p: Default::default(),
            tx16p: Default::default(),
            tx32p: Default::default(),
            y_mode: Default::default(),
            uv_mode: Default::default(),
            mv_joint: Default::default(),
            mv_comp: Default::default(),
            coef: vec![0; 4 * 2 * 2 * BANDS * CTXS * 3],
            eob: vec![0; 4 * 2 * 2 * BANDS * CTXS * 2],
        }
    }
}

impl Counts {
    /// Adds another tile's counts. Adaptation is a function of the summed
    /// counts, so tiles can collect counts independently and merge them.
    pub(crate) fn merge(&mut self, o: &Counts) {
        fn add(a: &mut [u32], b: &[u32]) {
            for (x, y) in a.iter_mut().zip(b) {
                *x += *y;
            }
        }
        for i in 0..4 {
            for j in 0..4 {
                add(&mut self.partition[i][j], &o.partition[i][j]);
            }
            add(&mut self.y_mode[i], &o.y_mode[i]);
            add(&mut self.filter[i], &o.filter[i]);
            add(&mut self.intra[i], &o.intra[i]);
        }
        for i in 0..3 {
            add(&mut self.skip[i], &o.skip[i]);
        }
        for i in 0..5 {
            add(&mut self.comp[i], &o.comp[i]);
            add(&mut self.comp_ref[i], &o.comp_ref[i]);
            add(&mut self.single_ref[i][0], &o.single_ref[i][0]);
            add(&mut self.single_ref[i][1], &o.single_ref[i][1]);
        }
        for i in 0..7 {
            add(&mut self.mv_mode[i], &o.mv_mode[i]);
        }
        for i in 0..2 {
            add(&mut self.tx8p[i], &o.tx8p[i]);
            add(&mut self.tx16p[i], &o.tx16p[i]);
            add(&mut self.tx32p[i], &o.tx32p[i]);
        }
        for i in 0..10 {
            add(&mut self.uv_mode[i], &o.uv_mode[i]);
        }
        add(&mut self.mv_joint, &o.mv_joint);
        for i in 0..2 {
            let (a, b) = (&mut self.mv_comp[i], &o.mv_comp[i]);
            add(&mut a.sign, &b.sign);
            add(&mut a.classes, &b.classes);
            add(&mut a.class0, &b.class0);
            for j in 0..10 {
                add(&mut a.bits[j], &b.bits[j]);
            }
            for j in 0..2 {
                add(&mut a.class0_fp[j], &b.class0_fp[j]);
            }
            add(&mut a.fp, &b.fp);
            add(&mut a.class0_hp, &b.class0_hp);
            add(&mut a.hp, &b.hp);
        }
        add(&mut self.coef, &o.coef);
        add(&mut self.eob, &o.eob);
    }
}

#[inline]
pub(crate) fn coef_count_index(
    tx: usize,
    plane: usize,
    intra: bool,
    band: usize,
    ctx: usize,
) -> usize {
    ((((tx * 2 + plane) * 2 + usize::from(!intra)) * BANDS + band) * CTXS + ctx) * 3
}

#[inline]
pub(crate) fn eob_count_index(
    tx: usize,
    plane: usize,
    intra: bool,
    band: usize,
    ctx: usize,
) -> usize {
    ((((tx * 2 + plane) * 2 + usize::from(!intra)) * BANDS + band) * CTXS + ctx) * 2
}
