//! Residual syntax, coefficient reading and reconstruction (sections
//! 5.11.34-5.11.39 and 7.12).
use crate::decode::{Fd, bh4, block_height, block_width, bw4, clip3, find_tx_size};
use crate::symbol::SymbolDecoder;
use crate::tables::*;
use rpv_core::Result;

fn get_scan(tx: usize, tx_type: u8) -> &'static [u16] {
    use std::sync::OnceLock;
    static SCANS: OnceLock<Vec<Vec<u16>>> = OnceLock::new();
    let all = SCANS.get_or_init(|| {
        let w = |v: &[u8]| v.iter().map(|&x| x as u16).collect::<Vec<u16>>();
        vec![
            w(&DEFAULT_SCAN_4X4),        // 0
            w(&MROW_SCAN_4X4),           // 1
            w(&MCOL_SCAN_4X4),           // 2
            w(&DEFAULT_SCAN_4X8),        // 3
            w(&MROW_SCAN_4X8),           // 4
            w(&MCOL_SCAN_4X8),           // 5
            w(&DEFAULT_SCAN_8X4),        // 6
            w(&MROW_SCAN_8X4),           // 7
            w(&MCOL_SCAN_8X4),           // 8
            w(&DEFAULT_SCAN_8X8),        // 9
            w(&MROW_SCAN_8X8),           // 10
            w(&MCOL_SCAN_8X8),           // 11
            w(&DEFAULT_SCAN_8X16),       // 12
            w(&MROW_SCAN_8X16),          // 13
            w(&MCOL_SCAN_8X16),          // 14
            w(&DEFAULT_SCAN_16X8),       // 15
            w(&MROW_SCAN_16X8),          // 16
            w(&MCOL_SCAN_16X8),          // 17
            w(&DEFAULT_SCAN_16X16),      // 18
            w(&MROW_SCAN_16X16),         // 19
            w(&MCOL_SCAN_16X16),         // 20
            w(&DEFAULT_SCAN_4X16),       // 21
            w(&MROW_SCAN_4X16),          // 22
            w(&MCOL_SCAN_4X16),          // 23
            w(&DEFAULT_SCAN_16X4),       // 24
            w(&MROW_SCAN_16X4),          // 25
            w(&MCOL_SCAN_16X4),          // 26
            DEFAULT_SCAN_16X32.to_vec(), // 27
            DEFAULT_SCAN_32X16.to_vec(), // 28
            DEFAULT_SCAN_32X32.to_vec(), // 29
            w(&DEFAULT_SCAN_8X32),       // 30
            w(&DEFAULT_SCAN_32X8),       // 31
        ]
    });
    let tx = tx as i32;
    if tx == TX_16X64 {
        return &all[27];
    }
    if tx == TX_64X16 {
        return &all[28];
    }
    if TX_SIZE_SQR_UP[tx as usize] as i32 == TX_64X64 {
        return &all[29];
    }
    let t = tx_type as i32;
    let pref = if t == IDTX {
        0
    } else if t == V_DCT || t == V_ADST || t == V_FLIPADST {
        1
    } else if t == H_DCT || t == H_ADST || t == H_FLIPADST {
        2
    } else {
        0
    };
    let base = match tx {
        TX_4X4 => 0,
        TX_4X8 => 3,
        TX_8X4 => 6,
        TX_8X8 => 9,
        TX_8X16 => 12,
        TX_16X8 => 15,
        TX_16X16 => 18,
        TX_4X16 => 21,
        TX_16X4 => 24,
        TX_16X32 => return &all[27],
        TX_32X16 => return &all[28],
        TX_8X32 => return &all[30],
        TX_32X8 => return &all[31],
        _ => return &all[29],
    };
    &all[base + pref]
}

fn tx_class(t: u8) -> i32 {
    let t = t as i32;
    if t == V_DCT || t == V_ADST || t == V_FLIPADST {
        TX_CLASS_VERT
    } else if t == H_DCT || t == H_ADST || t == H_FLIPADST {
        TX_CLASS_HORIZ
    } else {
        TX_CLASS_2D
    }
}

