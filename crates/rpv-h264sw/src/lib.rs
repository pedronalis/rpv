#![deny(unsafe_code)]
//! H.264 software video decoding (phase 4): I macroblocks and P/B
//! macroblocks of progressive 4:2:0 streams of 8 or 10 bit depth (High
//! and High 10 profiles, the 8x8 transform included), with both CAVLC
//! and CABAC entropy coding.
//!
//! The decoder reuses the syntax parsing and output ordering of `rpv-h264`
//! and adds pixel reconstruction: I_PCM, Intra_4x4 and Intra_16x16
//! macroblocks, intra chroma prediction, P and B slices with motion
//! prediction, P_Skip, spatial and temporal B_Direct, weighted
//! prediction, dequantisation with SPS/PPS scaling matrices, the integer
//! 4x4 transform with the Hadamard DC of Intra_16x16 and chroma DC, the
//! 8x8 transform of Intra_8x8 and inter macroblocks, and the complete
//! deblocking filter. Output is 4:2:0 at the coded bit depth (`yuv420p`
//! or `yuv420p10le`).

mod cabac;
mod cabac_tables;
mod cavlc;
mod cavlc_tables;
mod deblock;
mod entropy;
mod inter;
mod intra;
mod mc;
mod picture;
mod refs;
mod simd;
mod transform;

use rpv_core::Result;
use rpv_core::{ColorInfo, Error, PixelFormat, Plane, VideoDecoder, VideoFrame};
use rpv_h264::syntax::{Pps, PredWeights, Sps};
use rpv_h264::{Event, Params, Parser, Picture as ParserPicture};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

fn unsupported(s: &str) -> Error {
    Error::Unsupported(format!("H.264 software: {s}"))
}

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 software: {s}"))
}

const MAX_CODED_PIXELS: u64 = 4096 * 4096;
const MAX_RECONSTRUCTION_BYTES: usize = 384 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 128 * 1024 * 1024;
const MAX_OUTPUT_FRAMES: usize = 64;
const MAX_SLICES: usize = 4096;

/// SubWidthC and SubHeightC of the supported chroma formats (Table 6-1).
fn chroma_subsampling(sps: &Sps) -> (u64, u64) {
    match sps.chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    }
}

fn output_bytes(sps: &Sps) -> Result<usize> {
    let (w, h) = (u64::from(sps.width), u64::from(sps.height));
    let (sx, sy) = chroma_subsampling(sps);
    let samples = w
        .checked_mul(h)
        .and_then(|l| {
            w.div_ceil(sx)
                .checked_mul(h.div_ceil(sy))
                .and_then(|c| l.checked_add(c * 2))
        })
        .and_then(|n| n.checked_mul(u64::from(sps.depth_luma.div_ceil(8))))
        .ok_or_else(|| unsupported("output size overflow"))?;
    usize::try_from(samples).map_err(|_| unsupported("output size overflow"))
}

fn picture_storage_budget(sps: &Sps, slices: usize) -> Result<usize> {
    let frame_height_mbs = u64::from(sps.height_map_units) * if sps.frame_only { 1 } else { 2 };
    let mbs = u64::from(sps.width_mbs) * frame_height_mbs;
    if mbs == 0 || mbs > MAX_CODED_PIXELS / 256 || slices > MAX_SLICES {
        return Err(unsupported("coded geometry/slice count exceeds CPU budget"));
    }
    // Includes temporary reconstruction, retained motion and lists, and
    // per-macroblock slice state. All products follow the bounded MB count.
    let per_mb = (match sps.chroma {
        1 => 768,
        2 => 1024,
        _ => 1536,
    }) + 16 * std::mem::size_of::<picture::Motion>()
        + 16 * std::mem::size_of::<[[u8; 2]; 2]>()
        + std::mem::size_of::<picture::MbState>()
        + std::mem::size_of::<u16>();
    Ok(mbs as usize * per_mb + slices * (128 + std::mem::size_of::<picture::SliceParams>()))
}

fn prune_obsolete_missing(events: &mut Vec<Event>) {
    // Start with every final DPB slot potentially needed by the next packet.
    // Walk lifetimes backwards: a Free separates generations of that slot.
    let mut needed = [true; 256];
    let mut keep = vec![true; events.len()];
    for (i, event) in events.iter().enumerate().rev() {
        match event {
            Event::Free { slot } => needed[*slot as usize] = false,
            Event::Output { slot, .. } => needed[*slot as usize] = true,
            Event::Decode(pic) => {
                keep[i] = !pic.missing || needed[pic.slot as usize];
                needed[pic.slot as usize] = false;
                if keep[i] {
                    for (slot, _) in &pic.references {
                        needed[*slot as usize] = true;
                    }
                }
            }
            Event::Params(_) => {}
        }
    }
    let mut index = 0;
    events.retain(|_| {
        let retain = keep[index];
        index += 1;
        retain
    });
}

/// One published macroblock row of a decoded picture: its deblocked
/// samples (16 luma rows, the chroma rows of one macroblock row), the
/// per 4x4 block motion data and the slice index of its macroblocks.
enum BandPlanes {
    U8([Box<[u8]>; 3]),
    U16([Box<[u16]>; 3]),
}

struct Band {
    planes: BandPlanes,
    motion: Box<[picture::Motion]>,
    mb_slice: Box<[u16]>,
    mb_field: Box<[bool]>,
}

enum WholePlanes {
    U8([Vec<u8>; 3]),
    U16(picture::Planes),
}

/// A whole reconstructed picture, moved in without a copy.
struct Whole {
    planes: WholePlanes,
    motion: Vec<picture::Motion>,
    mb_slice: Vec<u16>,
    mb_field: Vec<bool>,
}

/// A reconstructed picture, shared between its decoding job and the
/// pictures that reference it. Once another picture waits for its rows
/// while it is being decoded, macroblock rows are published top to bottom
/// as copied bands once final (deblocked, including the bottom samples the
/// next row's filter changes), so later pictures can predict from the top
/// of a reference while its bottom is still being decoded. When nothing
/// waited before it completed (always with one thread), the finished
/// picture moves in whole instead and no row is copied. Published rows
/// never change. B_Direct of later pictures reads the motion data and the
/// reference list identities as the colocated picture.
pub(crate) struct Decoded {
    metadata: rpv_core::VideoMetadata,
    stride: usize,
    chroma_stride: usize,
    width_mbs: usize,
    height_mbs: usize,
    /// Chroma sample rows per macroblock row: 8, or 16 for 4:2:2/4:4:4.
    chroma_mb_height: usize,
    /// True when both luma and chroma are 8-bit and stored as packed `u8` in the DPB.
    is_u8: bool,
    /// True when this decoded picture is a single field (PAFF).
    coded_as_field: bool,
    /// True when this decoded picture uses MBAFF macroblock pairs.
    mbaff: bool,
    /// True when `coded_as_field` is true and this is the bottom field.
    #[allow(dead_code)]
    bottom_field: bool,
    /// Per slice of the picture: the packed `(slot << 2) | parity` identity
    /// (`u16::MAX` for none) of its list 0 and list 1 entries.
    lists: [Vec<[u16; 32]>; 2],
    bands: Vec<OnceLock<Band>>,
    /// The complete picture when it was published whole (then `bands` stay
    /// empty).
    whole: OnceLock<Whole>,
    /// A picture waited for rows of this one before it was complete: the
    /// decoding job publishes bands from then on.
    wanted: AtomicBool,
    /// Takes the sample planes of a whole picture back when it is dropped.
    pool: Option<Arc<picture::PlanePool>>,
    /// Per-macroblock (16x16) luma quantizer map captured during decode.
    block_qp: OnceLock<Arc<rpv_core::BlockQpMap>>,
    /// Number of published rows; rows are published in order.
    published: AtomicUsize,
    /// The decode stopped before publishing every row.
    failed: AtomicBool,
    lock: Mutex<()>,
    progress: Condvar,
}

impl Decoded {
    fn new(
        sps: &Sps,
        metadata: rpv_core::VideoMetadata,
        field_pic: bool,
        bottom_field: bool,
        lists: [Vec<[u16; 32]>; 2],
    ) -> Self {
        let width_mbs = sps.width_mbs as usize;
        let height_mbs =
            sps.height_map_units as usize * if sps.frame_only || field_pic { 1 } else { 2 };
        let stride = width_mbs * 16;
        Self {
            metadata,
            stride,
            chroma_stride: if sps.chroma == 3 { stride } else { stride / 2 },
            width_mbs,
            height_mbs,
            chroma_mb_height: if sps.chroma == 1 { 8 } else { 16 },
            is_u8: sps.depth_luma == 8 && sps.depth_chroma == 8,
            coded_as_field: field_pic,
            mbaff: sps.mbaff && !field_pic,
            bottom_field,
            lists,
            bands: (0..height_mbs).map(|_| OnceLock::new()).collect(),
            whole: OnceLock::new(),
            wanted: AtomicBool::new(false),
            pool: None,
            block_qp: OnceLock::new(),
            published: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
            lock: Mutex::new(()),
            progress: Condvar::new(),
        }
    }

    pub(crate) fn height_mbs(&self) -> usize {
        self.height_mbs
    }

    /// Non-existing pictures of frame number gaps: gray fill, matching the
    /// concealment of the software oracle without a prior reference, and
    /// zeroed motion data (every block of the concealed picture seems to
    /// reference index zero).
    fn gray(sps: &Sps, metadata: rpv_core::VideoMetadata, slices: usize) -> Self {
        let decoded = Self::new(
            sps,
            metadata,
            false,
            false,
            [vec![[u16::MAX; 32]; slices], vec![[u16::MAX; 32]; slices]],
        );
        if decoded.is_u8 {
            let gray = 1u8 << (sps.depth_luma - 1);
            for row in 0..decoded.height_mbs {
                decoded.publish(
                    row,
                    Band {
                        planes: BandPlanes::U8([
                            vec![gray; decoded.stride * 16].into(),
                            vec![gray; decoded.chroma_stride * decoded.chroma_mb_height].into(),
                            vec![gray; decoded.chroma_stride * decoded.chroma_mb_height].into(),
                        ]),
                        motion: vec![picture::Motion::default(); decoded.width_mbs * 16].into(),
                        mb_slice: vec![0; decoded.width_mbs].into(),
                        mb_field: vec![false; decoded.width_mbs].into(),
                    },
                );
            }
        } else {
            let gray = 1u16 << (sps.depth_luma - 1);
            for row in 0..decoded.height_mbs {
                decoded.publish(
                    row,
                    Band {
                        planes: BandPlanes::U16([
                            vec![gray; decoded.stride * 16].into(),
                            vec![gray; decoded.chroma_stride * decoded.chroma_mb_height].into(),
                            vec![gray; decoded.chroma_stride * decoded.chroma_mb_height].into(),
                        ]),
                        motion: vec![picture::Motion::default(); decoded.width_mbs * 16].into(),
                        mb_slice: vec![0; decoded.width_mbs].into(),
                        mb_field: vec![false; decoded.width_mbs].into(),
                    },
                );
            }
        }
        decoded
    }

    /// A complete picture from contiguous planes (tests).
    #[cfg(test)]
    fn from_planes(sps: &Sps, luma: &[u16], cb: &[u16], cr: &[u16]) -> Self {
        let mut decoded = Self::new(
            sps,
            metadata_of(sps, Default::default()),
            false,
            false,
            [Vec::new(), Vec::new()],
        );
        decoded.is_u8 = decoded.is_u8 && luma.iter().chain(cb).chain(cr).all(|&v| v <= 255);
        let (s, cs, ch, w) = (
            decoded.stride,
            decoded.chroma_stride,
            decoded.chroma_mb_height,
            decoded.width_mbs,
        );
        for r in 0..decoded.height_mbs {
            let planes = if decoded.is_u8 {
                BandPlanes::U8([
                    pack_u8_box(&luma[r * 16 * s..(r + 1) * 16 * s]),
                    pack_u8_box(&cb[r * ch * cs..(r + 1) * ch * cs]),
                    pack_u8_box(&cr[r * ch * cs..(r + 1) * ch * cs]),
                ])
            } else {
                BandPlanes::U16([
                    luma[r * 16 * s..(r + 1) * 16 * s].into(),
                    cb[r * ch * cs..(r + 1) * ch * cs].into(),
                    cr[r * ch * cs..(r + 1) * ch * cs].into(),
                ])
            };
            decoded.publish(
                r,
                Band {
                    planes,
                    motion: vec![picture::Motion::default(); w * 16].into(),
                    mb_slice: vec![0; w].into(),
                    mb_field: vec![false; w].into(),
                },
            );
        }
        decoded
    }

    fn storage_bytes(&self) -> usize {
        let mbs = self.width_mbs * self.height_mbs;
        let sample_bytes = if self.is_u8 { 1 } else { 2 };
        (self.stride * 16 + 2 * self.chroma_stride * self.chroma_mb_height)
            * self.height_mbs
            * sample_bytes
            + mbs * 16 * std::mem::size_of::<picture::Motion>()
            + mbs * 2
            + (self.lists[0].capacity() + self.lists[1].capacity()) * 64
    }

    #[inline(always)]
    pub(crate) fn is_u8(&self) -> bool {
        self.is_u8
    }

    #[cold]
    fn whole(&self) -> &Whole {
        self.whole
            .get()
            .expect("macroblock row read before it was published")
    }

    /// Sample row `y` of plane `p` (0 luma, 1 Cb, 2 Cr), from column 0 to
    /// the coded width. The caller has waited for the row.
    #[inline]
    pub(crate) fn row(&self, p: usize, y: usize) -> mc::SampleSlice<'_> {
        let (shift, stride) = self.band_geometry(p);
        let at = (y & ((1 << shift) - 1)) * stride;
        match self.band_plane(p, y >> shift) {
            mc::SampleSlice::U8(b) => mc::SampleSlice::U8(&b[at..at + stride]),
            mc::SampleSlice::U16(b) => mc::SampleSlice::U16(&b[at..at + stride]),
        }
    }

    /// The published band `band` of plane `p`: `1 << shift` rows of `stride` samples each, with
    /// `(shift, stride)` from [`Self::band_geometry`]. The caller has waited for the row.
    #[inline]
    pub(crate) fn band_plane(&self, p: usize, band: usize) -> mc::SampleSlice<'_> {
        match self.bands[band].get() {
            Some(b) => match &b.planes {
                BandPlanes::U8(planes) => mc::SampleSlice::U8(&planes[p]),
                BandPlanes::U16(planes) => mc::SampleSlice::U16(&planes[p]),
            },
            None => {
                let (shift, stride) = self.band_geometry(p);
                let len = stride << shift;
                let start = band * len;
                match &self.whole().planes {
                    WholePlanes::U8(planes) => mc::SampleSlice::U8(&planes[p][start..start + len]),
                    WholePlanes::U16(planes) => {
                        mc::SampleSlice::U16(&planes[p][start..start + len])
                    }
                }
            }
        }
    }

    /// [`Self::band_plane`] without waiting: `None` while the band is not published.
    #[inline]
    pub(crate) fn band_plane_if_published(
        &self,
        p: usize,
        band: usize,
    ) -> Option<mc::SampleSlice<'_>> {
        let band = self.bands.get(band)?.get()?;
        Some(match &band.planes {
            BandPlanes::U8(planes) => mc::SampleSlice::U8(&planes[p]),
            BandPlanes::U16(planes) => mc::SampleSlice::U16(&planes[p]),
        })
    }

    /// Log2 of the rows per band and the row stride of plane `p`.
    #[inline]
    pub(crate) fn band_geometry(&self, p: usize) -> (u32, usize) {
        if p == 0 {
            (4, self.stride)
        } else {
            (self.chroma_mb_height.trailing_zeros(), self.chroma_stride)
        }
    }

    /// Log2 of the chroma sample rows per macroblock row.
    pub(crate) fn chroma_mb_shift(&self) -> u32 {
        self.chroma_mb_height.trailing_zeros()
    }

    /// The 16 motion entries of macroblock `mb`, which must be published.
    pub(crate) fn mb_motion(&self, mb: usize) -> &[picture::Motion] {
        match self.bands[mb / self.width_mbs].get() {
            Some(band) => {
                let x = mb % self.width_mbs;
                &band.motion[x * 16..x * 16 + 16]
            }
            None => &self.whole().motion[mb * 16..mb * 16 + 16],
        }
    }

    /// Slice index of macroblock `mb`, `None` outside the picture.
    pub(crate) fn mb_slice(&self, mb: usize) -> Option<u16> {
        (mb < self.width_mbs * self.height_mbs).then(|| {
            match self.bands[mb / self.width_mbs].get() {
                Some(band) => band.mb_slice[mb % self.width_mbs],
                None => self.whole().mb_slice[mb],
            }
        })
    }

    /// Whether macroblock `mb` was coded in field mode (for MBAFF colocated reads).
    pub(crate) fn mb_field(&self, mb: usize) -> bool {
        if mb >= self.width_mbs * self.height_mbs {
            return false;
        }
        match self.bands[mb / self.width_mbs].get() {
            Some(band) => band.mb_field[mb % self.width_mbs],
            None => self.whole().mb_field[mb],
        }
    }

    /// Blocks until macroblock rows `0..rows` are published; fails when the
    /// picture's decode stopped first.
    #[inline]
    pub(crate) fn wait_rows(&self, rows: usize) -> Result<()> {
        if self.published.load(Ordering::Acquire) >= rows.min(self.height_mbs) {
            return Ok(());
        }
        self.wait_slow(rows.min(self.height_mbs))
    }

    #[cold]
    fn wait_slow(&self, rows: usize) -> Result<()> {
        // From now on the decoding job publishes rows as it finishes them.
        self.wanted.store(true, Ordering::Relaxed);
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.published.load(Ordering::Acquire) >= rows {
                return Ok(());
            }
            if self.failed.load(Ordering::Acquire) {
                return Err(invalid("reference picture failed to decode"));
            }
            guard = self.progress.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn publish(&self, row: usize, band: Band) {
        debug_assert_eq!(row, self.published.load(Ordering::Relaxed));
        if self.bands[row].set(band).is_ok() {
            self.published.store(row + 1, Ordering::Release);
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.progress.notify_all();
    }

    /// Whether rows must be published as bands: one already was, or a
    /// picture waits for rows.
    fn wants_rows(&self) -> bool {
        self.published.load(Ordering::Relaxed) > 0 || self.wanted.load(Ordering::Relaxed)
    }

    /// Publishes the complete picture at once, moving its storage in. No
    /// band may have been published.
    fn publish_whole(&self, whole: Whole) {
        debug_assert_eq!(self.published.load(Ordering::Relaxed), 0);
        if self.whole.set(whole).is_ok() {
            self.published.store(self.height_mbs, Ordering::Release);
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.progress.notify_all();
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::Release);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.progress.notify_all();
    }

    fn complete(&self) -> bool {
        self.published.load(Ordering::Acquire) == self.height_mbs
    }

    fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire) && !self.complete()
    }
}

impl Drop for Decoded {
    fn drop(&mut self) {
        if let (Some(whole), Some(pool)) = (self.whole.take(), &self.pool) {
            match whole.planes {
                WholePlanes::U8(planes) => pool.put_u8(planes),
                WholePlanes::U16(planes) => pool.put(planes),
            }
            pool.put_motion(whole.motion);
        }
    }
}

/// Contents of one DPB slot: either a frame-coded picture or a pair of
/// independently decoded top/bottom fields (never mutated in place so
/// concurrent worker snapshots stay race-free).
#[derive(Clone)]
enum SlotPic {
    Frame(Arc<Decoded>),
    Fields {
        top: Option<Arc<Decoded>>,
        bottom: Option<Arc<Decoded>>,
    },
}

