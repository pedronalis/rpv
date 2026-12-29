//! DVB subtitle decoder (ETSI EN 300 743).
//!
//! A packet is a sequence of subtitling segments introduced by `0x0f`: page
//! composition, region composition, CLUT definition, object data, display
//! definition and end of display set. The decoder keeps the page, region,
//! object and palette caches between packets and emits one [`DisplaySet`] per
//! end of display set, in the same shape `rpv-pgs` produces.
//!
//! The behaviour follows FFmpeg's `dvbsubdec` so the C oracle in
//! `tests/dvbsub-oracle.c` can be compared byte for byte: page versions
//! suppress repeated compositions, acquisition and mode-change states drop
//! the caches, only dirty regions are emitted, the display definition offsets
//! every rectangle, and a region without a CLUT gets FFmpeg's computed
//! palette. Damaged input never panics: truncated segments, impossible sizes
//! and broken pixel strings are dropped or abort the packet, as FFmpeg does.
//!
//! The page timeout and the CLUT version are parsed but do not alter the
//! rectangles; the player derives display duration from the next subtitle.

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
    /// DVB subtitles have no per-rectangle forced flag; kept for parity with
    /// [`rpv_pgs::Rect`].
    pub forced: bool,
}

/// One screen update: the rectangles to draw at `pts`, or no rectangles to clear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySet {
    pub pts: i64,
    /// Page composition `page_time_out` in seconds (0 means unspecified).
    pub page_time_out: u8,
    pub rects: Vec<Rect>,
}

const PAGE_SEGMENT: u8 = 0x10;
const REGION_SEGMENT: u8 = 0x11;
const CLUT_SEGMENT: u8 = 0x12;
const OBJECT_SEGMENT: u8 = 0x13;
const DISPLAY_DEFINITION_SEGMENT: u8 = 0x14;
const END_DISPLAY_SEGMENT: u8 = 0x80;

/// FFmpeg's effective region limit: `width * height * 2` must stay under
/// `320 * 1024 * 8` bytes, and a zero dimension is rejected by
/// `av_image_check_size2`.
const MAX_REGION_PIXELS: usize = 320 * 1024 * 8 / 2;
/// Upper bound on the RGBA emitted by one display set. Real streams stay far
/// below it; it keeps a hostile packet with 256 maximum-size regions from
/// asking for gigabytes.
const MAX_DISPLAY_RGBA: usize = 64 << 20;

/// FFmpeg's `FIX()` constants for the CCIR-601 conversion used by DVB CLUTs.
const SCALEBITS: i32 = 10;
const ONE_HALF: i32 = 1 << (SCALEBITS - 1);
const FIX_255_219: i32 = 1192;
const FIX_R: i32 = 1634;
const FIX_G_CB: i32 = 401;
const FIX_G_CR: i32 = 832;
const FIX_B: i32 = 2066;

/// A palette definition. FFmpeg keeps one array per region depth because a
/// CLUT segment can mark entries for 2, 4 and 8 bit regions independently.
#[derive(Clone)]
struct Clut {
    id: u8,
    version: i32,
    clut4: [u32; 4],
    clut16: [u32; 16],
    clut256: [u32; 256],
}

impl Clut {
    /// FFmpeg's `init_default_clut`, packed as `alpha << 24 | r << 16 | g << 8 | b`.
    fn default_with_id(id: u8) -> Self {
        let mut clut = Self {
            id,
            version: -1,
            clut4: [0; 4],
            clut16: [0; 16],
            clut256: [0; 256],
        };
        clut.clut4[0] = rgba(0, 0, 0, 0);
        clut.clut4[1] = rgba(255, 255, 255, 255);
        clut.clut4[2] = rgba(0, 0, 0, 255);
        clut.clut4[3] = rgba(127, 127, 127, 255);

        clut.clut16[0] = rgba(0, 0, 0, 0);
        for (offset, entry) in clut.clut16[1..16].iter_mut().enumerate() {
            let i = offset + 1;
            let (r, g, b) = if i < 8 {
                (
                    if i & 1 != 0 { 255 } else { 0 },
                    if i & 2 != 0 { 255 } else { 0 },
                    if i & 4 != 0 { 255 } else { 0 },
                )
            } else {
                (
                    if i & 1 != 0 { 127 } else { 0 },
                    if i & 2 != 0 { 127 } else { 0 },
                    if i & 4 != 0 { 127 } else { 0 },
                )
            };
            *entry = rgba(r, g, b, 255);
        }

        clut.clut256[0] = rgba(0, 0, 0, 0);
        for (offset, entry) in clut.clut256[1..256].iter_mut().enumerate() {
            let i = offset + 1;
            let (r, g, b, a) = if i < 8 {
                (
                    if i & 1 != 0 { 255 } else { 0 },
                    if i & 2 != 0 { 255 } else { 0 },
                    if i & 4 != 0 { 255 } else { 0 },
                    63,
                )
            } else {
                match i & 0x88 {
                    0x00 => (
                        (if i & 1 != 0 { 85 } else { 0 }) + (if i & 0x10 != 0 { 170 } else { 0 }),
                        (if i & 2 != 0 { 85 } else { 0 }) + (if i & 0x20 != 0 { 170 } else { 0 }),
                        (if i & 4 != 0 { 85 } else { 0 }) + (if i & 0x40 != 0 { 170 } else { 0 }),
                        255,
                    ),
                    0x08 => (
                        (if i & 1 != 0 { 85 } else { 0 }) + (if i & 0x10 != 0 { 170 } else { 0 }),
                        (if i & 2 != 0 { 85 } else { 0 }) + (if i & 0x20 != 0 { 170 } else { 0 }),
                        (if i & 4 != 0 { 85 } else { 0 }) + (if i & 0x40 != 0 { 170 } else { 0 }),
                        127,
                    ),
                    0x80 => (
                        127 + (if i & 1 != 0 { 43 } else { 0 })
                            + (if i & 0x10 != 0 { 85 } else { 0 }),
                        127 + (if i & 2 != 0 { 43 } else { 0 })
                            + (if i & 0x20 != 0 { 85 } else { 0 }),
                        127 + (if i & 4 != 0 { 43 } else { 0 })
                            + (if i & 0x40 != 0 { 85 } else { 0 }),
                        255,
                    ),
                    _ => (
                        (if i & 1 != 0 { 43 } else { 0 }) + (if i & 0x10 != 0 { 85 } else { 0 }),
                        (if i & 2 != 0 { 43 } else { 0 }) + (if i & 0x20 != 0 { 85 } else { 0 }),
                        (if i & 4 != 0 { 43 } else { 0 }) + (if i & 0x40 != 0 { 85 } else { 0 }),
                        255,
                    ),
                }
            };
            *entry = rgba(r, g, b, a);
        }
        clut
    }
}

