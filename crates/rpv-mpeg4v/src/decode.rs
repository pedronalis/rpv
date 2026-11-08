//! Macroblock, block texture and motion-compensation decoding.

use crate::bits::Bits;
use crate::idct;
use crate::tables;
use crate::vlc::{self, round_chroma};
use crate::{Frame, Seq, VopHeader};
use rpv_core::{Error, Result};

const QUANT_TAB: [i32; 4] = [-1, -2, 1, 2];
const ESCAPE: i16 = 102;

pub(crate) struct Picture<'a> {
    seq: &'a Seq,
    frame: Frame,
    dc_y: Vec<i16>,
    dc_b8: usize,
    dc_c: Vec<[i16; 2]>,
    ac_y: Vec<[i16; 16]>,
    ac_c: Vec<[[i16; 16]; 2]>,
    qscale: i32,
    threshold: u8,
    ac_pred_active: bool,
    current_mb: (usize, usize),
    slice_start_row: usize,
    last_mv: [[i16; 2]; 2],
}

impl<'a> Picture<'a> {
    pub fn new(seq: &'a Seq, time: i64, pts: Option<i64>) -> Self {
        let dc_b8 = seq.mb_width * 2 + 1;
        let luma = dc_b8 * (seq.mb_height * 2 + 2) + dc_b8;
        let chroma = seq.mb_width * seq.mb_height;
        let frame = Frame::new(seq, time, pts).expect("frame size checked");
        Self {
            seq,
            frame,
            dc_y: vec![1024; luma],
            dc_b8,
            dc_c: vec![[1024; 2]; chroma],
            ac_y: vec![[0; 16]; luma],
            ac_c: vec![[[0; 16]; 2]; chroma],
            qscale: 1,
            threshold: 99,
            ac_pred_active: false,
            current_mb: (0, 0),
            slice_start_row: 0,
            last_mv: [[0; 2]; 2],
        }
    }

    pub fn finish(self) -> Frame {
        self.frame
    }

    pub fn decode(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        forward: Option<&Frame>,
        backward: Option<&Frame>,
    ) -> Result<()> {
        self.threshold = header.intra_dc_threshold;
        let mut qscale = header.qscale as i32;
        let mb_count = self.seq.mb_width * self.seq.mb_height;
        for mb_y in 0..self.seq.mb_height {
            if mb_y > 0 && self.seq.resync_marker {
                if let Some(q) = self.try_resync(br, header, mb_count)? {
                    qscale = q;
                    self.slice_start_row = mb_y;
                }
            }
            for mb_x in 0..self.seq.mb_width {
                self.decode_mb(header, br, mb_x, mb_y, &mut qscale, forward, backward)?;
            }
        }
        Ok(())
    }

