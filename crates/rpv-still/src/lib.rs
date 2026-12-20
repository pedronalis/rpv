//! Still pictures for cover art: JPEG and PNG decoded natively, in safe Rust.
//!
//! [`decode`] returns an [`Image`] upright (EXIF orientation applied). JPEG YCbCr and grey
//! stay in their full-range BT.601 YCbCr form; every other picture is RGBA. [`picture`] turns
//! a picture into the full-range BT.601 4:4:4 frame a player shows, as the FFmpeg bridge did.
pub mod exif;
pub mod inflate;
pub mod jpeg;
pub mod png;

use rpv_core::{
    ColorInfo, Error, PixelFormat, Plane, Result, VideoFrame, VideoFrameParts, VideoMetadata,
};

/// Bounds on what a picture may make the decoder allocate.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Longest side accepted.
    pub max_side: u32,
    /// Most pixels accepted (width x height).
    pub max_pixels: u64,
}
impl Default for Limits {
    /// 16384 on a side and 64 megapixels: far above any cover, small enough that a forged
    /// header cannot claim more than a few hundred megabytes.
    fn default() -> Self {
        Self {
            max_side: 16384,
            max_pixels: 64 << 20,
        }
    }
}
impl Limits {
    pub fn check(&self, width: u64, height: u64) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::Invalid("empty picture".into()));
        }
        if width.max(height) > u64::from(self.max_side) || width * height > self.max_pixels {
            return Err(Error::Unsupported(format!(
                "picture of {width}x{height} exceeds the decoder limits"
            )));
        }
        Ok(())
    }
}

pub enum Pixels {
    /// Full-resolution Y, Cb, Cr planes, full-range BT.601 (JFIF).
    Ycbcr([Vec<u8>; 3]),
    /// Interleaved R, G, B, A (straight alpha).
    Rgba(Vec<u8>),
}

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
}

/// Full-range BT.601 RGB to YCbCr, rounded.
pub fn rgb_to_ycbcr(r: u8, g: u8, b: u8) -> [u8; 3] {
    let (r, g, b) = (i32::from(r), i32::from(g), i32::from(b));
    let y = (19595 * r + 38470 * g + 7471 * b + 32768) >> 16;
    let cb = (-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 32768) >> 16;
    let cr = (32768 * r - 27439 * g - 5329 * b + (128 << 16) + 32768) >> 16;
    [y, cb, cr].map(|v| v.clamp(0, 255) as u8)
}

impl Image {
    /// Interleaved RGBA; YCbCr converts with full-range BT.601 and is opaque.
    pub fn rgba(&self) -> Vec<u8> {
        match &self.pixels {
            Pixels::Rgba(data) => data.clone(),
            Pixels::Ycbcr([y, cb, cr]) => y
                .iter()
                .zip(cb)
                .zip(cr)
                .flat_map(|((&y, &cb), &cr)| {
                    let [r, g, b] = jpeg::ycbcr_to_rgb(y, cb, cr);
                    [r, g, b, 255]
                })
                .collect(),
        }
    }

    /// Full-range BT.601 Y, Cb, Cr planes. Alpha is dropped, as the FFmpeg bridge dropped it.
    pub fn ycbcr(self) -> [Vec<u8>; 3] {
        match self.pixels {
            Pixels::Ycbcr(planes) => planes,
            Pixels::Rgba(data) => {
                let size = data.len() / 4;
                let mut planes = [vec![0; size], vec![0; size], vec![0; size]];
                for (i, px) in data.as_chunks::<4>().0.iter().enumerate() {
                    let [y, cb, cr] = rgb_to_ycbcr(px[0], px[1], px[2]);
                    planes[0][i] = y;
                    planes[1][i] = cb;
                    planes[2][i] = cr;
                }
                planes
            }
        }
    }

