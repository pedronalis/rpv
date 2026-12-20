//! MLP/TrueHD checksums and parity.
//!
//! MLP uses a byte-wise CRC whose table is built like a non-reflected CRC but consumed with a
//! reversed index, then XORs the final bytes. The restart header uses the 8-bit EBU polynomial
//! and a bit-granular tail. These functions reproduce the exact byte and bit operations; they are
//! only used to validate packets, never to alter samples.

const fn table8(poly: u8) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut b = 0;
        while b < 8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ ((poly as u32) << 24)
            } else {
                c << 1
            };
            b += 1;
        }
        table[i] = c.swap_bytes();
        i += 1;
    }
    table
}

const fn table16(poly: u16) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut b = 0;
        while b < 8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ ((poly as u32) << 16)
            } else {
                c << 1
            };
            b += 1;
        }
        table[i] = c.swap_bytes();
        i += 1;
    }
    table
}

static CRC16_002D: [u32; 256] = table16(0x002d);
static CRC8_63: [u32; 256] = table8(0x63);
static CRC8_1D: [u32; 256] = table8(0x1d);

#[inline]
fn update(table: &[u32; 256], crc: u32, byte: u8) -> u32 {
    table[((crc as u8) ^ byte) as usize] ^ (crc >> 8)
}

fn crc8(table: &[u32; 256], init: u8, data: &[u8]) -> u8 {
    let mut crc = init as u32;
    for &byte in data {
        crc = update(table, crc, byte);
    }
    crc as u8
}

fn crc16(table: &[u32; 256], init: u16, data: &[u8]) -> u16 {
    let mut crc = init as u32;
    for &byte in data {
        crc = update(table, crc, byte);
    }
    crc as u16
}

/// The 16-bit major sync checksum: CRC over every byte but the last two, then those two
/// little-endian bytes are XORed in.
pub fn checksum16(buf: &[u8]) -> Option<u16> {
    if buf.len() < 2 {
        return None;
    }
    let crc = crc16(&CRC16_002D, 0, &buf[..buf.len() - 2]);
    Some(crc ^ u16::from_le_bytes([buf[buf.len() - 2], buf[buf.len() - 1]]))
}

/// The 8-bit substream checksum: CRC-8/0x63 starting at 0x3c over every byte but the last, then
/// the last byte is XORed in.
pub fn checksum8(buf: &[u8]) -> Option<u8> {
    if buf.is_empty() {
        return None;
    }
    Some(crc8(&CRC8_63, 0x3c, &buf[..buf.len() - 1]) ^ buf[buf.len() - 1])
}

/// Restart-header checksum over a non-byte-aligned number of bits starting two bits into `buf`.
pub fn restart_checksum(buf: &[u8], bit_size: usize) -> Option<u8> {
    let num_bytes = (bit_size + 2) / 8;
    if num_bytes == 0 || num_bytes > buf.len() {
        return None;
    }
    // The two bits before the header are folded in as the initial CRC value.
    let mut crc = (buf[0] & 0xc0) as u32;
    for &byte in &buf[..num_bytes - 1] {
        crc = update(&CRC8_1D, crc, byte);
    }
    crc ^= buf[num_bytes - 1] as u32;
    for i in 0..((bit_size + 2) & 7) {
        crc <<= 1;
        if crc & 0x100 != 0 {
            crc ^= 0x11d;
        }
        let next_byte = *buf.get(num_bytes)? as u32;
        crc ^= (next_byte >> (7 - i)) & 1;
    }
    Some(crc as u8)
}

/// XOR of every byte, folded to eight bits.
pub fn parity(buf: &[u8]) -> u8 {
    let mut value = 0u8;
    for &byte in buf {
        value ^= byte;
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_is_the_folded_xor() {
        assert_eq!(parity(&[]), 0);
        assert_eq!(parity(&[0xf0, 0x0f]), 0xff);
        assert_eq!(parity(&[0x01, 0x02, 0x04]), 0x07);
    }

    #[test]
    fn checksums_reject_short_buffers() {
        assert_eq!(checksum16(&[0]), None);
        assert_eq!(checksum8(&[]), None);
        assert_eq!(restart_checksum(&[0], 20), None);
    }
}
