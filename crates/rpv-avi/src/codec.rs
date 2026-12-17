//! AVI FourCC and WAVE format tags mapped to the codecs `rpv-core` names.
//!
//! AVI identifies compressed streams by a four-byte tag instead of a structured codec
//! description, so the demuxer has to recognise the tags the same way FFmpeg does. Unknown
//! tags are reported by their four-character spelling rather than dropped: the container is
//! still readable and the decoder decides whether it can handle the payload.
use rpv_core::Codec;

const fn tag(bytes: &[u8; 4]) -> [u8; 4] {
    *bytes
}

const fn fourcc(text: &str) -> [u8; 4] {
    let b = text.as_bytes();
    [b[0], b[1], b[2], b[3]]
}

fn by_name(name: &str) -> Codec {
    match name {
        "h264" => Codec::H264,
        "hevc" => Codec::Hevc,
        "av1" => Codec::Av1,
        "vp9" => Codec::Vp9,
        "vp8" => Codec::Vp8,
        "mpeg2video" => Codec::Mpeg2,
        "mpeg1video" => Codec::Mpeg1,
        "mpeg4" => Codec::Mpeg4Asp,
        "vc1" => Codec::Vc1,
        "theora" => Codec::Theora,
        "prores" => Codec::ProRes,
        "aac" => Codec::Aac,
        "ac3" => Codec::Ac3,
        "eac3" => Codec::Eac3,
        "dts" => Codec::Dts,
        "truehd" => Codec::TrueHd,
        "flac" => Codec::Flac,
        "opus" => Codec::Opus,
        "vorbis" => Codec::Vorbis,
        "mp2" => Codec::Mp2,
        "mp3" => Codec::Mp3,
        "alac" => Codec::Alac,
        "pcm_s16le" => Codec::Pcm,
        "ass" => Codec::Ass,
        "subrip" => Codec::Srt,
        "hdmv_pgs_subtitle" => Codec::Pgs,
        "dvd_subtitle" => Codec::VobSub,
        "webvtt" => Codec::WebVtt,
        "dvb_subtitle" => Codec::DvbSub,
        other => Codec::Other(other.to_owned()),
    }
}