struct Region {
    id: u8,
    width: u32,
    height: u32,
    depth: u8,
    clut: u8,
    pbuf: Vec<u8>,
    dirty: bool,
    has_computed_clut: bool,
    computed_clut: [u32; 256],
    /// Display nodes of this region, newest first (FFmpeg prepends).
    display_list: Vec<usize>,
}

impl Region {
    fn new(id: u8) -> Self {
        Self {
            id,
            width: 0,
            height: 0,
            depth: 0,
            clut: 0,
            pbuf: Vec::new(),
            dirty: false,
            has_computed_clut: false,
            computed_clut: [0; 256],
            display_list: Vec::new(),
        }
    }
}

struct Object {
    id: u16,
    /// Display nodes of this object, newest first.
    display_list: Vec<usize>,
}

#[derive(Clone, Copy)]
struct Display {
    object_id: u16,
    region_id: u8,
    x: u32,
    y: u32,
}

#[derive(Clone, Copy)]
struct PageRegion {
    region_id: u8,
    x: u32,
    y: u32,
}

struct Definition {
    width: u32,
    height: u32,
    version: i32,
    x: u32,
    y: u32,
}

/// DVB subtitle decoder state for one subtitle stream.
pub struct Decoder {
    /// `None` accepts every page, like FFmpeg's default `dvb_substream = -1`.
    composition_id: Option<u16>,
    ancillary_id: Option<u16>,
    version: i32,
    page_time_out: u8,
    regions: Vec<Region>,
    cluts: Vec<Clut>,
    objects: Vec<Object>,
    page: Vec<PageRegion>,
    definition: Option<Definition>,
    /// Display nodes referenced by regions and objects, indexed by handle.
    displays: Vec<Option<Display>>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn dimensions(&self) -> (u32, u32) {
        self.definition
            .as_ref()
            .map_or((720, 576), |d| (d.width, d.height))
    }

    pub fn new() -> Self {
        Self {
            composition_id: None,
            ancillary_id: None,
            version: -1,
            page_time_out: 0,
            regions: Vec::new(),
            cluts: Vec::new(),
            objects: Vec::new(),
            page: Vec::new(),
            definition: None,
            displays: Vec::new(),
        }
    }

    /// Builds a decoder from the DVB subtitle descriptor used as codec
    /// private data: one or more five-byte entries, each with the composition
    /// page id followed by the ancillary page id. Only the first entry is
    /// used, matching FFmpeg's default substream. Malformed data keeps the
    /// accept-all behaviour.
    #[must_use]
    pub fn with_extradata(data: &[u8]) -> Self {
        let mut decoder = Self::new();
        if data.len() >= 4 && (data.len() == 4 || data.len().is_multiple_of(5)) {
            decoder.composition_id = Some(u16::from_be_bytes([data[0], data[1]]));
            decoder.ancillary_id = Some(u16::from_be_bytes([data[2], data[3]]));
        }
        decoder
    }

    /// Restricts the decoder to one page pair. FFmpeg accepts the packet when
    /// either id is unknown, so `None` keeps the accept-all behaviour.
    pub fn set_pages(&mut self, composition: Option<u16>, ancillary: Option<u16>) {
        self.composition_id = composition;
        self.ancillary_id = ancillary;
    }

