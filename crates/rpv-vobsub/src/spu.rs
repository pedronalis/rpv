//! SPU bitstream decoder, compatible with FFmpeg's `dvdsubdec.c`.
//!
//! The decoder keeps the colormap, alpha table and palette like FFmpeg's
//! context does, because a packet may rely on commands from an earlier one.
//! Only the visible rectangle is returned: fully transparent subpictures are
//! dropped and transparent borders are cropped, except for menu subpictures.

use crate::{DisplaySet, Idx, Rect};
use rpv_core::{Packet, Rational};

/// FFmpeg's `DVDSubContext.buf` size, also the cap for a split SPU.
const MAX_CACHE: usize = 1 << 16;
/// 4096x4096 is the largest rectangle the 12-bit area fields can address.
const MAX_PIXELS: usize = 4096 * 4096;
/// `INT_MAX` in `decode_run_2bit`/`decode_run_8bit`: fill the rest of the line.
const FILL_REST: usize = usize::MAX;

const SCALEBITS: i32 = 10;
const ONE_HALF: i32 = 1 << (SCALEBITS - 1);
/// `FIX(x)` from FFmpeg's `colorspace.h`.
const YUV_Y: i32 = 1192;
const YUV_R_CR: i32 = 1634;
const YUV_G_CB: i32 = 401;
const YUV_G_CR: i32 = 832;
const YUV_B_CB: i32 = 2066;

/// One SPU decoder for a VobSub stream.
#[derive(Clone)]
pub struct Decoder {
    palette: [u32; 16],
    has_palette: bool,
    colormap: [u8; 4],
    alpha: [u8; 256],
    used_color: [bool; 256],
    pending: Vec<u8>,
    width: u32,
    height: u32,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            palette: [0; 16],
            has_palette: false,
            colormap: [0; 4],
            alpha: [0; 256],
            used_color: [false; 256],
            pending: Vec::new(),
            width: 0,
            height: 0,
        }
    }
}

impl Decoder {
    /// Creates a decoder from the `.idx` header (Matroska CodecPrivate).
    #[must_use]
    pub fn new(extradata: &[u8]) -> Self {
        let mut decoder = Self::default();
        decoder.read_extradata(extradata);
        decoder
    }

    /// Creates a decoder with the palette and dimensions of an `.idx` file.
    #[must_use]
    pub fn from_idx(idx: &Idx) -> Self {
        let mut decoder = Self::default();
        if let Some(palette) = idx.palette {
            decoder.palette = palette;
            decoder.has_palette = true;
        }
        if let Some((width, height)) = idx.size {
            decoder.width = width;
            decoder.height = height;
        }
        decoder
    }

    /// Dimensions declared by the `.idx` `size:` line (`0` when absent).
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Drops a half-received SPU and keeps the palette, as a seek does.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// Decodes one SPU. `pts` is in the stream time base and is copied to the
    /// returned display set. `None` means the packet had no visible subtitle.
    #[must_use]
    pub fn decode(&mut self, packet: &[u8], pts: i64) -> Option<DisplaySet> {
        if self.pending.is_empty() {
            return match self.parse(packet, pts) {
                Parsed::Incomplete => {
                    if packet.len() < MAX_CACHE {
                        self.pending.extend_from_slice(packet);
                    } else {
                        self.pending.clear();
                    }
                    None
                }
                Parsed::Failed => None,
                Parsed::Done { set } => set,
            };
        }

        if packet.len() >= MAX_CACHE - self.pending.len() {
            self.pending.clear();
            return None;
        }
        self.pending.extend_from_slice(packet);
        let data = std::mem::take(&mut self.pending);
        match self.parse(&data, pts) {
            Parsed::Incomplete => {
                self.pending = data;
                None
            }
            Parsed::Failed => None,
            Parsed::Done { set: Some(set) } => Some(set),
            // FFmpeg only clears its cache after a successful decode; an SPU
            // that parsed but had nothing visible leaves the cache in place.
            Parsed::Done { set: None } => {
                self.pending = data;
                None
            }
        }
    }

