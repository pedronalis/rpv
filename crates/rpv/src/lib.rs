pub mod audio;
pub mod cadence;
pub mod controls;
pub mod crash_win32;
pub mod dbus;
pub mod deinterlace;
pub mod display_shape;
pub mod display_sync;
pub mod ed25519;
mod ffmpeg;
pub mod file_picker;
pub mod fit;
pub mod grain_scan;
pub mod hdr_output;
pub mod hdr_win32;
pub mod image_quality;
pub mod interp;
pub mod interp_debug;
pub mod ipc;
pub mod keep_awake;
pub mod media_control;
pub mod motion_path;
#[cfg(target_os = "linux")]
pub mod mpris;
pub mod neural;
pub mod neural_slices;
pub mod overlay;
pub mod pacing;
pub mod pipeline_cache;
pub mod plan_cost;
pub mod planar;
pub mod playback;
mod playback_audio;
mod playback_source;
pub mod playlist;
pub mod rich_subtitle;
pub mod selection;
pub mod session;
pub mod settings;
pub mod smtc_win32;
pub mod stats;
pub mod sub_style;
pub mod subtitle;
pub mod subtitle_decode;
pub mod subtitle_vtt;
pub mod timing;
pub mod tracks;
pub mod ui;
pub mod update;

#[cfg(test)]
mod test_allocation;

#[cfg(all(unix, not(target_vendor = "apple")))]
pub mod content_type;
#[cfg(all(unix, not(target_vendor = "apple")))]
pub mod dnd;
#[cfg(unix)]
pub mod hdr_wayland;
#[cfg(unix)]
pub mod hypr_vrr;
#[cfg(all(unix, not(target_vendor = "apple")))]
pub mod wayland_present;
