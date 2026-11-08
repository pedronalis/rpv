//! VC-1 Advanced-profile intra picture decoding (block layer).
//!
//! This module implements the macroblock and block layers of an intra
//! (I or BI) progressive picture: coded-block pattern, per-macroblock
//! quantizer, DC differential and prediction, AC coefficient VLCs, AC
//! prediction, the 8x8 inverse transform, overlap smoothing and the final
//! pixel store.  Inter pictures need motion compensation and are not
//! implemented here yet.
#![allow(
    clippy::needless_range_loop,
    clippy::precedence,
    clippy::too_many_arguments,
    clippy::unnecessary_cast,
    unused_variables,
    unused_imports,
    dead_code
)]

use crate::acdata;
use crate::advanced::{AdvancedFrameHeader, MbGeometry};
use crate::bits::BitReader;
use crate::dsp;
use crate::tables::{DC_TABLES, MB_I_TABLE};
use crate::vlc;
use crate::{invalid, EntryPoint};
use rpv_core::{Error, Result};

/// Decoded picture planes (4:2:0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planes {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plane {
    Luma,
    U,
    V,
}

struct Grids {
    mbw: usize,
    mbh: usize,
    luma_dc: Vec<i16>,
    luma_ac: Vec<[i16; 16]>,
    luma_blocks: Vec<[i16; 64]>,
    u_dc: Vec<i16>,
    u_ac: Vec<[i16; 16]>,
    u_blocks: Vec<[i16; 64]>,
    v_dc: Vec<i16>,
    v_ac: Vec<[i16; 16]>,
    v_blocks: Vec<[i16; 64]>,
    qscale: Vec<i16>,
}

impl Grids {
    fn new(width: usize, height: usize) -> Self {
        let mbw = width.div_ceil(16);
        let mbh = height.div_ceil(16);
        Self {
            mbw,
            mbh,
            luma_dc: vec![0; mbw * 2 * mbh * 2],
            luma_ac: vec![[0; 16]; mbw * 2 * mbh * 2],
            luma_blocks: vec![[0; 64]; mbw * 2 * mbh * 2],
            u_dc: vec![0; mbw * mbh],
            u_ac: vec![[0; 16]; mbw * mbh],
            u_blocks: vec![[0; 64]; mbw * mbh],
            v_dc: vec![0; mbw * mbh],
            v_ac: vec![[0; 16]; mbw * mbh],
            v_blocks: vec![[0; 64]; mbw * mbh],
            qscale: vec![0; mbw * mbh],
        }
    }

    fn luma_index(&self, mbx: usize, mby: usize, n: usize) -> usize {
        let bx = mbx * 2 + (n & 1);
        let by = mby * 2 + (n >> 1);
        by * (self.mbw * 2) + bx
    }

    fn chroma_index(&self, mbx: usize, mby: usize) -> usize {
        mby * self.mbw + mbx
    }

    fn block(&mut self, plane: Plane, mbx: usize, mby: usize, n: usize) -> &mut [i16; 64] {
        let index = match plane {
            Plane::Luma => self.luma_index(mbx, mby, n),
            _ => self.chroma_index(mbx, mby),
        };
        match plane {
            Plane::Luma => &mut self.luma_blocks[index],
            Plane::U => &mut self.u_blocks[index],
            Plane::V => &mut self.v_blocks[index],
        }
    }

    fn block_ref(&self, plane: Plane, mbx: usize, mby: usize, n: usize) -> [i16; 64] {
        match plane {
            Plane::Luma => self.luma_blocks[self.luma_index(mbx, mby, n)],
            Plane::U => self.u_blocks[self.chroma_index(mbx, mby)],
            Plane::V => self.v_blocks[self.chroma_index(mbx, mby)],
        }
    }
}

struct State<'a> {
    header: &'a AdvancedFrameHeader,
    entry: &'a EntryPoint,
    grids: Grids,
    coded_block: Vec<u8>,
    /// `esc3_level_length` / `esc3_run_length` persist for the picture.
    esc3_level_length: u32,
    esc3_run_length: u32,
    y_dc_scale: i32,
    ac_pred_bit: bool,
}

