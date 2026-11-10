//! DSD (Direct Stream Digital) to PCM conversion and the `.dsf` and `.dff` demuxers.
//!
//! [`Fir`] is FFmpeg's `dsd2pcm` (libavcodec/dsd.c, after Sebastian Gesemann): each DSD byte
//! of a channel yields one float sample at an eighth of the DSD bit rate, the output of a
//! 96 tap symmetric low-pass FIR evaluated with per-byte lookup tables. The tables are built
//! with the same double additions in the same order, and every sample is summed in the same
//! order, so the output is bit identical to FFmpeg's `dsd_lsbf`, `dsd_msbf`,
//! `dsd_lsbf_planar` and `dsd_msbf_planar` decoders ([`Decoder`]) and to the DSD path of its
//! `wavpack` decoder.
//!
//! [`DsfDemuxer`] reads Sony's DSF (planar 4096 byte channel blocks, either bit order) and
//! [`DffDemuxer`] Philips' DSDIFF with uncompressed (`DSD `) sound data; DST compressed
//! DSDIFF is [`Error::Unsupported`]. ID3 tags are skipped; the front cover of a DSF tag is
//! an attachment (FFmpeg exposes it as a video stream).

#![forbid(unsafe_code)]

mod dff;
mod dsf;

pub use dff::DffDemuxer;
pub use dsf::DsfDemuxer;

use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

/// Half of the 96 tap symmetric low-pass filter (FFmpeg's `htaps`, digits verbatim).
#[allow(clippy::excessive_precision)]
const HTAPS: [f64; 48] = [
    0.09950731974056658,
    0.09562845727714668,
    0.08819647126516944,
    0.07782552527068175,
    0.06534876523171299,
    0.05172629311427257,
    0.0379429484910187,
    0.02490921351762261,
    0.0133774746265897,
    0.003883043418804416,
    -0.003284703416210726,
    -0.008080250212687497,
    -0.01067241812471033,
    -0.01139427235000863,
    -0.0106813877974587,
    -0.009007905078766049,
    -0.006828859761015335,
    -0.004535184322001496,
    -0.002425035959059578,
    -0.0006922187080790708,
    0.0005700762133516592,
    0.001353838005269448,
    0.001713709169690937,
    0.001742046839472948,
    0.001545601648013235,
    0.001226696225277855,
    0.0008704322683580222,
    0.0005381636200535649,
    0.000266446345425276,
    7.002968738383528e-05,
    -5.279407053811266e-05,
    -0.0001140625650874684,
    -0.0001304796361231895,
    -0.0001189970287491285,
    -9.396247155265073e-05,
    -6.577634378272832e-05,
    -4.07492895872535e-05,
    -2.17407957554587e-05,
    -9.163058931391722e-06,
    -2.017460145032201e-06,
    1.249721855219005e-06,
    2.166655190537392e-06,
    1.930520892991082e-06,
    1.319400334374195e-06,
    7.410039764949091e-07,
    3.423230509967409e-07,
    1.244182214744588e-07,
    3.130441005359396e-08,
];

/// Lookup tables of eight taps each.
const CTABLES: usize = HTAPS.len().div_ceil(8);
const FIFO: usize = 16;
const FIFO_MASK: usize = FIFO - 1;
/// `0x69` repeated is DSD silence; least significant bit first it reads `0x96`.
const SILENCE_MSBF: u8 = 0x69;
const SILENCE_LSBF: u8 = 0x96;

type Tables = [[f64; 256]; CTABLES];

/// FFmpeg's `dsd_ctables_tableinit`: for every byte, the signed sum of eight taps per table,
/// the tables stored in reverse order, and the least significant bit first variant indexed
/// by the bit-reversed byte.
const fn tables() -> [Tables; 2] {
    let mut msbf = [[0f64; 256]; CTABLES];
    let mut lsbf = [[0f64; 256]; CTABLES];
    let mut e = 0;
    while e < 256 {
        let mut acc = [0f64; CTABLES];
        let mut m = 0;
        while m < 8 {
            let sign = (((e >> (7 - m)) & 1) * 2) as f64 - 1.0;
            let mut t = 0;
            while t < CTABLES {
                acc[t] += sign * HTAPS[t * 8 + m];
                t += 1;
            }
            m += 1;
        }
        let mut t = 0;
        while t < CTABLES {
            msbf[CTABLES - 1 - t][e] = acc[t];
            lsbf[CTABLES - 1 - t][(e as u8).reverse_bits() as usize] = acc[t];
            t += 1;
        }
        e += 1;
    }
    [msbf, lsbf]
}

