//! Slice, macroblock and motion-compensation decoding.

use crate::bits::Bits;
use crate::tables;
use crate::vlc;
use crate::{Frame, Picture, Refs, Seq, idct};

const MT_FRAME: u8 = 2;
const MT_FIELD: u8 = 1;
const MT_DMV: u8 = 3;

const MV_16X16: u8 = 0;
const MV_FIELD: u8 = 1;
const MV_16X8: u8 = 2;
const MV_DMV: u8 = 3;

#[derive(Clone, Copy, Default)]
struct MbState {
    dir_forward: bool,
    dir_backward: bool,
    mv_type: u8,
    mv: [[i32; 2]; 4],
    field_select: [[u8; 2]; 2],
}

struct Slice<'a> {
    bits: Bits<'a>,
    frame: &'a mut Frame,
    pic: &'a Picture,
    seq: &'a Seq,
    refs: &'a Refs<'a>,
    qscale: i32,
    last_dc: [i32; 3],
    last_mv: [[[i32; 2]; 2]; 2],
    state: MbState,
}

enum Increment {
    Value(u32),
    End,
}

fn read_increment(bits: &mut Bits<'_>) -> Option<Increment> {
    let mut value = 0u32;
    loop {
        let symbol = vlc::mb_incr().read(bits)?;
        match symbol {
            0..=32 => {
                return Some(Increment::Value(value + symbol as u32));
            }
            33 => value += 33,
            34 => {}
            35 => return Some(Increment::End),
            _ => return None,
        }
    }
}

fn read_qscale(bits: &mut Bits<'_>, nonlinear: bool) -> Option<i32> {
    let code = bits.read(5)? as usize;
    let qscale = if nonlinear {
        const TABLE: [i32; 32] = [
            0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52,
            56, 64, 72, 80, 88, 96, 104, 112,
        ];
        TABLE[code]
    } else {
        (code as i32) << 1
    };
    if qscale == 0 { None } else { Some(qscale) }
}

fn decode_dc(bits: &mut Bits<'_>, component: usize) -> Option<i32> {
    let size = if component == 0 {
        vlc::dc_luma().read(bits)?
    } else {
        vlc::dc_chroma().read(bits)?
    } as usize;
    if size == 0 {
        Some(0)
    } else {
        bits.read_xbits(size)
    }
}

fn read_escape_level(bits: &mut Bits<'_>, mpeg2: bool) -> Option<i32> {
    if mpeg2 {
        return bits.read_signed(12);
    }
    let first = bits.read_signed(8)?;
    if first == -128 {
        Some(bits.read(8)? as i32 - 256)
    } else if first == 0 {
        Some(bits.read(8)? as i32)
    } else {
        Some(first)
    }
}

fn decode_intra_block(
    bits: &mut Bits<'_>,
    block: &mut [i16; 64],
    block_index: usize,
    qscale: i32,
    pic: &Picture,
    seq: &Seq,
    last_dc: &mut [i32; 3],
) -> Option<()> {
    let (component, matrix) = if block_index < 4 {
        (0, &seq.intra[0])
    } else {
        ((block_index & 1) + 1, &seq.intra[1])
    };
    let diff = decode_dc(bits, component)?;
    let dc = last_dc[component].checked_add(diff)?;
    last_dc[component] = dc;
    let mut mismatch;
    if seq.mpeg2 {
        block[0] = ((dc as i64) << (3 - pic.intra_dc_precision)) as i16;
        mismatch = i32::from(block[0]) ^ 1;
    } else {
        block[0] = dc.checked_mul(i32::from(matrix[0]))? as i16;
        mismatch = i32::from(block[0]) ^ 1;
    }

    let table = if seq.mpeg2 && pic.intra_vlc_format {
        vlc::rl_mpeg2()
    } else {
        vlc::rl_mpeg1()
    };
    let scan = if pic.alternate_scan {
        &tables::ALTERNATE_SCAN
    } else {
        &tables::ZIGZAG
    };
    let mut i: i32 = 0;
    loop {
        let symbol = table.read(bits)?;
        let (run, mut level, escape) = if symbol == 112 {
            break;
        } else if symbol == 111 {
            let run = bits.read(6)? as i32 + 1;
            let level = read_escape_level(bits, seq.mpeg2)?;
            (run, level, true)
        } else {
            (
                i32::from(tables::RL_RUN[symbol as usize]) + 1,
                i32::from(tables::RL_LEVEL[symbol as usize]),
                false,
            )
        };
        i += run;
        if i > 63 {
            break;
        }
        let j = scan[i as usize];
        if escape {
            let value = i64::from(level) * i64::from(qscale) * i64::from(matrix[j]);
            level = if seq.mpeg2 {
                if level < 0 {
                    -(((-value) >> 4) as i32)
                } else {
                    (value >> 4) as i32
                }
            } else {
                let magnitude = i64::from(level.abs()) * i64::from(qscale) * i64::from(matrix[j]);
                let odd = ((magnitude >> 4) as i32 - 1) | 1;
                if level < 0 { -odd } else { odd }
            };
        } else {
            let mut value = i64::from(level) * i64::from(qscale) * i64::from(matrix[j]);
            value >>= 4;
            let mut value = value as i32;
            if !seq.mpeg2 {
                value = (value - 1) | 1;
            }
            let sign = if bits.read_bit()? != 0 { -1 } else { 0 };
            level = (value ^ sign) - sign;
        }
        mismatch ^= level;
        block[j] = level as i16;
    }
    if seq.mpeg2 {
        block[63] = (i32::from(block[63]) ^ (mismatch & 1)) as i16;
    }
    Some(())
}

