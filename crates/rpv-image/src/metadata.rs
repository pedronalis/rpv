//! Raw snapshots stay intact; only effective rendering parameters are resolved.
use crate::{
    ChromaLocation, ColorSpec, Range,
    color::{FrameMetadata, Origin, Tagged},
};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorPresence {
    pub matrix: bool,
    pub primaries: bool,
    pub transfer: bool,
    pub range: bool,
    pub chroma_location: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorOrigins {
    pub matrix: Origin,
    pub primaries: Origin,
    pub transfer: Origin,
    pub range: Origin,
    pub chroma_location: Origin,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resolved {
    pub metadata: FrameMetadata,
    pub origins: ColorOrigins,
    pub hdr_origins: HdrOrigins,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HdrOrigins {
    pub primaries: Option<Origin>,
    pub white: Option<Origin>,
    pub max_luminance: Option<Origin>,
    pub min_luminance: Option<Origin>,
    pub max_cll: Option<Origin>,
    pub max_fall: Option<Origin>,
}
impl FrameMetadata {
    pub fn unspecified(depth: u8) -> Self {
        Self {
            color: Tagged {
                value: ColorSpec {
                    matrix: 2,
                    primaries: 2,
                    transfer: 2,
                    range: Range::Limited,
                    chroma_location: None,
                    bit_depth: depth,
                },
                origin: Origin::Preset,
            },
            presence: ColorPresence::default(),
            mastering: None,
            light: None,
        }
    }
    pub fn declared(color: ColorSpec, origin: Origin) -> Self {
        Self {
            presence: ColorPresence {
                matrix: true,
                primaries: true,
                transfer: true,
                range: true,
                chroma_location: color.chroma_location.is_some(),
            },
            color: Tagged {
                value: color,
                origin,
            },
            mastering: None,
            light: None,
        }
    }
}
/// A bit depth alone supplies no HDR signal. Depth always comes from the planes.
pub fn resolve(
    decoded: &FrameMetadata,
    container: Option<&FrameMetadata>,
    depth: u8,
    preset: ColorSpec,
) -> Resolved {
    let empty = FrameMetadata::unspecified(depth);
    let container = container.unwrap_or(&empty);
    let d = decoded.color.value;
    let c = container.color.value;
    let pick = |field: fn(&ColorPresence) -> bool, value: fn(ColorSpec) -> u16, preset| {
        if field(&decoded.presence) && value(d) != 2 {
            (value(d), decoded.color.origin)
        } else if field(&container.presence) && value(c) != 2 {
            (value(c), container.color.origin)
        } else {
            (preset, Origin::Preset)
        }
    };
    let (matrix, mo) = pick(|p| p.matrix, |v| v.matrix, preset.matrix);
    let (primaries, po) = pick(|p| p.primaries, |v| v.primaries, preset.primaries);
    let (transfer, to) = pick(|p| p.transfer, |v| v.transfer, preset.transfer);
    let (range, ro) = if decoded.presence.range {
        (d.range, decoded.color.origin)
    } else if container.presence.range {
        (c.range, container.color.origin)
    } else {
        (preset.range, Origin::Preset)
    };
    let (chroma_location, co) = if decoded.presence.chroma_location && d.chroma_location.is_some() {
        (d.chroma_location, decoded.color.origin)
    } else if container.presence.chroma_location && c.chroma_location.is_some() {
        (c.chroma_location, container.color.origin)
    } else {
        (preset.chroma_location, Origin::Preset)
    };
    let mut metadata = FrameMetadata::declared(
        ColorSpec {
            matrix,
            primaries,
            transfer,
            range,
            chroma_location,
            bit_depth: depth,
        },
        decoded.color.origin,
    );
    let dm = decoded.mastering;
    let cm = container.mastering;
    let dl = decoded.light;
    let cl = container.light;
    fn field<T: Copy>(
        a: Option<(Option<T>, Origin)>,
        b: Option<(Option<T>, Origin)>,
    ) -> (Option<T>, Option<Origin>) {
        if let Some((Some(v), origin)) = a {
            (Some(v), Some(origin))
        } else if let Some((Some(v), origin)) = b {
            (Some(v), Some(origin))
        } else {
            (None, None)
        }
    }
    let (mp, mpo) = field(
        dm.map(|t| (t.value.primaries, t.origin)),
        cm.map(|t| (t.value.primaries, t.origin)),
    );
    let (mw, mwo) = field(
        dm.map(|t| (t.value.white, t.origin)),
        cm.map(|t| (t.value.white, t.origin)),
    );
    let (mx, mxo) = field(
        dm.map(|t| (t.value.max_luminance, t.origin)),
        cm.map(|t| (t.value.max_luminance, t.origin)),
    );
    let (mn, mno) = field(
        dm.map(|t| (t.value.min_luminance, t.origin)),
        cm.map(|t| (t.value.min_luminance, t.origin)),
    );
    if mp.is_some() || mw.is_some() || mx.is_some() || mn.is_some() {
        metadata.mastering = Some(Tagged {
            value: crate::color::MasteringDisplay {
                primaries: mp,
                white: mw,
                max_luminance: mx,
                min_luminance: mn,
            },
            origin: mxo.or(mpo).or(mwo).or(mno).unwrap(),
        });
    }
    let (cll, cllo) = field(
        dl.map(|t| (t.value.max_cll, t.origin)),
        cl.map(|t| (t.value.max_cll, t.origin)),
    );
    let (fall, fallo) = field(
        dl.map(|t| (t.value.max_fall, t.origin)),
        cl.map(|t| (t.value.max_fall, t.origin)),
    );
    if cll.is_some() || fall.is_some() {
        metadata.light = Some(Tagged {
            value: crate::color::ContentLight {
                max_cll: cll,
                max_fall: fall,
            },
            origin: cllo.or(fallo).unwrap(),
        });
    }
    Resolved {
        metadata,
        origins: ColorOrigins {
            matrix: mo,
            primaries: po,
            transfer: to,
            range: ro,
            chroma_location: co,
        },
        hdr_origins: HdrOrigins {
            primaries: mpo,
            white: mwo,
            max_luminance: mxo,
            min_luminance: mno,
            max_cll: cllo,
            max_fall: fallo,
        },
    }
}
pub fn sdr_preset(depth: u8) -> ColorSpec {
    sdr_preset_for(depth, 720)
}
pub fn sdr_preset_for(depth: u8, height: u32) -> ColorSpec {
    let code = if height > 0 && height <= 576 { 6 } else { 1 };
    ColorSpec {
        matrix: code,
        primaries: code,
        transfer: code,
        range: Range::Limited,
        chroma_location: Some(ChromaLocation::Left),
        bit_depth: depth,
    }
}
