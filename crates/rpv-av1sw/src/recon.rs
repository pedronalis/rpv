//! Two-pass decoding: the tile pass (entropy decoding, mode info and
//! coefficients) records the reconstruction work of every block as `Op`s;
//! the reconstruction pass replays them in the same order with the same
//! state. Nothing the tile pass computes depends on pixels, so the split is
//! exact, and it lets the tile pass of the next frame run while this frame
//! is reconstructed (frame threads).
use crate::decode::{Block, Fd};
use crate::frame::{Plane, RefFrame};
use crate::inter::{InterSnap, Refs};
use crate::tables::*;
use rpv_core::Result;

/// The block state the reconstruction of one block reads.
pub(crate) struct BlockSnap {
    pub b: Block,
    pub inter: InterSnap,
    /// Offset into `RowOps::palette_data` (4096 bytes each, only when using a palette).
    pub color_map_y: Option<u32>,
    pub color_map_uv: Option<u32>,
}

/// One unit of reconstruction work, in decoding order.
pub(crate) enum Op {
    /// Restores the block state (`RowOps::blocks[idx]`) for the operations that follow.
    Block(u32),
    /// Inter prediction of the current block (`compute_prediction`), with
    /// the above-right and below-left availability of each plane for the
    /// inter-intra prediction.
    Inter([(bool, bool); 3]),
    /// Intra, palette or CfL prediction of one transform block.
    Intra {
        plane: u8,
        tx: u8,
        x: u16,
        y: u16,
        start_x: u32,
        start_y: u32,
        have_left: bool,
        have_above: bool,
        above_right: bool,
        below_left: bool,
    },
    /// Dequantisation, inverse transform and reconstruction of one
    /// transform block whose non-zero coefficients are `coefs[start..end]`.
    Recon {
        plane: u8,
        tx: u8,
        tx_type: u8,
        x: u32,
        y: u32,
        qindex: i16,
        start: u32,
        end: u32,
    },
}

/// The recorded work of one superblock row.
#[derive(Default)]
pub(crate) struct RowOps {
    pub ops: Vec<Op>,
    /// (position in the transform's coefficient array, value).
    pub coefs: Vec<(u16, i32)>,
    pub blocks: Vec<BlockSnap>,
    pub palette_data: Vec<u8>,
}

impl RowOps {
    pub fn clear(&mut self) {
        self.ops.clear();
        self.coefs.clear();
        self.blocks.clear();
        self.palette_data.clear();
    }
}

impl Fd {
    /// Records the start of a block (after its mode info).
    pub(crate) fn record_block(&mut self) {
        let row = self.op_row;
        let ops_row = &mut self.ops[row];
        let color_map_y = (self.b.palette_size_y > 0).then(|| {
            let off = ops_row.palette_data.len() as u32;
            ops_row.palette_data.extend_from_slice(&self.color_map_y);
            off
        });
        let color_map_uv = (self.b.palette_size_uv > 0).then(|| {
            let off = ops_row.palette_data.len() as u32;
            ops_row.palette_data.extend_from_slice(&self.color_map_uv);
            off
        });
        let snap = BlockSnap {
            b: self.b,
            inter: self.iv.snap(),
            color_map_y,
            color_map_uv,
        };
        let idx = ops_row.blocks.len() as u32;
        ops_row.blocks.push(snap);
        ops_row.ops.push(Op::Block(idx));
    }

    /// The superblock row whose op list receives the current block's work.
    pub(crate) fn push_op(&mut self, op: Op) {
        let row = self.op_row;
        self.ops[row].ops.push(op);
    }

    /// Replays the recorded work of one superblock row.
    pub(crate) fn replay_row(&mut self, row: &RowOps, refs: &Refs) -> Result<()> {
        for op in &row.ops {
            match op {
                &Op::Block(idx) => {
                    let s = &row.blocks[idx as usize];
                    self.b = s.b;
                    self.iv.restore(&s.inter);
                    if let Some(off) = s.color_map_y {
                        let off = off as usize;
                        self.color_map_y
                            .copy_from_slice(&row.palette_data[off..off + 4096]);
                    }
                    if let Some(off) = s.color_map_uv {
                        let off = off as usize;
                        self.color_map_uv
                            .copy_from_slice(&row.palette_data[off..off + 4096]);
                    }
                }
                Op::Inter(avail) => self.compute_prediction(refs, avail)?,
                &Op::Intra {
                    plane,
                    tx,
                    x,
                    y,
                    start_x,
                    start_y,
                    have_left,
                    have_above,
                    above_right,
                    below_left,
                } => {
                    let plane = plane as usize;
                    let (x, y) = (x as usize, y as usize);
                    let (start_x, start_y) = (start_x as usize, start_y as usize);
                    let pal = if plane == 0 {
                        self.b.palette_size_y
                    } else {
                        self.b.palette_size_uv
                    };
                    if pal > 0 {
                        self.predict_palette(plane, start_x, start_y, x, y, tx);
                    } else {
                        let is_cfl = plane > 0 && self.b.uv_mode == UV_CFL_PRED as u8;
                        let mode = if plane == 0 {
                            self.b.y_mode
                        } else if is_cfl {
                            DC_PRED as u8
                        } else {
                            self.b.uv_mode
                        };
                        let log2w = TX_WIDTH_LOG2[tx as usize] as u32;
                        let log2h = TX_HEIGHT_LOG2[tx as usize] as u32;
                        self.predict_intra(
                            plane,
                            start_x,
                            start_y,
                            have_left,
                            have_above,
                            above_right,
                            below_left,
                            mode,
                            log2w,
                            log2h,
                        );
                        if is_cfl {
                            self.predict_cfl(plane, start_x, start_y, tx);
                        }
                    }
                    if plane == 0 {
                        let step_x = TX_WIDTH[tx as usize] as usize >> 2;
                        let step_y = TX_HEIGHT[tx as usize] as usize >> 2;
                        self.max_luma_w = start_x + step_x * 4;
                        self.max_luma_h = start_y + step_y * 4;
                    }
                }
                &Op::Recon {
                    plane,
                    tx,
                    tx_type,
                    x,
                    y,
                    qindex,
                    start,
                    end,
                } => {
                    self.plane_tx_type = tx_type;
                    self.reconstruct(
                        plane as usize,
                        x as usize,
                        y as usize,
                        tx,
                        qindex as i32,
                        &row.coefs[start as usize..end as usize],
                    );
                }
            }
        }
        Ok(())
    }
}