fn decode_inter_block(
    bits: &mut Bits<'_>,
    block: &mut [i16; 64],
    block_index: usize,
    qscale: i32,
    pic: &Picture,
    seq: &Seq,
) -> Option<i32> {
    let matrix = if block_index < 4 {
        &seq.inter[0]
    } else {
        &seq.inter[1]
    };
    let scan = if pic.alternate_scan {
        &tables::ALTERNATE_SCAN
    } else {
        &tables::ZIGZAG
    };
    let table = vlc::rl_mpeg1();
    let mut mismatch = 1i32;
    let mut i: i32 = -1;

    if bits.peek(1) == 1 {
        let mut level = (3 * qscale * i32::from(matrix[0])) >> 5;
        if !seq.mpeg2 {
            level = (level - 1) | 1;
        }
        if bits.peek(2) & 1 != 0 {
            level = -level;
        }
        bits.skip(2)?;
        block[0] = level as i16;
        mismatch ^= level;
        i += 1;
    }

    loop {
        if bits.bits_left() == 0 {
            break;
        }
        let symbol = table.read(bits)?;
        let (run, level, escape) = if symbol == 112 {
            break;
        } else if symbol == 111 {
            let run = bits.read(6)? as i32 + 1;
            let level = read_escape_level(bits, seq.mpeg2)?;
            (run, level, true)
        } else {
            (
                i32::from(tables::RL_RUN[symbol as usize]) + 1,
                i32::from(tables::RL_LEVEL[symbol as usize]),
                false,
            )
        };
        i += run;
        if i > 63 {
            break;
        }
        let j = scan[i as usize];
        let value = if escape {
            let negative = level < 0;
            let magnitude = i64::from(level.abs()) * 2 + 1;
            let scaled = (magnitude * i64::from(qscale) * i64::from(matrix[j])) >> 5;
            let mut value = scaled as i32;
            if !seq.mpeg2 {
                value = (value - 1) | 1;
            }
            if negative { -value } else { value }
        } else {
            let mut value =
                ((i64::from(level) * 2 + 1) * i64::from(qscale) * i64::from(matrix[j])) >> 5;
            if !seq.mpeg2 {
                value = i64::from((value as i32 - 1) | 1);
            }
            let mut value = value as i32;
            let sign = if bits.read_bit()? != 0 { -1 } else { 0 };
            value = (value ^ sign) - sign;
            value
        };
        mismatch ^= value;
        block[j] = value as i16;
    }
    if seq.mpeg2 {
        block[63] = (i32::from(block[63]) ^ (mismatch & 1)) as i16;
    }
    Some(i)
}

fn sign_extend(value: i32, bits: u32) -> i32 {
    value.wrapping_shl(32 - bits) >> (32 - bits)
}

fn decode_motion(bits: &mut Bits<'_>, f_code: u8, pred: i32) -> Option<i32> {
    let code = match vlc::motion().read(bits) {
        Some(code) => code,
        None => {
            return None;
        }
    };
    if code == 0 {
        return Some(pred);
    }
    if code < 0 {
        return None;
    }
    let sign = bits.read_bit()? != 0;
    let shift = u32::from(f_code) - 1;
    let mut value = i32::from(code);
    if shift != 0 {
        value = (value - 1) << shift;
        value |= bits.read(shift as usize)? as i32;
        value += 1;
    }
    if sign {
        value = -value;
    }
    value += pred;
    Some(sign_extend(value, 5 + shift))
}

impl<'a> Slice<'a> {
    fn mb_pos(&self, mb_x: usize, mb_y: usize) -> (usize, usize) {
        (mb_x * 16, mb_y * 16)
    }

