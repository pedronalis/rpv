//! FLAC frame parsing: header, subframes, decorrelation and CRCs.

use super::{StreamInfo, bits};
use bits::Bits;
use rpv_core::{Error, Result};

/// One decoded FLAC frame in its native integer format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedFrame {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u32,
    pub block_size: usize,
    /// Interleaved signed samples, one per channel, at `bits_per_sample` precision.
    pub samples: Vec<i32>,
    /// False when the frame CRC-16 failed; `samples` is then silence.
    pub crc_ok: bool,
}

pub(crate) struct FrameDecoder {
    info: StreamInfo,
    channels: [Vec<i64>; 8],
}

pub(crate) fn is_sync(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0xff && data[1] & 0xfe == 0xf8
}

struct Header {
    block_size: usize,
    sample_rate: u32,
    channels: usize,
    assignment: u8,
    bits_per_sample: u32,
}

const BLOCK_SIZES: [u16; 16] = [
    0, 192, 576, 1152, 2304, 4608, 0, 0, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768,
];
const SAMPLE_RATES: [u32; 12] = [
    0, 88200, 176400, 192000, 8000, 16000, 22050, 24000, 32000, 44100, 48000, 96000,
];
const SAMPLE_SIZES: [u32; 8] = [0, 8, 12, 0, 16, 20, 24, 32];

impl FrameDecoder {
    pub(crate) fn new(info: StreamInfo) -> Result<Self> {
        if !(1..=8).contains(&info.channels) {
            return Err(Error::Invalid("FLAC channel count".into()));
        }
        if !(4..=32).contains(&info.bits_per_sample) {
            return Err(Error::Invalid("FLAC bit depth".into()));
        }
        Ok(Self {
            info,
            channels: std::array::from_fn(|_| Vec::new()),
        })
    }

    /// Decodes the frame at the start of `data` and reports how many bytes it occupied.
    pub(crate) fn decode(&mut self, data: &[u8]) -> Result<(DecodedFrame, usize)> {
        let mut bits = Bits::new(data);
        let header = self.header(&mut bits, data)?;

        for (channel, samples) in self.channels.iter_mut().enumerate().take(header.channels) {
            let extra = match (header.assignment, channel) {
                (8, 1) | (9, 0) | (10, 1) => 1,
                _ => 0,
            };
            samples.resize(header.block_size, 0);
            subframe(
                &mut bits,
                header.bits_per_sample + extra,
                &mut samples[..header.block_size],
            )?;
        }
        bits.align();
        let crc_position = bits.position() / 8;
        if crc_position + 2 > data.len() {
            return Err(Error::Invalid("FLAC frame without CRC-16".into()));
        }
        let stored = u16::from_be_bytes([data[crc_position], data[crc_position + 1]]);
        let crc_ok = bits::crc16(&data[..crc_position]) == stored;

        let mut samples = Vec::with_capacity(header.block_size * header.channels);
        let channels = &self.channels[..header.channels];
        match header.assignment {
            0..=7 => {
                for index in 0..header.block_size {
                    for channel in channels {
                        samples.push(channel[index] as i32);
                    }
                }
            }
            8 => {
                // left/side: right = left - side
                for (left, side) in channels[0].iter().zip(&channels[1]) {
                    samples.push(*left as i32);
                    samples.push((left - side) as i32);
                }
            }
            9 => {
                // right/side: left = side + right
                for (side, right) in channels[0].iter().zip(&channels[1]) {
                    samples.push((side + right) as i32);
                    samples.push(*right as i32);
                }
            }
            10 => {
                // mid/side
                for (mid, side) in channels[0].iter().zip(&channels[1]) {
                    let mid = (mid << 1) | (side & 1);
                    samples.push(((mid + side) >> 1) as i32);
                    samples.push(((mid - side) >> 1) as i32);
                }
            }
            _ => return Err(Error::Invalid("invalid FLAC channel assignment".into())),
        }

        if !crc_ok {
            // FFmpeg discards the decoded content; keeping the timeline silent hides the damage
            // without shifting later packets.
            samples.fill(0);
        }
        Ok((
            DecodedFrame {
                sample_rate: header.sample_rate,
                channels: header.channels as u16,
                bits_per_sample: header.bits_per_sample,
                block_size: header.block_size,
                samples,
                crc_ok,
            },
            crc_position + 2,
        ))
    }

