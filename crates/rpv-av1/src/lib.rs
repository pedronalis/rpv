//! Owned AV1 syntax and reference state, without device access.
#![forbid(unsafe_code)]
pub mod data;
pub mod header;
pub mod obu;
mod parameters;
pub mod sequence;
mod state;
mod tiles;
pub use state::Parser;
pub type Params = std::sync::Arc<sequence::Sequence>;
#[derive(Clone, Debug)]
pub struct Picture {
    pub hdr: rpv_core::hdr::HdrState,
    pub header: std::sync::Arc<header::Header>,
    pub bitstream: Vec<u8>,
    pub offsets: Vec<u32>,
    pub sizes: Vec<u32>,
    pub frame_header_offset: u32,
    pub slot: u8,
    pub references: Vec<(u8, ash::vk::native::StdVideoDecodeAV1ReferenceInfo)>,
    pub reference_slots: [i32; 7],
    pub pts: i64,
    pub missing: bool,
}
#[derive(Clone, Debug)]
pub enum Event {
    Params(Params),
    Decode(Picture),
    Output {
        slot: u8,
        pts: i64,
        hdr: rpv_core::hdr::HdrState,
    },
    Free {
        slot: u8,
    },
}
