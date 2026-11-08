//! Advanced-profile frame header and coded bitplanes.
//!
//! This is the frame layer of SMPTE 421M §7.1. It reads everything that sits
//! before the macroblock layer: picture type, frame-level quantizer, motion
//! compensation mode and the coded bitplanes that drive the macroblock loop.
//! The macroblock and block layers are the next stage and are not implemented
//! yet.

use crate::bitplane::{self, Bitplane, Imode};
use crate::bits::BitReader;
use crate::{EntryPoint, PictureType, SequenceHeader, invalid};
use rpv_core::{Error, Result};

/// Frame coding mode.
pub const FCM_PROGRESSIVE: u8 = 0;
pub const FCM_FRAME_INTERLACE: u8 = 1;
pub const FCM_FIELD_INTERLACE: u8 = 2;

/// Conditional overlap values.
pub const CONDOVER_NONE: u8 = 0;
pub const CONDOVER_ALL: u8 = 1;
pub const CONDOVER_SELECT: u8 = 2;

/// Motion compensation mode for progressive frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MvMode {
    HpelBilin,
    OneMv,
    Hpel,
    MixedMv,
    IntensityComp,
}

/// Quantizer table from the specification (§7.1.1.32).
const PQUANT_TABLE: [[u8; 32]; 2] = [
    [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
        23, 24, 25, 27, 29, 31,
    ],
    [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31,
    ],
];

/// Motion compensation mode tables (`lowquant` selects the row).
const MV_PMODE_TABLE: [[MvMode; 5]; 2] = [
    [
        MvMode::HpelBilin,
        MvMode::OneMv,
        MvMode::Hpel,
        MvMode::IntensityComp,
        MvMode::MixedMv,
    ],
    [
        MvMode::OneMv,
        MvMode::MixedMv,
        MvMode::Hpel,
        MvMode::IntensityComp,
        MvMode::HpelBilin,
    ],
];

/// Second motion compensation mode, used after intensity compensation.
const MV_PMODE_TABLE2: [[MvMode; 4]; 2] = [
    [
        MvMode::HpelBilin,
        MvMode::OneMv,
        MvMode::Hpel,
        MvMode::MixedMv,
    ],
    [
        MvMode::OneMv,
        MvMode::MixedMv,
        MvMode::Hpel,
        MvMode::HpelBilin,
    ],
];

fn get_unary_stop(br: &mut BitReader, stop: u32, len: u32) -> Result<u32> {
    let mut count = 0;
    while count < len && u32::from(br.read_bool()?) != stop {
        count += 1;
    }
    Ok(count)
}

fn decode012(br: &mut BitReader) -> Result<u8> {
    if !br.read_bool()? {
        Ok(0)
    } else {
        Ok(br.read(1)? as u8 + 1)
    }
}

/// A decoded frame header with the planes that follow it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvancedFrameHeader {
    pub fcm: u8,
    pub field_mode: bool,
    pub picture_type: PictureType,
    pub rptfrm: Option<u8>,
    pub rnd: bool,
    pub interpfrm: bool,
    pub pqindex: u8,
    pub pq: u8,
    pub halfpq: bool,
    pub pquantizer: bool,
    pub mv_mode: Option<MvMode>,
    pub mv_mode2: Option<MvMode>,
    pub mvrange: u8,
    pub k_x: u8,
    pub k_y: u8,
    pub ttmbf: bool,
    /// Frame-level transform type, as the TT_* value (8x8, 8x4, 4x8, 4x4).
    pub ttfrm: u8,
    pub mv_table_index: u8,
    pub cbptab: u8,
    pub c_ac_table_index: u8,
    pub y_ac_table_index: u8,
    pub dc_table_index: u8,
    /// Number of payload bits consumed by the header and its planes.
    pub bits: usize,
    pub acpred: Option<Bitplane>,
    pub condover: u8,
    pub over_flags: Option<Bitplane>,
    pub fieldtx: Option<Bitplane>,
    pub mv_type: Option<Bitplane>,
    pub skip: Option<Bitplane>,
    pub direct: Option<Bitplane>,
    pub dquantfrm: bool,
}

impl AdvancedFrameHeader {
    /// Index into the transform VLC tables (SMPTE 421M 7.1.3.11).
    pub fn tt_index(&self) -> usize {
        usize::from(self.pq > 4) + usize::from(self.pq > 12)
    }
}

/// Macroblock geometry of a coded frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MbGeometry {
    pub width: usize,
    pub height: usize,
}

impl MbGeometry {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: (width as usize).div_ceil(16),
            height: (height as usize).div_ceil(16),
        }
    }
}

fn plane_status(plane: &Bitplane) -> u8 {
    (plane.imode as u8) << 1 | u8::from(plane.invert)
}

