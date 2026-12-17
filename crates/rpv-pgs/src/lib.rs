//! PGS (HDMV Presentation Graphic Stream) subtitle decoder.
//!
//! A packet carries one display set made of PCS/WDS/PDS/ODS segments ending in
//! an END segment. The decoder keeps the epoch caches (objects and palettes)
//! between packets and emits the rectangles of every display set that reaches
//! the screen. An empty display set clears the screen.
//!
//! Damaged input is tolerated the way FFmpeg's `pgssubdec` tolerates it: a
//! truncated segment is dropped, a missing object yields an empty rectangle, a
//! broken RLE bitmap yields an empty rectangle, and a missing palette drops the
//! whole display set. Nothing panics.
//!
//! Object cropping is applied (FFmpeg still has a `TODO: Implement cropping`
//! and renders the full object); real Blu-ray streams in the comparison test do
//! not use it, so the FFmpeg oracle remains bit-exact for them.

#![forbid(unsafe_code)]

use rpv_core::Packet;

/// A composed object rectangle in RGBA, with the position of its top-left pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// `width * height` pixels, four bytes each, in R, G, B, A order.
    pub rgba: Vec<u8>,
    /// Forced-narrative flag from the composition object (bit 0x40).
    pub forced: bool,
}

/// One screen update: the rectangles to draw at `pts`, or no rectangles to clear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySet {
    pub pts: i64,
    pub rects: Vec<Rect>,
}

/// A composition object that is cropped before it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

const PALETTE_SEGMENT: u8 = 0x14;
const OBJECT_SEGMENT: u8 = 0x15;
const PRESENTATION_SEGMENT: u8 = 0x16;
const WINDOW_SEGMENT: u8 = 0x17;
const DISPLAY_SEGMENT: u8 = 0x80;

/// FFmpeg's limits: eight palettes and 64 objects per epoch, two refs per set.
const MAX_PALETTES: usize = 8;
const MAX_OBJECTS: usize = 64;
const MAX_OBJECT_REFS: usize = 2;
/// Objects are bounded to keep a corrupt header from asking for gigabytes.
/// 4096x2160 is the largest consumer format; 16 MiB of pixels leaves room.
const MAX_OBJECT_PIXELS: usize = 16 << 20;

const SCALEBITS: i32 = 10;
const ONE_HALF: i32 = 1 << (SCALEBITS - 1);
/// `FIX(x)` from FFmpeg's colorspace.h, evaluated at compile time.
const FIX_255_219: i32 = 1192;
const BT709_R: i32 = 1836;
const BT709_G_CB: i32 = 218;
const BT709_G_CR: i32 = 546;
const BT709_B: i32 = 2163;
const BT601_R: i32 = 1634;
const BT601_G_CB: i32 = 401;
const BT601_G_CR: i32 = 832;
const BT601_B: i32 = 2066;

#[derive(Clone, Copy)]
struct ObjectRef {
    id: u16,
    x: u32,
    y: u32,
    flag: u8,
    crop: Option<Crop>,
}

struct Object {
    id: u16,
    width: u32,
    height: u32,
    /// `None` until the first fragment of the object arrives.
    rle: Option<Vec<u8>>,
    /// Cached row-major palette indices for `rle` across palette-only fade DisplaySets.
    decoded_indices: Option<Vec<u8>>,
    /// Bytes of RLE data expected but not received yet.
    remaining: usize,
}

struct Palette {
    id: u8,
    /// Packed like FFmpeg: `alpha << 24 | red << 16 | green << 8 | blue`.
    clut: [u32; 256],
}

#[derive(Default)]
struct Presentation {
    palette_id: u8,
    objects: Vec<ObjectRef>,
}

/// PGS decoder state for one subtitle stream.
#[derive(Default)]
pub struct Decoder {
    palettes: Vec<Palette>,
    objects: Vec<Object>,
    presentation: Presentation,
    width: u32,
    height: u32,
}

