//! Standalone TTA1 streams. The seek table lists each independently coded frame.
use super::{HEADER_LEN, Header, crc32};
use rpv_core::*;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

pub struct TtaDemuxer {
    file: File,
    offsets: Vec<u64>,
    index: usize,
    frame_samples: u32,
    samples: u32,
    stream: StreamInfo,
}

impl TtaDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut header = [0; HEADER_LEN];
        for _ in 0..16 {
            file.read_exact(&mut header)?;
            let Some(bytes) = cover::id3v2_size(&header) else {
                break;
            };
            file.seek(SeekFrom::Current(bytes as i64 - HEADER_LEN as i64))?;
        }
        let h = Header::parse(&header)?;
        if crc32(&header[..18]) != u32::from_le_bytes(header[18..].try_into().unwrap()) {
            return Err(Error::Invalid("TTA header CRC mismatch".into()));
        }
        let frame_samples = (256 * u64::from(h.sample_rate) / 245) as u32;
        let count = h.samples.div_ceil(frame_samples) as usize;
        if count == 0 || count > 1_000_000 || frame_samples as usize * h.channels > 16 * 1024 * 1024
        {
            return Err(Error::Invalid("invalid TTA sample count".into()));
        }
        let mut table = vec![0; count * 4];
        let mut check = [0; 4];
        file.read_exact(&mut table)?;
        file.read_exact(&mut check)?;
        if crc32(&table) != u32::from_le_bytes(check) {
            return Err(Error::Invalid("TTA seek table CRC mismatch".into()));
        }
        let mut at = file.stream_position()?;
        let mut offsets = vec![at];
        for &bytes in table.as_chunks::<4>().0 {
            let n = u32::from_le_bytes(bytes);
            if !(5..=32 * 1024 * 1024).contains(&n) || size.saturating_sub(at) < u64::from(n) {
                return Err(Error::Invalid("invalid TTA frame size".into()));
            }
            at += u64::from(n);
            offsets.push(at);
        }
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: Codec::Other("tta".into()),
            time_base: Rational {
                num: 1,
                den: i64::from(h.sample_rate),
            },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: header.to_vec(),
            width: 0,
            height: 0,
            sample_rate: h.sample_rate,
            channels: h.channels as u16,
        };
        Ok(Self {
            file,
            offsets,
            index: 0,
            frame_samples,
            samples: h.samples,
            stream,
        })
    }
}
impl Demuxer for TtaDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        std::slice::from_ref(&self.stream)
    }
    fn attachments(&self) -> &[Attachment] {
        &[]
    }
    fn duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f64(
            f64::from(self.samples) / f64::from(self.stream.sample_rate),
        ))
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&end) = self.offsets.get(self.index + 1) else {
            return Ok(None);
        };
        let mut data = vec![0; (end - self.offsets[self.index]) as usize];
        self.file.read_exact(&mut data)?;
        let sample = self.index as u32 * self.frame_samples;
        self.index += 1;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(i64::from(sample)),
            dts: Some(i64::from(sample)),
            duration: Some(i64::from((self.samples - sample).min(self.frame_samples))),
            keyframe: true,
            data,
        }))
    }
    fn seek(&mut self, to: Duration, _: SeekMode) -> Result<()> {
        let sample = (to.as_nanos() * u128::from(self.stream.sample_rate) / 1_000_000_000)
            .min(u128::from(self.samples)) as u32;
        let index = (sample / self.frame_samples) as usize;
        self.file.seek(SeekFrom::Start(self.offsets[index]))?;
        self.index = index;
        Ok(())
    }
}