    /// The image scaled down by area averaging so its longest side is at most `max_side`
    /// (rounded like the bridge: `round(side * max_side / longest)`, at least 1).
    pub fn fit(self, max_side: u32) -> Image {
        let longest = self.width.max(self.height);
        let max_side = max_side.max(1);
        if longest <= max_side {
            return self;
        }
        let scale = f64::from(max_side) / f64::from(longest);
        let w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let h = ((f64::from(self.height) * scale).round() as u32).max(1);
        let (sw, sh) = (self.width as usize, self.height as usize);
        let pixels = match self.pixels {
            Pixels::Rgba(data) => Pixels::Rgba(shrink(&data, sw, sh, 4, w as usize, h as usize)),
            Pixels::Ycbcr(planes) => {
                Pixels::Ycbcr(planes.map(|p| shrink(&p, sw, sh, 1, w as usize, h as usize)))
            }
        };
        Image {
            width: w,
            height: h,
            pixels,
        }
    }
}

/// Area-average downscale of `size`-byte pixels from `sw` x `sh` to `dw` x `dh`.
fn shrink(data: &[u8], sw: usize, sh: usize, size: usize, dw: usize, dh: usize) -> Vec<u8> {
    let span = |o: usize, s: usize, d: usize| (o * s / d, ((o + 1) * s / d).max(o * s / d + 1));
    let x_spans: Vec<(usize, usize)> = (0..dw).map(|ox| span(ox, sw, dw)).collect();
    let mut acc = vec![0u32; dw * size];
    let mut out = vec![0u8; dw * dh * size];
    let row_stride = sw * size;
    for oy in 0..dh {
        let (y0, y1) = span(oy, sh, dh);
        let yh = (y1 - y0) as u32;
        acc.fill(0);
        match size {
            1 => {
                for y in y0..y1 {
                    let src_row = &data[y * row_stride..(y + 1) * row_stride];
                    for (ox, &(x0, x1)) in x_spans.iter().enumerate() {
                        let mut sum = 0u32;
                        for &px in &src_row[x0..x1] {
                            sum += u32::from(px);
                        }
                        acc[ox] += sum;
                    }
                }
                let out_row = &mut out[oy * dw..(oy + 1) * dw];
                for (ox, &(x0, x1)) in x_spans.iter().enumerate() {
                    let n = (x1 - x0) as u32 * yh;
                    out_row[ox] = ((acc[ox] + n / 2) / n) as u8;
                }
            }
            4 => {
                for y in y0..y1 {
                    let src_row = &data[y * row_stride..(y + 1) * row_stride];
                    for (ox, &(x0, x1)) in x_spans.iter().enumerate() {
                        let (mut s0, mut s1, mut s2, mut s3) = (0u32, 0u32, 0u32, 0u32);
                        for px in src_row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                            s0 += u32::from(px[0]);
                            s1 += u32::from(px[1]);
                            s2 += u32::from(px[2]);
                            s3 += u32::from(px[3]);
                        }
                        let dst = &mut acc[ox * 4..ox * 4 + 4];
                        dst[0] += s0;
                        dst[1] += s1;
                        dst[2] += s2;
                        dst[3] += s3;
                    }
                }
                let out_row = &mut out[oy * dw * 4..(oy + 1) * dw * 4];
                for (ox, &(x0, x1)) in x_spans.iter().enumerate() {
                    let n = (x1 - x0) as u32 * yh;
                    let half = n / 2;
                    let a = &acc[ox * 4..ox * 4 + 4];
                    let o = &mut out_row[ox * 4..ox * 4 + 4];
                    o[0] = ((a[0] + half) / n) as u8;
                    o[1] = ((a[1] + half) / n) as u8;
                    o[2] = ((a[2] + half) / n) as u8;
                    o[3] = ((a[3] + half) / n) as u8;
                }
            }
            _ => {
                for y in y0..y1 {
                    let src_row = &data[y * row_stride..(y + 1) * row_stride];
                    for (ox, &(x0, x1)) in x_spans.iter().enumerate() {
                        let dst = &mut acc[ox * size..(ox + 1) * size];
                        for x in x0..x1 {
                            let px = &src_row[x * size..(x + 1) * size];
                            for c in 0..size {
                                dst[c] += u32::from(px[c]);
                            }
                        }
                    }
                }
                let out_row = &mut out[oy * dw * size..(oy + 1) * dw * size];
                for (ox, &(x0, x1)) in x_spans.iter().enumerate() {
                    let n = (x1 - x0) as u32 * yh;
                    let half = n / 2;
                    let a = &acc[ox * size..(ox + 1) * size];
                    let o = &mut out_row[ox * size..(ox + 1) * size];
                    for c in 0..size {
                        o[c] = ((a[c] + half) / n) as u8;
                    }
                }
            }
        }
    }
    out
}