    fn decode_mb(&mut self, mb_x: usize, mb_y: usize) -> Option<()> {
        let ptype = self.pic.ptype;
        let mut intra = false;
        let mut quant = false;
        let mut has_cbp = false;
        let mut forward = false;
        let mut backward = false;
        let mut zero_mv = false;
        let mut interlaced_dct = false;

        if ptype == 1 {
            if self.bits.read_bit()? == 0 {
                if self.bits.read_bit()? == 0 {
                    return None;
                }
                quant = true;
            }
            intra = true;
        } else {
            let symbol = if ptype == 2 {
                vlc::mb_ptype().read(&mut self.bits)?
            } else {
                vlc::mb_btype().read(&mut self.bits)?
            };
            match (ptype, symbol) {
                (2, 0) => intra = true,
                (2, 1) => {
                    forward = true;
                    has_cbp = true;
                    zero_mv = true;
                }
                (2, 2) => forward = true,
                (2, 3) => {
                    forward = true;
                    has_cbp = true;
                }
                (2, 4) => {
                    intra = true;
                    quant = true;
                }
                (2, 5) => {
                    forward = true;
                    has_cbp = true;
                    zero_mv = true;
                    quant = true;
                }
                (2, 6) => {
                    forward = true;
                    has_cbp = true;
                    quant = true;
                }
                (3, 0) => intra = true,
                (3, 1) => backward = true,
                (3, 2) => {
                    backward = true;
                    has_cbp = true;
                }
                (3, 3) => forward = true,
                (3, 4) => {
                    forward = true;
                    has_cbp = true;
                }
                (3, 5) => {
                    forward = true;
                    backward = true;
                }
                (3, 6) => {
                    forward = true;
                    backward = true;
                    has_cbp = true;
                }
                (3, 7) => {
                    intra = true;
                    quant = true;
                }
                (3, 8) => {
                    backward = true;
                    has_cbp = true;
                    quant = true;
                }
                (3, 9) => {
                    forward = true;
                    has_cbp = true;
                    quant = true;
                }
                (3, 10) => {
                    forward = true;
                    backward = true;
                    has_cbp = true;
                    quant = true;
                }
                _ => return None,
            }
        }

        if intra {
            if self.pic.structure == 3 && !self.pic.frame_pred_frame_dct {
                interlaced_dct = self.bits.read_bit()? != 0;
            }
            if quant {
                self.qscale = read_qscale(&mut self.bits, self.pic.q_scale_type)?;
            }
            if self.pic.concealment_motion_vectors {
                if self.pic.structure != 3 {
                    self.bits.read_bit()?;
                }
                // The concealed vector is differentially coded against the current
                // forward predictor, which is not reset by an intra macroblock.
                let mx =
                    decode_motion(&mut self.bits, self.pic.f_code[0][0], self.last_mv[0][0][0])?;
                let my =
                    decode_motion(&mut self.bits, self.pic.f_code[0][1], self.last_mv[0][0][1])?;
                self.state.mv[0] = [mx, my];
                self.last_mv[0] = [[mx, my]; 2];
                self.bits.read_bit()?;
            } else {
                self.last_mv = [[[0; 2]; 2]; 2];
            }
            self.state.dir_forward = false;
            self.state.dir_backward = false;
            self.state.mv_type = MV_16X16;
            self.decode_and_reconstruct_intra(mb_x, mb_y, interlaced_dct)?;
            return Some(());
        }

        // Inter macroblock.
        self.state.dir_forward = forward;
        self.state.dir_backward = backward;
        if zero_mv {
            if self.pic.structure == 3 && !self.pic.frame_pred_frame_dct {
                interlaced_dct = self.bits.read_bit()? != 0;
            }
            self.state.mv_type = if self.pic.structure == 3 {
                MV_16X16
            } else {
                MV_FIELD
            };
            self.state.mv[0] = [0, 0];
            self.state.field_select[0][0] = if self.pic.structure == 3 {
                0
            } else {
                self.pic.structure - 1
            };
            self.last_mv = [[[0; 2]; 2]; 2];
            if quant {
                self.qscale = read_qscale(&mut self.bits, self.pic.q_scale_type)?;
            }
        } else {
            let motion_type = if self.pic.structure == 3 && self.pic.frame_pred_frame_dct {
                MT_FRAME
            } else {
                let value = self.bits.read(2);
                if self.pic.structure == 3 && has_cbp {
                    interlaced_dct = self.bits.read_bit()? != 0;
                }
                value? as u8
            };
            if quant {
                self.qscale = read_qscale(&mut self.bits, self.pic.q_scale_type)?;
            }
            self.state.dir_forward = forward;
            self.state.dir_backward = backward;
            match motion_type {
                MT_FRAME => {
                    if self.pic.structure == 3 {
                        self.state.mv_type = MV_16X16;
                        for dir in 0..2 {
                            if (dir == 0 && forward) || (dir == 1 && backward) {
                                let mx = decode_motion(
                                    &mut self.bits,
                                    self.pic.f_code[dir][0],
                                    self.last_mv[dir][0][0],
                                )?;
                                let my = decode_motion(
                                    &mut self.bits,
                                    self.pic.f_code[dir][1],
                                    self.last_mv[dir][0][1],
                                )?;
                                self.state.mv[dir * 2] = [mx, my];
                                self.last_mv[dir] = [[mx, my]; 2];
                            }
                        }
                    } else {
                        self.state.mv_type = MV_16X8;
                        for dir in 0..2 {
                            if (dir == 0 && forward) || (dir == 1 && backward) {
                                for j in 0..2 {
                                    self.state.field_select[dir][j] = self.bits.read_bit()? as u8;
                                    for k in 0..2 {
                                        let value = decode_motion(
                                            &mut self.bits,
                                            self.pic.f_code[dir][k],
                                            self.last_mv[dir][j][k],
                                        )?;
                                        self.last_mv[dir][j][k] = value;
                                        self.state.mv[dir * 2 + j][k] = value;
                                    }
                                }
                            }
                        }
                    }
                }
                MT_FIELD => {
                    self.state.mv_type = MV_FIELD;
                    if self.pic.structure == 3 {
                        for dir in 0..2 {
                            if (dir == 0 && forward) || (dir == 1 && backward) {
                                for j in 0..2 {
                                    self.state.field_select[dir][j] = self.bits.read_bit()? as u8;
                                    let mx = decode_motion(
                                        &mut self.bits,
                                        self.pic.f_code[dir][0],
                                        self.last_mv[dir][j][0],
                                    )?;
                                    let my = decode_motion(
                                        &mut self.bits,
                                        self.pic.f_code[dir][1],
                                        self.last_mv[dir][j][1] >> 1,
                                    )?;
                                    self.last_mv[dir][j][0] = mx;
                                    self.last_mv[dir][j][1] = 2 * my;
                                    self.state.mv[dir * 2 + j][0] = mx;
                                    self.state.mv[dir * 2 + j][1] = my;
                                }
                            }
                        }
                    } else {
                        for dir in 0..2 {
                            if (dir == 0 && forward) || (dir == 1 && backward) {
                                self.state.field_select[dir][0] = self.bits.read_bit()? as u8;
                                for k in 0..2 {
                                    let value = decode_motion(
                                        &mut self.bits,
                                        self.pic.f_code[dir][k],
                                        self.last_mv[dir][0][k],
                                    )?;
                                    self.last_mv[dir][0][k] = value;
                                    self.last_mv[dir][1][k] = value;
                                    self.state.mv[dir * 2][k] = value;
                                }
                            }
                        }
                    }
                }
                MT_DMV => {
                    self.state.mv_type = MV_DMV;
                    let my_shift = if self.pic.structure == 3 { 1 } else { 0 };
                    for dir in 0..2 {
                        if (dir == 0 && forward) || (dir == 1 && backward) {
                            let mx = decode_motion(
                                &mut self.bits,
                                self.pic.f_code[dir][0],
                                self.last_mv[dir][0][0],
                            )?;
                            let dmx = if self.bits.read_bit()? != 0 {
                                1 - (self.bits.read_bit()? as i32) * 2
                            } else {
                                0
                            };
                            let my = decode_motion(
                                &mut self.bits,
                                self.pic.f_code[dir][1],
                                self.last_mv[dir][0][1] >> my_shift,
                            )?;
                            let dmy = if self.bits.read_bit()? != 0 {
                                1 - (self.bits.read_bit()? as i32) * 2
                            } else {
                                0
                            };
                            self.last_mv[dir][0][0] = mx;
                            self.last_mv[dir][1][0] = mx;
                            self.last_mv[dir][0][1] = my * (1 << my_shift);
                            self.last_mv[dir][1][1] = my * (1 << my_shift);
                            self.state.mv[dir * 2] = [mx, my];
                            if self.pic.structure == 3 {
                                let m = if self.pic.top_field_first { 1 } else { 3 };
                                self.state.mv[2 * dir] = [
                                    ((mx * m + (mx > 0) as i32) >> 1) + dmx,
                                    ((my * m + (my > 0) as i32) >> 1) + dmy - 1,
                                ];
                                let m = 4 - m;
                                self.state.mv[2 * dir + 1] = [
                                    ((mx * m + (mx > 0) as i32) >> 1) + dmx,
                                    ((my * m + (my > 0) as i32) >> 1) + dmy + 1,
                                ];
                            } else {
                                self.state.mv[2] = [
                                    ((mx + (mx > 0) as i32) >> 1) + dmx,
                                    ((my + (my > 0) as i32) >> 1) + dmy,
                                ];
                                if self.pic.structure == 1 {
                                    self.state.mv[2][1] -= 1;
                                } else {
                                    self.state.mv[2][1] += 1;
                                }
                            }
                        }
                    }
                }
                _ => return None,
            }
        }

        self.last_dc = [128 << self.pic.intra_dc_precision; 3];
        let mut coded = [false; 8];
        if has_cbp {
            let mut cbp = vlc::mb_pattern().read(&mut self.bits)? as u32;
            let block_count = if self.seq.chroma_format == 1 { 6 } else { 8 };
            if block_count > 6 {
                cbp = (cbp << (block_count - 6)) | self.bits.read(block_count - 6)?;
            }

            let mut shifted = cbp << (12 - block_count);
            for item in &mut coded[..block_count] {
                *item = shifted & (1 << 11) != 0;
                shifted <<= 1;
            }
        }

        self.predict_and_reconstruct(mb_x, mb_y, &coded, interlaced_dct)
    }

