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
    /// Raw 3-bit field picture type (field pictures only).
    pub fptype: u8,
    pub rptfrm: Option<u8>,
    pub tff: bool,
    pub uvsamp: bool,
    pub rnd: bool,
    pub interpfrm: bool,
    pub second_field: bool,
    pub cur_field_type: u8,
    pub refdist: u32,
    pub bfraction: i32,
    pub frfd: u32,
    pub brfd: u32,
    pub numref: u8,
    pub reffield: bool,
    pub pqindex: u8,
    pub pq: u8,
    pub halfpq: bool,
    pub pquantizer: bool,
    pub mv_mode: Option<MvMode>,
    pub mv_mode2: Option<MvMode>,
    pub mvrange: u8,
    pub dmvrange: u8,
    pub k_x: u8,
    pub k_y: u8,
    pub range_x: i32,
    pub range_y: i32,
    pub ttmbf: bool,
    /// Frame-level transform type, as the TT_* value (8x8, 8x4, 4x8, 4x4).
    pub ttfrm: u8,
    pub mv_table_index: u8,
    pub cbptab: u8,
    pub mbmode_table: u8,
    pub imv_table: u8,
    pub icbp_table: u8,
    pub twomv_table: u8,
    pub fourmv_table: u8,
    pub fourmvswitch: bool,
    pub intcomp: bool,
    pub intcompfield: u8,
    pub lumscale: i32,
    pub lumshift: i32,
    pub lumscale2: i32,
    pub lumshift2: i32,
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
    pub forward: Option<Bitplane>,
    pub dquantfrm: bool,
    pub dqprofile: u8,
    pub dqsbedge: u8,
    pub dqbilevel: bool,
    pub altpq: u8,
}

impl AdvancedFrameHeader {
    /// Index into the transform VLC tables (SMPTE 421M 7.1.3.11).
    pub fn tt_index(&self) -> usize {
        usize::from(self.pq > 4) + usize::from(self.pq > 12)
    }

    /// Derive the B-field interpolation distances from the current reference
    /// distance and the picture's B fraction.
    pub fn set_refdist(&mut self, refdist: u32) {
        self.refdist = refdist;
        if self.bfraction > 0 {
            let frfd = ((self.bfraction * refdist as i32) >> 8) as u32;
            self.frfd = frfd;
            self.brfd = refdist.saturating_sub(frfd + 1);
        }
    }
}

fn decode210(br: &mut BitReader) -> Result<u8> {
    if br.read_bool()? {
        Ok(0)
    } else {
        Ok(2 - u8::from(br.read_bool()?))
    }
}