/// Decodes a JPEG or PNG picture, upright.
pub fn decode(data: &[u8], limits: &Limits) -> Result<Image> {
    match rpv_core::cover::image_mime(data) {
        Some("image/jpeg") => jpeg::decode(data, limits),
        Some("image/png") => png::decode(data, limits),
        Some(other) => Err(Error::Unsupported(format!("picture format {other}"))),
        None => Err(Error::Unsupported("picture format".into())),
    }
}

/// The picture as a full-range BT.601 4:4:4 frame no larger than `max_side` on a side: the
/// same frame format, colour description and scaling rule as `rpv_bridge::decode_picture`.
pub fn picture(data: &[u8], max_side: u32) -> Result<VideoFrame> {
    as_frame(decode(data, &Limits::default())?.fit(max_side))
}
/// One independently coded Motion JPEG picture, including abbreviated AVI frames.
pub fn mjpeg(data: &[u8]) -> Result<VideoFrame> {
    as_frame(jpeg::mjpeg(data)?)
}
fn as_frame(image: Image) -> Result<VideoFrame> {
    let (width, height) = (image.width, image.height);
    let color = ColorInfo {
        matrix: 6,
        primaries: 1,
        transfer: 13,
        full_range: true,
    };
    Ok(VideoFrame::new(VideoFrameParts {
        pts: 0,
        width,
        height,
        format: PixelFormat::Yuv444p,
        color,
        planes: image
            .ycbcr()
            .into_iter()
            .map(|data| Plane {
                stride: width as usize,
                data,
            })
            .collect(),
    })
    .with_metadata(VideoMetadata::decoded(color, 8)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbreviated_mjpeg_matches_the_complete_pixels() {
        let original = include_bytes!("../tests/data/baseline-420.jpg");
        let mut abbreviated = original.to_vec();
        while let Some(i) = abbreviated.windows(2).position(|m| m == [255, 196]) {
            let len = u16::from_be_bytes([abbreviated[i + 2], abbreviated[i + 3]]) as usize;
            abbreviated.drain(i..i + 2 + len);
        }
        assert_eq!(original.len() - abbreviated.len(), 432);
        let expected = picture(original, 16384).unwrap();
        let actual = mjpeg(&abbreviated).unwrap();
        for (got, want) in actual.planes.iter().zip(expected.planes) {
            assert_eq!(got.data, want.data);
        }
    }
    #[test]
    fn primaries_convert_to_the_bridge_quadrant_values() {
        assert_eq!(rgb_to_ycbcr(255, 0, 0), [76, 85, 255]);
        assert_eq!(rgb_to_ycbcr(0, 255, 0), [150, 44, 21]);
        assert_eq!(rgb_to_ycbcr(0, 0, 255), [29, 255, 107]);
        assert_eq!(rgb_to_ycbcr(255, 255, 255), [255, 128, 128]);
        assert_eq!(rgb_to_ycbcr(0, 0, 0), [0, 128, 128]);
    }

    #[test]
    fn fit_averages_areas_and_keeps_small_images() {
        let image = Image {
            width: 4,
            height: 2,
            pixels: Pixels::Ycbcr([
                vec![0, 100, 200, 200, 0, 100, 200, 200],
                vec![128; 8],
                vec![128; 8],
            ]),
        };
        let small = image.fit(2);
        assert_eq!((small.width, small.height), (2, 1));
        let Pixels::Ycbcr(planes) = &small.pixels else {
            unreachable!()
        };
        assert_eq!(planes[0], [50, 200]);
        let same = small.fit(4096);
        assert_eq!((same.width, same.height), (2, 1));
    }

    #[test]
    fn limits_reject_forged_sizes() {
        let limits = Limits::default();
        assert!(limits.check(16384, 4096).is_ok());
        assert!(limits.check(16385, 1).is_err());
        assert!(limits.check(16384, 16384).is_err());
        assert!(limits.check(0, 1).is_err());
    }
}