    fn decode_and_reconstruct_intra(
        &mut self,
        mb_x: usize,
        mb_y: usize,
        interlaced_dct: bool,
    ) -> Option<()> {
        let block_count = if self.seq.chroma_format == 1 { 6 } else { 8 };
        for index in 0..block_count {
            let mut block = [0i16; 64];
            decode_intra_block(
                &mut self.bits,
                &mut block,
                index,
                self.qscale,
                self.pic,
                self.seq,
                &mut self.last_dc,
            )?;
            let (plane, offset, stride) = block_destination(
                self.frame,
                self.pic,
                self.seq,
                mb_x,
                mb_y,
                interlaced_dct,
                index,
            );
            let data = self.frame.plane_mut(plane);
            if offset + 7 * stride + 8 > data.len() {
                return None;
            }
            idct::put(&mut block, &mut data[offset..], stride);
        }
        Some(())
    }

    fn predict_and_reconstruct(
        &mut self,
        mb_x: usize,
        mb_y: usize,
        coded: &[bool; 8],
        interlaced_dct: bool,
    ) -> Option<()> {
        if self.state.dir_forward {
            self.motion(mb_x, mb_y, 0, false)?;
        }
        if self.state.dir_backward {
            let avg = self.state.dir_forward;
            self.motion(mb_x, mb_y, 1, avg)?;
        }
        let block_count = if self.seq.chroma_format == 1 { 6 } else { 8 };
        for (index, &is_coded) in coded.iter().take(block_count).enumerate() {
            if !is_coded {
                continue;
            }
            let mut block = [0i16; 64];
            let last = decode_inter_block(
                &mut self.bits,
                &mut block,
                index,
                self.qscale,
                self.pic,
                self.seq,
            )?;
            if last < 0 {
                continue;
            }
            let (plane, offset, stride) = block_destination(
                self.frame,
                self.pic,
                self.seq,
                mb_x,
                mb_y,
                interlaced_dct,
                index,
            );
            let data = self.frame.plane_mut(plane);
            if offset + 7 * stride + 8 > data.len() {
                return None;
            }
            idct::add(&mut block, &mut data[offset..], stride);
        }
        Some(())
    }

