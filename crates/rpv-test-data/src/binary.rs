//! Pure-Rust container transforms ported from `generate-containers.py`,
//! `generate-avi.sh`, and `avi-opendml.py`.

use std::collections::BTreeMap;

/// Widen MP4 `stco` chunk offsets to `co64` and use a 64-bit extended size for `moov`
/// without moving the preceding `mdat`.
pub fn wide_movie(blob: &[u8]) -> Result<Vec<u8>, String> {
    let mut result = Vec::with_capacity(blob.len() + 64);
    let mut at = 0usize;
    while at < blob.len() {
        if at + 8 > blob.len() {
            return Err("truncated MP4 box header".to_string());
        }
        let size =
            u32::from_be_bytes([blob[at], blob[at + 1], blob[at + 2], blob[at + 3]]) as usize;
        let mut kind: [u8; 4] = [blob[at + 4], blob[at + 5], blob[at + 6], blob[at + 7]];
        if size < 8 || at + size > blob.len() {
            return Err(format!("invalid MP4 box size {size} at offset {at}"));
        }
        let raw_payload = &blob[at + 8..at + size];
        let payload = match &kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => wide_movie(raw_payload)?,
            b"stco" => {
                if raw_payload.len() < 8 {
                    return Err("truncated stco box".to_string());
                }
                let count = u32::from_be_bytes([
                    raw_payload[4],
                    raw_payload[5],
                    raw_payload[6],
                    raw_payload[7],
                ]) as usize;
                let expected = 8usize
                    .checked_add(count.checked_mul(4).ok_or("stco count overflow")?)
                    .ok_or("stco size overflow")?;
                if raw_payload.len() < expected {
                    return Err("truncated stco entries".to_string());
                }
                let mut out = Vec::with_capacity(8 + count * 8);
                out.extend_from_slice(&raw_payload[..8]);
                for i in 0..count {
                    let off = 8 + i * 4;
                    let val = u32::from_be_bytes([
                        raw_payload[off],
                        raw_payload[off + 1],
                        raw_payload[off + 2],
                        raw_payload[off + 3],
                    ]);
                    out.extend_from_slice(&u64::from(val).to_be_bytes());
                }
                kind = *b"co64";
                out
            }
            _ => raw_payload.to_vec(),
        };

        if &kind == b"moov" {
            result.extend_from_slice(&1u32.to_be_bytes());
            result.extend_from_slice(&kind);
            result.extend_from_slice(&((16 + payload.len()) as u64).to_be_bytes());
            result.extend_from_slice(&payload);
        } else {
            let new_size = (8 + payload.len()) as u32;
            result.extend_from_slice(&new_size.to_be_bytes());
            result.extend_from_slice(&kind);
            result.extend_from_slice(&payload);
        }
        at += size;
    }
    Ok(result)
}