impl Decoder {
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one Matroska PGS packet. `pts` is in the stream time base and is
    /// attached to the display set produced by an END segment.
    #[must_use]
    pub fn decode(&mut self, packet: &[u8], pts: i64) -> Option<DisplaySet> {
        let mut out = None;
        let mut at = 0;
        while at + 3 <= packet.len() {
            let kind = packet[at];
            let length = usize::from(u16::from_be_bytes([packet[at + 1], packet[at + 2]]));
            let start = at + 3;
            let available = packet.len() - start;
            // FFmpeg drops a truncated segment without processing it. END is
            // special: its body is unused, so a bogus length still displays.
            if kind != DISPLAY_SEGMENT && length > available {
                break;
            }
            let body = &packet[start..start + length.min(available)];
            match kind {
                PALETTE_SEGMENT => self.parse_palette(body),
                OBJECT_SEGMENT => self.parse_object(body),
                PRESENTATION_SEGMENT => self.parse_presentation(body),
                WINDOW_SEGMENT => {}
                // FFmpeg keeps the first display set and reports later
                // duplicates as an error.
                DISPLAY_SEGMENT if out.is_none() => out = self.display(pts),
                DISPLAY_SEGMENT => {}
                _ => {}
            }
            if length > available {
                // Only END reaches here; its declared body is irrelevant.
                break;
            }
            at = start + length;
        }
        out
    }

    /// Decodes a packet from the demuxer; a missing PTS becomes zero.
    #[must_use]
    pub fn decode_packet(&mut self, packet: &Packet) -> Option<DisplaySet> {
        self.decode(&packet.data, packet.pts.unwrap_or(0))
    }

    fn parse_palette(&mut self, data: &[u8]) {
        if data.len() < 2 {
            return;
        }
        let id = data[0];
        let index = match self.palettes.iter().position(|palette| palette.id == id) {
            Some(index) => index,
            None => {
                if self.palettes.len() >= MAX_PALETTES {
                    return;
                }
                self.palettes.push(Palette { id, clut: [0; 256] });
                self.palettes.len() - 1
            }
        };
        let mut at = 2;
        while at + 5 <= data.len() {
            let color = data[at];
            let y = data[at + 1];
            let cr = data[at + 2];
            let cb = data[at + 3];
            let alpha = data[at + 4];
            self.palettes[index].clut[usize::from(color)] =
                yuv_to_rgba(y, cb, cr, alpha, self.height > 576 || self.height == 0);
            at += 5;
        }
    }

    fn parse_object(&mut self, data: &[u8]) {
        // id (2), version (1), sequence descriptor (1).
        if data.len() <= 4 {
            return;
        }
        let id = u16::from_be_bytes([data[0], data[1]]);
        let index = match self.objects.iter().position(|object| object.id == id) {
            Some(index) => index,
            None => {
                if self.objects.len() >= MAX_OBJECTS {
                    return;
                }
                self.objects.push(Object {
                    id,
                    width: 0,
                    height: 0,
                    rle: None,
                    decoded_indices: None,
                    remaining: 0,
                });
                self.objects.len() - 1
            }
        };
        let sequence = data[3];
        let payload = &data[4..];
        if sequence & 0x80 == 0 {
            // The rest of an object split over several ODS segments.
            let object = &mut self.objects[index];
            if payload.len() > object.remaining {
                return;
            }
            if let Some(rle) = &mut object.rle {
                rle.extend_from_slice(payload);
            }
            object.decoded_indices = None;
            object.remaining -= payload.len();
            return;
        }

        // Start of an object: total RLE length (3), width (2), height (2).
        if payload.len() <= 7 {
            return;
        }
        let rle_total =
            usize::from(payload[0]) << 16 | usize::from(payload[1]) << 8 | usize::from(payload[2]);
        let Some(rle_length) = rle_total.checked_sub(4) else {
            return;
        };
        let bitmap = &payload[7..];
        if bitmap.len() > rle_length {
            return;
        }
        let width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
        let height = u32::from(u16::from_be_bytes([payload[5], payload[6]]));
        let pixels = (width as usize).saturating_mul(height as usize);
        if width == 0
            || height == 0
            || width > self.width
            || height > self.height
            || pixels > MAX_OBJECT_PIXELS
        {
            return;
        }
        let object = &mut self.objects[index];
        object.width = width;
        object.height = height;
        object.rle = Some(bitmap.to_vec());
        object.decoded_indices = None;
        object.remaining = rle_length - bitmap.len();
    }