    /// Decodes one DVB subtitle packet. `pts` is in the stream time base and is
    /// attached to the display set produced by an end-of-display-set segment.
    #[must_use]
    pub fn decode(&mut self, packet: &[u8], pts: i64) -> Option<DisplaySet> {
        // FFmpeg rejects short packets and anything that does not start with
        // the sync byte before it processes a single segment.
        if packet.len() <= 6 || packet[0] != 0x0f {
            return None;
        }
        let mut at = 0;
        let mut got_page = false;
        let mut got_region = false;
        let mut got_object = false;
        let mut got_end = false;
        let mut saved: Option<DisplaySet> = None;
        while packet.len() - at >= 6 && packet[at] == 0x0f {
            let kind = packet[at + 1];
            let page_id = u16::from_be_bytes([packet[at + 2], packet[at + 3]]);
            let length = usize::from(u16::from_be_bytes([packet[at + 4], packet[at + 5]]));
            let start = at + 6;
            if packet.len() - start < length {
                // A truncated segment discards the whole packet in FFmpeg,
                // including any display set already saved from it.
                return None;
            }
            let body = &packet[start..start + length];
            if self.accepts(page_id) {
                let parsed = match kind {
                    PAGE_SEGMENT => {
                        got_page = true;
                        self.parse_page(body)
                    }
                    REGION_SEGMENT => {
                        got_region = true;
                        self.parse_region(body)
                    }
                    CLUT_SEGMENT => self.parse_clut(body),
                    OBJECT_SEGMENT => {
                        got_object = true;
                        self.parse_object(body)
                    }
                    DISPLAY_DEFINITION_SEGMENT => self.parse_definition(body),
                    END_DISPLAY_SEGMENT => {
                        got_end = true;
                        self.end_display(pts, &mut saved)
                    }
                    _ => Ok(()),
                };
                if parsed.is_err() {
                    return None;
                }
            }
            at = start + length;
        }
        // Some streams omit the end segment; FFmpeg emulates one when the
        // packet carried a complete composition.
        if got_page
            && got_region
            && got_object
            && !got_end
            && self.end_display(pts, &mut saved).is_err()
        {
            return None;
        }
        saved
    }

    /// Decodes a packet from the demuxer; a missing PTS becomes zero.
    #[must_use]
    pub fn decode_packet(&mut self, packet: &Packet) -> Option<DisplaySet> {
        self.decode(&packet.data, packet.pts.unwrap_or(0))
    }

    fn accepts(&self, page_id: u16) -> bool {
        match (self.composition_id, self.ancillary_id) {
            (Some(composition), Some(ancillary)) => page_id == composition || page_id == ancillary,
            _ => true,
        }
    }

    fn end_display(&mut self, pts: i64, saved: &mut Option<DisplaySet>) -> Result<(), ()> {
        // FFmpeg refuses a second display set with rectangles in one packet.
        if saved.as_ref().is_some_and(|set| !set.rects.is_empty()) {
            return Err(());
        }
        *saved = Some(self.save(pts));
        Ok(())
    }

    fn parse_page(&mut self, data: &[u8]) -> Result<(), ()> {
        if data.len() < 2 {
            return Err(());
        }
        let version = i32::from((data[1] >> 4) & 15);
        if self.version == version {
            // Same page version: the composition is unchanged, even if the
            // state or timeout bytes differ.
            return Ok(());
        }
        self.page_time_out = data[0];
        self.version = version;
        let state = (data[1] >> 2) & 3;
        if state == 1 || state == 2 {
            self.delete_regions();
            self.objects.clear();
            self.cluts.clear();
        }

        let _ = std::mem::take(&mut self.page);
        let mut next = Vec::new();
        let mut at = 2;
        while at + 5 < data.len() {
            let region_id = data[at];
            // One reserved byte, then the position of the region.
            let x = u32::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
            let y = u32::from(u16::from_be_bytes([data[at + 4], data[at + 5]]));
            at += 6;
            if next
                .iter()
                .any(|entry: &PageRegion| entry.region_id == region_id)
            {
                // FFmpeg stops at a duplicate region and keeps what it has.
                break;
            }
            next.push(PageRegion { region_id, x, y });
        }
        // FFmpeg prepends every entry, so the display list is the reverse of
        // the page composition.
        next.reverse();
        self.page = next;
        Ok(())
    }

