//! Simple native `.flac` reader used by the tests and the command line tools.

use super::{
    DecodedFrame, StreamInfo,
    frame::{FrameDecoder, is_sync},
};
use rpv_core::{Error, Result};
use std::{fs, path::Path};

/// A whole native FLAC file held in memory, decoded frame by frame.
///
/// This is intentionally small: it exists so tests and measurements can exercise the decoder
/// on real files without a Matroska demuxer. Files with an ID3v2 tag in front and any metadata
/// block after STREAMINFO are accepted; the reader stops cleanly at trailing tags or padding.
pub struct FlacFile {
    info: StreamInfo,
    data: Vec<u8>,
    position: usize,
    last: std::ops::Range<usize>,
    sample: u64,
    decoder: FrameDecoder,
}

impl FlacFile {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let data = fs::read(path)?;
        let (info, position) = metadata(&data)?;
        let decoder = FrameDecoder::new(info.clone())?;
        Ok(Self {
            info,
            data,
            position,
            last: 0..0,
            sample: 0,
            decoder,
        })
    }

    pub fn streaminfo(&self) -> &StreamInfo {
        &self.info
    }

    /// Number of samples decoded so far, across all channels-independent audio frames.
    pub fn samples_decoded(&self) -> u64 {
        self.sample
    }

    /// Raw bytes of the frame most recently returned by [`Self::next_frame`].
    ///
    /// Test and fuzz harnesses use it as a source of well-formed frames to mutate.
    pub fn last_frame_bytes(&self) -> &[u8] {
        &self.data[self.last.clone()]
    }

    /// Decodes the next frame; `None` at the end of the audio.
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame>> {
        if self.position >= self.data.len() {
            return Ok(None);
        }
        let rest = &self.data[self.position..];
        if !is_sync(rest) {
            // Trailing ID3v1/APE tags or zero padding are not audio.
            if rest.iter().all(|byte| *byte == 0)
                || rest.starts_with(b"TAG")
                || rest.starts_with(b"APETAGEX")
            {
                return Ok(None);
            }
            return Err(Error::Invalid("native FLAC lost frame sync".into()));
        }
        let start = self.position;
        let (frame, consumed) = self.decoder.decode(rest)?;
        self.position += consumed;
        self.last = start..self.position;
        self.sample += frame.block_size as u64;
        Ok(Some(frame))
    }
}

fn metadata(data: &[u8]) -> Result<(StreamInfo, usize)> {
    let mut position = 0;
    if data.len() >= 10 && &data[..3] == b"ID3" {
        let size = ((data[6] as usize & 0x7f) << 21)
            | ((data[7] as usize & 0x7f) << 14)
            | ((data[8] as usize & 0x7f) << 7)
            | (data[9] as usize & 0x7f);
        position = 10 + size;
    }
    if data.len() < position + 4 || &data[position..position + 4] != b"fLaC" {
        return Err(Error::Invalid("not a native FLAC file".into()));
    }
    position += 4;
    let mut info = None;
    loop {
        if position + 4 > data.len() {
            return Err(Error::Invalid("truncated FLAC metadata".into()));
        }
        let header = data[position];
        let last = header & 0x80 != 0;
        let kind = header & 0x7f;
        let length = ((data[position + 1] as usize) << 16)
            | ((data[position + 2] as usize) << 8)
            | data[position + 3] as usize;
        position += 4;
        if position + length > data.len() {
            return Err(Error::Invalid("truncated FLAC metadata block".into()));
        }
        if kind == 0 {
            info = Some(StreamInfo::parse(&data[position..position + length])?);
        }
        position += length;
        if last {
            break;
        }
    }
    Ok((
        info.ok_or_else(|| Error::Invalid("FLAC without STREAMINFO".into()))?,
        position,
    ))
}