impl SlotPic {
    fn storage_bytes(&self) -> usize {
        match self {
            Self::Frame(d) => d.storage_bytes(),
            Self::Fields { top, bottom } => {
                top.as_ref().map_or(0, |d| d.storage_bytes())
                    + bottom.as_ref().map_or(0, |d| d.storage_bytes())
            }
        }
    }

    fn complete(&self) -> bool {
        match self {
            Self::Frame(d) => d.complete(),
            Self::Fields { top, bottom } => {
                top.as_ref().is_none_or(|d| d.complete())
                    && bottom.as_ref().is_none_or(|d| d.complete())
            }
        }
    }

    fn decoded_parts(&self) -> [Option<&Arc<Decoded>>; 2] {
        match self {
            Self::Frame(d) => [Some(d), None],
            Self::Fields { top, bottom } => [top.as_ref(), bottom.as_ref()],
        }
    }

    fn primary(&self) -> &Decoded {
        match self {
            Self::Frame(d) => d,
            Self::Fields { top, bottom } => top
                .as_deref()
                .or(bottom.as_deref())
                .expect("non-empty field slot"),
        }
    }
}

fn pack_u8_box(src: &[u16]) -> Box<[u8]> {
    let mut dst = Vec::with_capacity(src.len());
    rpv_core::simd::append_packed_row(src, &mut dst, 1);
    dst.into_boxed_slice()
}

fn pack_u8_planes(src: [&[u16]; 3], pool: &picture::PlanePool) -> [Vec<u8>; 3] {
    let mut dst = pool
        .take_u8()
        .unwrap_or_else(|| [Vec::new(), Vec::new(), Vec::new()]);
    for p in 0..3 {
        dst[p].clear();
        rpv_core::simd::append_packed_row(src[p], &mut dst[p], 1);
    }
    dst
}

/// Copies the final row `r` of a constructed, deblocked picture.
fn band_of(pic: &picture::Picture, r: usize, is_u8: bool) -> Band {
    let (s, cs, ch, w) = (
        pic.stride,
        pic.chroma_stride,
        pic.chroma_mb_height,
        pic.width_mbs,
    );
    let planes = if is_u8 {
        BandPlanes::U8([
            pack_u8_box(&pic.luma[r * 16 * s..(r + 1) * 16 * s]),
            pack_u8_box(&pic.cb[r * ch * cs..(r + 1) * ch * cs]),
            pack_u8_box(&pic.cr[r * ch * cs..(r + 1) * ch * cs]),
        ])
    } else {
        BandPlanes::U16([
            pic.luma[r * 16 * s..(r + 1) * 16 * s].into(),
            pic.cb[r * ch * cs..(r + 1) * ch * cs].into(),
            pic.cr[r * ch * cs..(r + 1) * ch * cs].into(),
        ])
    };
    Band {
        planes,
        motion: pic.motion[r * w * 16..(r + 1) * w * 16].into(),
        mb_slice: pic.mb[r * w..(r + 1) * w]
            .iter()
            .map(|m| m.slice as u16)
            .collect(),
        mb_field: pic.mb[r * w..(r + 1) * w]
            .iter()
            .map(|m| m.field_mb)
            .collect(),
    }
}

/// Checks that a picture is inside the scope of this decoder: progressive
/// 4:2:0, 4:2:2 and 4:4:4 pictures of 8 or 10 bit depth, CAVLC or CABAC,
/// 4x4 and 8x8 transforms or transform bypass, no FMO.
fn check_scope(sps: &Sps, pps: &Pps, pic: &ParserPicture) -> Result<()> {
    if !matches!(sps.chroma, 1..=3) || sps.separate_plane {
        return Err(unsupported(
            "chroma format is monochrome or separate colour planes",
        ));
    }
    picture_storage_budget(sps, pic.slices.len())?;
    if sps.qp_bypass && sps.profile != 244 {
        // FFmpeg applies the lossless intra DPCM (clause 8.5.15) only to
        // High 4:4:4 Predictive streams; CAVLC 4:4:4 Intra lossless stays
        // on the bridge so the output matches it.
        return Err(unsupported(
            "transform bypass outside High 4:4:4 Predictive",
        ));
    }
    if sps.qp_bypass && (pps.chroma_qp > 0 || pps.second_chroma_qp > 0) {
        // A positive offset puts Cb/Cr above QP index 0, where FFmpeg
        // scales the lossless chroma levels (only index 0 has a zero scale)
        // while clause 8.5.12 bypasses them; stay on the bridge to match it.
        return Err(unsupported(
            "transform bypass with a positive chroma QP offset",
        ));
    }
    // The output pixel formats above 10 bit (yuv420p12le and friends)
    // are not wired into the frame contract yet, so depths above 10
    // stay out of the declared scope for now. The sixteen-bit lanes of the
    // filters (mc, deblock, weighting) hold ten bits and would need wider sums.
    if !matches!(sps.depth_luma, 8 | 10) || !matches!(sps.depth_chroma, 8 | 10) {
        return Err(unsupported("bit depth is outside 8..=10"));
    }
    if sps.depth_luma != sps.depth_chroma {
        return Err(unsupported("mixed luma/chroma bit depths"));
    }
    if pps.groups > 1 {
        return Err(unsupported("FMO slice groups"));
    }
    if pic.slices.iter().any(|s| matches!(s.kind % 5, 3 | 4)) {
        return Err(unsupported("SP/SI slices"));
    }
    Ok(())
}

/// Holds worker threads before they start decoding, so tests can choose
/// when a picture completes relative to the caller's calls.
#[cfg(test)]
#[derive(Default)]
struct Gate {
    closed: Mutex<bool>,
    changed: Condvar,
}

#[cfg(test)]
impl Gate {
    fn set(&self, closed: bool) {
        *self.closed.lock().unwrap() = closed;
        self.changed.notify_all();
    }
    fn wait(&self) {
        let mut closed = self.closed.lock().unwrap();
        while *closed {
            closed = self.changed.wait(closed).unwrap();
        }
    }
}

/// Marks the output picture failed unless the job published every row,
/// so pictures waiting on it never block forever (errors, cancellation,
/// a dropped job or a panic alike).
struct Completion(Arc<Decoded>);

impl Drop for Completion {
    fn drop(&mut self) {
        if !self.0.complete() {
            self.0.fail();
        }
    }
}

struct ColInfo {
    decoded: Arc<Decoded>,
    field_decoded: Option<[Arc<Decoded>; 2]>,
    long_term: bool,
    field_long: [bool; 2],
    poc: i32,
    field_poc: [i32; 2],
}

fn entry_poc(meta: &refs::RefMeta, parity: refs::Parity) -> i32 {
    match parity {
        refs::Parity::Top => meta.poc[0],
        refs::Parity::Bottom => meta.poc[1],
        refs::Parity::Frame => meta.poc[0].min(meta.poc[1]),
    }
}

/// The pixel reconstruction of one picture (clauses 8.3, 8.4 and 8.5) and
/// its deblocking filter, with every input owned so that it can run on a
/// worker thread. Everything that can be refused without decoding the
/// slice data was checked when the job was prepared.
struct Job {
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    pic: Arc<ParserPicture>,
    curr_parity: refs::Parity,
    curr_poc: i32,
    /// Reference slots, in the order the parser reports them.
    refs: Vec<SlotPic>,
    meta: Vec<refs::RefMeta>,
    /// Per slice: the resolved `(meta_idx, parity)` entries, the colocated
    /// picture (Table 8-5), and the weight table flag.
    lists0: Vec<Vec<refs::RefEntry>>,
    lists1: Vec<Vec<refs::RefEntry>>,
    colocated: Vec<Option<ColInfo>>,
    use_weights: Vec<bool>,
    /// The x264 build named by the last SEI before this picture.
    x264_build: Option<u32>,
    out: Completion,
    cancel: Arc<AtomicBool>,
    /// Sample planes of finished pictures, reused by later ones.
    planes: Arc<picture::PlanePool>,
    /// The picture runs on a frame thread: a picture of I slices may
    /// parse on a second thread (`picture::decode_picture`).
    split: bool,
    #[cfg(test)]
    gate: Option<Arc<Gate>>,
}

/// Validates one picture against the scope, the memory budget and its
/// references and builds its reference lists. Returns the shared output
/// picture and, unless the picture is a gray gap filler that is complete
/// already, the job that reconstructs it.
fn prepare(
    slots: &HashMap<u8, (Arc<Sps>, SlotPic)>,
    sps: &Arc<Sps>,
    pps: &Arc<Pps>,
    pic: Arc<ParserPicture>,
    cancel: &Arc<AtomicBool>,
    x264_build: Option<u32>,
    planes: &Arc<picture::PlanePool>,
) -> Result<(Arc<Decoded>, Option<Job>)> {
    check_scope(sps, pps, &pic)?;
    let retained: usize = slots.values().map(|(_, s)| s.storage_bytes()).sum();
    let scratch = picture_storage_budget(sps, pic.slices.len())?;
    if scratch > MAX_RECONSTRUCTION_BYTES.saturating_sub(retained) {
        return Err(unsupported(
            "aggregate DPB/reconstruction memory budget exceeded",
        ));
    }
    if pic.missing {
        let mut metadata = metadata_of(sps, pic.hdr);
        metadata.scan_mode = pic.scan_mode;
        return Ok((
            Arc::new(Decoded::gray(sps, metadata, pic.slices.len())),
            None,
        ));
    }
    let field_pic = pic.header.flags.field_pic_flag() != 0;
    let bottom_field = pic.header.flags.bottom_field_flag() != 0;
    let curr_parity = if field_pic {
        refs::Parity::from_bottom(bottom_field)
    } else {
        refs::Parity::Frame
    };
    let mut metadata = metadata_of(sps, pic.hdr);
    metadata.quantizer = pic.quantizer(pps);
    metadata.scan_mode = pic.scan_mode;
    let shape = Decoded::new(
        sps,
        metadata,
        field_pic,
        bottom_field,
        [Vec::new(), Vec::new()],
    );
    // Reference metadata and pictures of this picture's DPB view, in the
    // order the parser reports the references.
    let meta: Vec<refs::RefMeta> = if !pic.field_refs.is_empty() || pic.references.is_empty() {
        pic.field_refs
            .iter()
            .map(|r| refs::RefMeta {
                slot: r.slot,
                frame_num: r.frame_num,
                field_long: [r.field_ref[0].long_term(), r.field_ref[1].long_term()],
                field_ref: [r.field_ref[0].is_ref(), r.field_ref[1].is_ref()],
                poc: r.poc,
                missing: r.missing,
            })
            .collect()
    } else {
        // Fallback for synthetic unit tests that populate only `pic.references`.
        pic.references
            .iter()
            .map(|(slot, info)| {
                let is_long = info.flags.used_for_long_term_reference() == 1;
                let lt = is_long.then_some(info.FrameNum as u32);
                refs::RefMeta {
                    slot: *slot,
                    frame_num: info.FrameNum,
                    field_long: [lt, lt],
                    field_ref: [true, true],
                    poc: info.PicOrderCnt,
                    missing: info.flags.is_non_existing() == 1,
                }
            })
            .collect()
    };
    let cur_frame_h = sps.height_map_units * if sps.frame_only { 1 } else { 2 };
    let mut ref_slots = Vec::with_capacity(meta.len());
    for m in &meta {
        let (reference_sps, slot_pic) = slots
            .get(&m.slot)
            .ok_or_else(|| invalid("reference slot not decoded yet"))?;
        let ref_frame_h =
            reference_sps.height_map_units * if reference_sps.frame_only { 1 } else { 2 };
        if reference_sps.width_mbs != sps.width_mbs
            || ref_frame_h != cur_frame_h
            || reference_sps.depth_luma != sps.depth_luma
            || reference_sps.depth_chroma != sps.depth_chroma
            || reference_sps.chroma != sps.chroma
        {
            return Err(unsupported("incompatible SPS/reference geometry or depth"));
        }
        for decoded in slot_pic.decoded_parts().into_iter().flatten() {
            let expected_h = reference_sps.height_map_units as usize
                * if reference_sps.frame_only || decoded.coded_as_field {
                    1
                } else {
                    2
                };
            if decoded.stride != shape.stride
                || decoded.chroma_stride != shape.chroma_stride
                || decoded.width_mbs != shape.width_mbs
                || decoded.chroma_mb_height != shape.chroma_mb_height
                || decoded.height_mbs != expected_h
            {
                return Err(unsupported("incompatible SPS/reference geometry or depth"));
            }
        }
        ref_slots.push(slot_pic.clone());
    }
    let default_weights = PredWeights {
        luma_log2: 0,
        chroma_log2: 0,
        luma: [[(1, 0); 32]; 2],
        chroma: [[[(1, 0); 2]; 32]; 2],
    };
    let curr_poc = picture_order(&pic);
    let mut lists0 = Vec::with_capacity(pic.slices.len());
    let mut lists1 = Vec::with_capacity(pic.slices.len());
    let mut colocated = Vec::with_capacity(pic.slices.len());
    let mut use_weights = Vec::with_capacity(pic.slices.len());
    let mut lists0_ids = Vec::with_capacity(pic.slices.len());
    let mut lists1_ids = Vec::with_capacity(pic.slices.len());
    for slice in &pic.slices {
        if slice.kind % 5 == 2 {
            lists0.push(Vec::new());
            lists1.push(Vec::new());
            colocated.push(None);
            use_weights.push(false);
            lists0_ids.push([u16::MAX; 32]);
            lists1_ids.push([u16::MAX; 32]);
            continue;
        }
        let (l0, l1) = refs::build_lists(sps, slice, &meta, curr_poc)?;
        let fallback = refs::RefEntry {
            meta_idx: 0,
            parity: curr_parity,
        };
        // The modification syntax can leave "no picture" entries; the
        // builder already concealed them, so flatten the entries.
        let l0_flat: Vec<refs::RefEntry> = l0.iter().map(|e| e.unwrap_or(fallback)).collect();
        let l1_flat: Vec<refs::RefEntry> = l1.iter().map(|e| e.unwrap_or(fallback)).collect();
        let weights = slice.weights.as_deref().unwrap_or(&default_weights);
        use_weights.push(slice_active(slice).iter().any(|&(list, n)| {
            (0..n).any(|i| {
                weights.luma[list][i] != (1 << weights.luma_log2, 0)
                    || weights.chroma[list][i]
                        .iter()
                        .any(|&c| c != (1 << weights.chroma_log2, 0))
            })
        }));
        if slice.kind % 5 == 1 {
            let entry = *l1_flat
                .first()
                .ok_or_else(|| invalid("B slice without list 1"))?;
            let idx = entry.meta_idx as usize;
            if idx >= ref_slots.len() {
                return Err(invalid("colocated slot not decoded yet"));
            }
            let m = &meta[idx];
            let (col_dec, field_decoded) = match &ref_slots[idx] {
                SlotPic::Frame(d) => (d.clone(), None),
                SlotPic::Fields { top, bottom } => {
                    let t = top
                        .clone()
                        .or_else(|| bottom.clone())
                        .ok_or_else(|| invalid("colocated field not decoded yet"))?;
                    let b = bottom
                        .clone()
                        .or_else(|| top.clone())
                        .ok_or_else(|| invalid("colocated field not decoded yet"))?;
                    let primary = match entry.parity {
                        refs::Parity::Top => t.clone(),
                        refs::Parity::Bottom => b.clone(),
                        refs::Parity::Frame => {
                            // Table 8-5: select top if top is strictly closer to curr_poc.
                            let pick_top = top.is_some()
                                && (bottom.is_none()
                                    || (i64::from(m.poc[0]) - i64::from(curr_poc)).abs()
                                        < (i64::from(m.poc[1]) - i64::from(curr_poc)).abs());
                            if pick_top { t.clone() } else { b.clone() }
                        }
                    };
                    (primary, Some([t, b]))
                }
            };
            colocated.push(Some(ColInfo {
                decoded: col_dec,
                field_decoded,
                long_term: m.is_long(entry.parity).is_some(),
                field_long: [
                    m.is_long(refs::Parity::Top).is_some(),
                    m.is_long(refs::Parity::Bottom).is_some(),
                ],
                // Clause 8.4.1.2.3: use PicOrderCnt(RefPicList1[0]).
                poc: entry_poc(m, entry.parity),
                field_poc: m.poc,
            }));
        } else {
            colocated.push(None);
        }
        let mut id0 = [u16::MAX; 32];
        for (i, &e) in l0_flat.iter().enumerate().take(32) {
            id0[i] = inter::pack_refid(meta[e.meta_idx as usize].slot, e.parity);
        }
        let mut id1 = [u16::MAX; 32];
        for (i, &e) in l1_flat.iter().enumerate().take(32) {
            id1[i] = inter::pack_refid(meta[e.meta_idx as usize].slot, e.parity);
        }
        lists0.push(l0_flat);
        lists1.push(l1_flat);
        lists0_ids.push(id0);
        lists1_ids.push(id1);
    }
    let mut out = shape;
    out.lists = [lists0_ids, lists1_ids];
    out.pool = Some(planes.clone());
    let out = Arc::new(out);
    let job = Job {
        sps: sps.clone(),
        pps: pps.clone(),
        pic,
        curr_parity,
        curr_poc,
        refs: ref_slots,
        meta,
        lists0,
        lists1,
        colocated,
        use_weights,
        x264_build,
        out: Completion(out.clone()),
        cancel: cancel.clone(),
        planes: planes.clone(),
        split: false,
        #[cfg(test)]
        gate: None,
    };
    Ok((out, Some(job)))
}