    fn header(&self, bits: &mut Bits, data: &[u8]) -> Result<Header> {
        if bits.read(14)? != 0x3ffe {
            return Err(Error::Invalid("invalid FLAC sync code".into()));
        }
        if bits.read(1)? != 0 {
            return Err(Error::Invalid("invalid FLAC reserved bit".into()));
        }
        let _variable = bits.read(1)? != 0;
        let block_code = bits.read(4)? as usize;
        let rate_code = bits.read(4)? as usize;
        let assignment = bits.read(4)? as u8;
        let size_code = bits.read(3)? as usize;
        if bits.read(1)? != 0 {
            return Err(Error::Invalid("invalid FLAC reserved bit".into()));
        }
        if assignment > 10 {
            return Err(Error::Invalid("invalid FLAC channel assignment".into()));
        }
        let channels = if assignment < 8 {
            assignment as usize + 1
        } else {
            2
        };
        if size_code == 3 {
            return Err(Error::Invalid("invalid FLAC sample size code".into()));
        }
        let bits_per_sample = match SAMPLE_SIZES[size_code] {
            0 if self.info.bits_per_sample > 0 => self.info.bits_per_sample,
            0 => return Err(Error::Invalid("FLAC without a bit depth".into())),
            value if self.info.bits_per_sample > 0 && value != self.info.bits_per_sample => {
                return Err(Error::Invalid("FLAC switches bit depth mid-stream".into()));
            }
            value => value,
        };
        if bits_per_sample > 32 {
            return Err(Error::Invalid("FLAC above 32 bits".into()));
        }

        // Frame number for fixed blocking, first sample number for variable blocking. Its value
        // is not needed: the packet timestamp is the authority.
        let _number = bits.utf8_number()?;

        let block_size = match block_code {
            0 => return Err(Error::Invalid("reserved FLAC block size".into())),
            1..=5 => BLOCK_SIZES[block_code] as usize,
            6 => bits.read(8)? as usize + 1,
            7 => bits.read(16)? as usize + 1,
            _ => BLOCK_SIZES[block_code] as usize,
        };
        if block_size == 0 || block_size > self.info.max_block_size as usize {
            return Err(Error::Invalid("FLAC block size above STREAMINFO".into()));
        }
        let sample_rate = if rate_code < 12 {
            SAMPLE_RATES[rate_code]
        } else {
            match rate_code {
                12 => bits.read(8)? as u32 * 1000,
                13 => bits.read(16)? as u32,
                14 => bits.read(16)? as u32 * 10,
                _ => return Err(Error::Invalid("invalid FLAC sample rate code".into())),
            }
        };
        let sample_rate = if sample_rate == 0 {
            self.info.sample_rate
        } else {
            sample_rate
        };
        if sample_rate == 0 {
            return Err(Error::Invalid("FLAC without a sample rate".into()));
        }

        let crc_position = bits.position() / 8;
        let stored = bits.read(8)? as u8;
        if bits::crc8(&data[..crc_position]) != stored {
            return Err(Error::Invalid("FLAC header CRC-8 mismatch".into()));
        }
        Ok(Header {
            block_size,
            sample_rate,
            channels,
            assignment,
            bits_per_sample,
        })
    }
}

