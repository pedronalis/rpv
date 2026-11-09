//! Decoded picture storage with replicated borders used by motion compensation.
use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame};

pub(crate) const BORDER: usize = 40;

pub(crate) struct Frame {
    pub width: usize,
    pub height: usize,
    pub border: usize,
    pub stride: usize,
    pub uv_stride: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Frame {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let border = BORDER;
        let stride = width + 2 * border;
        let uv_stride = width.div_ceil(2) + 2 * border;
        let y = vec![0u8; stride * (height + 2 * border)];
        let u = vec![0u8; uv_stride * (height.div_ceil(2) + 2 * border)];
        let v = vec![0u8; uv_stride * (height.div_ceil(2) + 2 * border)];
        Self {
            width,
            height,
            border,
            stride,
            uv_stride,
            y,
            u,
            v,
        }
    }

    #[inline]
    pub(crate) fn offset(&self, x: usize, y: usize) -> usize {
        (y + self.border) * self.stride + x + self.border
    }

    #[inline]
    pub(crate) fn offset_uv(&self, x: usize, y: usize) -> usize {
        (y + self.border) * self.uv_stride + x + self.border
    }

    pub(crate) fn plane(&self, plane: usize) -> (&[u8], usize) {
        match plane {
            0 => (&self.y, self.stride),
            1 => (&self.u, self.uv_stride),
            _ => (&self.v, self.uv_stride),
        }
    }

    pub(crate) fn plane_mut(&mut self, plane: usize) -> (&mut [u8], usize) {
        match plane {
            0 => (&mut self.y, self.stride),
            1 => (&mut self.u, self.uv_stride),
            _ => (&mut self.v, self.uv_stride),
        }
    }

    /// Replicates frame edges into the border so that a clamped motion vector
    /// reads exactly the samples the VP8 edge emulation defines.
    pub(crate) fn extend_borders(&mut self) {
        let b = self.border;
        let w = self.width;
        let h = self.height;
        for (data, stride, pw, ph) in [
            (&mut self.y, self.stride, w, h),
            (&mut self.u, self.uv_stride, w.div_ceil(2), h.div_ceil(2)),
            (&mut self.v, self.uv_stride, w.div_ceil(2), h.div_ceil(2)),
        ] {
            for row in 0..ph {
                let base = (row + b) * stride + b;
                let first = data[base];
                let last = data[base + pw - 1];
                for x in 0..b {
                    data[base - 1 - x] = first;
                    data[base + pw + x] = last;
                }
            }
            for y in 0..b {
                let src = b * stride;
                let dst = y * stride;
                let row = data[src..src + stride].to_vec();
                data[dst..dst + stride].copy_from_slice(&row);
                let src = (ph - 1 + b) * stride;
                let dst = (ph + b + y) * stride;
                let row = data[src..src + stride].to_vec();
                data[dst..dst + stride].copy_from_slice(&row);
            }
        }
    }

    pub(crate) fn to_video(&self, pts: i64, visible_w: u32, visible_h: u32) -> VideoFrame {
        let w = visible_w as usize;
        let h = visible_h as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let mut planes = Vec::with_capacity(3);
        for (plane, pw, ph, stride, off) in [
            (0usize, w, h, self.stride, self.offset(0, 0)),
            (1, cw, ch, self.uv_stride, self.offset_uv(0, 0)),
            (2, cw, ch, self.uv_stride, self.offset_uv(0, 0)),
        ] {
            let src = if plane == 0 {
                &self.y
            } else if plane == 1 {
                &self.u
            } else {
                &self.v
            };
            let mut data = vec![0u8; pw * ph];
            for row in 0..ph {
                let at = off + row * stride;
                data[row * pw..row * pw + pw].copy_from_slice(&src[at..at + pw]);
            }
            planes.push(Plane { stride: pw, data });
        }
        VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: visible_w,
            height: visible_h,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes,
        })
    }
}
