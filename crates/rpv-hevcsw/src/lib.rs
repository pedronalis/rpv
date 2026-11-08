#![forbid(unsafe_code)]
//! Software HEVC decoder for 8-bit 4:2:0 streams.
mod cabac;
mod decode;
mod filter;
mod intra;
mod transform;
pub use decode::{Frame, Plane};

use rpv_core::{Codec, ColorInfo, Error, Packet, PixelFormat, Result, StreamInfo, VideoDecoder};
use rpv_hevc::{Event, Params, Parser, Picture};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

#[derive(Clone)]
pub struct Decoder {
    parser: Parser,
    params: Option<Params>,
    store: BTreeMap<u8, decode::Stored>,
    ready: VecDeque<Arc<rpv_core::VideoFrame>>,
    colors: BTreeMap<u8, ColorInfo>,
    previous: Option<rpv_hevc::slice::Slice>,
}

impl Decoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Hevc {
            return Err(Error::Unsupported("rpv-hevcsw needs HEVC".into()));
        }
        Ok(Self {
            parser: Parser::new(info)?,
            params: None,
            store: BTreeMap::new(),
            ready: VecDeque::new(),
            colors: BTreeMap::new(),
            previous: None,
        })
    }

    pub fn drain(&mut self) -> Result<()> {
        let mut next = self.clone();
        let events = next.parser.flush();
        next.handle(events)?;
        *self = next;
        Ok(())
    }

    fn queue_frame(&mut self, frame: rpv_core::VideoFrame) -> Result<()> {
        let bytes: usize = frame.planes.iter().map(|p| p.data.len()).sum();
        let queued: usize = self
            .ready
            .iter()
            .flat_map(|f| &f.planes)
            .map(|p| p.data.len())
            .sum();
        if self.ready.len() >= 64 || queued.saturating_add(bytes) > 64 * 1024 * 1024 {
            return Err(Error::Invalid("HEVC software output queue limit".into()));
        }
        self.ready.push_back(Arc::new(frame));
        Ok(())
    }

    fn handle(&mut self, events: Vec<Event>) -> Result<()> {
        for event in events {
            match event {
                Event::Params(mut p) => {
                    // The shared parser/native boundary keeps diagonal scan
                    // lists. Convert only this software decoder's owned copy.
                    let sps = Arc::make_mut(&mut p.sps);
                    let pps = Arc::make_mut(&mut p.pps);
                    for lists in std::iter::once(&mut sps.scaling).chain(pps.scaling.iter_mut()) {
                        for list in &mut lists.ScalingList4x4 {
                            *list = raster(*list, 4);
                        }
                        for list in lists
                            .ScalingList8x8
                            .iter_mut()
                            .chain(lists.ScalingList16x16.iter_mut())
                            .chain(lists.ScalingList32x32.iter_mut())
                        {
                            *list = raster(*list, 8);
                        }
                    }
                    if std::env::var_os("RPV_HVCTRACE").is_some() {
                        eprintln!(
                            "PPS useDQP={} dqp={} usets={} maxts={} tq={} cip={}",
                            p.pps.data.flags.cu_qp_delta_enabled_flag(),
                            p.pps.data.diff_cu_qp_delta_depth,
                            p.pps.data.flags.transform_skip_enabled_flag(),
                            p.pps.data.log2_max_transform_skip_block_size_minus2,
                            p.pps.data.flags.transquant_bypass_enabled_flag(),
                            p.pps.data.flags.constrained_intra_pred_flag()
                        );
                    }
                    self.params = Some(p);
                    self.previous = None;
                }
                Event::Decode(picture) => self.decode_picture(&picture)?,
                Event::Output { slot, pts } => {
                    let Some(stored) = self.store.get(&slot) else {
                        continue;
                    };
                    let sps = self.params.as_ref().unwrap().sps.clone();
                    let mut out = frame_from(&stored.frame, &sps, stored.crop);
                    out.pts = pts;
                    out.color = *self
                        .colors
                        .get(&slot)
                        .ok_or_else(|| Error::Invalid("HEVC picture color missing".into()))?;
                    self.queue_frame(out)?;
                }
                Event::Free { slot } => {
                    self.store.remove(&slot);
                    self.colors.remove(&slot);
                }
            }
        }
        Ok(())
    }

    fn decode_picture(&mut self, picture: &Picture) -> Result<()> {
        let params = self
            .params
            .as_ref()
            .ok_or_else(|| Error::Invalid("HEVC picture before parameters".into()))?;
        let sps = params.sps.clone();
        let pps = params.pps.clone();
        let crop = crop_of(&sps);
        for &(slot, info) in &picture.references {
            if let Some(stored) = self.store.get_mut(&slot) {
                stored.long = info.flags.used_for_long_term_reference() != 0;
            }
        }
        let mut dec = decode::PictureDecoder::new(&sps, &pps)?;
        dec.begin_picture(picture.header.PicOrderCntVal, picture.header.PicOrderCntVal);
        dec.set_references(decode::build_references(picture, &self.store));
        let bytes = &picture.bitstream;
        let mut previous: Option<rpv_hevc::slice::Slice> = None;
        for (i, &offset) in picture.offsets.iter().enumerate() {
            let start = offset as usize + 3;
            let end = picture
                .offsets
                .get(i + 1)
                .map(|&v| v as usize)
                .unwrap_or(bytes.len());
            if start >= end || start >= bytes.len() {
                return Err(Error::Invalid("HEVC slice offset".into()));
            }
            let nal = &bytes[start..end.min(bytes.len())];
            let mut slice = rpv_hevc::slice::parse(nal, &sps, &pps)?;
            if slice.dependent {
                let inherited = previous.as_ref().ok_or_else(|| {
                    Error::Invalid("HEVC dependent slice without independent slice".into())
                })?;
                let (address, entry_points, header_bits) =
                    (slice.address, slice.entry_points, slice.header_bits);
                slice = inherited.clone();
                slice.first = false;
                slice.dependent = true;
                slice.address = address;
                slice.entry_points = entry_points;
                slice.header_bits = header_bits;
            } else {
                previous = Some(slice.clone());
            }
            let rbsp = rpv_core::bits::unescape(&nal[2..]);
            dec.decode_slice(&slice, &rbsp)?;
        }
        dec.finish();
        self.colors.insert(picture.slot, color_of(&sps));
        self.store.insert(
            picture.slot,
            decode::Stored {
                frame: Arc::new(dec.frame),
                long: false,
                crop,
            },
        );
        Ok(())
    }
}