    fn parse_region(&mut self, data: &[u8]) -> Result<(), ()> {
        if data.len() < 10 {
            return Err(());
        }
        let id = data[0];
        let index = match self.regions.iter().position(|region| region.id == id) {
            Some(index) => index,
            None => {
                self.regions.push(Region::new(id));
                self.regions.len() - 1
            }
        };
        let fill = data[1] & 0x08 != 0;
        let width = u32::from(u16::from_be_bytes([data[2], data[3]]));
        let height = u32::from(u16::from_be_bytes([data[4], data[5]]));
        let pixels = width as usize * height as usize;
        if width == 0 || height == 0 || pixels > MAX_REGION_PIXELS {
            let region = &mut self.regions[index];
            region.width = 0;
            region.height = 0;
            return Err(());
        }
        let depth = 1u8 << ((data[6] >> 2) & 7);
        let depth = if (2..=8).contains(&depth) { depth } else { 4 };
        let clut = data[7];
        let background = if depth == 8 {
            data[8]
        } else if depth == 4 {
            (data[9] >> 4) & 15
        } else {
            (data[9] >> 2) & 3
        };

        let region = &mut self.regions[index];
        region.width = width;
        region.height = height;
        // A new size clears the old pixels and forces a background fill.
        let fill = if region.pbuf.len() != pixels {
            region.pbuf = vec![0; pixels];
            region.dirty = false;
            true
        } else {
            fill
        };
        region.depth = depth;
        region.clut = clut;
        if fill {
            region.pbuf.fill(background);
        }

        self.delete_region_displays(index);

        let mut at = 10;
        while at + 5 < data.len() {
            let object_id = u16::from_be_bytes([data[at], data[at + 1]]);
            let kind = data[at + 2] >> 6;
            let x = u32::from(u16::from_be_bytes([data[at + 2], data[at + 3]])) & 0x0fff;
            let y = u32::from(u16::from_be_bytes([data[at + 4], data[at + 5]])) & 0x0fff;
            at += 6;
            let object_index = match self
                .objects
                .iter()
                .position(|object| object.id == object_id)
            {
                Some(object_index) => object_index,
                None => {
                    self.objects.push(Object {
                        id: object_id,
                        display_list: Vec::new(),
                    });
                    self.objects.len() - 1
                }
            };
            if x >= width || y >= height {
                // The object exists now, but the packet is rejected.
                return Err(());
            }
            if (kind == 1 || kind == 2) && at + 1 < data.len() {
                // Foreground and background colour entry ids, unused when the
                // object carries pixel data.
                at += 2;
            }
            let handle = self.displays.len();
            self.displays.push(Some(Display {
                object_id,
                region_id: id,
                // Display positions are relative to the region, then offset by
                // the display definition when saved.
                x,
                y,
            }));
            self.regions[index].display_list.insert(0, handle);
            self.objects[object_index].display_list.insert(0, handle);
        }
        Ok(())
    }

    fn parse_clut(&mut self, data: &[u8]) -> Result<(), ()> {
        if data.len() < 2 {
            return Ok(());
        }
        let id = data[0];
        let version = i32::from((data[1] >> 4) & 15);
        let index = match self.cluts.iter().position(|clut| clut.id == id) {
            Some(index) => index,
            None => {
                self.cluts.push(Clut::default_with_id(id));
                self.cluts.len() - 1
            }
        };
        if self.cluts[index].version == version {
            return Ok(());
        }
        self.cluts[index].version = version;

        let mut at = 2;
        while at + 4 < data.len() {
            let entry_id = data[at] as usize;
            let depth = data[at + 1] & 0xe0;
            let full_range = data[at + 1] & 1 != 0;
            at += 2;
            let (y, cr, cb, alpha) = if full_range {
                if at + 4 > data.len() {
                    break;
                }
                let values = (data[at], data[at + 1], data[at + 2], data[at + 3]);
                at += 4;
                values
            } else {
                if at + 2 > data.len() {
                    break;
                }
                let y = data[at] & 0xfc;
                let cr = (((data[at] & 3) << 2) | ((data[at + 1] >> 6) & 3)) << 4;
                let cb = (data[at + 1] << 2) & 0xf0;
                let alpha = (data[at + 1] << 6) & 0xc0;
                at += 2;
                (y, cr, cb, alpha)
            };
            let alpha = if y == 0 { 0xff } else { alpha };
            let color = yuv_to_rgba(y, cb, cr, 255 - alpha);
            let clut = &mut self.cluts[index];
            if depth & 0x80 != 0 && entry_id < 4 {
                clut.clut4[entry_id] = color;
            }
            if depth & 0x40 != 0 && entry_id < 16 {
                clut.clut16[entry_id] = color;
            }
            if depth & 0x20 != 0 {
                clut.clut256[entry_id] = color;
            }
        }
        Ok(())
    }

    fn parse_object(&mut self, data: &[u8]) -> Result<(), ()> {
        if data.len() < 3 {
            return Err(());
        }
        let id = u16::from_be_bytes([data[0], data[1]]);
        let Some(object_index) = self.objects.iter().position(|object| object.id == id) else {
            return Err(());
        };
        let coding = (data[2] >> 2) & 3;
        let non_modifying = (data[2] >> 1) & 1 != 0;
        if coding != 0 {
            // Character-coded and progressive objects are not supported by
            // FFmpeg's decoder either; the packet is rejected.
            return Err(());
        }
        if data.len() < 7 {
            return Err(());
        }
        let top = usize::from(u16::from_be_bytes([data[3], data[4]]));
        let bottom = usize::from(u16::from_be_bytes([data[5], data[6]]));
        if top.saturating_add(bottom) > data.len() - 7 {
            return Err(());
        }
        let top_data = &data[7..7 + top];
        let bottom_data = if bottom > 0 {
            &data[7 + top..7 + top + bottom]
        } else {
            // FFmpeg decodes the top field a second time, one line lower.
            top_data
        };
        for d_idx in 0..self.objects[object_index].display_list.len() {
            let handle = self.objects[object_index].display_list[d_idx];
            let Some(display) = self.displays.get(handle).and_then(|display| *display) else {
                continue;
            };
            self.parse_pixel_block(&display, top_data, 0, non_modifying);
            self.parse_pixel_block(&display, bottom_data, 1, non_modifying);
        }
        Ok(())
    }

