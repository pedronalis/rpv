//! Tight planar uploads preserve native sample widths and ignore row padding.
use rpv_core::{Error, PixelFormat, Result, VideoFrame};
pub struct Upload {
    pub bytes: Vec<u8>,
    pub offsets: [u64; 3],
    pub widths: [u32; 3],
    pub heights: [u32; 3],
    pub depth: u32,
    pub payload: u64,
}
impl Upload {
    pub fn new(frame: &VideoFrame) -> Result<Self> {
        let (sx, sy, depth) = match frame.format {
            PixelFormat::Yuv420p => (2, 2, 8),
            PixelFormat::Yuv420p10 => (2, 2, 10),
            PixelFormat::Yuv422p => (2, 1, 8),
            PixelFormat::Yuv422p10 => (2, 1, 10),
            PixelFormat::Yuv444p => (1, 1, 8),
            PixelFormat::Yuv444p10 => (1, 1, 10),
            PixelFormat::Yuv420p12 => (2, 2, 12),
            PixelFormat::Yuv422p12 => (2, 1, 12),
            PixelFormat::Yuv444p12 => (1, 1, 12),
            _ => return Err(Error::Unsupported("packed software frame".into())),
        };
        if frame.width == 0
            || frame.height == 0
            || frame.width > 16384
            || frame.height > 16384
            || frame.planes.len() != 3
        {
            return Err(Error::Invalid("invalid planar frame geometry".into()));
        }
        let widths = [
            frame.width,
            frame.width.div_ceil(sx),
            frame.width.div_ceil(sx),
        ];
        let heights = [
            frame.height,
            frame.height.div_ceil(sy),
            frame.height.div_ceil(sy),
        ];
        let mut result = Self {
            bytes: Vec::new(),
            offsets: [0; 3],
            widths,
            heights,
            depth,
            payload: 0,
        };
        for (i, plane) in frame.planes.iter().enumerate() {
            let row = widths[i] as usize * if depth == 8 { 1 } else { 2 };
            let height = heights[i] as usize;
            let end = plane
                .stride
                .checked_mul(height - 1)
                .and_then(|n| n.checked_add(row));
            if plane.stride < row || end.is_none_or(|n| n > plane.data.len()) {
                return Err(Error::Invalid(
                    "truncated planar frame or invalid stride".into(),
                ));
            }
            result
                .bytes
                .resize(result.bytes.len().next_multiple_of(4), 0);
            result.offsets[i] = result.bytes.len() as u64;
            for y in 0..height {
                result
                    .bytes
                    .extend_from_slice(&plane.data[y * plane.stride..y * plane.stride + row]);
            }
            result.payload += (row * height) as u64;
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{ColorInfo, Plane};
    fn frame() -> VideoFrame {
        VideoFrame::new(rpv_core::VideoFrameParts {
            pts: 0,
            width: 3,
            height: 3,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane {
                    stride: 5,
                    data: vec![1, 2, 3, 99, 99, 4, 5, 6, 99, 99, 7, 8, 9],
                },
                Plane {
                    stride: 3,
                    data: vec![10, 11, 99, 12, 13],
                },
                Plane {
                    stride: 3,
                    data: vec![14, 15, 99, 16, 17],
                },
            ],
        })
    }
    #[test]
    fn odd_chroma_sizes_and_padded_rows_upload_only_native_samples() {
        let u = Upload::new(&frame()).unwrap();
        assert_eq!(
            u.bytes,
            vec![
                1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0, 10, 11, 12, 13, 14, 15, 16, 17
            ]
        );
        assert_eq!(u.offsets, [0, 12, 16]);
        assert_eq!(u.widths, [3, 2, 2]);
        assert_eq!(u.heights, [3, 2, 2]);
        assert_eq!(u.payload, 17);
    }
    #[test]
    fn truncated_plane_and_short_stride_are_rejected_before_gpu_upload() {
        let mut f = frame();
        f.planes[0].data.pop();
        assert!(Upload::new(&f).is_err());
        f = frame();
        f.planes[1].stride = 1;
        assert!(Upload::new(&f).is_err());
    }
    #[test]
    fn ten_bit_samples_keep_two_bytes_without_expansion_or_shift() {
        let mut f = frame();
        f.width = 2;
        f.height = 2;
        f.format = PixelFormat::Yuv420p10;
        f.planes = vec![
            Plane {
                stride: 4,
                data: vec![0, 0, 255, 3, 0, 2, 1, 0],
            },
            Plane {
                stride: 2,
                data: vec![0, 2],
            },
            Plane {
                stride: 2,
                data: vec![255, 3],
            },
        ];
        let u = Upload::new(&f).unwrap();
        assert_eq!(u.bytes, vec![0, 0, 255, 3, 0, 2, 1, 0, 0, 2, 0, 0, 255, 3]);
        assert_eq!(u.offsets, [0, 8, 12]);
        assert_eq!(u.payload, 12);
        assert_eq!(u.depth, 10);
    }
    #[test]
    fn twelve_bit_planar_layouts_upload_two_byte_samples() {
        for (format, chroma) in [
            (PixelFormat::Yuv420p12, [1, 1]),
            (PixelFormat::Yuv422p12, [1, 2]),
            (PixelFormat::Yuv444p12, [2, 2]),
        ] {
            let mut f = frame();
            f.width = 2;
            f.height = 2;
            f.format = format;
            let plane = |w: usize, h: usize| Plane {
                stride: w * 2,
                data: (0..w * h * 2).map(|i| (i % 256) as u8).collect(),
            };
            f.planes = vec![
                plane(2, 2),
                plane(chroma[0], chroma[1]),
                plane(chroma[0], chroma[1]),
            ];
            let u = Upload::new(&f).unwrap();
            assert_eq!(u.depth, 12, "{format:?}");
            assert_eq!(u.widths, [2, chroma[0] as u32, chroma[0] as u32]);
            assert_eq!(u.heights, [2, chroma[1] as u32, chroma[1] as u32]);
            assert_eq!(u.payload, (8 + 4 * chroma[0] * chroma[1]) as u64);
        }
    }
}