fn raster<const N: usize>(input: [u8; N], n: usize) -> [u8; N] {
    let mut output = [0; N];
    let mut index = 0;
    for sum in 0..2 * n - 1 {
        for x in 0..=sum.min(n - 1) {
            let y = sum - x;
            if y < n {
                output[y * n + x] = input[index];
                index += 1;
            }
        }
    }
    output
}

fn crop_of(sps: &rpv_hevc::syntax::Sps) -> decode::Crop {
    let left = sps.crop[0] as usize * 2;
    let right = sps.crop[1] as usize * 2;
    let top = sps.crop[2] as usize * 2;
    let bottom = sps.crop[3] as usize * 2;
    decode::Crop {
        left,
        top,
        width: (sps.data.pic_width_in_luma_samples as usize).saturating_sub(left + right),
        height: (sps.data.pic_height_in_luma_samples as usize).saturating_sub(top + bottom),
    }
}

fn color_of(sps: &rpv_hevc::syntax::Sps) -> ColorInfo {
    sps.vui.as_ref().map_or(
        ColorInfo {
            matrix: 1,
            primaries: 1,
            transfer: 1,
            full_range: false,
        },
        |v| ColorInfo {
            matrix: v.data.matrix_coeffs,
            primaries: v.data.colour_primaries,
            transfer: v.data.transfer_characteristics,
            full_range: v.data.flags.video_full_range_flag() != 0,
        },
    )
}

