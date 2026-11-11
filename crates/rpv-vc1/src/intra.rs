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
use crate::{EntryPoint, invalid};
use rpv_core::{Error, Result};

/// Validate externally supplied full-frame 4:2:0 planes before sampling.
pub(crate) fn validate_planes(width: usize, height: usize, planes: &Planes) -> Result<()> {
    if width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || planes.width != width
        || planes.height != height
        || planes.y.len() != width * height
        || planes.u.len() != (width / 2) * (height / 2)
        || planes.v.len() != (width / 2) * (height / 2)
    {
        return Err(invalid("VC-1 incompatible reference planes"));
    }
    Ok(())
}

/// Decoded picture planes (4:2:0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planes {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plane {
    Luma,
    U,
    V,
}

pub(crate) struct Grids {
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
    pub(crate) fn new(width: usize, height: usize) -> Self {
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

pub(crate) struct State<'a> {
    pub(crate) header: &'a AdvancedFrameHeader,
    pub(crate) entry: &'a EntryPoint,
    pub(crate) grids: Grids,
    pub(crate) coded_block: Vec<u8>,
    /// `esc3_level_length` / `esc3_run_length` persist for the picture and
    /// are shared with the inter blocks of a P picture.
    pub(crate) esc3_level_length: u32,
    pub(crate) esc3_run_length: u32,
    y_dc_scale: i32,
    ac_pred_bit: bool,
    /// For intra blocks inside a P picture the reference restricts DC/AC
    /// prediction to intra-coded neighbours; `None` means normal availability.
    avail_override: Option<(bool, bool)>,
    field_scan: bool,
    /// Field-DCT block of an interlaced frame (FIELDTX).
    fieldtx: bool,
    /// The picture uses frame-interlaced coding (FCM 1).
    field_interlaced: bool,
    /// The current block row is the first row of a slice, so the row above is
    /// not a valid predictor even though it belongs to the same picture.
    slice_first_line: bool,
    /// Simple/Main intra frame prediction: DC boundary value, no rescaling.
    frame_pred: bool,
}

pub fn ac_codingset(inter: bool, table_index: u8, pqindex: u8) -> usize {
    if table_index == 1 {
        if inter { 1 } else { 0 }
    } else if table_index == 2 {
        if inter { 5 } else { 4 }
    } else if inter {
        if pqindex <= 8 { 7 } else { 3 }
    } else if pqindex <= 8 {
        6
    } else {
        2
    }
}

impl<'a> State<'a> {
    pub(crate) fn new(
        header: &'a AdvancedFrameHeader,
        entry: &'a EntryPoint,
        width: usize,
        height: usize,
    ) -> Self {
        Self {
            header,
            entry,
            grids: Grids::new(width, height),
            coded_block: vec![0; width.div_ceil(16) * 2 * height.div_ceil(16) * 2],
            esc3_level_length: 0,
            esc3_run_length: 0,
            y_dc_scale: acdata::DC_SCALE[header.pq as usize] as i32,
            ac_pred_bit: false,
            avail_override: None,
            field_scan: false,
            fieldtx: false,
            field_interlaced: false,
            slice_first_line: false,
            frame_pred: false,
        }
    }