fn subframe(bits: &mut Bits, bits_per_sample: u32, samples: &mut [i64]) -> Result<()> {
    let block_size = samples.len();
    if bits.read(1)? != 0 {
        return Err(Error::Invalid("invalid FLAC subframe padding".into()));
    }
    let kind = bits.read(6)? as u8;
    let mut depth = bits_per_sample;
    let mut wasted = 0u32;
    if bits.read(1)? != 0 {
        let zeros = bits.unary()?;
        if zeros >= depth as u64 {
            return Err(Error::Invalid("FLAC wasted bits above depth".into()));
        }
        wasted = (zeros + 1) as u32;
        depth -= wasted;
    }
    match kind {
        0 => {
            let value = bits.read_signed(depth)?;
            samples.fill(value);
        }
        1 => {
            for sample in &mut *samples {
                *sample = bits.read_signed(depth)?;
            }
        }
        8..=12 => {
            let order = (kind - 8) as usize;
            if order > block_size {
                return Err(Error::Invalid("FLAC predictor above block".into()));
            }
            for sample in &mut samples[..order] {
                *sample = bits.read_signed(depth)?;
            }
            residual(bits, samples, order)?;
            const COEFFICIENTS: [[i64; 4]; 5] = [
                [0; 4],
                [1, 0, 0, 0],
                [2, -1, 0, 0],
                [3, -3, 1, 0],
                [4, -6, 4, -1],
            ];
            for index in order..block_size {
                let mut value = samples[index];
                for (back, coefficient) in COEFFICIENTS[order][..order].iter().enumerate() {
                    value = value.wrapping_add(coefficient.wrapping_mul(samples[index - 1 - back]));
                }
                samples[index] = value;
            }
        }
        32..=63 => {
            let order = (kind & 0x1f) as usize + 1;
            if order > block_size {
                return Err(Error::Invalid("FLAC predictor above block".into()));
            }
            for sample in &mut samples[..order] {
                *sample = bits.read_signed(depth)?;
            }
            let precision = bits.read(4)? as u32;
            if precision == 0 {
                return Err(Error::Invalid("FLAC LPC without precision".into()));
            }
            let precision = precision + 1;
            let shift = bits.read_signed(5)?;
            if shift.unsigned_abs() >= 32 {
                return Err(Error::Invalid("FLAC LPC shift out of range".into()));
            }
            let mut coeff_buf = [0i64; 32];
            let coefficients = &mut coeff_buf[..order];
            for coefficient in &mut *coefficients {
                *coefficient = bits.read_signed(precision)?;
            }
            residual(bits, samples, order)?;
            for index in order..block_size {
                let mut sum = 0i64;
                for (back, coefficient) in coefficients.iter().enumerate() {
                    sum = sum.wrapping_add(coefficient.wrapping_mul(samples[index - 1 - back]));
                }
                let prediction = if shift >= 0 {
                    sum >> shift
                } else {
                    sum.wrapping_shl((-shift) as u32)
                };
                samples[index] = samples[index].wrapping_add(prediction);
            }
        }
        _ => return Err(Error::Invalid("invalid FLAC subframe type".into())),
    }
    if wasted > 0 {
        for sample in samples {
            *sample = sample.wrapping_shl(wasted);
        }
    }
    Ok(())
}

fn residual(bits: &mut Bits, samples: &mut [i64], predictor_order: usize) -> Result<()> {
    let method = bits.read(2)?;
    if method > 1 {
        return Err(Error::Invalid("invalid FLAC residual method".into()));
    }
    let order = bits.read(4)? as usize;
    if order > 15 {
        return Err(Error::Invalid("invalid FLAC rice partition order".into()));
    }
    let block_size = samples.len();
    let partition = block_size >> order;
    if partition << order != block_size {
        return Err(Error::Invalid(
            "FLAC rice order does not divide block".into(),
        ));
    }
    if predictor_order > partition {
        return Err(Error::Invalid("FLAC predictor above rice partition".into()));
    }
    let parameter_bits = 4 + method as u32;
    let escape = (1u64 << parameter_bits) - 1;
    let partitions = 1usize << order;
    let mut index = predictor_order;
    for partition_index in 0..partitions {
        let count = if partition_index == 0 {
            partition - predictor_order
        } else {
            partition
        };
        let parameter = bits.read(parameter_bits)?;
        if parameter == escape {
            let raw = bits.read(5)? as u32;
            for _ in 0..count {
                samples[index] = bits.read_signed(raw)?;
                index += 1;
            }
        } else {
            for _ in 0..count {
                let quotient = bits.unary()?;
                let remainder = bits.read(parameter as u32)?;
                let value = ((quotient as u128) << parameter) | remainder as u128;
                if value > 1u128 << 63 {
                    return Err(Error::Invalid("FLAC residual out of range".into()));
                }
                let value = value as u64;
                samples[index] = if value & 1 != 0 {
                    -((value >> 1) as i64) - 1
                } else {
                    (value >> 1) as i64
                };
                index += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> StreamInfo {
        StreamInfo {
            min_block_size: 192,
            max_block_size: 4608,
            min_frame_size: 0,
            max_frame_size: 0,
            sample_rate: 44100,
            channels: 2,
            bits_per_sample: 16,
            total_samples: 0,
            md5: [0; 16],
        }
    }

    #[test]
    fn rejects_bad_streaminfo_channels() {
        let mut stream = info();
        stream.channels = 0;
        assert!(FrameDecoder::new(stream).is_err());
    }
}
