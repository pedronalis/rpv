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