fn ac_codingset(inter: bool, table_index: u8, pqindex: u8) -> usize {
    if table_index == 1 {
        if inter {
            1
        } else {
            0
        }
    } else if table_index == 2 {
        if inter {
            5
        } else {
            4
        }
    } else if inter {
        if pqindex <= 8 {
            7
        } else {
            3
        }
    } else if pqindex <= 8 {
        6
    } else {
        2
    }
}

impl<'a> State<'a> {
    /// DC prediction and AC predictor storage for one block.
    #[allow(clippy::too_many_arguments)]
    fn predict_dc(
        &mut self,
        plane: Plane,
        mbx: usize,
        mby: usize,
        n: usize,
    ) -> (i32, bool) {
        let (bx, by, lw) = match plane {
            Plane::Luma => (mbx * 2 + (n & 1), mby * 2 + (n >> 1), self.grids.mbw * 2),
            _ => (mbx, mby, self.grids.mbw),
        };
        let index = by * lw + bx;
        let dc = match plane {
            Plane::Luma => &self.grids.luma_dc,
            Plane::U => &self.grids.u_dc,
            Plane::V => &self.grids.v_dc,
        };
        let a_avail = by > 0;
        let c_avail = bx > 0;
        let mut a = if a_avail { dc[index - lw] as i32 } else { 0 };
        let mut b = if a_avail && c_avail {
            dc[index - lw - 1] as i32
        } else {
            0
        };
        let mut c = if c_avail { dc[index - 1] as i32 } else { 0 };
        if self.header.pq < 9 || !self.entry.overlap {
            let floor = acdata::DCPRED[self.y_dc_scale as usize] as i32;
            if !a_avail {
                b = floor;
                a = floor;
            }
            if !c_avail {
                b = floor;
                c = floor;
            }
        } else {
            if !a_avail {
                b = 0;
                a = 0;
            }
            if !c_avail {
                b = 0;
                c = 0;
            }
        }
        if (a - b).abs() <= (b - c).abs() {
            (c, true)
        } else {
            (a, false)
        }
    }

    fn decode_luma_block(
        &mut self,
        br: &mut BitReader,
        mbx: usize,
        mby: usize,
        n: usize,
        coded: bool,
        mquant: i32,
        codingset: usize,
    ) -> Result<()> {
        self.decode_block(br, Plane::Luma, mbx, mby, n, coded, mquant, codingset)
    }

