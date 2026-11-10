//! Frame-level decoding: reference slots, CDF contexts, tiles, post filters
//! and output (sections 7.4, 7.18, 7.20 and 7.21).
use crate::cdf::Cdfs;
use crate::decode::Fd;
use crate::frame::{Plane, RefFrame};
use crate::inter::Refs;
use rpv_av1::{Event, Parser, Picture};
use rpv_core::{
    ColorInfo, Error, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame,
    VideoFrameParts,
};
use std::collections::VecDeque;
use std::sync::Arc;

/// Largest picture dimension accepted before any allocation.
const MAX_DIM: u32 = 16384;
/// Largest picture area accepted before any allocation (8K plus margin).
const MAX_AREA: u64 = 8192 * 4352;

pub struct Decoder {
    parser: Parser,
    seq: Option<rpv_av1::Params>,
    frames: [Option<Arc<RefFrame>>; 16],
    out: VecDeque<VideoFrame>,
}

impl Decoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        Ok(Self {
            parser: Parser::new(info)?,
            seq: None,
            frames: std::array::from_fn(|_| None),
            out: VecDeque::new(),
        })
    }

    fn decode_picture(&mut self, pic: &Picture) -> Result<()> {
        let seq = self
            .seq
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 picture before sequence header".into()))?;
        let h = pic.header.clone();
        if seq.color.flags.mono_chrome() != 0 {
            return Err(Error::Unsupported(
                "AV1 software decoder: monochrome output".into(),
            ));
        }
        if h.width > MAX_DIM
            || h.height > MAX_DIM
            || h.upscaled > MAX_DIM
            || u64::from(h.upscaled) * u64::from(h.height) > MAX_AREA
        {
            return Err(Error::Unsupported(format!(
                "AV1 software decoder: {}x{} exceeds the picture limit",
                h.upscaled, h.height
            )));
        }
        let mut refs = Refs::default();
        for (i, &slot) in pic.reference_slots.iter().enumerate() {
            if slot >= 0 {
                refs.frames[i + 1] = self.frames[slot as usize].clone();
            }
        }
        let mut fd = Fd::new(h.clone(), seq.clone())?;
        let primary = h.data.primary_ref_frame as usize;
        let mut frame_cdf = if primary == 7 {
            let q = match h.quant.base_q_idx {
                0..=20 => 0,
                21..=60 => 1,
                61..=120 => 2,
                _ => 3,
            };
            Cdfs::new(q)
        } else {
            let prev = refs.frames[primary + 1]
                .as_ref()
                .ok_or_else(|| Error::Invalid("AV1 primary reference frame absent".into()))?;
            let mut c = prev.cdfs.clone();
            c.reset_counters();
            if fd.seg_enabled && prev.mi_rows == fd.mi_rows && prev.mi_cols == fd.mi_cols {
                for r in 0..fd.mi_rows {
                    for col in 0..fd.mi_cols {
                        fd.prev_segment_ids[r * fd.mi_stride + col] =
                            prev.segment_ids[r * fd.mi_cols + col];
                    }
                }
            }
            c
        };
        if fd.iv.use_ref_frame_mvs {
            fd.motion_field_estimation(&refs);
        }
        let cols = h.tiles.data.TileCols as usize;
        let rows = h.tiles.data.TileRows as usize;
        if pic.offsets.len() != cols * rows || pic.sizes.len() != cols * rows {
            return Err(Error::Invalid("AV1 tile count mismatch".into()));
        }
        let update_id = h.tiles.data.context_update_tile_id as usize;
        let mut saved = None;
        for tile in 0..cols * rows {
            let start = pic.offsets[tile] as usize;
            let end = start + pic.sizes[tile] as usize;
            let data = pic
                .bitstream
                .get(start..end)
                .ok_or_else(|| Error::Invalid("AV1 tile outside bitstream".into()))?;
            fd.cdf = frame_cdf.clone();
            fd.decode_tile(data, tile / cols, tile % cols, &refs)?;
            if tile == update_id {
                saved = Some(std::mem::replace(&mut fd.cdf, Cdfs::new(0)));
            }
        }
        if h.data.flags.disable_frame_end_update_cdf() == 0 {
            if let Some(s) = saved {
                frame_cdf = s;
            }
        }
        let (mf_ref_frames, mf_mvs) = fd.motion_field_storage();
        fd.loop_filter();
        let cdef = fd.cdef();
        let up_cdef = fd.upscale(cdef);
        let cur = std::mem::take(&mut fd.cur);
        let up_cur = fd.upscale(cur);
        let lr = fd.loop_restoration(&up_cur, &up_cdef);
        drop((up_cur, up_cdef));
        let n = fd.mi_rows * fd.mi_cols;
        let mut segment_ids = vec![0u8; n];
        let keep_prev = fd.seg_enabled && !fd.seg_update_map;
        for r in 0..fd.mi_rows {
            for c in 0..fd.mi_cols {
                let i = r * fd.mi_stride + c;
                segment_ids[r * fd.mi_cols + c] = if keep_prev {
                    fd.prev_segment_ids[i]
                } else {
                    fd.mi[i].segment_id
                };
            }
        }
        self.frames[pic.slot as usize] = Some(Arc::new(RefFrame {
            planes: lr,
            bit_depth: fd.bit_depth as u8,
            sub_x: fd.sub_x as u8,
            sub_y: fd.sub_y as u8,
            num_planes: fd.num_planes,
            upscaled_width: fd.upscaled_width,
            frame_height: fd.frame_height,
            mi_rows: fd.mi_rows,
            mi_cols: fd.mi_cols,
            frame_type: h.data.frame_type as u32,
            saved_order_hints: h.data.OrderHints,
            cdfs: frame_cdf,
            mf_ref_frames,
            mf_mvs,
            segment_ids,
            header: h,
        }));
        Ok(())
    }

    fn output(&mut self, slot: u8, pts: i64) -> Result<()> {
        let f = self.frames[slot as usize]
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 output of an empty slot".into()))?;
        let seq = self
            .seq
            .as_ref()
            .ok_or_else(|| Error::Invalid("AV1 output before sequence header".into()))?;
        // MC_IDENTITY is matrix_coefficients 0.
        let grained = (f.header.data.flags.apply_grain() != 0)
            .then(|| crate::grain::apply(&f, seq.color.matrix_coefficients as u32 == 0));
        self.out.push_back(to_video(
            &f,
            grained.as_ref().unwrap_or(&f.planes),
            pts,
            seq,
        ));
        Ok(())
    }

    /// Drains the delayed presentation at end of stream; `flush` is reserved
    /// for seek and reset.
    pub fn drain(&mut self) -> Result<()> {
        for event in self.parser.flush() {
            if let Event::Output { slot, pts, .. } = event {
                self.output(slot, pts)?;
            }
        }
        Ok(())
    }

    fn send_packet(&mut self, pkt: &Packet) -> Result<()> {
        if self.out.len() >= 16 {
            return Err(Error::Invalid("AV1 output queue limit".into()));
        }
        for event in self.parser.push(pkt)? {
            match event {
                Event::Params(p) => self.seq = Some(p),
                Event::Decode(pic) => self.decode_picture(&pic)?,
                Event::Output { slot, pts, .. } => self.output(slot, pts)?,
                Event::Free { slot } => self.frames[slot as usize] = None,
            }
        }
        Ok(())
    }
}

