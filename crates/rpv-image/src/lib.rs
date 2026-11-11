//! Bounded, CPU-only image references and GPU parameter generation.
pub mod color;
pub mod filter;
pub mod metadata;
pub mod noise;
pub mod tone;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported { field: &'static str, code: u16 },
    Invalid(&'static str),
    Limit(&'static str),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Full,
    Limited,
}

/// H.264/H.265 chroma sample location numbers, in luma sample coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromaLocation {
    Left,
    Center,
    TopLeft,
    Top,
    BottomLeft,
    Bottom,
    Unknown(u16),
}
impl ChromaLocation {
    pub fn offset(self, subsampling: [u8; 2]) -> Result<[f64; 2]> {
        if subsampling.iter().any(|&s| s > 1) {
            return Err(Error::Unsupported {
                field: "subsampling",
                code: 2,
            });
        }
        let (x, y) = match self {
            Self::Left => (0.0, 0.5),
            Self::Center => (0.5, 0.5),
            Self::TopLeft => (0.0, 0.0),
            Self::Top => (0.5, 0.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::Bottom => (0.5, 1.0),
            Self::Unknown(code) => {
                return Err(Error::Unsupported {
                    field: "chroma_location",
                    code,
                });
            }
        };
        Ok([
            if subsampling[0] == 0 { 0.0 } else { x },
            if subsampling[1] == 0 { 0.0 } else { y },
        ])
    }
}

/// Original H.273 codes, including unspecified/reserved values, are never inferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorSpec {
    pub matrix: u16,
    pub primaries: u16,
    pub transfer: u16,
    pub range: Range,
    pub chroma_location: Option<ChromaLocation>,
    pub bit_depth: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputTransfer {
    H273(u16),
    Bt1886,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub primaries: u16,
    pub transfer: OutputTransfer,
    pub black_nits: f64,
    pub peak_nits: f64,
    pub bit_depth: u8,
}
impl Target {
    pub fn sdr(peak_nits: f64) -> Self {
        Self {
            primaries: 1,
            transfer: OutputTransfer::Bt1886,
            black_nits: 0.0,
            peak_nits,
            bit_depth: 8,
        }
    }
    pub fn validate(self) -> Result<()> {
        if !(8..=16).contains(&self.bit_depth)
            || !self.black_nits.is_finite()
            || !self.peak_nits.is_finite()
            || self.black_nits < 0.0
            || self.peak_nits <= self.black_nits
            || self.peak_nits > 10000.0
        {
            return Err(Error::Invalid("target"));
        }
        color::validate_primaries(self.primaries)?;
        if let OutputTransfer::H273(code) = self.transfer {
            color::validate_transfer(code)?;
            if code == 18 && (!(400.0..=2000.0).contains(&self.peak_nits) || self.black_nits != 0.0)
            {
                return Err(Error::Invalid(
                    "HLG requires 400..2000 nits and zero black; extended gamma/black lift unsupported",
                ));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Bilinear,
    CatmullRom,
    Lanczos3,
    /// Polar (EWA) Lanczos, jinc-windowed jinc to the third zero. Not separable:
    /// separable consumers use [`Filter::separable`].
    EwaLanczos,
}
impl Filter {
    /// The separable kernel used wherever a polar filter cannot apply
    /// (one-axis scaling, 4:2:2/4:4:0 chroma).
    pub fn separable(self) -> Filter {
        match self {
            Filter::EwaLanczos => Filter::CatmullRom,
            other => other,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMap {
    Bt2390,
    Spline,
}
/// What the tone curve is applied to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneDomain {
    /// Each linear channel independently (shifts hue and saturation of highlights).
    Channel,
    /// Linear luminance; channels keep their ratios above target black.
    Luminance,
}
/// How colors outside the target gamut are brought inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamutMapping {
    /// Negative/overrange channels are clipped at encoding.
    Clip,
    /// Soft, hue-preserving compression toward the neutral axis at constant luminance.
    Perceptual,
}