    fn parse_pixel_block(
        &mut self,
        display: &Display,
        data: &[u8],
        top_bottom: u32,
        non_modifying: bool,
    ) {
        let Some(index) = self
            .regions
            .iter()
            .position(|region| region.id == display.region_id)
        else {
            return;
        };
        let width = self.regions[index].width as usize;
        let height = self.regions[index].height as usize;
        self.regions[index].dirty = true;
        let mut x_pos = display.x as usize;
        let mut y_pos = display.y as usize + top_bottom as usize;
        let mut at = 0;
        // The map tables start from the spec defaults for every pixel block.
        let mut map2to4 = [0x0u8, 0x7, 0x8, 0xf];
        let mut map2to8 = [0x00u8, 0x77, 0x88, 0xff];
        let mut map4to8 = [
            0x00u8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        while at < data.len() {
            let marker = data[at];
            // A new line marker is exempt from the horizontal check.
            if (marker != 0xf0 && x_pos >= width) || y_pos >= height {
                return;
            }
            at += 1;
            match marker {
                0x10 => {
                    let map = match self.regions[index].depth {
                        8 => Some(&map2to8),
                        4 => Some(&map2to4),
                        _ => None,
                    };
                    let base = y_pos * width;
                    let region = &mut self.regions[index];
                    let (pixels, used) = read_2bit(
                        &mut region.pbuf,
                        base,
                        width,
                        x_pos,
                        &data[at..],
                        non_modifying,
                        map.copied(),
                    );
                    x_pos = pixels;
                    at += used;
                }
                0x11 => {
                    if self.regions[index].depth < 4 {
                        return;
                    }
                    let map = (self.regions[index].depth == 8).then_some(map4to8);
                    let base = y_pos * width;
                    let region = &mut self.regions[index];
                    let (pixels, used) = read_4bit(
                        &mut region.pbuf,
                        base,
                        width,
                        x_pos,
                        &data[at..],
                        non_modifying,
                        map,
                    );
                    x_pos = pixels;
                    at += used;
                }
                0x12 => {
                    if self.regions[index].depth < 8 {
                        return;
                    }
                    let base = y_pos * width;
                    let region = &mut self.regions[index];
                    let (pixels, used) = read_8bit(
                        &mut region.pbuf,
                        base,
                        width,
                        x_pos,
                        &data[at..],
                        non_modifying,
                    );
                    x_pos = pixels;
                    at += used;
                }
                0x20 => {
                    if at + 2 > data.len() {
                        break;
                    }
                    map2to4 = [
                        data[at] >> 4,
                        data[at] & 0xf,
                        data[at + 1] >> 4,
                        data[at + 1] & 0xf,
                    ];
                    at += 2;
                }
                0x21 => {
                    if at + 4 > data.len() {
                        break;
                    }
                    map2to8.copy_from_slice(&data[at..at + 4]);
                    at += 4;
                }
                0x22 => {
                    if at + 16 > data.len() {
                        break;
                    }
                    map4to8.copy_from_slice(&data[at..at + 16]);
                    at += 16;
                }
                0xf0 => {
                    x_pos = display.x as usize;
                    y_pos += 2;
                }
                _ => {}
            }
        }
        // A new pixel block invalidates the computed palette of the region.
        self.regions[index].has_computed_clut = false;
    }

    fn parse_definition(&mut self, data: &[u8]) -> Result<(), ()> {
        if data.len() < 5 {
            return Err(());
        }
        let version = i32::from(data[0] >> 4);
        if self
            .definition
            .as_ref()
            .is_some_and(|definition| definition.version == version)
        {
            return Ok(());
        }
        let mut x = 0;
        let mut y = 0;
        if data[0] & 0x08 != 0 {
            if data.len() < 13 {
                return Err(());
            }
            // Display width and height come first, then the window bounds.
            x = u32::from(u16::from_be_bytes([data[5], data[6]]));
            y = u32::from(u16::from_be_bytes([data[9], data[10]]));
        }
        self.definition = Some(Definition {
            version,
            x,
            y,
            width: u32::from(u16::from_be_bytes([data[1], data[2]])) + 1,
            height: u32::from(u16::from_be_bytes([data[3], data[4]])) + 1,
        });
        Ok(())
    }

    fn delete_region_displays(&mut self, index: usize) {
        let handles = std::mem::take(&mut self.regions[index].display_list);
        for handle in handles {
            let Some(display) = self.displays.get_mut(handle).and_then(Option::take) else {
                continue;
            };
            let Some(object_index) = self
                .objects
                .iter()
                .position(|object| object.id == display.object_id)
            else {
                continue;
            };
            self.objects[object_index]
                .display_list
                .retain(|&other| other != handle);
            if self.objects[object_index].display_list.is_empty() {
                self.objects.remove(object_index);
            }
        }
    }

    fn delete_regions(&mut self) {
        for index in 0..self.regions.len() {
            self.delete_region_displays(index);
        }
        self.regions.clear();
    }

    fn save(&mut self, pts: i64) -> DisplaySet {
        let (offset_x, offset_y) = self
            .definition
            .as_ref()
            .map_or((0, 0), |definition| (definition.x, definition.y));
        let mut rects = Vec::new();
        let mut total = 0usize;
        for page_idx in 0..self.page.len() {
            let entry = self.page[page_idx];
            let Some(index) = self
                .regions
                .iter()
                .position(|region| region.id == entry.region_id)
            else {
                continue;
            };
            if !self.regions[index].dirty {
                continue;
            }
            let width = self.regions[index].width as usize;
            let height = self.regions[index].height as usize;
            let pixels = width.saturating_mul(height);
            if total.saturating_add(pixels.saturating_mul(4)) > MAX_DISPLAY_RGBA {
                continue;
            }
            let depth = self.regions[index].depth;
            let clut_id = self.regions[index].clut;
            let clut_index = self.cluts.iter().position(|clut| clut.id == clut_id);
            let mut palette = [0u32; 256];
            if let Some(clut_index) = clut_index {
                let clut = &self.cluts[clut_index];
                match depth {
                    2 => palette[..4].copy_from_slice(&clut.clut4),
                    8 => palette.copy_from_slice(&clut.clut256),
                    _ => palette[..16].copy_from_slice(&clut.clut16),
                }
            } else {
                // No CLUT for this region: FFmpeg computes a greyscale palette
                // from the pixel indices, once per pixel block.
                let region = &mut self.regions[index];
                if !region.has_computed_clut {
                    compute_default_clut(
                        &region.pbuf,
                        region.width as usize,
                        region.height as usize,
                        &mut region.computed_clut,
                    );
                    region.has_computed_clut = true;
                }
                palette.copy_from_slice(&region.computed_clut);
            }
            let mut clut_rgba = [[0u8; 4]; 256];
            for (slot, &color) in clut_rgba.iter_mut().zip(&palette) {
                *slot = [
                    (color >> 16) as u8,
                    (color >> 8) as u8,
                    color as u8,
                    (color >> 24) as u8,
                ];
            }
            let region = &self.regions[index];
            let mut rgba = vec![0u8; pixels * 4];
            let valid = pixels.min(region.pbuf.len());
            for (&color_index, pixel) in region.pbuf[..valid]
                .iter()
                .zip(rgba[..valid * 4].as_chunks_mut::<4>().0)
            {
                *pixel = clut_rgba[usize::from(color_index)];
            }
            if valid < pixels {
                let fallback = clut_rgba[0];
                for pixel in rgba[valid * 4..].as_chunks_mut::<4>().0 {
                    *pixel = fallback;
                }
            }
            total += pixels * 4;
            rects.push(Rect {
                x: entry.x + offset_x,
                y: entry.y + offset_y,
                width: region.width,
                height: region.height,
                rgba,
                forced: false,
            });
        }
        DisplaySet {
            pts,
            page_time_out: self.page_time_out,
            rects,
        }
    }
}

/// FFmpeg's `compute_default_clut`: ranks the palette indices by how often
/// they touch a different neighbour, then assigns a green-tinted greyscale.
fn compute_default_clut(pbuf: &[u8], width: usize, height: usize, clut: &mut [u32; 256]) {
    let mut list = [0u8; 256];
    let mut list_inverse = [0u8; 256];
    let mut count = [0i32; 256];
    let mut count2 = vec![[0i32; 256]; 257];

    for y in 0..height {
        for x in 0..width {
            let v = i32::from(pbuf[x + y * width]) + 1;
            let vl = if x > 0 {
                i32::from(pbuf[x - 1 + y * width]) + 1
            } else {
                0
            };
            let vr = if x + 1 < width {
                i32::from(pbuf[x + 1 + y * width]) + 1
            } else {
                0
            };
            let vt = if y > 0 {
                i32::from(pbuf[x + (y - 1) * width]) + 1
            } else {
                0
            };
            let vb = if y + 1 < height {
                i32::from(pbuf[x + (y + 1) * width]) + 1
            } else {
                0
            };
            if v != vl || v != vr || v != vt || v != vb {
                count[(v - 1) as usize] += 1;
            }
            count2[vl as usize][(v - 1) as usize] += 1;
            count2[vr as usize][(v - 1) as usize] += 1;
            count2[vt as usize][(v - 1) as usize] += 1;
            count2[vb as usize][(v - 1) as usize] += 1;
        }
    }
    for i in 0..256 {
        count2[i + 1][i] = 0;
    }

    let mut used = 0usize;
    while used < 256 {
        let mut best_score = 0i32;
        let mut best_value = 0usize;
        for value in 0..256 {
            if list[value] != 0 {
                continue;
            }
            let mut score = count2[0][value];
            for other in 0..256 {
                score += i32::from(list[other]) * count2[other + 1][value];
            }
            if score != 0 {
                let weighted = 1024 * score / count[value];
                if weighted > best_score {
                    best_score = weighted;
                    best_value = value;
                }
            }
        }
        if best_score == 0 {
            break;
        }
        list[best_value] = 1;
        list_inverse[used] = best_value as u8;
        used += 1;
    }

    let count = used.saturating_sub(1).max(1) as i32;
    let mut index = used as i32 - 1;
    while index >= 0 {
        let value = index * 255 / count;
        clut[usize::from(list_inverse[index as usize])] = rgba(
            (value / 2) as u32,
            value as u32,
            (value / 2) as u32,
            value as u32,
        );
        index -= 1;
    }
}

fn rgba(r: u32, g: u32, b: u32, a: u32) -> u32 {
    (a << 24) | (r << 16) | (g << 8) | b
}

/// FFmpeg's `YUV_TO_RGB1_CCIR`/`YUV_TO_RGB2_CCIR` with the `ff_crop_tab` clamp.
fn yuv_to_rgba(y: u8, cb: u8, cr: u8, alpha: u8) -> u32 {
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    let r_add = FIX_R * cr + ONE_HALF;
    let g_add = -FIX_G_CB * cb - FIX_G_CR * cr + ONE_HALF;
    let b_add = FIX_B * cb + ONE_HALF;
    let luma = (i32::from(y) - 16) * FIX_255_219;
    let r = clamp((luma + r_add) >> SCALEBITS);
    let g = clamp((luma + g_add) >> SCALEBITS);
    let b = clamp((luma + b_add) >> SCALEBITS);
    rgba(r, g, b, u32::from(alpha))
}

fn clamp(value: i32) -> u32 {
    value.clamp(0, 255) as u32
}

struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn read(&mut self, count: u32) -> u32 {
        let mut remaining = count as usize;
        let mut value = 0u32;
        while remaining > 0 {
            let byte = self.bit / 8;
            let offset = self.bit % 8;
            if byte >= self.data.len() {
                // The safe bit reader in FFmpeg returns zero past the end.
                self.bit += remaining * 8;
                break;
            }
            let take = remaining.min(8 - offset);
            let shift = 8 - offset - take;
            let mask = (1u32 << take) - 1;
            value = (value << take) | ((u32::from(self.data[byte]) >> shift) & mask);
            self.bit += take;
            remaining -= take;
        }
        value
    }