impl Fd {
    pub(crate) fn get_tx_size(&self, plane: usize, tx: u8) -> u8 {
        if plane == 0 {
            return tx;
        }
        let uv = MAX_TX_SIZE_RECT[self.plane_residual_size(self.b.mi_size, plane) as usize];
        let (w, h) = (TX_WIDTH[uv as usize], TX_HEIGHT[uv as usize]);
        if w == 64 || h == 64 {
            if w == 16 {
                return TX_16X32 as u8;
            }
            if h == 16 {
                return TX_32X16 as u8;
            }
            return TX_32X32 as u8;
        }
        uv
    }

    pub(crate) fn plane_residual_size(&self, size: u8, plane: usize) -> u8 {
        let (sx, sy) = if plane > 0 {
            (self.sub_x, self.sub_y)
        } else {
            (0, 0)
        };
        SUBSAMPLED_SIZE[size as usize][sx][sy]
    }

    pub(crate) fn residual(&mut self, sd: &mut SymbolDecoder) -> Result<()> {
        let ms = self.b.mi_size;
        let wchunks = (block_width(ms) >> 6).max(1);
        let hchunks = (block_height(ms) >> 6).max(1);
        let size_chunk = if wchunks > 1 || hchunks > 1 {
            BLOCK_64X64 as u8
        } else {
            ms
        };
        for cy in 0..hchunks {
            for cx in 0..wchunks {
                let row_chunk = self.b.mi_row + (cy << 4);
                let col_chunk = self.b.mi_col + (cx << 4);
                for plane in 0..1 + 2 * self.b.has_chroma as usize {
                    let tx = if self.b.lossless {
                        TX_4X4 as u8
                    } else {
                        self.get_tx_size(plane, self.b.tx_size)
                    };
                    let step_x = TX_WIDTH[tx as usize] as usize >> 2;
                    let step_y = TX_HEIGHT[tx as usize] as usize >> 2;
                    let psz = self.plane_residual_size(size_chunk, plane);
                    let n4w = bw4(psz);
                    let n4h = bh4(psz);
                    let (sx, sy) = if plane > 0 {
                        (self.sub_x, self.sub_y)
                    } else {
                        (0, 0)
                    };
                    let base_x = (col_chunk >> sx) * 4;
                    let base_y = (row_chunk >> sy) * 4;
                    if self.b.is_inter && !self.b.lossless && plane == 0 {
                        self.transform_tree(sd, base_x, base_y, n4w * 4, n4h * 4)?;
                    } else {
                        let bxb = (self.b.mi_col >> sx) * 4;
                        let byb = (self.b.mi_row >> sy) * 4;
                        let mut y = 0;
                        while y < n4h {
                            let mut x = 0;
                            while x < n4w {
                                self.transform_block(
                                    sd,
                                    plane,
                                    bxb,
                                    byb,
                                    tx,
                                    x + ((cx << 4) >> sx),
                                    y + ((cy << 4) >> sy),
                                )?;
                                x += step_x;
                            }
                            y += step_y;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn transform_tree(
        &mut self,
        sd: &mut SymbolDecoder,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> Result<()> {
        if x >= self.mi_cols * 4 || y >= self.mi_rows * 4 {
            return Ok(());
        }
        let luma = self.inter_tx_sizes[(y >> 2) * self.mi_stride + (x >> 2)] as usize;
        let lw = TX_WIDTH[luma] as usize;
        let lh = TX_HEIGHT[luma] as usize;
        if w <= lw && h <= lh {
            let tx = find_tx_size(w, h) as u8;
            self.transform_block(sd, 0, x, y, tx, 0, 0)?;
        } else if w > h {
            self.transform_tree(sd, x, y, w / 2, h)?;
            self.transform_tree(sd, x + w / 2, y, w / 2, h)?;
        } else if w < h {
            self.transform_tree(sd, x, y, w, h / 2)?;
            self.transform_tree(sd, x, y + h / 2, w, h / 2)?;
        } else {
            self.transform_tree(sd, x, y, w / 2, h / 2)?;
            self.transform_tree(sd, x + w / 2, y, w / 2, h / 2)?;
            self.transform_tree(sd, x, y + h / 2, w / 2, h / 2)?;
            self.transform_tree(sd, x + w / 2, y + h / 2, w / 2, h / 2)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn transform_block(
        &mut self,
        sd: &mut SymbolDecoder,
        plane: usize,
        base_x: usize,
        base_y: usize,
        tx: u8,
        x: usize,
        y: usize,
    ) -> Result<()> {
        let start_x = base_x + 4 * x;
        let start_y = base_y + 4 * y;
        let (sx, sy) = if plane > 0 {
            (self.sub_x, self.sub_y)
        } else {
            (0, 0)
        };
        let row = (start_y << sy) >> 2;
        let col = (start_x << sx) >> 2;
        let mask = if self.sb128 { 31 } else { 15 };
        let sbr = row & mask;
        let sbc = col & mask;
        let step_x = TX_WIDTH[tx as usize] as usize >> 2;
        let step_y = TX_HEIGHT[tx as usize] as usize >> 2;
        let max_x = (self.mi_cols * 4) >> sx;
        let max_y = (self.mi_rows * 4) >> sy;
        if start_x >= max_x || start_y >= max_y {
            return Ok(());
        }
        if !self.b.is_inter {
            let bd = &self.block_decoded[plane];
            let above_right = bd[(sbr >> sy) + 1 - 1][(sbc >> sx) + step_x + 1];
            let below_left = bd[(sbr >> sy) + step_y + 1][(sbc >> sx) + 1 - 1];
            let have_left = (if plane == 0 {
                self.b.avail_l
            } else {
                self.b.avail_l_chroma
            }) || x > 0;
            let have_above = (if plane == 0 {
                self.b.avail_u
            } else {
                self.b.avail_u_chroma
            }) || y > 0;
            self.push_op(crate::recon::Op::Intra {
                plane: plane as u8,
                tx,
                x: x as u16,
                y: y as u16,
                start_x: start_x as u32,
                start_y: start_y as u32,
                have_left,
                have_above,
                above_right,
                below_left,
            });
        }
        if !self.b.skip {
            let start = self.ops[self.op_row].coefs.len();
            let eob = self.coeffs(sd, plane, start_x, start_y, tx);
            if eob > 0 {
                let end = self.ops[self.op_row].coefs.len();
                let qindex = self.get_qindex(false, self.b.segment_id) as i16;
                self.push_op(crate::recon::Op::Recon {
                    plane: plane as u8,
                    tx,
                    tx_type: self.plane_tx_type,
                    x: start_x as u32,
                    y: start_y as u32,
                    qindex,
                    start: start as u32,
                    end: end as u32,
                });
            }
        }
        for i in 0..step_y {
            for j in 0..step_x {
                let rr = (row >> sy) + i;
                let cc = (col >> sx) + j;
                if rr < self.mi_alloc_rows && cc < self.mi_stride {
                    self.lf_tx_sizes[plane][rr * self.mi_stride + cc] = tx;
                }
                self.block_decoded[plane][(sbr >> sy) + i + 1][(sbc >> sx) + j + 1] = true;
            }
        }
        Ok(())
    }

    fn get_tx_set(&self, tx: u8) -> i32 {
        let sqr = TX_SIZE_SQR[tx as usize] as i32;
        let up = TX_SIZE_SQR_UP[tx as usize] as i32;
        if up > TX_32X32 {
            return 0;
        }
        if self.b.is_inter {
            if self.reduced_tx_set || up == TX_32X32 {
                TX_SET_INTER_3
            } else if sqr == TX_16X16 {
                TX_SET_INTER_2
            } else {
                TX_SET_INTER_1
            }
        } else if up == TX_32X32 {
            0
        } else if self.reduced_tx_set || sqr == TX_16X16 {
            TX_SET_INTRA_2
        } else {
            TX_SET_INTRA_1
        }
    }

    fn in_set(&self, set: i32, t: u8) -> bool {
        if self.b.is_inter {
            TX_TYPE_IN_SET_INTER[set as usize][t as usize] != 0
        } else {
            TX_TYPE_IN_SET_INTRA[set as usize][t as usize] != 0
        }
    }

    pub(crate) fn compute_tx_type(&self, plane: usize, tx: u8, bx: usize, by: usize) -> u8 {
        let up = TX_SIZE_SQR_UP[tx as usize] as i32;
        if self.b.lossless || up > TX_32X32 {
            return DCT_DCT as u8;
        }
        let set = self.get_tx_set(tx);
        if plane == 0 {
            return self.tx_types[by * self.mi_stride + bx];
        }
        if self.b.is_inter {
            let x4 = self.b.mi_col.max(bx << self.sub_x);
            let y4 = self.b.mi_row.max(by << self.sub_y);
            let t = self.tx_types[y4 * self.mi_stride + x4];
            if !self.in_set(set, t) {
                return DCT_DCT as u8;
            }
            return t;
        }
        let t = MODE_TO_TXFM[self.b.uv_mode as usize];
        if !self.in_set(set, t) {
            return DCT_DCT as u8;
        }
        t
    }

    fn transform_type(&mut self, sd: &mut SymbolDecoder, x4: usize, y4: usize, tx: u8) {
        let set = self.get_tx_set(tx);
        let q = if self.seg_enabled {
            self.get_qindex(true, self.b.segment_id)
        } else {
            self.h.quant.base_q_idx as i32
        };
        let t = if set > 0 && q > 0 {
            let sqr = TX_SIZE_SQR[tx as usize] as usize;
            if self.b.is_inter {
                if set == TX_SET_INTER_1 {
                    TX_TYPE_INTER_INV_SET1[sd.symbol(&mut self.cdf.inter_tx_type_set1[sqr])]
                } else if set == TX_SET_INTER_2 {
                    TX_TYPE_INTER_INV_SET2[sd.symbol(&mut self.cdf.inter_tx_type_set2)]
                } else {
                    TX_TYPE_INTER_INV_SET3[sd.symbol(&mut self.cdf.inter_tx_type_set3[sqr])]
                }
            } else {
                let dir = if self.b.use_filter_intra {
                    FILTER_INTRA_MODE_TO_INTRA_DIR[self.b.filter_intra_mode as usize] as usize
                } else {
                    self.b.y_mode as usize
                };
                if set == TX_SET_INTRA_1 {
                    TX_TYPE_INTRA_INV_SET1[sd.symbol(&mut self.cdf.intra_tx_type_set1[sqr][dir])]
                } else {
                    TX_TYPE_INTRA_INV_SET2[sd.symbol(&mut self.cdf.intra_tx_type_set2[sqr][dir])]
                }
            }
        } else {
            DCT_DCT as u8
        };
        for j in 0..(TX_HEIGHT[tx as usize] as usize >> 2) {
            for i in 0..(TX_WIDTH[tx as usize] as usize >> 2) {
                if y4 + j < self.mi_alloc_rows && x4 + i < self.mi_stride {
                    self.tx_types[(y4 + j) * self.mi_stride + x4 + i] = t;
                }
            }
        }
    }

    fn coeffs(
        &mut self,
        sd: &mut SymbolDecoder,
        plane: usize,
        start_x: usize,
        start_y: usize,
        tx: u8,
    ) -> usize {
        let x4 = start_x >> 2;
        let y4 = start_y >> 2;
        let txu = tx as usize;
        let w4 = TX_WIDTH[txu] as usize >> 2;
        let h4 = TX_HEIGHT[txu] as usize >> 2;
        let tx_ctx = ((TX_SIZE_SQR[txu] + TX_SIZE_SQR_UP[txu] + 1) >> 1) as usize;
        let ptype = (plane > 0) as usize;
        let seg_eob = if tx as i32 == TX_16X64 || tx as i32 == TX_64X16 {
            512
        } else {
            1024.min(TX_WIDTH[txu] as usize * TX_HEIGHT[txu] as usize)
        };
        self.quant[..seg_eob].fill(0);
        let mut eob = 0usize;
        let mut cul_level = 0u32;
        let mut dc_category = 0u8;
        let all_zero = {
            let ctx = self.all_zero_ctx(plane, tx, x4, y4, w4, h4);
            sd.symbol(&mut self.cdf.txb_skip[tx_ctx][ctx]) == 1
        };
        if all_zero {
            if plane == 0 {
                for i in 0..w4 {
                    for j in 0..h4 {
                        if y4 + j < self.mi_alloc_rows && x4 + i < self.mi_stride {
                            self.tx_types[(y4 + j) * self.mi_stride + x4 + i] = DCT_DCT as u8;
                        }
                    }
                }
            }
        } else {
            if plane == 0 {
                self.transform_type(sd, x4, y4, tx);
            }
            self.plane_tx_type = self.compute_tx_type(plane, tx, x4, y4);
            let ptt = self.plane_tx_type;
            let scan = get_scan(txu, ptt);
            let class = tx_class(ptt);
            let eob_ctx = if class == TX_CLASS_2D { 0 } else { 1 };
            let multi = (TX_WIDTH_LOG2[txu].min(5) + TX_HEIGHT_LOG2[txu].min(5)) as i32 - 4;
            let c = &mut self.cdf;
            let eob_pt = 1 + match multi {
                0 => sd.symbol(&mut c.eob_pt_16[ptype][eob_ctx]),
                1 => sd.symbol(&mut c.eob_pt_32[ptype][eob_ctx]),
                2 => sd.symbol(&mut c.eob_pt_64[ptype][eob_ctx]),
                3 => sd.symbol(&mut c.eob_pt_128[ptype][eob_ctx]),
                4 => sd.symbol(&mut c.eob_pt_256[ptype][eob_ctx]),
                5 => sd.symbol(&mut c.eob_pt_512[ptype]),
                _ => sd.symbol(&mut c.eob_pt_1024[ptype]),
            } as i32;
            eob = if eob_pt < 2 {
                eob_pt as usize
            } else {
                (1 << (eob_pt - 2)) + 1
            };
            let eob_shift = (eob_pt - 3).max(-1);
            if eob_shift >= 0 {
                if sd.symbol(&mut c.eob_extra[tx_ctx][ptype][(eob_pt - 3) as usize]) == 1 {
                    eob += 1 << eob_shift;
                }
                for i in 1..(eob_pt - 2).max(0) {
                    let shift = (eob_pt - 2).max(0) - 1 - i;
                    if sd.literal(1) != 0 {
                        eob += 1 << shift;
                    }
                }
            }
            let adj = ADJUSTED_TX_SIZE[txu] as usize;
            let bwl = TX_WIDTH_LOG2[adj] as usize;
            let width = 1usize << bwl;
            let height = TX_HEIGHT[adj] as usize;
            for ci in (0..eob).rev() {
                let pos = scan[ci] as usize;
                let mut level;
                if ci == eob - 1 {
                    let ctx = if ci == 0 {
                        0
                    } else if ci <= (height << bwl) / 8 {
                        1
                    } else if ci <= (height << bwl) / 4 {
                        2
                    } else {
                        3
                    };
                    level = 1 + sd.symbol(&mut self.cdf.coeff_base_eob[tx_ctx][ptype][ctx]) as i32;
                } else {
                    let ctx = self.coeff_base_ctx(txu, bwl, width, height, class, pos);
                    level = sd.symbol(&mut self.cdf.coeff_base[tx_ctx][ptype][ctx]) as i32;
                }
                if level > NUM_BASE_LEVELS {
                    let ctx = self.coeff_br_ctx(bwl, width, height, class, pos);
                    let bctx = tx_ctx.min(TX_32X32 as usize);
                    for _ in 0..COEFF_BASE_RANGE / (BR_CDF_SIZE - 1) {
                        let br = sd.symbol(&mut self.cdf.coeff_br[bctx][ptype][ctx]) as i32;
                        level += br;
                        if br < BR_CDF_SIZE - 1 {
                            break;
                        }
                    }
                }
                self.quant[pos] = level;
            }
            for ci in 0..eob {
                let pos = scan[ci] as usize;
                let sign = if self.quant[pos] != 0 {
                    if ci == 0 {
                        let ctx = self.dc_sign_ctx(plane, x4, y4, w4, h4);
                        sd.symbol(&mut self.cdf.dc_sign[ptype][ctx]) == 1
                    } else {
                        sd.literal(1) != 0
                    }
                } else {
                    false
                };
                if self.quant[pos] > NUM_BASE_LEVELS + COEFF_BASE_RANGE {
                    let mut length = 0;
                    loop {
                        length += 1;
                        if sd.literal(1) != 0 {
                            break;
                        }
                        if length > 32 {
                            break;
                        }
                    }
                    let mut x: u64 = 1;
                    for _ in 0..length - 1 {
                        x = ((x << 1) | sd.literal(1) as u64) & 0xFFFF_FFFF;
                    }
                    self.quant[pos] =
                        ((x + (COEFF_BASE_RANGE + NUM_BASE_LEVELS) as u64) & 0x7FFF_FFFF) as i32;
                }
                if pos == 0 && self.quant[pos] > 0 {
                    dc_category = if sign { 1 } else { 2 };
                }
                self.quant[pos] &= 0xFFFFF;
                cul_level += self.quant[pos] as u32;
                if sign {
                    self.quant[pos] = -self.quant[pos];
                }
            }
            cul_level = cul_level.min(63);
            let coefs = &mut self.ops[self.op_row].coefs;
            for &pos in &scan[..eob] {
                let v = self.quant[pos as usize];
                if v != 0 {
                    coefs.push((pos, v));
                }
            }
        }
        for i in 0..w4 {
            self.above_level[plane][x4 + i] = cul_level as u8;
            self.above_dc[plane][x4 + i] = dc_category;
        }
        for i in 0..h4 {
            self.left_level[plane][y4 + i] = cul_level as u8;
            self.left_dc[plane][y4 + i] = dc_category;
        }
        eob
    }

    fn all_zero_ctx(
        &self,
        plane: usize,
        tx: u8,
        x4: usize,
        y4: usize,
        w4: usize,
        h4: usize,
    ) -> usize {
        let (mut max_x4, mut max_y4) = (self.mi_cols, self.mi_rows);
        if plane > 0 {
            max_x4 >>= self.sub_x;
            max_y4 >>= self.sub_y;
        }
        let w = TX_WIDTH[tx as usize] as usize;
        let h = TX_HEIGHT[tx as usize] as usize;
        let bsize = self.plane_residual_size(self.b.mi_size, plane);
        let bw = block_width(bsize);
        let bh = block_height(bsize);
        if plane == 0 {
            let mut top = 0u8;
            let mut left = 0u8;
            for k in 0..w4 {
                if x4 + k < max_x4 {
                    top = top.max(self.above_level[plane][x4 + k]);
                }
            }
            for k in 0..h4 {
                if y4 + k < max_y4 {
                    left = left.max(self.left_level[plane][y4 + k]);
                }
            }
            let (top, left) = (top as usize, left as usize);
            if bw == w && bh == h {
                0
            } else if top == 0 && left == 0 {
                1
            } else if top == 0 || left == 0 {
                2 + (top.max(left) > 3) as usize
            } else if top.max(left) <= 3 {
                4
            } else if top.min(left) <= 3 {
                5
            } else {
                6
            }
        } else {
            let mut above = 0u8;
            let mut left = 0u8;
            for i in 0..w4 {
                if x4 + i < max_x4 {
                    above |= self.above_level[plane][x4 + i] | self.above_dc[plane][x4 + i];
                }
            }
            for i in 0..h4 {
                if y4 + i < max_y4 {
                    left |= self.left_level[plane][y4 + i] | self.left_dc[plane][y4 + i];
                }
            }
            let mut ctx = (above != 0) as usize + (left != 0) as usize + 7;
            if bw * bh > w * h {
                ctx += 3;
            }
            ctx
        }
    }

    fn dc_sign_ctx(&self, plane: usize, x4: usize, y4: usize, w4: usize, h4: usize) -> usize {
        let (mut max_x4, mut max_y4) = (self.mi_cols, self.mi_rows);
        if plane > 0 {
            max_x4 >>= self.sub_x;
            max_y4 >>= self.sub_y;
        }
        let mut s = 0i32;
        for k in 0..w4 {
            if x4 + k < max_x4 {
                match self.above_dc[plane][x4 + k] {
                    1 => s -= 1,
                    2 => s += 1,
                    _ => {}
                }
            }
        }
        for k in 0..h4 {
            if y4 + k < max_y4 {
                match self.left_dc[plane][y4 + k] {
                    1 => s -= 1,
                    2 => s += 1,
                    _ => {}
                }
            }
        }
        if s < 0 {
            1
        } else if s > 0 {
            2
        } else {
            0
        }
    }

    fn coeff_base_ctx(
        &self,
        tx: usize,
        bwl: usize,
        width: usize,
        height: usize,
        class: i32,
        pos: usize,
    ) -> usize {
        let row = pos >> bwl;
        let col = pos - (row << bwl);
        let mut mag = 0;
        for idx in 0..SIG_REF_DIFF_OFFSET_NUM as usize {
            let rr = row + SIG_REF_DIFF_OFFSET[class as usize][idx][0] as usize;
            let cc = col + SIG_REF_DIFF_OFFSET[class as usize][idx][1] as usize;
            if rr < height && cc < width {
                mag += self.quant[(rr << bwl) + cc].abs().min(3);
            }
        }
        let ctx = ((mag + 1) >> 1).min(4) as usize;
        if class == TX_CLASS_2D {
            if row == 0 && col == 0 {
                return 0;
            }
            return ctx + COEFF_BASE_CTX_OFFSET[tx][row.min(4)][col.min(4)] as usize;
        }
        let idx = if class == TX_CLASS_VERT { row } else { col };
        ctx + COEFF_BASE_POS_CTX_OFFSET[idx.min(2)] as usize
    }

    fn coeff_br_ctx(&self, bwl: usize, txw: usize, txh: usize, class: i32, pos: usize) -> usize {
        let row = pos >> bwl;
        let col = pos - (row << bwl);
        let mut mag = 0;
        for idx in 0..3 {
            let rr = row + MAG_REF_OFFSET_WITH_TX_CLASS[class as usize][idx][0] as usize;
            let cc = col + MAG_REF_OFFSET_WITH_TX_CLASS[class as usize][idx][1] as usize;
            if rr < txh && cc < (1 << bwl) {
                mag += self.quant[rr * txw + cc].min(COEFF_BASE_RANGE + NUM_BASE_LEVELS + 1);
            }
        }
        let mag = ((mag + 1) >> 1).min(6) as usize;
        if pos == 0 {
            mag
        } else if class == 0 {
            if row < 2 && col < 2 {
                mag + 7
            } else {
                mag + 14
            }
        } else if class == 1 {
            if col == 0 { mag + 7 } else { mag + 14 }
        } else if row == 0 {
            mag + 7
        } else {
            mag + 14
        }
    }

    fn dc_q(&self, b: i32) -> i32 {
        DC_QLOOKUP[((self.bit_depth - 8) >> 1) as usize][clip3(0, 255, b) as usize] as i32
    }
    fn ac_q(&self, b: i32) -> i32 {
        AC_QLOOKUP[((self.bit_depth - 8) >> 1) as usize][clip3(0, 255, b) as usize] as i32
    }

    pub(crate) fn reconstruct(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        tx: u8,
        qindex: i32,
        coefs: &[(u16, i32)],
    ) {
        let txu = tx as usize;
        let tx_i = tx as i32;
        let dq_denom = if tx_i == TX_32X32
            || tx_i == TX_16X32
            || tx_i == TX_32X16
            || tx_i == TX_16X64
            || tx_i == TX_64X16
        {
            2
        } else if tx_i == TX_64X64 || tx_i == TX_32X64 || tx_i == TX_64X32 {
            4
        } else {
            1
        };
        let log2w = TX_WIDTH_LOG2[txu] as usize;
        let log2h = TX_HEIGHT_LOG2[txu] as usize;
        let w = 1 << log2w;
        let h = 1 << log2h;
        let tw = w.min(32);
        let t = self.plane_tx_type as i32;
        let flip_ud =
            t == FLIPADST_DCT || t == FLIPADST_ADST || t == V_FLIPADST || t == FLIPADST_FLIPADST;
        let flip_lr =
            t == DCT_FLIPADST || t == ADST_FLIPADST || t == H_FLIPADST || t == FLIPADST_FLIPADST;
        let qd = &self.h.quant;
        let (dc_delta, ac_delta) = match plane {
            0 => (qd.DeltaQYDc as i32, 0),
            1 => (qd.DeltaQUDc as i32, qd.DeltaQUAc as i32),
            _ => (qd.DeltaQVDc as i32, qd.DeltaQVAc as i32),
        };
        let dcq = self.dc_q(qindex + dc_delta);
        let acq = self.ac_q(qindex + ac_delta);
        let qm_level = self.seg_qm_level[plane][self.b.segment_id] as usize;
        let use_qm = qd.flags.using_qmatrix() != 0 && t < IDTX && qm_level < 15;
        let bd = self.bit_depth;
        let lim = 1i64 << (7 + bd);
        let mut dequant = std::mem::take(&mut self.dequant);
        let mut residual = std::mem::take(&mut self.residual_buf);
        let mut rows = 0;
        for &(pos, qv) in coefs {
            let (i, j) = (pos as usize / tw, pos as usize % tw);
            {
                let mut q = if i == 0 && j == 0 { dcq } else { acq };
                if use_qm {
                    let m = QUANTIZER_MATRIX[qm_level][(plane > 0) as usize]
                        [QM_OFFSET[txu] as usize + i * tw + j] as i32;
                    q = crate::decode::round2(q * m, 5);
                }
                let dq = qv as i64 * q as i64;
                let mag = (dq.abs() & 0xFFFFFF) / dq_denom;
                let dq2 = if dq < 0 { -mag } else { mag };
                dequant[i * 64 + j] = clip3(-lim, lim - 1, dq2) as i32;
                rows = rows.max(i + 1);
            }
        }
        crate::transform::inverse_2d(
            &dequant,
            rows,
            txu,
            self.plane_tx_type,
            self.b.lossless,
            bd,
            &mut residual,
        );
        // Leave the dequantised buffer all zero for the next block.
        for i in 0..rows {
            dequant[i * 64..i * 64 + tw].fill(0);
        }
        let max = (1i32 << bd) - 1;
        let p = &mut self.cur[plane];
        for i in 0..h {
            let yy = if flip_ud { h - i - 1 } else { i };
            let row = &mut p.data[(y + yy) * p.stride + x..][..w];
            let res = &residual[i * w..(i + 1) * w];
            if flip_lr {
                for (o, &r) in row.iter_mut().rev().zip(res) {
                    *o = (*o as i32 + r).clamp(0, max) as u16;
                }
            } else {
                for (o, &r) in row.iter_mut().zip(res) {
                    *o = (*o as i32 + r).clamp(0, max) as u16;
                }
            }
        }
        self.dequant = dequant;
        self.residual_buf = residual;
    }
}