fn read_u32_le(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn write_u16_le(data: &mut [u8], off: usize, v: u16) {
    data[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn write_u32_le(data: &mut [u8], off: usize, v: u32) {
    data[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_u64_le(data: &mut [u8], off: usize, v: u64) {
    data[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn riff_chunk(tag: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
    out.extend_from_slice(&tag);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        out.push(0);
    }
    out
}

fn iter_chunks(data: &[u8], mut at: usize, end: usize) -> Vec<(usize, [u8; 4], usize)> {
    let mut out = Vec::new();
    while at + 8 <= end {
        let tag = [data[at], data[at + 1], data[at + 2], data[at + 3]];
        let size = read_u32_le(data, at + 4) as usize;
        out.push((at, tag, size));
        at = at.saturating_add(8 + size + (size & 1));
    }
    out
}

/// Remove the trailing `idx1` chunk and clear `AVIF_HASINDEX` (`0x10`) in `avih`.
pub fn strip_avi_idx1(src: &[u8]) -> Result<Vec<u8>, String> {
    let mut data = src.to_vec();
    for (at, tag, size) in iter_chunks(&data, 12, data.len()) {
        if &tag == b"idx1" {
            let end = (at + 8 + size + (size & 1)).min(data.len());
            data.drain(at..end);
            let new_riff_len = (data.len() - 8) as u32;
            write_u32_le(&mut data, 4, new_riff_len);
            break;
        }
    }
    let avih = data
        .windows(4)
        .position(|w| w == b"avih")
        .ok_or("missing avih chunk in AVI")?;
    if avih + 24 > data.len() {
        return Err("truncated avih chunk in AVI".to_string());
    }
    let flags = read_u32_le(&data, avih + 20);
    write_u32_le(&mut data, avih + 20, flags & !0x10);
    Ok(data)
}

type MoviChunk = ([u8; 4], Vec<u8>);
type MoviEntry = (usize, [u8; 4], usize);

fn build_movi(items: &[MoviChunk]) -> (Vec<u8>, Vec<MoviEntry>) {
    let mut body = Vec::new();
    body.extend_from_slice(b"movi");
    let mut heads = Vec::with_capacity(items.len());
    for (tag, payload) in items {
        heads.push((body.len(), *tag, payload.len()));
        body.extend_from_slice(&riff_chunk(*tag, payload));
    }
    (body, heads)
}

fn make_ix(base: u64, heads: &[(usize, [u8; 4], usize)], stream_tag: [u8; 4]) -> Vec<u8> {
    let entries: Vec<(usize, usize)> = heads
        .iter()
        .filter(|(_, tag, _)| *tag == stream_tag)
        .map(|(h, _, s)| (*h, *s))
        .collect();
    let mut out = vec![0u8; 24 + entries.len() * 8];
    write_u16_le(&mut out, 0, 2); // wLongsPerEntry
    out[2] = 0; // bIndexSubType
    out[3] = 1; // bIndexType = AVI_INDEX_OF_CHUNKS
    write_u32_le(&mut out, 4, entries.len() as u32);
    out[8..12].copy_from_slice(&stream_tag);
    write_u64_le(&mut out, 12, base);
    for (i, (header, size)) in entries.iter().enumerate() {
        let off = 24 + i * 8;
        write_u32_le(&mut out, off, (*header + 8) as u32);
        write_u32_le(&mut out, off + 4, *size as u32);
    }
    out
}

fn patch_super(out: &mut [u8], at: usize, paths: &BTreeMap<([u8; 4], u32), (u64, u32)>) {
    let data = at + 8;
    let stream_tag = [out[data + 8], out[data + 9], out[data + 10], out[data + 11]];
    let count = read_u32_le(out, data + 4);
    for k in 0..count {
        if let Some(&(offset, size)) = paths.get(&(stream_tag, k)) {
            let entry = data + 24 + (k as usize) * 16;
            write_u64_le(out, entry, offset);
            write_u32_le(out, entry + 8, size);
            write_u32_le(out, entry + 12, 0);
        }
    }
}

/// Rewrite a simple AVI as a two-segment OpenDML file (`AVI ` + `AVIX`) with `indx`/`ix##`
/// indexes, preserving all media chunks byte-for-byte.
pub fn build_opendml_avi(data: &[u8]) -> Result<Vec<u8>, String> {
    let (hdrl_start, hdrl_end) = iter_chunks(data, 12, data.len())
        .into_iter()
        .find(|(at, tag, _)| tag == b"LIST" && data.get(at + 8..at + 12) == Some(b"hdrl"))
        .map(|(at, _, size)| (at, at + 8 + size))
        .ok_or("missing hdrl LIST in AVI")?;

    let (movi_at, movi_end) = iter_chunks(data, hdrl_end, data.len())
        .into_iter()
        .find(|(at, tag, _)| tag == b"LIST" && data.get(at + 8..at + 12) == Some(b"movi"))
        .map(|(at, _, size)| (at + 12, at + 8 + size))
        .ok_or("missing movi LIST in AVI")?;

    let media: Vec<([u8; 4], Vec<u8>)> = iter_chunks(data, movi_at, movi_end)
        .into_iter()
        .map(|(at, tag, size)| (tag, data[at + 8..at + 8 + size].to_vec()))
        .collect();

    // Rebuild hdrl with an `indx` super-index inside each `strl`.
    let mut hdrl_body = Vec::new();
    for (at, tag, size) in iter_chunks(data, hdrl_start + 12, hdrl_end) {
        if &tag == b"LIST" && data.get(at + 8..at + 12) == Some(b"strl") {
            let mut strl = data[at + 12..at + 8 + size].to_vec();
            let mut stream_tag = *b"00dc";
            for (a2, t2, _) in iter_chunks(data, at + 12, at + 8 + size) {
                if &t2 == b"strh" && data.get(a2 + 8..a2 + 12) == Some(b"auds") {
                    stream_tag = *b"01wb";
                }
            }
            let mut index = vec![0u8; 24 + 2 * 16];
            write_u16_le(&mut index, 0, 4); // wLongsPerEntry
            write_u32_le(&mut index, 4, 2); // nEntriesInUse
            index[8..12].copy_from_slice(&stream_tag);
            strl.extend_from_slice(&riff_chunk(*b"indx", &index));
            let mut list_payload = Vec::with_capacity(4 + strl.len());
            list_payload.extend_from_slice(b"strl");
            list_payload.extend_from_slice(&strl);
            hdrl_body.extend_from_slice(&riff_chunk(*b"LIST", &list_payload));
        } else {
            let end = (at + 8 + size + (size & 1)).min(data.len());
            hdrl_body.extend_from_slice(&data[at..end]);
        }
    }
    let mut hdrl_list_payload = Vec::with_capacity(4 + hdrl_body.len());
    hdrl_list_payload.extend_from_slice(b"hdrl");
    hdrl_list_payload.extend_from_slice(&hdrl_body);
    let hdrl = riff_chunk(*b"LIST", &hdrl_list_payload);

    let half = media.len() / 2;
    let (movi1, heads1) = build_movi(&media[..half]);
    let (movi2, heads2) = build_movi(&media[half..]);
    let movi1_chunk = riff_chunk(*b"LIST", &movi1);
    let movi2_chunk = riff_chunk(*b"LIST", &movi2);

    let mut streams: Vec<[u8; 4]> = media.iter().map(|(t, _)| *t).collect();
    streams.sort();
    streams.dedup();

    let base1 = (12 + hdrl.len() + 8) as u64;
    let mut tail1 = Vec::new();
    let mut ix1_sizes = Vec::with_capacity(streams.len());
    for (i, &s) in streams.iter().enumerate() {
        let tag = [b'i', b'x', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
        let chunk = riff_chunk(tag, &make_ix(base1, &heads1, s));
        ix1_sizes.push(chunk.len());
        tail1.extend_from_slice(&chunk);
    }

    let mut body1 = Vec::new();
    body1.extend_from_slice(b"AVI ");
    body1.extend_from_slice(&hdrl);
    body1.extend_from_slice(&movi1_chunk);
    body1.extend_from_slice(&tail1);
    let riff1_len = 8 + body1.len();

    let base2 = (riff1_len + 12 + 8) as u64;
    let mut tail2 = Vec::new();
    let mut ix2_sizes = Vec::with_capacity(streams.len());
    for (i, &s) in streams.iter().enumerate() {
        let tag = [b'i', b'x', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
        let chunk = riff_chunk(tag, &make_ix(base2, &heads2, s));
        ix2_sizes.push(chunk.len());
        tail2.extend_from_slice(&chunk);
    }

    let mut body2 = Vec::new();
    body2.extend_from_slice(b"AVIX");
    body2.extend_from_slice(&movi2_chunk);
    body2.extend_from_slice(&tail2);

    let mut out = Vec::with_capacity(riff1_len + 8 + body2.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body1.len() as u32).to_le_bytes());
    out.extend_from_slice(&body1);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body2.len() as u32).to_le_bytes());
    out.extend_from_slice(&body2);

    let mut paths = BTreeMap::new();
    let mut at = 12 + hdrl.len() + movi1_chunk.len();
    for (i, &s) in streams.iter().enumerate() {
        let sz = ix1_sizes[i];
        paths.insert((s, 0), (at as u64, sz as u32));
        at += sz;
    }
    let mut at2 = riff1_len + 12 + movi2_chunk.len();
    for (i, &s) in streams.iter().enumerate() {
        let sz = ix2_sizes[i];
        paths.insert((s, 1), (at2 as u64, sz as u32));
        at2 += sz;
    }

    // Skip the outer `RIFF`+`AVI ` (12 bytes) and `LIST`+`hdrl` header (12 bytes).
    let hdrl_scan = iter_chunks(&out, 24, 12 + hdrl.len());
    for (pos, tag, size) in hdrl_scan {
        if &tag == b"indx" {
            patch_super(&mut out, pos, &paths);
        } else if &tag == b"LIST" && out.get(pos + 8..pos + 12) == Some(b"strl") {
            let inner = iter_chunks(&out, pos + 12, pos + 8 + size);
            for (a2, t2, _) in inner {
                if &t2 == b"indx" {
                    patch_super(&mut out, a2, &paths);
                }
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + payload.len());
        v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        v.extend_from_slice(&kind);
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn wide_movie_widens_stco_and_moov() {
        let mut stco_payload = vec![0u8; 16];
        stco_payload[4..8].copy_from_slice(&2u32.to_be_bytes());
        stco_payload[8..12].copy_from_slice(&0x100u32.to_be_bytes());
        stco_payload[12..16].copy_from_slice(&0x200u32.to_be_bytes());
        let stbl = mp4_box(*b"stbl", &mp4_box(*b"stco", &stco_payload));
        let moov = mp4_box(*b"moov", &stbl);
        let mdat = mp4_box(*b"mdat", &[1, 2, 3, 4]);
        let mut input = mdat.clone();
        input.extend_from_slice(&moov);

        let out = wide_movie(&input).unwrap();
        assert_eq!(&out[..mdat.len()], &mdat[..]);
        let moov_off = mdat.len();
        assert_eq!(
            u32::from_be_bytes(out[moov_off..moov_off + 4].try_into().unwrap()),
            1
        );
        assert_eq!(&out[moov_off + 4..moov_off + 8], b"moov");
        let ext_len = u64::from_be_bytes(out[moov_off + 8..moov_off + 16].try_into().unwrap());
        assert_eq!(ext_len as usize, out.len() - moov_off);
        // Inside moov -> stbl -> co64.
        let co64_off = moov_off + 16 + 8;
        assert_eq!(&out[co64_off + 4..co64_off + 8], b"co64");
        assert_eq!(
            u64::from_be_bytes(out[co64_off + 16..co64_off + 24].try_into().unwrap()),
            0x100
        );
        assert_eq!(
            u64::from_be_bytes(out[co64_off + 24..co64_off + 32].try_into().unwrap()),
            0x200
        );
    }

    fn synth_avi() -> Vec<u8> {
        let mut avih = vec![0u8; 56];
        write_u32_le(&mut avih, 12, 0x10); // AVIF_HASINDEX at offset 12 from payload (20 from chunk)
        let strh_v = b"vids".to_vec();
        let strh_a = b"auds".to_vec();
        let strl_v = riff_chunk(
            *b"LIST",
            &[b"strl".as_slice(), &riff_chunk(*b"strh", &strh_v)].concat(),
        );
        let strl_a = riff_chunk(
            *b"LIST",
            &[b"strl".as_slice(), &riff_chunk(*b"strh", &strh_a)].concat(),
        );
        let hdrl = riff_chunk(
            *b"LIST",
            &[
                b"hdrl".as_slice(),
                &riff_chunk(*b"avih", &avih),
                &strl_v,
                &strl_a,
            ]
            .concat(),
        );
        let movi = riff_chunk(
            *b"LIST",
            &[
                b"movi".as_slice(),
                &riff_chunk(*b"00dc", &[1, 2, 3]),
                &riff_chunk(*b"01wb", &[4, 5]),
                &riff_chunk(*b"00dc", &[6, 7, 8, 9]),
                &riff_chunk(*b"01wb", &[10, 11, 12]),
            ]
            .concat(),
        );
        let idx1 = riff_chunk(*b"idx1", &[0u8; 32]);
        let body = [b"AVI ".as_slice(), &hdrl, &movi, &idx1].concat();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn strip_avi_idx1_removes_index_and_flag() {
        let avi = synth_avi();
        let stripped = strip_avi_idx1(&avi).unwrap();
        assert!(stripped.len() < avi.len());
        assert_eq!(read_u32_le(&stripped, 4) as usize, stripped.len() - 8);
        assert!(
            iter_chunks(&stripped, 12, stripped.len())
                .iter()
                .all(|(_, t, _)| t != b"idx1")
        );
        let avih = stripped.windows(4).position(|w| w == b"avih").unwrap();
        assert_eq!(read_u32_le(&stripped, avih + 20) & 0x10, 0);
    }

    #[test]
    fn build_opendml_avi_emits_two_segments_and_valid_super_index() {
        let avi = synth_avi();
        let odm = build_opendml_avi(&avi).unwrap();
        let top = iter_chunks(&odm, 0, odm.len());
        assert_eq!(top.len(), 2);
        assert_eq!(&odm[top[0].0 + 8..top[0].0 + 12], b"AVI ");
        assert_eq!(&odm[top[1].0 + 8..top[1].0 + 12], b"AVIX");
        let indx_pos = odm.windows(4).position(|w| w == b"indx").unwrap();
        let first_ix_off =
            u64::from_le_bytes(odm[indx_pos + 32..indx_pos + 40].try_into().unwrap()) as usize;
        assert!(odm[first_ix_off..first_ix_off + 2].eq(b"ix"));
    }
}
