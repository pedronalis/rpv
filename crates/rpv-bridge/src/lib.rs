//! Temporary FFmpeg demux/codec bridge. All exported media types belong to rpv-core.
//!
//! The bridge links the host FFmpeg through `ffmpeg-sys-next`, so it is only built on
//! non-Windows targets. A Windows build needs the FFmpeg import libraries for that target;
//! until phase 8 provides them, the same public API is compiled against a fallback that
//! reports [`rpv_core::Error::Unsupported`] from every constructor. This keeps the workspace
//! cross-checkable from Linux without pretending the player can decode on Windows yet.
#[cfg(not(windows))]
mod ffmpeg;
#[cfg(not(windows))]
mod frame_metadata;
#[cfg(not(windows))]
pub use ffmpeg::*;

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod windows;
#[cfg(windows)]
pub use windows::*;
