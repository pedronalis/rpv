//! Macroblock, block texture and motion-compensation decoding.

use crate::bits::Bits;
use crate::idct;
use crate::tables;
use crate::vlc::{self, round_chroma};
use crate::{Frame, Seq, VopHeader, sprite_amv};
use rpv_core::{Error, Result};

const QUANT_TAB: [i32; 4] = [-1, -2, 1, 2];
const ESCAPE: i16 = 102;
const DC_MARKER: u32 = 0x6B001;
const MOTION_MARKER: u32 = 0x1F001;
type ResyncPoint = (i32, usize, usize, usize, usize);

#[derive(Clone, Copy)]
struct MbRender {
    skip: bool,
    intra: bool,
    is_8x8: bool,
    mcsel: bool,
    interlaced_dct: bool,
    field_motion: bool,
    field_select: [bool; 2],
    bwd_field_select: [bool; 2],
    fwd: [[i16; 2]; 4],
    bwd: [[i16; 2]; 4],
    has_fwd: bool,
    has_bwd: bool,
    cbp: u32,
    qscale: i32,
}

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
    resync_mb_x: usize,
    resync_mb_y: usize,
    first_slice_line: bool,
    last_mv: [[[i16; 2]; 2]; 2],
    h263: bool,
    spark_extended: bool,
    alternate_scan: bool,
    pred_dir: Vec<u8>,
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
            resync_mb_x: 0,
            resync_mb_y: 0,
            first_slice_line: true,
            last_mv: [[[0; 2]; 2]; 2],
            h263: false,
            spark_extended: false,
            alternate_scan: false,
            pred_dir: vec![0; seq.mb_width * seq.mb_height],
        }
    }

    pub fn finish(self) -> Frame {
        self.frame
    }

    /// The picture being reconstructed, for decoders that only borrow this
    /// one's motion compensation (MS-MPEG-4).
    pub(crate) fn frame_mut(&mut self) -> &mut Frame {
        &mut self.frame
    }

    pub fn decode_h263(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        forward: Option<&Frame>,
        spark_extended: bool,
    ) -> Result<()> {
        self.spark_extended = spark_extended;
        self.h263 = true;
        self.threshold = 99;
        let mut qscale = header.qscale as i32;
        let mut mb_x = 0usize;
        let mut mb_y = 0usize;
        self.resync_mb_x = 0;
        self.resync_mb_y = 0;
        self.first_slice_line = true;
        while mb_y < self.seq.mb_height {
            // A group-of-blocks header starts with sixteen zero bits.
            if mb_x == 0 && mb_y > 0 && br.peek(16) == 0 {
                br.skip(16);
                let mut guard = 0;
                while br.bit() == 0 {
                    guard += 1;
                    if guard > 32 {
                        return Err(Error::Invalid("bad H.263 GOB header".into()));
                    }
                }
                let group = br.bits(5) as usize;
                br.skip(2);
                let group_qscale = br.bits(5) as i32;
                if group_qscale != 0 {
                    qscale = group_qscale;
                }
                mb_y = group;
                mb_x = 0;
                self.resync_mb_x = 0;
                self.resync_mb_y = group;
                self.first_slice_line = true;
                if mb_y >= self.seq.mb_height {
                    break;
                }
                continue;
            }
            if self.resync_mb_x == mb_x && self.resync_mb_y + 1 == mb_y {
                self.first_slice_line = false;
            }
            if let Err(error) = self.decode_mb_h263(header, br, mb_x, mb_y, &mut qscale, forward) {
                return Err(Error::Invalid(format!(
                    "{error} at mb {mb_x},{mb_y} bit {}",
                    br.position()
                )));
            }
            mb_x += 1;
            if mb_x == self.seq.mb_width {
                mb_x = 0;
                mb_y += 1;
            }
        }
        Ok(())
    }

    fn decode_mb_h263(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        mb_x: usize,
        mb_y: usize,
        qscale: &mut i32,
        forward: Option<&Frame>,
    ) -> Result<()> {
        self.current_mb = (mb_x, mb_y);
        self.qscale = *qscale;
        let mut cbp = 0u32;
        let mut intra = false;
        let mut skip = false;
        let mut is_8x8 = false;
        let mut fwd = [[0i16; 2]; 4];
        let mut blocks = [[0i16; 64]; 6];
        let mut last = [-1i32; 6];

        if header.pict_type == 2 {
            loop {
                if br.bit() != 0 {
                    skip = true;
                    break;
                }
                let cbpc = vlc::INTER_MCBPC
                    .decode(br)
                    .ok_or_else(|| Error::Invalid("bad H.263 P MCBPC".into()))?;
                if cbpc != 20 {
                    if cbpc & 4 != 0 {
                        intra = true;
                    }
                    let dquant = cbpc & 8 != 0;
                    if intra {
                        let cbpy = vlc::CBPY
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad H.263 CBPY".into()))?
                            as u32;
                        cbp = (cbpc as u32 & 3) | (cbpy << 2);
                        if dquant {
                            *qscale = set_qscale(*qscale + QUANT_TAB[br.bits(2) as usize]);
                        }
                    } else {
                        let cbpy = (vlc::CBPY
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad H.263 CBPY".into()))?
                            as u32)
                            ^ 0x0f;
                        cbp = (cbpc as u32 & 3) | (cbpy << 2);
                        if dquant {
                            *qscale = set_qscale(*qscale + QUANT_TAB[br.bits(2) as usize]);
                        }
                        if cbpc & 16 != 0 {
                            is_8x8 = true;
                            for i in 0..4 {
                                let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, i);
                                let mx = decode_motion(br, pred_x, 1)?;
                                let my = decode_motion(br, pred_y, 1)?;
                                fwd[i] = [mx, my];
                            }
                        } else {
                            let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, 0);
                            let mx = decode_motion(br, pred_x, 1)?;
                            let my = decode_motion(br, pred_y, 1)?;
                            fwd[0] = [mx, my];
                        }
                    }
                    self.qscale = *qscale;
                    for n in 0..6 {
                        last[n] = self.decode_block_h263(
                            br,
                            &mut blocks[n],
                            n,
                            cbp & (32 >> n) != 0,
                            intra,
                        )?;
                    }
                    break;
                }
            }
        } else {
            intra = true;
            loop {
                let cbpc = vlc::INTRA_MCBPC
                    .decode(br)
                    .ok_or_else(|| Error::Invalid("bad H.263 I MCBPC".into()))?;
                if cbpc != 8 {
                    let dquant = cbpc & 4 != 0;
                    let cbpy = vlc::CBPY
                        .decode(br)
                        .ok_or_else(|| Error::Invalid("bad H.263 CBPY".into()))?
                        as u32;
                    cbp = (cbpc as u32 & 3) | (cbpy << 2);
                    if dquant {
                        *qscale = set_qscale(*qscale + QUANT_TAB[br.bits(2) as usize]);
                    }
                    self.qscale = *qscale;
                    for n in 0..6 {
                        last[n] = self.decode_block_h263(
                            br,
                            &mut blocks[n],
                            n,
                            cbp & (32 >> n) != 0,
                            true,
                        )?;
                    }
                    break;
                }
            }
        }

        let mb_index = self.frame.mb_index(mb_x, mb_y);
        self.qscale = *qscale;
        self.frame.skip[mb_index] = skip;
        self.frame.intra[mb_index] = intra;
        self.frame.is_8x8[mb_index] = is_8x8;
        self.frame.gmc[mb_index] = false;
        self.frame.qscale[mb_index] = *qscale as u8;
        for i in 0..4 {
            let bx = mb_x * 2 + (i & 1);
            let by = mb_y * 2 + (i >> 1);
            let value = if intra || skip {
                [0, 0]
            } else if is_8x8 {
                fwd[i]
            } else {
                fwd[0]
            };
            let idx = self.frame.mv_index(bx, by);
            self.frame.mv[idx] = value;
        }
        if !intra {
            let reference =
                forward.ok_or_else(|| Error::Invalid("missing H.263 reference".into()))?;
            self.motion(
                reference,
                mb_x,
                mb_y,
                &fwd,
                is_8x8,
                false,
                header.no_rounding,
                None,
                false,
            );
        }
        self.reconstruct_h263(&blocks, &last, cbp, intra, mb_x, mb_y);
        Ok(())
    }

    fn decode_block_h263(
        &mut self,
        br: &mut Bits<'_>,
        block: &mut [i16; 64],
        _n: usize,
        coded: bool,
        intra: bool,
    ) -> Result<i32> {
        block.fill(0);
        let mut i: i32;
        if intra {
            let mut level = br.bits(8) as i32;
            if level == 255 {
                level = 128;
            }
            block[0] = level as i16;
            i = 0;
        } else {
            i = -1;
        }
        if !coded {
            return Ok(i);
        }
        let scan = &tables::ZIGZAG;
        loop {
            let idx = vlc::INTER_RL_VLC
                .decode(br)
                .ok_or_else(|| Error::Invalid("bad H.263 DCT VLC".into()))?;
            let (run, level) = if idx == ESCAPE && self.spark_extended {
                let bits = if br.bit() == 0 { 7 } else { 11 };
                let run = br.bits(7) as i32 + 1;
                let level = br.sbits(bits);
                if level == 0 || level == -(1 << (bits - 1)) {
                    return Err(Error::Invalid("bad Spark escape level".into()));
                }
                (run, level)
            } else if idx == ESCAPE {
                let run = br.bits(7) as i32 + 1;
                let raw = br.bits(8) as i32;
                let mut level = if raw >= 128 { raw - 256 } else { raw };
                if level == -128 {
                    let low = br.bits(5) as i32;
                    let high = br.sbits(6);
                    level = low | (high << 5);
                }
                (run, level)
            } else {
                let entry = tables::INTER_RL[idx as usize];
                let mut run = entry.2 as i32 + 1;
                if idx >= 58 {
                    run += 192;
                }
                let level = entry.3 as i32;
                let level = if br.bit() != 0 { -level } else { level };
                (run, level)
            };
            i += run;
            if i >= 64 {
                // A "last" code overshoots the block and carries its real
                // position in the low six run bits.
                let adjusted = i - run + ((run - 1) & 63) + 1;
                if adjusted < 64 {
                    i = adjusted;
                    block[scan[i as usize] as usize] = level as i16;
                    break;
                }
                return Err(Error::Invalid("H.263 run overflow".into()));
            }
            if i < 0 {
                return Err(Error::Invalid("negative H.263 AC position".into()));
            }
            block[scan[i as usize] as usize] = level as i16;
        }
        Ok(i)
    }

    fn reconstruct_h263(
        &mut self,
        blocks: &[[i16; 64]; 6],
        last: &[i32; 6],
        cbp: u32,
        intra: bool,
        mb_x: usize,
        mb_y: usize,
    ) {
        let qmul = self.qscale << 1;
        let qadd = (self.qscale - 1) | 1;
        let mut cbp = cbp;
        for n in 0..6 {
            let coded = cbp & 32 != 0;
            cbp <<= 1;
            let (off, line) = block_offset(&self.frame, mb_x, mb_y, n);
            let mut block = blocks[n];
            if intra {
                block[0] = block[0].wrapping_mul(8);
                for value in block.iter_mut().skip(1) {
                    let level = i32::from(*value);
                    if level != 0 {
                        *value = if level < 0 {
                            (level * qmul - qadd) as i16
                        } else {
                            (level * qmul + qadd) as i16
                        };
                    }
                }
                if n < 4 {
                    idct::put(&mut block, &mut self.frame.y[off..], line);
                } else if n == 4 {
                    idct::put(&mut block, &mut self.frame.u[off..], line);
                } else {
                    idct::put(&mut block, &mut self.frame.v[off..], line);
                }
            } else if coded && last[n] >= 0 {
                for value in block.iter_mut() {
                    let level = i32::from(*value);
                    if level != 0 {
                        *value = if level < 0 {
                            (level * qmul - qadd) as i16
                        } else {
                            (level * qmul + qadd) as i16
                        };
                    }
                }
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

    pub fn decode(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        forward: Option<&Frame>,
        backward: Option<&Frame>,
    ) -> Result<()> {
        self.threshold = header.intra_dc_threshold;
        self.alternate_scan = header.alternate_scan;
        let mut qscale = header.qscale as i32;
        let mb_count = self.seq.mb_width * self.seq.mb_height;
        let mut mb_x = 0usize;
        let mut mb_y = 0usize;
        self.resync_mb_x = 0;
        self.resync_mb_y = 0;
        self.first_slice_line = true;
        while mb_y < self.seq.mb_height {
            if !(mb_x == 0 && mb_y == 0) && self.seq.resync_marker {
                if let Some((q, x, y, packet_mb, saved)) = self.try_resync(br, header, mb_count)? {
                    // The tail of a B slice can look like a resync marker when
                    // the remaining macroblocks were skipped in the future
                    // reference. The reference decoder keeps decoding in that
                    // case; otherwise it starts the new video packet.
                    let current = mb_x + mb_y * self.seq.mb_width;
                    let keep = header.pict_type == 3
                        && current < packet_mb
                        && backward.is_some_and(|frame| frame.skip[current]);
                    if keep {
                        br.set_position(saved);
                    } else {
                        qscale = q;
                        self.resync_mb_x = x;
                        self.resync_mb_y = y;
                        self.first_slice_line = true;
                        mb_x = x;
                        mb_y = y;
                        continue;
                    }
                }
            }
            if self.resync_mb_x == mb_x && self.resync_mb_y + 1 == mb_y {
                self.first_slice_line = false;
            }
            if let Err(error) =
                self.decode_mb(header, br, mb_x, mb_y, &mut qscale, forward, backward)
            {
                return Err(Error::Invalid(format!(
                    "{error} at mb {mb_x},{mb_y} bit {} q {}",
                    br.position(),
                    qscale
                )));
            }
            if !self.frame.intra[self.frame.mb_index(mb_x, mb_y)] {
                self.clean_intra_entries(mb_x, mb_y);
            }
            mb_x += 1;
            if mb_x == self.seq.mb_width {
                mb_x = 0;
                mb_y += 1;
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
        let mut mcsel = false;
        let mut interlaced_dct = false;
        let mut field_motion = false;
        let mut field_select = [false; 2];
        let mut bwd_field_select = [false; 2];
        let mut fwd = [[0i16; 2]; 4];
        let mut bwd = [[0i16; 2]; 4];
        let mut has_fwd = false;
        let mut has_bwd = false;
        let mut blocks = [[0i16; 64]; 6];
        let mut last = [-1i32; 6];

        match header.pict_type {
            1 => {
                let mut cbpc = 0;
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
                if !self.seq.progressive {
                    interlaced_dct = br.bit() != 0;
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
            2 | 4 => {
                has_fwd = true;
                let gmc = header.pict_type == 4 && self.seq.vol_sprite_usage == 2;
                let mut cbpc = 0;
                loop {
                    if br.bit() != 0 {
                        skip = true;
                        break;
                    }
                    cbpc = vlc::INTER_MCBPC
                        .decode(br)
                        .ok_or_else(|| Error::Invalid("bad P MCBPC".into()))?;
                    if cbpc != 20 {
                        break;
                    }
                }
                if !skip {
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
                        if !self.seq.progressive {
                            interlaced_dct = br.bit() != 0;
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
                        if !self.seq.progressive && cbp != 0 {
                            interlaced_dct = br.bit() != 0;
                        }
                        self.qscale = *qscale;
                        if gmc && cbpc & 16 == 0 {
                            mcsel = br.bit() != 0;
                        }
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
                        } else if !self.seq.progressive && br.bit() != 0 {
                            field_motion = true;
                            field_select[0] = br.bit() != 0;
                            field_select[1] = br.bit() != 0;
                            let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, 0);
                            for i in 0..2 {
                                let mx = decode_motion(br, pred_x, header.f_code)?;
                                let my = decode_motion(br, pred_y / 2, header.f_code)?;
                                fwd[i] = [mx, my];
                            }
                        } else if mcsel {
                            let mx = sprite_amv(
                                header.sprite.as_ref().expect("GMC sprite"),
                                header.f_code,
                                mb_x,
                                mb_y,
                                0,
                                self.seq.quarter_sample,
                            );
                            let my = sprite_amv(
                                header.sprite.as_ref().expect("GMC sprite"),
                                header.f_code,
                                mb_x,
                                mb_y,
                                1,
                                self.seq.quarter_sample,
                            );
                            fwd[0] = [mx, my];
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
                    self.last_mv = [[[0; 2]; 2]; 2];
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
                        if !self.seq.progressive {
                            if cbp != 0 {
                                interlaced_dct = br.bit() != 0;
                            }
                            if mb_type != 0 && br.bit() != 0 {
                                field_motion = true;
                                if mb_type == 1 || mb_type == 3 {
                                    field_select[0] = br.bit() != 0;
                                    field_select[1] = br.bit() != 0;
                                }
                                if mb_type == 1 || mb_type == 2 {
                                    bwd_field_select[0] = br.bit() != 0;
                                    bwd_field_select[1] = br.bit() != 0;
                                }
                            }
                        }
                        if mb_type == 0 {
                            direct = true;
                        }
                    }
                    self.qscale = *qscale;
                    if direct {
                        let (mx, my) = if modb1 {
                            (0, 0)
                        } else {
                            (decode_motion(br, 0, 1)?, decode_motion(br, 0, 1)?)
                        };
                        if next.field_motion[mb_index] {
                            field_motion = true;
                            for i in 0..2 {
                                let select = next.field_select[mb_index][i];
                                field_select[i] = select;
                                bwd_field_select[i] = i != 0;
                                let (pp, pb) = if header.top_field_first {
                                    (
                                        header.pp_field_time - i64::from(select) + i as i64,
                                        header.pb_field_time - i64::from(select) + i as i64,
                                    )
                                } else {
                                    (
                                        header.pp_field_time + i64::from(select) - i as i64,
                                        header.pb_field_time + i64::from(select) - i as i64,
                                    )
                                };
                                if pp == 0 {
                                    fwd[i] = [mx, my];
                                    bwd[i] = [0, 0];
                                    continue;
                                }
                                let p = next.field_mv[mb_index][i];
                                let fx = i64::from(p[0]) * pb / pp + i64::from(mx);
                                let fy = i64::from(p[1]) * pb / pp + i64::from(my);
                                fwd[i] = [fx as i16, fy as i16];
                                let bx = if mx != 0 {
                                    fx - i64::from(p[0])
                                } else {
                                    i64::from(p[0]) * (pb - pp) / pp
                                };
                                let by = if my != 0 {
                                    fy - i64::from(p[1])
                                } else {
                                    i64::from(p[1]) * (pb - pp) / pp
                                };
                                bwd[i] = [bx as i16, by as i16];
                            }
                        } else {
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
                            if self.seq.quarter_sample {
                                is_8x8 = true;
                            }
                        }
                        has_fwd = true;
                        has_bwd = true;
                    } else if field_motion {
                        if mb_type == 1 || mb_type == 3 {
                            for i in 0..2 {
                                let mx = decode_motion(br, self.last_mv[0][i][0], header.f_code)?;
                                let my =
                                    decode_motion(br, self.last_mv[0][i][1] / 2, header.f_code)?;
                                fwd[i] = [mx, my];
                                self.last_mv[0][i] = [mx, my * 2];
                            }
                            has_fwd = true;
                        }
                        if mb_type == 1 || mb_type == 2 {
                            for i in 0..2 {
                                let mx = decode_motion(br, self.last_mv[1][i][0], header.b_code)?;
                                let my =
                                    decode_motion(br, self.last_mv[1][i][1] / 2, header.b_code)?;
                                bwd[i] = [mx, my];
                                self.last_mv[1][i] = [mx, my * 2];
                            }
                            has_bwd = true;
                        }
                    } else {
                        if mb_type == 1 || mb_type == 3 {
                            let mx = decode_motion(br, self.last_mv[0][0][0], header.f_code)?;
                            let my = decode_motion(br, self.last_mv[0][0][1], header.f_code)?;
                            fwd[0] = [mx, my];
                            self.last_mv[0][0] = [mx, my];
                            self.last_mv[0][1] = [mx, my];
                            has_fwd = true;
                        }
                        if mb_type == 1 || mb_type == 2 {
                            let mx = decode_motion(br, self.last_mv[1][0][0], header.b_code)?;
                            let my = decode_motion(br, self.last_mv[1][0][1], header.b_code)?;
                            bwd[0] = [mx, my];
                            self.last_mv[1][0] = [mx, my];
                            self.last_mv[1][1] = [mx, my];
                            has_bwd = true;
                        }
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
            _ => return Err(Error::Unsupported("MPEG-4 sprite VOP".into())),
        }

        if skip && header.pict_type == 4 && self.seq.vol_sprite_usage == 2 {
            mcsel = true;
            let mx = sprite_amv(
                header.sprite.as_ref().expect("GMC sprite"),
                header.f_code,
                mb_x,
                mb_y,
                0,
                self.seq.quarter_sample,
            );
            let my = sprite_amv(
                header.sprite.as_ref().expect("GMC sprite"),
                header.f_code,
                mb_x,
                mb_y,
                1,
                self.seq.quarter_sample,
            );
            fwd[0] = [mx, my];
            skip = false;
        }
        let render = MbRender {
            skip,
            intra,
            is_8x8,
            mcsel,
            interlaced_dct,
            field_motion,
            field_select,
            bwd_field_select,
            fwd,
            bwd,
            has_fwd,
            has_bwd,
            cbp,
            qscale: *qscale,
        };
        self.render_mb(
            header, mb_x, mb_y, &render, &blocks, &last, forward, backward,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mb(
        &mut self,
        header: &VopHeader,
        mb_x: usize,
        mb_y: usize,
        render: &MbRender,
        blocks: &[[i16; 64]; 6],
        last: &[i32; 6],
        forward: Option<&Frame>,
        backward: Option<&Frame>,
    ) -> Result<()> {
        let MbRender {
            skip,
            intra,
            is_8x8,
            mcsel,
            interlaced_dct,
            field_motion,
            field_select,
            bwd_field_select,
            fwd,
            bwd,
            has_fwd,
            has_bwd,
            cbp,
            qscale,
        } = *render;
        let mb_index = self.frame.mb_index(mb_x, mb_y);
        self.qscale = qscale;
        self.frame.skip[mb_index] = skip;
        self.frame.intra[mb_index] = intra;
        self.frame.is_8x8[mb_index] = is_8x8;
        self.frame.gmc[mb_index] = mcsel;
        self.frame.interlaced_dct[mb_index] = interlaced_dct;
        self.frame.field_motion[mb_index] = field_motion;
        self.frame.field_select[mb_index] = field_select;
        self.frame.field_mv[mb_index] = [fwd[0], fwd[1]];
        self.frame.qscale[mb_index] = qscale as u8;
        // For field motion the reference decoder stores the average of the
        // two field vectors as the frame motion vector used for prediction.
        let field_average = {
            let sum_x = i32::from(fwd[0][0]) + i32::from(fwd[1][0]);
            let sum_y = i32::from(fwd[0][1]) + i32::from(fwd[1][1]);
            [((sum_x >> 1) | (sum_x & 1)) as i16, sum_y as i16]
        };
        for i in 0..4 {
            let bx = mb_x * 2 + (i & 1);
            let by = mb_y * 2 + (i >> 1);
            let value = if intra || (skip && header.pict_type != 2) {
                [0, 0]
            } else if field_motion && header.pict_type != 3 {
                field_average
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
                if field_motion {
                    self.motion_field(
                        reference,
                        mb_x,
                        mb_y,
                        &[fwd[0], fwd[1]],
                        field_select,
                        false,
                        header.no_rounding,
                    );
                } else {
                    self.motion(
                        reference,
                        mb_x,
                        mb_y,
                        &fwd,
                        is_8x8,
                        false,
                        header.no_rounding,
                        header.sprite.as_ref(),
                        mcsel,
                    );
                }
            }
            if has_bwd {
                let reference =
                    backward.ok_or_else(|| Error::Invalid("missing backward reference".into()))?;
                if field_motion {
                    self.motion_field(
                        reference,
                        mb_x,
                        mb_y,
                        &[bwd[0], bwd[1]],
                        bwd_field_select,
                        has_fwd,
                        false,
                    );
                } else {
                    self.motion(
                        reference, mb_x, mb_y, &bwd, is_8x8, has_fwd, false, None, false,
                    );
                }
            }
        }
        self.reconstruct(blocks, last, cbp, intra, mb_x, mb_y);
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
            last[n] = self.decode_block(
                br,
                &mut blocks[n],
                n,
                coded,
                intra,
                use_dc,
                ac_pred,
                qscale,
                None,
            )?;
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
        partitioned_dir: Option<i32>,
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
            if let Some(dir) = partitioned_dir {
                dc_dir = dir;
                if use_dc {
                    let q = qscale.clamp(1, 31) as usize;
                    let scale = if n < 4 {
                        i32::from(tables::Y_DC_SCALE[q])
                    } else {
                        i32::from(tables::C_DC_SCALE[q])
                    };
                    let level = if n < 4 {
                        i32::from(self.dc_y[self.luma_dc_index(n)])
                    } else {
                        let (_, _, mb_x, mb_y) = self.block_pos(n);
                        i32::from(self.dc_c[self.frame.mb_index(mb_x, mb_y)][n - 4])
                    };
                    block[0] = ((level + (scale >> 1)) / scale) as i16;
                    i = 0;
                } else {
                    i = -1;
                    let (p, _) = self.pred_dc(n);
                    pred = p;
                }
            } else if use_dc {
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
            } else if self.alternate_scan {
                &tables::ALTERNATE_VERTICAL
            } else {
                &tables::ZIGZAG
            };
        } else {
            i = -1;
            if !coded {
                return Ok(-1);
            }
            scan = if self.alternate_scan {
                &tables::ALTERNATE_VERTICAL
            } else {
                &tables::ZIGZAG
            };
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
            b = self.dc_c_at(mb_x as isize - 1, mb_y as isize - 1, plane);
            c = self.dc_c_at(mb_x as isize, mb_y as isize - 1, plane);
        }
        if self.first_slice_line && n != 3 {
            if n != 2 {
                b = 1024;
                c = 1024;
            }
            if n != 1 && mb_x == self.resync_mb_x {
                b = 1024;
                a = 1024;
            }
        }
        if mb_x == self.resync_mb_x && mb_y == self.resync_mb_y + 1 && matches!(n, 0 | 4 | 5) {
            b = 1024;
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
                    by > self.resync_mb_y * 2
                } else {
                    mb_y > self.resync_mb_y
                };
                let neighbor = if !top_available {
                    None
                } else if n < 4 {
                    Some(self.ac_y[self.frame.mv_index(bx, by - 1)])
                } else {
                    Some(self.ac_c[self.frame.mb_index(mb_x, mb_y - 1)][n - 4])
                };
                let neighbor_q = if n >= 4 {
                    if mb_y <= self.resync_mb_y {
                        q
                    } else {
                        self.frame.qscale[self.frame.mb_index(mb_x, mb_y - 1)] as i32
                    }
                } else if by <= self.resync_mb_y * 2 {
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

    /// MPEG-4 data partitioning: first partition (motion and intra DC).
    fn decode_partition_a(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        qscale0: i32,
    ) -> Result<usize> {
        self.first_slice_line = true;
        let width = self.seq.mb_width;
        let height = self.seq.mb_height;
        let mut qscale = qscale0;
        let mut count = 0usize;
        for mb_y in self.resync_mb_y..height {
            let first_x = if mb_y == self.resync_mb_y {
                self.resync_mb_x
            } else {
                0
            };
            for mb_x in first_x..width {
                if mb_x == self.resync_mb_x && mb_y == self.resync_mb_y + 1 {
                    self.first_slice_line = false;
                }
                let mb_index = self.frame.mb_index(mb_x, mb_y);
                self.current_mb = (mb_x, mb_y);
                if header.pict_type == 1 {
                    if br.peek(19) == DC_MARKER {
                        return Ok(count);
                    }
                    let mut cbpc;
                    loop {
                        cbpc = vlc::INTRA_MCBPC
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad I MCBPC in partition A".into()))?
                            as u32;
                        if cbpc != 8 {
                            break;
                        }
                    }
                    self.frame.intra[mb_index] = true;
                    self.frame.skip[mb_index] = false;
                    self.frame.cbp[mb_index] = (cbpc & 3) as u8;
                    if cbpc & 4 != 0 {
                        qscale = set_qscale(qscale + QUANT_TAB[br.bits(2) as usize]);
                    }
                    self.frame.qscale[mb_index] = qscale as u8;
                    self.qscale = qscale;
                    let mut dir = 0u8;
                    for n in 0..6 {
                        let (_, dc_dir) = self.decode_dc(br, n)?;
                        dir = (dir << 1) | dc_dir as u8;
                    }
                    self.pred_dir[mb_index] = dir;
                    count += 1;
                } else {
                    let mut cbpc = 0u32;
                    let skipped;
                    loop {
                        let bits = br.peek(17);
                        if bits == MOTION_MARKER {
                            return Ok(count);
                        }
                        br.skip(1);
                        if bits & 0x10000 != 0 {
                            skipped = true;
                            break;
                        }
                        let value = vlc::INTER_MCBPC
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad P MCBPC in partition A".into()))?
                            as u32;
                        if value != 20 {
                            cbpc = value;
                            skipped = false;
                            break;
                        }
                    }
                    self.frame.cbp[mb_index] = (cbpc & 11) as u8;
                    let intra = cbpc & 4 != 0;
                    self.frame.skip[mb_index] = skipped;
                    self.frame.intra[mb_index] = intra && !skipped;
                    if skipped {
                        self.frame.is_8x8[mb_index] = false;
                        for i in 0..4 {
                            let bx = mb_x * 2 + (i & 1);
                            let by = mb_y * 2 + (i >> 1);
                            let index = self.frame.mv_index(bx, by);
                            self.frame.mv[index] = [0, 0];
                        }
                        self.clean_intra_entries(mb_x, mb_y);
                    } else if intra {
                        self.frame.is_8x8[mb_index] = false;
                        for i in 0..4 {
                            let bx = mb_x * 2 + (i & 1);
                            let by = mb_y * 2 + (i >> 1);
                            let index = self.frame.mv_index(bx, by);
                            self.frame.mv[index] = [0, 0];
                        }
                    } else {
                        self.clean_intra_entries(mb_x, mb_y);
                        if cbpc & 16 == 0 {
                            self.frame.is_8x8[mb_index] = false;
                            let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, 0);
                            let mx = decode_motion(br, pred_x, header.f_code)?;
                            let my = decode_motion(br, pred_y, header.f_code)?;
                            for i in 0..4 {
                                let bx = mb_x * 2 + (i & 1);
                                let by = mb_y * 2 + (i >> 1);
                                let index = self.frame.mv_index(bx, by);
                                self.frame.mv[index] = [mx, my];
                            }
                        } else {
                            self.frame.is_8x8[mb_index] = true;
                            for i in 0..4 {
                                let (pred_x, pred_y) = self.pred_motion(mb_x, mb_y, i);
                                let mx = decode_motion(br, pred_x, header.f_code)?;
                                let my = decode_motion(br, pred_y, header.f_code)?;
                                let bx = mb_x * 2 + (i & 1);
                                let by = mb_y * 2 + (i >> 1);
                                let index = self.frame.mv_index(bx, by);
                                self.frame.mv[index] = [mx, my];
                            }
                        }
                    }
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// MPEG-4 data partitioning: second partition (cbp, qscale and DC).
    fn decode_partition_b(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        mb_count: usize,
        qscale0: i32,
    ) -> Result<()> {
        self.first_slice_line = true;
        let width = self.seq.mb_width;
        let mut qscale = qscale0;
        let start = self.resync_mb_y * width + self.resync_mb_x;
        for current in start..start + mb_count {
            let mb_x = current % width;
            let mb_y = current / width;
            {
                if mb_x == self.resync_mb_x && mb_y == self.resync_mb_y + 1 {
                    self.first_slice_line = false;
                }
                let mb_index = self.frame.mb_index(mb_x, mb_y);
                self.current_mb = (mb_x, mb_y);
                if header.pict_type == 1 {
                    let ac_pred = br.bit() != 0;
                    let cbpy = vlc::CBPY
                        .decode(br)
                        .ok_or_else(|| Error::Invalid("bad CBPY in partition B".into()))?
                        as u8;
                    self.frame.cbp[mb_index] |= cbpy << 2;
                    self.frame.ac_pred[mb_index] = ac_pred;
                } else {
                    let cbp = u32::from(self.frame.cbp[mb_index]);
                    if self.frame.intra[mb_index] {
                        let ac_pred = br.bit() != 0;
                        let cbpy = vlc::CBPY
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad I CBPY in partition B".into()))?
                            as u8;
                        if cbp & 8 != 0 {
                            qscale = set_qscale(qscale + QUANT_TAB[br.bits(2) as usize]);
                        }
                        self.qscale = qscale;
                        self.frame.qscale[mb_index] = qscale as u8;
                        let mut dir = 0u8;
                        for n in 0..6 {
                            let (_, dc_dir) = self.decode_dc(br, n)?;
                            dir = (dir << 1) | dc_dir as u8;
                        }
                        self.pred_dir[mb_index] = dir;
                        self.frame.cbp[mb_index] = ((cbp & 3) | (u32::from(cbpy) << 2)) as u8;
                        self.frame.ac_pred[mb_index] = ac_pred;
                    } else if self.frame.skip[mb_index] {
                        self.frame.qscale[mb_index] = qscale as u8;
                        self.frame.cbp[mb_index] = 0;
                    } else {
                        let cbpy = vlc::CBPY
                            .decode(br)
                            .ok_or_else(|| Error::Invalid("bad P CBPY in partition B".into()))?
                            as u8;
                        if cbp & 8 != 0 {
                            qscale = set_qscale(qscale + QUANT_TAB[br.bits(2) as usize]);
                        }
                        self.qscale = qscale;
                        self.frame.qscale[mb_index] = qscale as u8;
                        self.frame.cbp[mb_index] =
                            ((cbp & 3) | (u32::from(cbpy ^ 0x0f) << 2)) as u8;
                    }
                }
            }
        }
        Ok(())
    }

    /// MPEG-4 data partitioning: third partition (texture and reconstruction).
    fn decode_partition_c(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        mb_count: usize,
        forward: Option<&Frame>,
    ) -> Result<()> {
        let width = self.seq.mb_width;
        let start = self.resync_mb_y * width + self.resync_mb_x;
        for current in start..start + mb_count {
            let mb_x = current % width;
            let mb_y = current / width;
            let mb_index = self.frame.mb_index(mb_x, mb_y);
            self.current_mb = (mb_x, mb_y);
            let qscale = i32::from(self.frame.qscale[mb_index]);
            self.qscale = qscale;
            let intra = self.frame.intra[mb_index];
            let skip = self.frame.skip[mb_index];
            let is_8x8 = self.frame.is_8x8[mb_index];
            let ac_pred = self.frame.ac_pred[mb_index];
            let cbp = u32::from(self.frame.cbp[mb_index]);
            self.ac_pred_active = ac_pred;
            let mut blocks = [[0i16; 64]; 6];
            let mut last = [-1i32; 6];
            if !skip {
                let use_dc = qscale < i32::from(self.threshold);
                let dirs = self.pred_dir[mb_index];
                let mut coded = cbp;
                for n in 0..6 {
                    let dir = if intra {
                        Some((i32::from(dirs) << n) & 32)
                    } else {
                        None
                    };
                    last[n] = self.decode_block(
                        br,
                        &mut blocks[n],
                        n,
                        coded & 32 != 0,
                        intra,
                        use_dc,
                        intra && ac_pred,
                        qscale,
                        dir,
                    )?;
                    coded <<= 1;
                }
            }
            let mut fwd = [[0i16; 2]; 4];
            let mut has_fwd = false;
            if !intra {
                has_fwd = true;
                if !skip {
                    if is_8x8 {
                        for i in 0..4 {
                            let bx = mb_x * 2 + (i & 1);
                            let by = mb_y * 2 + (i >> 1);
                            fwd[i] = self.frame.mv[self.frame.mv_index(bx, by)];
                        }
                    } else {
                        let value = self.frame.mv[self.frame.mv_index(mb_x * 2, mb_y * 2)];
                        fwd = [value; 4];
                    }
                }
            }
            let render = MbRender {
                skip,
                intra,
                is_8x8,
                mcsel: false,
                interlaced_dct: false,
                field_motion: false,
                field_select: [false; 2],
                bwd_field_select: [false; 2],
                fwd,
                bwd: [[0; 2]; 4],
                has_fwd,
                has_bwd: false,
                cbp,
                qscale,
            };
            self.render_mb(header, mb_x, mb_y, &render, &blocks, &last, forward, None)?;
        }
        Ok(())
    }

    pub fn decode_partitioned(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
        forward: Option<&Frame>,
    ) -> Result<()> {
        self.threshold = header.intra_dc_threshold;
        self.alternate_scan = header.alternate_scan;
        let width = self.seq.mb_width;
        let height = self.seq.mb_height;
        let mb_count = width * height;
        let mut qscale = i32::from(header.qscale);
        let mut mb_x = 0usize;
        let mut mb_y = 0usize;
        loop {
            self.resync_mb_x = mb_x;
            self.resync_mb_y = mb_y;
            let packet = self.decode_partition_a(header, br, qscale)?;
            if packet == 0 {
                return Err(Error::Invalid("empty partitioned video packet".into()));
            }
            if header.pict_type == 1 {
                while br.peek(9) == 1 {
                    br.skip(9);
                }
                if br.bits(19) != DC_MARKER {
                    return Err(Error::Invalid("missing DC marker".into()));
                }
            } else {
                while br.peek(10) == 1 {
                    br.skip(10);
                }
                if br.bits(17) != MOTION_MARKER {
                    return Err(Error::Invalid("missing motion marker".into()));
                }
            }
            self.decode_partition_b(header, br, packet, qscale)?;
            self.decode_partition_c(header, br, packet, forward)?;
            let next = mb_y * width + mb_x + packet;
            if next >= mb_count {
                break;
            }
            // A new video packet starts with a resync marker: one stop bit,
            // byte alignment and a sixteen-bit zero prefix.
            br.skip(1);
            br.align();
            if br.peek(16) != 0 {
                return Err(Error::Invalid("missing video packet resync".into()));
            }
            let (x, y, q) = self.parse_video_packet_header(header, br)?;
            if y * width + x != next {
                return Err(Error::Invalid("video packet starts at wrong MB".into()));
            }
            mb_x = x;
            mb_y = y;
            if q != 0 {
                qscale = q;
            }
        }
        Ok(())
    }

    fn parse_video_packet_header(
        &mut self,
        header: &VopHeader,
        br: &mut Bits<'_>,
    ) -> Result<(usize, usize, i32)> {
        let mb_count = self.seq.mb_width * self.seq.mb_height;
        let mb_bits = (usize::BITS - (mb_count - 1).leading_zeros()).max(1);
        let prefix = match header.pict_type {
            1 => 16,
            2 | 4 => u32::from(header.f_code) + 15,
            _ => u32::from(header.f_code.max(header.b_code).max(2)) + 15,
        };
        let mut zeros = 0u32;
        let mut found = false;
        for _ in 0..32 {
            if br.bit() != 0 {
                found = true;
                break;
            }
            zeros += 1;
        }
        if !found || zeros != prefix {
            return Err(Error::Invalid("bad video packet marker".into()));
        }
        let mb_num = br.bits(mb_bits) as usize;
        if mb_num == 0 || mb_num >= mb_count {
            return Err(Error::Invalid("bad video packet MB number".into()));
        }
        let qscale = br.bits(self.seq.quant_precision) as i32;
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
            br.bits(2);
            br.bits(3);
            if header.pict_type != 1 {
                br.bits(3);
            }
            if header.pict_type == 3 {
                br.bits(3);
            }
        }
        if self.seq.new_pred {
            self.decode_new_pred(br)?;
        }
        Ok((
            mb_num % self.seq.mb_width,
            mb_num / self.seq.mb_width,
            qscale,
        ))
    }

    fn decode_new_pred(&mut self, br: &mut Bits<'_>) -> Result<()> {
        let width = self.seq.mb_width;
        for _ in 0..self.seq.mb_height {
            for _ in 0..width {
                if br.bit() == 0 {
                    continue;
                }
                br.skip(1);
                let mut marker = 0;
                while br.bit() != 0 {
                    marker += 1;
                    if marker > 32 {
                        return Err(Error::Invalid("bad new_pred marker".into()));
                    }
                }
            }
        }
        Ok(())
    }

    fn try_resync(
        &mut self,
        br: &mut Bits<'_>,
        header: &VopHeader,
        mb_count: usize,
    ) -> Result<Option<ResyncPoint>> {
        let prefix = match header.pict_type {
            1 => 16,
            2 => u32::from(header.f_code) + 15,
            _ => u32::from(header.f_code.max(header.b_code).max(2)) + 15,
        };
        let saved = br.position();
        let mut marker_at = None;
        // The resync prefix is a stop bit followed by 1-bits up to the
        // byte boundary; the number of high bits left depends on the
        // bit position where the previous macroblock ended.
        const RESYNC_PREFIX: [u32; 8] = [
            0x7F00, 0x7E00, 0x7C00, 0x7800, 0x7000, 0x6000, 0x4000, 0x0000,
        ];
        if br.peek(16) == RESYNC_PREFIX[saved & 7] {
            // Slice end: one stop bit followed by ones up to the byte boundary.
            br.skip(1);
            br.align();
            if br.peek(16) == 0 {
                marker_at = Some(br.position());
            }
        }
        let aligned = br.position() & 7 == 0;
        if marker_at.is_none() && aligned && br.peek(17) == 1 {
            marker_at = Some(br.position());
        }
        let Some(_marker) = marker_at else {
            br.set_position(saved);
            return Ok(None);
        };
        let mut zeros = 0u32;
        let mut found = false;
        for _ in 0..32 {
            if br.bit() != 0 {
                found = true;
                break;
            }
            zeros += 1;
        }
        if !found || zeros < prefix {
            br.set_position(saved);
            return Ok(None);
        }
        let mb_bits = (usize::BITS - (mb_count.saturating_sub(1)).leading_zeros()).max(1);
        let mb_num = br.bits(mb_bits) as usize;
        if mb_num == 0 || mb_num >= mb_count {
            br.set_position(saved);
            return Ok(None);
        }
        let mut qscale = br.bits(self.seq.quant_precision) as i32;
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
            br.bits(2);
            br.bits(3);
            if header.pict_type != 1 {
                br.bits(3);
            }
            if header.pict_type == 3 {
                br.bits(3);
            }
        }
        if qscale == 0 {
            qscale = header.qscale as i32;
        }
        self.ac_y.fill([0; 16]);
        self.ac_c.fill([[0; 16]; 2]);
        self.last_mv = [[[0; 2]; 2]; 2];
        Ok(Some((
            qscale,
            mb_num % self.seq.mb_width,
            mb_num / self.seq.mb_width,
            mb_num,
            saved,
        )))
    }

    fn clean_intra_entries(&mut self, mb_x: usize, mb_y: usize) {
        let mb_index = self.frame.mb_index(mb_x, mb_y);
        self.dc_c[mb_index] = [1024; 2];
        self.ac_c[mb_index] = [[0; 16]; 2];
        for n in 0..4 {
            let bx = mb_x * 2 + (n & 1);
            let by = mb_y * 2 + (n >> 1);
            let dc_index = self.luma_dc_index(n);
            self.dc_y[dc_index] = 1024;
            if n != 0 {
                let index = self.frame.mv_index(bx, by);
                self.ac_y[index] = [0; 16];
            }
        }
    }

    fn pred_motion(&mut self, mb_x: usize, mb_y: usize, block: usize) -> (i16, i16) {
        let bx = mb_x * 2 + (block & 1);
        let by = mb_y * 2 + (block >> 1);
        let a = self.frame.mv_at(bx as isize - 1, by as isize);
        if self.first_slice_line && block < 3 {
            if block == 0 {
                if mb_x == self.resync_mb_x {
                    return (0, 0);
                }
                if self.h263 {
                    return (a[0], a[1]);
                }
                if mb_x + 1 == self.resync_mb_x {
                    let c = self.frame.mv_at(bx as isize + 2, by as isize - 1);
                    if mb_x == 0 {
                        return (c[0], c[1]);
                    }
                    return (mid_pred(a[0], 0, c[0]), mid_pred(a[1], 0, c[1]));
                }
                return (a[0], a[1]);
            }
            if block == 1 {
                if self.h263 {
                    return (a[0], a[1]);
                }
                if mb_x + 1 == self.resync_mb_x {
                    let c = self.frame.mv_at(bx as isize + 1, by as isize - 1);
                    return (mid_pred(a[0], 0, c[0]), mid_pred(a[1], 0, c[1]));
                }
                return (a[0], a[1]);
            }
            let b = self.frame.mv_at(bx as isize, by as isize - 1);
            let c = self.frame.mv_at(bx as isize + 1, by as isize - 1);
            let a = if mb_x == self.resync_mb_x {
                if bx > 0 {
                    let index = self.frame.mv_index(bx - 1, by);
                    self.frame.mv[index] = [0, 0];
                }
                [0, 0]
            } else {
                a
            };
            return (mid_pred(a[0], b[0], c[0]), mid_pred(a[1], b[1], c[1]));
        }
        let b = self.frame.mv_at(bx as isize, by as isize - 1);
        let c = self
            .frame
            .mv_at(bx as isize + off_c(block), by as isize - 1);
        (mid_pred(a[0], b[0], c[0]), mid_pred(a[1], b[1], c[1]))
    }

    #[allow(clippy::too_many_arguments)]
    fn motion_field(
        &mut self,
        reference: &Frame,
        mb_x: usize,
        mb_y: usize,
        mvs: &[[i16; 2]; 2],
        selects: [bool; 2],
        average: bool,
        no_rounding: bool,
    ) {
        let h_edge = self.seq.mb_width * 16;
        let cwidth = self.seq.mb_width * 8;
        let yfield = self.seq.mb_height * 8;
        let cfield = self.seq.mb_height * 4;
        let ystride = self.frame.stride();
        let cstride = self.frame.cstride();
        let yref = reference.stride();
        let cref = reference.cstride();
        for field in 0..2 {
            let mx = i32::from(mvs[field][0]);
            let my = i32::from(mvs[field][1]);
            if self.seq.quarter_sample {
                let mut cx = mx / 2;
                let mut cy = my >> 1;
                cx = (cx >> 1) | (cx & 1);
                cy = (cy >> 1) | (cy & 1);
                let uvdxy = (cx & 1) as usize | (((cy & 1) as usize) << 1);
                cx >>= 1;
                cy >>= 1;
                let src_x = mb_x as i32 * 16 + (mx >> 2);
                let src_y = mb_y as i32 * 8 + (my >> 2);
                let uvsrc_x = mb_x as i32 * 8 + cx;
                let uvsrc_y = mb_y as i32 * 4 + cy;
                let off = (mb_y * 16 + field) * ystride + mb_x * 16;
                let src = &reference.y[usize::from(selects[field]) * yref..];
                for half in 0..2 {
                    qpel_block(
                        &mut self.frame.y[off + half * 8..],
                        ystride * 2,
                        src,
                        yref * 2,
                        src_x + (half * 8) as i32,
                        src_y,
                        (mx & 3) as usize,
                        (my & 3) as usize,
                        8,
                        8,
                        average,
                        no_rounding,
                        h_edge,
                        yfield,
                    );
                }
                let off = mb_y * 8 * cstride + field * cstride + mb_x * 8;
                for plane in 0..2 {
                    let (dst, src) = if plane == 0 {
                        (&mut self.frame.u[off..], &reference.u)
                    } else {
                        (&mut self.frame.v[off..], &reference.v)
                    };
                    hpel_block_field(
                        dst,
                        cstride * 2,
                        src,
                        cref,
                        uvsrc_x,
                        uvsrc_y,
                        usize::from(selects[field]),
                        uvdxy,
                        8,
                        4,
                        cwidth,
                        cfield,
                        average,
                        no_rounding,
                    );
                }
            } else {
                let dxy = (((my & 1) << 1) | (mx & 1)) as usize;
                let src_x = mb_x as i32 * 16 + (mx >> 1);
                let src_y = mb_y as i32 * 8 + (my >> 1);
                let uvdxy = dxy | ((my & 2) as usize) | (((mx & 2) >> 1) as usize);
                let uvsrc_x = src_x >> 1;
                let uvsrc_y = src_y >> 1;
                let off = (mb_y * 16 + field) * ystride + mb_x * 16;
                hpel_block_field(
                    &mut self.frame.y[off..],
                    ystride * 2,
                    &reference.y,
                    yref,
                    src_x,
                    src_y,
                    usize::from(selects[field]),
                    dxy,
                    16,
                    8,
                    h_edge,
                    yfield,
                    average,
                    no_rounding,
                );
                let off = mb_y * 8 * cstride + field * cstride + mb_x * 8;
                for plane in 0..2 {
                    let (dst, src) = if plane == 0 {
                        (&mut self.frame.u[off..], &reference.u)
                    } else {
                        (&mut self.frame.v[off..], &reference.v)
                    };
                    hpel_block_field(
                        dst,
                        cstride * 2,
                        src,
                        cref,
                        uvsrc_x,
                        uvsrc_y,
                        usize::from(selects[field]),
                        uvdxy,
                        8,
                        4,
                        cwidth,
                        cfield,
                        average,
                        no_rounding,
                    );
                }
            }
        }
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
                let (off, line) = block_offset_interlaced(
                    &self.frame,
                    mb_x,
                    mb_y,
                    n,
                    self.frame.interlaced_dct[self.frame.mb_index(mb_x, mb_y)],
                );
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
                let (off, line) = block_offset_interlaced(
                    &self.frame,
                    mb_x,
                    mb_y,
                    n,
                    self.frame.interlaced_dct[self.frame.mb_index(mb_x, mb_y)],
                );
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
        let mut sum = -1i32;
        for i in 0..64 {
            let level = i32::from(block[i]);
            if level != 0 {
                let matrix = i32::from(self.seq.inter_matrix[i]);
                let value = if level < 0 {
                    -(((((-level) << 1) + 1) * q2 * matrix) >> 5)
                } else {
                    (((level << 1) + 1) * q2 * matrix) >> 5
                };
                block[i] = value as i16;
                sum += i32::from(block[i]);
            }
        }
        let value = block[63] as i32 ^ (sum & 1);
        block[63] = value as i16;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn motion(
        &mut self,
        reference: &Frame,
        mb_x: usize,
        mb_y: usize,
        mvs: &[[i16; 2]; 4],
        is_8x8: bool,
        average: bool,
        no_rounding: bool,
        sprite: Option<&crate::Sprite>,
        mcsel: bool,
    ) {
        if mcsel {
            self.motion_gmc(
                reference,
                mb_x,
                mb_y,
                sprite.expect("GMC sprite"),
                average,
                no_rounding,
            );
            return;
        }
        if self.seq.quarter_sample {
            self.motion_qpel(reference, mb_x, mb_y, mvs, is_8x8, average, no_rounding);
            return;
        }
        let width = self.seq.width as i32;
        let height = self.seq.height as i32;
        let h_edge = self.seq.mb_width * 16;
        let v_edge = self.seq.mb_height * 16;
        let ystride = self.frame.stride();
        let yref = reference.stride();
        let cstride = self.frame.cstride();
        let cref = reference.cstride();
        if is_8x8 {
            for i in 0..4 {
                let mx = i32::from(mvs[i][0]);
                let my = i32::from(mvs[i][1]);
                let mut src_x = (mb_x * 16 + (i & 1) * 8) as i32 + (mx >> 1);
                let mut src_y = (mb_y * 16 + (i >> 1) * 8) as i32 + (my >> 1);
                let mut dxy = 0usize;
                src_x = src_x.clamp(-16, width);
                if src_x != width {
                    dxy |= (mx & 1) as usize;
                }
                src_y = src_y.clamp(-16, height);
                if src_y != height {
                    dxy |= ((my & 1) as usize) << 1;
                }
                let off = (mb_y * 16 + (i >> 1) * 8) * ystride + mb_x * 16 + (i & 1) * 8;
                hpel_block(
                    &mut self.frame.y[off..],
                    ystride,
                    &reference.y,
                    yref,
                    src_x,
                    src_y,
                    dxy,
                    8,
                    8,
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
            let mut dxy = (((my & 1) << 1) | (mx & 1)) as usize;
            let mut src_x = (mb_x * 8) as i32 + (mx >> 1);
            let mut src_y = (mb_y * 8) as i32 + (my >> 1);
            src_x = src_x.clamp(-8, width >> 1);
            if src_x == width >> 1 {
                dxy &= !1;
            }
            src_y = src_y.clamp(-8, height >> 1);
            if src_y == height >> 1 {
                dxy &= !2;
            }
            for plane in 0..2 {
                let off = mb_y * 8 * cstride + mb_x * 8;
                if plane == 0 {
                    hpel_block(
                        &mut self.frame.u[off..],
                        cstride,
                        &reference.u,
                        cref,
                        src_x,
                        src_y,
                        dxy,
                        8,
                        8,
                        h_edge / 2,
                        v_edge / 2,
                        average,
                        no_rounding,
                    );
                } else {
                    hpel_block(
                        &mut self.frame.v[off..],
                        cstride,
                        &reference.v,
                        cref,
                        src_x,
                        src_y,
                        dxy,
                        8,
                        8,
                        h_edge / 2,
                        v_edge / 2,
                        average,
                        no_rounding,
                    );
                }
            }
        } else {
            // The 16x16 path does not clip the source position to the picture:
            // FFmpeg hands the raw position to the edge emulator, which clamps it.
            let mx = i32::from(mvs[0][0]);
            let my = i32::from(mvs[0][1]);
            let src_x = (mb_x * 16) as i32 + (mx >> 1);
            let src_y = (mb_y * 16) as i32 + (my >> 1);
            let dxy = (((my & 1) as usize) << 1) | (mx & 1) as usize;
            let off = mb_y * 16 * ystride + mb_x * 16;
            hpel_block(
                &mut self.frame.y[off..],
                ystride,
                &reference.y,
                yref,
                src_x,
                src_y,
                dxy,
                16,
                16,
                h_edge,
                v_edge,
                average,
                no_rounding,
            );
            let uvdxy = dxy | ((my & 2) as usize) | (((mx & 2) >> 1) as usize);
            let uvsrc_x = ((mb_x * 16) as i32 + (mx >> 1)) >> 1;
            let uvsrc_y = ((mb_y * 16) as i32 + (my >> 1)) >> 1;
            for plane in 0..2 {
                let off = mb_y * 8 * cstride + mb_x * 8;
                if plane == 0 {
                    hpel_block(
                        &mut self.frame.u[off..],
                        cstride,
                        &reference.u,
                        cref,
                        uvsrc_x,
                        uvsrc_y,
                        uvdxy,
                        8,
                        8,
                        h_edge / 2,
                        v_edge / 2,
                        average,
                        no_rounding,
                    );
                } else {
                    hpel_block(
                        &mut self.frame.v[off..],
                        cstride,
                        &reference.v,
                        cref,
                        uvsrc_x,
                        uvsrc_y,
                        uvdxy,
                        8,
                        8,
                        h_edge / 2,
                        v_edge / 2,
                        average,
                        no_rounding,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn motion_gmc(
        &mut self,
        reference: &Frame,
        mb_x: usize,
        mb_y: usize,
        sprite: &crate::Sprite,
        average: bool,
        no_rounding: bool,
    ) {
        let width = self.seq.width as i32;
        let height = self.seq.height as i32;
        let h_edge = self.seq.mb_width * 16;
        let v_edge = self.seq.mb_height * 16;
        let ystride = self.frame.stride();
        let cstride = self.frame.cstride();
        let accuracy = i32::from(sprite.accuracy);
        if sprite.real_points == 1 {
            let mut motion_x = sprite.offset[0][0] * (1 << (3 - accuracy)) as i64;
            let mut motion_y = sprite.offset[0][1] * (1 << (3 - accuracy)) as i64;
            let mut src_x = mb_x as i32 * 16 + (sprite.offset[0][0] >> (accuracy + 1)) as i32;
            let mut src_y = mb_y as i32 * 16 + (sprite.offset[0][1] >> (accuracy + 1)) as i32;
            src_x = src_x.clamp(-16, width);
            if src_x == width {
                motion_x = 0;
            }
            src_y = src_y.clamp(-16, height);
            if src_y == height {
                motion_y = 0;
            }
            let off = mb_y * 16 * ystride + mb_x * 16;
            if (motion_x | motion_y) & 7 != 0 {
                gmc1_block(
                    &mut self.frame.y[off..],
                    ystride,
                    &reference.y,
                    reference.stride(),
                    src_x,
                    src_y,
                    16,
                    (motion_x & 15) as i32,
                    (motion_y & 15) as i32,
                    128 - i32::from(no_rounding),
                    h_edge,
                    v_edge,
                );
            } else {
                let dxy = (((motion_x >> 3) & 1) | ((motion_y >> 2) & 2)) as usize;
                hpel_block(
                    &mut self.frame.y[off..],
                    ystride,
                    &reference.y,
                    reference.stride(),
                    src_x,
                    src_y,
                    dxy,
                    16,
                    16,
                    h_edge,
                    v_edge,
                    average,
                    no_rounding,
                );
            }
            let mut cmx = sprite.offset[1][0] * (1 << (3 - accuracy)) as i64;
            let mut cmy = sprite.offset[1][1] * (1 << (3 - accuracy)) as i64;
            let mut csx = mb_x as i32 * 8 + (sprite.offset[1][0] >> (accuracy + 1)) as i32;
            let mut csy = mb_y as i32 * 8 + (sprite.offset[1][1] >> (accuracy + 1)) as i32;
            csx = csx.clamp(-8, width >> 1);
            if csx == width >> 1 {
                cmx = 0;
            }
            csy = csy.clamp(-8, height >> 1);
            if csy == height >> 1 {
                cmy = 0;
            }
            for plane in 0..2 {
                let off = mb_y * 8 * cstride + mb_x * 8;
                let (dst, src) = if plane == 0 {
                    (&mut self.frame.u[off..], &reference.u)
                } else {
                    (&mut self.frame.v[off..], &reference.v)
                };
                gmc1_block(
                    dst,
                    cstride,
                    src,
                    reference.cstride(),
                    csx,
                    csy,
                    8,
                    (cmx & 15) as i32,
                    (cmy & 15) as i32,
                    128 - i32::from(no_rounding),
                    h_edge / 2,
                    v_edge / 2,
                );
            }
        } else {
            let shift = sprite.shift[0];
            let a = i32::from(sprite.accuracy);
            let rounding = (1 << (2 * a + 1)) - i32::from(no_rounding);
            let ox = sprite.offset[0][0]
                + sprite.delta[0][0] * mb_x as i64 * 16
                + sprite.delta[0][1] * mb_y as i64 * 16;
            let oy = sprite.offset[0][1]
                + sprite.delta[1][0] * mb_x as i64 * 16
                + sprite.delta[1][1] * mb_y as i64 * 16;
            let off = mb_y * 16 * ystride + mb_x * 16;
            gmc_block(
                &mut self.frame.y[off..],
                ystride,
                &reference.y,
                reference.stride(),
                ox,
                oy,
                sprite.delta[0][0],
                sprite.delta[0][1],
                sprite.delta[1][0],
                sprite.delta[1][1],
                shift + 1,
                rounding,
                16,
                h_edge,
                v_edge,
            );
            gmc_block(
                &mut self.frame.y[off + 8..],
                ystride,
                &reference.y,
                reference.stride(),
                ox + sprite.delta[0][0] * 8,
                oy + sprite.delta[1][0] * 8,
                sprite.delta[0][0],
                sprite.delta[0][1],
                sprite.delta[1][0],
                sprite.delta[1][1],
                shift + 1,
                rounding,
                16,
                h_edge,
                v_edge,
            );
            let shift_c = sprite.shift[1];
            let ox = sprite.offset[1][0]
                + sprite.delta[0][0] * mb_x as i64 * 8
                + sprite.delta[0][1] * mb_y as i64 * 8;
            let oy = sprite.offset[1][1]
                + sprite.delta[1][0] * mb_x as i64 * 8
                + sprite.delta[1][1] * mb_y as i64 * 8;
            let off = mb_y * 8 * cstride + mb_x * 8;
            for plane in 0..2 {
                let (dst, src) = if plane == 0 {
                    (&mut self.frame.u[off..], &reference.u)
                } else {
                    (&mut self.frame.v[off..], &reference.v)
                };
                gmc_block(
                    dst,
                    cstride,
                    src,
                    reference.cstride(),
                    ox,
                    oy,
                    sprite.delta[0][0],
                    sprite.delta[0][1],
                    sprite.delta[1][0],
                    sprite.delta[1][1],
                    shift_c + 1,
                    (1 << (2 * (shift_c + 1) - 1)) - i32::from(no_rounding),
                    8,
                    h_edge / 2,
                    v_edge / 2,
                );
            }
        }
    }

    /// Quarter-pel motion compensation. The luma filter follows the MPEG-4 ASP
    /// 8-tap kernel FFmpeg applies at 1/4 and 3/4 positions by averaging the
    /// half-pel lowpass with the nearest whole sample. 8x8 blocks use the
    /// kernel's mirrored block edge, as the reference decoder does.
    #[allow(clippy::too_many_arguments)]
    fn motion_qpel(
        &mut self,
        reference: &Frame,
        mb_x: usize,
        mb_y: usize,
        mvs: &[[i16; 2]; 4],
        is_8x8: bool,
        average: bool,
        no_rounding: bool,
    ) {
        let width = self.seq.width as i32;
        let height = self.seq.height as i32;
        let h_edge = self.seq.mb_width * 16;
        let v_edge = self.seq.mb_height * 16;
        let ystride = self.frame.stride();
        let yref = reference.stride();
        let cstride = self.frame.cstride();
        let cref = reference.cstride();

        if is_8x8 {
            for i in 0..4 {
                let mx = i32::from(mvs[i][0]);
                let my = i32::from(mvs[i][1]);
                let mut src_x = (mb_x * 16 + (i & 1) * 8) as i32 + (mx >> 2);
                let mut src_y = (mb_y * 16 + (i >> 1) * 8) as i32 + (my >> 2);
                let mut xf = (mx & 3) as usize;
                let mut yf = (my & 3) as usize;
                src_x = src_x.clamp(-16, width);
                if src_x == width {
                    xf = 0;
                }
                src_y = src_y.clamp(-16, height);
                if src_y == height {
                    yf = 0;
                }
                let off = (mb_y * 16 + (i >> 1) * 8) * ystride + mb_x * 16 + (i & 1) * 8;
                qpel_block(
                    &mut self.frame.y[off..],
                    ystride,
                    &reference.y,
                    yref,
                    src_x,
                    src_y,
                    xf,
                    yf,
                    8,
                    8,
                    average,
                    no_rounding,
                    h_edge,
                    v_edge,
                );
            }
            // FFmpeg halves each vector before the chroma average.
            let sum_x: i32 = mvs.iter().map(|mv| i32::from(mv[0]) / 2).sum();
            let sum_y: i32 = mvs.iter().map(|mv| i32::from(mv[1]) / 2).sum();
            let mx = round_chroma(sum_x);
            let my = round_chroma(sum_y);
            let mut dxy = (((my & 1) << 1) | (mx & 1)) as usize;
            let mut src_x = (mb_x * 8) as i32 + (mx >> 1);
            let mut src_y = (mb_y * 8) as i32 + (my >> 1);
            src_x = src_x.clamp(-8, width >> 1);
            if src_x == width >> 1 {
                dxy &= !1;
            }
            src_y = src_y.clamp(-8, height >> 1);
            if src_y == height >> 1 {
                dxy &= !2;
            }
            for plane in 0..2 {
                let off = mb_y * 8 * cstride + mb_x * 8;
                let (buffer, stride) = if plane == 0 {
                    (&mut self.frame.u, cref)
                } else {
                    (&mut self.frame.v, cref)
                };
                let source = if plane == 0 {
                    &reference.u
                } else {
                    &reference.v
                };
                hpel_block(
                    &mut buffer[off..],
                    cstride,
                    source,
                    stride,
                    src_x,
                    src_y,
                    dxy,
                    8,
                    8,
                    h_edge / 2,
                    v_edge / 2,
                    average,
                    no_rounding,
                );
            }
        } else {
            let mx = i32::from(mvs[0][0]);
            let my = i32::from(mvs[0][1]);
            let src_x = (mb_x * 16) as i32 + (mx >> 2);
            let src_y = (mb_y * 16) as i32 + (my >> 2);
            let off = mb_y * 16 * ystride + mb_x * 16;
            qpel_block(
                &mut self.frame.y[off..],
                ystride,
                &reference.y,
                yref,
                src_x,
                src_y,
                (mx & 3) as usize,
                (my & 3) as usize,
                16,
                16,
                average,
                no_rounding,
                h_edge,
                v_edge,
            );
            // Chroma derivation from qpel_motion in the reference decoder.
            let mut cx = mx / 2;
            let mut cy = my / 2;
            cx = (cx >> 1) | (cx & 1);
            cy = (cy >> 1) | (cy & 1);
            let dxy = (cx & 1) as usize | (((cy & 1) as usize) << 1);
            cx >>= 1;
            cy >>= 1;
            let src_x = (mb_x * 8) as i32 + cx;
            let src_y = (mb_y * 8) as i32 + cy;
            for plane in 0..2 {
                let off = mb_y * 8 * cstride + mb_x * 8;
                let (buffer, source) = if plane == 0 {
                    (&mut self.frame.u, &reference.u)
                } else {
                    (&mut self.frame.v, &reference.v)
                };
                hpel_block(
                    &mut buffer[off..],
                    cstride,
                    source,
                    cref,
                    src_x,
                    src_y,
                    dxy,
                    8,
                    8,
                    h_edge / 2,
                    v_edge / 2,
                    average,
                    no_rounding,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn gmc1_block(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    src_x: i32,
    src_y: i32,
    size: usize,
    x16: i32,
    y16: i32,
    rounder: i32,
    h_edge: usize,
    v_edge: usize,
) {
    let mut window = [0u8; 17 * 17];
    let stride = size + 1;
    for y in 0..=size {
        let sy = (src_y + y as i32).clamp(0, v_edge as i32 - 1) as usize;
        for x in 0..=size {
            let sx = (src_x + x as i32).clamp(0, h_edge as i32 - 1) as usize;
            window[y * stride + x] = src[sy * sstride + sx];
        }
    }
    let a = (16 - x16) * (16 - y16);
    let b = x16 * (16 - y16);
    let c = (16 - x16) * y16;
    let d = x16 * y16;
    for y in 0..size {
        for x in 0..size {
            let value = (a * i32::from(window[y * stride + x])
                + b * i32::from(window[y * stride + x + 1])
                + c * i32::from(window[(y + 1) * stride + x])
                + d * i32::from(window[(y + 1) * stride + x + 1])
                + rounder)
                >> 8;
            dst[y * dstride + x] = value.clamp(0, 255) as u8;
        }
    }
}

/// Warped sprite interpolation, eight columns per call (ISO/IEC 14496-2 7.6.4).
#[allow(clippy::too_many_arguments)]
fn gmc_block(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    ox: i64,
    oy: i64,
    dxx: i64,
    dxy: i64,
    dyx: i64,
    dyy: i64,
    shift: i32,
    rounding: i32,
    rows: usize,
    width: usize,
    height: usize,
) {
    let scale = 1i64 << shift;
    let max_x = width as i64 - 1;
    let max_y = height as i64 - 1;
    let mut ox = ox;
    let mut oy = oy;
    for y in 0..rows {
        let mut vx = ox;
        let mut vy = oy;
        for x in 0..8 {
            let position_x = vx >> 16;
            let position_y = vy >> 16;
            let frac_x = position_x & (scale - 1);
            let frac_y = position_y & (scale - 1);
            let src_x = position_x >> shift;
            let src_y = position_y >> shift;
            let value = if (0..max_x).contains(&src_x) {
                if (0..max_y).contains(&src_y) {
                    let index = src_y * sstride as i64 + src_x;
                    let s = scale;
                    ((i64::from(src[index as usize]) * (s - frac_x)
                        + i64::from(src[index as usize + 1]) * frac_x)
                        * (s - frac_y)
                        + (i64::from(src[(index + sstride as i64) as usize]) * (s - frac_x)
                            + i64::from(src[(index + sstride as i64 + 1) as usize]) * frac_x)
                            * frac_y
                        + i64::from(rounding))
                        >> (shift * 2)
                } else {
                    let index = src_x + src_y.clamp(0, max_y) * sstride as i64;
                    ((i64::from(src[index as usize]) * (scale - frac_x)
                        + i64::from(src[index as usize + 1]) * frac_x)
                        * scale
                        + i64::from(rounding))
                        >> (shift * 2)
                }
            } else if (0..max_y).contains(&src_y) {
                let index = src_x.clamp(0, max_x) + src_y * sstride as i64;
                ((i64::from(src[index as usize]) * (scale - frac_y)
                    + i64::from(src[(index + sstride as i64) as usize]) * frac_y)
                    * scale
                    + i64::from(rounding))
                    >> (shift * 2)
            } else {
                let index = src_x.clamp(0, max_x) + src_y.clamp(0, max_y) * sstride as i64;
                i64::from(src[index as usize])
            };
            dst[y * dstride + x] = value.clamp(0, 255) as u8;
            vx += dxx;
            vy += dyx;
        }
        ox += dxy;
        oy += dyy;
    }
}

/// Mirror index into the local block buffer for the qpel lowpass edges.
#[inline]
fn qpel_mirror(index: i32, last: i32) -> usize {
    let index = if index < 0 {
        -index - 1
    } else if index > last {
        2 * last + 1 - index
    } else {
        index
    };
    index as usize
}

#[inline]
fn qpel_h_filter(row: &[u8], x: usize, width: usize, bias: i32) -> i32 {
    let last = width as i32;
    let s = |i: i32| i32::from(row[qpel_mirror(i, last)]);
    let x = x as i32;
    (20 * (s(x) + s(x + 1)) - 6 * (s(x - 1) + s(x + 2)) + 3 * (s(x - 2) + s(x + 3))
        - (s(x - 3) + s(x + 4))
        + bias)
        >> 5
}

/// Full qpel reconstruction of one block from a (w+1)x(h+1) edge-extended
/// source window.
#[allow(clippy::too_many_arguments)]
fn qpel_block(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    src_x: i32,
    src_y: i32,
    xf: usize,
    yf: usize,
    width: usize,
    height: usize,
    average: bool,
    no_rounding: bool,
    h_edge: usize,
    v_edge: usize,
) {
    let bw = width + 1;
    let bh = height + 1;
    let mut window = [0u8; 17 * 17];
    for y in 0..bh {
        let sy = (src_y + y as i32).clamp(0, v_edge as i32 - 1) as usize;
        for x in 0..bw {
            let sx = (src_x + x as i32).clamp(0, h_edge as i32 - 1) as usize;
            window[y * bw + x] = src[sy * sstride + sx];
        }
    }
    // The no-rounding variants use a 15/32 lowpass bias and truncating
    // averaging; the averaged (B) variants keep the rounded path.
    let truncate = no_rounding && !average;
    let bias = if truncate { 15 } else { 16 };
    let round = u32::from(!truncate);
    let mut horizontal = [0u8; 17 * 16];
    for y in 0..bh {
        for x in 0..width {
            let source = u32::from(window[y * bw + x]);
            let value = if xf == 0 {
                source
            } else {
                let low = qpel_h_filter(&window[y * bw..], x, width, bias).clamp(0, 255) as u32;
                match xf {
                    1 => (source + low + round) >> 1,
                    2 => low,
                    _ => {
                        let next = u32::from(window[y * bw + x + 1]);
                        (next + low + round) >> 1
                    }
                }
            };
            horizontal[y * width + x] = value as u8;
        }
    }
    for y in 0..height {
        for x in 0..width {
            let value = if yf == 0 {
                u32::from(horizontal[y * width + x])
            } else {
                let column = |i: i32| {
                    let row = qpel_mirror(i, height as i32);
                    i32::from(horizontal[row * width + x])
                };
                let y = y as i32;
                let low = ((20 * (column(y) + column(y + 1)) - 6 * (column(y - 1) + column(y + 2))
                    + 3 * (column(y - 2) + column(y + 3))
                    - (column(y - 3) + column(y + 4))
                    + bias)
                    >> 5)
                    .clamp(0, 255) as u32;
                match yf {
                    1 => (u32::from(horizontal[y as usize * width + x]) + low + round) >> 1,
                    2 => low,
                    _ => (u32::from(horizontal[(y as usize + 1) * width + x]) + low + round) >> 1,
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

#[allow(clippy::too_many_arguments)]
fn hpel_block(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    src_x: i32,
    src_y: i32,
    dxy: usize,
    width: usize,
    height: usize,
    h_edge: usize,
    v_edge: usize,
    average: bool,
    no_rounding: bool,
) {
    let frac_x = dxy & 1;
    let frac_y = (dxy >> 1) & 1;
    let emu = src_x < 0
        || src_y < 0
        || src_x as usize + width - 1 + frac_x >= h_edge
        || src_y as usize + height - 1 + frac_y >= v_edge;
    if emu {
        let mut buffer = [0u8; 17 * 17];
        emulate_edge(
            &mut buffer,
            width + 1,
            src,
            sstride,
            width + 1,
            height + 1,
            src_x,
            src_y,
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
        let offset = src_y as usize * sstride + src_x as usize;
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
fn hpel_block_field(
    dst: &mut [u8],
    dstride: usize,
    src: &[u8],
    sstride: usize,
    src_x: i32,
    src_y: i32,
    select: usize,
    dxy: usize,
    width: usize,
    height: usize,
    h_edge: usize,
    v_edge: usize,
    average: bool,
    no_rounding: bool,
) {
    let frac_x = dxy & 1;
    let frac_y = (dxy >> 1) & 1;
    let emu = src_x < 0
        || src_y < 0
        || src_x as usize + width - 1 + frac_x >= h_edge
        || src_y as usize + height - 1 + frac_y >= v_edge;
    if emu {
        // The reference emulates the edge on whole frame rows before applying
        // the field selection, so the clamping happens in frame coordinates.
        let mut buffer = [0u8; 17 * 17];
        for y in 0..height + 1 {
            let sy =
                (2 * src_y + select as i32 + 2 * y as i32).clamp(0, 2 * v_edge as i32 - 1) as usize;
            for x in 0..width + 1 {
                let sx = (src_x + x as i32).clamp(0, h_edge as i32 - 1) as usize;
                buffer[y * (width + 1) + x] = src[sy * sstride + sx];
            }
        }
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
        let offset = src_y as usize * sstride * 2 + select * sstride + src_x as usize;
        blend(
            dst,
            dstride,
            &src[offset..],
            sstride * 2,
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

fn block_offset_interlaced(
    frame: &Frame,
    mb_x: usize,
    mb_y: usize,
    n: usize,
    interlaced: bool,
) -> (usize, usize) {
    if interlaced && n < 4 {
        let row = mb_y * 16 + usize::from(n >= 2);
        let col = mb_x * 16 + usize::from(n & 1 == 1) * 8;
        (row * frame.stride() + col, frame.stride() * 2)
    } else {
        block_offset(frame, mb_x, mb_y, n)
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

fn off_c(block: usize) -> isize {
    match block {
        0 => 2,
        3 => -1,
        _ => 1,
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