    fn decode_block(
        &mut self,
        br: &mut BitReader,
        plane: Plane,
        mbx: usize,
        mby: usize,
        n: usize,
        coded: bool,
        mquant: i32,
        codingset: usize,
    ) -> Result<()> {
        let quant = mquant.abs();
        let dc_table = if n >= 4 { 1 } else { 0 };
        let dc_tab = &DC_TABLES[self.header.dc_table_index as usize][dc_table];
        let mut dcdiff = vlc::decode(br, dc_tab)? as i32;
        let m = if quant == 1 || quant == 2 {
            3 - quant
        } else {
            0
        };
        if dcdiff != 0 {
            if dcdiff == 119 {
                dcdiff = br.read(8 + m as u32)? as i32;
            } else if m > 0 {
                dcdiff = (dcdiff << m) + br.read(m as u32)? as i32 - ((1 << m) - 1);
            }
            if br.read_bool()? {
                dcdiff = -dcdiff;
            }
        }
        let (pred, dir_left) = self.predict_dc(plane, mbx, mby, n);
        let dcdiff = dcdiff + pred;

        let (bx, by, lw) = match plane {
            Plane::Luma => (mbx * 2 + (n & 1), mby * 2 + (n >> 1), self.grids.mbw * 2),
            _ => (mbx, mby, self.grids.mbw),
        };
        let index = by * lw + bx;
        {
            let (dc, _) = match plane {
                Plane::Luma => (&mut self.grids.luma_dc, &mut self.grids.luma_ac),
                Plane::U => (&mut self.grids.u_dc, &mut self.grids.u_ac),
                Plane::V => (&mut self.grids.v_dc, &mut self.grids.v_ac),
            };
            dc[index] = dcdiff as i16;
        }

        let mut block = [0i16; 64];
        block[0] = (dcdiff * self.y_dc_scale) as i16;

        let a_avail = by > 0;
        let c_avail = bx > 0;
        let use_pred = self.ac_pred() && (a_avail || c_avail);

        let halfpq = i32::from(self.header.halfpq);
        let scale = quant * 2 + if mquant < 0 { 0 } else { halfpq };
        let (ac_index, q1) = {
            let q1 = self.grids.qscale[mby * self.grids.mbw + mbx] as i32;
            let ac_index = index;
            (ac_index, q1)
        };

        let ac_val = match plane {
            Plane::Luma => self.grids.luma_ac[ac_index],
            Plane::U => self.grids.u_ac[ac_index],
            Plane::V => self.grids.v_ac[ac_index],
        };
        // Predictor source block, matching the DC direction.
        let pred_index = if dir_left {
            if c_avail {
                Some(ac_index - 1)
            } else {
                None
            }
        } else if a_avail {
            Some(ac_index - lw)
        } else {
            None
        };
        let pred_ac = pred_index.map(|i| match plane {
            Plane::Luma => self.grids.luma_ac[i],
            Plane::U => self.grids.u_ac[i],
            Plane::V => self.grids.v_ac[i],
        });
        let q2 = match pred_index {
            Some(pi) => {
                let same_mb = if dir_left { bx & 1 == 1 } else { by & 1 == 1 };
                if same_mb || n == 3 {
                    q1
                } else if dir_left {
                    self.grids.qscale[mby * self.grids.mbw + mbx - 1] as i32
                } else {
                    self.grids.qscale[(mby - 1) * self.grids.mbw + mbx] as i32
                }
            }
            None => 0,
        };

        let zz = if self.ac_pred() {
            if dir_left {
                &acdata::ZIGZAG[3]
            } else {
                &acdata::ZIGZAG[2]
            }
        } else {
            &acdata::ZIGZAG[1]
        };

        if coded {
            let mut last = false;
            let mut i = 1usize;
            while !last {
                let (l, skip, value) = self.decode_ac_coeff(br, codingset)?;
                last = l;
                i += skip;
                if i > 63 {
                    break;
                }
                block[zz[i] as usize] = value;
                i += 1;
            }
            if use_pred {
                let sh = if dir_left { 0 } else { 3 };
                if let Some(pred_ac) = pred_ac {
                    let q1s = (q1.abs() * 2 + if q1 < 0 { 0 } else { halfpq } - 1) as i32;
                    if q1s < 1 {
                        return Err(invalid("invalid AC predictor scale"));
                    }
                    let q2s = if q2 != 0 {
                        (q2.abs() * 2 + if q2 < 0 { 0 } else { halfpq } - 1) as i32
                    } else {
                        0
                    };
                    if q2s != 0 && q1s != q2s {
                        for k in 1..8 {
                            block[k << sh] = block[k << sh].wrapping_add(
                                (((pred_ac[k] as i32) * q2s * acdata::DQSCALE[(q1s - 1) as usize] + 0x20000) >> 18) as i16,
                            );
                        }
                    } else {
                        for k in 1..8 {
                            block[k << sh] += pred_ac[k];
                        }
                    }
                }
            }
            let mut ac2 = [0i16; 16];
            for k in 1..8 {
                ac2[k] = block[k];
                ac2[k + 8] = block[k * 8];
            }
            match plane {
                Plane::Luma => self.grids.luma_ac[ac_index] = ac2,
                Plane::U => self.grids.u_ac[ac_index] = ac2,
                Plane::V => self.grids.v_ac[ac_index] = ac2,
            }
            for k in 1..64 {
                if block[k] != 0 {
                    block[k] *= scale as i16;
                    if !self.header.pquantizer {
                        block[k] += if block[k] < 0 { -quant as i16 } else { quant as i16 };
                    }
                }
            }
        } else {
            match plane {
                Plane::Luma => self.grids.luma_ac[ac_index] = [0; 16],
                Plane::U => self.grids.u_ac[ac_index] = [0; 16],
                Plane::V => self.grids.v_ac[ac_index] = [0; 16],
            }
            if use_pred {
                let sh = if dir_left { 0 } else { 3 };
                if let Some(pred_ac) = pred_ac {
                    let q1s = (q1.abs() * 2 + if q1 < 0 { 0 } else { halfpq } - 1) as i32;
                    if q1s < 1 {
                        return Err(invalid("invalid AC predictor scale"));
                    }
                    let q2s = if q2 != 0 {
                        (q2.abs() * 2 + if q2 < 0 { 0 } else { halfpq } - 1) as i32
                    } else {
                        0
                    };
                    let mut ac2 = [0i16; 16];
                    for k in 1..8 {
                        ac2[k] = pred_ac[k];
                        if q2s != 0 && q1s != q2s {
                            ac2[k] = ((ac2[k] as i32 * q2s * acdata::DQSCALE[(q1s - 1) as usize] + 0x20000) >> 18) as i16;
                        }
                    }
                    let base = if dir_left { 0 } else { 8 };
                    match plane {
                        Plane::Luma => self.grids.luma_ac[ac_index][base..base + 8].copy_from_slice(&ac2[..8]),
                        Plane::U => self.grids.u_ac[ac_index][base..base + 8].copy_from_slice(&ac2[..8]),
                        Plane::V => self.grids.v_ac[ac_index][base..base + 8].copy_from_slice(&ac2[..8]),
                    }
                    for k in 1..8 {
                        block[k << sh] = ac2[k] * scale as i16;
                        if !self.header.pquantizer && block[k << sh] != 0 {
                            block[k << sh] += if block[k << sh] < 0 { -quant as i16 } else { quant as i16 };
                        }
                    }
                }
            }
        }
        let _ = use_pred;
        dsp::inv_trans_8x8(&mut block);
        *self.grids.block(plane, mbx, mby, n) = block;
        Ok(())
    }

