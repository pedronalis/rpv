//! Software VP9 decoder: profiles 0-3 up to 12-bit, 4:2:0/4:2:2/4:4:0/4:4:4,
//! reconstruction and loop filtering. Working pictures are limited to 65536
//! pixels per dimension and 64 MiB of planes, prediction metadata and shadows;
//! larger allocations return Unsupported before payload decoding.
#![forbid(unsafe_code)]
#![allow(
    clippy::manual_memcpy,
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::collapsible_if,
    clippy::needless_late_init,
    clippy::unnecessary_cast,
    clippy::manual_div_ceil
)]
mod block;
mod bool;
mod decoder;
mod frame;
mod inter;
mod intra;
mod loopfilter;
mod probs;
mod scan;
mod subpel;
mod tables;
mod tables_q;
mod transform;

pub use decoder::Decoder;