    fn consumed(&self) -> usize {
        self.bit.div_ceil(8)
    }
}

fn write(pbuf: &mut [u8], at: usize, value: u8) {
    if let Some(slot) = pbuf.get_mut(at) {
        *slot = value;
    }
}

/// FFmpeg's `dvbsub_read_2bit_string`.
fn read_2bit(
    pbuf: &mut [u8],
    base: usize,
    width: usize,
    x_pos: usize,
    data: &[u8],
    non_modifying: bool,
    map: Option<[u8; 4]>,
) -> (usize, usize) {
    let mut bits = Bits::new(data);
    let mut pixels = x_pos;
    let mut destination = base + x_pos;
    while bits.bit < data.len() * 8 && pixels < width {
        let value = bits.read(2) as usize;
        if value != 0 {
            if !non_modifying || value != 1 {
                write(pbuf, destination, map.map_or(value as u8, |map| map[value]));
            }
            destination += 1;
            pixels += 1;
        } else if bits.read(1) == 1 {
            let run = bits.read(3) as usize + 3;
            let value = bits.read(2) as usize;
            if non_modifying && value == 1 {
                let step = run.min(width - pixels);
                destination = destination.saturating_add(step);
                pixels = pixels.saturating_add(step);
            } else {
                let color = map.map_or(value as u8, |map| map[value]);
                for _ in 0..run {
                    if pixels >= width {
                        break;
                    }
                    write(pbuf, destination, color);
                    destination += 1;
                    pixels += 1;
                }
            }
        } else if bits.read(1) == 0 {
            match bits.read(2) {
                2 => {
                    let run = bits.read(4) as usize + 12;
                    let value = bits.read(2) as usize;
                    if non_modifying && value == 1 {
                        let step = run.min(width - pixels);
                        destination = destination.saturating_add(step);
                        pixels = pixels.saturating_add(step);
                    } else {
                        let color = map.map_or(value as u8, |map| map[value]);
                        for _ in 0..run {
                            if pixels >= width {
                                break;
                            }
                            write(pbuf, destination, color);
                            destination += 1;
                            pixels += 1;
                        }
                    }
                }
                3 => {
                    let run = bits.read(8) as usize + 29;
                    let value = bits.read(2) as usize;
                    if non_modifying && value == 1 {
                        let step = run.min(width - pixels);
                        destination = destination.saturating_add(step);
                        pixels = pixels.saturating_add(step);
                    } else {
                        let color = map.map_or(value as u8, |map| map[value]);
                        for _ in 0..run {
                            if pixels >= width {
                                break;
                            }
                            write(pbuf, destination, color);
                            destination += 1;
                            pixels += 1;
                        }
                    }
                }
                1 => {
                    let color = map.map_or(0, |map| map[0]);
                    for _ in 0..2 {
                        if pixels >= width {
                            break;
                        }
                        write(pbuf, destination, color);
                        destination += 1;
                        pixels += 1;
                    }
                }
                _ => {
                    // End of the string: byte-align the reader and return.
                    let consumed = bits.consumed();
                    return (pixels, consumed);
                }
            }
        } else {
            let color = map.map_or(0, |map| map[0]);
            write(pbuf, destination, color);
            destination += 1;
            pixels += 1;
        }
    }
    let _ = bits.read(6);
    (pixels, bits.consumed())
}

