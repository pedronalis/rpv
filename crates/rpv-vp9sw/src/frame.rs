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
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub sb_cols: usize,
    pub stride: usize,
    pub uv_stride: usize,
    pub cw: usize,
    pub ch: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub segmap: Vec<u8>,
    pub mi: Vec<Mi>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
}

impl Frame {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let mi_cols = width.div_ceil(8);
        let mi_rows = height.div_ceil(8);
        let sb_cols = width.div_ceil(64);
        let cw = mi_cols * 4;
        let ch = mi_rows * 4;
        // A block may overhang the visible frame by up to one whole block
        // (64 pixels luma, 32 chroma). Pad the row stride so those writes
        // land in the padding instead of wrapping into the next row.
        let stride = (mi_cols * 8).div_ceil(64) * 64;
        let uv_stride = cw.div_ceil(32) * 32;
        Self {
            width,
            height,
            mi_cols,
            mi_rows,
            sb_cols,
            stride,
            uv_stride,
            cw,
            ch,
            y: vec![0; stride * mi_rows * 8],
            u: vec![0; uv_stride * ch],
            v: vec![0; uv_stride * ch],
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
    pub(crate) fn plane(&self, plane: usize) -> &[u8] {
        match plane {
            0 => &self.y,
            1 => &self.u,
            _ => &self.v,
        }
    }

    #[inline]
    pub(crate) fn plane_mut(&mut self, plane: usize) -> &mut [u8] {
        match plane {
            0 => &mut self.y,
            1 => &mut self.u,
            _ => &mut self.v,
        }
    }

    #[inline]
    pub(crate) fn pstride(&self, plane: usize) -> usize {
        if plane == 0 { self.stride } else { self.uv_stride }
    }

    pub(crate) fn to_video(&self, pts: i64, color: ColorInfo) -> VideoFrame {
        let (w, h) = (self.width, self.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut planes = Vec::with_capacity(3);
        for plane in 0..3 {
            let (pw, ph) = if plane == 0 { (w, h) } else { (cw, ch) };
            let src = self.plane(plane);
            let stride = self.pstride(plane);
            let mut data = vec![0u8; pw * ph];
            for row in 0..ph {
                data[row * pw..row * pw + pw].copy_from_slice(&src[row * stride..row * stride + pw]);
            }
            planes.push(Plane { stride: pw, data });
        }
        VideoFrame {
            pts,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p,
            color,
            planes,
        }
    }
}