fn frame_from(
    decoded: &Frame,
    sps: &rpv_hevc::syntax::Sps,
    crop: decode::Crop,
) -> rpv_core::VideoFrame {
    let cw = crop.width;
    let ch = crop.height;
    let mut planes = Vec::with_capacity(3);
    for p in 0..3 {
        let src = match p {
            0 => &decoded.y,
            1 => &decoded.u,
            _ => &decoded.v,
        };
        let ox = if p == 0 { crop.left } else { crop.left / 2 };
        let oy = if p == 0 { crop.top } else { crop.top / 2 };
        let w = if p == 0 { cw } else { cw / 2 };
        let h = if p == 0 { ch } else { ch / 2 };
        let mut data = Vec::with_capacity(w * h);
        for y in 0..h {
            let row = oy + y;
            let line = &src.data[row * src.w + ox..row * src.w + ox + w];
            data.extend_from_slice(line);
        }
        planes.push(rpv_core::Plane { stride: w, data });
    }
    let color = color_of(sps);
    rpv_core::VideoFrame {
        pts: 0,
        width: cw as u32,
        height: ch as u32,
        format: PixelFormat::Yuv420p,
        color,
        planes,
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.len() > 64 * 1024 * 1024 {
            return Err(Error::Invalid("HEVC input exceeds limit".into()));
        }
        let mut next = self.clone();
        let events = next.parser.push(pkt)?;
        next.handle(events)?;
        *self = next;
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<rpv_core::VideoFrame>> {
        Ok(self.ready.pop_front().map(|frame| {
            Arc::try_unwrap(frame).unwrap_or_else(|frame| rpv_core::VideoFrame {
                pts: frame.pts,
                width: frame.width,
                height: frame.height,
                format: frame.format,
                color: frame.color,
                planes: frame
                    .planes
                    .iter()
                    .map(|p| rpv_core::Plane {
                        stride: p.stride,
                        data: p.data.clone(),
                    })
                    .collect(),
            })
        }))
    }

    fn flush(&mut self) {
        self.parser.reset();
        self.params = None;
        self.previous = None;
        self.ready.clear();
        self.store.clear();
        self.colors.clear();
    }
}

#[cfg(test)]
mod contracts {
    use super::*;
    fn info() -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Video,
            codec: Codec::Hevc,
            time_base: rpv_core::Rational { num: 1, den: 24 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: 64,
            height: 64,
            sample_rate: 0,
            channels: 0,
        }
    }
    fn packet() -> Packet {
        Packet {
            stream: 0,
            pts: Some(0),
            dts: Some(0),
            duration: None,
            keyframe: true,
            data: include_bytes!("../tests/data/tiny.hevc").to_vec(),
        }
    }
    fn frame() -> rpv_core::VideoFrame {
        rpv_core::VideoFrame {
            pts: 0,
            width: 2,
            height: 2,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                rpv_core::Plane {
                    stride: 2,
                    data: vec![0; 4],
                },
                rpv_core::Plane {
                    stride: 1,
                    data: vec![0],
                },
                rpv_core::Plane {
                    stride: 1,
                    data: vec![0],
                },
            ],
        }
    }
    #[test]
    fn flush_discards_queued_output_and_reference_pictures() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        assert!(!decoder.ready.is_empty());
        decoder.flush();
        assert!(decoder.receive().unwrap().is_none());
        assert!(decoder.store.is_empty());
        decoder.send(&packet()).unwrap();
        decoder.drain().unwrap();
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 4);
    }
    #[test]
    fn output_frame_count_is_bounded_without_losing_prior_frames() {
        let mut decoder = Decoder::new(&info()).unwrap();
        for _ in 0..64 {
            decoder.queue_frame(frame()).unwrap();
        }
        assert!(decoder.queue_frame(frame()).is_err());
        assert_eq!(decoder.ready.len(), 64);
    }
    #[test]
    fn output_byte_limit_is_independent_of_frame_count() {
        let mut decoder = Decoder::new(&info()).unwrap();
        let mut big = frame();
        big.planes[0].data.resize(64 * 1024 * 1024 - 2, 0);
        decoder.queue_frame(big).unwrap();
        assert!(decoder.queue_frame(frame()).is_err());
        assert_eq!(decoder.ready.len(), 1);
    }
    #[test]
    fn full_range_metadata_is_preserved() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        let stored = decoder.store.values().next().unwrap();
        let mut sps = decoder.params.as_ref().unwrap().sps.as_ref().clone();
        sps.vui
            .as_mut()
            .unwrap()
            .data
            .flags
            .set_video_full_range_flag(1);
        assert!(
            frame_from(&stored.frame, &sps, stored.crop)
                .color
                .full_range
        );
    }
    #[test]
    fn delayed_output_keeps_its_original_picture_color() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        decoder.ready.clear();
        let slot = *decoder.store.keys().next().unwrap();
        let original = decoder
            .params
            .as_ref()
            .unwrap()
            .sps
            .vui
            .as_ref()
            .unwrap()
            .data
            .matrix_coeffs;
        Arc::make_mut(&mut decoder.params.as_mut().unwrap().sps)
            .vui
            .as_mut()
            .unwrap()
            .data
            .matrix_coeffs = 9;
        decoder
            .handle(vec![Event::Output { slot, pts: 77 }])
            .unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.pts, 77);
        assert_eq!(frame.color.matrix, original);
    }

    #[test]
    fn software_scaling_lists_convert_diagonal_scan_without_changing_shared_lists() {
        assert_eq!(
            raster(std::array::from_fn::<_, 16, _>(|i| (i + 1) as u8), 4),
            [1, 3, 6, 10, 2, 5, 9, 13, 4, 8, 12, 15, 7, 11, 14, 16]
        );
        let shared = rpv_hevc::scaling::defaults();
        assert_eq!(
            &raster(shared.ScalingList8x8[0], 8)[..8],
            &[16, 16, 16, 16, 17, 18, 21, 24]
        );
        assert_eq!(&shared.ScalingList8x8[0][..8], &[16; 8]);
    }
    #[test]
    fn overflowing_send_rolls_back_all_new_output() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        while decoder.ready.len() < 63 {
            decoder.queue_frame(frame()).unwrap();
        }
        let mut batch = packet();
        batch.data = batch.data.repeat(8);
        assert!(decoder.send(&batch).is_err());
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 63, "failed send leaked partially produced frames");
    }
    #[test]
    fn failed_drain_can_be_retried_after_consuming_the_full_queue() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        let pending = 4 - decoder.ready.len();
        while decoder.ready.len() < 64 {
            decoder.queue_frame(frame()).unwrap();
        }
        assert!(decoder.drain().is_err());
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 64);
        decoder.drain().unwrap();
        let mut tail = 0;
        while decoder.receive().unwrap().is_some() {
            tail += 1;
        }
        assert_eq!(tail, pending, "failed drain lost pending pictures");
    }
    #[test]
    fn params_convert_only_owned_copies_of_shared_scaling_lists() {
        let mut parser = Parser::new(&info()).unwrap();
        let mut params = parser
            .push(&packet())
            .unwrap()
            .into_iter()
            .find_map(|event| match event {
                Event::Params(p) => Some(p),
                _ => None,
            })
            .unwrap();
        Arc::make_mut(&mut params.pps).scaling = Some(rpv_hevc::scaling::defaults());
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.handle(vec![Event::Params(params.clone())]).unwrap();
        assert_eq!(&params.sps.scaling.ScalingList8x8[0][..8], &[16; 8]);
        assert_eq!(
            &params.pps.scaling.as_ref().unwrap().ScalingList8x8[0][..8],
            &[16; 8]
        );
        let owned = decoder.params.as_ref().unwrap();
        assert_eq!(
            &owned.sps.scaling.ScalingList8x8[0][..8],
            &[16, 16, 16, 16, 17, 18, 21, 24]
        );
        assert_eq!(
            &owned.pps.scaling.as_ref().unwrap().ScalingList8x8[0][..8],
            &[16, 16, 16, 16, 17, 18, 21, 24]
        );
    }
}