/// FFmpeg's `dvbsub_read_4bit_string`.
fn read_4bit(
    pbuf: &mut [u8],
    base: usize,
    width: usize,
    x_pos: usize,
    data: &[u8],
    non_modifying: bool,
    map: Option<[u8; 16]>,
) -> (usize, usize) {
    let mut bits = Bits::new(data);
    let mut pixels = x_pos;
    let mut destination = base + x_pos;
    while bits.bit < data.len() * 8 && pixels < width {
        let value = bits.read(4) as usize;
        if value != 0 {
            if !non_modifying || value != 1 {
                write(pbuf, destination, map.map_or(value as u8, |map| map[value]));
            }
            destination += 1;
            pixels += 1;
        } else if bits.read(1) == 0 {
            let run = bits.read(3) as usize;
            if run == 0 {
                let consumed = bits.consumed();
                return (pixels, consumed);
            }
            let color = map.map_or(0, |map| map[0]);
            for _ in 0..run + 2 {
                if pixels >= width {
                    break;
                }
                write(pbuf, destination, color);
                destination += 1;
                pixels += 1;
            }
        } else if bits.read(1) == 0 {
            let run = bits.read(2) as usize + 4;
            let value = bits.read(4) as usize;
            if non_modifying && value == 1 {
                let step = run.min(width - pixels);
                destination = destination.saturating_add(step);
                pixels = pixels.saturating_add(step);
            } else {
                let color = map.map_or(value as u8, |map| map[value]);
                for _ in 0..run {
                    if pixels >= width {
                        break;
                    }
                    write(pbuf, destination, color);
                    destination += 1;
                    pixels += 1;
                }
            }
        } else {
            match bits.read(2) {
                2 => {
                    let run = bits.read(4) as usize + 9;
                    let value = bits.read(4) as usize;
                    if non_modifying && value == 1 {
                        let step = run.min(width - pixels);
                        destination = destination.saturating_add(step);
                        pixels = pixels.saturating_add(step);
                    } else {
                        let color = map.map_or(value as u8, |map| map[value]);
                        for _ in 0..run {
                            if pixels >= width {
                                break;
                            }
                            write(pbuf, destination, color);
                            destination += 1;
                            pixels += 1;
                        }
                    }
                }
                3 => {
                    let run = bits.read(8) as usize + 25;
                    let value = bits.read(4) as usize;
                    if non_modifying && value == 1 {
                        let step = run.min(width - pixels);
                        destination = destination.saturating_add(step);
                        pixels = pixels.saturating_add(step);
                    } else {
                        let color = map.map_or(value as u8, |map| map[value]);
                        for _ in 0..run {
                            if pixels >= width {
                                break;
                            }
                            write(pbuf, destination, color);
                            destination += 1;
                            pixels += 1;
                        }
                    }
                }
                1 => {
                    let color = map.map_or(0, |map| map[0]);
                    for _ in 0..2 {
                        if pixels >= width {
                            break;
                        }
                        write(pbuf, destination, color);
                        destination += 1;
                        pixels += 1;
                    }
                }
                _ => {
                    let color = map.map_or(0, |map| map[0]);
                    write(pbuf, destination, color);
                    destination += 1;
                    pixels += 1;
                }
            }
        }
    }
    let _ = bits.read(8);
    (pixels, bits.consumed())
}

