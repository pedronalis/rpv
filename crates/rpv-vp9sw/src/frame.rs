//! Decoded picture storage and VP9 per-mode-info bookkeeping.
use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame};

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
    pub mi: Vec<Mi>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
}

impl Frame {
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
            mi: vec![
                Mi {
                    skip: 0,
                    tx: 0,
                    size: 0,
                    mode: 0,
                    seg: 0,
                    refs: [-1, -1],
                };
                mi_cols * mi_rows
            ],
            mv: vec![[Mv::default(); 2]; mi_cols * mi_rows],
            sub_mv: vec![[[Mv::default(); 4]; 2]; mi_cols * mi_rows],
            sub_mode: vec![[0; 4]; mi_cols * mi_rows],
        }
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

    /// Copies the samples and per-mode-info bookkeeping of a decoded tile
    /// column range (`[col0, col1)` in 8x8 mode-info units) from `src`.
    /// Tiles are independent, so workers decode into private frames and the
    /// main thread stitches their column stripes together.
    pub(crate) fn merge_columns(&mut self, src: &Frame, col0: usize, col1: usize) {
        debug_assert_eq!((self.mi_cols, self.mi_rows), (src.mi_cols, src.mi_rows));
        let x0 = col0 * 8;
        let x1 = (col1 * 8).min(self.mi_cols * 8);
        if x0 < x1 {
            for row in 0..self.mi_rows * 8 {
                let at = row * self.stride;
                self.y[at + x0..at + x1].copy_from_slice(&src.y[at + x0..at + x1]);
            }
            let (u0, u1) = (x0 >> self.ss_x, x1 >> self.ss_x);
            let uv_rows = (self.mi_rows * 8) >> self.ss_y;
            for row in 0..uv_rows {
                let at = row * self.uv_stride;
                self.u[at + u0..at + u1].copy_from_slice(&src.u[at + u0..at + u1]);
                self.v[at + u0..at + u1].copy_from_slice(&src.v[at + u0..at + u1]);
            }
        }
        for row in 0..self.mi_rows {
            let at = row * self.mi_cols;
            self.mi[at + col0..at + col1].copy_from_slice(&src.mi[at + col0..at + col1]);
            self.segmap[at + col0..at + col1].copy_from_slice(&src.segmap[at + col0..at + col1]);
            self.mv[at + col0..at + col1].copy_from_slice(&src.mv[at + col0..at + col1]);
            self.sub_mv[at + col0..at + col1]
                .copy_from_slice(&src.sub_mv[at + col0..at + col1]);
            self.sub_mode[at + col0..at + col1]
                .copy_from_slice(&src.sub_mode[at + col0..at + col1]);
        }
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
        VideoFrame {
            pts,
            width: self.width as u32,
            height: self.height as u32,
            format: self.format(),
            color,
            planes,
        }
    }
}
