#![forbid(unsafe_code)]
//! HEVC syntax and reference management, independent of any device.
pub use rpv_core::bits::nal_units;
pub mod data;
pub mod metadata;
pub mod rps;
pub mod scaling;
pub mod slice;
pub mod syntax;
#[derive(Clone, Debug)]
pub struct Params {
    pub vps: std::sync::Arc<syntax::Vps>,
    pub sps: std::sync::Arc<syntax::Sps>,
    pub pps: std::sync::Arc<syntax::Pps>,
}
#[derive(Clone, Debug)]
pub struct Picture {
    pub hdr: rpv_core::hdr::HdrState,
    pub header: ash::vk::native::StdVideoDecodeH265PictureInfo,
    pub bitstream: Vec<u8>,
    pub offsets: Vec<u32>,
    pub slot: u8,
    pub references: Vec<(u8, ash::vk::native::StdVideoDecodeH265ReferenceInfo)>,
    pub pts: i64,
    pub missing: bool,
    pub incomplete_refs: bool,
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
mod std_params;

impl Picture {
    /// Dependent segments inherit the last independent segment's QP.
    pub fn quantizer(&self, sps: &syntax::Sps, pps: &syntax::Pps) -> Option<rpv_core::Quantizer> {
        if self.missing {
            return None;
        }
        let mut last = None;
        let mut sum = 0.0;
        let mut count = 0;
        for (i, &offset) in self.offsets.iter().enumerate() {
            let end = match self.offsets.get(i + 1) {
                Some(&next) => next as usize,
                None => self.bitstream.len(),
            };
            let nal = self.bitstream.get(offset as usize + 3..end)?;
            if nal.len() < 2 || (nal[0] >> 1) & 63 > 31 {
                continue;
            }
            let slice = slice::parse(nal, sps, pps).ok()?;
            if !slice.dependent {
                last = Some(
                    rpv_core::Quantizer::h26x(
                        rpv_core::QuantizerCodec::Hevc,
                        26 + i32::from(pps.data.init_qp_minus26) + slice.qp_delta,
                    )
                    .step,
                );
            }
            sum += last?;
            count += 1;
        }
        (count > 0).then(|| rpv_core::Quantizer {
            codec: rpv_core::QuantizerCodec::Hevc,
            step: sum / f64::from(count),
        })
    }
}