impl Job {
    /// Reconstructs the picture, deblocking each macroblock row once the
    /// row below it is constructed and publishing each row once final.
    fn run(self) -> Result<()> {
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.wait();
        }
        let Job {
            sps,
            pps,
            pic,
            curr_parity,
            curr_poc,
            refs,
            meta,
            lists0,
            lists1,
            colocated,
            use_weights,
            x264_build,
            out,
            cancel,
            planes,
            split,
            ..
        } = self;
        let (sps_arc, pps_arc) = (sps, pps);
        let (sps, pps, out) = (&*sps_arc, &*pps_arc, &*out.0);
        fn make_ref_pic<'a>(
            sps: &Sps,
            curr_parity: refs::Parity,
            slot: &'a SlotPic,
            parity: refs::Parity,
        ) -> mc::RefPic<'a> {
            let chroma_mv_y_offset = if sps.chroma == 1 {
                match (curr_parity, parity) {
                    (refs::Parity::Top, refs::Parity::Bottom) => -2,
                    (refs::Parity::Bottom, refs::Parity::Top) => 2,
                    _ => 0,
                }
            } else {
                0
            };
            match (slot, parity) {
                (SlotPic::Frame(d), refs::Parity::Frame) => mc::RefPic {
                    planes: mc::Planes::Banded(d),
                    view: mc::FieldView::Frame,
                    stride: d.stride,
                    chroma_stride: d.chroma_stride,
                    width: d.stride,
                    height: d.height_mbs * 16,
                    chroma_width: d.chroma_stride,
                    chroma_height: d.height_mbs * d.chroma_mb_height,
                    chroma_mv_y_offset,
                    depth: sps.depth_luma as u32,
                },
                (SlotPic::Frame(d), refs::Parity::Top | refs::Parity::Bottom) => mc::RefPic {
                    planes: mc::Planes::Banded(d),
                    view: if parity == refs::Parity::Bottom {
                        mc::FieldView::BottomField
                    } else {
                        mc::FieldView::TopField
                    },
                    stride: d.stride,
                    chroma_stride: d.chroma_stride,
                    width: d.stride,
                    height: d.height_mbs * 8,
                    chroma_width: d.chroma_stride,
                    chroma_height: d.height_mbs * d.chroma_mb_height / 2,
                    chroma_mv_y_offset,
                    depth: sps.depth_luma as u32,
                },
                (SlotPic::Fields { top, bottom }, refs::Parity::Top) => {
                    let t = top
                        .as_deref()
                        .or(bottom.as_deref())
                        .expect("non-empty field slot");
                    let b = bottom.as_deref().unwrap_or(t);
                    mc::RefPic {
                        planes: mc::Planes::FieldPair { top: t, bottom: b },
                        view: mc::FieldView::TopField,
                        stride: t.stride,
                        chroma_stride: t.chroma_stride,
                        width: t.stride,
                        height: t.height_mbs * 16,
                        chroma_width: t.chroma_stride,
                        chroma_height: t.height_mbs * t.chroma_mb_height,
                        chroma_mv_y_offset,
                        depth: sps.depth_luma as u32,
                    }
                }
                (SlotPic::Fields { top, bottom }, refs::Parity::Bottom) => {
                    let b = bottom
                        .as_deref()
                        .or(top.as_deref())
                        .expect("non-empty field slot");
                    let t = top.as_deref().unwrap_or(b);
                    mc::RefPic {
                        planes: mc::Planes::FieldPair { top: t, bottom: b },
                        view: mc::FieldView::BottomField,
                        stride: b.stride,
                        chroma_stride: b.chroma_stride,
                        width: b.stride,
                        height: b.height_mbs * 16,
                        chroma_width: b.chroma_stride,
                        chroma_height: b.height_mbs * b.chroma_mb_height,
                        chroma_mv_y_offset,
                        depth: sps.depth_luma as u32,
                    }
                }
                (SlotPic::Fields { top, bottom }, refs::Parity::Frame) => {
                    let t = top
                        .as_deref()
                        .or(bottom.as_deref())
                        .expect("non-empty field slot");
                    let b = bottom.as_deref().unwrap_or(t);
                    mc::RefPic {
                        planes: mc::Planes::FieldPair { top: t, bottom: b },
                        view: mc::FieldView::Frame,
                        stride: t.stride,
                        chroma_stride: t.chroma_stride,
                        width: t.stride,
                        height: t.height_mbs * 32,
                        chroma_width: t.chroma_stride,
                        chroma_height: t.height_mbs * t.chroma_mb_height * 2,
                        chroma_mv_y_offset,
                        depth: sps.depth_luma as u32,
                    }
                }
            }
        }
        let field_pic = pic.header.flags.field_pic_flag() != 0;
        let is_mbaff = sps.mbaff && !field_pic;
        // Clause 8.2.4.2.5: for MBAFF field MBs, expand each frame list entry into
        // `[same_parity, opposite_parity]` for top (0) and bottom (1) field MBs.
        let expand_mbaff_fields = |lists: &[Vec<refs::RefEntry>]| -> Vec<[Vec<refs::RefEntry>; 2]> {
            lists
                .iter()
                .map(|list| {
                    if !is_mbaff || list.is_empty() {
                        return [Vec::new(), Vec::new()];
                    }
                    std::array::from_fn(|bottom| {
                        let same = refs::Parity::from_bottom(bottom == 1);
                        let opp = refs::Parity::from_bottom(bottom == 0);
                        let mut out = Vec::with_capacity(list.len() * 2);
                        for &e in list {
                            out.push(refs::RefEntry {
                                meta_idx: e.meta_idx,
                                parity: same,
                            });
                            out.push(refs::RefEntry {
                                meta_idx: e.meta_idx,
                                parity: opp,
                            });
                        }
                        out
                    })
                })
                .collect()
        };
        let field_lists0 = expand_mbaff_fields(&lists0);
        let field_lists1 = expand_mbaff_fields(&lists1);
        let mut ref_pic_table: Vec<Option<mc::RefPic<'_>>> =
            (0..refs.len() * 9).map(|_| None).collect();
        let ref_key = |idx: usize, mb_p: refs::Parity, tgt_p: refs::Parity| {
            (idx * 3 + mb_p as usize) * 3 + tgt_p as usize
        };
        let mut ensure_ref = |entry: refs::RefEntry, mb_p: refs::Parity| {
            let k = ref_key(entry.meta_idx as usize, mb_p, entry.parity);
            if ref_pic_table[k].is_none() {
                ref_pic_table[k] = Some(make_ref_pic(
                    sps,
                    mb_p,
                    &refs[entry.meta_idx as usize],
                    entry.parity,
                ));
            }
        };
        for list in lists0.iter().chain(lists1.iter()) {
            for &entry in list {
                ensure_ref(entry, curr_parity);
            }
        }
        if is_mbaff {
            for pair in field_lists0.iter().chain(field_lists1.iter()) {
                for (bottom, list) in pair.iter().enumerate() {
                    let mb_p = refs::Parity::from_bottom(bottom == 1);
                    for &entry in list {
                        ensure_ref(entry, mb_p);
                    }
                }
            }
        }
        let resolve_list =
            |entries: &[refs::RefEntry], mb_p: refs::Parity| -> Vec<inter::ResolvedRef<'_>> {
                entries
                    .iter()
                    .map(|&entry| {
                        let idx = entry.meta_idx as usize;
                        let m = &meta[idx];
                        let pic = ref_pic_table[ref_key(idx, mb_p, entry.parity)]
                            .as_ref()
                            .expect("ref pic populated");
                        inter::ResolvedRef {
                            poc: entry_poc(m, entry.parity),
                            long: m.is_long(entry.parity).is_some(),
                            slot: m.slot,
                            parity: entry.parity,
                            pic,
                        }
                    })
                    .collect()
            };
        let resolved_l0: Vec<Vec<inter::ResolvedRef<'_>>> = lists0
            .iter()
            .map(|l| resolve_list(l, curr_parity))
            .collect();
        let resolved_l1: Vec<Vec<inter::ResolvedRef<'_>>> = lists1
            .iter()
            .map(|l| resolve_list(l, curr_parity))
            .collect();
        let resolved_fl0: Vec<[Vec<inter::ResolvedRef<'_>>; 2]> = field_lists0
            .iter()
            .map(|p| {
                [
                    resolve_list(&p[0], refs::Parity::Top),
                    resolve_list(&p[1], refs::Parity::Bottom),
                ]
            })
            .collect();
        let resolved_fl1: Vec<[Vec<inter::ResolvedRef<'_>>; 2]> = field_lists1
            .iter()
            .map(|p| {
                [
                    resolve_list(&p[0], refs::Parity::Top),
                    resolve_list(&p[1], refs::Parity::Bottom),
                ]
            })
            .collect();
        let colocateds: Vec<Option<inter::Colocated<'_>>> = colocated
            .iter()
            .map(|c| {
                c.as_ref().map(|info| {
                    let field_source = info
                        .field_decoded
                        .as_ref()
                        .map(|[t, b]| [inter::ColSource::Banded(t), inter::ColSource::Banded(b)]);
                    let field_lists = info.field_decoded.as_ref().map(|[t, b]| {
                        [
                            [t.lists[0].as_slice(), t.lists[1].as_slice()],
                            [b.lists[0].as_slice(), b.lists[1].as_slice()],
                        ]
                    });
                    inter::Colocated {
                        source: inter::ColSource::Banded(&info.decoded),
                        field_source,
                        lists: [&info.decoded.lists[0], &info.decoded.lists[1]],
                        field_lists,
                        field_pic: info.decoded.coded_as_field,
                        mbaff: info.decoded.mbaff,
                        long_term: info.long_term,
                        field_long: info.field_long,
                        poc: info.poc,
                        field_poc: info.field_poc,
                    }
                })
            })
            .collect();
        let default_weights = PredWeights {
            luma_log2: 0,
            chroma_log2: 0,
            luma: [[(1, 0); 32]; 2],
            chroma: [[[(1, 0); 2]; 32]; 2],
        };
        let mut ctxs = Vec::with_capacity(pic.slices.len());
        for (index, slice) in pic.slices.iter().enumerate() {
            if slice.kind % 5 == 2 {
                ctxs.push(None);
                continue;
            }
            ctxs.push(Some(inter::InterCtx {
                sps,
                pps,
                slice,
                list0: &resolved_l0[index],
                list1: &resolved_l1[index],
                field_list0: [&resolved_fl0[index][0], &resolved_fl0[index][1]],
                field_list1: [&resolved_fl1[index][0], &resolved_fl1[index][1]],
                col: colocateds[index].as_ref(),
                poc: curr_poc,
                field_poc: pic.header.PicOrderCnt,
                curr_parity,
                use_weight: use_weights[index],
                weights: slice.weights.as_deref().unwrap_or(&default_weights),
                weight_mode: inter::WeightMode::Default,
                implicit: Vec::new(),
                implicit_field: [Vec::new(), Vec::new()],
            }));
            if let Some(Some(ctx)) = ctxs.last_mut() {
                ctx.resolve_weights();
            }
        }
        let ctx_refs: Vec<Option<&inter::InterCtx<'_>>> = ctxs.iter().map(|c| c.as_ref()).collect();
        let offsets = [pps.chroma_qp as i32, pps.second_chroma_qp as i32];
        // Deblocking a row changes the three bottom sample rows of the
        // row above, and intra prediction of the next row reads the
        // unfiltered bottom row: filter row r-1 once row r is
        // constructed, and publish row r-2, final from then on.
        let mut sink = |frame: &mut picture::Picture, row: usize| -> Result<()> {
            if cancel.load(Ordering::Relaxed) {
                return Err(invalid("picture decode cancelled"));
            }
            if is_mbaff {
                if row >= 1 {
                    deblock::deblock_pair_row(frame, row - 1, offsets);
                }
                if row >= 2 && out.wants_rows() {
                    let end = 2 * (row - 2) + 1;
                    for r in out.published.load(Ordering::Relaxed)..=end {
                        out.publish(r, band_of(frame, r, out.is_u8));
                    }
                }
            } else {
                if row >= 1 {
                    deblock::deblock_row(frame, row - 1, offsets);
                }
                if row >= 2 && out.wants_rows() {
                    // Catches up on the rows skipped while nothing waited.
                    for r in out.published.load(Ordering::Relaxed)..=row - 2 {
                        out.publish(r, band_of(frame, r, out.is_u8));
                    }
                }
            }
            Ok(())
        };
        let mut progress = picture::RowProgress::new(&mut sink);
        let mut frame = picture::decode_picture(
            &sps_arc,
            &pps_arc,
            &pic,
            &ctx_refs,
            &mut progress,
            x264_build,
            &planes,
            split,
        )?;
        let rows = frame.height_mbs;
        let qp_bd = 6 * i32::from(sps.depth_luma.saturating_sub(8));
        let qps: Vec<i32> = frame.mb.iter().map(|mb| i32::from(mb.qp) - qp_bd).collect();
        if let Some(map) = rpv_core::BlockQpMap::from_h26x_qps(
            rpv_core::video_metadata::CleanupCodec::H264,
            frame.width_mbs as u32,
            frame.height_mbs as u32,
            &qps,
        ) {
            let _ = out.block_qp.set(Arc::new(map));
        }
        if is_mbaff {
            deblock::deblock_pair_row(&mut frame, rows / 2 - 1, offsets);
        } else {
            deblock::deblock_row(&mut frame, rows - 1, offsets);
        }
        if out.published.load(Ordering::Relaxed) == 0 {
            let mb_slice = frame.mb.iter().map(|m| m.slice as u16).collect();
            let mb_field = frame.mb.iter().map(|m| m.field_mb).collect();
            planes.put_mb(frame.mb);
            planes.put_mvd(frame.mvd);
            let whole_planes = if out.is_u8 {
                let packed = pack_u8_planes([&frame.luma, &frame.cb, &frame.cr], &planes);
                planes.put([frame.luma, frame.cb, frame.cr]);
                WholePlanes::U8(packed)
            } else {
                WholePlanes::U16([frame.luma, frame.cb, frame.cr])
            };
            out.publish_whole(Whole {
                planes: whole_planes,
                motion: frame.motion,
                mb_slice,
                mb_field,
            });
        } else {
            for row in out.published.load(Ordering::Relaxed)..rows {
                out.publish(row, band_of(&frame, row, out.is_u8));
            }
            planes.put([frame.luma, frame.cb, frame.cr]);
            planes.put_motion(frame.motion);
            planes.put_mb(frame.mb);
            planes.put_mvd(frame.mvd);
        }
        Ok(())
    }
}

/// Reconstructs one picture on the calling thread.
#[cfg(test)]
fn decode_one(
    slots: &HashMap<u8, (Arc<Sps>, SlotPic)>,
    sps: &Sps,
    pps: &Pps,
    pic: &ParserPicture,
) -> Result<Decoded> {
    let (decoded, job) = prepare(
        slots,
        &Arc::new(sps.clone()),
        &Arc::new(pps.clone()),
        Arc::new(pic.clone()),
        &Arc::new(AtomicBool::new(false)),
        None,
        &Arc::default(),
    )?;
    if let Some(job) = job {
        job.run()?;
    }
    Ok(Arc::into_inner(decoded).expect("job finished"))
}

/// Per list of one slice: the list index and its active reference count.
fn slice_active(slice: &rpv_h264::syntax::Slice) -> Vec<(usize, usize)> {
    if slice.kind % 5 == 1 {
        vec![
            (0, slice.active_refs[0] as usize),
            (1, slice.active_refs[1] as usize),
        ]
    } else {
        vec![(0, slice.active_refs[0] as usize)]
    }
}

/// Colour description of a picture from its VUI (unspecified when absent,
/// which is what the software oracle reports).
fn color_info(sps: &Sps) -> ColorInfo {
    sps.vui.as_ref().map(|v| v.color).unwrap_or(ColorInfo {
        matrix: 2,
        primaries: 2,
        transfer: 2,
        full_range: false,
    })
}

fn metadata_of(sps: &Sps, hdr: rpv_core::hdr::HdrState) -> rpv_core::VideoMetadata {
    let vui = sps.vui.as_ref();
    rpv_core::VideoMetadata::h26x(
        color_info(sps),
        sps.depth_luma,
        vui.is_some_and(|v| v.colour_description),
        vui.is_some_and(|v| v.video_signal),
        vui.and_then(|v| v.chroma_loc),
        hdr,
    )
}

/// Crops the padded planes of a DPB slot into tightly packed `VideoFrame`
/// planes, interleaving top/bottom rows for field-coded pairs. Above 8 bit
/// each sample packs into little-endian bytes, the exact byte sequence
/// `framemd5 -pix_fmt yuv420p10le` hashes.
fn crop_slot(slot: &SlotPic, sps: &Sps, pts: i64) -> VideoFrame {
    let (w, h) = (sps.width as usize, sps.height as usize);
    let (sx, sy) = chroma_subsampling(sps);
    let (sx, sy) = (sx as usize, sy as usize);
    let (cw, ch) = (w.div_ceil(sx), h.div_ceil(sy));
    let bytes = (sps.depth_luma as usize).div_ceil(8);
    // frame_cropping offsets the output region on every side in units of
    // CropUnitX/CropUnitY (clause 7.4.2.1.1): vertical unit doubles when
    // `frame_mbs_only_flag == 0`.
    let field_mul = if sps.frame_only { 1 } else { 2 };
    let (luma_x, luma_y) = (
        sx * sps.crop[0] as usize,
        sy * field_mul * sps.crop[2] as usize,
    );
    let (chroma_x, chroma_y) = (sps.crop[0] as usize, field_mul * sps.crop[2] as usize);
    let mut planes = Vec::with_capacity(3);
    for (p, width, height, off_x, off_y) in [
        (0, w, h, luma_x, luma_y),
        (1, cw, ch, chroma_x, chroma_y),
        (2, cw, ch, chroma_x, chroma_y),
    ] {
        // Filled by extension: zeroing first would write every byte twice.
        let mut data = Vec::with_capacity(width * height * bytes);
        for row in 0..height {
            let y = off_y + row;
            let sample_row = match slot {
                SlotPic::Frame(decoded) => decoded.row(p, y),
                SlotPic::Fields { top, bottom } => {
                    let t = top
                        .as_deref()
                        .or(bottom.as_deref())
                        .expect("non-empty field slot");
                    let b = bottom
                        .as_deref()
                        .or(top.as_deref())
                        .expect("non-empty field slot");
                    if y & 1 == 0 {
                        t.row(p, y >> 1)
                    } else {
                        b.row(p, y >> 1)
                    }
                }
            };
            match sample_row {
                mc::SampleSlice::U8(src) => {
                    let src = &src[off_x..off_x + width];
                    if bytes == 1 {
                        data.extend_from_slice(src);
                    } else {
                        for &s in src {
                            data.extend_from_slice(&u16::from(s).to_le_bytes());
                        }
                    }
                }
                mc::SampleSlice::U16(src) => {
                    let src = &src[off_x..off_x + width];
                    rpv_core::simd::append_packed_row(src, &mut data, bytes);
                }
            }
        }
        planes.push(Plane {
            stride: width * bytes,
            data,
        });
    }
    let metadata = slot.primary().metadata;
    let mut vf = VideoFrame::new(rpv_core::VideoFrameParts {
        pts,
        width: sps.width,
        height: sps.height,
        format: match (sps.chroma, bytes) {
            (2, 1) => PixelFormat::Yuv422p,
            (2, _) => PixelFormat::Yuv422p10,
            (3, 1) => PixelFormat::Yuv444p,
            (3, _) => PixelFormat::Yuv444p10,
            (_, 1) => PixelFormat::Yuv420p,
            _ => PixelFormat::Yuv420p10,
        },
        color: color_info(sps),
        planes,
    })
    .with_metadata(metadata);
    if let SlotPic::Frame(decoded) = slot
        && let Some(map) = decoded
            .block_qp
            .get()
            .and_then(|m| m.crop_luma(luma_x, luma_y, w, h))
    {
        vf.set_block_qp(Some(Arc::new(map)));
    }
    vf
}

#[cfg(test)]
fn crop(decoded: &Decoded, sps: &Sps, pts: i64) -> VideoFrame {
    let (w, h) = (sps.width as usize, sps.height as usize);
    let (sx, sy) = chroma_subsampling(sps);
    let (sx, sy) = (sx as usize, sy as usize);
    let (cw, ch) = (w.div_ceil(sx), h.div_ceil(sy));
    let bytes = (sps.depth_luma as usize).div_ceil(8);
    let field_mul = if sps.frame_only { 1 } else { 2 };
    let (luma_x, luma_y) = (
        sx * sps.crop[0] as usize,
        sy * field_mul * sps.crop[2] as usize,
    );
    let (chroma_x, chroma_y) = (sps.crop[0] as usize, field_mul * sps.crop[2] as usize);
    let mut planes = Vec::with_capacity(3);
    for (p, width, height, off_x, off_y) in [
        (0, w, h, luma_x, luma_y),
        (1, cw, ch, chroma_x, chroma_y),
        (2, cw, ch, chroma_x, chroma_y),
    ] {
        let mut data = Vec::with_capacity(width * height * bytes);
        for row in 0..height {
            match decoded.row(p, off_y + row) {
                mc::SampleSlice::U8(src) => {
                    let src = &src[off_x..off_x + width];
                    if bytes == 1 {
                        data.extend_from_slice(src);
                    } else {
                        for &s in src {
                            data.extend_from_slice(&u16::from(s).to_le_bytes());
                        }
                    }
                }
                mc::SampleSlice::U16(src) => {
                    let src = &src[off_x..off_x + width];
                    rpv_core::simd::append_packed_row(src, &mut data, bytes);
                }
            }
        }
        planes.push(Plane {
            stride: width * bytes,
            data,
        });
    }
    let mut vf = VideoFrame::new(rpv_core::VideoFrameParts {
        pts,
        width: sps.width,
        height: sps.height,
        format: match (sps.chroma, bytes) {
            (2, 1) => PixelFormat::Yuv422p,
            (2, _) => PixelFormat::Yuv422p10,
            (3, 1) => PixelFormat::Yuv444p,
            (3, _) => PixelFormat::Yuv444p10,
            (_, 1) => PixelFormat::Yuv420p,
            _ => PixelFormat::Yuv420p10,
        },
        color: color_info(sps),
        planes,
    })
    .with_metadata(decoded.metadata);
    if let Some(map) = decoded
        .block_qp
        .get()
        .and_then(|m| m.crop_luma(luma_x, luma_y, w, h))
    {
        vf.set_block_qp(Some(Arc::new(map)));
    }
    vf
}

