//! Native Vorbis I decoder.
//!
//! It reads the three Xiph headers from Matroska `A_VORBIS` CodecPrivate (Xiph lacing or the
//! big-endian length form used by chained Ogg links), the Ogg extradata built by `rpv-ogg`, and
//! decodes audio packets to interleaved `f32` frames in the same channel order as FFmpeg.
//!
//! The decoder implements codebooks with lookup types 0, 1 and 2, floors 0 and 1, residues 0, 1
//! and 2, channel coupling, variable block sizes and the full inverse MDCT with overlap-add. Only
//! one packet of output delay is kept, matching FFmpeg: the first packet is discarded and each
//! later packet returns `(n + previous_n) / 4` samples, so packet timestamps line up with
//! `ffmpeg -f f32le`.

#![forbid(unsafe_code)]

mod bits;
mod codebook;
mod floor;
mod floor_table;
mod mdct;
mod residue;
mod setup;

use bits::{Bits, ilog};
use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use rpv_dsp::Imdct;
use setup::{Comments, IdentHeader};
use std::collections::VecDeque;

pub use codebook::Codebook;
pub use setup::{Floor, Mapping, Mode, Residue, Setup};

/// Output channel orders of FFmpeg's Vorbis decoder for 1 to 8 channels: each entry maps the
/// output channel position to the channel index used inside a Vorbis packet.
const CHANNEL_ORDER: [[usize; 8]; 8] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0],
    [0, 2, 1, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 0, 0, 0, 0],
    [0, 2, 1, 3, 4, 0, 0, 0],
    [0, 2, 1, 5, 3, 4, 0, 0],
    [0, 2, 1, 6, 5, 3, 4, 0],
    [0, 2, 1, 7, 5, 6, 3, 4],
];

pub mod headers {
    pub use crate::setup::{Comments, IdentHeader};
}

/// Splits Vorbis extradata into the three headers. Both layouts FFmpeg accepts are supported:
/// Xiph lacing (first link of an Ogg stream) and three big-endian 16-bit lengths (chained link).
pub fn split_headers(data: &[u8]) -> Option<[&[u8]; 3]> {
    if data.len() >= 6 && u16::from_be_bytes([data[0], data[1]]) == 30 {
        let mut at = 0usize;
        let mut headers = [&[][..]; 3];
        for slot in &mut headers {
            let low = *data.get(at)?;
            let high = *data.get(at + 1)?;
            let len = usize::from(u16::from_be_bytes([low, high]));
            at += 2;
            let end = at.checked_add(len)?;
            *slot = data.get(at..end)?;
            at = end;
        }
        return Some(headers);
    }
    if data.len() >= 3 && data[0] == 2 {
        let mut at = 1usize;
        let mut lengths = [0usize; 2];
        for length in &mut lengths {
            let mut value = 0usize;
            loop {
                let byte = *data.get(at)?;
                at += 1;
                value = value.checked_add(byte as usize)?;
                if byte != 255 {
                    break;
                }
            }
            *length = value;
        }
        let rest = data.len().checked_sub(at)?;
        if lengths[0] + lengths[1] > rest {
            return None;
        }
        let third = rest - lengths[0] - lengths[1];
        let mut start = at;
        let mut headers = [&[][..]; 3];
        for (slot, length) in headers.iter_mut().zip([lengths[0], lengths[1], third]) {
            *slot = data.get(start..start + length)?;
            start += length;
        }
        return Some(headers);
    }
    None
}

pub struct Decoder {
    ident: IdentHeader,
    comments: Comments,
    setup: Setup,
    time_base: Rational,
    transforms: [Option<Imdct>; 2],
    /// Decoder-owned scratch, allocated once for the largest block and reused by every packet.
    curves: Vec<Vec<f32>>,
    buffers: Vec<Vec<f32>>,
    time: Vec<Vec<f32>>,
    chunk: Vec<Vec<f32>>,
    previous: Vec<Vec<f32>>,
    windows: Vec<(usize, Vec<f32>)>,
    active: [bool; 8],
    previous_block: usize,
    first_packet: bool,
    initial_padding: usize,
    queue: VecDeque<f32>,
    pending: VecDeque<AudioFrame>,
    next_pts: Option<i64>,
}