/// Video FourCCs. The first match wins, exactly like FFmpeg's tag table.
const VIDEO: &[([u8; 4], &str)] = &[
    (fourcc("H264"), "h264"),
    (fourcc("h264"), "h264"),
    (fourcc("X264"), "h264"),
    (fourcc("x264"), "h264"),
    (fourcc("avc1"), "h264"),
    (fourcc("AVC1"), "h264"),
    (fourcc("DAVC"), "h264"),
    (fourcc("SMV2"), "h264"),
    (fourcc("VSSH"), "h264"),
    (fourcc("Q264"), "h264"),
    (fourcc("V264"), "h264"),
    (fourcc("GAVC"), "h264"),
    (fourcc("UMSV"), "h264"),
    (fourcc("tshd"), "h264"),
    (fourcc("INMC"), "h264"),
    (fourcc("HEVC"), "hevc"),
    (fourcc("hevc"), "hevc"),
    (fourcc("H265"), "hevc"),
    (fourcc("h265"), "hevc"),
    (fourcc("hvc1"), "hevc"),
    (fourcc("hev1"), "hevc"),
    (fourcc("AV01"), "av1"),
    (fourcc("av01"), "av1"),
    (fourcc("VP80"), "vp8"),
    (fourcc("VP90"), "vp9"),
    (fourcc("VP31"), "vp3"),
    (fourcc("VP30"), "vp3"),
    (fourcc("VP60"), "vp6"),
    (fourcc("VP61"), "vp6"),
    (fourcc("VP62"), "vp6"),
    (fourcc("VP6F"), "vp6f"),
    (fourcc("VP70"), "vp7"),
    (fourcc("MPG1"), "mpeg1video"),
    (fourcc("MPG2"), "mpeg2video"),
    (fourcc("MPEG"), "mpeg1video"),
    (fourcc("PIM1"), "mpeg1video"),
    (fourcc("PIM2"), "mpeg2video"),
    (fourcc("FMP4"), "mpeg4"),
    (fourcc("DIVX"), "mpeg4"),
    (fourcc("DX50"), "mpeg4"),
    (fourcc("XVID"), "mpeg4"),
    (fourcc("XVIX"), "mpeg4"),
    (fourcc("MP4S"), "mpeg4"),
    (fourcc("MP4V"), "mpeg4"),
    (fourcc("M4S2"), "mpeg4"),
    (fourcc("mp4v"), "mpeg4"),
    (fourcc("DIV1"), "mpeg4"),
    (fourcc("BLZ0"), "mpeg4"),
    (fourcc("UMP4"), "mpeg4"),
    (fourcc("WV1F"), "mpeg4"),
    (fourcc("3IV2"), "mpeg4"),
    (fourcc("WAWV"), "mpeg4"),
    (fourcc("FFDS"), "mpeg4"),
    (fourcc("FVF1"), "mpeg4"),
    (fourcc("DCOD"), "mpeg4"),
    (fourcc("MVXM"), "mpeg4"),
    (fourcc("PM4V"), "mpeg4"),
    (fourcc("SMP4"), "mpeg4"),
    (fourcc("DXGM"), "mpeg4"),
    (fourcc("VIDM"), "mpeg4"),
    (fourcc("M4T3"), "mpeg4"),
    (fourcc("GEOX"), "mpeg4"),
    (fourcc("G264"), "mpeg4"),
    (fourcc("HDX4"), "mpeg4"),
    (fourcc("DM4V"), "mpeg4"),
    (fourcc("DMK2"), "mpeg4"),
    (fourcc("DYM4"), "mpeg4"),
    (fourcc("DIGI"), "mpeg4"),
    (fourcc("EPHV"), "mpeg4"),
    (fourcc("EM4A"), "mpeg4"),
    (fourcc("M4CC"), "mpeg4"),
    (fourcc("SN40"), "mpeg4"),
    (fourcc("VSPX"), "mpeg4"),
    (fourcc("ULDX"), "mpeg4"),
    (fourcc("GEOV"), "mpeg4"),
    (fourcc("SIPP"), "mpeg4"),
    (fourcc("SM4V"), "mpeg4"),
    (fourcc("DreX"), "mpeg4"),
    (fourcc("QMP4"), "mpeg4"),
    (fourcc("PLV1"), "mpeg4"),
    (fourcc("GLV4"), "mpeg4"),
    (fourcc("GMP4"), "mpeg4"),
    (fourcc("MNM4"), "mpeg4"),
    (fourcc("GTM4"), "mpeg4"),
    (fourcc("MP43"), "msmpeg4v3"),
    (fourcc("DIV3"), "msmpeg4v3"),
    (fourcc("MPG3"), "msmpeg4v3"),
    (fourcc("DIV5"), "msmpeg4v3"),
    (fourcc("DIV6"), "msmpeg4v3"),
    (fourcc("DIV4"), "msmpeg4v3"),
    (fourcc("DVX3"), "msmpeg4v3"),
    (fourcc("AP41"), "msmpeg4v3"),
    (fourcc("COL1"), "msmpeg4v3"),
    (fourcc("COL0"), "msmpeg4v3"),
    (fourcc("MP42"), "msmpeg4v2"),
    (fourcc("DIV2"), "msmpeg4v2"),
    (fourcc("MPG4"), "msmpeg4v1"),
    (fourcc("MP41"), "msmpeg4v1"),
    (fourcc("WMV1"), "wmv1"),
    (fourcc("WMV2"), "wmv2"),
    (fourcc("GXVE"), "wmv2"),
    (fourcc("WMV3"), "wmv3"),
    (fourcc("WVC1"), "vc1"),
    (fourcc("VC-1"), "vc1"),
    (fourcc("dvsd"), "dvvideo"),
    (fourcc("DVSD"), "dvvideo"),
    (fourcc("DV25"), "dvvideo"),
    (fourcc("DV50"), "dvvideo"),
    (fourcc("dvhd"), "dvvideo"),
    (fourcc("dvsl"), "dvvideo"),
    (fourcc("dv25"), "dvvideo"),
    (fourcc("dv50"), "dvvideo"),
    (fourcc("cdvc"), "dvvideo"),
    (fourcc("CDVH"), "dvvideo"),
    (fourcc("CDV5"), "dvvideo"),
    (fourcc("dvc "), "dvvideo"),
    (fourcc("dvcs"), "dvvideo"),
    (fourcc("dvis"), "dvvideo"),
    (fourcc("pdvc"), "dvvideo"),
    (fourcc("MJPG"), "mjpeg"),
    (fourcc("mjpg"), "mjpeg"),
    (fourcc("AVRN"), "mjpeg"),
    (fourcc("MSC2"), "mjpeg"),
    (fourcc("LJPG"), "mjpeg"),
    (fourcc("JPGL"), "mjpeg"),
    (fourcc("AVI1"), "mjpeg"),
    (fourcc("AVI2"), "mjpeg"),
    (fourcc("CJPG"), "mjpeg"),
    (fourcc("IJLV"), "mjpeg"),
    (fourcc("MVJP"), "mjpeg"),
    (fourcc("ZJPG"), "mjpeg"),
    (fourcc("LAGS"), "lagarith"),
    (fourcc("ULRG"), "utvideo"),
    (fourcc("ULRA"), "utvideo"),
    (fourcc("ULRG"), "utvideo"),
    (fourcc("ULY0"), "utvideo"),
    (fourcc("ULY2"), "utvideo"),
    (fourcc("ULY4"), "utvideo"),
    (fourcc("UQRG"), "utvideo"),
    (fourcc("UQRA"), "utvideo"),
    (fourcc("UQY0"), "utvideo"),
    (fourcc("UQY2"), "utvideo"),
    (fourcc("HFYU"), "huffyuv"),
    (fourcc("FFV1"), "ffv1"),
    (fourcc("CLLC"), "cllc"),
    (fourcc("CHQX"), "hqx"),
    (fourcc("CHQ0"), "hqx"),
    (fourcc("cvid"), "cinepak"),
    (fourcc("CVID"), "cinepak"),
    (fourcc("FPS1"), "fraps"),
    (fourcc("IV32"), "indeo3"),
    (fourcc("iv32"), "indeo3"),
    (fourcc("IV41"), "indeo4"),
    (fourcc("IV50"), "indeo5"),
    (fourcc("VP6F"), "vp6f"),
    (fourcc("VP6A"), "vp6a"),
    (fourcc("THEO"), "theora"),
    (fourcc("apch"), "prores"),
    (fourcc("apcn"), "prores"),
    (fourcc("apcs"), "prores"),
    (fourcc("apco"), "prores"),
    (fourcc("ap4h"), "prores"),
    (fourcc("PNG1"), "png"),
    (fourcc("png "), "png"),
    (fourcc("MPNG"), "png"),
    (fourcc("MSS1"), "msvideo1"),
    (fourcc("MSS2"), "mss2"),
    (fourcc("MSVC"), "msvideo1"),
    (fourcc("CRAM"), "msvideo1"),
    (fourcc("MSRLE"), "msrle"),
    (fourcc("mrle"), "msrle"),
    (fourcc("QPEG"), "qpeg"),
    (fourcc("TSCC"), "tscc"),
    (fourcc("ZMBV"), "zmbv"),
    (fourcc("DXT1"), "dxtory"),
    (fourcc("DXT5"), "dxtory"),
    (fourcc("H261"), "h261"),
    (fourcc("H263"), "h263"),
    (fourcc("h263"), "h263"),
    (fourcc("X263"), "h263"),
    (fourcc("U263"), "h263"),
    (fourcc("I263"), "h263i"),
    (fourcc("AMV "), "amv"),
    (fourcc("FLV1"), "flv1"),
    (fourcc("SP5X"), "sp5x"),
    (tag(b"\0\0\0\0"), "rawvideo"),
    (tag(b"\x03\0\0\0"), "rawvideo"),
    (fourcc("DIB "), "rawvideo"),
    (fourcc("RGB "), "rawvideo"),
    (fourcc("I420"), "rawvideo"),
    (fourcc("YV12"), "rawvideo"),
    (fourcc("YUY2"), "rawvideo"),
    (fourcc("UYVY"), "rawvideo"),
    (fourcc("Y210"), "rawvideo"),
    (fourcc("Y216"), "rawvideo"),
    (fourcc("V210"), "v210"),
    (fourcc("r210"), "r210"),
    (fourcc("v210"), "v210"),
];