type HeldPicture = (Arc<Sps>, SlotPic, i64);

enum QueuedFrame {
    Ready(VideoFrame),
    /// An output whose picture another thread is still decoding; it
    /// counts against the output budget exactly like a ready frame.
    Pending(HeldPicture),
    Held(HeldPicture),
}
impl QueuedFrame {
    fn bytes(&self) -> usize {
        match self {
            Self::Ready(frame) => frame.planes.iter().map(|p| p.data.len()).sum(),
            Self::Pending((sps, _, _)) | Self::Held((sps, _, _)) => {
                output_bytes(sps).expect("validated output geometry")
            }
        }
    }
    fn materialize(self) -> VideoFrame {
        match self {
            Self::Ready(frame) => frame,
            Self::Pending((sps, slot, pts)) | Self::Held((sps, slot, pts)) => {
                crop_slot(&slot, &sps, pts)
            }
        }
    }
    fn pts(&self) -> i64 {
        match self {
            Self::Ready(frame) => frame.pts,
            Self::Pending((_, _, pts)) | Self::Held((_, _, pts)) => *pts,
        }
    }
}

/// An output queue entry and the batch (`send`/`finish` call) that
/// queued it.
struct Queued {
    batch: u64,
    frame: QueuedFrame,
}
impl Queued {
    #[cfg(test)]
    fn identity(&self) -> u64 {
        match &self.frame {
            QueuedFrame::Ready(frame) => frame.identity(),
            _ => panic!("expected ready frame"),
        }
    }
}

/// The input of one batch, kept until the batch is confirmed so that it
/// can be replayed.
enum Input {
    Packet(rpv_core::Packet),
    Finish,
}

/// A seek resumed at an I picture that is neither an IDR nor a recovery
/// point. FFmpeg resumes there too (an unmarked random access point) but
/// shows only that picture and the ones decoded after it left FFmpeg's
/// reorder buffer: the pictures decoded in between, among them the
/// leading pictures that may reference pictures before the seek point,
/// are dropped. Ends at the next IDR or memory reset.
#[derive(Clone, Debug, Default)]
struct SeekResume {
    /// Order (POC) of the resume picture, once decoded.
    order: Option<i32>,
    /// Orders of the pictures in FFmpeg's reorder buffer while the resume
    /// picture is still in it.
    held: Vec<i32>,
    /// The resume picture left the reorder buffer.
    out: bool,
}

impl SeekResume {
    /// FFmpeg's output step for a picture of order `order`: it joins the
    /// buffer, and the lowest order leaves once more than `depth` wait.
    fn step(&mut self, order: i32, depth: usize) {
        if self.out {
            return;
        }
        self.held.push(order);
        if self.held.len() > depth
            && let Some(i) = (0..self.held.len()).min_by_key(|&i| self.held[i])
        {
            let first = self.held.remove(i);
            self.out = Some(first) == self.order;
        }
    }
}

/// Display order of a frame or field picture, as FFmpeg orders it.
fn picture_order(pic: &ParserPicture) -> i32 {
    if pic.header.flags.field_pic_flag() != 0 {
        pic.header.PicOrderCnt[usize::from(pic.header.flags.bottom_field_flag() != 0)]
    } else {
        pic.header.PicOrderCnt[0].min(pic.header.PicOrderCnt[1])
    }
}

/// The decoder state before a batch, restored when one of the batch's
/// pictures fails on a worker thread.
struct Snapshot {
    parser: Parser,
    sps: BTreeMap<u8, Arc<Sps>>,
    pps: BTreeMap<u8, Arc<Pps>>,
    slots: HashMap<u8, (Arc<Sps>, SlotPic)>,
    checkpoint: Vec<HeldPicture>,
    unoutput: HashSet<u8>,
    recovering: bool,
    after_seek: bool,
    seek_resume: Option<SeekResume>,
    suppressed: HashSet<u8>,
}

/// One `send`/`finish` call of the threaded mode whose pictures are not
/// all decoded yet. Its outputs stay queued until it and every earlier
/// batch are confirmed.
struct Batch {
    seq: u64,
    snapshot: Snapshot,
    input: Input,
    pictures: Vec<Arc<Decoded>>,
    /// The caller drained the output queue after this call: one thread
    /// would have handed out every frame queued until then.
    drained: bool,
}

/// Separates the errors `finish` folds into one at the end of the stream.
pub const LATER_ERRORS: &str = " | later: ";

/// More unconfirmed batches than this block the caller until the oldest
/// pictures finish, bounding the retained inputs and snapshots.
const MAX_BATCHES: usize = 16;

/// Most pictures decoded concurrently (`set_threads`).
pub const MAX_THREADS: usize = 16;

/// Software H.264 `VideoDecoder` on top of the `rpv-h264` parser.
///
/// With more than one thread, pictures are reconstructed on worker
/// threads while the caller keeps parsing: each picture publishes its
/// macroblock rows as they become final and pictures that reference it
/// wait per row (frame threading). Errors of the slice data only show up
/// on the workers; the decoder then restores the state before the first
/// failed batch and replays the retained inputs on the calling thread, so
/// the output frames and the internal state are those of one thread.
pub struct Decoder {
    parser: Parser,
    /// Seeking mode (`set_seeking`), kept outside the parser snapshots replays restore.
    seeking: bool,
    sps: BTreeMap<u8, Arc<Sps>>,
    pps: BTreeMap<u8, Arc<Pps>>,
    /// Decoded pictures per DPB slot, with the SPS needed to crop them.
    slots: HashMap<u8, (Arc<Sps>, SlotPic)>,
    frames: VecDeque<Queued>,
    checkpoint: Vec<HeldPicture>,
    unoutput: HashSet<u8>,
    queued_bytes: usize,
    /// The first `offered` queued frames (`offered_bytes` bytes) were held
    /// back from a `receive` that one thread would have answered with them.
    offered: usize,
    offered_bytes: usize,
    /// Pictures are dropped until one that needs no earlier picture.
    recovering: bool,
    /// The recovery follows a flush (a seek), not damage: an all-intra
    /// picture of a packet flagged as a keyframe resumes it as well, as
    /// FFmpeg resumes at an I picture (its unmarked random access point).
    after_seek: bool,
    seek_resume: Option<SeekResume>,
    /// Slots of pictures decoded but never output (see `SeekResume`).
    suppressed: HashSet<u8>,
    threads: usize,
    /// Persistent worker pool shared across frames (`None` when `threads == 1`).
    pool: Option<rpv_core::pool::WorkerPool>,
    /// Batch sequence number of the current call.
    seq: u64,
    batches: VecDeque<Batch>,
    /// Running pictures, with the scratch bytes each worker holds.
    running: VecDeque<(rpv_core::pool::TaskHandle<()>, usize)>,
    /// Inputs are being replayed on the calling thread.
    replaying: bool,
    /// A worker failure was found where an error is being handled.
    rollback: bool,
    /// Errors found by a replay, reported one per `send`/`finish` call in
    /// the order one thread reported them.
    pending_errors: VecDeque<Error>,
    cancel: Arc<AtomicBool>,
    /// Sample planes of finished pictures, shared with the jobs.
    planes: Arc<picture::PlanePool>,
    /// The time an exact seek lands on (`set_seek_target`).
    seek_target: Option<i64>,
    /// A frame was received since the last flush.
    shown: bool,
    /// `finish` was the last call: no further frame will be queued.
    ended: bool,
    #[cfg(test)]
    decoded_attempts: usize,
    #[cfg(test)]
    gate: Arc<Gate>,
}

impl Decoder {
    /// Creates a decoder for one H.264 stream.
    pub fn new(info: &rpv_core::StreamInfo) -> Result<Self> {
        Ok(Self {
            parser: Parser::new(info)?,
            sps: BTreeMap::new(),
            pps: BTreeMap::new(),
            slots: HashMap::new(),
            frames: VecDeque::new(),
            checkpoint: Vec::new(),
            unoutput: HashSet::new(),
            queued_bytes: 0,
            offered: 0,
            offered_bytes: 0,
            recovering: false,
            after_seek: false,
            seek_resume: None,
            suppressed: HashSet::new(),
            threads: 1,
            pool: None,
            seq: 0,
            batches: VecDeque::new(),
            running: VecDeque::new(),
            replaying: false,
            rollback: false,
            seeking: false,
            pending_errors: VecDeque::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            planes: Arc::default(),
            seek_target: None,
            shown: false,
            ended: false,
            #[cfg(test)]
            decoded_attempts: 0,
            #[cfg(test)]
            gate: Arc::default(),
        })
    }

    /// Sets the number of pictures decoded concurrently: 1 to 16, or 0 for
    /// automatic (the available parallelism, at most 4). The output is
    /// identical for every count. Takes effect for the following calls;
    /// only an invalid count fails, and then nothing changes.
    pub fn set_threads(&mut self, threads: usize) -> Result<()> {
        let threads = match threads {
            0 => std::thread::available_parallelism().map_or(1, |n| n.get().min(4)),
            1..=MAX_THREADS => threads,
            _ => return Err(unsupported("thread count above 16")),
        };
        if threads == 1 {
            // Pending pictures must not wait for a replay that the
            // single-threaded path never performs; a failure among them
            // is reported by the next call.
            self.settle();
            self.pool = None;
        } else if let Some(pool) = &mut self.pool {
            let _ = pool.resize(threads);
        }
        self.threads = threads;
        Ok(())
    }

    /// While seeking, the first picture after a `flush` (or an error) is
    /// output as soon as it is reconstructed instead of when the reorder
    /// releases it; pictures that would precede it in display order (an
    /// IDR's leading pictures, before any seek target) are dropped. The
    /// order of every other frame is unchanged.
    pub fn set_seeking(&mut self, seeking: bool) {
        self.seeking = seeking;
        self.parser.set_early_first(seeking);
    }

    /// The presentation time an exact seek lands on, or `None`. While set,
    /// a frame before `target` that a later frame at or before `target`
    /// replaces is never output nor converted (nobody sees it: the picture
    /// shown at `target` is the last one at or before it). The first frame
    /// after a flush, the seek's preview, is still output, and so is the
    /// last frame before the target. A frame before `target` waits in the
    /// queue until the next frame shows whether it is replaced, or until
    /// `finish`.
    pub fn set_seek_target(&mut self, target: Option<i64>) {
        self.seek_target = target;
    }

    /// Whether the front frame is one a seek never shows: before the
    /// target, not the first frame after a flush, and replaced by the next
    /// queued frame, itself confirmed and at or before the target. `None`
    /// when that is not known yet (the next frame is not queued or not
    /// confirmed, and `finish` was not the last call).
    fn front_replaced(&self) -> Option<bool> {
        let Some(target) = self.seek_target else {
            return Some(false);
        };
        let front = self.frames.front()?;
        if !self.shown || front.frame.pts() >= target {
            return Some(false);
        }
        let confirmed = |q: &Queued| self.batches.front().is_none_or(|b| q.batch < b.seq);
        match self.frames.get(1) {
            Some(next) if confirmed(next) => Some(next.frame.pts() <= target),
            _ if self.ended => Some(false),
            _ => None,
        }
    }

    /// Reports `result` after the errors a replay found earlier, keeping
    /// one error per call in the order of one thread.
    fn surface(&mut self, result: Result<()>) -> Result<()> {
        if let Err(error) = result {
            self.pending_errors.push_back(error);
        }
        self.pending_errors.pop_front().map_or(Ok(()), Err)
    }

    fn parallel(&self) -> bool {
        self.threads > 1 && !self.replaying
    }

    /// Signals the end of the stream; pending pictures are decoded and
    /// queued, mirroring `BridgeVideoDecoder::finish`.
    ///
    /// With threads, an error of a picture decoded on a worker is reported
    /// by a later `send` or `finish` call: every error one thread reports
    /// is reported, one per call and in the same order. `finish` ends the
    /// stream, so it reports every error still left at once: the first
    /// one, with the later ones appended to its message after
    /// `LATER_ERRORS`. Nothing is left for a further call.
    pub fn finish(&mut self) -> Result<()> {
        self.ended = true;
        let result = self.finish_step();
        match self.surface(result) {
            Err(mut first) => {
                for later in self.pending_errors.drain(..) {
                    if let Error::Invalid(message) | Error::Unsupported(message) = &mut first {
                        message.push_str(LATER_ERRORS);
                        match later {
                            Error::Invalid(text) | Error::Unsupported(text) => {
                                message.push_str(&text)
                            }
                            other => message.push_str(&format!("{other:?}")),
                        }
                    }
                }
                Err(first)
            }
            ok => ok,
        }
    }

    fn finish_step(&mut self) -> Result<()> {
        if !self.parallel() {
            return self.finish_inner();
        }
        self.reap();
        if self.any_failed() {
            self.replay(Some(Input::Finish));
            return Ok(());
        }
        self.begin_batch(Input::Finish);
        let result = self.finish_inner();
        if self.rollback {
            self.replay(None);
            return Ok(());
        }
        // Every picture completes at the end of the stream.
        self.drain();
        if self.any_failed() {
            self.replay(None);
            return Ok(());
        }
        result
    }

    fn finish_inner(&mut self) -> Result<()> {
        if self.recovering {
            return Ok(());
        }
        self.checkpoint = self.pending_complete();
        let mut events = match self.parser.end_access_unit() {
            Ok(events) => events,
            Err(error) => {
                if self.barrier() {
                    return Err(error);
                }
                self.preserve_checkpoint();
                self.reset_references(false);
                return Err(error);
            }
        };
        events.extend(self.parser.flush());
        let result = self.handle(events);
        if self.rollback {
            return result;
        }
        if result.is_err() {
            self.preserve_checkpoint();
        } else {
            self.checkpoint.clear();
        }
        result
    }

    fn pending_complete(&self) -> Vec<HeldPicture> {
        self.parser
            .pending_outputs()
            .into_iter()
            .filter(|(slot, _)| !self.suppressed.contains(slot))
            .filter_map(|(slot, pts)| {
                self.slots
                    .get(&slot)
                    .map(|(sps, decoded)| (sps.clone(), decoded.clone(), pts))
            })
            .collect()
    }

    fn preserve_checkpoint(&mut self) {
        for picture in self.checkpoint.drain(..) {
            let frame = QueuedFrame::Held(picture);
            self.queued_bytes += frame.bytes();
            self.frames.push_back(Queued {
                batch: self.seq,
                frame,
            });
        }
        let (frames, bytes) = self.queue_usage();
        debug_assert!(frames <= MAX_OUTPUT_FRAMES);
        debug_assert!(bytes <= MAX_OUTPUT_BYTES);
    }

    fn reconstruction_bytes(&self) -> usize {
        let mut seen = HashSet::new();
        let retained = self
            .slots
            .values()
            .flat_map(|(_, s)| s.decoded_parts().into_iter().flatten())
            .chain(
                self.checkpoint
                    .iter()
                    .flat_map(|(_, s, _)| s.decoded_parts().into_iter().flatten()),
            )
            .chain(
                self.frames
                    .iter()
                    .flat_map(|f| match &f.frame {
                        QueuedFrame::Held((_, s, _)) => s.decoded_parts(),
                        _ => [None, None],
                    })
                    .flatten(),
            );
        retained
            .filter(|d| seen.insert(Arc::as_ptr(d)))
            .map(|d| d.storage_bytes())
            .sum()
    }

    /// Bytes that only the threaded mode keeps alive, beyond
    /// `reconstruction_bytes`: the scratch picture of every running worker
    /// and the decoded pictures retained only by unconfirmed batches
    /// (their pictures and snapshots) or by outputs waiting for their
    /// picture after it left the DPB.
    fn threaded_bytes(&self) -> usize {
        let mut seen: HashSet<*const Decoded> = self
            .slots
            .values()
            .flat_map(|(_, s)| s.decoded_parts().into_iter().flatten())
            .chain(
                self.checkpoint
                    .iter()
                    .flat_map(|(_, s, _)| s.decoded_parts().into_iter().flatten()),
            )
            .chain(
                self.frames
                    .iter()
                    .flat_map(|f| match &f.frame {
                        QueuedFrame::Held((_, s, _)) => s.decoded_parts(),
                        _ => [None, None],
                    })
                    .flatten(),
            )
            .map(Arc::as_ptr)
            .collect();
        let pending = self
            .frames
            .iter()
            .flat_map(|f| match &f.frame {
                QueuedFrame::Pending((_, s, _)) => s.decoded_parts(),
                _ => [None, None],
            })
            .flatten();
        let batches = self.batches.iter().flat_map(|b| {
            b.pictures
                .iter()
                .chain(
                    b.snapshot
                        .slots
                        .values()
                        .flat_map(|(_, s)| s.decoded_parts().into_iter().flatten()),
                )
                .chain(
                    b.snapshot
                        .checkpoint
                        .iter()
                        .flat_map(|(_, s, _)| s.decoded_parts().into_iter().flatten()),
                )
        });
        let retained: usize = pending
            .chain(batches)
            .filter(|d| seen.insert(Arc::as_ptr(d)))
            .map(|d| d.storage_bytes())
            .sum();
        retained
            + self
                .running
                .iter()
                .map(|(_, scratch)| scratch)
                .sum::<usize>()
    }

    /// Releases what only the threaded mode keeps alive: waits for every
    /// running picture, confirms the finished batches before the current
    /// call's and crops the outputs whose picture is complete. What
    /// remains is the current call's snapshot.
    fn make_room(&mut self) {
        for (handle, _) in self.running.drain(..) {
            let _ = handle.join();
        }
        while self.batches.len() > 1
            && self
                .batches
                .front()
                .is_some_and(|b| b.pictures.iter().all(|d| d.complete()))
        {
            self.batches.pop_front();
        }
        for queued in &mut self.frames {
            if let QueuedFrame::Pending((sps, slot, pts)) = &queued.frame
                && slot.complete()
            {
                queued.frame = QueuedFrame::Ready(crop_slot(slot, sps, *pts));
            }
        }
    }

    /// Applies `SeekResume` to a picture about to be decoded. Returns
    /// whether it is dropped from the output; a leading picture is not
    /// decoded either (it becomes a gray gap filler), as it may reference
    /// pictures from before the seek point.
    fn seek_filter(&mut self, pic: &mut ParserPicture) -> bool {
        if pic.header.flags.complementary_field_pair() != 0 {
            return self.suppressed.contains(&pic.slot);
        }
        let Some(resume) = &mut self.seek_resume else {
            return false;
        };
        if pic.missing {
            return false;
        }
        if pic
            .slices
            .iter()
            .any(|s| s.idr || s.mmco.iter().any(|m| m.0 == 5))
        {
            self.seek_resume = None;
            return false;
        }
        let order = picture_order(pic);
        let depth = self.parser.reorder_depth();
        let Some(start) = resume.order else {
            resume.order = Some(order);
            resume.step(order, depth);
            return false;
        };
        let shown = resume.out;
        resume.step(order, depth);
        if order < start {
            pic.missing = true;
            return true;
        }
        !shown
    }