fn read_bfraction(br: &mut BitReader) -> Result<i32> {
    let mut index = br.read(3)?;
    if index == 7 {
        index = 7 + br.read(4)?;
    }
    if index >= 21 {
        return Err(invalid("invalid B fraction"));
    }
    Ok(crate::interlacedata::bfraction_lut[index as usize] as i32)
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

    /// Geometry of one field: half of the (even-aligned) macroblock rows.
    pub fn for_field(width: u32, height: u32) -> Self {
        let rows = (height as usize).div_ceil(16);
        Self {
            width: (width as usize).div_ceil(16),
            height: (rows + (rows & 1)) / 2,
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
pub fn parse_advanced_frame_header(
    payload: &[u8],
    sequence: &SequenceHeader,
    entry: &EntryPoint,
) -> Result<AdvancedFrameHeader> {
    let unescaped = crate::unescape(payload);
    parse_advanced_frame_header_at(&unescaped, 0, sequence, entry)
}

/// Parse the header of the second field of a field-interlaced picture.
///
/// VC-1 repeats only the common picture fields in the second field header;
/// the frame coding mode, picture type and reference distance come from the
/// first field.
pub fn parse_advanced_field_header(
    payload: &[u8],
    bit_offset: usize,
    sequence: &SequenceHeader,
    entry: &EntryPoint,
    first: &AdvancedFrameHeader,
) -> Result<AdvancedFrameHeader> {
    let unescaped = crate::unescape(payload);
    parse_frame_header_inner(&unescaped, bit_offset, sequence, entry, Some(first))
}

/// Parse an Advanced-profile frame header that does not start on a byte
/// boundary (a slice header after its 9-bit `mby_start` and flag bit).
pub fn parse_advanced_frame_header_at(
    payload: &[u8],
    bit_offset: usize,
    sequence: &SequenceHeader,
    entry: &EntryPoint,
) -> Result<AdvancedFrameHeader> {
    parse_frame_header_inner(payload, bit_offset, sequence, entry, None)
}

#[allow(
    clippy::collapsible_if,
    clippy::collapsible_match,
    clippy::match_like_matches_macro
)]
fn parse_frame_header_inner(
    payload: &[u8],
    bit_offset: usize,
    sequence: &SequenceHeader,
    entry: &EntryPoint,
    second: Option<&AdvancedFrameHeader>,
) -> Result<AdvancedFrameHeader> {
    if sequence.profile != crate::PROFILE_ADVANCED {
        return Err(invalid("advanced frame header on a non-Advanced stream"));
    }
    let mut br = BitReader::new_at(payload, bit_offset)?;
    let mut fcm = FCM_PROGRESSIVE;
    let mut field_mode = false;
    let mut fptype = 0u8;
    let mut picture_type;
    let mut tff = true;
    let mut rptfrm = None;
    let rnd: bool;
    let mut uvsamp = false;
    let mut bfraction = 0i32;
    let mut cur_field_type = 0u8;
    let mut second_field = false;
    let mut interpfrm = false;
    let mut field_refdist = None;

    if let Some(first) = second {
        fcm = first.fcm;
        field_mode = first.field_mode;
        fptype = first.fptype;
        picture_type = if fptype & 4 != 0 {
            if fptype & 1 != 0 {
                PictureType::Bi
            } else {
                PictureType::B
            }
        } else if fptype & 1 != 0 {
            PictureType::P
        } else {
            PictureType::I
        };
        tff = first.tff;
        rptfrm = first.rptfrm;
        rnd = first.rnd;
        uvsamp = first.uvsamp;
        bfraction = first.bfraction;
        field_refdist = Some(first.refdist);
        second_field = true;
        cur_field_type = u8::from(!(tff ^ true));
    } else {
        if sequence.interlace {
            fcm = decode012(&mut br)?;
            field_mode = fcm == FCM_FIELD_INTERLACE;
        }
        if field_mode {
            fptype = br.read(3)? as u8;
            picture_type = if fptype & 4 != 0 {
                if fptype & 2 != 0 {
                    PictureType::Bi
                } else {
                    PictureType::B
                }
            } else if fptype & 2 != 0 {
                PictureType::P
            } else {
                PictureType::I
            };
        } else {
            picture_type = match get_unary_stop(&mut br, 0, 4)? {
                0 => PictureType::P,
                1 => PictureType::B,
                2 => PictureType::I,
                3 => PictureType::Bi,
                4 => PictureType::SkippedP,
                _ => return Err(invalid("invalid picture type")),
            };
        }
        if sequence.tfcntrflag {
            let _tfcntr = br.read(8)?;
        }
        if sequence.broadcast {
            if !sequence.interlace || sequence.psf {
                rptfrm = Some(br.read(2)? as u8);
            } else {
                tff = br.read_bool()?;
                let _rff = br.read_bool()?;
            }
        }
        if entry.panscan {
            return Err(Error::Unsupported(
                "vc1: pan-scan is not implemented".into(),
            ));
        }
        if picture_type == PictureType::SkippedP {
            return Ok(AdvancedFrameHeader::skipped(
                fcm,
                field_mode,
                br.bits_used(),
            ));
        }
        rnd = br.read_bool()?;
        if sequence.interlace {
            uvsamp = br.read_bool()?;
        }
        if field_mode {
            cur_field_type = u8::from(!(tff ^ false));
            let is_b = fptype & 4 != 0;
            if sequence.broadcast {
                // already read tff/rff above
            }
            if is_b {
                bfraction = read_bfraction(&mut br)?;
            } else if entry.refdist_flag {
                let mut refdist = br.read(2)?;
                if refdist == 3 {
                    refdist += get_unary_stop(&mut br, 0, 14)?;
                }
                if refdist > 16 {
                    return Err(invalid("invalid reference distance"));
                }
                field_refdist = Some(refdist);
            }
        } else {
            if fcm == FCM_PROGRESSIVE {
                if sequence.finterpflag {
                    interpfrm = br.read_bool()?;
                }
                if picture_type == PictureType::B {
                    bfraction = read_bfraction(&mut br)?;
                    if bfraction == 0 {
                        picture_type = PictureType::Bi;
                    }
                }
            }
        }
    }
    let _ = (fptype, uvsamp);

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
    if sequence.postprocflag {
        let _postproc = br.read(2)?;
    }
    let geometry = if field_mode {
        MbGeometry::for_field(entry.coded_width, entry.coded_height)
    } else {
        MbGeometry::new(entry.coded_width, entry.coded_height)
    };

    let mut header = AdvancedFrameHeader {
        fcm,
        field_mode,
        picture_type,
        fptype,
        rptfrm,
        tff,
        uvsamp,
        rnd,
        interpfrm,
        second_field,
        cur_field_type,
        refdist: field_refdist.unwrap_or(0),
        bfraction,
        frfd: second.map(|first| first.frfd).unwrap_or(0),
        brfd: second.map(|first| first.brfd).unwrap_or(0),
        numref: 0,
        reffield: false,
        pqindex,
        pq,
        halfpq,
        pquantizer,
        mv_mode: None,
        mv_mode2: None,
        mvrange: 0,
        dmvrange: 0,
        k_x: 0,
        k_y: 0,
        range_x: 0,
        range_y: 0,
        ttmbf: true,
        ttfrm: 0,
        mv_table_index: 0,
        cbptab: 0,
        mbmode_table: 0,
        imv_table: 0,
        icbp_table: 0,
        twomv_table: 0,
        fourmv_table: 0,
        fourmvswitch: false,
        intcomp: false,
        intcompfield: 3,
        lumscale: 32,
        lumshift: 0,
        lumscale2: 32,
        lumshift2: 0,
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
        forward: None,
        dquantfrm: false,
        dqprofile: 0,
        dqsbedge: 0,
        dqbilevel: false,
        altpq: 0,
    };

    match picture_type {
        PictureType::I | PictureType::Bi => {
            if fcm == FCM_FRAME_INTERLACE {
                header.fieldtx = Some(read_plane(&mut br, geometry)?);
            }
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
            if field_mode {
                header.numref = u8::from(br.read_bool()?);
                if header.numref == 0 {
                    header.reffield = br.read_bool()?;
                }
            }
            if entry.extended_mv {
                header.mvrange = get_unary_stop(&mut br, 0, 3)? as u8;
            }
            header.k_x = header.mvrange + 9 + (header.mvrange >> 1);
            header.k_y = header.mvrange + 8;
            header.range_x = 1 << (header.k_x - 1);
            header.range_y = 1 << (header.k_y - 1);
            if sequence.interlace {
                if entry.extended_dmv {
                    header.dmvrange = get_unary_stop(&mut br, 0, 3)? as u8;
                }
                if fcm == FCM_FRAME_INTERLACE {
                    header.fourmvswitch = br.read_bool()?;
                    header.intcomp = br.read_bool()?;
                    if header.intcomp {
                        header.lumscale = br.read(6)? as i32;
                        header.lumshift = br.read(6)? as i32;
                        header.lumscale2 = header.lumscale;
                        header.lumshift2 = header.lumshift;
                    }
                    header.skip = Some(read_plane(&mut br, geometry)?);
                    header.mbmode_table = br.read(2)? as u8;
                    header.imv_table = br.read(2)? as u8;
                    header.icbp_table = br.read(3)? as u8;
                    header.twomv_table = br.read(2)? as u8;
                    if header.fourmvswitch {
                        header.fourmv_table = br.read(2)? as u8;
                    }
                }
            }
            if fcm != FCM_FRAME_INTERLACE {
                let low_quant = usize::from(pq <= 12);
                let index = get_unary_stop(&mut br, 1, 4)? as usize;
                let mode = MV_PMODE_TABLE[low_quant][index.min(4)];
                header.mv_mode = Some(mode);
                if mode == MvMode::IntensityComp {
                    let index = get_unary_stop(&mut br, 1, 3)? as usize;
                    let mode2 = MV_PMODE_TABLE2[low_quant][index.min(3)];
                    header.mv_mode2 = Some(mode2);
                    if field_mode {
                        header.intcompfield = decode210(&mut br)? ^ 3;
                    }
                    header.lumscale = 32;
                    header.lumshift = 0;
                    header.lumscale2 = 32;
                    header.lumshift2 = 0;
                    if header.intcompfield & 1 != 0 {
                        header.lumscale = br.read(6)? as i32;
                        header.lumshift = br.read(6)? as i32;
                    }
                    if header.intcompfield & 2 != 0 && field_mode {
                        header.lumscale2 = br.read(6)? as i32;
                        header.lumshift2 = br.read(6)? as i32;
                    } else {
                        header.lumscale2 = header.lumscale;
                        header.lumshift2 = header.lumshift;
                    }
                }
            }
            if fcm == FCM_PROGRESSIVE {
                let mixed = header.mv_mode2 == Some(MvMode::MixedMv)
                    || header.mv_mode == Some(MvMode::MixedMv);
                if mixed {
                    header.mv_type = Some(read_plane(&mut br, geometry)?);
                }
                header.skip = Some(read_plane(&mut br, geometry)?);
                header.mv_table_index = br.read(2)? as u8;
                header.cbptab = br.read(2)? as u8;
            } else if fcm == FCM_FRAME_INTERLACE {
                // Quarter-pel and mixed-pel are both enabled.
            } else {
                header.mbmode_table = br.read(3)? as u8;
                header.imv_table = br.read(2 + header.numref as u32)? as u8;
                header.icbp_table = br.read(3)? as u8;
                let mixed = header.mv_mode2 == Some(MvMode::MixedMv)
                    || header.mv_mode == Some(MvMode::MixedMv);
                if mixed {
                    header.fourmv_table = br.read(2)? as u8;
                }
            }
            if entry.dquant != 0 {
                if entry.dquant != 2 {
                    header.dquantfrm = br.read_bool()?;
                    if !header.dquantfrm {
                        header.bits = br.bits_used();
                        return Ok(header);
                    }
                    header.dqprofile = br.read(2)? as u8;
                    match header.dqprofile {
                        1 | 2 => {
                            header.dqsbedge = br.read(2)? as u8;
                        }
                        3 => {
                            header.dqbilevel = br.read_bool()?;
                            if !header.dqbilevel {
                                header.halfpq = false;
                                header.bits = br.bits_used();
                                return Ok(header);
                            }
                        }
                        _ => {}
                    }
                }
                let pqdiff = br.read(3)?;
                header.altpq = if pqdiff == 7 {
                    br.read(5)? as u8
                } else {
                    (pq as u32 + pqdiff + 1).min(31) as u8
                };
            }
            if entry.vstransform {
                header.ttmbf = br.read_bool()?;
                if header.ttmbf {
                    header.ttfrm = [0u8, 3, 6, 7][br.read(2)? as usize];
                }
            }
        }
        PictureType::B => {
            if fcm == FCM_FRAME_INTERLACE {
                bfraction = read_bfraction(&mut br)?;
                if bfraction == 0 {
                    return Err(invalid("zero B fraction in an interlaced B picture"));
                }
                header.bfraction = bfraction;
            }
            if entry.extended_mv {
                header.mvrange = get_unary_stop(&mut br, 0, 3)? as u8;
            }
            header.k_x = header.mvrange + 9 + (header.mvrange >> 1);
            header.k_y = header.mvrange + 8;
            header.range_x = 1 << (header.k_x - 1);
            header.range_y = 1 << (header.k_y - 1);
            if field_mode {
                if entry.extended_dmv {
                    header.dmvrange = get_unary_stop(&mut br, 0, 3)? as u8;
                }
                let low_quant = usize::from(pq <= 12);
                let index = get_unary_stop(&mut br, 1, 3)? as usize;
                header.mv_mode = Some(MV_PMODE_TABLE2[low_quant][index.min(3)]);
                header.forward = Some(read_plane(&mut br, geometry)?);
                header.mbmode_table = br.read(3)? as u8;
                header.imv_table = br.read(3)? as u8;
                header.icbp_table = br.read(3)? as u8;
                if header.mv_mode == Some(MvMode::MixedMv) {
                    header.fourmv_table = br.read(2)? as u8;
                }
                header.numref = 1;
            } else if fcm == FCM_FRAME_INTERLACE {
                if entry.extended_dmv {
                    header.dmvrange = get_unary_stop(&mut br, 0, 3)? as u8;
                }
                let _intcomp = br.read_bool()?;
                header.direct = Some(read_plane(&mut br, geometry)?);
                header.skip = Some(read_plane(&mut br, geometry)?);
                header.mbmode_table = br.read(2)? as u8;
                header.imv_table = br.read(2)? as u8;
                header.icbp_table = br.read(3)? as u8;
                header.twomv_table = br.read(2)? as u8;
                header.fourmv_table = br.read(2)? as u8;
            } else {
                let mode = if br.read_bool()? {
                    MvMode::OneMv
                } else {
                    MvMode::HpelBilin
                };
                header.mv_mode = Some(mode);
                header.direct = Some(read_plane(&mut br, geometry)?);
                header.skip = Some(read_plane(&mut br, geometry)?);
                header.mv_table_index = br.read(2)? as u8;
                header.cbptab = br.read(2)? as u8;
            }
            if entry.dquant != 0 {
                if entry.dquant != 2 {
                    header.dquantfrm = br.read_bool()?;
                    if !header.dquantfrm {
                        header.bits = br.bits_used();
                        return Ok(header);
                    }
                    header.dqprofile = br.read(2)? as u8;
                    match header.dqprofile {
                        1 | 2 => {
                            header.dqsbedge = br.read(2)? as u8;
                        }
                        3 => {
                            header.dqbilevel = br.read_bool()?;
                            if !header.dqbilevel {
                                header.halfpq = false;
                                header.bits = br.bits_used();
                                return Ok(header);
                            }
                        }
                        _ => {}
                    }
                }
                let pqdiff = br.read(3)?;
                header.altpq = if pqdiff == 7 {
                    br.read(5)? as u8
                } else {
                    (pq as u32 + pqdiff + 1).min(31) as u8
                };
            }
            if entry.vstransform {
                header.ttmbf = br.read_bool()?;
                if header.ttmbf {
                    header.ttfrm = [0u8, 3, 6, 7][br.read(2)? as usize];
                }
            }
        }
        PictureType::SkippedP => unreachable!(),
    }
    // AC/DC syntax, shared by all picture types (SMPTE 421M 7.1.1).
    header.c_ac_table_index = decode012(&mut br)?;
    if matches!(picture_type, PictureType::I | PictureType::Bi) {
        header.y_ac_table_index = decode012(&mut br)?;
    } else if fcm != FCM_PROGRESSIVE {
        let quarter = match header.mv_mode {
            Some(MvMode::HpelBilin) | Some(MvMode::Hpel) => false,
            _ => true,
        };
        if !quarter {
            // Half-pel pictures double the MV range (4.11).
            header.range_x <<= 1;
            header.range_y <<= 1;
        }
    }
    header.dc_table_index = u8::from(br.read_bool()?);
    if matches!(picture_type, PictureType::I | PictureType::Bi) && entry.dquant != 0 {
        // I pictures also carry the VOP DQUANT syntax, after the DC syntax
        // (SMPTE 421M 7.1.1.33).
        if entry.dquant != 2 {
            header.dquantfrm = br.read_bool()?;
            if !header.dquantfrm {
                header.bits = br.bits_used();
                return Ok(header);
            }
            header.dqprofile = br.read(2)? as u8;
            match header.dqprofile {
                1 | 2 => header.dqsbedge = br.read(2)? as u8,
                3 => {
                    header.dqbilevel = br.read_bool()?;
                    if !header.dqbilevel {
                        header.halfpq = false;
                        header.bits = br.bits_used();
                        return Ok(header);
                    }
                }
                _ => {}
            }
        }
        let pqdiff = br.read(3)?;
        header.altpq = if pqdiff == 7 {
            br.read(5)? as u8
        } else {
            (pq as u32 + pqdiff + 1).min(31) as u8
        };
    }
    header.bits = br.bits_used();
    Ok(header)
}

impl AdvancedFrameHeader {
    fn skipped(fcm: u8, field_mode: bool, bits: usize) -> Self {
        Self {
            fcm,
            field_mode,
            picture_type: PictureType::SkippedP,
            fptype: 0,
            rptfrm: None,
            tff: true,
            uvsamp: false,
            rnd: false,
            interpfrm: false,
            second_field: false,
            cur_field_type: 0,
            refdist: 0,
            bfraction: 0,
            frfd: 0,
            brfd: 0,
            numref: 0,
            reffield: false,
            pqindex: 0,
            pq: 0,
            halfpq: false,
            pquantizer: false,
            mv_mode: None,
            mv_mode2: None,
            mvrange: 0,
            dmvrange: 0,
            k_x: 0,
            k_y: 0,
            range_x: 0,
            range_y: 0,
            ttmbf: true,
            ttfrm: 0,
            mv_table_index: 0,
            cbptab: 0,
            mbmode_table: 0,
            imv_table: 0,
            icbp_table: 0,
            twomv_table: 0,
            fourmv_table: 0,
            fourmvswitch: false,
            intcomp: false,
            intcompfield: 3,
            lumscale: 32,
            lumshift: 0,
            lumscale2: 32,
            lumshift2: 0,
            c_ac_table_index: 0,
            y_ac_table_index: 0,
            dc_table_index: 0,
            bits,
            acpred: None,
            condover: CONDOVER_NONE,
            over_flags: None,
            fieldtx: None,
            mv_type: None,
            skip: None,
            direct: None,
            forward: None,
            dquantfrm: false,
            dqprofile: 0,
            dqsbedge: 0,
            dqbilevel: false,
            altpq: 0,
        }
    }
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