fn alloc_like(planes: &[Plane; 3]) -> [Plane; 3] {
    std::array::from_fn(|p| Plane {
        data: vec![0; planes[p].data.len()],
        stride: planes[p].stride,
        rows: planes[p].rows,
    })
}

impl Fd {
    /// The reconstruction pass of a frame whose tile pass recorded `ops`:
    /// replays each superblock row and runs the post filters behind it,
    /// publishing every stripe of `f` as soon as it is final.
    ///
    /// Schedule (luma rows): deblocking of a 64-row unit runs once the rows
    /// below it are reconstructed (intra prediction reads the unfiltered
    /// row above); CDEF of a unit once the next unit is deblocked (it reads
    /// two rows across); loop restoration of a stripe once CDEF covers it
    /// (it reads CDEF rows inside the stripe and deblocked rows at most two
    /// rows outside). Each step reads only final inputs, so the result is
    /// the frame-at-a-time computation of the specification. Superres frames
    /// run the same steps after the whole frame.
    pub(crate) fn reconstruct_frame(
        &mut self,
        ops: &[RowOps],
        refs: &Refs,
        f: &RefFrame,
        scratch: &mut crate::post::LrScratch,
        cdef_buf: &mut [Plane; 3],
        lr_buf: &mut [Plane; 3],
    ) -> Result<()> {
        let units = self.mi_rows.div_ceil(16);
        let chunks = f.planes[0].chunk_count();
        let cdef_on = self.cdef_active();
        let lr_on = self.lr_active();
        let types = self.h.restoration.FrameRestorationType;
        if self.upscaled_width != self.frame_width {
            for row in ops {
                self.replay_row(row, refs)?;
            }
            for u in 0..units {
                self.loop_filter_unit(u);
            }
            let cdef = if cdef_on {
                let mut out = alloc_like(&self.cur);
                for u in 0..units {
                    self.cdef_unit(u, &mut out);
                }
                out
            } else {
                self.cur.clone()
            };
            let up_cdef = self.upscale(cdef);
            let cur = std::mem::take(&mut self.cur);
            let up_cur = self.upscale(cur);
            let mut lr = alloc_like(&up_cdef);
            if lr_on {
                for j in 0..chunks {
                    self.lr_stripe(j, &up_cur, &up_cdef, &mut lr, scratch);
                }
            }
            for p in 0..self.num_planes {
                let src = if types[p] != 0 { &lr[p] } else { &up_cdef[p] };
                for j in 0..chunks {
                    f.planes[p].publish(j, src);
                }
            }
            f.progress.set(chunks as u32);
            return Ok(());
        }
        if cdef_on {
            for (dst, src) in cdef_buf.iter_mut().zip(self.cur.iter()) {
                dst.ensure_like(src);
            }
        }
        if lr_on {
            for (dst, src) in lr_buf.iter_mut().zip(self.cur.iter()) {
                dst.ensure_like(src);
            }
        }
        let sb_h = if self.sb128 { 128 } else { 64 };
        let (mut lf_done, mut cdef_done, mut lr_done) = (0, 0, 0);
        for (k, row) in ops.iter().enumerate() {
            self.replay_row(row, refs)?;
            let finished = k + 1 == ops.len();
            let lf_target = if finished {
                units
            } else {
                ((k + 1) * sb_h / 64).saturating_sub(1).min(units)
            };
            while lf_done < lf_target {
                self.loop_filter_unit(lf_done);
                lf_done += 1;
            }
            let cdef_target = if lf_done == units {
                units
            } else {
                lf_done.saturating_sub(1)
            };
            while cdef_done < cdef_target {
                if cdef_on {
                    self.cdef_unit(cdef_done, cdef_buf);
                }
                cdef_done += 1;
            }
            let lr_target = if cdef_done == units {
                chunks
            } else {
                cdef_done.min(chunks)
            };
            while lr_done < lr_target {
                let cdef = if cdef_on { &*cdef_buf } else { &self.cur };
                if lr_on {
                    self.lr_stripe(lr_done, &self.cur, cdef, lr_buf, scratch);
                }
                for p in 0..self.num_planes {
                    let src = if lr_on && types[p] != 0 {
                        &lr_buf[p]
                    } else {
                        &cdef[p]
                    };
                    f.planes[p].publish(lr_done, src);
                }
                lr_done += 1;
                f.progress.set(lr_done as u32);
            }
        }
        Ok(())
    }
}