    fn reset_references(&mut self, keep_random_access: bool) {
        self.recovering = !self.parser.recover_after_error(keep_random_access);
        // Damage after decoding resumed waits for an IDR or a recovery
        // point again; before, the seek still resumes at a keyframe.
        self.after_seek &= self.recovering;
        self.seek_resume = None;
        self.slots.clear();
        self.unoutput.clear();
        self.suppressed.clear();
    }

    /// Output queue entries and bytes that count against the budgets: the
    /// ones one thread would still hold for this caller. Frames held back
    /// from a `receive` that one thread would have answered with them
    /// (`offered`) do not count; every other held frame does.
    fn queue_usage(&self) -> (usize, usize) {
        (
            self.frames.len() - self.offered,
            self.queued_bytes - self.offered_bytes,
        )
    }

    /// Whether the oldest queued frame waits for an unconfirmed batch.
    fn front_held(&self) -> bool {
        match (self.frames.front(), self.batches.front()) {
            (Some(frame), Some(batch)) => frame.batch >= batch.seq,
            _ => false,
        }
    }

    /// Marks every queued frame as handed out, as one thread would have
    /// after the caller drained the queue.
    fn offer_all(&mut self) {
        self.offered = self.frames.len();
        self.offered_bytes = self.queued_bytes;
    }

    fn handle(&mut self, events: Vec<Event>) -> Result<()> {
        let count = self.frames.len();
        let bytes = self.queued_bytes;
        let result = self.handle_inner(events);
        if result.is_err() {
            if self.barrier() {
                return result;
            }
            self.frames.truncate(count);
            self.queued_bytes = bytes;
            self.reset_references(true);
        }
        result
    }

    fn handle_inner(&mut self, mut events: Vec<Event>) -> Result<()> {
        prune_obsolete_missing(&mut events);
        let mut work = 0usize;
        for event in events {
            match event {
                Event::Params(p) => {
                    let Params { sps, pps } = p;
                    self.sps.insert(sps.id, sps);
                    self.pps.insert(pps.id, pps);
                }
                Event::Decode(mut pic) => {
                    #[cfg(test)]
                    {
                        self.decoded_attempts += 1;
                    }
                    let suppress = self.seek_filter(&mut pic);
                    let sps = self
                        .sps
                        .get(&pic.header.seq_parameter_set_id)
                        .ok_or_else(|| invalid("picture without SPS"))?
                        .clone();
                    let pps = self
                        .pps
                        .get(&pic.header.pic_parameter_set_id)
                        .ok_or_else(|| invalid("picture without PPS"))?
                        .clone();
                    check_scope(&sps, &pps, &pic)?;
                    let bytes = picture_storage_budget(&sps, pic.slices.len())?;
                    if bytes > MAX_RECONSTRUCTION_BYTES.saturating_sub(work) {
                        return Err(unsupported("packet reconstruction work budget exceeded"));
                    }
                    work += bytes;
                    let is_complementary = pic.header.flags.complementary_field_pair() != 0;
                    let field_pic = pic.header.flags.field_pic_flag() != 0;
                    let bottom = pic.header.flags.bottom_field_flag() != 0;
                    if is_complementary {
                        let valid_slot = matches!(
                            self.slots.get(&pic.slot),
                            Some((_, SlotPic::Fields { top, bottom: bot }))
                                if if bottom { bot.is_none() } else { top.is_none() }
                        );
                        if !valid_slot {
                            return Err(invalid(
                                "complementary field without matching first field",
                            ));
                        }
                    } else if self.slots.contains_key(&pic.slot) {
                        return Err(invalid("slot reused before it was freed"));
                    }
                    if bytes > MAX_RECONSTRUCTION_BYTES.saturating_sub(self.reconstruction_bytes())
                    {
                        return Err(unsupported("recovery/DPB memory budget exceeded"));
                    }
                    // Pictures only the threaded mode keeps alive must fit as well;
                    // waiting for them keeps the result that of one thread.
                    if self.parallel()
                        && bytes
                            > MAX_RECONSTRUCTION_BYTES
                                .saturating_sub(self.reconstruction_bytes() + self.threaded_bytes())
                    {
                        self.make_room();
                    }
                    if !pic.missing && !is_complementary {
                        let pending_bytes: usize = self
                            .unoutput
                            .iter()
                            .map(|slot| {
                                output_bytes(&self.slots[slot].0).expect("validated geometry")
                            })
                            .sum();
                        let (queued, queued_bytes) = self.queue_usage();
                        if queued + self.unoutput.len() >= MAX_OUTPUT_FRAMES
                            || output_bytes(&sps)?
                                > MAX_OUTPUT_BYTES.saturating_sub(queued_bytes + pending_bytes)
                        {
                            return Err(unsupported(
                                "complete picture/output credit budget exceeded",
                            ));
                        }
                    }
                    let slot = pic.slot;
                    let missing = pic.missing;
                    let x264_build = pic.x264_build;
                    let (decoded, job) = prepare(
                        &self.slots,
                        &sps,
                        &pps,
                        Arc::new(pic),
                        &self.cancel,
                        x264_build,
                        &self.planes,
                    )?;
                    if let Some(job) = job {
                        if self.parallel() {
                            self.spawn(job, bytes);
                        } else {
                            job.run()?;
                        }
                    }
                    if !is_complementary {
                        if suppress {
                            self.suppressed.insert(slot);
                        } else {
                            self.suppressed.remove(&slot);
                            if !missing {
                                self.unoutput.insert(slot);
                            }
                        }
                    }
                    if is_complementary {
                        let (_, existing) = self.slots.get(&slot).expect("validated slot");
                        let merged = match existing {
                            SlotPic::Fields { top, bottom: bot } => {
                                if bottom {
                                    SlotPic::Fields {
                                        top: top.clone(),
                                        bottom: Some(decoded),
                                    }
                                } else {
                                    SlotPic::Fields {
                                        top: Some(decoded),
                                        bottom: bot.clone(),
                                    }
                                }
                            }
                            SlotPic::Frame(_) => unreachable!("validated field slot"),
                        };
                        self.slots.insert(slot, (sps, merged));
                    } else {
                        let entry = if field_pic {
                            if bottom {
                                SlotPic::Fields {
                                    top: None,
                                    bottom: Some(decoded),
                                }
                            } else {
                                SlotPic::Fields {
                                    top: Some(decoded),
                                    bottom: None,
                                }
                            }
                        } else {
                            SlotPic::Frame(decoded)
                        };
                        if self.slots.insert(slot, (sps, entry)).is_some() {
                            return Err(invalid("slot reused before it was freed"));
                        }
                    }
                }
                Event::Output { slot, .. } if self.suppressed.remove(&slot) => {}
                Event::Output { slot, pts } => {
                    // The picture stays in the DPB: with output reordering
                    // it can be output while it is still a reference for
                    // later pictures, so only Free releases it.
                    let (sps, slot_pic) = self
                        .slots
                        .get(&slot)
                        .ok_or_else(|| invalid("output of an unknown slot"))?;
                    let bytes = output_bytes(sps)?;
                    let (queued, queued_bytes) = self.queue_usage();
                    if queued >= MAX_OUTPUT_FRAMES
                        || bytes > MAX_OUTPUT_BYTES.saturating_sub(queued_bytes)
                    {
                        return Err(unsupported("decoded output queue budget exceeded"));
                    }
                    // A frame before a seek target is converted only if it
                    // is received: a later frame may replace it unseen.
                    let early = self.seek_target.is_some_and(|target| pts < target);
                    let frame = if slot_pic.complete() && !early {
                        QueuedFrame::Ready(crop_slot(slot_pic, sps, pts))
                    } else {
                        QueuedFrame::Pending((sps.clone(), slot_pic.clone(), pts))
                    };
                    self.frames.push_back(Queued {
                        batch: self.seq,
                        frame,
                    });
                    self.unoutput.remove(&slot);
                    self.queued_bytes += bytes;
                }
                Event::Free { slot } => {
                    self.slots.remove(&slot);
                    self.unoutput.remove(&slot);
                    self.suppressed.remove(&slot);
                }
            }
        }
        Ok(())
    }

    /// Starts a picture on a worker thread, first waiting for the oldest
    /// running picture when every thread is busy.
    fn spawn(&mut self, mut job: Job, scratch: usize) {
        job.split = true;
        #[cfg(test)]
        {
            job.gate = Some(self.gate.clone());
        }
        while self.running.len() >= self.threads {
            if let Some((handle, _)) = self.running.pop_front() {
                let _ = handle.join();
            }
        }
        let Some(batch) = self.batches.back_mut() else {
            // Every threaded call opens a batch first; never reached.
            let _ = job.run();
            return;
        };
        batch.pictures.push(job.out.0.clone());
        // Lazily initialize or resize the persistent pool; a failure drops `job`, marking its
        // picture failed so the batch replays cleanly on the calling thread.
        let pool_ok = match &mut self.pool {
            Some(pool) if pool.len() == self.threads => true,
            Some(pool) => pool.resize(self.threads).is_ok(),
            None => match rpv_core::pool::WorkerPool::new("h264sw", self.threads) {
                Ok(pool) => {
                    self.pool = Some(pool);
                    true
                }
                Err(_) => false,
            },
        };
        if pool_ok && let Some(pool) = &self.pool {
            let handle = pool.submit(move || {
                let _ = job.run();
            });
            self.running.push_back((handle, scratch));
        }
    }

    fn begin_batch(&mut self, input: Input) {
        if self.batches.len() >= MAX_BATCHES {
            self.drain();
        }
        self.seq += 1;
        self.batches.push_back(Batch {
            seq: self.seq,
            snapshot: Snapshot {
                parser: self.parser.clone(),
                sps: self.sps.clone(),
                pps: self.pps.clone(),
                slots: self.slots.clone(),
                checkpoint: self.checkpoint.clone(),
                unoutput: self.unoutput.clone(),
                recovering: self.recovering,
                after_seek: self.after_seek,
                seek_resume: self.seek_resume.clone(),
                suppressed: self.suppressed.clone(),
            },
            input,
            pictures: Vec::new(),
            drained: false,
        });
    }

    /// Joins finished workers and confirms the batches whose pictures, and
    /// every earlier batch's, are complete.
    fn reap(&mut self) {
        while self.running.front().is_some_and(|(h, _)| h.is_finished()) {
            if let Some((handle, _)) = self.running.pop_front() {
                let _ = handle.join();
            }
        }
        while self
            .batches
            .front()
            .is_some_and(|b| b.pictures.iter().all(|d| d.complete()))
        {
            self.batches.pop_front();
        }
    }

    /// Waits for every running picture.
    fn drain(&mut self) {
        for (handle, _) in self.running.drain(..) {
            let _ = handle.join();
        }
        self.reap();
    }

    fn any_failed(&self) -> bool {
        self.batches
            .iter()
            .any(|b| b.pictures.iter().any(|d| d.has_failed()))
    }

    /// Before handling an error of the current call in the threaded mode:
    /// waits for every picture and reports whether an earlier one failed,
    /// in which case the call must be replayed instead (one thread would
    /// have stopped at that failure first).
    fn barrier(&mut self) -> bool {
        if !self.parallel() {
            return false;
        }
        self.drain();
        self.rollback = self.any_failed();
        self.rollback
    }

    /// Restores the state before the first batch with a failed picture and
    /// replays that batch, the later ones and `extra` on this thread. Every
    /// error of the replay is queued for the caller, in order.
    fn replay(&mut self, extra: Option<Input>) {
        self.rollback = false;
        self.drain();
        let mut inputs = Vec::with_capacity(self.batches.len() + 1);
        if let Some(first) = self.batches.front() {
            let first_seq = first.seq;
            let batches: Vec<Batch> = self.batches.drain(..).collect();
            let mut batches = batches.into_iter();
            let first = batches.next().expect("non-empty");
            let Snapshot {
                parser,
                sps,
                pps,
                slots,
                checkpoint,
                unoutput,
                recovering,
                after_seek,
                seek_resume,
                suppressed,
            } = first.snapshot;
            self.parser = parser;
            // The snapshot may predate the end of a seek: the mode is the current one.
            self.parser.set_early_first(self.seeking);
            self.sps = sps;
            self.pps = pps;
            self.slots = slots;
            self.checkpoint = checkpoint;
            self.unoutput = unoutput;
            self.recovering = recovering;
            self.after_seek = after_seek;
            self.seek_resume = seek_resume;
            self.suppressed = suppressed;
            self.frames.retain(|f| f.batch < first_seq);
            self.queued_bytes = self.frames.iter().map(|f| f.frame.bytes()).sum();
            self.offered = self.offered.min(self.frames.len());
            self.offered_bytes = self
                .frames
                .iter()
                .take(self.offered)
                .map(|f| f.frame.bytes())
                .sum();
            inputs.push((first.input, first.drained));
            inputs.extend(batches.map(|b| (b.input, b.drained)));
        }
        inputs.extend(extra.map(|input| (input, false)));
        self.replaying = true;
        for (input, drained) in inputs {
            let step = match input {
                Input::Packet(pkt) => self.send_step(&pkt),
                Input::Finish => self.finish_step(),
            };
            if let Err(error) = step {
                self.pending_errors.push_back(error);
            }
            // The caller drained the queue after this call.
            if drained {
                self.offer_all();
            }
        }
        self.replaying = false;
    }

    /// Waits for every picture, replaying a failed batch on this thread.
    fn settle(&mut self) {
        self.drain();
        if self.any_failed() {
            self.replay(None);
        }
    }

    fn send_step(&mut self, pkt: &rpv_core::Packet) -> Result<()> {
        if !self.parallel() {
            return self.send_inner(pkt);
        }
        self.reap();
        if self.any_failed() {
            self.replay(Some(Input::Packet(pkt.clone())));
            return Ok(());
        }
        self.begin_batch(Input::Packet(pkt.clone()));
        let result = self.send_inner(pkt);
        if self.rollback {
            self.replay(None);
            return Ok(());
        }
        result
    }

    fn send_inner(&mut self, pkt: &rpv_core::Packet) -> Result<()> {
        self.checkpoint = self.pending_complete();
        let mut events = match self.parser.push(pkt) {
            Ok(events) => events,
            Err(error) => {
                if self.barrier() {
                    return Err(error);
                }
                self.preserve_checkpoint();
                self.reset_references(false);
                return Err(error);
            }
        };
        if self.recovering {
            let after_seek = self.after_seek;
            let random_access = |p: &ParserPicture| {
                p.slices.iter().any(|s| s.idr)
                    || p.recovery.is_some() && p.slices.iter().all(|s| s.kind % 5 == 2)
            };
            let boundary = events.iter().position(
                |e| matches!(e, Event::Decode(p) if random_access(p) || after_seek && p.keyframe),
            );
            if let Some(boundary) = boundary {
                if let Event::Decode(p) = &events[boundary]
                    && !random_access(p)
                {
                    self.seek_resume = Some(SeekResume::default());
                    // Pictures dropped before it stay in the parser's DPB
                    // (no IDR empties it): never output them.
                    for event in &events[..boundary] {
                        match event {
                            Event::Decode(p) => {
                                self.suppressed.insert(p.slot);
                            }
                            Event::Output { slot, .. } | Event::Free { slot } => {
                                self.suppressed.remove(slot);
                            }
                            Event::Params(_) => {}
                        }
                    }
                }
                let mut index = 0;
                events.retain(|event| {
                    let keep = index >= boundary || matches!(event, Event::Params(_));
                    index += 1;
                    keep
                });
            } else if self.parser.pending_random_access()
                || after_seek && self.parser.pending_keyframe()
            {
                if !self.parser.pending_random_access() {
                    self.seek_resume = Some(SeekResume::default());
                }
                self.parser.restart_at_pending();
                events.retain(|event| matches!(event, Event::Params(_)));
            } else {
                self.reset_references(false);
                return Ok(());
            }
            self.recovering = false;
            self.after_seek = false;
        }
        let result = self.handle(events);
        if self.rollback {
            return result;
        }
        if result.is_err() {
            self.preserve_checkpoint();
        } else {
            self.checkpoint.clear();
        }
        result
    }

    /// Cancels and joins every running picture.
    fn stop_workers(&mut self) {
        #[cfg(test)]
        self.gate.set(false);
        self.cancel.store(true, Ordering::Relaxed);
        for (handle, _) in self.running.drain(..) {
            let _ = handle.join();
        }
        self.cancel = Arc::new(AtomicBool::new(false));
        self.batches.clear();
        self.rollback = false;
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop_workers();
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &rpv_core::Packet) -> Result<()> {
        self.ended = false;
        let result = self.send_step(pkt);
        self.surface(result)
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        if !self.batches.is_empty() {
            self.reap();
            // Frames held for this caller beyond the budgets: wait for
            // their pictures instead of holding more, which bounds the
            // queue at the budget plus one call's outputs.
            if self.front_held()
                && (self.frames.len() > MAX_OUTPUT_FRAMES || self.queued_bytes > MAX_OUTPUT_BYTES)
            {
                self.drain();
            }
            // A failed picture would hold its frames back for good when
            // no further call comes: replay now, the error is reported by
            // the next `send`/`finish`.
            if self.any_failed() {
                self.replay(None);
            }
        }
        loop {
            // Frames of unconfirmed batches wait: a failure there replays
            // them. So does a frame a seek may never show until the next
            // frame tells.
            let replaced = self.front_replaced();
            if self.frames.is_empty() || self.front_held() || replaced.is_none() {
                self.offer_all();
                if let Some(batch) = self.batches.back_mut() {
                    batch.drained |= batch.seq == self.seq;
                }
                return Ok(None);
            }
            let Some(queued) = self.frames.pop_front() else {
                return Ok(None);
            };
            let bytes = queued.frame.bytes();
            self.queued_bytes -= bytes;
            if self.offered > 0 {
                self.offered -= 1;
                self.offered_bytes -= bytes;
            }
            if replaced == Some(true) {
                // Dropped unconverted, as if received and discarded.
                continue;
            }
            self.shown = true;
            return Ok(Some(queued.frame.materialize()));
        }
    }

