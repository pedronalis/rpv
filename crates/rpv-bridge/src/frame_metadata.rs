//! FFmpeg frame side data is copied before the reusable AVFrame is unreferenced.
use ffmpeg_sys_next as av;
use rpv_core::{ColorInfo, VideoMetadata, video_metadata::*};
// Public field prefix from libavutil/mastering_display_metadata.h. A later
// FFmpeg may extend the allocation; require this prefix, never its total size.
#[repr(C)]
struct MasteringPrefix {
    primaries: [[av::AVRational; 2]; 3],
    white: [av::AVRational; 2],
    min: av::AVRational,
    max: av::AVRational,
    has_primaries: i32,
    has_luminance: i32,
}
fn rational(v: av::AVRational, scale: f64, max: f64) -> Option<u32> {
    if v.den <= 0 || v.num < 0 {
        return None;
    }
    let value = (f64::from(v.num) * scale / f64::from(v.den)).round();
    (value.is_finite() && value >= 0.0 && value <= max).then_some(value as u32)
}
pub(super) fn snapshot(f: &av::AVFrame, depth: u8) -> VideoMetadata {
    let mut m = VideoMetadata::decoded(
        ColorInfo {
            matrix: f.colorspace as u8,
            primaries: f.color_primaries as u8,
            transfer: f.color_trc as u8,
            full_range: f.color_range == av::AVColorRange::AVCOL_RANGE_JPEG,
        },
        depth,
    );
    m.decoded.presence.range = f.color_range != av::AVColorRange::AVCOL_RANGE_UNSPECIFIED;
    m.decoded.color.value.chroma_location = match f.chroma_location as u32 {
        0 => None,
        1 => Some(ChromaLocation::Left),
        2 => Some(ChromaLocation::Center),
        3 => Some(ChromaLocation::TopLeft),
        4 => Some(ChromaLocation::Top),
        5 => Some(ChromaLocation::BottomLeft),
        6 => Some(ChromaLocation::Bottom),
        v => Some(ChromaLocation::Unknown(v as u16)),
    };
    m.decoded.presence.chroma_location = m.decoded.color.value.chroma_location.is_some();
    unsafe {
        let side = av::av_frame_get_side_data(
            f,
            av::AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        );
        if !side.is_null()
            && !(*side).data.is_null()
            && (*side).size >= std::mem::size_of::<MasteringPrefix>()
        {
            let s = (*side).data.cast::<MasteringPrefix>().read_unaligned();
            let xy = |v| rational(v, 50_000.0, 50_000.0).map(|v| v as u16);
            let pair = |p: [av::AVRational; 2]| Some([xy(p[0])?, xy(p[1])?]);
            let primaries = if s.has_primaries != 0 {
                pair(s.primaries[0])
                    .zip(pair(s.primaries[1]))
                    .zip(pair(s.primaries[2]))
                    .map(|((r, g), b)| [r, g, b])
            } else {
                None
            };
            m.decoded.mastering = Some(Tagged {
                value: MasteringDisplay {
                    primaries,
                    white: if s.has_primaries != 0 {
                        pair(s.white)
                    } else {
                        None
                    },
                    min_luminance: if s.has_luminance != 0 {
                        rational(s.min, 10_000.0, u32::MAX as f64)
                    } else {
                        None
                    },
                    max_luminance: if s.has_luminance != 0 {
                        rational(s.max, 10_000.0, u32::MAX as f64)
                    } else {
                        None
                    },
                },
                origin: Origin::Decoder,
            });
        }
        let side = av::av_frame_get_side_data(
            f,
            av::AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
        );
        if !side.is_null() && !(*side).data.is_null() && (*side).size >= 8 {
            let values = (*side).data.cast::<[u32; 2]>().read_unaligned();
            m.decoded.light = Some(Tagged {
                value: ContentLight {
                    max_cll: u16::try_from(values[0]).ok(),
                    max_fall: u16::try_from(values[1]).ok(),
                },
                origin: Origin::Decoder,
            });
        }
    }
    m
}
/// `find_stream_info` may merge container and bitstream fields; Origin::Decoder
/// records that provenance honestly instead of calling it raw container data.
pub(super) fn codecpar(p: &av::AVCodecParameters) -> rpv_core::Result<FrameMetadata> {
    unsafe {
        let mut f = av::av_frame_alloc();
        if f.is_null() {
            return Err(rpv_core::Error::Invalid(
                "FFmpeg metadata allocation".into(),
            ));
        }
        let result = (|| {
            (*f).colorspace = p.color_space;
            (*f).color_primaries = p.color_primaries;
            (*f).color_trc = p.color_trc;
            (*f).color_range = p.color_range;
            (*f).chroma_location = p.chroma_location;
            for (packet, frame, size) in [
                (
                    av::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
                    av::AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
                    std::mem::size_of::<MasteringPrefix>(),
                ),
                (
                    av::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
                    av::AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
                    8,
                ),
            ] {
                let side =
                    av::av_packet_side_data_get(p.coded_side_data, p.nb_coded_side_data, packet);
                if side.is_null() || (*side).data.is_null() || (*side).size < size {
                    continue;
                }
                let target = av::av_frame_new_side_data(f, frame, size);
                if target.is_null() {
                    return Err(rpv_core::Error::Invalid(
                        "FFmpeg metadata side data allocation".into(),
                    ));
                }
                std::ptr::copy_nonoverlapping((*side).data, (*target).data, size);
            }
            Ok(snapshot(
                &*f,
                u8::try_from(p.bits_per_raw_sample)
                    .ok()
                    .filter(|v| *v >= 8)
                    .unwrap_or(8),
            )
            .decoded)
        })();
        av::av_frame_free(&mut f);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_side_data_is_owned_and_range_absence_is_preserved() {
        unsafe {
            let mut frame = av::av_frame_alloc();
            assert!(!frame.is_null());
            let side = av::av_frame_new_side_data(
                frame,
                av::AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
                8,
            );
            assert!(!side.is_null());
            (*side).data.cast::<[u32; 2]>().write_unaligned([0, 300]);
            let m = snapshot(&*frame, 10);
            assert!(!m.decoded.presence.range);
            assert_eq!(m.decoded.light.unwrap().value.max_cll, Some(0));
            av::av_frame_free(&mut frame);
            assert_eq!(m.decoded.light.unwrap().value.max_fall, Some(300));
            assert_eq!(m.resolve(10).metadata.color.value.transfer, 1);
        }
    }
    #[test]
    fn codec_parameters_keep_hdr_after_owner_is_freed() {
        unsafe {
            let mut p = av::avcodec_parameters_alloc();
            assert!(!p.is_null());
            (*p).color_trc = av::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084;
            let side = av::av_packet_side_data_new(
                &mut (*p).coded_side_data,
                &mut (*p).nb_coded_side_data,
                av::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
                8,
                0,
            );
            assert!(!side.is_null());
            (*side).data.cast::<[u32; 2]>().write_unaligned([1000, 0]);
            let raw = codecpar(&*p).unwrap();
            av::avcodec_parameters_free(&mut p);
            assert_eq!(raw.color.value.transfer, 16);
            assert_eq!(raw.color.origin, Origin::Decoder);
            assert_eq!(raw.light.unwrap().value.max_fall, Some(0));
        }
    }
    #[test]
    fn rational_conversion_rejects_invalid_and_preserves_zero() {
        assert_eq!(
            rational(
                av::AVRational { num: 0, den: 10000 },
                10000.0,
                u32::MAX as f64
            ),
            Some(0)
        );
        assert_eq!(
            rational(av::AVRational { num: 1, den: 0 }, 1.0, 50000.0),
            None
        );
    }
}
