//! Decoded picture storage and VP9 per-mode-info bookkeeping.
use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame};
use std::sync::Arc;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Mv {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct Mi {
    pub skip: u8,
    pub tx: u8,
    pub size: u8,
    pub mode: u8,
    pub seg: u8,
    pub refs: [i8; 2],
}

pub(crate) struct Frame {
    pub width: usize,
    pub height: usize,
    /// Coded bit depth (8, 10 or 12).
    pub depth: u8,
    pub quantizer: Option<rpv_core::Quantizer>,
    /// Chroma subsampling shifts.
    pub ss_x: u8,
    pub ss_y: u8,
    pub max: i32,
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub sb_cols: usize,
    pub stride: usize,
    pub uv_stride: usize,
    pub cw: usize,
    pub ch: usize,
    pub y: Vec<u16>,
    pub u: Vec<u16>,
    pub v: Vec<u16>,
    pub segmap: Vec<u8>,
    pub mi: Arc<Vec<Mi>>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
    /// Pre-loop-filter copy of the last pixel row of a superblock row. Intra
    /// prediction of the next row must read it, because the row filter may
    /// already have rewritten the frame's samples.
    pub shadow: [Vec<u16>; 3],
    pub shadow_valid: bool,
}

/// One superblock row of a frame, used to hand reconstruction to the loop
/// filter thread without sharing the destination frame.
pub(crate) struct RowBuf {
    pub y: Vec<u16>,
    pub u: Vec<u16>,
    pub v: Vec<u16>,
    pub mi: Vec<Mi>,
    pub segmap: Vec<u8>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
    pub stride: usize,
    pub uv_stride: usize,
    pub mi_cols: usize,
}

impl RowBuf {
    pub(crate) fn new(frame: &Frame) -> Self {
        Self {
            y: vec![0; 64 * frame.stride],
            u: vec![0; 64 * frame.uv_stride],
            v: vec![0; 64 * frame.uv_stride],
            mi: vec![
                Mi {
                    skip: 0,
                    tx: 0,
                    size: 0,
                    mode: 0,
                    seg: 0,
                    refs: [-1, -1],
                };
                8 * frame.mi_cols
            ],
            segmap: vec![0; 8 * frame.mi_cols],
            mv: vec![[Mv::default(); 2]; 8 * frame.mi_cols],
            sub_mv: vec![[[Mv::default(); 4]; 2]; 8 * frame.mi_cols],
            sub_mode: vec![[0; 4]; 8 * frame.mi_cols],
            stride: frame.stride,
            uv_stride: frame.uv_stride,
            mi_cols: frame.mi_cols,
        }
    }

    pub(crate) fn copy_from(&mut self, src: &Frame, sb_row: usize) {
        let y0 = sb_row * 64;
        let y1 = (y0 + 64).min(src.mi_rows * 8);
        self.y[..(y1 - y0) * self.stride]
            .copy_from_slice(&src.y[y0 * self.stride..y1 * self.stride]);
        let cy0 = y0 >> src.ss_y;
        let cy1 = y1 >> src.ss_y;
        self.u[..(cy1 - cy0) * self.uv_stride]
            .copy_from_slice(&src.u[cy0 * self.uv_stride..cy1 * self.uv_stride]);
        self.v[..(cy1 - cy0) * self.uv_stride]
            .copy_from_slice(&src.v[cy0 * self.uv_stride..cy1 * self.uv_stride]);
        let m0 = sb_row * 8;
        let m1 = (m0 + 8).min(src.mi_rows);
        self.mi[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.mi[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.segmap[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.segmap[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.mv[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.mv[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.sub_mv[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.sub_mv[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.sub_mode[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.sub_mode[m0 * self.mi_cols..m1 * self.mi_cols]);
    }
}

impl Stripe {
    pub(crate) fn new(w: usize, uw: usize, miw: usize) -> Self {
        Self {
            y: vec![0; 64 * w],
            u: vec![0; 64 * uw],
            v: vec![0; 64 * uw],
            mi: vec![
                Mi {
                    skip: 0,
                    tx: 0,
                    size: 0,
                    mode: 0,
                    seg: 0,
                    refs: [-1, -1],
                };
                8 * miw
            ],
            segmap: vec![0; 8 * miw],
            mv: vec![[Mv::default(); 2]; 8 * miw],
            sub_mv: vec![[[Mv::default(); 4]; 2]; 8 * miw],
            sub_mode: vec![[0; 4]; 8 * miw],
            row: 0,
            col0: 0,
            col1: 0,
            w,
            uw,
        }
    }
}

/// One superblock row of one tile-column worker's stripe.
pub(crate) struct Stripe {
    pub y: Vec<u16>,
    pub u: Vec<u16>,
    pub v: Vec<u16>,
    pub mi: Vec<Mi>,
    pub segmap: Vec<u8>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
    pub row: usize,
    pub col0: usize,
    pub col1: usize,
    pub w: usize,
    pub uw: usize,
}

impl Frame {
    /// Bound each pooled working picture, including prediction metadata and
    /// pre-filter shadow rows. Decode validates this before parsing payloads.
    pub(crate) fn supported_allocation(width: usize, height: usize, ss_x: u8, ss_y: u8) -> bool {
        if width == 0 || height == 0 || width > 65536 || height > 65536 || ss_x > 1 || ss_y > 1 {
            return false;
        }
        // Wide, short scaling vectors are valid. Calculate in u64 before
        // allocating so 32-bit hosts reject oversized pictures without wrapping.
        let cols = (width as u64).div_ceil(8);
        let rows = (height as u64).div_ceil(8);
        let stride = (cols * 8).div_ceil(64) * 64;
        let uv_stride = ((cols * 8) >> ss_x).div_ceil(32) * 32;
        let samples = stride * rows * 8 + 2 * uv_stride * ((rows * 8) >> ss_y);
        let metadata = cols
            * rows
            * (size_of::<Mi>()
                + size_of::<[Mv; 2]>()
                + size_of::<[[Mv; 4]; 2]>()
                + size_of::<[u8; 4]>()
                + size_of::<u8>()) as u64;
        let bytes = (samples + stride + 2 * uv_stride) * size_of::<u16>() as u64 + metadata;
        bytes <= 64 * 1024 * 1024
    }

    pub(crate) fn new(width: usize, height: usize, depth: u8, ss_x: u8, ss_y: u8) -> Self {
        let mi_cols = width.div_ceil(8);
        let mi_rows = height.div_ceil(8);
        let sb_cols = width.div_ceil(64);
        let cw = (width + usize::from(ss_x)) >> ss_x;
        let ch = (height + usize::from(ss_y)) >> ss_y;
        // A block may overhang the visible frame by up to one whole block
        // (64 pixels luma, 32 chroma). Pad the row stride so those writes
        // land in the padding instead of wrapping into the next row.
        let stride = (mi_cols * 8).div_ceil(64) * 64;
        let uv_stride = ((mi_cols * 8) >> ss_x).div_ceil(32) * 32;
        let uv_rows = (mi_rows * 8) >> ss_y;
        let max = (1i32 << depth) - 1;
        Self {
            width,
            height,
            depth,
            quantizer: None,
            ss_x,
            ss_y,
            max,
            mi_cols,
            mi_rows,
            sb_cols,
            stride,
            uv_stride,
            cw,
            ch,
            y: vec![0; stride * mi_rows * 8],
            u: vec![0; uv_stride * uv_rows],
            v: vec![0; uv_stride * uv_rows],
            segmap: vec![0; mi_cols * mi_rows],
            mi: Arc::new(vec![
                Mi {
                    skip: 0,
                    tx: 0,
                    size: 0,
                    mode: 0,
                    seg: 0,
                    refs: [-1, -1],
                };
                mi_cols * mi_rows
            ]),
            mv: vec![[Mv::default(); 2]; mi_cols * mi_rows],
            sub_mv: vec![[[Mv::default(); 4]; 2]; mi_cols * mi_rows],
            sub_mode: vec![[0; 4]; mi_cols * mi_rows],
            shadow: [vec![0; stride], vec![0; uv_stride], vec![0; uv_stride]],
            shadow_valid: false,
        }
    }

    /// Saves the last sample row of superblock row `sb_row` before it is
    /// loop-filtered.
    pub(crate) fn save_shadow_row(&mut self, sb_row: usize) {
        let y = sb_row * 64 + 63;
        if y >= self.mi_rows * 8 {
            return;
        }
        self.shadow[0].copy_from_slice(&self.y[y * self.stride..(y + 1) * self.stride]);
        let (cy, cu) = (y >> self.ss_y, self.cw);
        let cs = self.uv_stride;
        self.shadow[1].copy_from_slice(&self.u[cy * cs..cy * cs + cs]);
        self.shadow[2].copy_from_slice(&self.v[cy * cs..cy * cs + cs]);
        let _ = cu;
        self.shadow_valid = true;
    }

    #[inline]
    pub(crate) fn shadow(&self, plane: usize) -> &[u16] {
        &self.shadow[plane]
    }

    /// Whether a recycled frame can stand in for a new one of this size.
    /// Reuse skips the zero fill: every sample and bookkeeping entry the
    /// decoder reads is written by the reconstruction of the new picture.
    pub(crate) fn matches(
        &self,
        width: usize,
        height: usize,
        depth: u8,
        ss_x: u8,
        ss_y: u8,
    ) -> bool {
        self.width == width
            && self.height == height
            && self.depth == depth
            && self.ss_x == ss_x
            && self.ss_y == ss_y
    }

    #[inline]
    pub(crate) fn plane(&self, plane: usize) -> &[u16] {
        match plane {
            0 => &self.y,
            1 => &self.u,
            _ => &self.v,
        }
    }

    #[inline]
    pub(crate) fn plane_mut(&mut self, plane: usize) -> &mut [u16] {
        match plane {
            0 => &mut self.y,
            1 => &mut self.u,
            _ => &mut self.v,
        }
    }

    #[inline]
    pub(crate) fn pstride(&self, plane: usize) -> usize {
        if plane == 0 {
            self.stride
        } else {
            self.uv_stride
        }
    }

    /// Visible plane width in samples.
    #[inline]
    pub(crate) fn pw(&self, plane: usize) -> usize {
        if plane == 0 { self.width } else { self.cw }
    }

    /// Visible plane height in samples.
    #[inline]
    pub(crate) fn ph(&self, plane: usize) -> usize {
        if plane == 0 { self.height } else { self.ch }
    }

    pub(crate) fn format(&self) -> PixelFormat {
        match (self.depth, self.ss_x, self.ss_y) {
            (8, 1, 0) => PixelFormat::Yuv422p,
            (8, 0, 1) => PixelFormat::Yuv440p,
            (8, 0, 0) => PixelFormat::Yuv444p,
            (10, 1, 1) => PixelFormat::Yuv420p10,
            (10, 1, 0) => PixelFormat::Yuv422p10,
            (10, 0, 1) => PixelFormat::Yuv440p10,
            (10, 0, 0) => PixelFormat::Yuv444p10,
            (12, 1, 1) => PixelFormat::Yuv420p12,
            (12, 1, 0) => PixelFormat::Yuv422p12,
            (12, 0, 1) => PixelFormat::Yuv440p12,
            (12, 0, 0) => PixelFormat::Yuv444p12,
            _ => PixelFormat::Yuv420p,
        }
    }

    pub(crate) fn to_video(&self, pts: i64, color: ColorInfo) -> VideoFrame {
        let mut planes = Vec::with_capacity(3);
        let bytes = if self.depth > 8 { 2 } else { 1 };
        for plane in 0..3 {
            let (pw, ph) = (self.pw(plane), self.ph(plane));
            let src = self.plane(plane);
            let stride = self.pstride(plane);
            let mut data = vec![0u8; pw * ph * bytes];
            for row in 0..ph {
                let line = &src[row * stride..row * stride + pw];
                let out = &mut data[row * pw * bytes..(row + 1) * pw * bytes];
                if bytes == 1 {
                    for (d, &s) in out.iter_mut().zip(line) {
                        *d = s as u8;
                    }
                } else {
                    for (d, &s) in out.as_chunks_mut::<2>().0.iter_mut().zip(line) {
                        *d = s.to_le_bytes();
                    }
                }
            }
            planes.push(Plane {
                stride: pw * bytes,
                data,
            });
        }
        VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: self.width as u32,
            height: self.height as u32,
            format: self.format(),
            color,
            planes,
        })
        .with_metadata({
            let mut m = rpv_core::VideoMetadata::decoded(color, self.depth);
            m.quantizer = self.quantizer;
            m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
            m.decoded.presence.matrix = color.matrix != 2;
            m.decoded.presence.primaries = color.primaries != 2;
            m.decoded.presence.transfer = color.transfer != 2;
            m.decoded.presence.range = color.full_range;
            m
        })
    }

    /// Copies the reconstructed rows and filter bookkeeping of `src` for one
    /// superblock row into this frame. The destination frame is only touched
    /// by the loop-filter thread.
    pub(crate) fn copy_row_from(&mut self, src: &RowBuf, sb_row: usize) {
        let y0 = sb_row * 64;
        let y1 = (y0 + 64).min(self.mi_rows * 8);
        self.y[y0 * self.stride..y1 * self.stride]
            .copy_from_slice(&src.y[..(y1 - y0) * self.stride]);
        let cy0 = y0 >> self.ss_y;
        let cy1 = y1 >> self.ss_y;
        self.u[cy0 * self.uv_stride..cy1 * self.uv_stride]
            .copy_from_slice(&src.u[..(cy1 - cy0) * self.uv_stride]);
        self.v[cy0 * self.uv_stride..cy1 * self.uv_stride]
            .copy_from_slice(&src.v[..(cy1 - cy0) * self.uv_stride]);
        let m0 = sb_row * 8;
        let m1 = (m0 + 8).min(self.mi_rows);
        Arc::make_mut(&mut self.mi)[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.mi[..(m1 - m0) * self.mi_cols]);
        self.segmap[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.segmap[..(m1 - m0) * self.mi_cols]);
        self.mv[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.mv[..(m1 - m0) * self.mi_cols]);
        self.sub_mv[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.sub_mv[..(m1 - m0) * self.mi_cols]);
        self.sub_mode[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.sub_mode[..(m1 - m0) * self.mi_cols]);
    }

    /// Merges one worker's column stripe of a decoded row into the scratch
    /// frame.
    pub(crate) fn merge_stripe(&mut self, s: &Stripe) {
        let x0 = s.col0 * 8;
        let x1 = (s.col1 * 8).min(self.mi_cols * 8);
        let y0 = s.row * 64;
        let y1 = (y0 + 64).min(self.mi_rows * 8);
        let w = s.w;
        for row in 0..(y1 - y0) {
            let at = (y0 + row) * self.stride + x0;
            self.y[at..at + w].copy_from_slice(&s.y[row * w..row * w + w]);
        }
        let (ux0, ux1) = (x0 >> self.ss_x, x1 >> self.ss_x);
        let uw = s.uw;
        let cy0 = y0 >> self.ss_y;
        let cy1 = y1 >> self.ss_y;
        for row in 0..(cy1 - cy0) {
            let at = (cy0 + row) * self.uv_stride + ux0;
            self.u[at..at + uw].copy_from_slice(&s.u[row * uw..row * uw + uw]);
            self.v[at..at + uw].copy_from_slice(&s.v[row * uw..row * uw + uw]);
        }
        let _ = ux1;
        let m0 = s.row * 8;
        let m1 = (m0 + 8).min(self.mi_rows);
        let miw = s.col1 - s.col0;
        let mi_dst = Arc::make_mut(&mut self.mi);
        for row in 0..(m1 - m0) {
            let at = (m0 + row) * self.mi_cols + s.col0;
            mi_dst[at..at + miw].copy_from_slice(&s.mi[row * miw..row * miw + miw]);
            self.segmap[at..at + miw].copy_from_slice(&s.segmap[row * miw..row * miw + miw]);
            self.mv[at..at + miw].copy_from_slice(&s.mv[row * miw..row * miw + miw]);
            self.sub_mv[at..at + miw].copy_from_slice(&s.sub_mv[row * miw..row * miw + miw]);
            self.sub_mode[at..at + miw].copy_from_slice(&s.sub_mode[row * miw..row * miw + miw]);
        }
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::Frame;

    #[test]
    fn working_budget_keeps_4k_all_chroma_formats_and_bounds_large_pictures() {
        for sx in 0..=1 {
            for sy in 0..=1 {
                assert!(Frame::supported_allocation(3840, 2160, sx, sy));
            }
        }
        assert!(!Frame::supported_allocation(8192, 8192, 1, 1));
        assert!(Frame::supported_allocation(20400, 120, 1, 1));
        assert!(!Frame::supported_allocation(65537, 1, 1, 1));
        assert!(!Frame::supported_allocation(1, usize::MAX, 1, 1));
        assert!(!Frame::supported_allocation(64, 64, 2, 1));
        assert!(!Frame::supported_allocation(0, 64, 1, 1));
    }
}
