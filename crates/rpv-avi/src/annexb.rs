//! Annex B parameter-set extraction for AVI files whose `strf` carries no extradata.
//!
//! FFmpeg's `extract_extradata` bitstream filter lifts the leading SPS/PPS (H.264) or
//! VPS/SPS/PPS (HEVC) out of the first packet, keeping their Annex B start codes. AVI has
//! no place for them in `BITMAPINFOHEADER`, so the demuxer does the same lift.
use rpv_core::Codec;

struct Nal {
    start: usize,
    end: usize,
}

fn nals(data: &[u8]) -> Vec<Nal> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            // Keep a zero that precedes a four-byte start code in the NAL payload:
            // FFmpeg's splitter does the same and the resulting extradata carries it.
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut result = Vec::with_capacity(starts.len());
    for (n, &(_, start)) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map_or(data.len(), |&(code, _)| code);
        result.push(Nal { start, end });
    }
    result
}

/// Parameter sets in the order they appear, with three-byte start codes.
pub fn extradata(codec: &Codec, data: &[u8]) -> Option<Vec<u8>> {
    let wanted: &[u8] = match codec {
        Codec::H264 => &[7, 8],
        Codec::Hevc => &[32, 33, 34],
        _ => return None,
    };
    let mut out = Vec::new();
    for nal in nals(data) {
        if nal.start >= nal.end || nal.end > data.len() {
            continue;
        }
        let kind = match codec {
            Codec::H264 => data[nal.start] & 0x1f,
            Codec::Hevc => (data[nal.start] >> 1) & 0x3f,
            _ => continue,
        };
        if !wanted.contains(&kind) {
            continue;
        }
        let payload = &data[nal.start..nal.end];
        if payload.is_empty() {
            continue;
        }
        out.extend_from_slice(&[0, 0, 1]);
        out.extend_from_slice(payload);
    }
    let has_sps = out.windows(4).any(|w| {
        matches!(codec, Codec::H264 if w[3] & 0x1f == 7)
            || matches!(codec, Codec::Hevc if (w[3] >> 1) & 0x3f == 33)
    });
    has_sps.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_sps_and_pps_are_lifted_with_start_codes() {
        let data = [
            0, 0, 0, 1, 9, 0xf0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0d, 0, 0, 1, 0x68, 0xce, 0x0f, 0xc8,
        ];
        assert_eq!(
            extradata(&Codec::H264, &data).unwrap(),
            vec![
                0, 0, 1, 0x67, 0x42, 0xc0, 0x0d, 0, 0, 1, 0x68, 0xce, 0x0f, 0xc8
            ]
        );
    }

    #[test]
    fn hevc_vps_sps_pps_are_lifted() {
        let data = [
            0, 0, 0, 1, 0x40, 1, 2, 0, 0, 1, 0x42, 3, 4, 0, 0, 1, 0x44, 5, 6,
        ];
        assert_eq!(
            extradata(&Codec::Hevc, &data).unwrap(),
            vec![
                0, 0, 1, 0x40, 1, 2, 0, 0, 1, 0x42, 3, 4, 0, 0, 1, 0x44, 5, 6
            ]
        );
    }
}