    /// Decodes a packet from a demuxer; a missing PTS becomes zero.
    ///
    /// The SPU's own end-display command is used. When the SPU has none, use
    /// [`Decoder::decode_packet_with_time_base`] so a packet duration fills it
    /// in the way FFmpeg's generic subtitle decode path does.
    #[must_use]
    pub fn decode_packet(&mut self, packet: &Packet) -> Option<DisplaySet> {
        self.decode(&packet.data, packet.pts.unwrap_or(0))
    }

    /// Decodes a packet and, when the SPU has no end-display command, derives
    /// the end display time from the packet duration in `time_base`, like
    /// FFmpeg's `avcodec_decode_subtitle2`.
    #[must_use]
    pub fn decode_packet_with_time_base(
        &mut self,
        packet: &Packet,
        time_base: Rational,
    ) -> Option<DisplaySet> {
        let mut set = self.decode_packet(packet)?;
        if set.end_display_time == 0
            && let Some(duration) = packet.duration
        {
            let millis = rescale_millis(duration, time_base);
            if millis > 0 {
                set.end_display_time = u32::try_from(millis).unwrap_or(u32::MAX);
            }
        }
        Some(set)
    }

    fn read_extradata(&mut self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        for raw in text.lines() {
            let line = raw.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("palette:") {
                self.palette = parse_palette(rest);
                self.has_palette = true;
            } else if let Some(rest) = line.strip_prefix("size:")
                && let Some((width, height)) = rest.trim().split_once(['x', 'X'])
                && let (Ok(width), Ok(height)) = (width.trim().parse(), height.trim().parse())
            {
                self.width = width;
                self.height = height;
            }
        }
    }