    fn skipped(&mut self, mb_x: usize, mb_y: usize) -> Option<()> {
        self.last_dc = [128 << self.pic.intra_dc_precision; 3];
        let select = if self.pic.structure == 3 {
            0
        } else {
            self.pic.structure - 1
        };
        self.state.mv_type = if self.pic.structure == 3 {
            MV_16X16
        } else {
            MV_FIELD
        };
        if self.pic.ptype == 2 {
            // A skipped P macroblock is forward predicted with a zero vector.
            self.state.dir_forward = true;
            self.state.dir_backward = false;
            self.state.mv[0] = [0, 0];
            self.state.field_select[0][0] = select;
            self.last_mv = [[[0; 2]; 2]; 2];
        } else {
            // A skipped B macroblock reuses the previous vector predictors and
            // directions; its field selection is the parity of this field picture.
            self.state.mv[0] = self.last_mv[0][0];
            self.state.mv[2] = self.last_mv[1][0];
            self.state.field_select[0][0] = select;
            self.state.field_select[1][0] = select;
        }
        let coded = [false; 8];
        self.predict_and_reconstruct(mb_x, mb_y, &coded, false)
    }

    fn motion(&mut self, mb_x: usize, mb_y: usize, dir: usize, avg: bool) -> Option<()> {
        let (x, y) = self.mb_pos(mb_x, mb_y);
        let field_pic = self.pic.structure != 3;
        let parity = if field_pic { self.pic.structure - 1 } else { 0 };
        let field_row = mb_y >> 1;
        let state = self.state;
        let use_current = field_pic
            && self.pic.ptype != 3
            && self.refs.current.is_some()
            && self.pic.structure != state.field_select[dir][0] + 1;
        let reference = if use_current {
            self.refs.current.unwrap()
        } else if dir == 0 {
            self.refs.last?
        } else {
            self.refs.next?
        };

        match state.mv_type {
            MV_16X16 => {
                let mv = state.mv[dir * 2];
                if !field_pic {
                    self.mc_frame(reference, x, y, mv, avg);
                    self.mc_frame_chroma(reference, x, y, mv, avg);
                } else {
                    let select = state.field_select[dir][0];
                    self.mc_field(reference, x, field_row * 16, parity, select, mv, 16, avg);
                }
            }
            MV_FIELD => {
                if !field_pic {
                    for field in 0..2 {
                        let mv = state.mv[dir * 2 + field];
                        let select = state.field_select[dir][field];
                        // Both fields of a frame picture start at the same frame macroblock
                        // row; the parity selects every other line from there.
                        self.mc_field(reference, x, (y / 16) * 8, field as u8, select, mv, 8, avg);
                    }
                } else {
                    let mv = state.mv[dir * 2];
                    let select = state.field_select[dir][0];
                    self.mc_field(reference, x, field_row * 16, parity, select, mv, 16, avg);
                }
            }
            MV_16X8 => {
                // In a field picture each half of the macroblock may select a
                // different reference field, and therefore a different frame: the
                // first field of the frame may only use the reference frames, while
                // the second may also use the first field of the same frame.
                let fallback = if dir == 0 {
                    self.refs.last
                } else {
                    self.refs.next
                };
                for half in 0..2 {
                    let mv = state.mv[dir * 2 + half];
                    let select = state.field_select[dir][half];
                    let half_current = field_pic
                        && self.pic.ptype != 3
                        && self.refs.current.is_some()
                        && self.pic.structure != select + 1;
                    let half_ref = if half_current {
                        self.refs.current.unwrap()
                    } else {
                        fallback?
                    };
                    self.mc_field(
                        half_ref,
                        x,
                        field_row * 16 + half * 8,
                        parity,
                        select,
                        mv,
                        8,
                        avg,
                    );
                }
            }
            MV_DMV => {
                if !field_pic {
                    for (field, &mv) in state.mv.iter().take(2).enumerate() {
                        self.mc_field(
                            reference,
                            x,
                            (y / 16) * 8,
                            field as u8,
                            field as u8,
                            mv,
                            8,
                            false,
                        );
                    }
                    for field in 0..2 {
                        let mv = state.mv[2 + field];
                        self.mc_field(
                            reference,
                            x,
                            (y / 16) * 8,
                            field as u8,
                            (field as u8) ^ 1,
                            mv,
                            8,
                            true,
                        );
                    }
                } else {
                    let first_select = if self.pic.structure != 1 { 1 } else { 0 };
                    let second_select = if self.pic.structure != 2 { 1 } else { 0 };
                    // Dual prime never takes its first prediction from the current
                    // frame: the first vector addresses the reference frame, the
                    // second vector the first field of this frame.
                    let dmv_ref = if dir == 0 {
                        self.refs.last?
                    } else {
                        self.refs.next?
                    };
                    self.mc_field(
                        dmv_ref,
                        x,
                        field_row * 16,
                        parity,
                        first_select,
                        state.mv[dir * 2],
                        16,
                        false,
                    );
                    let second_ref = self.refs.current.unwrap_or(dmv_ref);
                    self.mc_field(
                        second_ref,
                        x,
                        field_row * 16,
                        parity,
                        second_select,
                        state.mv[2],
                        16,
                        true,
                    );
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn mc_frame(&mut self, reference: &Frame, x: usize, y: usize, mv: [i32; 2], avg: bool) {
        let stride = self.frame.width;
        let (width, height) = (self.frame.width, self.frame.height);
        let dst = (y - self.frame.row_offset_mb * 16) * stride + x;
        predict_plane(
            self.frame.plane_mut(0),
            dst,
            stride,
            reference.plane(0),
            0,
            stride,
            x as i32,
            y as i32,
            width,
            height,
            mv[0],
            mv[1],
            16,
            16,
            avg,
        );
    }

    fn mc_frame_chroma(&mut self, reference: &Frame, x: usize, y: usize, mv: [i32; 2], avg: bool) {
        let cw = self.frame.cwidth;
        let (ch, format) = (self.frame.cheight, self.frame.chroma_format);
        let off_mb = self.frame.row_offset_mb;
        if format == 1 {
            let mx = mv[0] / 2;
            let my = mv[1] / 2;
            let dst = (y / 2 - off_mb * 8) * cw + x / 2;
            predict_plane(
                self.frame.plane_mut(1),
                dst,
                cw,
                reference.plane(1),
                0,
                cw,
                (x / 2) as i32,
                (y / 2) as i32,
                cw,
                ch,
                mx,
                my,
                8,
                8,
                avg,
            );
            predict_plane(
                self.frame.plane_mut(2),
                dst,
                cw,
                reference.plane(2),
                0,
                cw,
                (x / 2) as i32,
                (y / 2) as i32,
                cw,
                ch,
                mx,
                my,
                8,
                8,
                avg,
            );
        } else {
            let mx = mv[0] / 2;
            let dst = (y - off_mb * 16) * cw + x / 2;
            for plane in 1..3 {
                predict_plane(
                    self.frame.plane_mut(plane),
                    dst,
                    cw,
                    reference.plane(plane),
                    0,
                    cw,
                    (x / 2) as i32,
                    y as i32,
                    cw,
                    ch,
                    mx,
                    mv[1],
                    8,
                    16,
                    avg,
                );
            }
        }
    }

    /// One field prediction. `luma_field_y` is the top of the block in luma field lines.
    #[allow(clippy::too_many_arguments)]
    fn mc_field(
        &mut self,
        reference: &Frame,
        x: usize,
        luma_field_y: usize,
        parity: u8,
        select: u8,
        mv: [i32; 2],
        h: usize,
        avg: bool,
    ) {
        let stride = self.frame.width;
        let cw = self.frame.cwidth;
        let (width, height, cheight, format) = (
            self.frame.width,
            self.frame.height,
            self.frame.cheight,
            self.frame.chroma_format,
        );
        let off_mb = self.frame.row_offset_mb;
        let dst = ((luma_field_y - off_mb * 8) * 2 + parity as usize) * stride + x;
        if dst + (h.saturating_sub(1)) * 2 * stride + 16 > self.frame.y.len() {
            return;
        }
        predict_plane(
            self.frame.plane_mut(0),
            dst,
            2 * stride,
            reference.plane(0),
            select as usize * stride,
            2 * stride,
            x as i32,
            luma_field_y as i32,
            width,
            height / 2,
            mv[0],
            mv[1],
            16,
            h,
            avg,
        );
        if format == 1 {
            let mx = mv[0] / 2;
            let my = mv[1] / 2;
            let dst = (luma_field_y - off_mb * 8 + parity as usize) * cw + x / 2;
            let hc = h / 2;
            for plane in 1..3 {
                predict_plane(
                    self.frame.plane_mut(plane),
                    dst,
                    2 * cw,
                    reference.plane(plane),
                    select as usize * cw,
                    2 * cw,
                    (x / 2) as i32,
                    (luma_field_y / 2) as i32,
                    cw,
                    cheight / 2,
                    mx,
                    my,
                    8,
                    hc,
                    avg,
                );
            }
        } else {
            let mx = mv[0] / 2;
            let dst = ((luma_field_y - off_mb * 8) * 2 + parity as usize) * cw + x / 2;
            for plane in 1..3 {
                predict_plane(
                    self.frame.plane_mut(plane),
                    dst,
                    2 * cw,
                    reference.plane(plane),
                    select as usize * cw,
                    2 * cw,
                    (x / 2) as i32,
                    luma_field_y as i32,
                    cw,
                    cheight / 2,
                    mx,
                    mv[1],
                    8,
                    h,
                    avg,
                );
            }
        }
    }
}

fn block_destination(
    frame: &Frame,
    pic: &Picture,
    seq: &Seq,
    mb_x: usize,
    mb_y: usize,
    interlaced: bool,
    index: usize,
) -> (usize, usize, usize) {
    let x = mb_x * 16;
    let y = (mb_y - frame.row_offset_mb) * 16;
    let field_pic = pic.structure != 3;
    let parity = if field_pic {
        (pic.structure - 1) as usize
    } else {
        0
    };
    let field_row = (mb_y - frame.row_offset_mb) >> 1;
    if index < 4 {
        let stride = frame.width;
        let bx = x + (index & 1) * 8;
        if field_pic {
            (
                0,
                (field_row * 32 + parity) * stride + bx + if index >= 2 { 16 * stride } else { 0 },
                2 * stride,
            )
        } else if interlaced {
            (
                0,
                y * stride + bx + if index >= 2 { stride } else { 0 },
                2 * stride,
            )
        } else {
            (
                0,
                y * stride + bx + if index >= 2 { 8 * stride } else { 0 },
                stride,
            )
        }
    } else if seq.chroma_format == 1 {
        let stride = frame.cwidth;
        let plane = if index == 4 { 1 } else { 2 };
        if field_pic {
            (
                plane,
                (field_row * 16 + parity) * stride + x / 2,
                2 * stride,
            )
        } else {
            // Chroma is not split by field parity: the 4:2:0 chroma block always
            // covers eight consecutive chroma lines, even with interlaced DCT.
            (plane, (y / 2) * stride + x / 2, stride)
        }
    } else {
        let stride = frame.cwidth;
        let vertical = (index - 4) / 2;
        let plane = if index.is_multiple_of(2) { 1 } else { 2 };
        if field_pic {
            (
                plane,
                (field_row * 32 + parity) * stride + x / 2 + vertical * 16 * stride,
                2 * stride,
            )
        } else if interlaced {
            (plane, y * stride + x / 2 + vertical * stride, 2 * stride)
        } else {
            (plane, y * stride + x / 2 + vertical * 8 * stride, stride)
        }
    }
}

/// Bilinear prediction from a reference sample grid into the destination grid.
#[allow(clippy::too_many_arguments)]
fn predict_plane(
    dst: &mut [u8],
    dst_off: usize,
    dst_step: usize,
    src: &[u8],
    src_base: usize,
    src_step: usize,
    src_x: i32,
    src_y: i32,
    src_w: usize,
    src_h: usize,
    mvx: i32,
    mvy: i32,
    w: usize,
    h: usize,
    avg: bool,
) {
    if w == 0 || h == 0 {
        return;
    }
    let fx = mvx & 1;
    let fy = mvy & 1;
    let sx = src_x + (mvx >> 1);
    let sy = src_y + (mvy >> 1);
    let in_x = sx >= 0 && sx as usize + w + fx as usize <= src_w;
    let in_y = sy >= 0 && sy as usize + h + fy as usize <= src_h;
    let dst_end = dst_off + (h - 1) * dst_step + w;
    if in_x && in_y && dst_end <= dst.len() {
        let src_end = src_base
            + (sy as usize + h - 1 + fy as usize) * src_step
            + (sx as usize + w - 1 + fx as usize);
        if src_end >= src.len() {
            return;
        }
        // The common case: the whole block is inside both surfaces, so no edge
        // clamping is needed and each row is a flat slice.
        for j in 0..h {
            let s0 = src_base + (sy as usize + j) * src_step + sx as usize;
            let s1 = s0 + fy as usize * src_step;
            let d0 = dst_off + j * dst_step;
            let d = &mut dst[d0..d0 + w];
            if !avg {
                match (fx, fy) {
                    (0, 0) => d.copy_from_slice(&src[s0..s0 + w]),
                    (1, 0) => {
                        for i in 0..w {
                            d[i] = ((u16::from(src[s0 + i]) + u16::from(src[s0 + i + 1]) + 1) >> 1)
                                as u8;
                        }
                    }
                    (0, 1) => {
                        for i in 0..w {
                            d[i] =
                                ((u16::from(src[s0 + i]) + u16::from(src[s1 + i]) + 1) >> 1) as u8;
                        }
                    }
                    _ => {
                        for i in 0..w {
                            d[i] = ((u16::from(src[s0 + i])
                                + u16::from(src[s0 + i + 1])
                                + u16::from(src[s1 + i])
                                + u16::from(src[s1 + i + 1])
                                + 2)
                                >> 2) as u8;
                        }
                    }
                }
            } else {
                match (fx, fy) {
                    (0, 0) => {
                        for i in 0..w {
                            d[i] = ((u16::from(d[i]) + u16::from(src[s0 + i]) + 1) >> 1) as u8;
                        }
                    }
                    (1, 0) => {
                        for i in 0..w {
                            let v = (u16::from(src[s0 + i]) + u16::from(src[s0 + i + 1]) + 1) >> 1;
                            d[i] = ((u16::from(d[i]) + v + 1) >> 1) as u8;
                        }
                    }
                    (0, 1) => {
                        for i in 0..w {
                            let v = (u16::from(src[s0 + i]) + u16::from(src[s1 + i]) + 1) >> 1;
                            d[i] = ((u16::from(d[i]) + v + 1) >> 1) as u8;
                        }
                    }
                    _ => {
                        for i in 0..w {
                            let v = (u16::from(src[s0 + i])
                                + u16::from(src[s0 + i + 1])
                                + u16::from(src[s1 + i])
                                + u16::from(src[s1 + i + 1])
                                + 2)
                                >> 2;
                            d[i] = ((u16::from(d[i]) + v + 1) >> 1) as u8;
                        }
                    }
                }
            }
        }
        return;
    }

    let max_x = src_w.saturating_sub(1) as i32;
    let max_y = src_h.saturating_sub(1) as i32;
    let mut ix0 = [0usize; 16];
    let mut ix1 = [0usize; 16];
    let narrow = w <= ix0.len();
    if narrow {
        for i in 0..w {
            ix0[i] = (sx + i as i32).clamp(0, max_x) as usize;
            ix1[i] = (sx + i as i32 + fx).clamp(0, max_x) as usize;
        }
    }
    for j in 0..h {
        let y0 = (sy + j as i32).clamp(0, max_y) as usize;
        let y1 = (sy + j as i32 + fy).clamp(0, max_y) as usize;
        let row0 = src_base + y0 * src_step;
        let row1 = src_base + y1 * src_step;
        for i in 0..w {
            let (x0, x1) = if narrow {
                (ix0[i], ix1[i])
            } else {
                (
                    (sx + i as i32).clamp(0, max_x) as usize,
                    (sx + i as i32 + fx).clamp(0, max_x) as usize,
                )
            };
            let value = match (fx, fy) {
                (0, 0) => src[row0 + x0],
                (1, 0) => ((u16::from(src[row0 + x0]) + u16::from(src[row0 + x1]) + 1) >> 1) as u8,
                (0, 1) => ((u16::from(src[row0 + x0]) + u16::from(src[row1 + x0]) + 1) >> 1) as u8,
                _ => {
                    ((u16::from(src[row0 + x0])
                        + u16::from(src[row0 + x1])
                        + u16::from(src[row1 + x0])
                        + u16::from(src[row1 + x1])
                        + 2)
                        >> 2) as u8
                }
            };
            let at = dst_off + j * dst_step + i;
            if at >= dst.len() {
                return;
            }
            dst[at] = if avg {
                ((u16::from(dst[at]) + u16::from(value) + 1) >> 1) as u8
            } else {
                value
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_slice(
    data: &[u8],
    at: usize,
    code: u8,
    frame: &mut Frame,
    pic: &Picture,
    seq: &Seq,
    refs: &Refs<'_>,
    eof: bool,
) -> Option<usize> {
    let mut bits = Bits::at(data, at + 4);
    let vertical_extension = if seq.mpeg2 && seq.height > 2800 {
        bits.read(3)? as usize
    } else {
        0
    };
    let qscale = read_qscale(&mut bits, pic.q_scale_type).or(if eof { Some(1) } else { None })?;
    if bits.skip_one_stop_bytes().is_none() && !eof {
        return None;
    }

    let field_pic = pic.structure != 3;
    let mut mb_y = (code as usize - 1) + (vertical_extension << 7);
    if field_pic {
        mb_y = mb_y * 2 + usize::from(pic.structure == 2);
    }
    if mb_y < frame.row_offset_mb || mb_y >= frame.band_mb_end {
        if frame.row_offset_mb == 0 && frame.band_mb_end == seq.mb_height && mb_y >= seq.mb_height {
            return Some(bits.bit_pos().saturating_sub(1) / 8);
        }
        return None;
    }

    let first = read_increment(&mut bits)?;
    let mut mb_x = match first {
        Increment::Value(value) => value as usize,
        Increment::End => return Some(bits.bit_pos().saturating_sub(1) / 8),
    };
    if mb_x >= seq.mb_width {
        return None;
    }

    let band_mb_end = frame.band_mb_end;
    let mut slice = Slice {
        bits,
        frame,
        pic,
        seq,
        refs,
        qscale,
        last_dc: [128 << pic.intra_dc_precision; 3],
        last_mv: [[[0; 2]; 2]; 2],
        state: MbState::default(),
    };
    let mut skip = 0u32;
    let row_step = if field_pic { 2 } else { 1 };
    loop {
        if mb_y >= band_mb_end {
            return None;
        }
        let normal = skip == 0;
        if normal {
            slice.decode_mb(mb_x, mb_y)?;
        } else {
            slice.skipped(mb_x, mb_y)?;
            skip -= 1;
        }
        let q_idx = (mb_y - slice.frame.row_offset_mb) * seq.mb_width + mb_x;
        if let Some(slot) = slice.frame.mb_qscale.get_mut(q_idx) {
            *slot = slice.qscale.clamp(1, 112) as u8;
        }
        mb_x += 1;
        if mb_x >= seq.mb_width {
            mb_x = 0;
            mb_y += row_step;
            if mb_y >= seq.mb_height && band_mb_end == seq.mb_height {
                break;
            }
        }
        if normal {
            match read_increment(&mut slice.bits) {
                Some(Increment::Value(value)) => skip = value,
                Some(Increment::End) => break,
                None => {
                    return None;
                }
            }
        }
    }
    Some(slice.bits.bit_pos().saturating_sub(1) / 8)
}

#[cfg(test)]
mod malformed_dc_tests {
    use super::*;

    #[test]
    fn mpeg1_dc_scale_overflow_is_rejected() {
        let mut bits = Bits::at(&[0b1001_0000], 0); // DC size zero, then EOB.
        let mut block = [0; 64];
        let mut dc = [i32::MAX; 3];
        assert!(
            decode_intra_block(
                &mut bits,
                &mut block,
                0,
                2,
                &Picture::new(),
                &Seq::new(),
                &mut dc
            )
            .is_none()
        );
    }
    #[test]
    fn dc_predictor_overflow_is_rejected() {
        let mut bits = Bits::at(&[0b0011_0000], 0); // DC size one, +1, then EOB.
        let mut block = [0; 64];
        let mut dc = [i32::MAX; 3];
        let mut seq = Seq::new();
        seq.mpeg2 = true;
        assert!(
            decode_intra_block(&mut bits, &mut block, 0, 2, &Picture::new(), &seq, &mut dc)
                .is_none()
        );
    }
}