    /// Discards everything before the flush: queued frames, frames held
    /// for pictures still decoding on workers (one thread would have
    /// handed those out already; call `finish` and drain first to keep
    /// them), the failures of those pictures and errors not reported yet,
    /// which belong to data before the flush.
    fn flush(&mut self) {
        self.stop_workers();
        self.pending_errors.clear();
        self.parser.reset();
        self.slots.clear();
        self.frames.clear();
        self.checkpoint.clear();
        self.unoutput.clear();
        self.queued_bytes = 0;
        self.offered = 0;
        self.offered_bytes = 0;
        self.recovering = true;
        self.after_seek = true;
        self.seek_resume = None;
        self.suppressed.clear();
        self.shown = false;
        self.ended = false;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rpv_h264::syntax::Slice;

    pub(crate) fn test_sps() -> Sps {
        Sps {
            profile: 66,
            constraints: 0,
            level: 10,
            id: 0,
            chroma: 1,
            separate_plane: false,
            depth_luma: 8,
            depth_chroma: 8,
            qp_bypass: false,
            scaling_present: false,
            scaling: flat_scaling(),
            log2_frame_num: 4,
            poc_type: 2,
            log2_poc: 4,
            delta_always_zero: false,
            offset_non_ref: 0,
            offset_top_bottom: 0,
            offsets: Vec::new(),
            max_refs: 1,
            gaps_allowed: false,
            width_mbs: 2,
            height_map_units: 2,
            frame_only: true,
            mbaff: false,
            direct_8x8: true,
            crop: [0; 4],
            width: 32,
            height: 32,
            vui: None,
        }
    }

    fn flat_scaling() -> rpv_h264::ash::vk::native::StdVideoH264ScalingLists {
        rpv_h264::ash::vk::native::StdVideoH264ScalingLists {
            scaling_list_present_mask: 0,
            use_default_scaling_matrix_mask: 0,
            ScalingList4x4: [[16; 16]; 6],
            ScalingList8x8: [[16; 64]; 6],
        }
    }

    pub(crate) fn test_pps() -> Pps {
        Pps {
            id: 0,
            sps_id: 0,
            entropy: false,
            bottom_poc: false,
            groups: 1,
            map_type: 0,
            change_rate: 1,
            group_data: Vec::new(),
            default_refs: [1; 2],
            weighted: false,
            weighted_bipred: 0,
            init_qp: 0,
            init_qs: 0,
            chroma_qp: 0,
            second_chroma_qp: 0,
            deblock: false,
            constrained_intra: false,
            redundant: false,
            transform8: false,
            scaling_present: false,
            scaling: flat_scaling(),
        }
    }

    pub(crate) fn test_picture() -> ParserPicture {
        let slices = vec![Slice {
            first_mb: 0,
            kind: 2,
            pps_id: 0,
            frame_num: 0,
            field: false,
            bottom: false,
            idr: true,
            idr_id: 0,
            reference: true,
            poc_lsb: 0,
            delta_bottom: 0,
            delta: [0; 2],
            no_prior_output: false,
            long_term: false,
            adaptive: false,
            mmco: Vec::new(),
            modifications: [Vec::new(), Vec::new()],
            active_refs: [1; 2],
            direct_spatial: false,
            init_idc: 0,
            weights: None,
            qp_delta: 0,
            disable_deblock: 0,
            alpha_offset: 0,
            beta_offset: 0,
            header_bits: 0,
        }];
        let header = rpv_h264::picture_header(&slices[0], 0, 0, [0, 0]);
        ParserPicture {
            hdr: Default::default(),
            header,
            slices,
            bitstream: Vec::new(),
            offsets: Vec::new(),
            slot: 0,
            references: Vec::new(),
            field_refs: Vec::new(),
            pts: 0,
            missing: false,
            keyframe: false,
            recovery: None,
            x264_build: None,
            pic_struct: None,
            scan_mode: rpv_core::ScanMode::Unknown,
        }
    }

    /// The packets of a fixture of `tests/data`, numbered as their pts.
    fn fixture(name: &str) -> (rpv_core::StreamInfo, Vec<rpv_core::Packet>) {
        use rpv_core::Demuxer;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name);
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == rpv_core::StreamKind::Video)
            .unwrap()
            .clone();
        let mut packets = Vec::new();
        while let Some(mut packet) = demux.read_packet().unwrap() {
            if packet.stream == info.index {
                packet.pts = Some(packets.len() as i64);
                packets.push(packet);
            }
        }
        (info, packets)
    }

    fn drain_pts(dec: &mut Decoder) -> Vec<i64> {
        let mut pts = Vec::new();
        while let Some(frame) = dec.receive().unwrap() {
            pts.push(frame.pts);
        }
        pts
    }

    impl Decoder {
        /// Waits for the running pictures without confirming batches, as
        /// if they finished between two calls of the caller.
        fn wait_workers(&mut self) {
            self.gate.set(false);
            for (handle, _) in self.running.drain(..) {
                let _ = handle.join();
            }
        }
    }

    /// Recycled sample planes are not cleared: a pool full of sentinel
    /// samples must never reach an output, and every reused set must come
    /// back fully overwritten.
    #[test]
    fn recycled_planes_never_leak_old_samples() {
        const SENTINEL: u16 = 0xDEAD;
        let decode = |info: &rpv_core::StreamInfo,
                      packets: &[rpv_core::Packet],
                      threads: usize,
                      dirty: Option<&picture::Planes>| {
            let mut dec = Decoder::new(info).unwrap();
            dec.set_threads(threads).unwrap();
            if let Some(set) = dirty {
                for _ in 0..4 {
                    dec.planes.put(set.clone());
                }
            }
            let mut frames = Vec::new();
            for packet in packets {
                dec.send(packet).unwrap();
                while let Some(frame) = dec.receive().unwrap() {
                    frames.push((
                        frame.pts,
                        frame
                            .planes
                            .iter()
                            .map(|p| p.data.clone())
                            .collect::<Vec<_>>(),
                    ));
                }
            }
            dec.finish().unwrap();
            while let Some(frame) = dec.receive().unwrap() {
                frames.push((
                    frame.pts,
                    frame
                        .planes
                        .iter()
                        .map(|p| p.data.clone())
                        .collect::<Vec<_>>(),
                ));
            }
            (frames, dec)
        };
        let mut cases = 0;
        for name in [
            "synth-high10-cabac.h264",
            "high8-inter-cavlc.h264",
            "hi10-weighted-fade.h264",
            "yuv420p10le-cabac-lossless.h264",
            "yuv422p10le-cabac-tools.h264",
            "yuv444p-cabac-odd.h264",
            "yuv444p10le-cabac-odd.h264",
        ] {
            let (info, packets) = fixture(name);
            for threads in [1, 4] {
                let (clean, mut dec) = decode(&info, &packets, threads, None);
                assert!(!clean.is_empty(), "{name}: no frames");
                dec.wait_workers();
                let pool = dec.planes.clone();
                drop(dec);
                let mut set = pool
                    .take()
                    .unwrap_or_else(|| panic!("{name}: no plane set recycled"));
                for plane in &mut set {
                    plane.fill(SENTINEL);
                }
                let (dirty, mut dec) = decode(&info, &packets, threads, Some(&set));
                assert!(dirty == clean, "{name}, {threads} threads: output differs");
                dec.wait_workers();
                let pool = dec.planes.clone();
                drop(dec);
                let mut overwritten = 0;
                while let Some(set) = pool.take() {
                    let old: usize = set
                        .iter()
                        .map(|p| p.iter().filter(|&&s| s == SENTINEL).count())
                        .sum();
                    let total: usize = set.iter().map(Vec::len).sum();
                    assert!(old == 0 || old == total, "{name}: partly reused set");
                    overwritten += usize::from(old == 0);
                }
                assert!(overwritten > 0, "{name}, {threads} threads: no set reused");
                cases += 1;
            }
        }
        assert_eq!(cases, 14);
    }

    /// A picture that completes after the caller's `receive` and before
    /// its next `send` was held from that `receive`; one thread would have
    /// handed it out, so it must not count against the output budgets
    /// (a valid stream then failed only with threads).
    #[test]
    fn frames_held_from_a_draining_caller_count_like_one_thread() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let mut single = Decoder::new(&info).unwrap();
        let mut threaded = Decoder::new(&info).unwrap();
        threaded.set_threads(4).unwrap();
        let (mut one, mut many) = (Vec::new(), Vec::new());
        for packet in &packets {
            threaded.gate.set(true);
            single.send(packet).unwrap();
            threaded.send(packet).unwrap();
            assert_eq!(
                threaded.queue_usage(),
                single.queue_usage(),
                "pts {:?}",
                packet.pts
            );
            one.extend(drain_pts(&mut single));
            many.extend(drain_pts(&mut threaded));
            threaded.wait_workers();
        }
        single.finish().unwrap();
        threaded.finish().unwrap();
        one.extend(drain_pts(&mut single));
        many.extend(drain_pts(&mut threaded));
        assert_eq!(many, one);
        assert!(one.len() == packets.len());
    }

    /// `packet` cut right after its first slice header: the picture fails
    /// during reconstruction, on a worker thread when threaded.
    fn truncated(packets: &[rpv_core::Packet], packet: &rpv_core::Packet) -> rpv_core::Packet {
        let nals = rpv_h264::nal_units(&packets[0].data, 0).unwrap();
        let sps =
            rpv_h264::syntax::parse_sps(nals.iter().find(|n| n[0] & 31 == 7).unwrap()).unwrap();
        let pps = rpv_h264::syntax::parse_pps(nals.iter().find(|n| n[0] & 31 == 8).unwrap(), &sps)
            .unwrap();
        let mut bad = packet.clone();
        let nals = rpv_h264::nal_units(&bad.data, 0).unwrap();
        let nal = nals.iter().find(|n| matches!(n[0] & 31, 1 | 5)).unwrap();
        let header = rpv_h264::syntax::parse_slice(nal, &sps, &pps).unwrap();
        let end =
            nal.as_ptr() as usize - bad.data.as_ptr() as usize + 1 + header.header_bits.div_ceil(8);
        bad.data.truncate(end);
        bad
    }

    fn with_pts(packet: &rpv_core::Packet, pts: i64) -> rpv_core::Packet {
        let mut packet = packet.clone();
        packet.pts = Some(pts);
        packet
    }

    /// The message of each error one reported error stands for.
    fn messages(error: &Error) -> Vec<String> {
        match error {
            Error::Invalid(m) | Error::Unsupported(m) => {
                m.split(LATER_ERRORS).map(str::to_owned).collect()
            }
            other => vec![format!("{other:?}")],
        }
    }

    /// Errors of the calling sequence: the messages of the failing calls
    /// so far, then those `finish` reports; a second `finish` succeeds.
    fn errors_after(dec: &mut Decoder, mut errors: Vec<String>) -> Vec<String> {
        if let Err(e) = dec.finish() {
            errors.extend(messages(&e));
        }
        assert!(dec.finish().is_ok(), "errors left after finish");
        errors
    }

    /// How many errors one reported error stands for: errors still queued
    /// at the end of the stream are folded into the one `finish` reports.
    fn reported(error: &Error) -> usize {
        1 + format!("{error:?}").matches(LATER_ERRORS).count()
    }

    /// A caller that calls `finish` once at the end of the stream learns
    /// of every error one thread reported, and a second call succeeds.
    #[test]
    fn one_finish_reports_every_late_error() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let inputs = [
            packets[0].clone(),
            with_pts(&truncated(&packets, &packets[2]), 2),
            with_pts(&packets[0], 1000),
            with_pts(&truncated(&packets, &packets[2]), 1002),
        ];
        let run = |threads: usize| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            dec.gate.set(threads > 1);
            let mut errors = 0;
            for packet in &inputs {
                errors += dec.send(packet).err().map_or(0, |e| reported(&e));
                drain_pts(&mut dec);
            }
            dec.gate.set(false);
            errors += dec.finish().err().map_or(0, |e| reported(&e));
            drain_pts(&mut dec);
            assert!(
                dec.finish().is_ok(),
                "{threads} threads: errors left after finish"
            );
            errors
        };
        let single = run(1);
        assert!(single >= 2);
        assert_eq!(run(4), single);
        assert_eq!(run(8), single);
    }

    /// Errors found before a flush belong to the data before it: after a
    /// seek the decoder reports what one thread reports, nothing older.
    #[test]
    fn flush_discards_queued_errors() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let inputs = [
            packets[0].clone(),
            with_pts(&truncated(&packets, &packets[2]), 2),
            with_pts(&packets[0], 1000),
        ];
        let restart: Vec<_> = packets
            .iter()
            .map(|p| with_pts(p, 2000 + p.pts.unwrap()))
            .collect();
        let run = |threads: usize| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            dec.gate.set(threads > 1);
            for packet in &inputs {
                let _ = dec.send(packet);
                drain_pts(&mut dec);
            }
            // The failure is found here and replayed; its error is queued.
            dec.wait_workers();
            drain_pts(&mut dec);
            dec.flush();
            let mut results = Vec::new();
            for packet in &restart {
                results.push(dec.send(packet).is_ok());
                drain_pts(&mut dec);
            }
            results.push(dec.finish().is_ok());
            results
        };
        assert_eq!(run(4), run(1));
        assert_eq!(run(8), run(1));
    }

    /// Two pictures that fail on workers before either failure is seen:
    /// one thread reports one error per failing packet, in order, and so
    /// must the threaded mode (later, but none merged or lost).
    #[test]
    fn threaded_errors_match_one_thread_in_count_and_order() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let inputs = [
            packets[0].clone(),
            with_pts(&truncated(&packets, &packets[2]), 2),
            with_pts(&packets[0], 1000),
            with_pts(&truncated(&packets, &packets[2]), 1002),
        ];
        let run = |threads: usize| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            dec.gate.set(threads > 1);
            let (mut frames, mut errors) = (Vec::new(), Vec::new());
            for packet in &inputs {
                if let Err(e) = dec.send(packet) {
                    errors.extend(messages(&e));
                }
                frames.extend(drain_pts(&mut dec));
            }
            dec.gate.set(false);
            let errors = errors_after(&mut dec, errors);
            frames.extend(drain_pts(&mut dec));
            (frames, errors)
        };
        let single = run(1);
        assert!(single.1.len() >= 2, "{:?}", single.1);
        assert_eq!(run(4), single);
    }

    /// Going back to one thread with a failed picture in flight succeeds
    /// and takes effect; the failure is reported by the next call.
    #[test]
    fn switching_to_one_thread_is_atomic_and_keeps_the_error() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let bad = with_pts(&truncated(&packets, &packets[2]), 2);
        // The parser hands a picture over once the next one starts.
        let next = with_pts(&packets[0], 1000);
        let mut single = Decoder::new(&info).unwrap();
        let mut expected = Vec::new();
        for packet in [&packets[0], &bad, &next] {
            if let Err(e) = single.send(packet) {
                expected.extend(messages(&e));
            }
        }
        let expected = errors_after(&mut single, expected);
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(4).unwrap();
        dec.gate.set(true);
        dec.send(&packets[0]).unwrap();
        dec.send(&bad).unwrap();
        dec.send(&next).unwrap();
        assert!(dec.batches.iter().any(|b| !b.pictures.is_empty()));
        dec.gate.set(false);
        dec.set_threads(1).unwrap();
        assert_eq!(dec.threads, 1);
        assert_eq!(errors_after(&mut dec, Vec::new()), expected);
    }

    /// A caller that only receives after its last send, without
    /// `finish`, still gets the frames one thread gives after a picture
    /// failed on a worker.
    #[test]
    fn receive_surfaces_a_failed_batch_without_finish() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let inputs = [
            packets[0].clone(),
            packets[1].clone(),
            with_pts(&truncated(&packets, &packets[2]), 2),
            with_pts(&packets[0], 1000),
        ];
        let run = |threads: usize| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            dec.gate.set(threads > 1);
            let mut frames = Vec::new();
            for packet in &inputs {
                let _ = dec.send(packet);
                frames.extend(drain_pts(&mut dec));
            }
            dec.wait_workers();
            frames.extend(drain_pts(&mut dec));
            frames
        };
        assert_eq!(run(4), run(1));
        assert_eq!(run(8), run(1));
    }

    /// `flush` discards the frames held for pictures still decoding (one
    /// thread would have handed them out already) and restarts cleanly;
    /// `finish` and a drain before the flush keep every frame.
    #[test]
    fn flush_discards_held_frames_and_finish_first_keeps_them() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let restart: Vec<_> = packets
            .iter()
            .map(|p| with_pts(p, 1000 + p.pts.unwrap()))
            .collect();
        let decode = |dec: &mut Decoder, packets: &[rpv_core::Packet]| {
            let mut frames = Vec::new();
            for packet in packets {
                dec.send(packet).unwrap();
                frames.extend(drain_pts(dec));
            }
            frames
        };
        let decode_all = |dec: &mut Decoder, packets: &[rpv_core::Packet]| {
            let mut frames = decode(dec, packets);
            dec.finish().unwrap();
            frames.extend(drain_pts(dec));
            frames
        };
        let mut single = Decoder::new(&info).unwrap();
        let one = decode_all(&mut single, &packets);
        single.flush();
        let one_after = decode_all(&mut single, &restart);

        // Finish and drain first: every frame, then the same restart.
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(4).unwrap();
        let many = decode_all(&mut dec, &packets);
        dec.flush();
        assert_eq!(many, one);
        assert_eq!(decode_all(&mut dec, &restart), one_after);

        // Flush with pictures in flight: their frames are gone, the
        // frames handed out before are a prefix of one thread's.
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(4).unwrap();
        dec.gate.set(true);
        let before = decode(&mut dec, &packets[..3]);
        assert!(!dec.frames.is_empty());
        dec.flush();
        assert!(dec.frames.is_empty() && dec.batches.is_empty() && dec.running.is_empty());
        assert_eq!(before, one[..before.len()]);
        assert_eq!(decode_all(&mut dec, &restart), one_after);
    }

    /// While seeking, the keyframe a flush resumes at comes out as soon as
    /// it is reconstructed, not after the reorder; every frame, and its
    /// order, is that of one thread and of a decoder that is not seeking.
    #[test]
    fn a_seek_outputs_its_keyframe_without_waiting_for_the_reorder() {
        let (info, packets) = fixture("yuv444p10le-cabac-odd.h264");
        let key = (1..packets.len()).find(|&i| packets[i].keyframe).unwrap();
        let run = |threads: usize, seeking: bool| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            for packet in &packets[..key] {
                dec.send(packet).unwrap();
                drain_pts(&mut dec);
            }
            dec.flush();
            dec.set_seeking(seeking);
            let (mut frames, mut first) = (Vec::new(), None);
            for (sends, packet) in packets[key..].iter().enumerate() {
                dec.send(packet).unwrap();
                dec.wait_workers();
                frames.extend(drain_pts(&mut dec));
                first = first.or((!frames.is_empty()).then_some(sends + 1));
            }
            dec.finish().unwrap();
            frames.extend(drain_pts(&mut dec));
            (first.unwrap(), frames)
        };
        let (sends, frames) = run(8, true);
        assert!(sends <= 2, "keyframe out after {sends} sends");
        assert_eq!(frames[0], packets[key].pts.unwrap());
        assert_eq!(run(1, true), (sends, frames.clone()));
        let (reordered, plain) = run(8, false);
        assert!(reordered > 2, "the fixture reorders: {reordered}");
        assert_eq!(plain, frames);
    }

    /// With a seek target, a frame before it that a later frame at or before
    /// it replaces never reaches the output; the preview, the frame shown at
    /// the target and everything after keep the samples of a plain decode.
    #[test]
    fn a_seek_target_never_outputs_a_replaced_frame() {
        let (info, packets) = fixture("yuv444p10le-cabac-odd.h264");
        let run = |threads: usize, target: Option<i64>| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            dec.set_seeking(target.is_some());
            dec.set_seek_target(target);
            let mut frames = Vec::new();
            let mut take = |dec: &mut Decoder| {
                while let Some(frame) = dec.receive().unwrap() {
                    let planes: Vec<Vec<u8>> =
                        frame.planes.iter().map(|p| p.data.clone()).collect();
                    frames.push((frame.pts, planes));
                }
            };
            for packet in &packets {
                dec.send(packet).unwrap();
                take(&mut dec);
            }
            dec.finish().unwrap();
            take(&mut dec);
            frames
        };
        let plain = run(1, None);
        let pts: Vec<i64> = plain.iter().map(|f| f.0).collect();
        // Between two frames, so the one before it is the one shown.
        let target = (pts[pts.len() / 2] + pts[pts.len() / 2 + 1]) / 2;
        let expected: Vec<_> = plain
            .iter()
            .enumerate()
            .filter(|(i, f)| *i == 0 || f.0 >= target || pts.get(i + 1).is_none_or(|&n| n > target))
            .map(|(_, f)| f.clone())
            .collect();
        assert!(expected.len() + 4 < plain.len(), "nothing replaced");
        for threads in [1, 4, 8, 16] {
            let got = run(threads, Some(target));
            let got_pts: Vec<i64> = got.iter().map(|f| f.0).collect();
            let want_pts: Vec<i64> = expected.iter().map(|f| f.0).collect();
            assert_eq!(got_pts, want_pts, "{threads} threads");
            assert!(got == expected, "{threads} threads: samples differ");
        }
    }

    /// A failure found after a seek ended replays from a snapshot taken while
    /// seeking; the replay keeps the mode set since, so normal playback
    /// does not output its next keyframe early.
    #[test]
    fn a_replay_after_a_seek_keeps_the_mode_set_since() {
        let (info, packets) = fixture("yuv444p10le-cabac-odd.h264");
        let key = (1..packets.len()).find(|&i| packets[i].keyframe).unwrap();
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(8).unwrap();
        dec.gate.set(true);
        dec.set_seeking(true);
        let _ = dec.send(&packets[0]);
        let _ = dec.send(&packets[1]);
        let _ = dec.send(&truncated(&packets, &packets[2]));
        // The parser hands the damaged picture over once the next one starts.
        let _ = dec.send(&packets[3]);
        dec.set_seeking(false);
        // The failure is found here and replayed from the seeking snapshot.
        dec.wait_workers();
        drain_pts(&mut dec);
        dec.flush();
        let mut sends = 0;
        for packet in &packets[key..] {
            dec.send(packet).unwrap();
            dec.wait_workers();
            sends += 1;
            if !drain_pts(&mut dec).is_empty() {
                break;
            }
        }
        assert!(sends > 2, "keyframe out early after {sends} sends");
    }

    /// A picture damaged right after the keyframe a seek resumes at is still
    /// reported, as with one thread, though the keyframe already came out.
    #[test]
    fn a_seek_still_reports_damage_right_after_its_keyframe() {
        let (info, packets) = fixture("yuv444p10le-cabac-odd.h264");
        let key = (1..packets.len()).find(|&i| packets[i].keyframe).unwrap();
        let mut inputs = packets[key..].to_vec();
        inputs[1] = truncated(&packets, &inputs[1]);
        let run = |threads: usize| {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads).unwrap();
            dec.flush();
            dec.set_seeking(true);
            let (mut frames, mut errors) = (Vec::new(), 0);
            for packet in &inputs {
                errors += usize::from(dec.send(packet).is_err());
                frames.extend(drain_pts(&mut dec));
            }
            errors += usize::from(dec.finish().is_err());
            frames.extend(drain_pts(&mut dec));
            (frames, errors)
        };
        let single = run(1);
        assert!(single.1 > 0);
        assert_eq!(single.0[0], packets[key].pts.unwrap());
        assert_eq!(run(8), single);
    }

    /// What the reconstruction budget compares against in the threaded mode.
    fn budgeted(dec: &Decoder) -> usize {
        dec.reconstruction_bytes() + dec.threaded_bytes()
    }

    /// Every picture a threaded decoder keeps alive, including the scratch
    /// picture of each running worker, counts against the 384 MiB
    /// reconstruction budget, not only the DPB and the retained outputs.
    #[test]
    fn threaded_reconstruction_budget_counts_every_live_picture() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(4).unwrap();
        dec.gate.set(true);
        for packet in &packets[..4] {
            dec.send(packet).unwrap();
        }
        assert!(!dec.running.is_empty());
        let sps = dec.sps.values().next().unwrap().clone();
        let scratch = picture_storage_budget(&sps, 1).unwrap();
        let mut seen = HashSet::new();
        let live: usize = dec
            .slots
            .values()
            .flat_map(|(_, s)| s.decoded_parts().into_iter().flatten())
            .chain(
                dec.checkpoint
                    .iter()
                    .flat_map(|(_, s, _)| s.decoded_parts().into_iter().flatten()),
            )
            .chain(
                dec.frames
                    .iter()
                    .flat_map(|f| match &f.frame {
                        QueuedFrame::Held((_, s, _)) | QueuedFrame::Pending((_, s, _)) => {
                            s.decoded_parts()
                        }
                        QueuedFrame::Ready(_) => [None, None],
                    })
                    .flatten(),
            )
            .chain(dec.batches.iter().flat_map(|b| {
                b.pictures
                    .iter()
                    .chain(
                        b.snapshot
                            .slots
                            .values()
                            .flat_map(|(_, s)| s.decoded_parts().into_iter().flatten()),
                    )
                    .chain(
                        b.snapshot
                            .checkpoint
                            .iter()
                            .flat_map(|(_, s, _)| s.decoded_parts().into_iter().flatten()),
                    )
            }))
            .filter(|d| seen.insert(Arc::as_ptr(d)))
            .map(|d| d.storage_bytes())
            .sum::<usize>()
            + dec.running.len() * scratch;
        let accounted = budgeted(&dec);
        dec.wait_workers();
        assert!(accounted >= live, "accounted {accounted} < live {live}");
    }

    fn test_info() -> rpv_core::StreamInfo {
        rpv_core::StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Video,
            codec: rpv_core::Codec::H264,
            time_base: rpv_core::Rational { num: 1, den: 24 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: 32,
            height: 32,
            sample_rate: 0,
            channels: 0,
        }
    }

    #[test]
    fn output_queue_byte_limit_precedes_frame_allocation() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let mut sps = test_sps();
        sps.width_mbs = 120;
        sps.height_map_units = 68;
        sps.width = 1920;
        sps.height = 1080;
        sps.crop[3] = 4;
        sps.depth_luma = 10;
        sps.depth_chroma = 10;
        let mut pic = test_picture();
        pic.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(sps),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(pic),
        ])
        .unwrap();
        let bytes = 1920 * 1080 * 3;
        let capacity = MAX_OUTPUT_BYTES / bytes;
        for pts in 0..capacity {
            dec.handle(vec![Event::Output {
                slot: 0,
                pts: pts as i64,
            }])
            .unwrap();
        }
        assert!(matches!(
            dec.handle(vec![Event::Output { slot: 0, pts: 100 }]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(dec.frames.len(), capacity);
        assert_eq!(dec.queued_bytes, capacity * bytes);
        dec.receive().unwrap();
        assert_eq!(dec.queued_bytes, (capacity - 1) * bytes);
        dec.flush();
        assert_eq!(dec.queued_bytes, 0);
    }

    #[test]
    fn failed_batch_rolls_back_new_outputs_and_resets_reference_state() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let mut complete = test_picture();
        complete.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(test_sps()),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(complete.clone()),
            Event::Output { slot: 0, pts: 0 },
        ])
        .unwrap();
        let prior_id = dec.frames[0].identity();
        let prior_bytes = dec.queued_bytes;
        complete.slot = 1;
        let mut broken = test_picture();
        broken.slot = 2;
        assert!(matches!(
            dec.handle(vec![
                Event::Decode(complete),
                Event::Output { slot: 1, pts: 1 },
                Event::Decode(broken)
            ]),
            Err(Error::Invalid(_))
        ));
        assert_eq!(dec.frames.len(), 1);
        assert_eq!(dec.frames[0].identity(), prior_id);
        assert_eq!(dec.queued_bytes, prior_bytes);
        assert!(dec.slots.is_empty());
    }

    #[test]
    fn obsolete_gap_pictures_do_not_trigger_pixel_reconstruction() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let mut events = vec![Event::Params(Params {
            sps: Arc::new(test_sps()),
            pps: Arc::new(test_pps()),
        })];
        let mut missing = test_picture();
        missing.missing = true;
        for _ in 0..1000 {
            events.push(Event::Decode(missing.clone()));
            events.push(Event::Free { slot: 0 });
        }
        events.push(Event::Decode(missing));
        dec.handle(events).unwrap();
        assert_eq!(dec.decoded_attempts, 1);
        assert_eq!(dec.slots.len(), 1);
    }

    #[test]
    fn hdr_and_vui_snapshots_survive_reorder_and_flush() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/hi10-cabac-4x4.h264"), 0)
                .unwrap();
        let nal = nals.iter().find(|n| n[0] & 31 == 7).unwrap();
        let mut sps = rpv_h264::syntax::parse_sps(nal).unwrap();
        let vui = sps.vui.as_mut().unwrap();
        vui.colour_description = true;
        vui.video_signal = true;
        vui.chroma_loc = Some([2, 2]);
        vui.color = ColorInfo {
            matrix: 9,
            primaries: 9,
            transfer: 16,
            full_range: true,
        };
        let mut a = test_picture();
        a.missing = true;
        assert!(a.hdr.sei(&[144, 4, 3, 232, 0, 200, 128]));
        let mut b = a.clone();
        b.slot = 1;
        assert!(b.hdr.sei(&[144, 4, 7, 208, 0, 200, 128]));
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(sps),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(a),
            Event::Decode(b),
            Event::Output { slot: 1, pts: 2 },
            Event::Output { slot: 0, pts: 1 },
        ])
        .unwrap();
        for expected in [2000, 1000] {
            let frame = dec.receive().unwrap().unwrap();
            let metadata = frame.metadata().decoded;
            assert_eq!(metadata.light.unwrap().value.max_cll, Some(expected));
            assert!(
                metadata.presence.matrix
                    && metadata.presence.range
                    && metadata.presence.chroma_location
            );
            assert_eq!(metadata.color.value.matrix, 9);
        }
        dec.flush();
        let mut blank = test_picture();
        blank.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(test_sps()),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(blank),
            Event::Output { slot: 0, pts: 0 },
        ])
        .unwrap();
        let blank = dec.receive().unwrap().unwrap().metadata().decoded;
        assert!(blank.light.is_none());
        assert!(!blank.presence.matrix && !blank.presence.range && !blank.presence.chroma_location);
    }

    #[test]
    fn unsafe_geometries_and_unimplemented_depths_are_refused_before_allocation() {
        let (sps, pps, pic) = (test_sps(), test_pps(), test_picture());
        let mut huge = sps.clone();
        huge.width_mbs = 1024;
        huge.height_map_units = 1024;
        assert!(matches!(
            check_scope(&huge, &pps, &pic),
            Err(Error::Unsupported(_))
        ));
        let mut nine = sps.clone();
        nine.depth_luma = 9;
        nine.depth_chroma = 9;
        assert!(matches!(
            check_scope(&nine, &pps, &pic),
            Err(Error::Unsupported(_))
        ));
        // Lossless is decoded for High 4:4:4 Predictive only; FFmpeg skips
        // the intra DPCM elsewhere, so CAVLC 4:4:4 Intra stays on the bridge.
        let mut bypass = sps;
        bypass.qp_bypass = true;
        bypass.profile = 44;
        assert!(matches!(
            check_scope(&bypass, &pps, &pic),
            Err(Error::Unsupported(_))
        ));
        bypass.profile = 244;
        assert!(check_scope(&bypass, &pps, &pic).is_ok());
        // A positive chroma QP offset gives Cb/Cr a QP index above 0, which
        // FFmpeg scales even in lossless macroblocks; that stays on the bridge.
        for (first, second) in [(6, 6), (0, 1), (-3, -3)] {
            let mut offset = pps.clone();
            offset.chroma_qp = first;
            offset.second_chroma_qp = second;
            let refused = matches!(
                check_scope(&bypass, &offset, &pic),
                Err(Error::Unsupported(_))
            );
            assert_eq!(refused, first > 0 || second > 0, "{first}/{second}");
        }
    }

    #[test]
    fn output_queue_is_bounded_and_flush_restores_capacity() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let sps = test_sps();
        let mut pic = test_picture();
        pic.missing = true;
        let pixels = decode_one(&HashMap::new(), &sps, &test_pps(), &pic).unwrap();
        dec.slots
            .insert(0, (Arc::new(sps), SlotPic::Frame(Arc::new(pixels))));
        for pts in 0..64 {
            dec.handle(vec![Event::Output { slot: 0, pts }]).unwrap();
        }
        assert!(matches!(
            dec.handle(vec![Event::Output { slot: 0, pts: 64 }]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(dec.frames.len(), 64);
        dec.receive().unwrap().unwrap();
        let mut restored = test_picture();
        restored.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(test_sps()),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(restored),
            Event::Output { slot: 0, pts: 65 },
        ])
        .unwrap();
        dec.flush();
        assert!(dec.frames.is_empty());
        assert!(dec.slots.is_empty());
    }

    #[test]
    fn incompatible_reference_sps_is_refused_before_motion_compensation() {
        let old = test_sps();
        let mut missing = test_picture();
        missing.missing = true;
        let decoded = decode_one(&HashMap::new(), &old, &test_pps(), &missing).unwrap();
        let mut slots = HashMap::new();
        slots.insert(
            0,
            (Arc::new(old.clone()), SlotPic::Frame(Arc::new(decoded))),
        );
        let mut current = old;
        current.width_mbs *= 2;
        current.width *= 2;
        let mut pic = test_picture();
        use rpv_h264::ash::vk::native as stdv;
        pic.references.push((
            0,
            stdv::StdVideoDecodeH264ReferenceInfo {
                flags: stdv::StdVideoDecodeH264ReferenceInfoFlags {
                    _bitfield_align_1: [],
                    _bitfield_1: stdv::__BindgenBitfieldUnit::new([0; 1]),
                    __bindgen_padding_0: [0; 3],
                },
                FrameNum: 0,
                reserved: 0,
                PicOrderCnt: [0, 0],
            },
        ));
        assert!(matches!(
            decode_one(&slots, &current, &test_pps(), &pic),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn out_of_scope_streams_are_refused_before_decoding() {
        let (sps, pps, pic) = (test_sps(), test_pps(), test_picture());
        assert!(check_scope(&sps, &pps, &pic).is_ok());
        // CABAC is in scope since this task.
        let mut cabac = pps.clone();
        cabac.entropy = true;
        assert!(check_scope(&sps, &cabac, &pic).is_ok());
        // High 10 (10 bit, 4:2:0) is in scope since this task, with the
        // 8x8 transform and scaling lists.
        let mut sps10 = sps.clone();
        sps10.depth_luma = 10;
        sps10.depth_chroma = 10;
        let mut pps8 = pps.clone();
        pps8.transform8 = true;
        assert!(check_scope(&sps10, &pps8, &pic).is_ok());
        // Chroma depth must match the luma depth.
        let mut mixed = sps10.clone();
        mixed.depth_chroma = 8;
        assert!(check_scope(&mixed, &pps, &pic).is_err());
        // Bit depths above 10 stay out: the output pixel formats for
        // 12 and 14 bit are not wired yet.
        let mut sps12 = sps.clone();
        sps12.depth_luma = 12;
        sps12.depth_chroma = 12;
        assert!(check_scope(&sps12, &pps, &pic).is_err());
        // PAFF field pictures and MBAFF frame/field macroblock pairs are in scope.
        let mut field = sps.clone();
        field.frame_only = false;
        assert!(check_scope(&field, &pps, &pic).is_ok());
        field.mbaff = true;
        assert!(check_scope(&field, &pps, &pic).is_ok());
        // 4:2:2 shares the 8/10-bit reconstruction paths.
        let mut c422 = sps.clone();
        c422.chroma = 2;
        assert!(check_scope(&c422, &pps, &pic).is_ok());
        c422.depth_luma = 10;
        c422.depth_chroma = 10;
        assert!(check_scope(&c422, &pps, &pic).is_ok());
        c422.separate_plane = true;
        assert!(check_scope(&c422, &pps, &pic).is_err());
        c422.separate_plane = false;
        // 4:4:4 codes Cb/Cr like luma; separate colour planes and
        // monochrome stay out of scope.
        c422.chroma = 3;
        assert!(check_scope(&c422, &pps, &pic).is_ok());
        c422.separate_plane = true;
        assert!(check_scope(&c422, &pps, &pic).is_err());
        c422.separate_plane = false;
        c422.chroma = 0;
        assert!(check_scope(&c422, &pps, &pic).is_err());
        // P and B slices are in scope since this task.
        let mut inter = pic.clone();
        inter.slices[0].kind = 0;
        assert!(check_scope(&sps, &pps, &inter).is_ok());
        inter.slices[0].kind = 1;
        assert!(check_scope(&sps, &pps, &inter).is_ok());
        // SP and SI slices are out of scope: switching between streams is
        // not trivial to support and stays a future task.
        inter.slices[0].kind = 3;
        assert!(check_scope(&sps, &pps, &inter).is_err());
    }

    #[test]
    fn crop422_uses_single_line_vertical_units_in_both_depths() {
        for depth in [8, 10] {
            let mut s = test_sps();
            s.chroma = 2;
            s.depth_luma = depth;
            s.depth_chroma = depth;
            s.crop = [1, 1, 1, 1];
            s.width = 28;
            s.height = 30;
            let base = if depth == 10 { 512 } else { 0 };
            let luma: Vec<u16> = (0..1024)
                .map(|i| (base + i % 32 + i / 32 * 5) as u16)
                .collect();
            let chroma: Vec<u16> = (0..512)
                .map(|i| (base + i % 16 + i / 16 * 3) as u16)
                .collect();
            let decoded = Decoded::from_planes(&s, &luma, &chroma, &chroma);
            let frame = crop(&decoded, &s, 0);
            let bytes = if depth == 8 { 1 } else { 2 };
            assert_eq!((frame.width, frame.height), (28, 30));
            for (plane, frame_plane) in frame.planes.iter().enumerate() {
                let width = if plane == 0 { 28 } else { 14 };
                let (source, stride, x0) = if plane == 0 {
                    (&luma, 32, 2)
                } else {
                    (&chroma, 16, 1)
                };
                assert_eq!(frame_plane.data.len(), width * 30 * bytes);
                for y in 0..30 {
                    for x in 0..width {
                        let at = (y * width + x) * bytes;
                        let data = &frame_plane.data;
                        let actual = if bytes == 1 {
                            u16::from(data[at])
                        } else {
                            u16::from_le_bytes([data[at], data[at + 1]])
                        };
                        assert_eq!(
                            actual,
                            source[(y + 1) * stride + x + x0],
                            "depth {depth} plane {plane} ({x},{y})"
                        );
                    }
                }
            }
        }
    }

    /// `crop` must offset the output region by the frame cropping offsets:
    /// task 411 found CVFC1_Sony_C (crop on every side) decoded with the
    /// region taken from the coded top-left corner instead.
    #[test]
    fn a_picture_published_whole_reads_like_its_bands() {
        let s = test_sps();
        let (w, h) = (s.width_mbs as usize * 16, s.height_map_units as usize * 16);
        let luma: Vec<u16> = (0..w * h).map(|i| (i * 7 % 1021) as u16).collect();
        let chroma: Vec<u16> = (0..w * h / 4).map(|i| (i * 5 % 1019) as u16).collect();
        let cr: Vec<u16> = chroma.iter().map(|v| v ^ 0x155).collect();
        let banded = Decoded::from_planes(&s, &luma, &chroma, &cr);
        let pool = Arc::new(picture::PlanePool::default());
        let mut whole = Decoded::new(
            &s,
            metadata_of(&s, Default::default()),
            false,
            false,
            [Vec::new(), Vec::new()],
        );
        whole.pool = Some(pool.clone());
        let whole = Arc::new(whole);
        let mbs = banded.width_mbs * banded.height_mbs;
        // A reader waiting for the last row wakes once the picture moves in.
        let waiter = {
            let whole = whole.clone();
            std::thread::spawn(move || whole.wait_rows(whole.height_mbs))
        };
        while !whole.wanted.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        whole.publish_whole(Whole {
            planes: WholePlanes::U16([luma.clone(), chroma.clone(), cr.clone()]),
            motion: vec![picture::Motion::default(); mbs * 16],
            mb_slice: vec![0; mbs],
            mb_field: vec![false; mbs],
        });
        waiter.join().unwrap().unwrap();
        assert!(whole.complete());
        for p in 0..3 {
            let rows = if p == 0 { h } else { h / 2 };
            for y in 0..rows {
                assert_eq!(whole.row(p, y), banded.row(p, y), "plane {p} row {y}");
            }
            for band in 0..banded.height_mbs {
                assert_eq!(whole.band_plane(p, band), banded.band_plane(p, band));
            }
        }
        for mb in 0..mbs {
            assert!(
                whole.mb_motion(mb) == banded.mb_motion(mb),
                "motion of {mb}"
            );
            assert_eq!(whole.mb_slice(mb), banded.mb_slice(mb));
        }
        assert_eq!(whole.mb_slice(mbs), None);
        let data = |d: &Decoded| -> Vec<Vec<u8>> {
            crop(d, &s, 0).planes.into_iter().map(|p| p.data).collect()
        };
        assert!(data(&whole) == data(&banded));
        // Dropping the picture hands its sample planes back for reuse.
        drop(whole);
        assert_eq!(pool.take().map(|p| p[0].len()), Some(w * h));
    }

    #[test]
    fn crop_offsets_the_region_on_every_side() {
        let sps0 = test_sps();
        let mut s = sps0.clone();
        s.crop = [1, 1, 1, 1];
        // Coded 32x32 with a crop of 2 luma samples on every side: the
        // output is the 28x28 region starting at (2, 2).
        s.width = 28;
        s.height = 28;
        let stride = 32usize;
        let luma: Vec<u16> = (0..32u32 * 32)
            .map(|i| (i % 32 + i / 32 * 7) as u16)
            .collect();
        let chroma: Vec<u16> = (0..16u32 * 16)
            .map(|i| (i % 16 + i / 16 * 5) as u16)
            .collect();
        let decoded = Decoded::from_planes(&s, &luma, &chroma, &chroma);
        let frame = crop(&decoded, &s, 0);
        assert_eq!((frame.width, frame.height), (28, 28));
        for y in 0..28usize {
            for x in 0..28usize {
                let at = (y + 2) * stride + x + 2;
                assert_eq!(
                    u16::from(frame.planes[0].data[y * 28 + x]),
                    luma[at],
                    "luma ({x},{y})"
                );
            }
        }
        for (plane, frame_plane) in frame.planes.iter().enumerate().skip(1).take(2) {
            for y in 0..14usize {
                for x in 0..14usize {
                    let at = (y + 1) * 16 + x + 1;
                    assert_eq!(
                        u16::from(frame_plane.data[y * 14 + x]),
                        chroma[at],
                        "chroma {plane} ({x},{y})"
                    );
                }
            }
        }
    }

    /// The in-picture paths of motion compensation (rows resolved once per band of a published
    /// picture) equal the clamping path, which gathers every sample with clamped coordinates, on
    /// random blocks touching every edge and corner, 8 and 10 bit, 4:2:0, 4:2:2 and 4:4:4.
    #[test]
    fn motion_compensation_in_picture_paths_match_the_clamping_path() {
        let mut seed = 0x9e37_79b9u32;
        let mut rand = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut cases = 0;
        for chroma in [1u32, 2, 3] {
            for depth in [8u8, 10] {
                let mut s = test_sps();
                s.chroma = chroma;
                (s.depth_luma, s.depth_chroma) = (depth, depth);
                (s.width_mbs, s.height_map_units) = (4, 3);
                (s.width, s.height) = (64, 48);
                let (w, h) = (64usize, 48usize);
                let (cw, ch) = match chroma {
                    1 => (32, 24),
                    2 => (32, 48),
                    _ => (64, 48),
                };
                let max = (1u32 << depth) - 1;
                for extremes in [false, true] {
                    let mut plane = |n: usize| -> Vec<u16> {
                        (0..n)
                            .map(|_| {
                                let r = rand(1 << 16);
                                (if extremes { (r & 1) * max } else { r & max }) as u16
                            })
                            .collect()
                    };
                    let (luma, cb, cr) = (plane(w * h), plane(cw * ch), plane(cw * ch));
                    let decoded = Decoded::from_planes(&s, &luma, &cb, &cr);
                    let pic = mc::RefPic {
                        planes: mc::Planes::Banded(&decoded),
                        view: mc::FieldView::Frame,
                        stride: w,
                        chroma_stride: cw,
                        width: w,
                        height: h,
                        chroma_width: cw,
                        chroma_height: ch,
                        chroma_mv_y_offset: 0,
                        depth: u32::from(depth),
                    };
                    for _ in 0..400 {
                        let (bw, bh) = [(16, 16), (16, 8), (8, 16), (8, 8), (8, 4), (4, 8), (4, 4)]
                            [rand(7) as usize];
                        // Origins on the macroblock grid of the partition size, vectors reaching
                        // up to 24 samples past every edge and corner.
                        let x = (rand((w / bw) as u32) as usize * bw) as i32;
                        let y = (rand((h / bh) as u32) as usize * bh) as i32;
                        let mv = [rand(4 * 112) as i32 - 4 * 56, rand(4 * 96) as i32 - 4 * 48];
                        let planes = if chroma == 3 { 3 } else { 1 };
                        for plane in 0..planes {
                            let (mut fast, mut slow) = ([0u16; 256], [0u16; 256]);
                            mc::luma_block(&pic, plane, x, y, mv, bw, bh, &mut fast);
                            mc::luma_block_clamped(&pic, plane, x, y, mv, bw, bh, &mut slow);
                            assert_eq!(
                                fast, slow,
                                "luma plane {plane} {chroma}/{depth} {bw}x{bh} at {x},{y} mv {mv:?}"
                            );
                            mc::luma_block_impl(&pic, plane, x, y, mv, bw, bh, &mut fast);
                            assert_eq!(fast, slow, "scalar luma plane {plane}");
                            cases += 1;
                        }
                        if chroma != 3 {
                            let (pw, ph) = (bw / 2, if chroma == 1 { bh / 2 } else { bh });
                            for comp in 0..2 {
                                let (mut fast, mut slow) = ([0u16; 256], [0u16; 256]);
                                mc::chroma_block(&pic, comp, x, y, mv, pw, ph, &mut fast);
                                mc::chroma_block_clamped(&pic, comp, x, y, mv, pw, ph, &mut slow);
                                assert_eq!(
                                    fast, slow,
                                    "chroma {comp} {chroma}/{depth} {pw}x{ph} at {x},{y} mv {mv:?}"
                                );
                                mc::chroma_block_impl(&pic, comp, x, y, mv, pw, ph, &mut fast);
                                assert_eq!(fast, slow, "scalar chroma {comp}");
                                cases += 1;
                            }
                        }
                    }
                }
            }
        }
        // 2 sample sets x 400 blocks per format and depth: 4:2:0 and 4:2:2 check luma and two
        // chroma components, 4:4:4 three luma-geometry planes.
        assert_eq!(cases, 2 * (2 * 800 * 3) + 2 * 800 * 3);
    }

    /// The pictures of I slices only in `packets`, with their parameter
    /// sets, as the parser hands them over; references dropped (I slices
    /// predict from none).
    fn intra_pictures(
        info: &rpv_core::StreamInfo,
        packets: &[rpv_core::Packet],
    ) -> Vec<(Arc<Sps>, Arc<Pps>, ParserPicture)> {
        let mut parser = Parser::new(info).unwrap();
        let mut events = Vec::new();
        for packet in packets {
            events.extend(parser.push(packet).unwrap());
        }
        events.extend(parser.flush());
        let (mut sps, mut pps) = (HashMap::new(), HashMap::new());
        let mut out = Vec::new();
        for event in events {
            match event {
                Event::Params(Params { sps: s, pps: p }) => {
                    sps.insert(s.id, s);
                    pps.insert(p.id, p);
                }
                Event::Decode(mut pic)
                    if !pic.missing && pic.slices.iter().all(|s| s.kind % 5 == 2) =>
                {
                    pic.references.clear();
                    let s = sps[&pic.header.seq_parameter_set_id].clone();
                    let p = pps[&pic.header.pic_parameter_set_id].clone();
                    out.push((s, p, pic));
                }
                _ => {}
            }
        }
        out
    }

    /// Reconstructs one picture through a job, split or not: every sample
    /// row of the three planes, or the error.
    fn run_job(
        sps: &Arc<Sps>,
        pps: &Arc<Pps>,
        pic: ParserPicture,
        split: bool,
    ) -> Result<Vec<Vec<u16>>> {
        let (decoded, job) = prepare(
            &HashMap::new(),
            sps,
            pps,
            Arc::new(pic),
            &Arc::new(AtomicBool::new(false)),
            None,
            &Arc::default(),
        )?;
        let mut job = job.expect("a coded picture");
        job.split = split;
        job.run()?;
        let rows = decoded.height_mbs * 16;
        let chroma_rows = decoded.height_mbs * decoded.chroma_mb_height;
        let mut out = Vec::new();
        for p in 0..3 {
            for y in 0..if p == 0 { rows } else { chroma_rows } {
                out.push(decoded.row(p, y).to_u16_vec());
            }
        }
        Ok(out)
    }

    /// Runs `body` on its own thread and fails if it does not return
    /// within `secs` (a deadlock between the two threads of a key frame).
    fn within<T: Send + 'static>(secs: u64, body: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(body());
        });
        rx.recv_timeout(std::time::Duration::from_secs(secs))
            .expect("decode hung or panicked")
    }

    /// Key frames parsed a row ahead on a second thread reconstruct the
    /// same samples as on one thread, over every intra tool the fixtures
    /// cover (4x4, 8x8, 16x16, CAVLC and CABAC, lossless with the old
    /// x264 prediction, 4:2:0, 4:2:2 and 4:4:4, 8 and 10 bits).
    #[test]
    fn split_key_frames_match_one_thread() {
        let names = [
            "synth-high10-cabac.h264",
            "synth-high8-cavlc.h264",
            "high8-intra8-cabac.h264",
            "high8-intra8-cavlc.h264",
            "hi10-cabac-4x4.h264",
            "yuv420p10le-cabac-lossless-x264old.h264",
            "yuv420p10le-cavlc-cqm.h264",
            "yuv422p10le-cabac-tools.h264",
            "yuv444p-cavlc-lossless-x264old.h264",
            "yuv444p-cabac-intra4x4.h264",
            "yuv444p-cabac-odd.h264",
        ];
        let before = picture::SPLIT_PICTURES.load(Ordering::Relaxed);
        let mut pictures = 0;
        for name in names {
            let (info, packets) = fixture(name);
            for (sps, pps, pic) in intra_pictures(&info, &packets) {
                let one = run_job(&sps, &pps, pic.clone(), false).unwrap();
                let two = within(60, move || run_job(&sps, &pps, pic, true).unwrap());
                assert!(one == two, "{name}: split key frame differs");
                pictures += 1;
            }
        }
        assert!(pictures >= names.len(), "{pictures} key frames");
        assert!(picture::SPLIT_PICTURES.load(Ordering::Relaxed) - before >= pictures);
    }

    /// A truncated key frame fails in two threads with the error of one
    /// thread and never hangs, wherever the cut falls: in the first
    /// slice header's data, early, mid-picture or near the end.
    #[test]
    fn a_truncated_key_frame_fails_in_two_threads_like_in_one() {
        let mut cases = 0;
        for name in [
            "synth-high10-cabac.h264",
            "high8-intra8-cavlc.h264",
            "yuv444p-cabac-odd.h264",
        ] {
            let (info, packets) = fixture(name);
            for (sps, pps, pic) in intra_pictures(&info, &packets).into_iter().take(2) {
                let first = *pic.offsets.first().unwrap() as usize;
                let len = pic.bitstream.len();
                for cut in [
                    first + 8,
                    first + (len - first) / 8,
                    first + (len - first) / 2,
                    len - 4,
                ] {
                    let mut bad = pic.clone();
                    bad.bitstream.truncate(cut);
                    let one = format!("{:?}", run_job(&sps, &pps, bad.clone(), false).err());
                    let (s, p) = (sps.clone(), pps.clone());
                    let two = within(60, move || {
                        format!("{:?}", run_job(&s, &p, bad, true).err())
                    });
                    assert_eq!(two, one, "{name} cut at {cut}/{len}");
                    cases += 1;
                }
            }
        }
        assert!(cases >= 12);
    }

    /// The whole decoder on a stream whose key frame is cut: with frame
    /// threads it reports an error and returns, like one thread.
    #[test]
    fn a_threaded_decoder_reports_a_truncated_key_frame() {
        let (info, packets) = fixture("synth-high10-cabac.h264");
        let mut cut = packets[0].clone();
        let len = cut.data.len();
        cut.data.truncate(len / 2);
        let run = move |threads: usize| {
            let (info, cut, next) = (info.clone(), cut.clone(), packets[1].clone());
            within(60, move || {
                let mut dec = Decoder::new(&info).unwrap();
                dec.set_threads(threads).unwrap();
                let mut failed = dec.send(&cut).is_err();
                drain_pts(&mut dec);
                failed |= dec.send(&next).is_err();
                drain_pts(&mut dec);
                failed |= dec.finish().is_err();
                failed
            })
        };
        assert!(run(1));
        assert!(run(4));
        assert!(run(8));
    }

    #[test]
    fn missing_pictures_fill_gray() {
        let (sps, pps) = (test_sps(), test_pps());
        let mut pic = test_picture();
        pic.missing = true;
        let decoded = decode_one(&HashMap::new(), &sps, &pps, &pic).unwrap();
        assert!(decoded.complete());
        for p in 0..3 {
            let rows = if p == 0 { 32 } else { 16 };
            for y in 0..rows {
                let row = decoded.row(p, y).to_u16_vec();
                assert_eq!(row.len(), if p == 0 { 32 } else { 16 });
                assert!(row.iter().all(|&v| v == 128));
            }
        }
    }

    #[test]
    fn recycled_u8_motion_mb_mvd_and_batches_never_leak() {
        let decode_all = |info: &rpv_core::StreamInfo,
                          packets: &[rpv_core::Packet],
                          threads: usize,
                          pool: Option<Arc<picture::PlanePool>>| {
            let mut dec = Decoder::new(info).unwrap();
            dec.set_threads(threads).unwrap();
            if let Some(p) = pool {
                dec.planes = p;
            }
            let mut out = Vec::new();
            for pkt in packets {
                dec.send(pkt).unwrap();
                while let Some(f) = dec.receive().unwrap() {
                    out.push((
                        f.pts,
                        f.planes.iter().map(|p| p.data.clone()).collect::<Vec<_>>(),
                    ));
                }
            }
            dec.finish().unwrap();
            while let Some(f) = dec.receive().unwrap() {
                out.push((
                    f.pts,
                    f.planes.iter().map(|p| p.data.clone()).collect::<Vec<_>>(),
                ));
            }
            dec.wait_workers();
            let pool = dec.planes.clone();
            drop(dec);
            (out, pool)
        };

        // (a) 8-bit & (b) 10-bit across 1T and 4T, plus (c) resolution/depth changes sharing one poisoned pool.
        let mut shared_pool = None;
        for (name, expect_u8) in [
            ("high8-inter-cavlc.h264", true),
            ("yuv444p-cabac-odd.h264", true),
            ("synth-high10-cabac.h264", false),
        ] {
            let (info, packets) = fixture(name);
            for threads in [1, 4] {
                let (clean, warm_pool) = decode_all(&info, &packets, threads, None);
                assert!(!clean.is_empty(), "{name}");
                let (u16_sets, u8_sets) = warm_pool.corrupt_recycled_for_test(0xDEAD, 0xAD);
                assert!(
                    u16_sets > 0,
                    "{name} {threads}T: expected recycled u16 scratch"
                );
                if expect_u8 {
                    assert!(
                        u8_sets > 0,
                        "{name} {threads}T: expected recycled u8 DPB sets"
                    );
                }
                let (dirty, reused_pool) = decode_all(&info, &packets, threads, Some(warm_pool));
                assert!(dirty == clean, "{name} {threads}T: poisoned pool leaked");

                let cross_pool = shared_pool.take().unwrap_or(reused_pool);
                let _ = cross_pool.corrupt_recycled_for_test(0xDEAD, 0xAD);
                let (cross, next_pool) = decode_all(&info, &packets, threads, Some(cross_pool));
                assert!(
                    cross == clean,
                    "{name} {threads}T: cross-resolution pool leaked"
                );
                shared_pool = Some(next_pool);
            }
        }

        // (d) Partial-slice error rollback and split-parse batch reuse.
        for name in ["high8-intra8-cavlc.h264", "synth-high10-cabac.h264"] {
            let (info, packets) = fixture(name);
            let pool = Arc::new(picture::PlanePool::default());
            for (sps, pps, pic) in intra_pictures(&info, &packets).into_iter().take(2) {
                let clean = run_job(&sps, &pps, pic.clone(), true).unwrap();
                let mut bad = pic.clone();
                let first = *bad.offsets.first().unwrap() as usize;
                let cut = first + (bad.bitstream.len() - first) / 2;
                bad.bitstream.truncate(cut);
                let mut nop = |_: &mut picture::Picture, _: usize| Ok(());
                let mut prog = picture::RowProgress::new(&mut nop);
                let err = picture::decode_picture(
                    &sps,
                    &pps,
                    &Arc::new(bad),
                    &[],
                    &mut prog,
                    None,
                    &pool,
                    true,
                );
                assert!(
                    err.is_err(),
                    "{name}: truncated slice unexpectedly succeeded"
                );
                let _ = pool.corrupt_recycled_for_test(0xDEAD, 0xAD);

                let mut prog2 = picture::RowProgress::new(&mut nop);
                let mut frame = picture::decode_picture(
                    &sps,
                    &pps,
                    &Arc::new(pic),
                    &[],
                    &mut prog2,
                    None,
                    &pool,
                    true,
                )
                .unwrap();
                let offsets = [pps.chroma_qp as i32, pps.second_chroma_qp as i32];
                for r in 0..frame.height_mbs {
                    deblock::deblock_row(&mut frame, r, offsets);
                }
                let recovered = Decoded::from_planes(&sps, &frame.luma, &frame.cb, &frame.cr);
                let rows = recovered.height_mbs * 16;
                let chroma_rows = recovered.height_mbs * recovered.chroma_mb_height;
                let mut got = Vec::new();
                for p in 0..3 {
                    for y in 0..if p == 0 { rows } else { chroma_rows } {
                        got.push(recovered.row(p, y).to_u16_vec());
                    }
                }
                assert!(got == clean, "{name}: split batch rollback leaked");
            }
        }
    }

    #[test]
    fn crop_slot_doubles_vertical_crop_unit_and_interleaves_fields() {
        let mut s = test_sps();
        s.frame_only = false;
        s.width_mbs = 1;
        s.height_map_units = 1;
        // Crop 1 unit on top => CropUnitY = SubHeightC(2) * 2 = 4 luma rows, 2 chroma rows.
        s.crop = [0, 0, 1, 0];
        s.width = 16;
        s.height = 32 - 4;
        let (w, fh) = (16usize, 16usize);
        let top_luma: Vec<u16> = (0..w * fh).map(|i| (i / w) as u16 * 2).collect();
        let bot_luma: Vec<u16> = (0..w * fh).map(|i| (i / w) as u16 * 2 + 1).collect();
        let top_c: Vec<u16> = (0..(w / 2) * (fh / 2))
            .map(|i| (i / (w / 2)) as u16 * 2)
            .collect();
        let bot_c: Vec<u16> = (0..(w / 2) * (fh / 2))
            .map(|i| (i / (w / 2)) as u16 * 2 + 1)
            .collect();
        let mut fs = s.clone();
        fs.frame_only = true;
        let top = Arc::new(Decoded::from_planes(&fs, &top_luma, &top_c, &top_c));
        let bot = Arc::new(Decoded::from_planes(&fs, &bot_luma, &bot_c, &bot_c));
        let frame = crop_slot(
            &SlotPic::Fields {
                top: Some(top),
                bottom: Some(bot),
            },
            &s,
            0,
        );
        assert_eq!(frame.height, 28);
        assert_eq!(frame.planes[0].data[0], 4);
        assert_eq!(frame.planes[0].data[w], 5);
        assert_eq!(frame.planes[1].data[0], 2);
        assert_eq!(frame.planes[1].data[w / 2], 3);
    }
}