    fn parse(&mut self, buf: &[u8], pts: i64) -> Parsed {
        if buf.len() < 10 {
            return Parsed::Failed;
        }
        let big_offsets = buf[0] == 0 && buf[1] == 0;
        let offset_size = if big_offsets { 4 } else { 2 };
        let size = read_offset(buf, if big_offsets { 2 } else { 0 }, big_offsets);
        let cmd_pos = read_offset(buf, if big_offsets { 6 } else { 2 }, big_offsets);
        let limit = (buf.len() - 2 - offset_size) as i64;
        if cmd_pos > limit {
            if cmd_pos > size {
                // FFmpeg calls this a discard, not an incomplete packet.
                return Parsed::Done { set: None };
            }
            return Parsed::Incomplete;
        }

        let mut is_menu = false;
        let mut start_display_time = 0u32;
        let mut end_display_time = 0u32;
        let mut is_8bit = false;
        let mut yuv_palette = None;
        let mut rect: Option<RawRect> = None;
        let mut cmd_pos = cmd_pos;

        while cmd_pos > 0 && cmd_pos < limit {
            let block = usize::try_from(cmd_pos).unwrap_or(buf.len());
            let Some(date) = read_be16(buf, block) else {
                return Parsed::Failed;
            };
            let next_cmd_pos = read_offset(buf, block + 2, big_offsets);
            let mut at = block + 2 + offset_size;
            let mut offset1 = -1i64;
            let mut offset2 = -1i64;
            let mut x1 = 0i32;
            let mut x2 = 0i32;
            let mut y1 = 0i32;
            let mut y2 = 0i32;

            while at < buf.len() {
                let command = buf[at];
                at += 1;
                match command {
                    // Menu subpicture: the rectangle is forced.
                    0x00 => is_menu = true,
                    0x01 => start_display_time = (u32::from(date) << 10) / 90,
                    0x02 => end_display_time = (u32::from(date) << 10) / 90,
                    0x03 => {
                        let Some(bytes) = buf.get(at..at + 2) else {
                            return Parsed::Failed;
                        };
                        self.colormap[3] = bytes[0] >> 4;
                        self.colormap[2] = bytes[0] & 0x0f;
                        self.colormap[1] = bytes[1] >> 4;
                        self.colormap[0] = bytes[1] & 0x0f;
                        at += 2;
                    }
                    0x04 => {
                        let Some(bytes) = buf.get(at..at + 2) else {
                            return Parsed::Failed;
                        };
                        self.alpha[3] = bytes[0] >> 4;
                        self.alpha[2] = bytes[0] & 0x0f;
                        self.alpha[1] = bytes[1] >> 4;
                        self.alpha[0] = bytes[1] & 0x0f;
                        at += 2;
                    }
                    0x05 | 0x85 => {
                        let Some(bytes) = buf.get(at..at + 6) else {
                            return Parsed::Failed;
                        };
                        x1 = (i32::from(bytes[0]) << 4) | i32::from(bytes[1] >> 4);
                        x2 = (i32::from(bytes[1] & 0x0f) << 8) | i32::from(bytes[2]);
                        y1 = (i32::from(bytes[3]) << 4) | i32::from(bytes[4] >> 4);
                        y2 = (i32::from(bytes[4] & 0x0f) << 8) | i32::from(bytes[5]);
                        if command == 0x85 {
                            is_8bit = true;
                        }
                        at += 6;
                    }
                    0x06 => {
                        let Some(bytes) = buf.get(at..at + 4) else {
                            return Parsed::Failed;
                        };
                        offset1 = i64::from(u16::from_be_bytes([bytes[0], bytes[1]]));
                        offset2 = i64::from(u16::from_be_bytes([bytes[2], bytes[3]]));
                        at += 4;
                    }
                    0x86 => {
                        let Some(bytes) = buf.get(at..at + 8) else {
                            return Parsed::Failed;
                        };
                        offset1 =
                            i64::from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
                        offset2 =
                            i64::from(u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]));
                        at += 8;
                    }
                    0x83 => {
                        if at + 768 > buf.len() {
                            return Parsed::Failed;
                        }
                        yuv_palette = Some(at);
                        at += 768;
                    }
                    0x84 => {
                        let Some(bytes) = buf.get(at..at + 256) else {
                            return Parsed::Failed;
                        };
                        for (alpha, &value) in self.alpha.iter_mut().zip(bytes) {
                            *alpha = 0xff - value;
                        }
                        at += 256;
                    }
                    0x07 => {
                        // CHG_COLCON: 2-byte big-endian parameter area length (includes those 2 bytes).
                        let Some(param_len) = read_be16(buf, at) else {
                            break;
                        };
                        let param_len = usize::from(param_len);
                        if param_len < 2 || at + param_len > buf.len() {
                            break;
                        }
                        at += param_len;
                    }
                    // 0xff ends the command list; unknown commands end it too.
                    0xff => break,
                    _ => break,
                }
            }

            let len = buf.len() as i64;
            if offset1 >= len || offset2 >= len {
                return Parsed::Failed;
            }
            if offset1 >= 0 && offset2 >= 0 {
                let width = (x2 - x1 + 1).max(0);
                let height = (y2 - y1 + 1).max(0);
                if width > 0 && height > 1 {
                    let Ok(width) = usize::try_from(width) else {
                        return Parsed::Failed;
                    };
                    let Ok(height) = usize::try_from(height) else {
                        return Parsed::Failed;
                    };
                    let Some(raw) = self.render(
                        buf,
                        width,
                        height,
                        x1,
                        y1,
                        offset1 as usize,
                        offset2 as usize,
                        is_8bit,
                        yuv_palette,
                        is_menu,
                    ) else {
                        return Parsed::Failed;
                    };
                    rect = Some(raw);
                    if self.width == 0 || self.height == 0 {
                        self.width = 720;
                        self.height = if y2 >= 480 { 576 } else { 480 };
                    }
                }
            }