    fn parse_presentation(&mut self, data: &[u8]) {
        // Width (2), height (2), frame rate (1), id (2), state (1),
        // palette-update flag (1), palette id (1), object count (1).
        if data.len() < 11 {
            return;
        }
        let width = u32::from(u16::from_be_bytes([data[0], data[1]]));
        let height = u32::from(u16::from_be_bytes([data[2], data[3]]));
        if width != 0 && height != 0 {
            self.width = width;
            self.height = height;
        }
        let state = data[7] >> 6;
        if state != 0 {
            self.palettes.clear();
            self.objects.clear();
        }
        // data[8] is the palette-update flag; FFmpeg ignores it and re-renders
        // the composition with the new palette at END.
        self.presentation.palette_id = data[9];
        let count = usize::from(data[10]).min(MAX_OBJECT_REFS);
        self.presentation.objects.clear();
        let mut at = 11;
        for _ in 0..count {
            if at + 8 > data.len() {
                break;
            }
            let id = u16::from_be_bytes([data[at], data[at + 1]]);
            let flag = data[at + 3];
            let mut x = u32::from(u16::from_be_bytes([data[at + 4], data[at + 5]]));
            let mut y = u32::from(u16::from_be_bytes([data[at + 6], data[at + 7]]));
            at += 8;
            let crop = if flag & 0x80 != 0 {
                if at + 8 > data.len() {
                    break;
                }
                let crop = Crop {
                    x: u32::from(u16::from_be_bytes([data[at], data[at + 1]])),
                    y: u32::from(u16::from_be_bytes([data[at + 2], data[at + 3]])),
                    width: u32::from(u16::from_be_bytes([data[at + 4], data[at + 5]])),
                    height: u32::from(u16::from_be_bytes([data[at + 6], data[at + 7]])),
                };
                at += 8;
                Some(crop)
            } else {
                None
            };
            if x > self.width || y > self.height {
                x = 0;
                y = 0;
            }
            self.presentation.objects.push(ObjectRef {
                id,
                x,
                y,
                flag,
                crop,
            });
        }
    }

    fn display(&mut self, pts: i64) -> Option<DisplaySet> {
        if self.presentation.objects.is_empty() {
            return Some(DisplaySet {
                pts,
                rects: Vec::new(),
            });
        }
        // FFmpeg drops the display set when its palette is missing.
        let palette_idx = self
            .palettes
            .iter()
            .position(|palette| palette.id == self.presentation.palette_id)?;
        let mut clut_rgba = [[0u8; 4]; 256];
        for (slot, &color) in clut_rgba
            .iter_mut()
            .zip(&self.palettes[palette_idx].clut)
        {
            *slot = [
                (color >> 16) as u8,
                (color >> 8) as u8,
                color as u8,
                (color >> 24) as u8,
            ];
        }
        let mut rects = Vec::with_capacity(self.presentation.objects.len());
        for ref_idx in 0..self.presentation.objects.len() {
            let reference = self.presentation.objects[ref_idx];
            let Some(obj_idx) = self
                .objects
                .iter()
                .position(|object| object.id == reference.id)
            else {
                // FFmpeg emits a fully zeroed rect for a missing object,
                // without the composition position.
                rects.push(Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                    rgba: Vec::new(),
                    forced: false,
                });
                continue;
            };
            let forced = reference.flag & 0x40 != 0;
            let obj_w = self.objects[obj_idx].width;
            let obj_h = self.objects[obj_idx].height;
            if self.objects[obj_idx].rle.is_none() {
                rects.push(Rect {
                    x: reference.x,
                    y: reference.y,
                    width: 0,
                    height: 0,
                    rgba: Vec::new(),
                    forced,
                });
                continue;
            }
            if self.objects[obj_idx].decoded_indices.is_none() {
                let rle = self.objects[obj_idx].rle.as_deref().unwrap();
                let Some(decoded) = decode_rle(rle, obj_w, obj_h) else {
                    rects.push(Rect {
                        x: reference.x,
                        y: reference.y,
                        width: 0,
                        height: 0,
                        rgba: Vec::new(),
                        forced,
                    });
                    continue;
                };
                self.objects[obj_idx].decoded_indices = Some(decoded);
            }
            let indices = self.objects[obj_idx].decoded_indices.as_deref().unwrap();
            let (x, y, width, height, rgba) = match reference.crop {
                Some(crop)
                    if crop.width > 0
                        && crop.height > 0
                        && crop.x.saturating_add(crop.width) <= obj_w
                        && crop.y.saturating_add(crop.height) <= obj_h =>
                {
                    let cw = crop.width as usize;
                    let ch = crop.height as usize;
                    let stride = obj_w as usize;
                    let mut rgba = vec![0u8; cw * ch * 4];
                    for row in 0..ch {
                        let start = (crop.y as usize + row) * stride + crop.x as usize;
                        let dst = &mut rgba[row * cw * 4..(row + 1) * cw * 4];
                        for (&index, pixel) in indices[start..start + cw]
                            .iter()
                            .zip(dst.chunks_exact_mut(4))
                        {
                            pixel.copy_from_slice(&clut_rgba[usize::from(index)]);
                        }
                    }
                    // `crop.x`/`crop.y` select the sub-rectangle inside the object bitmap;
                    // `reference.x`/`reference.y` is already the screen destination.
                    (reference.x, reference.y, crop.width, crop.height, rgba)
                }
                _ => {
                    let mut rgba = vec![0u8; obj_w as usize * obj_h as usize * 4];
                    for (&index, pixel) in indices.iter().zip(rgba.chunks_exact_mut(4)) {
                        pixel.copy_from_slice(&clut_rgba[usize::from(index)]);
                    }
                    (reference.x, reference.y, obj_w, obj_h, rgba)
                }
            };
            rects.push(Rect {
                x,
                y,
                width,
                height,
                rgba,
                forced,
            });
        }
        Some(DisplaySet { pts, rects })
    }
}