/// FFmpeg's `dvbsub_read_8bit_string`, including its zero-terminator workaround.
fn read_8bit(
    pbuf: &mut [u8],
    base: usize,
    width: usize,
    x_pos: usize,
    data: &[u8],
    non_modifying: bool,
) -> (usize, usize) {
    let mut pixels = x_pos;
    let mut destination = base + x_pos;
    let mut at = 0usize;
    while at < data.len() && pixels < width {
        let value = data[at];
        at += 1;
        if value != 0 {
            if !non_modifying || value != 1 {
                write(pbuf, destination, value);
            }
            destination += 1;
            pixels += 1;
        } else {
            let next = checked_byte(data, &mut at);
            let run = usize::from(next & 0x7f);
            let value = if next & 0x80 == 0 {
                if run == 0 {
                    return (pixels, at);
                }
                0
            } else {
                checked_byte(data, &mut at)
            };
            if non_modifying && value == 1 {
                let step = run.min(width - pixels);
                destination = destination.saturating_add(step);
                pixels = pixels.saturating_add(step);
            } else {
                for _ in 0..run {
                    if pixels >= width {
                        break;
                    }
                    write(pbuf, destination, value);
                    destination += 1;
                    pixels += 1;
                }
            }
        }
    }
    // Line-overflow byte and the encoder workaround FFmpeg carries.
    let _ = checked_byte(data, &mut at);
    if checked_peek(data, at) == 0 {
        let _ = checked_byte(data, &mut at);
    }
    (pixels, at)
}

/// `bytestream2_get_byte`: zero past the end, without moving the cursor.
fn checked_byte(data: &[u8], at: &mut usize) -> u8 {
    match data.get(*at) {
        Some(&byte) => {
            *at += 1;
            byte
        }
        None => 0,
    }
}

fn checked_peek(data: &[u8], at: usize) -> u8 {
    data.get(at).copied().unwrap_or(0)
}

#[cfg(test)]
mod tests;