fn format(f: &RefFrame) -> PixelFormat {
    use PixelFormat::*;
    match (f.sub_x, f.sub_y, f.bit_depth) {
        (1, 1, 8) => Yuv420p,
        (1, 1, 10) => Yuv420p10,
        (1, 1, _) => Yuv420p12,
        (1, 0, 8) => Yuv422p,
        (1, 0, 10) => Yuv422p10,
        (1, 0, _) => Yuv422p12,
        (_, _, 8) => Yuv444p,
        (_, _, 10) => Yuv444p10,
        _ => Yuv444p12,
    }
}

fn to_video(
    f: &RefFrame,
    src_planes: &[Plane; 3],
    pts: i64,
    seq: &rpv_av1::sequence::Sequence,
) -> VideoFrame {
    let bytes = if f.bit_depth > 8 { 2 } else { 1 };
    let mut planes = Vec::with_capacity(3);
    for (p, src) in src_planes.iter().enumerate().take(f.num_planes) {
        let (sx, sy) = if p == 0 {
            (0, 0)
        } else {
            (f.sub_x as usize, f.sub_y as usize)
        };
        let w = (f.upscaled_width + sx) >> sx;
        let h = (f.frame_height + sy) >> sy;
        planes.push(pack(src, w, h, bytes));
    }
    let c = &seq.color;
    let color = ColorInfo {
        matrix: c.matrix_coefficients as u8,
        primaries: c.color_primaries as u8,
        transfer: c.transfer_characteristics as u8,
        full_range: c.flags.color_range() != 0,
    };
    VideoFrame::new(VideoFrameParts {
        pts,
        width: f.upscaled_width as u32,
        height: f.frame_height as u32,
        format: format(f),
        color,
        planes,
    })
    .with_metadata({
        let mut m = rpv_core::VideoMetadata::decoded(color, f.bit_depth);
        m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
        m
    })
}

fn pack(src: &Plane, w: usize, h: usize, bytes: usize) -> rpv_core::Plane {
    let mut data = vec![0u8; w * h * bytes];
    for row in 0..h {
        let line = &src.data[row * src.stride..row * src.stride + w];
        let out = &mut data[row * w * bytes..(row + 1) * w * bytes];
        if bytes == 1 {
            for (d, &s) in out.iter_mut().zip(line) {
                *d = s as u8;
            }
        } else {
            for (d, &s) in out.as_chunks_mut::<2>().0.iter_mut().zip(line) {
                d.copy_from_slice(&s.to_le_bytes());
            }
        }
    }
    rpv_core::Plane {
        stride: w * bytes,
        data,
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        let queued = self.out.len();
        match self.send_packet(pkt) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.out.truncate(queued);
                self.parser.reset();
                self.frames = std::array::from_fn(|_| None);
                Err(e)
            }
        }
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.parser.reset();
        self.frames = std::array::from_fn(|_| None);
    }
}
