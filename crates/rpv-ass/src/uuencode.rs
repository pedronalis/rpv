//! The ASS flavor of uuencode used by `[Fonts]` and `[Graphics]`.
//!
//! It is not real uuencode: there is no per-line length byte. Every accepted character (33..=96)
//! carries six bits, four characters make three bytes, lines may wrap anywhere, and a final short
//! group carries one or two bytes. This matches the decoder in libass and Aegisub.

/// Decodes one embedded file body. Carriage returns, line feeds and other non-data bytes are
/// ignored by masking them with the six-bit alphabet, exactly like libass.
pub fn decode_uuencode(encoded: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(encoded.len());
    let mut group = [0u8; 4];
    let mut count = 0usize;

    for byte in encoded.bytes() {
        if byte == b'\r' || byte == b'\n' || byte == 0 {
            continue;
        }
        group[count] = byte.wrapping_sub(33) & 0x3f;
        count += 1;
        if count == 4 {
            push_group(&group, 4, &mut data);
            count = 0;
        }
    }

    if count > 1 {
        push_group(&group, count, &mut data);
    }
    data
}

fn push_group(group: &[u8; 4], count: usize, out: &mut Vec<u8>) {
    out.push((group[0] << 2) | (group[1] >> 4));
    if count >= 3 {
        out.push(((group[1] & 0x0f) << 4) | (group[2] >> 2));
    }
    if count >= 4 {
        out.push(((group[2] & 0x03) << 6) | group[3]);
    }
}