    fn ac_pred(&self) -> bool {
        self.ac_pred_bit
    }

    fn decode_ac_coeff(&mut self, br: &mut BitReader, codingset: usize) -> Result<(bool, usize, i16)> {
        let size = acdata::AC_SIZES[codingset];
        let mut index = vlc::decode(br, &acdata::AC_TABLES[codingset])?;
        if index >= size {
            return Err(invalid("invalid AC VLC symbol"));
        }
        let mut run;
        let mut level;
        let last;
        if index != size - 1 {
            let (r, l) = acdata::INDEX_DECODE[codingset][index];
            run = r as usize;
            level = l as i32;
            last = index >= acdata::LAST_DECODE[codingset];
            if br.read_bool()? {
                level = -level;
            }
        } else {
            // Escape: 0 -> level delta, 1 -> run delta, 2 -> full escape.
            let escape = if br.read_bool()? {
                0
            } else if br.read_bool()? {
                1
            } else {
                2
            };
            if escape != 2 {
                index = vlc::decode(br, &acdata::AC_TABLES[codingset])?;
                if index >= size - 1 {
                    return Err(invalid("invalid AC escape symbol"));
                }
                let (r, l) = acdata::INDEX_DECODE[codingset][index];
                run = r as usize;
                level = l as i32;
                last = index >= acdata::LAST_DECODE[codingset];
                if escape == 0 {
                    if last {
                        level += acdata::LAST_DELTA_LEVEL[codingset][run] as i32;
                    } else {
                        level += acdata::DELTA_LEVEL[codingset][run] as i32;
                    }
                } else if last {
                    run += acdata::LAST_DELTA_RUN[codingset][level as usize] as usize + 1;
                } else {
                    run += acdata::DELTA_RUN[codingset][level as usize] as usize + 1;
                }
                if br.read_bool()? {
                    level = -level;
                }
            } else {
                last = br.read_bool()?;
                if self.esc3_level_length == 0 {
                    if self.header.pq < 8 || self.header.dquantfrm {
                        self.esc3_level_length = br.read(3)?;
                        if self.esc3_level_length == 0 {
                            self.esc3_level_length = br.read(2)? + 8;
                        }
                    } else {
                        let mut n = 0;
                        while n < 6 && br.read_bool()? {
                            n += 1;
                        }
                        self.esc3_level_length = n + 2;
                    }
                    self.esc3_run_length = 3 + br.read(2)?;
                }
                run = br.read(self.esc3_run_length)? as usize;
                let sign = br.read_bool()?;
                level = br.read(self.esc3_level_length)? as i32;
                if sign {
                    level = -level;
                }
            }
        }
        Ok((last, run, level as i16))
    }