    /// DC prediction and AC predictor storage for one block.
    #[allow(clippy::too_many_arguments)]
    fn predict_dc(&mut self, plane: Plane, mbx: usize, mby: usize, n: usize) -> (i32, bool) {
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
        if self.frame_pred {
            // Simple/Main intra frames use the DC boundary value when the
            // neighbour is outside the picture (8.1.1.7).
            let outer = acdata::DCPRED[self.y_dc_scale.clamp(0, 31) as usize];
            let first_line = by == 0 && (n == 0 || n == 1);
            let first_col = bx == 0 && (n == 0 || n == 2);
            let mut a = if by > 0 { dc[index - lw] as i32 } else { outer };
            let mut b = if by > 0 && bx > 0 {
                dc[index - lw - 1] as i32
            } else {
                outer
            };
            let mut c = if bx > 0 { dc[index - 1] as i32 } else { outer };
            if first_line {
                a = outer;
                b = outer;
            }
            if first_col {
                b = outer;
                c = outer;
            }
            return if (a - b).abs() <= (b - c).abs() {
                (c, true)
            } else {
                (a, false)
            };
        }
        let (a_avail, c_avail) = self.avail_override.unwrap_or((
            by > 0 && (!self.slice_first_line || n == 2 || n == 3),
            bx > 0,
        ));
        let mut a = if a_avail { dc[index - lw] as i32 } else { 0 };
        let mut b = if a_avail && c_avail {
            dc[index - lw - 1] as i32
        } else {
            0
        };
        let mut c = if c_avail { dc[index - 1] as i32 } else { 0 };
        if !a_avail {
            b = 0;
            a = 0;
        }
        if !c_avail {
            b = 0;
            c = 0;
        }
        // Rescale neighbours whose macroblock quantizer differs (7.1.3.3).
        let mb_pos = mby * self.grids.mbw + mbx;
        let q1 = (self.grids.qscale[mb_pos] as i32).abs();
        let dqscale_index = if q1 > 0 {
            acdata::DC_SCALE[q1 as usize] as i32 - 1
        } else {
            -1
        };
        if dqscale_index < 0 {
            return (0, false);
        }
        let rescale = |value: i32, q2: i32| -> i32 {
            if q2 != 0 && q2 != q1 {
                ((value as i64
                    * acdata::DC_SCALE[q2 as usize] as i64
                    * acdata::DQSCALE[dqscale_index as usize] as i64
                    + 0x20000)
                    >> 18) as i32
            } else {
                value
            }
        };
        if c_avail && n != 1 && n != 3 {
            let q2 = (self.grids.qscale[mby * self.grids.mbw + mbx - 1] as i32).abs();
            c = rescale(c, q2);
        }
        if a_avail && n != 2 && n != 3 {
            let q2 = (self.grids.qscale[(mby - 1) * self.grids.mbw + mbx] as i32).abs();
            a = rescale(a, q2);
        }
        if a_avail && c_avail && n != 3 {
            let mut off = mb_pos;
            if n != 1 {
                off -= 1;
            }
            if n != 2 {
                off -= self.grids.mbw;
            }
            let q2 = (self.grids.qscale[off] as i32).abs();
            b = rescale(b, q2);
        }
        if c_avail && (!a_avail || (a - b).abs() <= (b - c).abs()) {
            (c, true)
        } else if a_avail {
            (a, false)
        } else {
            (0, true)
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

    pub(crate) fn decode_block(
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
        // The DC scale is a function of the macroblock quantizer; the
        // reference sets it before every intra block, including the intra
        // blocks carried by field P/B pictures.
        self.y_dc_scale = acdata::DC_SCALE[quant.min(31) as usize] as i32;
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
        let (pred, mut dir_left) = self.predict_dc(plane, mbx, mby, n);
        let raw_dc = dcdiff;
        let dcdiff = dcdiff + pred;
        // Intra blocks inside a P picture refine the prediction direction from
        // the neighbour availability (7.1.3.3).
        if let Some((a_avail, c_avail)) = self.avail_override {
            if !a_avail {
                dir_left = true;
            }
            if !c_avail {
                dir_left = false;
            }
        }
        let frame_pred = self.frame_pred;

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

        let (a_avail, c_avail) = self.avail_override.unwrap_or((
            by > 0 && (!self.slice_first_line || n == 2 || n == 3),
            bx > 0,
        ));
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
            if c_avail { Some(ac_index - 1) } else { None }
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
                // Only luma blocks that share the current macroblock reuse its
                // quantizer; chroma always takes the neighbour's (7.1.3.4).
                let same_mb = match plane {
                    Plane::Luma => {
                        if dir_left {
                            bx & 1 == 1
                        } else {
                            by & 1 == 1
                        }
                    }
                    _ => false,
                };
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

        let zz = if self.fieldtx || self.field_interlaced {
            if self.ac_pred() && use_pred {
                if dir_left {
                    &acdata::ZIGZAG[3]
                } else {
                    &acdata::ZIGZAG[2]
                }
            } else {
                &crate::interlacedata::zzi_interlaced_8x8
            }
        } else if self.field_scan {
            &crate::interlacedata::zzi_interlaced_8x8
        } else if self.avail_override.is_some() {
            // Intra blocks inside a P picture always use the inter 8x8 scan
            // for progressive frames (7.1.4.3).
            &acdata::ZIGZAG[0]
        } else if self.ac_pred() {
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
                    let base = if dir_left { 0 } else { 8 };
                    if !frame_pred && q2s != 0 && q1s != q2s {
                        for k in 1..8 {
                            block[k << sh] = block[k << sh].wrapping_add(
                                (((pred_ac[base + k] as i32)
                                    * q2s
                                    * acdata::DQSCALE[(q1s - 1) as usize]
                                    + 0x20000)
                                    >> 18) as i16,
                            );
                        }
                    } else {
                        for k in 1..8 {
                            block[k << sh] += pred_ac[base + k];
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
                        block[k] += if block[k] < 0 {
                            -quant as i16
                        } else {
                            quant as i16
                        };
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
                    let src_base = if dir_left { 0 } else { 8 };
                    for k in 1..8 {
                        ac2[k] = pred_ac[src_base + k];
                        if q2s != 0 && q1s != q2s {
                            ac2[k] = ((ac2[k] as i32 * q2s * acdata::DQSCALE[(q1s - 1) as usize]
                                + 0x20000)
                                >> 18) as i16;
                        }
                    }
                    let base = if dir_left { 0 } else { 8 };
                    match plane {
                        Plane::Luma => {
                            self.grids.luma_ac[ac_index][base..base + 8].copy_from_slice(&ac2[..8])
                        }
                        Plane::U => {
                            self.grids.u_ac[ac_index][base..base + 8].copy_from_slice(&ac2[..8])
                        }
                        Plane::V => {
                            self.grids.v_ac[ac_index][base..base + 8].copy_from_slice(&ac2[..8])
                        }
                    }
                    for k in 1..8 {
                        block[k << sh] = ac2[k] * scale as i16;
                        if !self.header.pquantizer && block[k << sh] != 0 {
                            block[k << sh] += if block[k << sh] < 0 {
                                -quant as i16
                            } else {
                                quant as i16
                            };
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

    fn decode_ac_coeff(
        &mut self,
        br: &mut BitReader,
        codingset: usize,
    ) -> Result<(bool, usize, i16)> {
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
                        while n < 6 && !br.read_bool()? {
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

    pub(crate) fn set_ac_pred(&mut self, value: bool) {
        self.ac_pred_bit = value;
    }

    pub(crate) fn set_avail(&mut self, above: bool, left: bool) {
        self.avail_override = Some((above, left));
    }

    /// Intra blocks of a field-coded inter picture use the interlaced scan.
    pub(crate) fn set_fieldtx(&mut self, value: bool) {
        self.fieldtx = value;
    }

    pub(crate) fn set_field_interlaced(&mut self, value: bool) {
        self.field_interlaced = value;
    }

    pub(crate) fn set_field_scan(&mut self, value: bool) {
        self.field_scan = value;
    }

    pub(crate) fn set_slice_first_line(&mut self, value: bool) {
        self.slice_first_line = value;
    }

    pub(crate) fn set_frame_pred(&mut self, value: bool) {
        self.frame_pred = value;
    }

    pub(crate) fn set_y_dc_scale(&mut self, quant: i32) {
        self.y_dc_scale = acdata::DC_SCALE[quant.clamp(0, 31) as usize] as i32;
    }

    pub(crate) fn clear_avail(&mut self) {
        self.avail_override = None;
    }

    pub(crate) fn set_qscale(&mut self, mbx: usize, mby: usize, qscale: i16) {
        self.grids.qscale[mby * self.grids.mbw + mbx] = qscale;
    }

    pub(crate) fn block(&self, plane: Plane, mbx: usize, mby: usize, n: usize) -> [i16; 64] {
        self.grids.block_ref(plane, mbx, mby, n)
    }
}

/// Reconstruct a whole-frame skipped P picture.
///
/// A skipped P frame carries no payload: the decoder repeats the previous
/// reconstruction (SMPTE 421M 7.1.1.5).  Kept next to the intra path so the
/// frame layer can build the first three pictures of a stream.
pub fn decode_skipped_frame(previous: &Planes) -> Planes {
    previous.clone()
}

/// Decode a progressive intra picture from the bits that follow the frame
/// header and its coded bitplanes.
pub fn decode_intra_frame(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
) -> Result<Planes> {
    decode_intra_frame_slices(payload, entry, header, &[])
}

/// Decode an intra picture that may be split into resync-marker slices.
pub fn decode_intra_frame_slices(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    slices: &[crate::Slice],
) -> Result<Planes> {
    let mut esc3 = crate::Esc3::default();
    decode_intra_frame_slices_state(payload, entry, header, slices, &mut esc3)
}

/// Per-macroblock quantizer for pictures with DQUANT enabled (7.1.1.33).
#[allow(clippy::too_many_arguments)]
pub(crate) fn get_mquant(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
    entry: &EntryPoint,
    mbx: usize,
    mby: usize,
    geometry: MbGeometry,
) -> Result<i32> {
    let pq = header.pq as i32;
    if !header.dquantfrm {
        return Ok(pq);
    }
    let mut mquant = pq;
    let mut edges = 0u32;
    match header.dqprofile {
        3 => {
            if header.dqbilevel {
                mquant = if br.read_bool()? {
                    -(header.altpq as i32)
                } else {
                    pq
                };
            } else {
                let diff = br.read(3)? as i32;
                mquant = if diff == 7 {
                    -(br.read(5)? as i32)
                } else {
                    -pq - diff
                };
            }
        }
        // DQPROFILE: 0 four edges, 1 double edges, 2 single edge, 3 all.
        1 => edges = (3u32 << header.dqsbedge) % 15,
        2 => edges = 1 << header.dqsbedge,
        0 => edges = 15,
        _ => {}
    }
    let edge = |flag: u32, at_edge: bool| flag != 0 && at_edge;
    if edge(edges & 1, mbx == 0)
        || edge(edges & 2, mby == 0)
        || edge(edges & 4, mbx + 1 == geometry.width)
        || edge(edges & 8, mby + 1 == geometry.height)
    {
        mquant = -(header.altpq as i32);
    }
    if mquant == 0 || !(-31..=31).contains(&mquant) {
        // The reference overrides an invalid quantizer with 1.
        mquant = 1;
    }
    Ok(mquant)
}

/// Decode an intra picture with decoder-lifetime escape-3 state.
pub fn decode_intra_frame_slices_state(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    slices: &[crate::Slice],
    esc3: &mut crate::Esc3,
) -> Result<Planes> {
    let geometry = MbGeometry::new(entry.coded_width, entry.coded_height);
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    // The reference clears the level width at every picture boundary while
    // the run width survives in the decoder context.
    esc3.level_length = 0;
    let unescaped = crate::unescape(payload);

    let acpred_plane = header
        .acpred
        .as_ref()
        .ok_or_else(|| invalid("intra frame without ACPRED plane"))?;
    let over_flags = header.over_flags.as_ref();
    let condover = header.condover;
    let interlaced = header.fcm == crate::advanced::FCM_FRAME_INTERLACE;
    let fieldtx_plane = header.fieldtx.as_ref();
    let mut fieldtx_map = vec![0u8; geometry.width * geometry.height];

    let mut state = State {
        header,
        entry,
        coded_block: vec![0; geometry.width * 2 * geometry.height * 2],
        grids: Grids::new(width, height),
        esc3_level_length: esc3.level_length,
        esc3_run_length: esc3.run_length,
        y_dc_scale: acdata::DC_SCALE[header.pq as usize] as i32,
        ac_pred_bit: false,
        avail_override: None,
        field_scan: false,
        fieldtx: false,
        field_interlaced: header.fcm == crate::advanced::FCM_FRAME_INTERLACE,
        slice_first_line: false,
        frame_pred: false,
    };

    let mut parts: Vec<(usize, usize, &[u8], usize)> = Vec::new();
    let first_end = slices
        .first()
        .map(|s| s.mby_start)
        .unwrap_or(geometry.height)
        .min(geometry.height);
    if first_end > 0 {
        parts.push((0, first_end, unescaped.as_slice(), header.bits));
    }
    for (index, slice) in slices.iter().enumerate() {
        let start = slice.mby_start.min(geometry.height);
        let end = slices
            .get(index + 1)
            .map(|s| s.mby_start)
            .unwrap_or(geometry.height)
            .min(geometry.height);
        if start < end {
            parts.push((start, end, slice.payload.as_slice(), slice.bit_offset));
        }
    }
    let ranges: Vec<(usize, usize)> = parts
        .iter()
        .map(|(start, end, _, _)| (*start, *end))
        .collect();
    for (start_row, end_row, data, bit_offset) in parts {
        let mut br = BitReader::new_at(data, bit_offset)?;
        state.esc3_level_length = 0;
        for mby in start_row..end_row {
            state.slice_first_line = mby == start_row;
            for mbx in 0..geometry.width {
                if header.pquantizer {
                    // PQUANT is fixed for the picture in this stream.
                }
                let fieldtx = match fieldtx_plane {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, geometry.width),
                    None => false,
                };
                state.fieldtx = fieldtx;
                fieldtx_map[mby * geometry.width + mbx] = u8::from(fieldtx);
                let cbp_symbol = vlc::decode(&mut br, &MB_I_TABLE)?;
                if cbp_symbol >= 64 {
                    return Err(invalid("invalid intra CBP symbol"));
                }
                let ac_pred = if acpred_plane.raw {
                    br.read_bool()?
                } else {
                    acpred_plane.get(mbx, mby, geometry.width)
                };
                state.set_ac_pred(ac_pred);
                let _ = condover;
                let _ = over_flags;
                let mquant = get_mquant(&mut br, header, entry, mbx, mby, geometry)?;
                state.y_dc_scale = acdata::DC_SCALE[mquant.unsigned_abs() as usize] as i32;
                state.grids.qscale[mby * geometry.width + mbx] = mquant as i16;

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
                overlap_h(
                    &mut state.grids,
                    mbx,
                    mby,
                    geometry.width,
                    over_flags,
                    header.pq,
                    condover,
                );
                // Vertical overlap trails one macroblock column behind so that the
                // horizontal pass of the next macroblock runs first, matching the
                // reference decoder's edge order at block corners.
                if mbx > 0 {
                    overlap_v(
                        &mut state.grids,
                        mbx - 1,
                        mby,
                        geometry.width,
                        geometry.height,
                        over_flags,
                        header.pq,
                        condover,
                        state.slice_first_line,
                    );
                }
                if mbx + 1 == geometry.width {
                    overlap_v(
                        &mut state.grids,
                        mbx,
                        mby,
                        geometry.width,
                        geometry.height,
                        over_flags,
                        header.pq,
                        condover,
                        state.slice_first_line,
                    );
                }
            }
        }
    }
    esc3.level_length = state.esc3_level_length;
    esc3.run_length = state.esc3_run_length;
    let grids = state.grids;
    // Reconstruct the full macroblock grid: the reference keeps the rows of
    // a partial last macroblock row and its in-loop filter reads them.
    let work_height = geometry.height * 16;
    let work_uv_height = geometry.height * 8;
    let mut y = vec![0u8; width * work_height];
    let mut u = vec![0u8; (width / 2) * work_uv_height];
    let mut v = vec![0u8; (width / 2) * work_uv_height];
    for mby in 0..grids.mbh {
        for mbx in 0..grids.mbw {
            let fieldtx = fieldtx_map[mby * grids.mbw + mbx] != 0;
            for n in 0..4 {
                let block = &grids.luma_blocks[grids.luma_index(mbx, mby, n)];
                if fieldtx {
                    put_field_block(
                        block,
                        &mut y,
                        width,
                        mbx * 16 + (n & 1) * 8,
                        mby * 16 + ((n & 2) >> 1),
                        height,
                    );
                } else {
                    put_block(
                        block,
                        &mut y,
                        width,
                        mbx * 16 + (n & 1) * 8,
                        mby * 16 + (n >> 1) * 8,
                    );
                }
            }
            let ci = grids.chroma_index(mbx, mby);
            put_block(&grids.u_blocks[ci], &mut u, width / 2, mbx * 8, mby * 8);
            put_block(&grids.v_blocks[ci], &mut v, width / 2, mbx * 8, mby * 8);
        }
    }
    if entry.loop_filter {
        // The in-loop filter never crosses a resync-marker slice boundary;
        // run the same filter on each slice as its own small picture.
        for (start_row, end_row) in ranges {
            let y0 = start_row * 16;
            let y1 = end_row.min(geometry.height) * 16;
            if y0 >= y1 {
                continue;
            }
            let c0 = start_row * 8;
            let c1 = end_row.min(geometry.height) * 8;
            let cw = width / 2;
            let mut sy = y[y0 * width..y1 * width].to_vec();
            let mut su = u[c0 * cw..c1 * cw].to_vec();
            let mut sv = v[c0 * cw..c1 * cw].to_vec();
            if interlaced {
                let flags =
                    fieldtx_map[start_row * geometry.width..end_row * geometry.width].to_vec();
                loop_filter_frame_interlaced(
                    &mut sy,
                    &mut su,
                    &mut sv,
                    width,
                    y1 - y0,
                    header.pq as i32,
                    &flags,
                );
            } else {
                loop_filter_frame(&mut sy, &mut su, &mut sv, width, y1 - y0, header.pq as i32);
            }
            y[y0 * width..y1 * width].copy_from_slice(&sy);
            u[c0 * cw..c1 * cw].copy_from_slice(&su);
            v[c0 * cw..c1 * cw].copy_from_slice(&sv);
        }
    }
    let mut planes = Planes {
        width,
        height,
        y: vec![0u8; width * height],
        u: vec![0u8; (width / 2) * (height / 2)],
        v: vec![0u8; (width / 2) * (height / 2)],
    };
    planes.y.copy_from_slice(&y[..width * height]);
    planes.u.copy_from_slice(&u[..(width / 2) * (height / 2)]);
    planes.v.copy_from_slice(&v[..(width / 2) * (height / 2)]);
    Ok(planes)
}

/// Field-DCT luma block: rows are written on every other frame line, and the
/// last macroblock row of a frame may be partial.
fn put_field_block(
    block: &[i16; 64],
    dst: &mut [u8],
    stride: usize,
    x: usize,
    y: usize,
    height: usize,
) {
    for row in 0..8 {
        let line = y + 2 * row;
        if line >= height {
            break;
        }
        for col in 0..8 {
            let value = block[row * 8 + col] as i32 + 128;
            dst[line * stride + x + col] = value.clamp(0, 255) as u8;
        }
    }
}

pub(crate) fn put_block(block: &[i16; 64], dst: &mut [u8], stride: usize, x: usize, y: usize) {
    let height = dst.len() / stride;
    for row in 0..8 {
        if y + row >= height {
            break;
        }
        for col in 0..8 {
            let value = block[row * 8 + col] as i32 + 128;
            dst[(y + row) * stride + x + col] = value.clamp(0, 255) as u8;
        }
    }
}

pub(crate) fn coded_block_pred(
    state: &mut State,
    mbx: usize,
    mby: usize,
    n: usize,
    diff: u8,
) -> u8 {
    // Coded-block pattern prediction, §7.1.4.2. The predictor lives on a
    // 2x2-per-macroblock grid just like the DC predictors.
    let lw = state.grids.mbw * 2;
    let bx = mbx * 2 + (n & 1);
    let by = mby * 2 + (n >> 1);
    let idx = by * lw + bx;
    let cb = &mut state.coded_block;
    let above = by > 0 && (!state.slice_first_line || n == 2 || n == 3);
    let a = if bx > 0 { cb[idx - 1] } else { 0 };
    let b = if bx > 0 && above { cb[idx - lw - 1] } else { 0 };
    let c = if above { cb[idx - lw] } else { 0 };
    let pred = if b == c { a } else { c };
    let value = pred ^ diff;
    cb[idx] = value;
    value
}

fn over_bit(
    plane: Option<&crate::bitplane::Bitplane>,
    mbx: usize,
    mby: usize,
    width: usize,
) -> bool {
    match plane {
        Some(plane) => plane.get(mbx, mby, width),
        None => true,
    }
}

fn overlap_h(
    grids: &mut Grids,
    mbx: usize,
    mby: usize,
    mbw: usize,
    over_flags: Option<&crate::bitplane::Bitplane>,
    pq: u8,
    condover: u8,
) {
    use crate::advanced::{CONDOVER_ALL, CONDOVER_NONE};
    if condover == CONDOVER_NONE && pq < 9 {
        return;
    }
    let all = pq >= 9 || condover == CONDOVER_ALL;
    let cur_over = over_bit(over_flags, mbx, mby, mbw);
    let left_over = if mbx > 0 {
        over_bit(over_flags, mbx - 1, mby, mbw)
    } else {
        false
    };

    let h_left = mbx > 0 && (all || (cur_over && left_over));
    // Reference order: left/top, internal top, left/bottom, internal bottom,
    // then chroma.
    if h_left {
        let mut left = block_pair_luma(grids, mbx - 1, mby, 1);
        let mut right = block_pair_luma(grids, mbx, mby, 0);
        h_overlap(&mut left, &mut right);
        store_pair_luma(grids, mbx - 1, mby, 1, left);
        store_pair_luma(grids, mbx, mby, 0, right);
    }
    if all || cur_over {
        let mut left = block_pair_luma(grids, mbx, mby, 0);
        let mut right = block_pair_luma(grids, mbx, mby, 1);
        h_overlap(&mut left, &mut right);
        store_pair_luma(grids, mbx, mby, 0, left);
        store_pair_luma(grids, mbx, mby, 1, right);
    }
    if h_left {
        let mut left = block_pair_luma(grids, mbx - 1, mby, 3);
        let mut right = block_pair_luma(grids, mbx, mby, 2);
        h_overlap(&mut left, &mut right);
        store_pair_luma(grids, mbx - 1, mby, 3, left);
        store_pair_luma(grids, mbx, mby, 2, right);
    }
    if all || cur_over {
        let mut left = block_pair_luma(grids, mbx, mby, 2);
        let mut right = block_pair_luma(grids, mbx, mby, 3);
        h_overlap(&mut left, &mut right);
        store_pair_luma(grids, mbx, mby, 2, left);
        store_pair_luma(grids, mbx, mby, 3, right);
    }
    if h_left {
        for plane in [Plane::U, Plane::V] {
            let mut left = block_pair_chroma(grids, plane, mbx - 1, mby);
            let mut right = block_pair_chroma(grids, plane, mbx, mby);
            h_overlap(&mut left, &mut right);
            store_pair_chroma(grids, plane, mbx - 1, mby, left);
            store_pair_chroma(grids, plane, mbx, mby, right);
        }
    }
}

fn overlap_v(
    grids: &mut Grids,
    mbx: usize,
    mby: usize,
    mbw: usize,
    mbh: usize,
    over_flags: Option<&crate::bitplane::Bitplane>,
    pq: u8,
    condover: u8,
    slice_first_line: bool,
) {
    use crate::advanced::{CONDOVER_ALL, CONDOVER_NONE};
    if condover == CONDOVER_NONE && pq < 9 {
        return;
    }
    let all = pq >= 9 || condover == CONDOVER_ALL;
    let cur_over = over_bit(over_flags, mbx, mby, mbw);
    let top_over = if mby > 0 {
        over_bit(over_flags, mbx, mby - 1, mbw)
    } else {
        false
    };

    let v_top = mby > 0 && !slice_first_line && (all || (cur_over && top_over));
    if v_top {
        let mut top = block_pair_luma(grids, mbx, mby - 1, 2);
        let mut bottom = block_pair_luma(grids, mbx, mby, 0);
        v_overlap(&mut top, &mut bottom);
        store_pair_luma(grids, mbx, mby - 1, 2, top);
        store_pair_luma(grids, mbx, mby, 0, bottom);
    }
    if v_top {
        let mut top = block_pair_luma(grids, mbx, mby - 1, 3);
        let mut bottom = block_pair_luma(grids, mbx, mby, 1);
        v_overlap(&mut top, &mut bottom);
        store_pair_luma(grids, mbx, mby - 1, 3, top);
        store_pair_luma(grids, mbx, mby, 1, bottom);
    }
    if all || cur_over {
        let mut top = block_pair_luma(grids, mbx, mby, 0);
        let mut bottom = block_pair_luma(grids, mbx, mby, 2);
        v_overlap(&mut top, &mut bottom);
        store_pair_luma(grids, mbx, mby, 0, top);
        store_pair_luma(grids, mbx, mby, 2, bottom);
    }
    if all || cur_over {
        let mut top = block_pair_luma(grids, mbx, mby, 1);
        let mut bottom = block_pair_luma(grids, mbx, mby, 3);
        v_overlap(&mut top, &mut bottom);
        store_pair_luma(grids, mbx, mby, 1, top);
        store_pair_luma(grids, mbx, mby, 3, bottom);
    }
    if v_top {
        for plane in [Plane::U, Plane::V] {
            let mut top = block_pair_chroma(grids, plane, mbx, mby - 1);
            let mut bottom = block_pair_chroma(grids, plane, mbx, mby);
            v_overlap(&mut top, &mut bottom);
            store_pair_chroma(grids, plane, mbx, mby - 1, top);
            store_pair_chroma(grids, plane, mbx, mby, bottom);
        }
    }
    let _ = mbh;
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

pub(crate) fn h_overlap(left: &mut [i16; 64], right: &mut [i16; 64]) {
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

pub(crate) fn v_overlap(top: &mut [i16; 64], bottom: &mut [i16; 64]) {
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

// VC-1 in-loop deblocking filter (SMPTE 421M 8.6).  The reference decoder
// runs it during the macroblock loop, trailing the reconstruction by two rows
// and two columns; applying the same sequence to the completed frame gives the
// same pixels.
const LEFT_EDGE: u32 = 1 << 0;
const RIGHT_EDGE: u32 = 1 << 1;
const TOP_EDGE: u32 = 1 << 2;
const BOTTOM_EDGE: u32 = 1 << 3;

pub(crate) fn filter_line(buf: &mut [u8], off: isize, stride: isize, pq: i32) -> bool {
    let get = |i: isize| buf[(off + i * stride) as usize] as i32;
    let a0 = (2 * (get(-2) - get(1)) - 5 * (get(-1) - get(0)) + 4) >> 3;
    let a0_sign = a0 >> 31;
    let a0_abs = (a0 ^ a0_sign) - a0_sign;
    if a0_abs < pq {
        let a1 = ((2 * (get(-4) - get(-1)) - 5 * (get(-3) - get(-2)) + 4) >> 3).abs();
        let a2 = ((2 * (get(0) - get(3)) - 5 * (get(1) - get(2)) + 4) >> 3).abs();
        if a1 < a0_abs || a2 < a0_abs {
            let clip = get(-1) - get(0);
            let clip_sign = clip >> 31;
            let clip_abs = ((clip ^ clip_sign) - clip_sign) >> 1;
            if clip_abs != 0 {
                let a3 = a1.min(a2);
                let d = 5 * (a3 - a0_abs);
                let mut d_sign = d >> 31;
                let mut d = ((d ^ d_sign) - d_sign) >> 3;
                d_sign ^= a0_sign;
                if (d_sign ^ clip_sign) == 0 {
                    d = d.min(clip_abs);
                    d = (d ^ d_sign) - d_sign;
                    let left = (get(-1) - d).clamp(0, 255) as u8;
                    let right = (get(0) + d).clamp(0, 255) as u8;
                    buf[(off - stride) as usize] = left;
                    buf[off as usize] = right;
                }
                return true;
            }
        }
    }
    false
}

pub(crate) fn loop_filter_edge(
    buf: &mut [u8],
    base: isize,
    step: isize,
    stride: isize,
    len: usize,
    pq: i32,
) {
    for i in (0..len).step_by(4) {
        let off = base + i as isize * step;
        if filter_line(buf, off + 2 * step, stride, pq) {
            filter_line(buf, off, stride, pq);
            filter_line(buf, off + step, stride, pq);
            filter_line(buf, off + 3 * step, stride, pq);
        }
    }
}

pub(crate) fn v_filter(buf: &mut [u8], base: isize, stride: usize, len: usize, pq: i32) {
    loop_filter_edge(buf, base, 1, stride as isize, len, pq);
}

pub(crate) fn h_filter(buf: &mut [u8], base: isize, stride: usize, len: usize, pq: i32) {
    loop_filter_edge(buf, base, stride as isize, 1, len, pq);
}

#[allow(clippy::too_many_arguments)]
fn loop_filter_block(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    luma_stride: usize,
    chroma_stride: usize,
    mbx: usize,
    mby: usize,
    flags: u32,
    vertical: bool,
    pq: i32,
    pad: usize,
    mode: u8,
) {
    let luma = ((pad + mby * 16) * luma_stride + pad + mbx * 16) as isize;
    let chroma = ((pad + mby * 8) * chroma_stride + pad + mbx * 8) as isize;
    let (start, end) = match mode {
        1 => (0, 4),
        2 => (4, 6),
        _ => (0, 6),
    };
    for i in start..end {
        if vertical {
            if (i & 5) == 1 {
                continue;
            }
            if (flags & TOP_EDGE) != 0 && (i & 2) == 0 {
                continue;
            }
            if i < 4 {
                let base = luma + ((i & 2) * 4 * luma_stride + (i & 1) * 8) as isize;
                v_filter(y, base, luma_stride, 16, pq);
            } else {
                v_filter(if i == 4 { u } else { v }, chroma, chroma_stride, 8, pq);
            }
        } else {
            if (i & 2) != 0 {
                continue;
            }
            if (flags & LEFT_EDGE) != 0 && (i & 5) != 1 {
                continue;
            }
            if i < 4 {
                let base = luma + ((i & 2) * 4 * luma_stride + (i & 1) * 8) as isize;
                h_filter(y, base, luma_stride, 16, pq);
            } else {
                h_filter(if i == 4 { u } else { v }, chroma, chroma_stride, 8, pq);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn loop_filter_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    pq: i32,
) {
    let mbw = width.div_ceil(16);
    let mbh = height.div_ceil(16);
    let cw = width / 2;
    let ch = height / 2;
    let pad = 8usize;
    let cstride = cw.next_multiple_of(128);
    let cbuf = cstride * (ch + 2 * pad);
    let mut up = vec![0u8; cbuf];
    let mut vp = vec![0u8; cbuf];
    for yy in 0..ch {
        let src = yy * cw;
        let dst = (yy + pad) * cstride + pad;
        up[dst..dst + cw].copy_from_slice(&u[src..src + cw]);
        vp[dst..dst + cw].copy_from_slice(&v[src..src + cw]);
    }

    let mut run = |mbx: usize, mby: usize, flags: u32, vertical: bool| {
        loop_filter_block(y, u, v, width, cw, mbx, mby, flags, vertical, pq, 0, 1);
        loop_filter_block(
            y, &mut up, &mut vp, width, cstride, mbx, mby, flags, vertical, pq, pad, 2,
        );
    };

    for mby in 0..mbh {
        for mbx in 0..mbw {
            if mby > 0 {
                let flags = if mby == 1 { TOP_EDGE } else { 0 };
                if mbx > 0 {
                    run(mbx - 1, mby - 1, flags, true);
                }
                if mbx + 1 == mbw {
                    run(mbx, mby - 1, flags, true);
                }
            }
            if mby + 1 == mbh {
                let flags = if mbh == 1 {
                    TOP_EDGE | BOTTOM_EDGE
                } else {
                    BOTTOM_EDGE
                };
                if mbx > 0 {
                    run(mbx - 1, mby, flags, true);
                }
                if mbx + 1 == mbw {
                    run(mbx, mby, flags, true);
                }
            }
            if mby >= 2 {
                if mbx > 0 {
                    let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                    run(mbx - 1, mby - 2, flags, false);
                }
                if mbx + 1 == mbw {
                    let flags = if mbx == 0 {
                        LEFT_EDGE | RIGHT_EDGE
                    } else {
                        RIGHT_EDGE
                    };
                    run(mbx, mby - 2, flags, false);
                }
            }
            if mby + 1 == mbh {
                if mby >= 1 {
                    if mbx > 0 {
                        let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                        run(mbx - 1, mby - 1, flags, false);
                    }
                    if mbx + 1 == mbw {
                        let flags = if mbx == 0 {
                            LEFT_EDGE | RIGHT_EDGE
                        } else {
                            RIGHT_EDGE
                        };
                        run(mbx, mby - 1, flags, false);
                    }
                }
                if mbx > 0 {
                    let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                    run(mbx - 1, mby, flags, false);
                }
                if mbx + 1 == mbw {
                    let flags = if mbx == 0 {
                        LEFT_EDGE | RIGHT_EDGE
                    } else {
                        RIGHT_EDGE
                    };
                    run(mbx, mby, flags, false);
                }
            }
        }
    }

    for yy in 0..ch {
        let src = (yy + pad) * cstride + pad;
        let dst = yy * cw;
        u[dst..dst + cw].copy_from_slice(&up[src..src + cw]);
        v[dst..dst + cw].copy_from_slice(&vp[src..src + cw]);
    }
}

/// In-loop filter of a frame-interlaced (FCM 1) intra picture.
///
/// Each edge is filtered per field with a two-row step (`2 * linesize`), like
/// the `ILACE_FRAME` path of the reference decoder. `fieldtx` holds one flag
/// per macroblock of the (sub)picture, in raster order.
pub(crate) fn loop_filter_frame_interlaced(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    pq: i32,
    fieldtx: &[u8],
) {
    // The reference filters the frame in place inside a picture buffer that
    // carries zeroed rows below the last one. The bottom edge of the last
    // (possibly partial) macroblock row is still filtered, so keep the same
    // padding here and copy back only the visible part.
    let cw = width / 2;
    let ch = height / 2;
    let mut py = vec![0u8; width * (height + 8)];
    let mut pu = vec![0u8; cw * (ch + 16)];
    let mut pv = vec![0u8; cw * (ch + 16)];
    py[..width * height].copy_from_slice(&y[..width * height]);
    pu[..cw * ch].copy_from_slice(&u[..cw * ch]);
    pv[..cw * ch].copy_from_slice(&v[..cw * ch]);
    loop_filter_frame_interlaced_inner(&mut py, &mut pu, &mut pv, width, height, pq, fieldtx);
    y[..width * height].copy_from_slice(&py[..width * height]);
    u[..cw * ch].copy_from_slice(&pu[..cw * ch]);
    v[..cw * ch].copy_from_slice(&pv[..cw * ch]);
}

fn loop_filter_frame_interlaced_inner(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    pq: i32,
    fieldtx: &[u8],
) {
    let mbw = width.div_ceil(16);
    let mbh = height.div_ceil(16);
    let cw = width / 2;
    let ch = height / 2;
    let mut run = |mbx: usize, mby: usize, flags: u32, fieldtx: bool, vertical: bool| {
        i_loop_filter(y, u, v, width, cw, mbx, mby, flags, fieldtx, vertical, pq);
    };
    for mby in 0..mbh {
        for mbx in 0..mbw {
            let flag = |row: usize, col: usize| fieldtx[row * mbw + col] != 0;
            if mby > 0 {
                let flags = if mby == 1 { TOP_EDGE } else { 0 };
                if mbx > 0 {
                    run(mbx - 1, mby - 1, flags, flag(mby - 1, mbx - 1), true);
                }
                if mbx + 1 == mbw {
                    run(mbx, mby - 1, flags, flag(mby - 1, mbx), true);
                }
            }
            if mby + 1 == mbh {
                let flags = if mbh == 1 {
                    TOP_EDGE | BOTTOM_EDGE
                } else {
                    BOTTOM_EDGE
                };
                if mbx > 0 {
                    run(mbx - 1, mby, flags, flag(mby, mbx - 1), true);
                }
                if mbx + 1 == mbw {
                    run(mbx, mby, flags, flag(mby, mbx), true);
                }
            }
            if mby >= 2 {
                if mbx > 0 {
                    let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                    run(mbx - 1, mby - 2, flags, false, false);
                }
                if mbx + 1 == mbw {
                    let flags = if mbx == 0 {
                        LEFT_EDGE | RIGHT_EDGE
                    } else {
                        RIGHT_EDGE
                    };
                    run(mbx, mby - 2, flags, false, false);
                }
            }
            if mby + 1 == mbh {
                if mby >= 1 {
                    if mbx > 0 {
                        let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                        run(mbx - 1, mby - 1, flags, false, false);
                    }
                    if mbx + 1 == mbw {
                        let flags = if mbx == 0 {
                            LEFT_EDGE | RIGHT_EDGE
                        } else {
                            RIGHT_EDGE
                        };
                        run(mbx, mby - 1, flags, false, false);
                    }
                }
                if mbx > 0 {
                    let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                    run(mbx - 1, mby, flags, false, false);
                }
                if mbx + 1 == mbw {
                    let flags = if mbx == 0 {
                        LEFT_EDGE | RIGHT_EDGE
                    } else {
                        RIGHT_EDGE
                    };
                    run(mbx, mby, flags, false, false);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn i_loop_filter(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbx: usize,
    mby: usize,
    flags: u32,
    fieldtx: bool,
    vertical: bool,
    pq: i32,
) {
    let luma = ((mby * 16) * y_stride + mbx * 16) as isize;
    let chroma = ((mby * 8) * uv_stride + mbx * 8) as isize;
    for i in 0..6usize {
        if vertical {
            if (i & 5) == 1 {
                continue;
            }
            if (flags & TOP_EDGE) != 0 && (i & 2) == 0 {
                continue;
            }
            if i > 3 {
                let buf = if i == 4 { &mut *u } else { &mut *v };
                let base = chroma;
                loop_filter_edge(buf, base, 1, 2 * uv_stride as isize, 8, pq);
                loop_filter_edge(
                    buf,
                    base + uv_stride as isize,
                    1,
                    2 * uv_stride as isize,
                    8,
                    pq,
                );
            } else if i < 2 || !fieldtx {
                let base = luma + ((i >> 1) * 8 * y_stride) as isize;
                loop_filter_edge(y, base, 1, 2 * y_stride as isize, 16, pq);
                loop_filter_edge(
                    y,
                    base + y_stride as isize,
                    1,
                    2 * y_stride as isize,
                    16,
                    pq,
                );
            }
        } else {
            if (i & 2) != 0 {
                continue;
            }
            if (flags & LEFT_EDGE) != 0 && (i & 5) != 1 {
                continue;
            }
            if i > 3 {
                let buf = if i == 4 { &mut *u } else { &mut *v };
                let base = chroma;
                loop_filter_edge(buf, base, 2 * uv_stride as isize, 1, 4, pq);
                loop_filter_edge(
                    buf,
                    base + uv_stride as isize,
                    2 * uv_stride as isize,
                    1,
                    4,
                    pq,
                );
            } else {
                let base = luma + ((i & 1) * 8) as isize;
                loop_filter_edge(y, base, 2 * y_stride as isize, 1, 8, pq);
                loop_filter_edge(y, base + y_stride as isize, 2 * y_stride as isize, 1, 8, pq);
            }
        }
    }
}
