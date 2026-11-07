//! MPEG program stream reader for `.sub` files.
//!
//! VobSub stores each SPU in private stream 1 (`00 00 01 BD`) packets, with the
//! subtitle stream number in the low five bits of the substream id (`0x20+n`).
//! A subtitle can span several PES packets; they are concatenated up to the
//! next `.idx` file position, like FFmpeg's `vobsub_read_packet`.
//!
//! Only the MPEG-PS structure needed by VobSub is interpreted. Pack headers,
//! system headers, padding and other start codes are skipped, and anything
//! damaged stops the extraction instead of producing a partial SPU.

/// A borrowed `.sub` file.
#[derive(Clone, Copy, Debug)]
pub struct SubFile<'a> {
    data: &'a [u8],
}

impl<'a> SubFile<'a> {
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    #[must_use]
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Reassembles the SPU of `stream` that starts at `start` and must end
    /// before `end`. Damaged or missing data yields an empty buffer.
    #[must_use]
    pub fn extract(&self, stream: u32, start: u64, end: u64) -> Vec<u8> {
        let limit = self.data.len();
        let start = usize::try_from(start).map_or(limit, |value| value.min(limit));
        let end = usize::try_from(end).map_or(limit, |value| value.min(limit));
        if start >= end {
            return Vec::new();
        }

        let data = self.data;
        let psize = end - start;
        let mut pos = start;
        let mut total = 0usize;
        let mut spu = Vec::new();
        while pos < end {
            let iteration_start = pos;
            let Some(code_start) = find_start_code(data, pos, end) else {
                break;
            };
            let code = u16::from_be_bytes([data[code_start + 2], data[code_start + 3]]);
            if code == 0x01bd {
                let Some((payload, length, substream)) = read_pes(data, code_start, end) else {
                    // A broken PES header: let the next start code be tried.
                    pos = code_start + 4;
                    continue;
                };
                let packet_size = (payload + length) - iteration_start;
                // FFmpeg stops before a packet that would cross the next
                // timestamp, even when the header was already parsed.
                if total.saturating_add(packet_size) > psize {
                    break;
                }
                total += packet_size;
                if u32::from(substream & 0x1f) != stream {
                    break;
                }
                spu.extend_from_slice(&data[payload..payload + length]);
                pos = payload + length;
                continue;
            }

            // Skip the structures VobSub files wrap around the PES packets.
            pos = code_start + 4;
            match code {
                0x01ba => pos = pos.saturating_add(10).min(end),
                0x01bb | 0x01bc | 0x01be | 0x01bf if pos + 2 <= end => {
                    let length = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
                    pos = pos.saturating_add(2 + length).min(end);
                }
                0x01bb | 0x01bc | 0x01be | 0x01bf => {}
                _ => {}
            }
        }
        spu
    }
}

/// Finds the next MPEG start code in `[from, end)`.
fn find_start_code(data: &[u8], from: usize, end: usize) -> Option<usize> {
    let mut at = from;
    while at + 3 < end {
        if data[at] == 0 && data[at + 1] == 0 && data[at + 2] == 1 {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Skips a PES header starting at its `00 00 01 BD` start code and returns the
/// private-stream payload as `(offset, length, substream id)`.
fn read_pes(data: &[u8], code_start: usize, end: usize) -> Option<(usize, usize, u8)> {
    let mut at = code_start + 4;
    if at + 2 > end {
        return None;
    }
    let mut left = i64::from(u16::from_be_bytes([data[at], data[at + 1]]));
    at += 2;
    if left <= 0 {
        return None;
    }

    // MPEG-PS allows 0xff stuffing before the PES header.
    let mut first;
    loop {
        if left < 1 || at >= end {
            return None;
        }
        first = data[at];
        at += 1;
        left -= 1;
        if first != 0xff {
            break;
        }
    }

    // MPEG-1 style buffer scale/size, followed by the PES header again.
    if first & 0xc0 == 0x40 {
        if left < 2 || at + 2 > end {
            return None;
        }
        at += 2;
        left -= 2;
        if at >= end {
            return None;
        }
        first = data[at];
        at += 1;
        left -= 1;
    }

    if first & 0xe0 == 0x20 {
        // MPEG-1 PES: the first byte is the first byte of the 5-byte PTS.
        if left < 4 || at + 4 > end {
            return None;
        }
        at += 4;
        left -= 4;
        if first & 0x10 != 0 {
            if left < 5 || at + 5 > end {
                return None;
            }
            at += 5;
            left -= 5;
        }
    } else if first & 0xc0 == 0x80 {
        // MPEG-2 PES: flags and header length, then the optional fields.
        if left < 2 || at + 2 > end {
            return None;
        }
        let header_length = i64::from(data[at + 1]);
        at += 2;
        left -= 2;
        if header_length > left || at + usize::try_from(header_length).ok()? > end {
            return None;
        }
        at += usize::try_from(header_length).ok()?;
        left -= header_length;
    } else if first != 0x0f {
        return None;
    }

    if left < 1 || at >= end {
        return None;
    }
    let substream = data[at];
    at += 1;
    left -= 1;
    let remaining = end.checked_sub(at)?;
    let length = usize::try_from(left).ok()?.min(remaining);
    Some((at, length, substream))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack() -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0xba];
        out.extend_from_slice(&[0x40; 10]);
        out
    }

    fn pes(substream: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![0x80, 0x80, 0x05, 0x21, 0x00, 0x01, 0x00, 0x01];
        body.push(substream);
        body.extend_from_slice(payload);
        let mut out = vec![0, 0, 1, 0xbd];
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn extracts_one_pes_payload_after_pack_headers() {
        let data = [pack(), pes(0x20, b"spu bytes"), vec![0; 32]].concat();
        let file = SubFile::new(&data);
        assert_eq!(file.extract(0, 0, data.len() as u64), b"spu bytes");
    }

    #[test]
    fn concatenates_split_pes_packets() {
        let mut data = pack();
        data.extend_from_slice(&pes(0x20, b"first "));
        data.extend_from_slice(&pes(0x20, b"second"));
        let file = SubFile::new(&data);
        assert_eq!(file.extract(0, 0, data.len() as u64), b"first second");
    }

    #[test]
    fn filters_by_substream_and_stops_at_another_track() {
        let mut data = pes(0x20, b"track zero");
        data.extend_from_slice(&pes(0x21, b"track one"));
        data.extend_from_slice(&pes(0x20, b"track zero again"));
        let file = SubFile::new(&data);
        assert_eq!(file.extract(0, 0, data.len() as u64), b"track zero");
    }

    #[test]
    fn does_not_cross_the_next_file_position() {
        let mut data = pes(0x20, b"first subtitle");
        let boundary = data.len() as u64;
        data.extend_from_slice(&pes(0x20, b"second subtitle"));
        let file = SubFile::new(&data);
        assert_eq!(file.extract(0, 0, boundary), b"first subtitle");
        assert_eq!(
            file.extract(0, boundary, data.len() as u64),
            b"second subtitle"
        );
    }

    #[test]
    fn truncated_and_garbage_input_yield_no_panic() {
        let data = [pack(), pes(0x20, b"spu bytes")].concat();
        for end in 0..data.len() {
            let file = SubFile::new(&data[..end]);
            let _ = file.extract(0, 0, end as u64);
        }
        let file = SubFile::new(b"\xff\x00\x00\x01");
        assert!(file.extract(0, 0, 4).is_empty());
    }
}
