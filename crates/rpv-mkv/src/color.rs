use rpv_core::video_metadata::{
    ChromaLocation, ContentLight, FrameMetadata, MasteringDisplay, Origin, Range, Tagged,
};
pub(super) fn parse(bytes: &[u8]) -> super::Result<FrameMetadata> {
    let mut m = FrameMetadata::unspecified(8);
    m.color.origin = Origin::Container;
    let mut h = 0;
    let mut v = 0;
    let mut light = ContentLight {
        max_cll: None,
        max_fall: None,
    };
    for (id, b) in super::elements(bytes)? {
        if id == 0x55d0 {
            let mut values = [None; 10];
            for (id, b) in super::elements(b)? {
                if (0x55d1..=0x55da).contains(&id) {
                    let Ok(f) = super::float(b) else { continue };
                    let scale = if id <= 0x55d8 { 50_000.0 } else { 10_000.0 };
                    let max = if id <= 0x55d8 {
                        50_000.0
                    } else {
                        u32::MAX as f64
                    };
                    let value = (f * scale).round();
                    if f.is_finite() && value >= 0.0 && value <= max {
                        values[(id - 0x55d1) as usize] = Some(value as u32);
                    }
                }
            }
            let pair = |i| Some([values[i]? as u16, values[i + 1]? as u16]);
            let hdr = MasteringDisplay {
                primaries: pair(0)
                    .zip(pair(2))
                    .zip(pair(4))
                    .map(|((r, g), b)| [r, g, b]),
                white: pair(6),
                max_luminance: values[8],
                min_luminance: values[9],
            };
            if values.iter().any(Option::is_some) {
                m.mastering = Some(Tagged {
                    value: hdr,
                    origin: Origin::Container,
                });
            }
            continue;
        }
        if !matches!(id, 0x55b1 | 0x55b2 | 0x55b7..=0x55bd) {
            continue;
        }
        let value = super::uint(b)?;
        match id {
            0x55b1 | 0x55ba | 0x55bb => {
                if let Ok(value) = u16::try_from(value) {
                    match id {
                        0x55b1 => {
                            m.color.value.matrix = value;
                            m.presence.matrix = true
                        }
                        0x55ba => {
                            m.color.value.transfer = value;
                            m.presence.transfer = true
                        }
                        _ => {
                            m.color.value.primaries = value;
                            m.presence.primaries = true
                        }
                    }
                }
            }
            0x55b2 => {
                if let Ok(value) = u8::try_from(value) {
                    m.color.value.bit_depth = value;
                }
            }
            0x55b7 => h = value,
            0x55b8 => v = value,
            0x55b9 => {
                if value == 1 || value == 2 {
                    m.color.value.range = if value == 2 {
                        Range::Full
                    } else {
                        Range::Limited
                    };
                    m.presence.range = true;
                }
            }
            0x55bc => light.max_cll = u16::try_from(value).ok(),
            0x55bd => light.max_fall = u16::try_from(value).ok(),
            _ => (),
        }
    }
    m.color.value.chroma_location = match (h, v) {
        (1, 2) => Some(ChromaLocation::Left),
        (2, 2) => Some(ChromaLocation::Center),
        (1, 1) => Some(ChromaLocation::TopLeft),
        (2, 1) => Some(ChromaLocation::Top),
        _ => None,
    };
    m.presence.chroma_location = m.color.value.chroma_location.is_some();
    if light.max_cll.is_some() || light.max_fall.is_some() {
        m.light = Some(Tagged {
            value: light,
            origin: Origin::Container,
        });
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn elem(id: u16, data: &[u8]) -> Vec<u8> {
        [
            id.to_be_bytes().as_slice(),
            &[0x80 | data.len() as u8],
            data,
        ]
        .concat()
    }
    #[test]
    fn partial_mastering_and_range_presence_survive() {
        let mastering = elem(
            0x55d0,
            &[
                elem(0x55d9, &1000.0f64.to_be_bytes()),
                elem(0x55da, &0.0f64.to_be_bytes()),
            ]
            .concat(),
        );
        let m = parse(&[elem(0x55ba, &[16]), elem(0x55bc, &[0]), mastering].concat()).unwrap();
        assert_eq!(m.color.value.transfer, 16);
        assert!(m.presence.transfer);
        assert!(!m.presence.range);
        let hdr = m.mastering.unwrap();
        assert_eq!(hdr.value.max_luminance, Some(10_000_000));
        assert_eq!(hdr.value.min_luminance, Some(0));
        assert_eq!(hdr.value.primaries, None);
        assert_eq!(m.light.unwrap().value.max_cll, Some(0));
        assert_eq!(m.color.origin, Origin::Container);
    }
    #[test]
    fn chroma_coordinates_and_invalid_float_are_explicit() {
        let m = parse(
            &[
                elem(0x55b7, &[1]),
                elem(0x55b8, &[2]),
                elem(0x55b9, &[2]),
                elem(0x55d0, &elem(0x55d9, &f64::NAN.to_be_bytes())),
            ]
            .concat(),
        )
        .unwrap();
        assert_eq!(m.color.value.chroma_location, Some(ChromaLocation::Left));
        assert!(m.presence.range);
        assert_eq!(m.color.value.range, Range::Full);
        assert!(m.mastering.is_none());
    }
}