            if next_cmd_pos < cmd_pos {
                break;
            }
            if next_cmd_pos == cmd_pos {
                break;
            }
            cmd_pos = next_cmd_pos;
        }

        let Some(raw) = rect else {
            return Parsed::Failed;
        };
        let raw = if is_menu {
            Some(raw)
        } else {
            crop_transparent(raw, &self.used_color)
        };
        let Some(raw) = raw else {
            return Parsed::Done { set: None };
        };
        Parsed::Done {
            set: Some(DisplaySet {
                pts,
                start_display_time,
                end_display_time,
                rects: vec![raw.into_rect()],
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        buf: &[u8],
        width: usize,
        height: usize,
        x: i32,
        y: i32,
        offset1: usize,
        offset2: usize,
        is_8bit: bool,
        yuv_palette: Option<usize>,
        forced: bool,
    ) -> Option<RawRect> {
        let area = width.checked_mul(height)?;
        if area > MAX_PIXELS {
            return None;
        }
        let mut bitmap = vec![0u8; area];
        self.used_color = [false; 256];
        let stride = width * 2;
        if !decode_field(
            &mut bitmap,
            0,
            stride,
            width,
            height.div_ceil(2),
            buf,
            offset1,
            is_8bit,
            &mut self.used_color,
        ) {
            return None;
        }
        if !decode_field(
            &mut bitmap,
            width,
            stride,
            width,
            height / 2,
            buf,
            offset2,
            is_8bit,
            &mut self.used_color,
        ) {
            return None;
        }

        let mut palette = [0u32; 256];
        let nb_colors = if is_8bit {
            let start = yuv_palette?;
            let bytes = buf.get(start..start + 768)?;
            for (index, chunk) in bytes.as_chunks::<3>().0.iter().enumerate() {
                palette[index] = yuv_to_rgba(chunk[0], chunk[1], chunk[2], self.alpha[index]);
            }
            256
        } else {
            self.guess_palette(&mut palette);
            4
        };
        Some(RawRect {
            x: x as u32,
            y: y as u32,
            width,
            height,
            bitmap,
            palette,
            nb_colors,
            forced,
        })
    }

    fn guess_palette(&self, out: &mut [u32; 256]) {
        if self.has_palette {
            for (i, value) in out.iter_mut().take(4).enumerate() {
                let color = self.palette[usize::from(self.colormap[i])];
                *value = (color & 0x00ff_ffff) | (u32::from(self.alpha[i]) * 17) << 24;
            }
            return;
        }

        // FFmpeg's grey levels when the file has no palette. The value 255 is
        // scaled by `>> 8`, so the brightest level is 254, exactly as there.
        const LEVELS: [[u8; 4]; 4] = [
            [0xff, 0, 0, 0],
            [0x00, 0xff, 0, 0],
            [0x00, 0x80, 0xff, 0],
            [0x00, 0x55, 0xaa, 0xff],
        ];
        *out = [0; 256];
        let mut color_used = [0u8; 16];
        let mut opaque = 0usize;
        for i in 0..4 {
            let color = usize::from(self.colormap[i]);
            if self.alpha[i] != 0 && color_used[color] == 0 {
                color_used[color] = 1;
                opaque += 1;
            }
        }
        if opaque == 0 {
            return;
        }

        let mut next = 0usize;
        color_used = [0; 16];
        for i in 0..4 {
            if self.alpha[i] == 0 {
                continue;
            }
            let color = usize::from(self.colormap[i]);
            let alpha = u32::from(self.alpha[i]) * 17;
            if color_used[color] == 0 {
                let level = u32::from(LEVELS[opaque - 1][next]);
                let value = (0xff * level) >> 8;
                out[i] = value | (value << 8) | (value << 16) | (alpha << 24);
                color_used[color] = (i + 1) as u8;
                next += 1;
            } else {
                out[i] = (out[usize::from(color_used[color]) - 1] & 0x00ff_ffff) | (alpha << 24);
            }
        }
    }
}

enum Parsed {
    Incomplete,
    Failed,
    Done { set: Option<DisplaySet> },
}

struct RawRect {
    x: u32,
    y: u32,
    width: usize,
    height: usize,
    bitmap: Vec<u8>,
    palette: [u32; 256],
    nb_colors: usize,
    forced: bool,
}

impl RawRect {
    fn into_rect(self) -> Rect {
        let mut clut_rgba = [[0u8; 4]; 256];
        for (slot, &color) in clut_rgba.iter_mut().zip(&self.palette) {
            *slot = [
                (color >> 16) as u8,
                (color >> 8) as u8,
                color as u8,
                (color >> 24) as u8,
            ];
        }
        let mut rgba = vec![0u8; self.width * self.height * 4];
        for (&index, pixel) in self.bitmap.iter().zip(rgba.chunks_exact_mut(4)) {
            pixel.copy_from_slice(&clut_rgba[usize::from(index)]);
        }
        Rect {
            x: self.x,
            y: self.y,
            width: self.width as u32,
            height: self.height as u32,
            rgba,
            forced: self.forced,
        }
    }
}

/// FFmpeg's `decode_rle` for one interleaved field. `base` is the first byte of
/// this field and `stride` is two lines, so field zero writes even rows and
/// field one writes odd rows of the same contiguous bitmap.
#[allow(clippy::too_many_arguments)]
fn decode_field(
    bitmap: &mut [u8],
    base: usize,
    stride: usize,
    width: usize,
    rows: usize,
    data: &[u8],
    start: usize,
    is_8bit: bool,
    used: &mut [bool; 256],
) -> bool {
    if start >= data.len() || width == 0 || rows == 0 {
        return false;
    }
    let mut bits = Bits::new(&data[start..]);
    let mut x = 0usize;
    let mut y = 0usize;
    let mut offset = base;
    loop {
        if bits.bit > bits.bit_len {
            return false;
        }
        let (len, color) = if is_8bit {
            decode_run_8bit(&mut bits)
        } else {
            decode_run_2bit(&mut bits)
        };
        if len != FILL_REST && len > width - x {
            return false;
        }
        let len = len.min(width - x);
        let end = offset + x + len;
        let Some(pixels) = bitmap.get_mut(offset + x..end) else {
            return false;
        };
        pixels.fill(color);
        used[usize::from(color)] = true;
        x += len;
        if x >= width {
            y += 1;
            if y >= rows {
                break;
            }
            offset += stride;
            x = 0;
            // Each line starts on a byte boundary.
            bits.align();
        }
    }
    true
}

fn decode_run_2bit(bits: &mut Bits<'_>) -> (usize, u8) {
    let mut value = 0u32;
    let mut limit = 1u32;
    while value < limit && limit <= 0x40 {
        value = (value << 4) | bits.get(4);
        limit <<= 2;
    }
    let color = (value & 3) as u8;
    if value < 4 {
        (FILL_REST, color)
    } else {
        ((value >> 2) as usize, color)
    }
}

fn decode_run_8bit(bits: &mut Bits<'_>) -> (usize, u8) {
    let has_run = bits.get(1) != 0;
    let wide = bits.get(1);
    let color = bits.get(2 + 6 * wide) as u8;
    if !has_run {
        return (1, color);
    }
    if bits.get(1) != 0 {
        let len = bits.get(7) as usize;
        if len == 0 {
            (FILL_REST, color)
        } else {
            (len + 9, color)
        }
    } else {
        ((bits.get(3) as usize) + 2, color)
    }
}

struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
    bit_len: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit: 0,
            bit_len: data.len() * 8,
        }
    }

    /// MSB-first read; bits past the end read as zero, like FFmpeg's padded
    /// bit reader, and the caller's position check rejects the overrun.
    fn get(&mut self, count: u32) -> u32 {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = if self.bit < self.bit_len {
                self.data[self.bit >> 3]
            } else {
                0
            };
            value = (value << 1) | u32::from((byte >> (7 - (self.bit & 7))) & 1);
            self.bit += 1;
        }
        value
    }

    fn align(&mut self) {
        self.bit = (self.bit + 7) & !7;
    }
}

