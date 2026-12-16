//! Matroska CodecID to codec, following FFmpeg's prefix matching and its legacy VfW/ACM wrappers.
use rpv_core::Codec;

/// Returns the codec and, when the container wraps or omits it, the extradata the decoder expects.
pub fn resolve(
    id: &str,
    private: &[u8],
    core_rate: u32,
    out_rate: u32,
    channels: u16,
    bit_depth: u64,
) -> (Codec, Option<Vec<u8>>) {
    if id == "V_MS/VFW/FOURCC" && private.len() >= 40 {
        return (fourcc(&private[16..20]), Some(private[40..].to_vec()));
    }
    if id == "A_MS/ACM" && private.len() >= 16 {
        return acm(private);
    }
    let other = |name: &str| Codec::Other(name.into());
    let codec = match id {
        _ if id.starts_with("V_MPEG4/ISO/AVC") => Codec::H264,
        _ if id.starts_with("V_MPEGH/ISO/HEVC") => Codec::Hevc,
        _ if id.starts_with("V_AV1") => Codec::Av1,
        _ if id.starts_with("V_VP9") => Codec::Vp9,
        _ if id.starts_with("V_VP8") => Codec::Vp8,
        _ if id.starts_with("V_MPEG4/ISO/") => Codec::Mpeg4Asp,
        _ if id.starts_with("V_MPEG4/MS/V3") => other("msmpeg4v3"),
        _ if id.starts_with("V_MPEG2") => Codec::Mpeg2,
        _ if id.starts_with("V_MPEG1") => Codec::Mpeg1,
        _ if id.starts_with("V_THEORA") => Codec::Theora,
        _ if id.starts_with("V_PRORES") => Codec::ProRes,
        _ if id.starts_with("V_FFV1") => other("ffv1"),
        _ if id.starts_with("V_MJPEG") => other("mjpeg"),
        _ if id.starts_with("A_AAC") => Codec::Aac,
        _ if id.starts_with("A_EAC3") => Codec::Eac3,
        _ if id.starts_with("A_AC3") => Codec::Ac3,
        _ if id.starts_with("A_DTS") => Codec::Dts,
        _ if id.starts_with("A_TRUEHD") => Codec::TrueHd,
        _ if id.starts_with("A_MLP") => other("mlp"),
        _ if id.starts_with("A_FLAC") => Codec::Flac,
        _ if id.starts_with("A_OPUS") => Codec::Opus,
        _ if id.starts_with("A_VORBIS") => Codec::Vorbis,
        _ if id.starts_with("A_MPEG/L3") => Codec::Mp3,
        _ if id.starts_with("A_MPEG/L2") => Codec::Mp2,
        _ if id.starts_with("A_MPEG/L1") => other("mp1"),
        _ if id.starts_with("A_ALAC") => Codec::Alac,
        _ if id.starts_with("A_TTA1") => other("tta"),
        _ if id.starts_with("A_WAVPACK4") => other("wavpack"),
        _ if id.starts_with("A_PCM/INT/LIT") => pcm(bit_depth, "le"),
        _ if id.starts_with("A_PCM/INT/BIG") => pcm(bit_depth, "be"),
        _ if id.starts_with("A_PCM/FLOAT/IEEE") => other(if bit_depth == 64 {
            "pcm_f64le"
        } else {
            "pcm_f32le"
        }),
        _ if id.starts_with("S_TEXT/UTF8") || id.starts_with("S_TEXT/ASCII") => Codec::Srt,
        _ if id.starts_with("S_TEXT/ASS")
            || id.starts_with("S_TEXT/SSA")
            || id.starts_with("S_ASS")
            || id.starts_with("S_SSA") =>
        {
            Codec::Ass
        }
        _ if id.starts_with("S_HDMV/PGS") => Codec::Pgs,
        _ if id.starts_with("S_HDMV/TEXTST") => other("hdmv_text_subtitle"),
        _ if id.starts_with("S_VOBSUB") => Codec::VobSub,
        _ if id.starts_with("S_TEXT/WEBVTT") || id.starts_with("D_WEBVTT") => Codec::WebVtt,
        _ if id.starts_with("S_DVBSUB") => Codec::DvbSub,
        _ => other(id),
    };
    let extradata = match codec {
        // Legacy AAC IDs carry the profile in the name instead of an AudioSpecificConfig.
        Codec::Aac if private.is_empty() => Some(aac_config(id, core_rate, out_rate, channels)),
        // The decoder wants the bare STREAMINFO block, without the "fLaC" marker and block header.
        Codec::Flac if private.starts_with(b"fLaC") && private.len() >= 42 => {
            Some(private[8..42].to_vec())
        }
        // FFmpeg assumes WavPack 4.10 when CodecPrivate lacks the stream version.
        Codec::Other(ref name) if name == "wavpack" && private.len() < 2 => {
            Some(0x410u16.to_le_bytes().to_vec())
        }
        _ => None,
    };
    (codec, extradata)
}
fn pcm(bit_depth: u64, endian: &str) -> Codec {
    match bit_depth {
        8 => Codec::Other("pcm_u8".into()),
        16 | 0 if endian == "le" => Codec::Pcm,
        24 | 32 | 64 => Codec::Other(format!("pcm_s{bit_depth}{endian}")),
        _ => Codec::Other(format!("pcm_s16{endian}")),
    }
}
const AAC_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];
/// Builds the AudioSpecificConfig exactly as FFmpeg's Matroska reader does for name-only AAC tracks.
fn aac_config(id: &str, core_rate: u32, out_rate: u32, channels: u16) -> Vec<u8> {
    let profile = ["MAIN", "LC", "SSR"]
        .iter()
        .position(|p| id.contains(p))
        .unwrap_or(3) as u8
        + 1;
    let index = |rate: u32| {
        AAC_RATES
            .iter()
            .position(|&r| r == rate)
            .unwrap_or(AAC_RATES.len()) as u8
    };
    let sri = index(core_rate);
    let mut config = vec![
        (profile << 3) | ((sri & 0x0e) >> 1),
        ((sri & 1) << 7) | ((channels as u8) << 3),
    ];
    if id.contains("SBR") {
        config.extend([0x56, 0xe5, 0x80 | (index(out_rate) << 3)]);
    }
    config
}
fn fourcc(tag: &[u8]) -> Codec {
    let tag = String::from_utf8_lossy(tag).to_ascii_uppercase();
    let other = |name: &str| Codec::Other(name.into());
    match tag.as_str() {
        "XVID" | "DIVX" | "DX50" | "FMP4" | "MP4V" | "3IV2" | "M4S2" => Codec::Mpeg4Asp,
        "DIV3" | "DIV4" | "MP43" => other("msmpeg4v3"),
        "MP42" => other("msmpeg4v2"),
        "H264" | "AVC1" | "X264" => Codec::H264,
        "HEVC" | "H265" | "HVC1" => Codec::Hevc,
        "AV01" => Codec::Av1,
        "VP80" => Codec::Vp8,
        "VP90" => Codec::Vp9,
        "WMV3" => other("wmv3"),
        "WVC1" => Codec::Vc1,
        "MPG1" => Codec::Mpeg1,
        "MPG2" => Codec::Mpeg2,
        "MJPG" => other("mjpeg"),
        "FFV1" => other("ffv1"),
        _ => Codec::Other(format!("fourcc:{tag}")),
    }
}
/// WAVEFORMATEX: format tag, bits per sample and a cbSize-long tail that is the decoder extradata.
fn acm(private: &[u8]) -> (Codec, Option<Vec<u8>>) {
    let u16le = |at: usize| u16::from_le_bytes([private[at], private[at + 1]]);
    let mut tag = u16le(0);
    let bits = u16le(14);
    let size = if private.len() >= 18 {
        u16le(16) as usize
    } else {
        0
    };
    let mut extra = private.get(18..).unwrap_or_default();
    extra = &extra[..size.min(extra.len())];
    // WAVE_FORMAT_EXTENSIBLE keeps the real tag in the first two bytes of its SubFormat GUID.
    if tag == 0xfffe && extra.len() >= 22 {
        tag = u16::from_le_bytes([extra[6], extra[7]]);
        extra = &extra[22..];
    }
    let other = |name: &str| Codec::Other(name.into());
    let codec = match tag {
        0x0001 => match bits {
            8 => other("pcm_u8"),
            24 => other("pcm_s24le"),
            32 => other("pcm_s32le"),
            64 => other("pcm_s64le"),
            _ => Codec::Pcm,
        },
        0x0002 => other("adpcm_ms"),
        0x0003 => other(if bits == 64 { "pcm_f64le" } else { "pcm_f32le" }),
        0x0006 => other("pcm_alaw"),
        0x0007 => other("pcm_mulaw"),
        0x0011 => other("adpcm_ima_wav"),
        0x0050 => Codec::Mp2,
        0x000a => other("wmavoice"),
        0x0055 => Codec::Mp3,
        0x00ff | 0x1610 | 0x706d => Codec::Aac,
        0x2000 => Codec::Ac3,
        0x2001 => Codec::Dts,
        0x0160 => other("wmav1"),
        0x0161 => other("wmav2"),
        0x0162 => other("wmapro"),
        0x0163 => other("wmalossless"),
        0xf1ac => Codec::Flac,
        // The tail is the 80-byte Speex header, as FFmpeg passes it.
        0xa109 => other("speex"),
        _ => Codec::Other(format!("wav:{tag:04x}")),
    };
    (codec, Some(extra.to_vec()))
}
