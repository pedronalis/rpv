//! Tight planar uploads preserve native sample widths and ignore row padding.
use rpv_core::{Error, PixelFormat, Result, VideoFrame};
pub struct Upload {
    pub bytes: Vec<u8>,
    pub offsets: [u64; 3],
    pub widths: [u32; 3],
    pub heights: [u32; 3],
    pub depth: u32,
    pub top: bool,
    pub gbr: bool,
    pub payload: u64,
}
impl Upload {
    pub fn new(frame: &VideoFrame) -> Result<Self> {
        let (sx, sy, depth, packed, top, gbr) = match frame.format {
            PixelFormat::Yuv420p => (2, 2, 8, false, false, false),
            PixelFormat::Yuv420p10 => (2, 2, 10, false, false, false),
            PixelFormat::Yuv422p => (2, 1, 8, false, false, false),
            PixelFormat::Yuv422p10 => (2, 1, 10, false, false, false),
            PixelFormat::Yuv440p => (1, 2, 8, false, false, false),
            PixelFormat::Yuv440p10 => (1, 2, 10, false, false, false),
            PixelFormat::Yuv444p => (1, 1, 8, false, false, false),
            PixelFormat::Yuv444p10 => (1, 1, 10, false, false, false),
            PixelFormat::Yuv420p12 => (2, 2, 12, false, false, false),
            PixelFormat::Yuv422p12 => (2, 1, 12, false, false, false),
            PixelFormat::Yuv440p12 => (1, 2, 12, false, false, false),
            PixelFormat::Yuv444p12 => (1, 1, 12, false, false, false),
            PixelFormat::Nv12 => (2, 2, 8, true, false, false),
            PixelFormat::P010 => (2, 2, 10, true, true, false),
            PixelFormat::Gbrp10 => (1, 1, 10, false, false, true),
            PixelFormat::Gbrp12 => (1, 1, 12, false, false, true),
        };
        let expected_planes = if packed { 2 } else { 3 };
        if frame.width == 0
            || frame.height == 0
            || frame.width > 16384
            || frame.height > 16384
            || frame.planes.len() != expected_planes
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
            top,
            gbr,
            payload: 0,
        };
        let comp = if depth == 8 { 1 } else { 2 };
        if packed {
            let y_plane = &frame.planes[0];
            let y_row = widths[0] as usize * comp;
            let y_h = heights[0] as usize;
            let y_end = y_plane
                .stride
                .checked_mul(y_h - 1)
                .and_then(|n| n.checked_add(y_row));
            if y_plane.stride < y_row || y_end.is_none_or(|n| n > y_plane.data.len()) {
                return Err(Error::Invalid(
                    "truncated planar frame or invalid stride".into(),
                ));
            }
            let uv_plane = &frame.planes[1];
            let uv_row = widths[1] as usize * comp * 2;
            let uv_h = heights[1] as usize;
            let uv_end = uv_plane
                .stride
                .checked_mul(uv_h - 1)
                .and_then(|n| n.checked_add(uv_row));
            if uv_plane.stride < uv_row || uv_end.is_none_or(|n| n > uv_plane.data.len()) {
                return Err(Error::Invalid(
                    "truncated planar frame or invalid stride".into(),
                ));
            }
            result.offsets[0] = 0;
            for y in 0..y_h {
                result
                    .bytes
                    .extend_from_slice(&y_plane.data[y * y_plane.stride..y * y_plane.stride + y_row]);
            }
            result.payload += (y_row * y_h) as u64;
            // Split interleaved UV into separate U and V uploads so the compat shader reads
            // identical single-channel planes for both planar and semi-planar software frames.
            for ch in 0..2 {
                result
                    .bytes
                    .resize(result.bytes.len().next_multiple_of(4), 0);
                result.offsets[1 + ch] = result.bytes.len() as u64;
                for y in 0..uv_h {
                    let row = &uv_plane.data[y * uv_plane.stride..y * uv_plane.stride + uv_row];
                    for x in 0..widths[1] as usize {
                        let at = (x * 2 + ch) * comp;
                        result.bytes.extend_from_slice(&row[at..at + comp]);
                    }
                }
                result.payload += (widths[1] as usize * comp * uv_h) as u64;
            }
            return Ok(result);
        }
        // Planar GBR stores planes as (G, B, R); reorder to (R, G, B) so matrix 0 reads directly.
        let order = if gbr { [2, 0, 1] } else { [0, 1, 2] };
        for (i, src_idx) in order.into_iter().enumerate() {
            let plane = &frame.planes[src_idx];
            let row = widths[i] as usize * comp;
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
    #[test]
    fn nv12_p010_and_gbrp_upload_cleanly_for_compat_renderer() {
        // NV12 deinterleaves UV into separate U/V planes.
        let mut nv12 = frame();
        nv12.width = 4;
        nv12.height = 2;
        nv12.format = PixelFormat::Nv12;
        nv12.planes = vec![
            Plane { stride: 4, data: vec![1, 2, 3, 4, 5, 6, 7, 8] },
            Plane { stride: 4, data: vec![10, 20, 30, 40] },
        ];
        let u = Upload::new(&nv12).unwrap();
        assert_eq!(u.depth, 8);
        assert!(!u.top && !u.gbr);
        assert_eq!(u.widths, [4, 2, 2]);
        assert_eq!(u.heights, [2, 1, 1]);
        assert_eq!(&u.bytes[u.offsets[1] as usize..u.offsets[1] as usize + 2], &[10, 30]);
        assert_eq!(&u.bytes[u.offsets[2] as usize..u.offsets[2] as usize + 2], &[20, 40]);

        // P010 sets top=true and deinterleaves 16-bit UV samples.
        let mut p010 = frame();
        p010.width = 2;
        p010.height = 2;
        p010.format = PixelFormat::P010;
        p010.planes = vec![
            Plane { stride: 4, data: vec![0, 1, 0, 2, 0, 3, 0, 4] },
            Plane { stride: 4, data: vec![0, 10, 0, 20] },
        ];
        let u = Upload::new(&p010).unwrap();
        assert_eq!(u.depth, 10);
        assert!(u.top && !u.gbr);
        assert_eq!(&u.bytes[u.offsets[1] as usize..u.offsets[1] as usize + 2], &[0, 10]);
        assert_eq!(&u.bytes[u.offsets[2] as usize..u.offsets[2] as usize + 2], &[0, 20]);

        // Gbrp10 reorders (G, B, R) planes to (R, G, B) and flags gbr=true.
        let mut gbr = frame();
        gbr.width = 2;
        gbr.height = 1;
        gbr.format = PixelFormat::Gbrp10;
        gbr.planes = vec![
            Plane { stride: 4, data: vec![1, 0, 2, 0] }, // G
            Plane { stride: 4, data: vec![3, 0, 4, 0] }, // B
            Plane { stride: 4, data: vec![5, 0, 6, 0] }, // R
        ];
        let u = Upload::new(&gbr).unwrap();
        assert_eq!(u.depth, 10);
        assert!(u.gbr && !u.top);
        assert_eq!(&u.bytes[u.offsets[0] as usize..u.offsets[0] as usize + 4], &[5, 0, 6, 0]);
        assert_eq!(&u.bytes[u.offsets[1] as usize..u.offsets[1] as usize + 4], &[1, 0, 2, 0]);
        assert_eq!(&u.bytes[u.offsets[2] as usize..u.offsets[2] as usize + 4], &[3, 0, 4, 0]);
    }
}