/// WAVE format tags.
const AUDIO: &[(u16, &str)] = &[
    (0x0001, "pcm"),
    (0x0002, "adpcm_ms"),
    (0x0003, "pcm_f32le"),
    (0x0006, "pcm_alaw"),
    (0x0007, "pcm_mulaw"),
    (0x000a, "wmavoice"),
    (0x0010, "adpcm_ima_oki"),
    (0x0011, "adpcm_ima_wav"),
    (0x0014, "adpcm_g726"),
    (0x0017, "adpcm_ima_oki"),
    (0x0020, "adpcm_yamaha"),
    (0x0022, "truespeech"),
    (0x0031, "gsm_ms"),
    (0x0032, "gsm_ms"),
    (0x0038, "amr_nb"),
    (0x0040, "adpcm_g726"),
    (0x0041, "g728"),
    (0x0042, "g723_1"),
    (0x0045, "adpcm_g726"),
    (0x0050, "mp2"),
    (0x0055, "mp3"),
    (0x0057, "amr_nb"),
    (0x0058, "amr_wb"),
    (0x0061, "adpcm_ima_dk4"),
    (0x0062, "adpcm_ima_dk3"),
    (0x0064, "adpcm_g726"),
    (0x0069, "adpcm_ima_xbox"),
    (0x0075, "metasound"),
    (0x0083, "g729"),
    (0x0086, "adpcm_ima_qt"),
    (0x00ff, "aac"),
    (0x0111, "g723_1"),
    (0x0125, "adpcm_sanyo"),
    (0x0130, "sipr"),
    (0x0135, "acelp_kelvin"),
    (0x0160, "wmav1"),
    (0x0161, "wmav2"),
    (0x0162, "wmapro"),
    (0x0163, "wmalossless"),
    (0x0165, "xma1"),
    (0x0166, "xma2"),
    (0x0180, "ftr"),
    (0x0200, "adpcm_ct"),
    (0x0215, "dvaudio"),
    (0x0216, "dvaudio"),
    (0x0270, "atrac3"),
    (0x028e, "msnsiren"),
    (0x028f, "adpcm_g722"),
    (0x0350, "misc4"),
    (0x0401, "imc"),
    (0x0402, "iac"),
    (0x0500, "on2avc"),
    (0x0501, "on2avc"),
    (0x1500, "gsm_ms"),
    (0x1501, "truespeech"),
    (0x1600, "aac"),
    (0x1602, "aac_latm"),
    (0x2000, "ac3"),
    (0x2001, "dts"),
    (0x2048, "sonic"),
    (0x2222, "g729"),
    (0x4143, "aac"),
    (0x4180, "ftr"),
    (0x594a, "xan_dpcm"),
    (0x6c75, "pcm_mulaw"),
    (0x706d, "aac"),
    (0x674f, "vorbis"),
    (0x6750, "vorbis"),
    (0x6751, "vorbis"),
    (0x676f, "vorbis"),
    (0x6770, "vorbis"),
    (0x6771, "vorbis"),
    (0x704f, "opus"),
    (0xa109, "speex"),
    (0xf1ac, "flac"),
];