    #[allow(unused_assignments)]
    fn decode_mb(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        mb_x: usize,
        mb_y: usize,
        qscale: &mut i32,
        forward: Option<&Frame>,
        backward: Option<&Frame>,
    ) -> Result<()> {
        let mb_index = self.frame.mb_index(mb_x, mb_y);
        self.current_mb = (mb_x, mb_y);
        self.qscale = *qscale;
        let mut cbp = 0u32;
        let mut intra = false;
        let mut ac_pred = false;
        let mut skip = false;
        let mut is_8x8 = false;
        let mut fwd = [[0i16; 2]; 4];
        let mut bwd = [[0i16; 2]; 4];
        let mut has_fwd = false;
        let mut has_bwd = false;
        let mut blocks = [[0i16; 64]; 6];
        let mut last = [-1i32; 6];

        match header.pict_type {
            1 => {
                let mut cbpc;
                loop {
                    cbpc = vlc::INTRA_MCBPC
                        .decode(br)
                        .ok_or_else(|| Error::Invalid("bad I MCBPC".into()))?;
                    if cbpc != 8 {
                        break;
                    }
                }
                let dquant = cbpc & 4 != 0;
                intra = true;
                ac_pred = br.bit() != 0;
                let cbpy = vlc::CBPY
                    .decode(br)
                    .ok_or_else(|| Error::Invalid("bad CBPY".into()))?
                    as u32;
                cbp = (cbpc as u32 & 3) | (cbpy << 2);
                let use_dc = *qscale < i32::from(self.threshold);
                if dquant {
                    *qscale = set_qscale(*qscale + QUANT_TAB[br.bits(2) as usize]);
                }
                self.qscale = *qscale;
                self.ac_pred_active = ac_pred;
                self.decode_blocks(
                    br,
                    &mut blocks,
                    &mut last,
                    cbp,
                    true,
                    use_dc,
                    ac_pred,
                    *qscale,
                )?;
            }
            2 => {
                has_fwd = true;
                if br.bit() != 0 {
                    skip = true;
                } else {
                    let mut cbpc;
                    loop {
                        cbpc = vlc::INTER_MCBPC
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad P MCBPC".into()))?;
                        if cbpc != 20 {
                            break;
                        }
                    }
                    let dquant = cbpc & 8 != 0;
                    intra = cbpc & 4 != 0;
                    if intra {
                        ac_pred = br.bit() != 0;
                        let cbpy = vlc::CBPY
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad CBPY".into()))?
                            as u32;
                        cbp = (cbpc as u32 & 3) | (cbpy << 2);
                        let use_dc = *qscale < i32::from(self.threshold);
                        if dquant {
                            *qscale = set_qscale(*qscale + QUANT_TAB[br.bits(2) as usize]);
                        }
                        self.qscale = *qscale;
                        self.ac_pred_active = ac_pred;
                        self.decode_blocks(
                            br,
                            &mut blocks,
                            &mut last,
                            cbp,
                            true,
                            use_dc,
                            ac_pred,
                            *qscale,
                        )?;
                    } else {
                        let cbpy = vlc::CBPY
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad CBPY".into()))?
                            as u32
                            ^ 0x0f;
                        cbp = (cbpc as u32 & 3) | (cbpy << 2);
                        if dquant {
                            *qscale = set_qscale(*qscale + QUANT_TAB[br.bits(2) as usize]);
                        }
                        self.qscale = *qscale;
                        if cbpc & 16 != 0 {
                            is_8x8 = true;
                            for i in 0..4 {
                                let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, i);
                                let mx = decode_motion(br, pred_x, header.f_code)?;
                                let my = decode_motion(br, pred_y, header.f_code)?;
                                fwd[i] = [mx, my];
                                let bx = mb_x * 2 + (i & 1);
                                let by = mb_y * 2 + (i >> 1);
                                {
                                    let idx = self.frame.mv_index(bx, by);
                                    self.frame.mv[idx] = [mx, my];
                                }
                            }
                        } else {
                            let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, 0);
                            let mx = decode_motion(br, pred_x, header.f_code)?;
                            let my = decode_motion(br, pred_y, header.f_code)?;
                            fwd[0] = [mx, my];
                        }
                        self.decode_blocks(
                            br,
                            &mut blocks,
                            &mut last,
                            cbp,
                            false,
                            false,
                            false,
                            *qscale,
                        )?;
                    }
                }
            }
            3 => {
                let next =
                    backward.ok_or_else(|| Error::Invalid("B without future reference".into()))?;
                if mb_x == 0 {
                    self.last_mv = [[0; 2]; 2];
                }
                skip = next.skip[mb_index];
                if skip {
                    fwd = [[0; 2]; 4];
                    has_fwd = true;
                } else {
                    let modb1 = br.bit() != 0;
                    let mut mb_type = 0i16;
                    let mut direct = false;
                    if modb1 {
                        direct = true;
                        mb_type = 0;
                        cbp = 0;
                    } else {
                        let modb2 = br.bit() != 0;
                        mb_type = vlc::MB_TYPE_B
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad B mb type".into()))?;
                        if modb2 {
                            cbp = 0;
                        } else {
                            cbp = br.bits(6);
                        }
                        if mb_type != 0 && cbp != 0 && br.bit() != 0 {
                            *qscale = set_qscale(*qscale + if br.bit() != 0 { 4 } else { -2 });
                        }
                        if mb_type == 0 {
                            direct = true;
                        }
                    }
                    self.qscale = *qscale;
                    self.decode_blocks(
                        br,
                        &mut blocks,
                        &mut last,
                        cbp,
                        false,
                        false,
                        false,
                        *qscale,
                    )?;
                    if direct {
                        let (mx, my) = if modb1 {
                            (0, 0)
                        } else {
                            (decode_motion(br, 0, 1)?, decode_motion(br, 0, 1)?)
                        };
                        let colocated_8x8 = next.is_8x8[mb_index];
                        if colocated_8x8 {
                            is_8x8 = true;
                            for i in 0..4 {
                                let bx = mb_x * 2 + (i & 1);
                                let by = mb_y * 2 + (i >> 1);
                                let p = next.mv[next.mv_index(bx, by)];
                                let (f, b) = direct_mv(p, header, mx, my);
                                fwd[i] = f;
                                bwd[i] = b;
                            }
                        } else {
                            let p = next.mv[next.mv_index(mb_x * 2, mb_y * 2)];
                            let (f, b) = direct_mv(p, header, mx, my);
                            fwd = [f; 4];
                            bwd = [b; 4];
                        }
                        has_fwd = true;
                        has_bwd = true;
                    } else {
                        if mb_type == 1 || mb_type == 3 {
                            let mx = decode_motion(br, self.last_mv[0][0], header.f_code)?;
                            let my = decode_motion(br, self.last_mv[0][1], header.f_code)?;
                            fwd[0] = [mx, my];
                            self.last_mv[0] = [mx, my];
                            has_fwd = true;
                        }
                        if mb_type == 1 || mb_type == 2 {
                            let mx = decode_motion(br, self.last_mv[1][0], header.b_code)?;
                            let my = decode_motion(br, self.last_mv[1][1], header.b_code)?;
                            bwd[0] = [mx, my];
                            self.last_mv[1] = [mx, my];
                            has_bwd = true;
                        }
                    }
                }
            }
            _ => return Err(Error::Unsupported("MPEG-4 sprite VOP".into())),
        }

        self.frame.skip[mb_index] = skip;
        self.frame.intra[mb_index] = intra;
        self.frame.is_8x8[mb_index] = is_8x8;
        self.frame.qscale[mb_index] = *qscale as u8;
        for i in 0..4 {
            let bx = mb_x * 2 + (i & 1);
            let by = mb_y * 2 + (i >> 1);
            let value = if intra || (skip && header.pict_type != 2) {
                [0, 0]
            } else if is_8x8 {
                fwd[i]
            } else {
                fwd[0]
            };
            {
                let idx = self.frame.mv_index(bx, by);
                self.frame.mv[idx] = value;
            }
        }
        if !intra {
            if has_fwd {
                let reference =
                    forward.ok_or_else(|| Error::Invalid("missing forward reference".into()))?;
                self.motion(
                    reference,
                    mb_x,
                    mb_y,
                    &fwd,
                    is_8x8,
                    false,
                    header.no_rounding,
                );
            }
            if has_bwd {
                let reference =
                    backward.ok_or_else(|| Error::Invalid("missing backward reference".into()))?;
                self.motion(reference, mb_x, mb_y, &bwd, is_8x8, true, false);
            }
        }
        self.reconstruct(&blocks, &last, cbp, intra, mb_x, mb_y);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_blocks(
        &mut self,
        br: &mut Bits<'_>,
        blocks: &mut [[i16; 64]; 6],
        last: &mut [i32; 6],
        mut cbp: u32,
        intra: bool,
        use_dc: bool,
        ac_pred: bool,
        qscale: i32,
    ) -> Result<()> {
        for n in 0..6 {
            let coded = cbp & 32 != 0;
            last[n] =
                self.decode_block(br, &mut blocks[n], n, coded, intra, use_dc, ac_pred, qscale)?;
            cbp <<= 1;
        }
        Ok(())
    }

    fn decode_block(
        &mut self,
        br: &mut Bits<'_>,
        block: &mut [i16; 64],
        n: usize,
        coded: bool,
        intra: bool,
        use_dc: bool,
        ac_pred: bool,
        qscale: i32,
    ) -> Result<i32> {
        self.qscale = qscale;
        let (mb_x, mb_y) = self.current_mb;
        let mb_index = self.frame.mb_index(mb_x, mb_y);
        self.frame.qscale[mb_index] = qscale as u8;
        block.fill(0);
        let mut i: i32;
        let mut dc_dir = 0i32;
        let mut pred = 0i16;
        let mut qmul = 1i32;
        let mut qadd = 0i32;
        let scan: &[u8; 64];

        if intra {
            if use_dc {
                let (level, dir) = self.decode_dc(br, n)?;
                block[0] = level as i16;
                dc_dir = dir;
                i = 0;
            } else {
                i = -1;
                let (p, dir) = self.pred_dc(n);
                pred = p;
                dc_dir = dir;
            }
            if !coded {
                if !use_dc {
                    block[0] = self.get_level_dc(n, pred, 0) as i16;
                    i = 0;
                }
                self.pred_ac(block, n, dc_dir);
                if ac_pred {
                    i = 63;
                }
                return Ok(i);
            }
            scan = if ac_pred {
                if dc_dir == 0 {
                    &tables::ALTERNATE_VERTICAL
                } else {
                    &tables::ALTERNATE_HORIZONTAL
                }
            } else {
                &tables::ZIGZAG
            };
        } else {
            i = -1;
            if !coded {
                return Ok(-1);
            }
            scan = &tables::ZIGZAG;
            if !self.seq.mpeg_quant {
                qmul = qscale * 2;
                qadd = (qscale - 1) | 1;
            }
        }

        let table = if intra {
            &tables::INTRA_RL
        } else {
            &tables::INTER_RL
        };
        let last_base: i16 = if intra { 67 } else { 58 };
        let vlc = if intra {
            &*vlc::INTRA_RL_VLC
        } else {
            &*vlc::INTER_RL_VLC
        };
        let limits = if intra {
            &*vlc::INTRA_LIMITS
        } else {
            &*vlc::INTER_LIMITS
        };

        loop {
            let idx = vlc
                .decode(br)
                .ok_or_else(|| Error::Invalid("bad DCT VLC".into()))?;
            let (run, level, is_last, signed) = if idx == ESCAPE {
                let head = br.peek(2);
                if head & 2 == 0 {
                    br.skip(1);
                    let idx2 = vlc
                        .decode(br)
                        .ok_or_else(|| Error::Invalid("bad escape VLC".into()))?;
                    if idx2 == ESCAPE {
                        return Err(Error::Invalid("nested escape".into()));
                    }
                    let entry = table[idx2 as usize];
                    let last = idx2 >= last_base;
                    let base_level = i32::from(entry.3) * qmul + qadd;
                    let value = base_level
                        + i32::from(limits.max_level[usize::from(last)][entry.2 as usize]) * qmul;
                    (entry.2 as i32 + 1, value, last, true)
                } else if head & 1 == 0 {
                    br.skip(2);
                    let idx2 = vlc
                        .decode(br)
                        .ok_or_else(|| Error::Invalid("bad escape VLC".into()))?;
                    if idx2 == ESCAPE {
                        return Err(Error::Invalid("nested escape".into()));
                    }
                    let entry = table[idx2 as usize];
                    let last = idx2 >= last_base;
                    let value = i32::from(entry.3) * qmul + qadd;
                    let run = entry.2 as i32
                        + i32::from(limits.max_run[usize::from(last)][entry.3 as usize])
                        + 2;
                    (run, value, last, true)
                } else {
                    br.skip(2);
                    let last = br.bit() != 0;
                    let run = br.bits(6) as i32;
                    br.bit();
                    let level = br.sbits(12);
                    br.bit();
                    let level = if level > 0 {
                        level * qmul + qadd
                    } else {
                        level * qmul - qadd
                    };
                    (run + 1, level.clamp(-2048, 2047), last, false)
                }
            } else {
                let entry = table[idx as usize];
                (
                    entry.2 as i32 + 1,
                    i32::from(entry.3) * qmul + qadd,
                    idx >= last_base,
                    true,
                )
            };
            let level = if signed {
                let sign = br.bit();
                if sign != 0 { -level } else { level }
            } else {
                level
            };
            i += run;
            if is_last {
                i += 192;
            }
            if i > 62 {
                i -= 192;
                if !(0..64).contains(&i) {
                    return Err(Error::Invalid("AC coefficient outside block".into()));
                }
                block[scan[i as usize] as usize] = level as i16;
                break;
            }
            if i < 0 {
                return Err(Error::Invalid("negative AC position".into()));
            }
            block[scan[i as usize] as usize] = level as i16;
        }

        if intra && !use_dc {
            block[0] = self.get_level_dc(n, pred, 0) as i16;
            if i == -1 {
                i = 0;
            }
        }
        if intra {
            self.pred_ac(block, n, dc_dir);
            if ac_pred {
                i = 63;
            }
        }
        Ok(i)
    }

    fn luma_dc_index(&self, n: usize) -> usize {
        let (mb_x, mb_y) = self.current_mb;
        let b8 = self.dc_b8;
        let base = b8 + 1;
        let i0 = 2 * mb_y * b8 + 2 * mb_x;
        base + match n {
            0 => i0,
            1 => i0 + 1,
            2 => i0 + b8,
            _ => i0 + b8 + 1,
        }
    }

    fn pred_dc(&self, n: usize) -> (i16, i32) {
        let (mb_x, mb_y) = self.current_mb;
        let (mut a, mut b, mut c);
        if n < 4 {
            let index = self.luma_dc_index(n);
            let b8 = self.dc_b8;
            a = self.dc_y[index - 1];
            b = self.dc_y[index - 1 - b8];
            c = self.dc_y[index - b8];
        } else {
            let plane = n - 4;
            a = self.dc_c_at(mb_x as isize - 1, mb_y as isize, plane);
            b = self.dc_c_at(mb_x as isize, mb_y as isize - 1, plane);
            c = self.dc_c_at(mb_x as isize - 1, mb_y as isize - 1, plane);
        }
        if mb_y == self.slice_start_row && n != 3 {
            if n != 2 {
                b = 1024;
                c = 1024;
            }
            if n != 1 && mb_x == 0 {
                b = 1024;
                a = 1024;
            }
        }
        if (i32::from(a) - i32::from(b)).abs() < (i32::from(b) - i32::from(c)).abs() {
            (c, 1)
        } else {
            (a, 0)
        }
    }

    fn decode_dc(&mut self, br: &mut Bits<'_>, n: usize) -> Result<(i32, i32)> {
        let vlc = if n < 4 {
            &*vlc::DC_LUM
        } else {
            &*vlc::DC_CHROM
        };
        let code = match vlc.decode(br) {
            Some(code) => code as u32,
            None => {
                return Err(Error::Invalid("bad DC VLC".into()));
            }
        };
        let level = if code == 0 {
            0
        } else {
            let value = br.xbits(code);
            if code > 8 {
                br.bit();
            }
            value
        };
        let (pred, dir) = self.pred_dc(n);
        let result = self.get_level_dc(n, pred, level);
        Ok((result, dir))
    }

    fn get_level_dc(&mut self, n: usize, pred: i16, level: i32) -> i32 {
        let q = self.qscale.clamp(1, 31) as usize;
        let scale = if n < 4 {
            i32::from(tables::Y_DC_SCALE[q])
        } else {
            i32::from(tables::C_DC_SCALE[q])
        };
        let pred_raw = (i32::from(pred) + (scale >> 1)) / scale;
        let value = level + pred_raw;
        let mut scaled = value * scale;
        scaled = scaled.clamp(0, 2047);
        if n < 4 {
            let index = self.luma_dc_index(n);
            self.dc_y[index] = scaled as i16;
        } else {
            let (_, _, mb_x, mb_y) = self.block_pos(n);
            let index = self.frame.mb_index(mb_x, mb_y);
            self.dc_c[index][n - 4] = scaled as i16;
        }
        value
    }

    fn pred_ac(&mut self, block: &mut [i16; 64], n: usize, dir: i32) {
        let (bx, by, mb_x, mb_y) = self.block_pos(n);
        let q = self.frame.qscale[self.frame.mb_index(mb_x, mb_y)] as i32;
        let current_index = if n < 4 {
            self.frame.mv_index(bx, by)
        } else {
            self.frame.mb_index(mb_x, mb_y)
        };
        let mut values = if n < 4 {
            self.ac_y[current_index]
        } else {
            self.ac_c[current_index][n - 4]
        };
        if self.ac_pred_active {
            if dir == 0 {
                let neighbor = if n < 4 {
                    if bx == 0 {
                        None
                    } else {
                        Some(self.ac_y[self.frame.mv_index(bx - 1, by)])
                    }
                } else if mb_x == 0 {
                    None
                } else {
                    Some(self.ac_c[self.frame.mb_index(mb_x - 1, mb_y)][n - 4])
                };
                let neighbor_q = if n >= 4 {
                    if mb_x == 0 {
                        q
                    } else {
                        self.frame.qscale[self.frame.mb_index(mb_x - 1, mb_y)] as i32
                    }
                } else if bx == 0 {
                    q
                } else {
                    let nx = if bx & 1 == 0 {
                        mb_x.saturating_sub(1)
                    } else {
                        mb_x
                    };
                    self.frame.qscale[self.frame.mb_index(nx, mb_y)] as i32
                };
                if let Some(ac) = neighbor {
                    let same = q == neighbor_q || n == 1 || n == 3;
                    for i in 1..8 {
                        let add = if same {
                            i32::from(ac[i])
                        } else {
                            rounded_div(i32::from(ac[i]) * neighbor_q, q)
                        };
                        block[i * 8] += add as i16;
                    }
                }
            } else {
                let top_available = if n < 4 {
                    by > self.slice_start_row * 2
                } else {
                    mb_y > self.slice_start_row
                };
                let neighbor = if !top_available {
                    None
                } else if n < 4 {
                    Some(self.ac_y[self.frame.mv_index(bx, by - 1)])
                } else {
                    Some(self.ac_c[self.frame.mb_index(mb_x, mb_y - 1)][n - 4])
                };
                let neighbor_q = if n >= 4 {
                    if mb_y <= self.slice_start_row {
                        q
                    } else {
                        self.frame.qscale[self.frame.mb_index(mb_x, mb_y - 1)] as i32
                    }
                } else if by <= self.slice_start_row * 2 {
                    q
                } else {
                    let ny = if by & 1 == 0 {
                        mb_y.saturating_sub(1)
                    } else {
                        mb_y
                    };
                    self.frame.qscale[self.frame.mb_index(mb_x, ny)] as i32
                };
                if let Some(ac) = neighbor {
                    let same = q == neighbor_q || n == 2 || n == 3;
                    for i in 1..8 {
                        let add = if same {
                            i32::from(ac[8 + i])
                        } else {
                            rounded_div(i32::from(ac[8 + i]) * neighbor_q, q)
                        };
                        block[i] += add as i16;
                    }
                }
            }
        }
        for i in 1..8 {
            values[i] = block[i * 8];
            values[8 + i] = block[i];
        }
        if n < 4 {
            self.ac_y[current_index] = values;
        } else {
            self.ac_c[current_index][n - 4] = values;
        }
    }

    fn block_pos(&self, n: usize) -> (usize, usize, usize, usize) {
        let (mb_x, mb_y) = self.current_mb;
        if n < 4 {
            (mb_x * 2 + (n & 1), mb_y * 2 + (n >> 1), mb_x, mb_y)
        } else {
            (mb_x, mb_y, mb_x, mb_y)
        }
    }

    fn dc_c_at(&self, x: isize, y: isize, plane: usize) -> i16 {
        if x < 0 || y < 0 || x >= self.seq.mb_width as isize || y >= self.seq.mb_height as isize {
            1024
        } else {
            self.dc_c[self.frame.mb_index(x as usize, y as usize)][plane]
        }
    }

    fn try_resync(
        &self,
        br: &mut Bits<'_>,
        header: &VopHeader,
        mb_count: usize,
    ) -> Result<Option<i32>> {
        let prefix = match header.pict_type {
            1 => 16,
            2 => u32::from(header.f_code) + 15,
            _ => u32::from(header.f_code.max(header.b_code).max(2)) + 15,
        };
        let saved = br.position();
        let mut zeros = 0u32;
        let mut found = false;
        for _ in 0..32 {
            if br.bit() != 0 {
                found = true;
                break;
            }
            zeros += 1;
        }
        if !found || zeros < prefix.saturating_sub(1) {
            br.set_position(saved);
            return Ok(None);
        }
        br.align();
        let mb_bits = (usize::BITS - (mb_count.saturating_sub(1)).leading_zeros()).max(1);
        let mb_num = br.bits(mb_bits) as usize;
        if mb_num == 0 || mb_num >= mb_count {
            br.set_position(saved);
            return Ok(None);
        }
        let mut qscale = br.bits(5) as i32;
        let extension = br.bit() != 0;
        if extension {
            while br.bit() != 0 {}
            br.bit();
            br.skip(if self.seq.time_increment_bits != 0 {
                self.seq.time_increment_bits
            } else {
                15
            });
            br.bit();
            let type_bits = br.bits(2);
            let _ = type_bits;
            br.bits(3);
            if header.pict_type != 1 {
                let _ = br.bits(3);
            }
            if header.pict_type == 3 {
                let _ = br.bits(3);
            }
        }
        if qscale == 0 {
            qscale = header.qscale as i32;
        }
        Ok(Some(qscale))
    }

    fn pred_motion(&self, mb_x: usize, mb_y: usize, block: usize) -> (i16, i16) {
        let bx = mb_x * 2 + (block & 1);
        let by = mb_y * 2 + (block >> 1);
        let a = self.frame.mv_at(bx as isize - 1, by as isize);
        let top = by as isize - 1;
        let slice_top = (self.slice_start_row * 2) as isize;
        let b = if by > 0 && top >= slice_top {
            self.frame.mv_at(bx as isize, top)
        } else {
            [0, 0]
        };
        let c = if by > 0 && top >= slice_top {
            self.frame.mv_at(bx as isize - 1, top)
        } else {
            [0, 0]
        };
        (mid_pred(a[0], b[0], c[0]), mid_pred(a[1], b[1], c[1]))
    }

    fn reconstruct(
        &mut self,
        blocks: &[[i16; 64]; 6],
        last: &[i32; 6],
        cbp: u32,
        intra: bool,
        mb_x: usize,
        mb_y: usize,
    ) {
        if intra {
            for n in 0..6 {
                let mut block = blocks[n];
                self.unquant_intra(&mut block, n, self.qscale);

                let (off, line) = block_offset(&self.frame, mb_x, mb_y, n);
                if n < 4 {
                    idct::put(&mut block, &mut self.frame.y[off..], line);
                } else if n == 4 {
                    idct::put(&mut block, &mut self.frame.u[off..], line);
                } else {
                    idct::put(&mut block, &mut self.frame.v[off..], line);
                }
            }
        } else {
            let mut cbp = cbp;
            for n in 0..6 {
                let coded = cbp & 32 != 0;
                cbp <<= 1;
                if !coded || last[n] < 0 {
                    continue;
                }
                let mut block = blocks[n];
                if self.seq.mpeg_quant {
                    self.unquant_inter(&mut block, n, self.qscale);
                }
                let (off, line) = block_offset(&self.frame, mb_x, mb_y, n);
                if n < 4 {
                    idct::add(&mut block, &mut self.frame.y[off..], line);
                } else if n == 4 {
                    idct::add(&mut block, &mut self.frame.u[off..], line);
                } else {
                    idct::add(&mut block, &mut self.frame.v[off..], line);
                }
            }
        }
    }

    fn unquant_intra(&self, block: &mut [i16; 64], n: usize, qscale: i32) {
        let q = qscale.clamp(1, 31) as usize;
        let scale = if n < 4 {
            i32::from(tables::Y_DC_SCALE[q])
        } else {
            i32::from(tables::C_DC_SCALE[q])
        };
        block[0] = (i32::from(block[0]) * scale) as i16;
        let q2 = qscale << 1;
        if self.seq.mpeg_quant {
            for i in 1..64 {
                let level = i32::from(block[i]);
                if level != 0 {
                    let matrix = i32::from(self.seq.intra_matrix[i]);
                    block[i] = if level < 0 {
                        (-(((-level) * q2 * matrix) >> 4)) as i16
                    } else {
                        ((level * q2 * matrix) >> 4) as i16
                    };
                }
            }
        } else {
            let qadd = (qscale - 1) | 1;
            for i in 1..64 {
                let level = i32::from(block[i]);
                if level != 0 {
                    block[i] = if level < 0 {
                        (level * q2 - qadd) as i16
                    } else {
                        (level * q2 + qadd) as i16
                    };
                }
            }
        }
    }

    fn unquant_inter(&self, block: &mut [i16; 64], _n: usize, qscale: i32) {
        let q2 = qscale << 1;
        for i in 0..64 {
            let level = i32::from(block[i]);
            if level != 0 {
                let matrix = i32::from(self.seq.inter_matrix[i]);
                block[i] = if level < 0 {
                    (-(((((-level) << 1) + 1) * q2 * matrix) >> 5)) as i16
                } else {
                    ((((level << 1) + 1) * q2 * matrix) >> 5) as i16
                };
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn motion(
        &mut self,
        reference: &Frame,
        mb_x: usize,
        mb_y: usize,
        mvs: &[[i16; 2]; 4],
        is_8x8: bool,
        average: bool,
        no_rounding: bool,
    ) {
        let h_edge = self.seq.mb_width * 16;
        let v_edge = self.seq.mb_height * 16;
        let stride = self.frame.stride();
        let cstride = self.frame.cstride();
        if is_8x8 {
            for i in 0..4 {
                let dx = (i & 1) * 8;
                let dy = (i >> 1) * 8;
                motion_block(
                    &mut self.frame.y,
                    stride,
                    &reference.y,
                    reference.stride(),
                    (mb_x * 16 + dx) as i32,
                    (mb_y * 16 + dy) as i32,
                    8,
                    8,
                    i32::from(mvs[i][0]),
                    i32::from(mvs[i][1]),
                    h_edge,
                    v_edge,
                    average,
                    no_rounding,
                );
            }
            let sum_x: i32 = mvs.iter().map(|mv| i32::from(mv[0])).sum();
            let sum_y: i32 = mvs.iter().map(|mv| i32::from(mv[1])).sum();
            let mx = round_chroma(sum_x);
            let my = round_chroma(sum_y);
            for plane in 0..2 {
                let (dst, src) = if plane == 0 {
                    (&mut self.frame.u, &reference.u)
                } else {
                    (&mut self.frame.v, &reference.v)
                };
                choma_motion(
                    dst,
                    cstride,
                    src,
                    reference.cstride(),
                    mb_x,
                    mb_y,
                    mx,
                    my,
                    average,
                    no_rounding,
                    h_edge,
                    v_edge,
                );
            }
        } else {
            motion_block(
                &mut self.frame.y,
                stride,
                &reference.y,
                reference.stride(),
                (mb_x * 16) as i32,
                (mb_y * 16) as i32,
                16,
                16,
                i32::from(mvs[0][0]),
                i32::from(mvs[0][1]),
                h_edge,
                v_edge,
                average,
                no_rounding,
            );
            for plane in 0..2 {
                let (dst, src) = if plane == 0 {
                    (&mut self.frame.u, &reference.u)
                } else {
                    (&mut self.frame.v, &reference.v)
                };
                choma_motion(
                    dst,
                    cstride,
                    src,
                    reference.cstride(),
                    mb_x,
                    mb_y,
                    i32::from(mvs[0][0]) >> 1,
                    i32::from(mvs[0][1]) >> 1,
                    average,
                    no_rounding,
                    h_edge,
                    v_edge,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn choma_motion(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    mb_x: usize,
    mb_y: usize,
    mx: i32,
    my: i32,
    average: bool,
    no_rounding: bool,
    h_edge: usize,
    v_edge: usize,
) {
    let h = h_edge / 2;
    let v = v_edge / 2;
    motion_block(
        dst,
        dstride,
        src,
        sstride,
        (mb_x * 8) as i32,
        (mb_y * 8) as i32,
        8,
        8,
        mx,
        my,
        h,
        v,
        average,
        no_rounding,
    );
}

#[allow(clippy::too_many_arguments)]
fn motion_block(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    src_x: i32,
    src_y: i32,
    width: usize,
    height: usize,
    mx: i32,
    my: i32,
    h_edge: usize,
    v_edge: usize,
    average: bool,
    no_rounding: bool,
) {
    let sx = src_x + (mx >> 1);
    let sy = src_y + (my >> 1);
    let dxy = (((my & 1) << 1) | (mx & 1)) as usize;
    let frac_x = (mx & 1) as usize;
    let frac_y = (my & 1) as usize;
    let sxu = sx.max(0) as usize;
    let syu = sy.max(0) as usize;
    let edge = sx < 0
        || sy < 0
        || sxu + width - 1 + frac_x >= h_edge
        || syu + height - 1 + frac_y >= v_edge;
    if edge {
        let mut buffer = [0u8; 17 * 17];
        emulate_edge(
            &mut buffer,
            width + 1,
            src,
            sstride,
            width + 1,
            height + 1,
            sx,
            sy,
            h_edge,
            v_edge,
        );
        blend(
            dst,
            dstride,
            &buffer,
            width + 1,
            width,
            height,
            dxy,
            average,
            no_rounding,
        );
    } else {
        let offset = syu * sstride + sxu;
        blend(
            dst,
            dstride,
            &src[offset..],
            sstride,
            width,
            height,
            dxy,
            average,
            no_rounding,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emulate_edge(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    block_w: usize,
    block_h: usize,
    src_x: i32,
    src_y: i32,
    w: usize,
    h: usize,
) {
    for y in 0..block_h {
        for x in 0..block_w {
            let sx = (src_x + x as i32).clamp(0, w as i32 - 1) as usize;
            let sy = (src_y + y as i32).clamp(0, h as i32 - 1) as usize;
            dst[y * dstride + x] = src[sy * sstride + sx];
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    width: usize,
    height: usize,
    dxy: usize,
    average: bool,
    no_rounding: bool,
) {
    let round = usize::from(!no_rounding);
    for y in 0..height {
        for x in 0..width {
            let value = match dxy {
                0 => u32::from(src[y * sstride + x]),
                1 => {
                    let a = u32::from(src[y * sstride + x]);
                    let b = u32::from(src[y * sstride + x + 1]);
                    (a + b + round as u32) >> 1
                }
                2 => {
                    let a = u32::from(src[y * sstride + x]);
                    let b = u32::from(src[(y + 1) * sstride + x]);
                    (a + b + round as u32) >> 1
                }
                _ => {
                    let a = u32::from(src[y * sstride + x]);
                    let b = u32::from(src[y * sstride + x + 1]);
                    let c = u32::from(src[(y + 1) * sstride + x]);
                    let d = u32::from(src[(y + 1) * sstride + x + 1]);
                    (a + b + c + d + 1 + round as u32) >> 2
                }
            };
            let value = if average {
                (u32::from(dst[y * dstride + x]) + value + 1) >> 1
            } else {
                value
            };
            dst[y * dstride + x] = value as u8;
        }
    }
}

fn block_offset(frame: &Frame, mb_x: usize, mb_y: usize, n: usize) -> (usize, usize) {
    if n < 4 {
        (
            (mb_y * 16 + (n >> 1) * 8) * frame.stride() + mb_x * 16 + (n & 1) * 8,
            frame.stride(),
        )
    } else {
        ((mb_y * 8) * frame.cstride() + mb_x * 8, frame.cstride())
    }
}

fn set_qscale(value: i32) -> i32 {
    value.clamp(1, 31)
}

fn rounded_div(a: i32, b: i32) -> i32 {
    if b == 0 {
        return a;
    }
    if a >= 0 {
        (a + (b >> 1)) / b
    } else {
        (a - (b >> 1)) / b
    }
}

fn mid_pred(a: i16, b: i16, c: i16) -> i16 {
    let mut values = [a, b, c];
    values.sort_unstable();
    values[1]
}

fn decode_motion(br: &mut Bits<'_>, pred: i16, f_code: u8) -> Result<i16> {
    let code = vlc::MV
        .decode(br)
        .ok_or_else(|| Error::Invalid("bad motion VLC".into()))?;
    if code == 0 {
        return Ok(pred);
    }
    let sign = br.bit();
    let shift = f_code.saturating_sub(1);
    let mut value = i32::from(code);
    if shift > 0 {
        value = (value - 1) << shift;
        value |= br.bits(shift as u32) as i32;
        value += 1;
    }
    if sign != 0 {
        value = -value;
    }
    value += i32::from(pred);
    let bits = 5 + f_code as u32;
    let value = (value << (32 - bits)) >> (32 - bits);
    Ok(value as i16)
}

fn direct_mv(p: [i16; 2], header: &VopHeader, mx: i16, my: i16) -> ([i16; 2], [i16; 2]) {
    let pp = header.pp_time as i32;
    let pb = header.pb_time as i32;
    if pp == 0 {
        return ([mx, my], [0, 0]);
    }
    let px = i32::from(p[0]);
    let py = i32::from(p[1]);
    let fx = px * pb / pp + i32::from(mx);
    let fy = py * pb / pp + i32::from(my);
    let bx = if mx != 0 {
        fx - px
    } else {
        px * (pb - pp) / pp
    };
    let by = if my != 0 {
        fy - py
    } else {
        py * (pb - pp) / pp
    };
    ([fx as i16, fy as i16], [bx as i16, by as i16])
}