impl Decoder {
    pub fn new(stream: &rpv_core::StreamInfo) -> Result<Self> {
        Self::from_extradata(&stream.extradata, stream.time_base)
    }

    pub fn from_extradata(extradata: &[u8], time_base: Rational) -> Result<Self> {
        let headers = split_headers(extradata)
            .ok_or_else(|| Error::Invalid("corrupt Vorbis extradata".into()))?;
        Self::from_headers(headers[0], headers[1], headers[2], time_base)
    }

    pub fn from_headers(
        identification: &[u8],
        comment: &[u8],
        setup: &[u8],
        time_base: Rational,
    ) -> Result<Self> {
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(Error::Invalid("invalid Vorbis time base".into()));
        }
        let ident = IdentHeader::parse(identification)?;
        let comments = Comments::parse(comment).unwrap_or_default();
        let mut setup = Setup::parse(setup, ident.channels)?;
        for floor in &mut setup.floors {
            if let Floor::Type0(floor) = floor {
                setup::build_floor0_maps(floor, ident.blocksize);
            }
        }
        let channels = ident.channels as usize;
        let max_block = ident.blocksize[0].max(ident.blocksize[1]);
        let max_half = max_block / 2;
        let mut window_sizes = vec![1, ident.blocksize[0] / 2, ident.blocksize[1] / 2];
        window_sizes.sort_unstable();
        window_sizes.dedup();
        Ok(Self {
            transforms: [
                Some(Imdct::new(ident.blocksize[0])?),
                Some(Imdct::new(ident.blocksize[1])?),
            ],
            curves: vec![vec![0.0; max_half]; channels],
            buffers: vec![vec![0.0; max_half]; channels],
            time: vec![vec![0.0; max_block]; channels],
            chunk: vec![vec![0.0; max_block]; channels],
            previous: (0..channels)
                .map(|_| Vec::with_capacity(max_block))
                .collect(),
            windows: window_sizes
                .into_iter()
                .map(|size| (size, mdct::window(size)))
                .collect(),
            active: [true; 8],
            ident,
            comments,
            setup,
            time_base,
            previous_block: 0,
            first_packet: true,
            initial_padding: 0,
            queue: VecDeque::new(),
            pending: VecDeque::new(),
            next_pts: None,
        })
    }

    pub fn identification(&self) -> &IdentHeader {
        &self.ident
    }

    /// Intrinsic samples consumed by the first overlap block, known after its packet.
    /// Containers may declare this same delay; subtract it before applying extra trim.
    pub fn initial_padding(&self) -> usize {
        self.initial_padding
    }

    pub fn comments(&self) -> &Comments {
        &self.comments
    }

    pub fn setup(&self) -> &Setup {
        &self.setup
    }

    /// Decodes one audio packet and returns the samples FFmpeg would emit for it. The first
    /// packet is consumed as overlap history and returns `None`.
    pub fn decode_packet(
        &mut self,
        data: &[u8],
        pts: Option<i64>,
        duration: Option<i64>,
    ) -> Result<Option<AudioFrame>> {
        if data.is_empty() {
            return Err(Error::Invalid("empty Vorbis packet".into()));
        }
        let mut bits = Bits::new(data);
        if bits.read_bit()? {
            return Err(Error::Invalid("Vorbis packet is not audio".into()));
        }
        let mode_index = if self.setup.modes.len() == 1 {
            0
        } else {
            bits.read(ilog(self.setup.modes.len() as u32 - 1))? as usize
        };
        let mode = self
            .setup
            .modes
            .get(mode_index)
            .ok_or_else(|| Error::Invalid("Vorbis mode out of range".into()))?;
        let blockflag = mode.blockflag;
        let mapping_index = mode.mapping;
        let block = self.ident.blocksize[usize::from(blockflag)];
        let half = block / 2;
        let next_short = if blockflag {
            let _previous = bits.read_bit()?;
            let next = bits.read_bit()?;
            !next
        } else {
            false
        };
        let mapping = self
            .setup
            .mappings
            .get(mapping_index)
            .ok_or_else(|| Error::Invalid("Vorbis mapping out of range".into()))?;
        let channels = self.ident.channels as usize;
        if mapping.mux.len() != channels {
            return Err(Error::Invalid("Vorbis mapping channel mismatch".into()));
        }

        self.active[..channels].fill(true);
        let mut exhausted = false;
        for channel in 0..channels {
            if exhausted {
                self.active[channel] = false;
                self.curves[channel][..half].fill(0.0);
                continue;
            }
            let submap = mapping.mux[channel];
            let floor_index = *mapping
                .submap_floor
                .get(submap)
                .ok_or_else(|| Error::Invalid("Vorbis submap floor missing".into()))?;
            let curve = &mut self.curves[channel][..half];
            match floor::decode_into(&self.setup, floor_index, &mut bits, blockflag, half, curve) {
                Ok(active) => self.active[channel] = active,
                Err(Error::Invalid(message)) if message.contains("truncated Vorbis bitstream") => {
                    // Vorbis I defines a packet ending inside floor data as an unused channel;
                    // every later channel in that packet is unused as well.
                    exhausted = true;
                    self.active[channel] = false;
                    self.curves[channel][..half].fill(0.0);
                }
                Err(error) => return Err(error),
            }
        }
        for (magnitude, angle) in &mapping.coupling {
            let value = self.active[*magnitude] || self.active[*angle];
            self.active[*magnitude] = value;
            self.active[*angle] = value;
        }

        self.buffers
            .iter_mut()
            .for_each(|buffer| buffer[..half].fill(0.0));
        for submap in 0..mapping.submap_floor.len() {
            let mut list = [0usize; 8];
            let mut count = 0usize;
            for (channel, &mux) in mapping.mux.iter().enumerate().take(channels) {
                if mux == submap {
                    list[count] = channel;
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let residue_index = *mapping
                .submap_residue
                .get(submap)
                .ok_or_else(|| Error::Invalid("Vorbis submap residue missing".into()))?;
            let residue = self
                .setup
                .residues
                .get(residue_index)
                .ok_or_else(|| Error::Invalid("Vorbis residue out of range".into()))?;
            match residue::decode(
                residue,
                &self.setup,
                &mut bits,
                &mut self.buffers,
                &list[..count],
                &self.active[..channels],
                half,
            ) {
                Ok(()) => {}
                // Vorbis packets may end in the middle of residue data; the values decoded so
                // far are the packet's residue and the rest stays zero.
                Err(Error::Invalid(message)) if message.contains("truncated Vorbis bitstream") => {}
                Err(error) => return Err(error),
            }
        }

        for (magnitude, angle) in mapping.coupling.iter().rev() {
            let (low, high) = if magnitude < angle {
                (*magnitude, *angle)
            } else {
                (*angle, *magnitude)
            };
            let (left, right) = self.buffers.split_at_mut(high);
            let (low_buffer, high_buffer) = (&mut left[low], &mut right[0]);
            let (magnitude, angle) = if *magnitude < *angle {
                (low_buffer, high_buffer)
            } else {
                (high_buffer, low_buffer)
            };
            for index in 0..half {
                let mag = magnitude[index];
                let ang = angle[index];
                let (new_mag, new_angle) = if mag > 0.0 {
                    if ang > 0.0 {
                        (mag, mag - ang)
                    } else {
                        (mag + ang, mag)
                    }
                } else if ang > 0.0 {
                    (mag, mag + ang)
                } else {
                    (mag - ang, mag)
                };
                magnitude[index] = new_mag;
                angle[index] = new_angle;
            }
        }

        {
            let Self {
                transforms,
                buffers,
                curves,
                time,
                ..
            } = self;
            let transform = transforms[usize::from(blockflag)]
                .as_mut()
                .expect("transform built for both block sizes");
            for channel in 0..channels {
                for index in 0..half {
                    buffers[channel][index] *= curves[channel][index];
                }
                transform.imdct(&buffers[channel][..half], &mut time[channel][..block]);
            }
        }

        let previous_block = self.previous_block;
        let overlap = previous_block.min(block) / 2;
        let left_start = if previous_block != 0 && block > previous_block {
            (block - previous_block) / 4
        } else {
            0
        };
        let short = self.ident.blocksize[0];
        let right_start = if next_short {
            (3 * block - short) / 4
        } else {
            block / 2
        };
        let right_end = if next_short {
            (3 * block + short) / 4
        } else {
            block
        };
        let shape = self
            .windows
            .iter()
            .find(|(size, _)| *size == overlap.max(1))
            .map_or(&[][..], |(_, window)| window.as_slice());
        let chunk_len = right_start.saturating_sub(left_start);
        for channel in 0..channels {
            let time = &self.time[channel];
            let chunk = &mut self.chunk[channel][..chunk_len];
            chunk.copy_from_slice(&time[left_start..left_start + chunk_len]);
            if overlap > 0 {
                let saved = &self.previous[channel];
                if saved.len() < overlap {
                    return Err(Error::Invalid("Vorbis overlap state corrupt".into()));
                }
                for index in 0..overlap {
                    chunk[index] = time[left_start + index] * shape[index]
                        + saved[index] * shape[overlap - 1 - index];
                }
            }
        }
        for channel in 0..channels {
            let tail = &self.time[channel][right_start..right_end];
            let previous = &mut self.previous[channel];
            previous.clear();
            previous.extend_from_slice(tail);
        }

        let pts = pts.or(self.next_pts).unwrap_or(0);
        let mut samples_per_channel = (block + previous_block) / 4;
        // Ogg reports a short block that laps a long one with only its own half block as
        // duration, while the decoder still has to emit the samples that overlap the long
        // block. Every other shorter duration is a final-granule trim.
        if self.time_base.num == 1
            && self.time_base.den == self.ident.sample_rate as i64
            && let Some(duration) = duration.filter(|duration| *duration > 0)
        {
            let samples = duration as usize;
            let short_transition = !blockflag && samples == block / 2;
            if samples < samples_per_channel && !short_transition {
                samples_per_channel = samples;
            }
        }
        if self.first_packet {
            self.first_packet = false;
            self.initial_padding = block / 2;
            self.previous_block = block;
            self.next_pts = Some(pts.saturating_add(self.duration(samples_per_channel)));
            return Ok(None);
        }
        for index in 0..chunk_len {
            for channel in 0..channels {
                let value = self.chunk[channel][index];
                self.queue.push_back(value);
            }
        }
        let needed = samples_per_channel * channels;
        if self.queue.len() < needed {
            self.queue.resize(needed, 0.0);
        }
        let order = &CHANNEL_ORDER[channels - 1];
        let mut samples = Vec::with_capacity(needed);
        let mut lanes = [0.0f32; 8];
        for _ in 0..samples_per_channel {
            for lane in lanes.iter_mut().take(channels) {
                *lane = self.queue.pop_front().unwrap_or(0.0);
            }
            for channel in order.iter().take(channels) {
                samples.push(lanes[*channel]);
            }
        }
        self.previous_block = block;
        self.next_pts = Some(pts.saturating_add(self.duration(samples_per_channel)));
        Ok(Some(AudioFrame {
            pts,
            sample_rate: self.ident.sample_rate,
            channels: self.ident.channels,
            samples,
        }))
    }

    fn duration(&self, samples: usize) -> i64 {
        let numerator = samples as i128 * self.time_base.den as i128;
        let denominator = self.ident.sample_rate as i128 * self.time_base.num as i128;
        (numerator / denominator) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        if let Some(frame) = self.decode_packet(&packet.data, packet.pts, packet.duration)? {
            self.pending.push_back(frame);
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.queue.clear();
        self.previous_block = 0;
        self.first_packet = true;
        self.initial_padding = 0;
        for channel in &mut self.previous {
            channel.clear();
        }
    }
}