/// Codecs whose WAVE tag is only a family marker; the bit depth picks the exact variant.
fn pcm_name(bits: u16) -> &'static str {
    match bits {
        8 => "pcm_u8",
        16 => "pcm_s16le",
        24 => "pcm_s24le",
        32 => "pcm_s32le",
        64 => "pcm_s64le",
        _ => "pcm_s16le",
    }
}

pub fn video(bytes: [u8; 4]) -> Codec {
    if let Some((_, name)) = VIDEO
        .iter()
        .find(|(tag, _)| tag.eq_ignore_ascii_case(&bytes))
    {
        return by_name(name);
    }
    // FFmpeg's table is ASCII; a printable unknown tag keeps its spelling so failures are
    // diagnosable instead of all collapsing into one opaque name.
    let text: String = bytes
        .iter()
        .map(|&b| {
            if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    Codec::Other(text)
}

/// WAVEFORMATEX tag mapping. `bits` only matters for the PCM family, as in FFmpeg.
pub fn audio(tag: u16, bits: u16) -> Codec {
    match tag {
        0x0001 => by_name(pcm_name(bits)),
        0x0003 => {
            if bits == 64 {
                by_name("pcm_f64le")
            } else {
                by_name("pcm_f32le")
            }
        }
        _ => match AUDIO.iter().find(|(t, _)| *t == tag) {
            Some((_, name)) => by_name(name),
            None => Codec::Other(format!("0x{tag:04x}")),
        },
    }
}

/// Channel-mask GUID sub-format used by WAVEFORMATEXTENSIBLE. Only the formats AVI actually
/// carries are special-cased; the standard base GUID falls through to the 16-bit tag.
pub fn guid(subformat: &[u8; 16], bits: u16) -> Option<Codec> {
    const EAC3: [u8; 16] = [
        0xaf, 0x87, 0xfb, 0xa7, 0x02, 0x2d, 0xfb, 0x42, 0xa4, 0xd4, 0x05, 0xcd, 0x93, 0x84, 0x3b,
        0xdd,
    ];
    const AC3: [u8; 16] = [
        0x2c, 0x80, 0x6d, 0xe0, 0x46, 0xdb, 0xcf, 0x11, 0xb4, 0xd1, 0x00, 0x80, 0x5f, 0x6c, 0xbb,
        0xea,
    ];
    const MP2: [u8; 16] = [
        0x2b, 0x80, 0x6d, 0xe0, 0x46, 0xdb, 0xcf, 0x11, 0xb4, 0xd1, 0x00, 0x80, 0x5f, 0x6c, 0xbb,
        0xea,
    ];
    if *subformat == EAC3 {
        Some(Codec::Eac3)
    } else if *subformat == AC3 {
        Some(Codec::Ac3)
    } else if *subformat == MP2 {
        Some(Codec::Mp2)
    } else if subformat[4..]
        == [
            0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
        ]
    {
        let tag = u16::from_le_bytes([subformat[0], subformat[1]]);
        Some(audio(tag, bits))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_tags_keep_their_ffmpeg_names() {
        assert_eq!(video(fourcc("XVID")), Codec::Mpeg4Asp);
        assert_eq!(video(fourcc("H264")), Codec::H264);
        assert_eq!(video(fourcc("MJPG")), Codec::Other("mjpeg".into()));
        assert_eq!(video(fourcc("LAGS")), Codec::Other("lagarith".into()));
        assert_eq!(
            video(fourcc("ZZZZ")),
            Codec::Other("ZZZZ".into()),
            "unknown printable tags stay readable"
        );
        assert_eq!(audio(0x0055, 0), Codec::Mp3);
        assert_eq!(audio(0x2000, 16), Codec::Ac3);
        assert_eq!(audio(0x0001, 8), Codec::Other("pcm_u8".into()));
        assert_eq!(audio(0x0001, 16), Codec::Pcm);
        assert_eq!(audio(0x0001, 24), Codec::Other("pcm_s24le".into()));
    }
}

#[cfg(test)]
mod case_tests {
    use super::*;
    #[test]
    fn known_video_fourccs_are_case_insensitive_like_the_bridge() {
        for &(tag, name) in VIDEO {
            if tag.iter().all(u8::is_ascii_alphanumeric) {
                assert_eq!(
                    video(tag.map(|b| b.to_ascii_lowercase())),
                    by_name(name),
                    "{tag:?}"
                );
            }
        }
        assert_eq!(video(*b"xvid"), Codec::Mpeg4Asp);
        assert_eq!(video(*b"zZzZ"), Codec::Other("zZzZ".into()));
    }
}