/// FFmpeg's `decode_rle`: a zero-length run starts a new line, runs larger than
/// the remaining area are ignored, and the bitmap must be filled completely.
fn decode_rle(data: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let area = width as usize * height as usize;
    let mut pixels = vec![0u8; area];
    let mut pixel = 0;
    let mut line = 0u32;
    let mut at = 0;
    while at < data.len() && line < height {
        let mut color = data[at];
        at += 1;
        let mut run = 1usize;
        if color == 0 {
            if at >= data.len() {
                break;
            }
            let flags = data[at];
            at += 1;
            run = usize::from(flags & 0x3f);
            if flags & 0x40 != 0 {
                if at >= data.len() {
                    break;
                }
                run = (run << 8) + usize::from(data[at]);
                at += 1;
            }
            color = if flags & 0x80 != 0 {
                if at >= data.len() {
                    break;
                }
                let value = data[at];
                at += 1;
                value
            } else {
                0
            };
        }
        if run > 0 && pixel + run <= area {
            pixels[pixel..pixel + run].fill(color);
            pixel += run;
        } else if run == 0 {
            // End-of-line advances a short row to the next scanline without rewinding a
            // run that already crossed into the next row.
            line += 1;
            pixel = pixel
                .max((line as usize).saturating_mul(width as usize))
                .min(area);
        }
    }
    (pixel >= area).then_some(pixels)
}

fn yuv_to_rgba(y: u8, cb: u8, cr: u8, alpha: u8, bt709: bool) -> u32 {
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    let (r_add, g_add, b_add) = if bt709 {
        (
            ONE_HALF + BT709_R * cr,
            ONE_HALF - BT709_G_CB * cb - BT709_G_CR * cr,
            ONE_HALF + BT709_B * cb,
        )
    } else {
        (
            ONE_HALF + BT601_R * cr,
            ONE_HALF - BT601_G_CB * cb - BT601_G_CR * cr,
            ONE_HALF + BT601_B * cb,
        )
    };
    let luma = (i32::from(y) - 16) * FIX_255_219;
    let r = clamp((luma + r_add) >> SCALEBITS);
    let g = clamp((luma + g_add) >> SCALEBITS);
    let b = clamp((luma + b_add) >> SCALEBITS);
    (u32::from(alpha) << 24) | (r << 16) | (g << 8) | b
}

fn clamp(value: i32) -> u32 {
    value.clamp(0, 255) as u32
}

#[cfg(test)]
mod tests;