/// Decode a plane and check that the decoder accepted the mode.
fn read_plane(br: &mut BitReader, geometry: MbGeometry) -> Result<Bitplane> {
    bitplane::decode(br, geometry.width, geometry.height)
}

/// Parse an Advanced-profile frame header and the bitplanes that follow it.
///
/// Only progressive frames and the common progressive features are accepted;
/// interlaced frame/field pictures return `Unsupported` because their
/// macroblock layer differs and is not implemented.
pub fn parse_advanced_frame_header(
    payload: &[u8],
    sequence: &SequenceHeader,
    entry: &EntryPoint,
) -> Result<AdvancedFrameHeader> {
    let unescaped = crate::unescape(payload);
    parse_advanced_frame_header_at(&unescaped, 0, sequence, entry)
}

/// Parse an Advanced-profile frame header that does not start on a byte
/// boundary (a slice header after its 9-bit `mby_start` and flag bit).
pub fn parse_advanced_frame_header_at(
    payload: &[u8],
    bit_offset: usize,
    sequence: &SequenceHeader,
    entry: &EntryPoint,
) -> Result<AdvancedFrameHeader> {
    if sequence.profile != crate::PROFILE_ADVANCED {
        return Err(invalid("advanced frame header on a non-Advanced stream"));
    }
    let mut br = BitReader::new_at(payload, bit_offset)?;
    let (fcm, field_mode) = if sequence.interlace {
        let fcm = decode012(&mut br)?;
        (fcm, fcm == FCM_FIELD_INTERLACE)
    } else {
        (FCM_PROGRESSIVE, false)
    };
    if fcm != FCM_PROGRESSIVE {
        return Err(Error::Unsupported(
            "vc1: interlaced frame headers are not implemented".into(),
        ));
    }
    let picture_type = match get_unary_stop(&mut br, 0, 4)? {
        0 => PictureType::P,
        1 => PictureType::B,
        2 => PictureType::I,
        3 => PictureType::Bi,
        4 => PictureType::SkippedP,
        _ => return Err(invalid("invalid picture type")),
    };
    if sequence.tfcntrflag {
        let _tfcntr = br.read(8)?;
    }
    let mut rptfrm = None;
    if sequence.broadcast {
        if !sequence.interlace || sequence.psf {
            rptfrm = Some(br.read(2)? as u8);
        } else {
            let _tff = br.read_bool()?;
            let _rff = br.read_bool()?;
        }
    }
    if entry.panscan {
        return Err(Error::Unsupported(
            "vc1: pan-scan is not implemented".into(),
        ));
    }
    if picture_type == PictureType::SkippedP {
        return Ok(AdvancedFrameHeader {
            fcm,
            field_mode,
            picture_type,
            rptfrm,
            rnd: false,
            interpfrm: false,
            pqindex: 0,
            pq: 0,
            halfpq: false,
            pquantizer: false,
            mv_mode: None,
            mv_mode2: None,
            mvrange: 0,
            k_x: 0,
            k_y: 0,
            ttmbf: true,
            ttfrm: 0,
            mv_table_index: 0,
            cbptab: 0,
            c_ac_table_index: 0,
            y_ac_table_index: 0,
            dc_table_index: 0,
            bits: br.bits_used(),
            acpred: None,
            condover: CONDOVER_NONE,
            over_flags: None,
            fieldtx: None,
            mv_type: None,
            skip: None,
            direct: None,
            dquantfrm: false,
        });
    }
    let rnd = br.read_bool()?;
    let interpfrm = if sequence.finterpflag {
        br.read_bool()?
    } else {
        false
    };
    let pqindex = br.read(5)? as u8;
    if pqindex == 0 {
        return Err(invalid("invalid frame quantizer"));
    }
    let pq = if entry.quantizer_mode == 0 {
        PQUANT_TABLE[0][pqindex as usize]
    } else {
        PQUANT_TABLE[1][pqindex as usize]
    };
    let halfpq = if pqindex < 9 { br.read_bool()? } else { false };
    let pquantizer = match entry.quantizer_mode {
        0 => pqindex < 9,
        2 => false,
        1 => br.read_bool()?,
        _ => true,
    };
    let geometry = MbGeometry::new(entry.coded_width, entry.coded_height);

    let mut header = AdvancedFrameHeader {
        fcm,
        field_mode,
        picture_type,
        rptfrm,
        rnd,
        interpfrm,
        pqindex,
        pq,
        halfpq,
        pquantizer,
        mv_mode: None,
        mv_mode2: None,
        mvrange: 0,
        k_x: 0,
        k_y: 0,
        ttmbf: true,
        ttfrm: 0,
        mv_table_index: 0,
        cbptab: 0,
        c_ac_table_index: 0,
        y_ac_table_index: 0,
        dc_table_index: 0,
        bits: 0,
        acpred: None,
        condover: CONDOVER_NONE,
        over_flags: None,
        fieldtx: None,
        mv_type: None,
        skip: None,
        direct: None,
        dquantfrm: false,
    };

    match picture_type {
        PictureType::I | PictureType::Bi => {
            let acpred = read_plane(&mut br, geometry)?;
            let _ = plane_status(&acpred);
            header.acpred = Some(acpred);
            if entry.overlap && pq <= 8 {
                header.condover = decode012(&mut br)?;
                if header.condover == CONDOVER_SELECT {
                    header.over_flags = Some(read_plane(&mut br, geometry)?);
                }
            }
        }
        PictureType::P => {
            if entry.extended_mv {
                header.mvrange = get_unary_stop(&mut br, 0, 3)? as u8;
            }
            header.k_x = header.mvrange + 9 + (header.mvrange >> 1);
            header.k_y = header.mvrange + 8;
            let low_quant = usize::from(pq <= 12);
            let index = get_unary_stop(&mut br, 1, 4)? as usize;
            let mode = MV_PMODE_TABLE[low_quant][index.min(4)];
            header.mv_mode = Some(mode);
            if mode == MvMode::IntensityComp {
                let index = get_unary_stop(&mut br, 1, 3)? as usize;
                let mode2 = MV_PMODE_TABLE2[low_quant][index.min(3)];
                header.mv_mode2 = Some(mode2);
                let _lumscale = br.read(6)? as u8;
                let _lumshift = br.read(6)? as u8;
            }
            let mixed =
                header.mv_mode2 == Some(MvMode::MixedMv) || header.mv_mode == Some(MvMode::MixedMv);
            let _ = mixed;
            if mode == MvMode::MixedMv
                || (mode == MvMode::IntensityComp && header.mv_mode2 == Some(MvMode::MixedMv))
            {
                header.mv_type = Some(read_plane(&mut br, geometry)?);
            }
            header.skip = Some(read_plane(&mut br, geometry)?);

            header.mv_table_index = br.read(2)? as u8;
            header.cbptab = br.read(2)? as u8;
            if entry.dquant != 0 {
                // VOP dquant: frame-level flag, profile, edges and the
                // alternate quantizer, as in §7.1.1.35.
                if entry.dquant != 2 {
                    header.dquantfrm = br.read_bool()?;
                    if !header.dquantfrm {
                        header.bits = br.bits_used();
                        return Ok(header);
                    }
                    let profile = br.read(2)?;
                    match profile {
                        1 | 2 => {
                            let _edge = br.read(2)?;
                        }
                        3 => {
                            if br.read_bool()? {
                                // fall through to the alternate quantizer
                            } else {
                                header.bits = br.bits_used();
                                return Ok(header);
                            }
                        }
                        _ => {}
                    }
                }
                let pqdiff = br.read(3)?;
                if pqdiff == 7 {
                    let _altpq = br.read(5)?;
                } else {
                    let _altpq = pq as u32 + pqdiff + 1;
                }
            }
            if entry.vstransform {
                header.ttmbf = br.read_bool()?;
                if header.ttmbf {
                    // 8x8, 8x4, 4x8, 4x4 map to the TT_* values.
                    header.ttfrm = [0u8, 3, 6, 7][br.read(2)? as usize];
                }
            }
        }
        PictureType::B => {
            return Err(Error::Unsupported(
                "vc1: B-frame headers are not implemented".into(),
            ));
        }
        PictureType::SkippedP => unreachable!(),
    }
    // AC/DC syntax, shared by all picture types (SMPTE 421M 7.1.1).
    header.c_ac_table_index = decode012(&mut br)?;
    if matches!(picture_type, PictureType::I | PictureType::Bi) {
        header.y_ac_table_index = decode012(&mut br)?;
    }
    header.dc_table_index = u8::from(br.read_bool()?);
    header.bits = br.bits_used();
    Ok(header)
}

/// Plane mode as the reference reports it: `(imode, invert)`.
pub fn plane_mode(plane: &Bitplane) -> (u8, bool) {
    (plane.imode as u8, plane.invert)
}

/// Convenience for tests: the raw `(imode << 1) | invert` status word.
pub fn plane_status_word(plane: &Bitplane) -> u8 {
    plane.imode as u8 * 2 + u8::from(plane.invert)
}

/// The plane mode names accepted by this module.
pub fn imode_name(imode: Imode) -> &'static str {
    match imode {
        Imode::Raw => "RAW",
        Imode::Diff2 => "DIFF2",
        Imode::Norm2 => "NORM2",
        Imode::Diff6 => "DIFF6",
        Imode::Norm6 => "NORM6",
        Imode::RowSkip => "ROWSKIP",
        Imode::ColSkip => "COLSKIP",
    }
}