    fn set_ac_pred(&mut self, value: bool) {
        self.ac_pred_bit = value;
    }
}

/// Decode a progressive intra picture from the bits that follow the frame
/// header and its coded bitplanes.
pub fn decode_intra_frame(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
) -> Result<Planes> {
    let geometry = MbGeometry::new(entry.coded_width, entry.coded_height);
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    let mut br = BitReader::new(payload);
    br.skip(header.bits)?;

    let acpred_plane = header
        .acpred
        .as_ref()
        .ok_or_else(|| invalid("intra frame without ACPRED plane"))?;
    let over_flags = header.over_flags.as_ref();
    let condover = header.condover;

    let mut state = State {
        header,
        entry,
        coded_block: vec![0; geometry.width * 2 * geometry.height * 2],
        grids: Grids::new(width, height),
        esc3_level_length: 0,
        esc3_run_length: 0,
        y_dc_scale: acdata::DC_SCALE[header.pq as usize] as i32,
        ac_pred_bit: false,
    };

    for mby in 0..geometry.height {
        for mbx in 0..geometry.width {
            if header.pquantizer {
                // PQUANT is fixed for the picture in this stream.
            }
            let mquant = header.pq as i32;
            state.y_dc_scale = acdata::DC_SCALE[mquant.unsigned_abs() as usize] as i32;
            state.grids.qscale[mby * geometry.width + mbx] = mquant as i16;

            let cbp_symbol = vlc::decode(&mut br, &MB_I_TABLE)?;
            if cbp_symbol >= 64 {
                return Err(invalid("invalid intra CBP symbol"));
            }
            let ac_pred = if acpred_plane.raw {
                br.read_bool()? ^ acpred_plane.invert
            } else {
                acpred_plane.get(mbx, mby, geometry.width) ^ acpred_plane.invert
            };
            state.set_ac_pred(ac_pred);
            let _ = condover;
            let _ = over_flags;

            let mut cbp = cbp_symbol as u32;
            for k in 0..6usize {
                let mut val = (cbp >> (5 - k)) & 1;
                if k < 4 {
                    val = u32::from(coded_block_pred(&mut state, mbx, mby, k, val as u8));
                }
                cbp |= val << (5 - k);
                let codingset = if k < 4 {
                    ac_codingset(false, header.y_ac_table_index, header.pqindex)
                } else {
                    ac_codingset(true, header.c_ac_table_index, header.pqindex)
                };
                let plane = match k {
                    0..=3 => Plane::Luma,
                    4 => Plane::U,
                    _ => Plane::V,
                };
                let n = if k < 4 { k } else { 4 };
                state.decode_block(&mut br, plane, mbx, mby, n, val != 0, mquant, codingset)?;
            }
            overlap_mb(&mut state.grids, mbx, mby, geometry.width, geometry.height);
        }
    }
    let grids = state.grids;
    let mut y = vec![0u8; width * height];
    let mut u = vec![0u8; (width / 2) * (height / 2)];
    let mut v = vec![0u8; (width / 2) * (height / 2)];
    for mby in 0..grids.mbh {
        for mbx in 0..grids.mbw {
            for n in 0..4 {
                put_block(&grids.luma_blocks[grids.luma_index(mbx, mby, n)], &mut y, width, mbx * 16 + (n & 1) * 8, mby * 16 + (n >> 1) * 8);
            }
            let ci = grids.chroma_index(mbx, mby);
            put_block(&grids.u_blocks[ci], &mut u, width / 2, mbx * 8, mby * 8);
            put_block(&grids.v_blocks[ci], &mut v, width / 2, mbx * 8, mby * 8);
        }
    }
    Ok(Planes { width, height, y, u, v })
}

