//! Metadata snapshots travel with the decoded picture through reorder and copies.
use crate::{ColorInfo, PixelFormat};
pub use rpv_image::restore::level::Codec as CleanupCodec;
pub use rpv_image::{ChromaLocation, Range};
pub use rpv_image::{
    color::{ContentLight, FrameMetadata, MasteringDisplay, Origin, Tagged},
    metadata::{ColorPresence, Resolved},
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoMetadata {
    pub decoded: FrameMetadata,
    pub container: Option<FrameMetadata>,
    /// This decoded picture already carries the AV1 bitstream grain.
    pub stream_grain: bool,
    /// Luma quantizer step read from this picture, never inferred from bitrate.
    pub quantizer: Option<rpv_image::restore::level::Quantizer>,
    /// The decoder's stream codec for cleanup, independent of optional picture quantizers.
    pub cleanup_codec: Option<CleanupCodec>,
    /// Picture shape (width:height) the container declares for non-square pixels;
    /// None draws the stored pixels square.
    pub display_shape: Option<[u32; 2]>,
}
impl VideoMetadata {
    pub fn decoded(color: ColorInfo, depth: u8) -> Self {
        Self {
            decoded: FrameMetadata::declared(
                rpv_image::ColorSpec {
                    matrix: u16::from(color.matrix),
                    primaries: u16::from(color.primaries),
                    transfer: u16::from(color.transfer),
                    range: if color.full_range {
                        rpv_image::Range::Full
                    } else {
                        rpv_image::Range::Limited
                    },
                    chroma_location: None,
                    bit_depth: depth,
                },
                Origin::Decoder,
            ),
            container: None,
            quantizer: None,
            cleanup_codec: None,
            stream_grain: false,
            display_shape: None,
        }
    }
    /// Preserve legacy raw codes without claiming that defaults were signaled.
    pub fn legacy(color: ColorInfo, depth: u8) -> Self {
        let mut m = Self::decoded(color, depth);
        m.decoded.presence = ColorPresence::default();
        m
    }
    pub fn h26x(
        color: ColorInfo,
        depth: u8,
        description: bool,
        range: bool,
        chroma: Option<[u8; 2]>,
        hdr: crate::hdr::HdrState,
    ) -> Self {
        let mut m = Self::decoded(color, depth);
        m.decoded.color.origin = Origin::Bitstream;
        m.decoded.presence.matrix = description;
        m.decoded.presence.primaries = description;
        m.decoded.presence.transfer = description;
        m.decoded.presence.range = range;
        m.decoded.color.value.chroma_location = chroma.map(|c| {
            if c[0] == c[1] {
                h26x_chroma(c[0])
            } else {
                ChromaLocation::Unknown(65535)
            }
        });
        m.decoded.presence.chroma_location = chroma.is_some();
        hdr.apply_to(&mut m.decoded, Origin::Bitstream);
        m
    }
    pub fn resolve(self, depth: u8) -> Resolved {
        rpv_image::metadata::resolve(
            &self.decoded,
            self.container.as_ref(),
            depth,
            rpv_image::metadata::sdr_preset(depth),
        )
    }
    pub fn resolve_for(self, depth: u8, height: u32) -> Resolved {
        rpv_image::metadata::resolve(
            &self.decoded,
            self.container.as_ref(),
            depth,
            rpv_image::metadata::sdr_preset_for(depth, height),
        )
    }
}
impl PixelFormat {
    pub fn bit_depth(self) -> u8 {
        match self {
            Self::Yuv420p10
            | Self::Yuv422p10
            | Self::Yuv440p10
            | Self::Yuv444p10
            | Self::Gbrp10
            | Self::P010 => 10,
            Self::Yuv420p12
            | Self::Yuv422p12
            | Self::Yuv440p12
            | Self::Yuv444p12
            | Self::Gbrp12 => 12,
            _ => 8,
        }
    }
}

/// H.264/H.265 location indices; preserve unknown codes for explicit rejection.
pub fn h26x_chroma(code: u8) -> ChromaLocation {
    match code {
        0 => ChromaLocation::Left,
        1 => ChromaLocation::Center,
        2 => ChromaLocation::TopLeft,
        3 => ChromaLocation::Top,
        4 => ChromaLocation::BottomLeft,
        5 => ChromaLocation::Bottom,
        _ => ChromaLocation::Unknown(u16::from(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_constructor_does_not_promote_legacy_defaults_to_signaled_values() {
        let mut f = crate::VideoFrame::new(crate::VideoFrameParts {
            pts: 0,
            width: 1,
            height: 1,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![],
        });
        let mut container = FrameMetadata::unspecified(8);
        container.color.origin = Origin::Container;
        container.color.value.transfer = 16;
        container.presence.transfer = true;
        f.set_container_metadata(Some(container));
        let raw = f.metadata();
        assert_eq!(raw.decoded.color.value.transfer, 1);
        assert_eq!(raw.resolve(8).metadata.color.value.transfer, 16);
        assert_eq!(f.color.transfer, 1);
    }
    #[test]
    fn resolve_for_defaults_untagged_sd_to_bt601_and_hd_to_bt709_without_overriding_tags() {
        let untagged = VideoMetadata::legacy(
            ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            },
            8,
        );
        let sd480 = untagged.resolve_for(8, 480).metadata.color.value;
        assert_eq!((sd480.matrix, sd480.primaries, sd480.transfer), (6, 6, 6));
        let sd576 = untagged.resolve_for(8, 576).metadata.color.value;
        assert_eq!((sd576.matrix, sd576.primaries, sd576.transfer), (6, 6, 6));
        let hd720 = untagged.resolve_for(8, 720).metadata.color.value;
        assert_eq!((hd720.matrix, hd720.primaries, hd720.transfer), (1, 1, 1));
        let explicit = VideoMetadata::decoded(
            ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            8,
        );
        let tagged_sd = explicit.resolve_for(8, 480).metadata.color.value;
        assert_eq!(
            (tagged_sd.matrix, tagged_sd.primaries, tagged_sd.transfer),
            (1, 1, 1)
        );
    }
}

#[cfg(test)]
mod identity_tests {
    use crate::*;
    fn frame() -> VideoFrame {
        VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: 2,
            height: 2,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![],
        })
    }
    #[test]
    fn equal_timestamps_from_different_decode_outputs_are_not_one_cached_picture() {
        let a = frame();
        let b = frame();
        assert_ne!(a.identity(), b.identity());
        assert_eq!(a.identity(), a.identity());
    }
}