fn crop_transparent(raw: RawRect, used: &[bool; 256]) -> Option<RawRect> {
    if raw.width == 0 || raw.height == 0 {
        return None;
    }
    let mut transparent_color = [false; 256];
    let mut transparent = true;
    for i in 0..raw.nb_colors {
        if raw.palette[i] >> 24 == 0 {
            transparent_color[i] = true;
        } else if used[i] {
            transparent = false;
        }
    }
    if transparent {
        return None;
    }

    let mut y1 = 0usize;
    while y1 < raw.height
        && is_transparent(
            &raw.bitmap,
            y1 * raw.width,
            1,
            raw.width,
            &transparent_color,
        )
    {
        y1 += 1;
    }
    if y1 == raw.height {
        return None;
    }
    let mut y2 = raw.height - 1;
    while y2 > 0
        && is_transparent(
            &raw.bitmap,
            y2 * raw.width,
            1,
            raw.width,
            &transparent_color,
        )
    {
        y2 -= 1;
    }
    let mut x1 = 0usize;
    while x1 < raw.width - 1
        && is_transparent(&raw.bitmap, x1, raw.width, raw.height, &transparent_color)
    {
        x1 += 1;
    }
    let mut x2 = raw.width - 1;
    while x2 > 0 && is_transparent(&raw.bitmap, x2, raw.width, raw.height, &transparent_color) {
        x2 -= 1;
    }

    let width = x2 - x1 + 1;
    let height = y2 - y1 + 1;
    if x1 == 0 && y1 == 0 && width == raw.width && height == raw.height {
        return Some(raw);
    }
    let mut bitmap = Vec::with_capacity(width * height);
    for row in y1..=y2 {
        let start = row * raw.width + x1;
        bitmap.extend_from_slice(&raw.bitmap[start..start + width]);
    }
    Some(RawRect {
        x: raw.x.saturating_add(x1 as u32),
        y: raw.y.saturating_add(y1 as u32),
        width,
        height,
        bitmap,
        palette: raw.palette,
        nb_colors: raw.nb_colors,
        forced: raw.forced,
    })
}