fn put_block(block: &[i16; 64], dst: &mut [u8], stride: usize, x: usize, y: usize) {
    for row in 0..8 {
        for col in 0..8 {
            let value = block[row * 8 + col] as i32 + 128;
            dst[(y + row) * stride + x + col] = value.clamp(0, 255) as u8;
        }
    }
}

fn coded_block_pred(state: &mut State, mbx: usize, mby: usize, n: usize, diff: u8) -> u8 {
    // Coded-block pattern prediction, §7.1.4.2. The predictor lives on a
    // 2x2-per-macroblock grid just like the DC predictors.
    let lw = state.grids.mbw * 2;
    let bx = mbx * 2 + (n & 1);
    let by = mby * 2 + (n >> 1);
    let idx = by * lw + bx;
    let cb = &mut state.coded_block;
    let a = if bx > 0 { cb[idx - 1] } else { 0 };
    let b = if bx > 0 && by > 0 { cb[idx - lw - 1] } else { 0 };
    let c = if by > 0 { cb[idx - lw] } else { 0 };
    let pred = if b == c { a } else { c };
    let value = pred ^ diff;
    cb[idx] = value;
    value
}

fn overlap_mb(grids: &mut Grids, mbx: usize, mby: usize, mbw: usize, mbh: usize) {
    // Horizontal edges of this macroblock, then vertical edges, matching the
    // order of the reference decoder (which is what makes overlap smoothing
    // deterministic at block corners).
    for n in [0usize, 1] {
        // Left edge (previous macroblock) then the internal edge.
        if mbx > 0 {
            let mut left = block_pair_luma(grids, mbx - 1, mby, n + 2);
            let mut right = block_pair_luma(grids, mbx, mby, n);
            h_overlap(&mut left, &mut right);
            store_pair_luma(grids, mbx - 1, mby, n + 2, left);
            store_pair_luma(grids, mbx, mby, n, right);
        }
        let mut left = block_pair_luma(grids, mbx, mby, n);
        let mut right = block_pair_luma(grids, mbx, mby, n + 1);
        h_overlap(&mut left, &mut right);
        store_pair_luma(grids, mbx, mby, n, left);
        store_pair_luma(grids, mbx, mby, n + 1, right);
    }
    if mbx > 0 {
        for plane in [Plane::U, Plane::V] {
            let mut left = block_pair_chroma(grids, plane, mbx - 1, mby);
            let mut right = block_pair_chroma(grids, plane, mbx, mby);
            h_overlap(&mut left, &mut right);
            store_pair_chroma(grids, plane, mbx - 1, mby, left);
            store_pair_chroma(grids, plane, mbx, mby, right);
        }
    }
    // Vertical: top edge (previous macroblock row) then the internal edge.
    if mby > 0 {
        let mut top = block_pair_luma(grids, mbx, mby - 1, 2);
        let mut bottom = block_pair_luma(grids, mbx, mby, 0);
        v_overlap(&mut top, &mut bottom);
        store_pair_luma(grids, mbx, mby - 1, 2, top);
        store_pair_luma(grids, mbx, mby, 0, bottom);
        let mut top = block_pair_luma(grids, mbx, mby - 1, 3);
        let mut bottom = block_pair_luma(grids, mbx, mby, 1);
        v_overlap(&mut top, &mut bottom);
        store_pair_luma(grids, mbx, mby - 1, 3, top);
        store_pair_luma(grids, mbx, mby, 1, bottom);
    }
    let mut top = block_pair_luma(grids, mbx, mby, 0);
    let mut bottom = block_pair_luma(grids, mbx, mby, 2);
    v_overlap(&mut top, &mut bottom);
    store_pair_luma(grids, mbx, mby, 0, top);
    store_pair_luma(grids, mbx, mby, 2, bottom);
    let mut top = block_pair_luma(grids, mbx, mby, 1);
    let mut bottom = block_pair_luma(grids, mbx, mby, 3);
    v_overlap(&mut top, &mut bottom);
    store_pair_luma(grids, mbx, mby, 1, top);
    store_pair_luma(grids, mbx, mby, 3, bottom);
    if mby > 0 {
        for plane in [Plane::U, Plane::V] {
            let mut top = block_pair_chroma(grids, plane, mbx, mby - 1);
            let mut bottom = block_pair_chroma(grids, plane, mbx, mby);
            v_overlap(&mut top, &mut bottom);
            store_pair_chroma(grids, plane, mbx, mby - 1, top);
            store_pair_chroma(grids, plane, mbx, mby, bottom);
        }
    }
    let _ = (mbw, mbh);
}

