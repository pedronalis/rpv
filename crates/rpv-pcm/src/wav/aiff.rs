//! Interleaved AIFF/AIFF-C shares PCM packetization and seeks with WAV.
use super::*;

pub fn is_aiff(head: &[u8]) -> bool {
    head.len() >= 12 && &head[..4] == b"FORM" && matches!(&head[8..12], b"AIFF" | b"AIFC")
}

fn be32(data: &[u8]) -> u32 {
    u32::from_be_bytes(data[..4].try_into().unwrap())
}

fn bad() -> Error {
    Error::Invalid("invalid or truncated AIFF".into())
}

fn rate(bytes: &[u8]) -> Result<u32> {
    // Extended 80-bit float, explicit leading bit, positive integral sample rate.
    let exp = u16::from_be_bytes(bytes[..2].try_into().unwrap());
    let mantissa = u64::from_be_bytes(bytes[2..10].try_into().unwrap());
    if !(16383..=16402).contains(&exp) || mantissa >> 63 != 1 {
        return Err(bad());
    }
    let shift = 63 - (exp - 16383);
    if mantissa.trailing_zeros() < u32::from(shift) {
        return Err(Error::Unsupported("fractional AIFF rate".into()));
    }
    Ok((mantissa >> shift) as u32)
}

impl WavDemuxer {
    pub(super) fn from_aiff(
        mut input: BufReader<Box<dyn Input>>,
        head: &[u8],
        length: u64,
    ) -> Result<Self> {
        let end = 8 + u64::from(be32(&head[4..]));
        if end > length {
            return Err(bad());
        }
        let compressed = &head[8..12] == b"AIFC";
        let mut comm = None;
        let mut sound = None;
        let mut chan = None;
        let mut at = 12;
        for _ in 0..65536 {
            if at + 8 > end {
                break;
            }
            let chunk = read_at(&mut input, at, 8)?;
            if chunk.len() != 8 {
                return Err(bad());
            }
            let bytes = u64::from(be32(&chunk[4..]));
            at += 8;
            if at + bytes > end {
                return Err(bad());
            }
            match &chunk[..4] {
                b"COMM" if comm.is_none() => {
                    let need = if compressed { 22 } else { 18 };
                    if bytes < need {
                        return Err(bad());
                    }
                    let raw = read_at(&mut input, at, need as usize)?;
                    if raw.len() != need as usize {
                        return Err(bad());
                    }
                    comm = Some(raw);
                }
                b"CHAN" => {
                    if bytes < 12 || chan.is_some() {
                        return Err(bad());
                    }
                    let raw = read_at(&mut input, at, 12)?;
                    if raw.len() != 12 {
                        return Err(bad());
                    }
                    chan = Some((be32(&raw), be32(&raw[4..])));
                }
                b"SSND" if sound.is_none() => {
                    if bytes < 8 {
                        return Err(bad());
                    }
                    let raw = read_at(&mut input, at, 8)?;
                    if raw.len() != 8 {
                        return Err(bad());
                    }
                    sound = Some((at + 8 + u64::from(be32(&raw)), at + bytes));
                }
                _ => {}
            }
            at += bytes + (bytes & 1);
        }
        let c = comm.ok_or_else(bad)?;
        let (data_start, limit) = sound.ok_or_else(bad)?;
        let channels = u16::from_be_bytes(c[..2].try_into().unwrap());
        let frames = be32(&c[2..]);
        let bits = u16::from_be_bytes(c[6..8].try_into().unwrap());
        let sample_rate = rate(&c[8..18])?;
        if !(1..=16).contains(&channels) || frames == 0 {
            return Err(bad());
        }
        // AIFF 1.3 interleaving differs from the WAV defaults. An explicit
        // Core Audio layout takes precedence, including after the SSND chunk.
        let mask = match (chan, channels) {
            (Some((0x10000, bitmap)), _)
                if bitmap.count_ones() == u32::from(channels) && bitmap & !0x3ffff == 0 =>
            {
                bitmap
            }
            (None | Some((0x640001, _)), 1) => 4,
            (None | Some((0x650002, _)), 2) => 3,
            (None | Some((0x710003, _)), 3) => 7,
            (None | Some((0x6c0004, _)), 4) => 0x33,
            (Some((0x730004, _)), 4) => 0x107,
            (Some((0x750005, _)), 5) => 0x37,
            (Some((0x790006, _)), 6) => 0x3f,
            (Some((0x7e0008, _)), 8) => 0xff,
            (None, 6) => 0x1c7,
            _ => {
                return Err(Error::Unsupported(format!(
                    "AIFF channel layout ({channels} channels)"
                )));
            }
        };
        let tag = if compressed { &c[18..22] } else { &b"NONE"[..] };
        let format = match (tag, bits) {
            (b"NONE" | b"twos" | b"sowt", 8) => "pcm_s8".into(),
            (b"NONE" | b"twos", 16 | 24 | 32 | 64) => format!("pcm_s{bits}be"),
            (b"sowt", 16 | 24 | 32 | 64) => format!("pcm_s{bits}le"),
            (b"fl32" | b"FL32", 32) => "pcm_f32be".into(),
            (b"fl64" | b"FL64", 64) => "pcm_f64be".into(),
            _ => {
                return Err(Error::Unsupported(format!(
                    "AIFF codec {tag:?}, {bits} bits"
                )));
            }
        };
        let align = u64::from(channels) * u64::from(bits / 8);
        let data_end = data_start + u64::from(frames) * align;
        if data_end > limit {
            return Err(bad());
        }
        Ok(Self {
            input,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: Codec::Other(format),
                time_base: Rational {
                    num: 1,
                    den: i64::from(sample_rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: vec![],
                width: 0,
                height: 0,
                sample_rate,
                channels,
            }],
            attachments: vec![],
            coding: AudioCoding {
                block_align: align as u32,
                bit_rate: u64::from(sample_rate) * align * 8,
                bits_per_sample: u32::from(bits),
            },
            body: Body::Blocks {
                block_align: align,
                samples_per_block: 1,
                // Bound the duration before resampling even at unusually low rates.
                packet: align * u64::from((sample_rate / 10).clamp(1, 4096)),
            },
            data_start,
            data_end,
            pos: data_start,
            duration: Some(Duration::from_secs_f64(
                f64::from(frames) / f64::from(sample_rate),
            )),
            mask,
            aiff_swap_centers: chan.is_none() && channels == 6,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pcm_chunks_survive_offsets_padding_and_seeks() {
        let mut data=b"FORM\0\0\0\0AIFFJUNK\0\0\0\x01a\0COMM\0\0\0\x12\0\x01\0\0\0\x02\0\x10\x40\x0e\xac\x44\0\0\0\0\0\0SSND\0\0\0\x0e\0\0\0\x02\0\0\0\0xx\0\x01\0\x02".to_vec();
        let size = (data.len() - 8) as u32;
        data[4..8].copy_from_slice(&size.to_be_bytes());
        let mut unknown = data.clone();
        unknown[31] = 9;
        assert!(matches!(
            WavDemuxer::from_bytes(unknown),
            Err(Error::Unsupported(_))
        ));
        let mut d = WavDemuxer::from_bytes(data.clone()).unwrap();
        assert_eq!(d.streams()[0].sample_rate, 44100);
        assert_eq!(d.audio_channel_mask(0), Some(4));
        assert_eq!(d.read_packet().unwrap().unwrap().data, [0, 1, 0, 2]);
        d.seek(Duration::from_micros(24), SeekMode::Exact).unwrap();
        assert_eq!(d.read_packet().unwrap().unwrap().data, [0, 2]);
        assert!(d.read_packet().unwrap().is_none());
        for i in 0..data.len() {
            assert!(WavDemuxer::from_bytes(data[..i].to_vec()).is_err())
        }
        data[38..48].copy_from_slice(&[0x3f, 0xff, 0x80, 0, 0, 0, 0, 0, 0, 0]);
        let mut slow = WavDemuxer::from_bytes(data.clone()).unwrap();
        assert_eq!(slow.read_packet().unwrap().unwrap().duration, Some(1));
        data[38] = 0xff;
        assert!(WavDemuxer::from_bytes(data).is_err());
    }
}