fn is_transparent(
    bitmap: &[u8],
    start: usize,
    stride: usize,
    count: usize,
    transparent_color: &[bool; 256],
) -> bool {
    for i in 0..count {
        let Some(&index) = bitmap.get(start + i * stride) else {
            return false;
        };
        if !transparent_color[usize::from(index)] {
            return false;
        }
    }
    true
}

fn yuv_to_rgba(y: u8, cr: u8, cb: u8, alpha: u8) -> u32 {
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    let r_add = YUV_R_CR * cr + ONE_HALF;
    let g_add = -YUV_G_CB * cb - YUV_G_CR * cr + ONE_HALF;
    let b_add = YUV_B_CB * cb + ONE_HALF;
    let luma = (i32::from(y) - 16) * YUV_Y;
    let r = clamp((luma + r_add) >> SCALEBITS);
    let g = clamp((luma + g_add) >> SCALEBITS);
    let b = clamp((luma + b_add) >> SCALEBITS);
    (u32::from(alpha) << 24) | (r << 16) | (g << 8) | b
}

fn clamp(value: i32) -> u32 {
    value.clamp(0, 255) as u32
}

fn read_be16(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// `READ_OFFSET` from `dvdsubdec.c`: 4-byte on HD subpictures, else 2-byte.
fn read_offset(data: &[u8], at: usize, big: bool) -> i64 {
    if big {
        i64::from(u32::from_be_bytes([
            data[at],
            data[at + 1],
            data[at + 2],
            data[at + 3],
        ]))
    } else {
        i64::from(u16::from_be_bytes([data[at], data[at + 1]]))
    }
}

fn rescale_millis(value: i64, time_base: Rational) -> i64 {
    if time_base.den == 0 {
        return 0;
    }
    let scaled = i128::from(value) * i128::from(time_base.num) * 1000;
    let denominator = i128::from(time_base.den);
    let rounded = if scaled >= 0 {
        (scaled + denominator / 2) / denominator
    } else {
        (scaled - denominator / 2) / denominator
    };
    i64::try_from(rounded).unwrap_or_else(|_| {
        if rounded.is_negative() {
            i64::MIN
        } else {
            i64::MAX
        }
    })
}

fn parse_palette(rest: &str) -> [u32; 16] {
    let mut palette = [0u32; 16];
    let mut at = 0;
    for value in rest.split([',', ' ', '\t']) {
        if value.is_empty() {
            continue;
        }
        if at == palette.len() {
            break;
        }
        palette[at] = u32::from_str_radix(value.trim_start_matches("0x"), 16).unwrap_or(0);
        at += 1;
    }
    palette
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