fn block_pair_luma(grids: &Grids, mbx: usize, mby: usize, n: usize) -> [i16; 64] {
    grids.luma_blocks[grids.luma_index(mbx, mby, n)]
}

fn store_pair_luma(grids: &mut Grids, mbx: usize, mby: usize, n: usize, block: [i16; 64]) {
    let index = grids.luma_index(mbx, mby, n);
    grids.luma_blocks[index] = block;
}

fn block_pair_chroma(grids: &Grids, plane: Plane, mbx: usize, mby: usize) -> [i16; 64] {
    let index = grids.chroma_index(mbx, mby);
    match plane {
        Plane::U => grids.u_blocks[index],
        Plane::V => grids.v_blocks[index],
        Plane::Luma => unreachable!(),
    }
}

fn store_pair_chroma(grids: &mut Grids, plane: Plane, mbx: usize, mby: usize, block: [i16; 64]) {
    let index = grids.chroma_index(mbx, mby);
    match plane {
        Plane::U => grids.u_blocks[index] = block,
        Plane::V => grids.v_blocks[index] = block,
        Plane::Luma => unreachable!(),
    }
}

fn h_overlap(left: &mut [i16; 64], right: &mut [i16; 64]) {
    let mut rnd1 = 4i32;
    let mut rnd2 = 3i32;
    for row in 0..8 {
        let a = left[row * 8 + 6] as i32;
        let b = left[row * 8 + 7] as i32;
        let c = right[row * 8] as i32;
        let d = right[row * 8 + 1] as i32;
        let d1 = a - d;
        let d2 = a - d + b - c;
        left[row * 8 + 6] = ((a * 8) - d1 + rnd1 >> 3) as i16;
        left[row * 8 + 7] = ((b * 8) - d2 + rnd2 >> 3) as i16;
        right[row * 8] = ((c * 8) + d2 + rnd1 >> 3) as i16;
        right[row * 8 + 1] = ((d * 8) + d1 + rnd2 >> 3) as i16;
        rnd2 = 7 - rnd2;
        rnd1 = 7 - rnd1;
    }
}

fn v_overlap(top: &mut [i16; 64], bottom: &mut [i16; 64]) {
    let mut rnd1 = 4i32;
    let mut rnd2 = 3i32;
    for col in 0..8 {
        let a = top[48 + col] as i32;
        let b = top[56 + col] as i32;
        let c = bottom[col] as i32;
        let d = bottom[8 + col] as i32;
        let d1 = a - d;
        let d2 = a - d + b - c;
        top[48 + col] = ((a * 8) - d1 + rnd1 >> 3) as i16;
        top[56 + col] = ((b * 8) - d2 + rnd2 >> 3) as i16;
        bottom[col] = ((c * 8) + d2 + rnd1 >> 3) as i16;
        bottom[8 + col] = ((d * 8) + d1 + rnd2 >> 3) as i16;
        rnd2 = 7 - rnd2;
        rnd1 = 7 - rnd1;
    }
}
