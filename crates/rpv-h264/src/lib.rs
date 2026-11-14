#![forbid(unsafe_code)]
//! H.264 syntax and reference management; no device or decoder dependency.

pub mod sei;
pub mod syntax;
pub use rpv_core::bits::nal_units;
// Re-exported so dependent crates can name the Vulkan Video view types the
// picture headers expose without depending on `ash` themselves.
pub use ash;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_and_avcc_keep_payload_and_reject_partial_lengths() {
        let expected = vec![&[0x67, 0x12][..], &[0x68, 0x34][..]];
        assert_eq!(
            nal_units(&[0, 0, 0, 1, 0x67, 0x12, 0, 0, 1, 0x68, 0x34, 0, 0], 0).unwrap(),
            expected
        );
        assert_eq!(
            nal_units(&[0, 2, 0x67, 0x12, 0, 2, 0x68, 0x34], 2).unwrap(),
            expected
        );
        assert!(nal_units(&[0, 5, 0x67], 2).is_err());
        assert!(nal_units(&[1, 0x67, 0], 2).is_err());
        assert!(nal_units(&[0x67], 0).is_err());
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub sps: std::sync::Arc<syntax::Sps>,
    pub pps: std::sync::Arc<syntax::Pps>,
}
#[derive(Clone, Debug)]
pub struct Picture {
    pub hdr: rpv_core::hdr::HdrState,
    pub header: ash::vk::native::StdVideoDecodeH264PictureInfo,
    /// Parsed slice headers of this picture, in decode order, matching `offsets`.
    pub slices: Vec<syntax::Slice>,
    pub bitstream: Vec<u8>,
    pub offsets: Vec<u32>,
    pub slot: u8,
    pub references: Vec<(u8, ash::vk::native::StdVideoDecodeH264ReferenceInfo)>,
    pub pts: i64,
    pub missing: bool,
    /// An all-intra picture of a packet the container flags as a keyframe.
    pub keyframe: bool,
    pub recovery: Option<sei::RecoveryPoint>,
    /// The x264 build named by the last SEI before this picture started (FFmpeg's `x264_build`).
    pub x264_build: Option<u32>,
}
#[derive(Clone, Debug)]
pub enum Event {
    Params(Params),
    Decode(Picture),
    Output { slot: u8, pts: i64 },
    Free { slot: u8 },
}
mod state;
pub use state::Parser;
pub use state::picture_header;

mod std_params;

impl Picture {
    /// Mean luma step across every slice of this decoded picture.
    pub fn quantizer(&self, pps: &syntax::Pps) -> Option<rpv_core::Quantizer> {
        if self.missing || self.slices.is_empty() {
            return None;
        }
        let sum: f64 = self
            .slices
            .iter()
            .map(|s| {
                rpv_core::Quantizer::h26x(
                    rpv_core::QuantizerCodec::H264,
                    26 + i32::from(pps.init_qp) + s.qp_delta,
                )
                .step
            })
            .sum();
        Some(rpv_core::Quantizer {
            codec: rpv_core::QuantizerCodec::H264,
            step: sum / self.slices.len() as f64,
        })
    }
}