static TABLES: [Tables; 2] = tables();

/// Bit order of the DSD bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitOrder {
    /// The earliest bit is the most significant one (DSDIFF, DSF with 8 bits per sample).
    Msbf,
    /// The earliest bit is the least significant one (DSF with 1 bit per sample).
    Lsbf,
}

/// One channel's conversion state: the last sixteen DSD bytes.
#[derive(Clone, Debug)]
pub struct Fir {
    buf: [u8; FIFO],
    pos: usize,
}

impl Fir {
    /// A filter whose history is DSD silence in `order`, as FFmpeg's DSD decoders start.
    pub fn new(order: BitOrder) -> Self {
        Self::filled(match order {
            BitOrder::Msbf => SILENCE_MSBF,
            BitOrder::Lsbf => SILENCE_LSBF,
        })
    }

    /// A filter whose history is sixteen copies of `byte` (FFmpeg's WavPack decoder starts
    /// with `0x69` whatever the bit order).
    pub fn filled(byte: u8) -> Self {
        Self {
            buf: [byte; FIFO],
            pos: 0,
        }
    }

    /// Converts `out.len() / out_stride` bytes, `input[i * in_stride]`, into
    /// `out[i * out_stride]` (FFmpeg's `ff_dsd2pcm_translate`).
    pub fn translate(
        &mut self,
        order: BitOrder,
        input: &[u8],
        in_stride: usize,
        out: &mut [f32],
        out_stride: usize,
    ) {
        let tables = &TABLES[usize::from(order == BitOrder::Lsbf)];
        let mut pos = self.pos;
        let buf = &mut self.buf;
        for (&byte, sample) in input
            .iter()
            .step_by(in_stride.max(1))
            .zip(out.iter_mut().step_by(out_stride.max(1)))
        {
            buf[pos] = byte;
            // The older half of the window is read with its bits reversed.
            let old = pos.wrapping_sub(CTABLES) & FIFO_MASK;
            buf[old] = buf[old].reverse_bits();
            let mut sum = 0f64;
            for (i, table) in tables.iter().enumerate() {
                let a = buf[pos.wrapping_sub(i) & FIFO_MASK];
                let b = buf[(pos + i).wrapping_sub(CTABLES * 2 - 1) & FIFO_MASK];
                sum += table[usize::from(a)] + table[usize::from(b)];
            }
            *sample = sum as f32;
            pos = (pos + 1) & FIFO_MASK;
        }
        self.pos = pos;
    }
}

/// How a DSD packet lays out its bytes, from FFmpeg's four codec names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub order: BitOrder,
    /// Each channel's bytes in turn (`*_planar`) rather than one byte per channel in turn.
    pub planar: bool,
}

impl Layout {
    pub fn from_codec(codec: &Codec) -> Option<Self> {
        let Codec::Other(name) = codec else {
            return None;
        };
        let (order, planar) = match name.as_str() {
            "dsd_lsbf" => (BitOrder::Lsbf, false),
            "dsd_msbf" => (BitOrder::Msbf, false),
            "dsd_lsbf_planar" => (BitOrder::Lsbf, true),
            "dsd_msbf_planar" => (BitOrder::Msbf, true),
            _ => return None,
        };
        Some(Self { order, planar })
    }

    pub fn codec(self) -> Codec {
        Codec::Other(
            match (self.order, self.planar) {
                (BitOrder::Lsbf, false) => "dsd_lsbf",
                (BitOrder::Msbf, false) => "dsd_msbf",
                (BitOrder::Lsbf, true) => "dsd_lsbf_planar",
                (BitOrder::Msbf, true) => "dsd_msbf_planar",
            }
            .into(),
        )
    }
}

