//! FLAC `PICTURE` blocks, also found base64 encoded as `METADATA_BLOCK_PICTURE` comments.
use rpv_core::Attachment;

fn be32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
}

/// Offset of the picture data length field, after the type, MIME type and description.
fn data_length_at(block: &[u8]) -> Option<usize> {
    let mime = be32(block, 4)?;
    let description = be32(block, 8usize.checked_add(mime)?)?;
    12usize
        .checked_add(mime)?
        .checked_add(description)?
        .checked_add(16)
}

/// Picture type and encoded picture of a `PICTURE` block body.
pub(crate) fn parse(block: &[u8]) -> Option<(u32, &[u8])> {
    let kind = be32(block, 0)? as u32;
    let at = data_length_at(block)?;
    let length = be32(block, at)?;
    let data = block.get(at + 4..(at + 4).checked_add(length)?)?;
    Some((kind, data))
}

/// The whole block length a body's own picture length implies.
pub(crate) fn truncated_length(block: &[u8]) -> Option<u64> {
    let at = data_length_at(block)?;
    Some(at as u64 + 4 + be32(block, at)? as u64)
}

/// Keeps the first front cover and the first other picture as attachments.
pub(crate) fn keep(block: &[u8], front: &mut Option<Attachment>, other: &mut Option<Attachment>) {
    let Some((kind, data)) = parse(block) else {
        return;
    };
    if (kind == 3 && front.is_some()) || (kind != 3 && other.is_some()) {
        return;
    }
    let Some(picture) = rpv_core::cover::attachment(data) else {
        return;
    };
    if kind == 3 {
        *front = Some(picture);
    } else {
        *other = Some(picture);
    }
}

/// `PICTURE` bodies carried by `METADATA_BLOCK_PICTURE` entries of a VORBIS_COMMENT block.
pub(crate) fn comment_pictures(block: &[u8]) -> Vec<Vec<u8>> {
    let le32 = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(block.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
    };
    let mut pictures = Vec::new();
    let Some(vendor) = le32(0) else {
        return pictures;
    };
    let Some(mut at) = vendor.checked_add(4) else {
        return pictures;
    };
    let Some(count) = le32(at) else {
        return pictures;
    };
    at += 4;
    for _ in 0..count.min(1 << 16) {
        let Some(length) = le32(at) else {
            break;
        };
        at += 4;
        let Some(item) = at.checked_add(length).and_then(|end| block.get(at..end)) else {
            break;
        };
        at += length;
        const KEY: &[u8] = b"METADATA_BLOCK_PICTURE=";
        if item.len() > KEY.len() && item[..KEY.len()].eq_ignore_ascii_case(KEY) {
            pictures.extend(base64(&item[KEY.len()..]));
        }
    }
    pictures
}

fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut accumulator, mut bits) = (0u32, 0u32);
    for &byte in text {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn block(kind: u32, data: &[u8]) -> Vec<u8> {
        let mut out = kind.to_be_bytes().to_vec();
        out.extend_from_slice(&9u32.to_be_bytes());
        out.extend_from_slice(b"image/png");
        out.extend_from_slice(&1u32.to_be_bytes());
        out.push(b'x');
        out.extend_from_slice(&[0; 16]);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn front_cover_wins_and_comments_carry_pictures() {
        let (mut front, mut other) = (None, None);
        keep(&block(0, PNG), &mut front, &mut other);
        assert!(front.is_none() && other.is_some());
        keep(&block(3, PNG), &mut front, &mut other);
        assert_eq!(&*front.unwrap().data, PNG);
        assert_eq!(
            truncated_length(&block(3, PNG)),
            Some(block(3, PNG).len() as u64)
        );
        let encoded = b"AAAAAwAAAAlpbWFnZS9wbmcAAAAAAAAAAQAAAAEAAAAYAAAAAAAAAAiJUE5HDQoaCg==";
        let item = [b"metadata_block_picture=".as_slice(), encoded].concat();
        let mut comment = 3u32.to_le_bytes().to_vec();
        comment.extend_from_slice(b"rpv");
        comment.extend_from_slice(&2u32.to_le_bytes());
        for entry in [b"TITLE=x".as_slice(), &item] {
            comment.extend_from_slice(&(entry.len() as u32).to_le_bytes());
            comment.extend_from_slice(entry);
        }
        let pictures = comment_pictures(&comment);
        assert_eq!(pictures.len(), 1);
        assert_eq!(parse(&pictures[0]).unwrap().1, b"\x89PNG\r\n\x1a\n");
        assert!(comment_pictures(&comment[..10]).is_empty());
        assert!(parse(&block(3, PNG)[..30]).is_none());
    }
}