/// Streaming DSD decoder: one interleaved float [`AudioFrame`] per packet, one sample per
/// DSD byte of each channel, at the stream's sample rate (the DSD bit rate over eight).
///
/// Like FFmpeg's, the filter history carries across packets and is not reset by
/// [`AudioDecoder::flush`]; trailing bytes short of one per channel are dropped.
pub struct Decoder {
    layout: Layout,
    channels: usize,
    sample_rate: u32,
    filters: Vec<Fir>,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Accepts the four DSD codecs; any other codec is [`Error::Unsupported`].
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        let layout = Layout::from_codec(&stream.codec)
            .ok_or_else(|| Error::Unsupported(format!("codec {:?} is not DSD", stream.codec)))?;
        if stream.channels == 0 || stream.sample_rate == 0 {
            return Err(Error::Invalid("DSD stream without channels or rate".into()));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(Error::Invalid(
                "DSD stream with an invalid time base".into(),
            ));
        }
        let channels = usize::from(stream.channels);
        Ok(Self {
            layout,
            channels,
            sample_rate: stream.sample_rate,
            filters: vec![Fir::new(layout.order); channels],
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Converts one packet to interleaved samples, advancing the filters.
    pub fn decode_packet(&mut self, data: &[u8]) -> Vec<f32> {
        let channels = self.channels;
        let frames = data.len() / channels;
        if frames == 0 {
            return Vec::new();
        }
        let mut out = vec![0f32; frames * channels];
        for (c, filter) in self.filters.iter_mut().enumerate() {
            let (input, stride) = if self.layout.planar {
                (&data[c * frames..(c + 1) * frames], 1)
            } else {
                (&data[c..], channels)
            };
            filter.translate(self.layout.order, input, stride, &mut out[c..], channels);
        }
        out
    }

    fn duration(&self, frames: usize) -> i64 {
        let numerator = frames as i128 * i128::from(self.time_base.den);
        let denominator = i128::from(self.sample_rate) * i128::from(self.time_base.num);
        (numerator / denominator.max(1)) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let samples = self.decode_packet(&packet.data);
        if samples.is_empty() {
            return Ok(());
        }
        let frames = samples.len() / self.channels;
        let pts = packet.pts.or(self.next_pts).unwrap_or(0);
        self.next_pts = Some(pts.saturating_add(self.duration(frames)));
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: self.sample_rate,
            channels: self.channels as u16,
            samples,
        });
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_mirror_bit_reversal_and_sum_the_taps() {
        let [msbf, lsbf] = &TABLES;
        for t in 0..CTABLES {
            for e in 0..256 {
                assert_eq!(
                    msbf[t][e].to_bits(),
                    lsbf[t][usize::from((e as u8).reverse_bits())].to_bits()
                );
            }
            // All ones and all zeros give the plus and minus sums of the table's taps.
            let taps: f64 = HTAPS[(CTABLES - 1 - t) * 8..][..8].iter().sum();
            assert!((msbf[t][255] - taps).abs() < 1e-15);
            assert!((msbf[t][0] + taps).abs() < 1e-15);
        }
    }

    #[test]
    fn silence_converges_to_zero_and_ones_to_the_dc_gain() {
        let mut fir = Fir::new(BitOrder::Msbf);
        let mut out = [1f32; 64];
        fir.translate(BitOrder::Msbf, &[SILENCE_MSBF; 64], 1, &mut out, 1);
        // Once the initial, unreversed history has left the reversed half: exactly zero.
        assert!(out[..CTABLES - 1].iter().all(|s| s.abs() < 1e-2), "{out:?}");
        assert!(out[CTABLES - 1..].iter().all(|&s| s == 0.0), "{out:?}");
        let mut fir = Fir::new(BitOrder::Lsbf);
        let mut out = [0f32; 64];
        fir.translate(BitOrder::Lsbf, &[0xff; 64], 1, &mut out, 1);
        let gain: f64 = 2.0 * HTAPS.iter().sum::<f64>();
        assert!((f64::from(out[63]) - gain).abs() < 1e-6);
    }

    #[test]
    fn strides_and_split_packets_match_one_pass() {
        let input: Vec<u8> = (0..300u32).map(|i| (i * 37 + i / 7) as u8).collect();
        let mut whole = vec![0f32; 300];
        Fir::new(BitOrder::Lsbf).translate(BitOrder::Lsbf, &input, 1, &mut whole, 1);
        let mut fir = Fir::new(BitOrder::Lsbf);
        let mut parts = vec![0f32; 300];
        let (a, b) = parts.split_at_mut(123);
        fir.translate(BitOrder::Lsbf, &input[..123], 1, a, 1);
        fir.translate(BitOrder::Lsbf, &input[123..], 1, b, 1);
        assert_eq!(whole, parts);
        let spread: Vec<u8> = input.iter().flat_map(|&b| [b, 0, 0]).collect();
        let mut strided = vec![0f32; 600];
        Fir::new(BitOrder::Lsbf).translate(BitOrder::Lsbf, &spread, 3, &mut strided, 2);
        assert_eq!(
            whole,
            strided.iter().step_by(2).copied().collect::<Vec<_>>()
        );
    }
}
