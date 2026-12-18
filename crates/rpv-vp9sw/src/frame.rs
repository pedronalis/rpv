//! Decoded picture storage and VP9 per-mode-info bookkeeping.
use crate::simd::pack_plane_row;
use rpv_core::{ColorInfo, Error, PixelFormat, Plane, Result, VideoFrame};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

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
    pub quantizer: Option<rpv_core::Quantizer>,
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
    pub mi: Arc<Vec<Mi>>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
    /// Pre-loop-filter copy of the last pixel row of a superblock row. Intra
    /// prediction of the next row must read it, because the row filter may
    /// already have rewritten the frame's samples.
    pub shadow: [Vec<u16>; 3],
    pub shadow_valid: bool,
}

/// One superblock row of a frame, used to hand reconstruction to the loop
/// filter thread without sharing the destination frame.
pub(crate) struct RowBuf {
    pub y: Vec<u16>,
    pub u: Vec<u16>,
    pub v: Vec<u16>,
    pub mi: Vec<Mi>,
    pub segmap: Vec<u8>,
    pub mv: Vec<[Mv; 2]>,
    pub sub_mv: Vec<[[Mv; 4]; 2]>,
    pub sub_mode: Vec<[u8; 4]>,
    pub stride: usize,
    pub uv_stride: usize,
    pub mi_cols: usize,
}

impl RowBuf {
    pub(crate) fn matches(&self, frame: &Frame) -> bool {
        self.stride == frame.stride
            && self.uv_stride == frame.uv_stride
            && self.mi_cols == frame.mi_cols
    }

    pub(crate) fn new(frame: &Frame) -> Self {
        Self {
            y: vec![0; 64 * frame.stride],
            u: vec![0; 64 * frame.uv_stride],
            v: vec![0; 64 * frame.uv_stride],
            mi: vec![
                Mi {
                    skip: 0,
                    tx: 0,
                    size: 0,
                    mode: 0,
                    seg: 0,
                    refs: [-1, -1],
                };
                8 * frame.mi_cols
            ],
            segmap: vec![0; 8 * frame.mi_cols],
            mv: vec![[Mv::default(); 2]; 8 * frame.mi_cols],
            sub_mv: vec![[[Mv::default(); 4]; 2]; 8 * frame.mi_cols],
            sub_mode: vec![[0; 4]; 8 * frame.mi_cols],
            stride: frame.stride,
            uv_stride: frame.uv_stride,
            mi_cols: frame.mi_cols,
        }
    }

    pub(crate) fn copy_from(&mut self, src: &Frame, sb_row: usize) {
        let y0 = sb_row * 64;
        let y1 = (y0 + 64).min(src.mi_rows * 8);
        self.y[..(y1 - y0) * self.stride]
            .copy_from_slice(&src.y[y0 * self.stride..y1 * self.stride]);
        let cy0 = y0 >> src.ss_y;
        let cy1 = y1 >> src.ss_y;
        self.u[..(cy1 - cy0) * self.uv_stride]
            .copy_from_slice(&src.u[cy0 * self.uv_stride..cy1 * self.uv_stride]);
        self.v[..(cy1 - cy0) * self.uv_stride]
            .copy_from_slice(&src.v[cy0 * self.uv_stride..cy1 * self.uv_stride]);
        let m0 = sb_row * 8;
        let m1 = (m0 + 8).min(src.mi_rows);
        self.mi[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.mi[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.segmap[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.segmap[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.mv[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.mv[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.sub_mv[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.sub_mv[m0 * self.mi_cols..m1 * self.mi_cols]);
        self.sub_mode[..(m1 - m0) * self.mi_cols]
            .copy_from_slice(&src.sub_mode[m0 * self.mi_cols..m1 * self.mi_cols]);
    }
}

impl Frame {
    /// Bound each pooled working picture, including prediction metadata and
    /// pre-filter shadow rows. Decode validates this before parsing payloads.
    pub(crate) fn supported_allocation(width: usize, height: usize, ss_x: u8, ss_y: u8) -> bool {
        if width == 0 || height == 0 || width > 65536 || height > 65536 || ss_x > 1 || ss_y > 1 {
            return false;
        }
        // Wide, short scaling vectors are valid. Calculate in u64 before
        // allocating so 32-bit hosts reject oversized pictures without wrapping.
        let cols = (width as u64).div_ceil(8);
        let rows = (height as u64).div_ceil(8);
        let stride = (cols * 8).div_ceil(64) * 64;
        let uv_stride = ((cols * 8) >> ss_x).div_ceil(32) * 32;
        let samples = stride * rows * 8 + 2 * uv_stride * ((rows * 8) >> ss_y);
        let metadata = cols
            * rows
            * (size_of::<Mi>()
                + size_of::<[Mv; 2]>()
                + size_of::<[[Mv; 4]; 2]>()
                + size_of::<[u8; 4]>()
                + size_of::<u8>()) as u64;
        let bytes = (samples + stride + 2 * uv_stride) * size_of::<u16>() as u64 + metadata;
        bytes <= 64 * 1024 * 1024
    }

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
            quantizer: None,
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
            mi: Arc::new(vec![
                Mi {
                    skip: 0,
                    tx: 0,
                    size: 0,
                    mode: 0,
                    seg: 0,
                    refs: [-1, -1],
                };
                mi_cols * mi_rows
            ]),
            mv: vec![[Mv::default(); 2]; mi_cols * mi_rows],
            sub_mv: vec![[[Mv::default(); 4]; 2]; mi_cols * mi_rows],
            sub_mode: vec![[0; 4]; mi_cols * mi_rows],
            shadow: [vec![0; stride], vec![0; uv_stride], vec![0; uv_stride]],
            shadow_valid: false,
        }
    }

    /// Saves the last sample row of superblock row `sb_row` before it is
    /// loop-filtered.
    pub(crate) fn save_shadow_row(&mut self, sb_row: usize) {
        let y = sb_row * 64 + 63;
        if y >= self.mi_rows * 8 {
            return;
        }
        self.shadow[0].copy_from_slice(&self.y[y * self.stride..(y + 1) * self.stride]);
        let (cy, cu) = (y >> self.ss_y, self.cw);
        let cs = self.uv_stride;
        self.shadow[1].copy_from_slice(&self.u[cy * cs..cy * cs + cs]);
        self.shadow[2].copy_from_slice(&self.v[cy * cs..cy * cs + cs]);
        let _ = cu;
        self.shadow_valid = true;
    }

    #[inline]
    pub(crate) fn shadow(&self, plane: usize) -> &[u16] {
        &self.shadow[plane]
    }

    /// Whether a recycled frame can stand in for a new one of this size.
    /// Reuse skips the zero fill: every sample and bookkeeping entry the
    /// decoder reads is written by the reconstruction of the new picture.
    pub(crate) fn matches(
        &self,
        width: usize,
        height: usize,
        depth: u8,
        ss_x: u8,
        ss_y: u8,
    ) -> bool {
        self.width == width
            && self.height == height
            && self.depth == depth
            && self.ss_x == ss_x
            && self.ss_y == ss_y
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
                pack_plane_row(line, out, bytes);
            }
            planes.push(Plane {
                stride: pw * bytes,
                data,
            });
        }
        VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: self.width as u32,
            height: self.height as u32,
            format: self.format(),
            color,
            planes,
        })
        .with_metadata({
            let mut m = rpv_core::VideoMetadata::decoded(color, self.depth);
            m.quantizer = self.quantizer;
            m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
            m.decoded.presence.matrix = color.matrix != 2;
            m.decoded.presence.primaries = color.primaries != 2;
            m.decoded.presence.transfer = color.transfer != 2;
            m.decoded.presence.range = color.full_range;
            m
        })
    }

    /// Copies the reconstructed rows and filter bookkeeping of `src` for one
    /// superblock row into this frame. The destination frame is only touched
    /// by the loop-filter thread.
    pub(crate) fn copy_row_from(&mut self, src: &RowBuf, sb_row: usize) {
        let y0 = sb_row * 64;
        let y1 = (y0 + 64).min(self.mi_rows * 8);
        self.y[y0 * self.stride..y1 * self.stride]
            .copy_from_slice(&src.y[..(y1 - y0) * self.stride]);
        let cy0 = y0 >> self.ss_y;
        let cy1 = y1 >> self.ss_y;
        self.u[cy0 * self.uv_stride..cy1 * self.uv_stride]
            .copy_from_slice(&src.u[..(cy1 - cy0) * self.uv_stride]);
        self.v[cy0 * self.uv_stride..cy1 * self.uv_stride]
            .copy_from_slice(&src.v[..(cy1 - cy0) * self.uv_stride]);
        let m0 = sb_row * 8;
        let m1 = (m0 + 8).min(self.mi_rows);
        Arc::make_mut(&mut self.mi)[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.mi[..(m1 - m0) * self.mi_cols]);
        self.segmap[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.segmap[..(m1 - m0) * self.mi_cols]);
        self.mv[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.mv[..(m1 - m0) * self.mi_cols]);
        self.sub_mv[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.sub_mv[..(m1 - m0) * self.mi_cols]);
        self.sub_mode[m0 * self.mi_cols..m1 * self.mi_cols]
            .copy_from_slice(&src.sub_mode[..(m1 - m0) * self.mi_cols]);
    }

    /// Copies one tile worker's column range `col0..col1` (in MI units) across
    /// superblock row `sb_row` directly into `self`.
    pub(crate) fn copy_cols_from(&mut self, src: &Frame, sb_row: usize, col0: usize, col1: usize) {
        let x0 = col0 * 8;
        let x1 = (col1 * 8).min(self.mi_cols * 8);
        let y0 = sb_row * 64;
        let y1 = (y0 + 64).min(self.mi_rows * 8);
        let w = x1 - x0;
        for row in y0..y1 {
            let at = row * self.stride + x0;
            self.y[at..at + w].copy_from_slice(&src.y[at..at + w]);
        }
        let ux0 = x0 >> self.ss_x;
        let ux1 = x1 >> self.ss_x;
        let uw = ux1 - ux0;
        let cy0 = y0 >> self.ss_y;
        let cy1 = y1 >> self.ss_y;
        for row in cy0..cy1 {
            let at = row * self.uv_stride + ux0;
            self.u[at..at + uw].copy_from_slice(&src.u[at..at + uw]);
            self.v[at..at + uw].copy_from_slice(&src.v[at..at + uw]);
        }
        let m0 = sb_row * 8;
        let m1 = (m0 + 8).min(self.mi_rows);
        let miw = col1 - col0;
        let mi_dst = Arc::make_mut(&mut self.mi);
        for row in m0..m1 {
            let at = row * self.mi_cols + col0;
            mi_dst[at..at + miw].copy_from_slice(&src.mi[at..at + miw]);
            self.segmap[at..at + miw].copy_from_slice(&src.segmap[at..at + miw]);
            self.mv[at..at + miw].copy_from_slice(&src.mv[at..at + miw]);
            self.sub_mv[at..at + miw].copy_from_slice(&src.sub_mv[at..at + miw]);
            self.sub_mode[at..at + miw].copy_from_slice(&src.sub_mode[at..at + miw]);
        }
    }

    #[cfg(test)]
    pub(crate) fn poison(&mut self) {
        self.y.fill(0xDEAD);
        self.u.fill(0xDEAD);
        self.v.fill(0xDEAD);
        self.shadow[0].fill(0xDEAD);
        self.shadow[1].fill(0xDEAD);
        self.shadow[2].fill(0xDEAD);
        self.shadow_valid = true;
    }
}

/// Sentinel progress state marking a failed frame so waiters never deadlock.
const FAILED: u32 = u32::MAX;

/// Monotonic publication progress for a frame decoded in parallel.
#[derive(Default)]
pub(crate) struct Progress {
    done: AtomicU32,
    state: Mutex<(u32, bool)>,
    cv: Condvar,
}

impl Progress {
    pub fn set(&self, n: u32) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.1 {
            return;
        }
        s.0 = s.0.max(n);
        self.done.store(s.0, Ordering::Release);
        self.cv.notify_all();
    }

    pub fn fail(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.1 = true;
        self.done.store(FAILED, Ordering::Release);
        self.cv.notify_all();
    }

    #[inline]
    pub fn wait(&self, n: u32) -> Result<()> {
        let d = self.done.load(Ordering::Acquire);
        if d != FAILED && d >= n {
            return Ok(());
        }
        self.wait_slow(n)
    }

    #[cold]
    fn wait_slow(&self, n: u32) -> Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if s.1 {
                return Err(Error::Invalid(
                    "VP9 reference frame failed to decode".into(),
                ));
            }
            if s.0 >= n {
                return Ok(());
            }
            s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Reference plane split into fixed chunks aligned clear of loop-filter lookback.
pub(crate) struct ChunkedPlane {
    pub width: usize,
    pub height: usize,
    ch: usize,
    off: usize,
    chunks: Box<[OnceLock<Box<[u16]>>]>,
}

impl ChunkedPlane {
    pub(crate) fn new(width: usize, height: usize, ss_y: u8) -> Self {
        let ch = (64usize >> ss_y).max(1);
        let off = 8usize;
        let n = (height + off).div_ceil(ch);
        let chunks = (0..n)
            .map(|_| OnceLock::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            width,
            height,
            ch,
            off,
            chunks,
        }
    }

    #[inline]
    fn chunk_rows(&self, c: usize) -> (usize, usize) {
        let start = (c * self.ch).saturating_sub(self.off);
        let end = ((c + 1) * self.ch - self.off).min(self.height);
        (start, end)
    }

    fn publish(&self, c: usize, src: &[u16], stride: usize) {
        if c >= self.chunks.len() || self.chunks[c].get().is_some() {
            return;
        }
        let (start, end) = self.chunk_rows(c);
        let rows = end.saturating_sub(start);
        let mut data = vec![0u16; rows * self.width].into_boxed_slice();
        for y in start..end {
            let r = y - start;
            data[r * self.width..(r + 1) * self.width]
                .copy_from_slice(&src[y * stride..y * stride + self.width]);
        }
        let _ = self.chunks[c].set(data);
    }

    #[inline(always)]
    pub(crate) fn row(&self, y: usize) -> &[u16] {
        let c = (y + self.off) / self.ch;
        let start = (c * self.ch).saturating_sub(self.off);
        let r = y - start;
        let data = self.chunks[c]
            .get()
            .expect("VP9 reference rows read before publication");
        &data[r * self.width..(r + 1) * self.width]
    }
}

enum RefStorage {
    Whole(Frame),
    Chunked {
        planes: [ChunkedPlane; 3],
        mi_chunks: Box<[OnceLock<(Box<[Mi]>, Box<[[Mv; 2]]>)>]>,
        progress: Progress,
        total_chunks: usize,
    },
}

/// Decoded reference frame: either a zero-copy completed `Frame` or a chunked
/// frame published row-by-row for downstream inter frames.
pub(crate) struct RefFrame {
    pub width: usize,
    pub height: usize,
    pub depth: u8,
    pub quantizer: Option<rpv_core::Quantizer>,
    pub ss_x: u8,
    pub ss_y: u8,
    pub max: i32,
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub cw: usize,
    pub ch: usize,
    storage: RefStorage,
}

impl RefFrame {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_pending(
        width: usize,
        height: usize,
        depth: u8,
        quantizer: Option<rpv_core::Quantizer>,
        ss_x: u8,
        ss_y: u8,
    ) -> Self {
        let mi_cols = width.div_ceil(8);
        let mi_rows = height.div_ceil(8);
        let sb_rows = mi_rows.div_ceil(8);
        let cw = (width + usize::from(ss_x)) >> ss_x;
        let ch = (height + usize::from(ss_y)) >> ss_y;
        let planes = [
            ChunkedPlane::new(width, height, 0),
            ChunkedPlane::new(cw, ch, ss_y),
            ChunkedPlane::new(cw, ch, ss_y),
        ];
        let total_chunks = planes.iter().map(|p| p.chunks.len()).max().unwrap_or(1);
        let mi_chunks = (0..sb_rows)
            .map(|_| OnceLock::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            width,
            height,
            depth,
            quantizer,
            ss_x,
            ss_y,
            max: (1i32 << depth) - 1,
            mi_cols,
            mi_rows,
            cw,
            ch,
            storage: RefStorage::Chunked {
                planes,
                mi_chunks,
                progress: Progress::default(),
                total_chunks,
            },
        }
    }

    pub(crate) fn from_frame(frame: Frame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            depth: frame.depth,
            quantizer: frame.quantizer,
            ss_x: frame.ss_x,
            ss_y: frame.ss_y,
            max: frame.max,
            mi_cols: frame.mi_cols,
            mi_rows: frame.mi_rows,
            cw: frame.cw,
            ch: frame.ch,
            storage: RefStorage::Whole(frame),
        }
    }

    pub(crate) fn into_frame(self) -> Option<Frame> {
        match self.storage {
            RefStorage::Whole(frame) => Some(frame),
            RefStorage::Chunked { .. } => None,
        }
    }

    #[inline]
    pub(crate) fn is_done(&self) -> bool {
        match &self.storage {
            RefStorage::Whole(_) => true,
            RefStorage::Chunked {
                progress,
                total_chunks,
                ..
            } => progress.done.load(Ordering::Acquire) >= *total_chunks as u32,
        }
    }

    #[inline]
    pub(crate) fn video_byte_len(&self) -> usize {
        let bytes = if self.depth > 8 { 2 } else { 1 };
        (self.width * self.height + 2 * self.cw * self.ch) * bytes
    }

    pub(crate) fn publish_sb_row(&self, frame: &Frame, sb_row: usize, last: bool) {
        let RefStorage::Chunked {
            planes,
            mi_chunks,
            progress,
            total_chunks,
        } = &self.storage
        else {
            return;
        };
        if sb_row < mi_chunks.len() && mi_chunks[sb_row].get().is_none() {
            let m0 = sb_row * 8;
            let m1 = (m0 + 8).min(frame.mi_rows);
            let mis = frame.mi[m0 * frame.mi_cols..m1 * frame.mi_cols]
                .to_vec()
                .into_boxed_slice();
            let mvs = frame.mv[m0 * frame.mi_cols..m1 * frame.mi_cols]
                .to_vec()
                .into_boxed_slice();
            let _ = mi_chunks[sb_row].set((mis, mvs));
        }
        for (p, chunked) in planes.iter().enumerate() {
            let src = frame.plane(p);
            let stride = frame.pstride(p);
            chunked.publish(sb_row, src, stride);
            if last {
                for c in (sb_row + 1)..chunked.chunks.len() {
                    chunked.publish(c, src, stride);
                }
            }
        }
        let n = if last {
            *total_chunks as u32
        } else {
            sb_row as u32 + 1
        };
        progress.set(n);
    }

    pub(crate) fn publish_all(&self, frame: &Frame) {
        let RefStorage::Chunked { mi_chunks, .. } = &self.storage else {
            return;
        };
        let sb_rows = mi_chunks.len();
        for sb_row in 0..sb_rows {
            self.publish_sb_row(frame, sb_row, sb_row + 1 == sb_rows);
        }
    }

    pub(crate) fn fail(&self) {
        if let RefStorage::Chunked { progress, .. } = &self.storage {
            progress.fail();
        }
    }

    #[inline]
    pub(crate) fn wait_plane_row(&self, plane: usize, sy: usize) -> Result<()> {
        let RefStorage::Chunked {
            planes, progress, ..
        } = &self.storage
        else {
            return Ok(());
        };
        let cp = &planes[plane];
        let c = (sy + cp.off) / cp.ch;
        progress.wait(c as u32 + 1)
    }

    #[inline]
    pub(crate) fn wait_mi_row(&self, mi_row: usize) -> Result<()> {
        let RefStorage::Chunked { progress, .. } = &self.storage else {
            return Ok(());
        };
        if mi_row >= self.mi_rows {
            return Ok(());
        }
        let sb_row = mi_row / 8;
        progress.wait(sb_row as u32 + 1)
    }

    pub(crate) fn wait_all(&self) -> Result<()> {
        let RefStorage::Chunked {
            progress,
            total_chunks,
            ..
        } = &self.storage
        else {
            return Ok(());
        };
        progress.wait(*total_chunks as u32)
    }

    #[inline(always)]
    pub(crate) fn row(&self, plane: usize, sy: usize) -> &[u16] {
        match &self.storage {
            RefStorage::Whole(frame) => {
                let stride = frame.pstride(plane);
                &frame.plane(plane)[sy * stride..sy * stride + self.pw(plane)]
            }
            RefStorage::Chunked { planes, .. } => planes[plane].row(sy),
        }
    }

    #[inline]
    pub(crate) fn mi_mv_at(&self, mi_row: usize, mi_col: usize) -> Option<(Mi, [Mv; 2])> {
        if mi_row >= self.mi_rows || mi_col >= self.mi_cols {
            return None;
        }
        match &self.storage {
            RefStorage::Whole(frame) => {
                let idx = mi_row * frame.mi_cols + mi_col;
                Some((frame.mi[idx], frame.mv[idx]))
            }
            RefStorage::Chunked { mi_chunks, .. } => {
                let sb_row = mi_row / 8;
                let (mis, mvs) = mi_chunks[sb_row].get()?;
                let idx = (mi_row - sb_row * 8) * self.mi_cols + mi_col;
                Some((mis[idx], mvs[idx]))
            }
        }
    }

    #[inline]
    pub(crate) fn pw(&self, plane: usize) -> usize {
        if plane == 0 { self.width } else { self.cw }
    }

    #[inline]
    pub(crate) fn ph(&self, plane: usize) -> usize {
        if plane == 0 { self.height } else { self.ch }
    }

    fn format(&self) -> PixelFormat {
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

    pub(crate) fn to_video(&self, pts: i64, color: ColorInfo) -> Result<VideoFrame> {
        if let RefStorage::Whole(frame) = &self.storage {
            return Ok(frame.to_video(pts, color));
        }
        self.wait_all()?;
        let mut planes = Vec::with_capacity(3);
        let bytes = if self.depth > 8 { 2 } else { 1 };
        for plane in 0..3 {
            let (pw, ph) = (self.pw(plane), self.ph(plane));
            let mut data = vec![0u8; pw * ph * bytes];
            for row in 0..ph {
                let line = self.row(plane, row);
                let out = &mut data[row * pw * bytes..(row + 1) * pw * bytes];
                pack_plane_row(&line[..pw], out, bytes);
            }
            planes.push(Plane {
                stride: pw * bytes,
                data,
            });
        }
        Ok(VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: self.width as u32,
            height: self.height as u32,
            format: self.format(),
            color,
            planes,
        })
        .with_metadata({
            let mut m = rpv_core::VideoMetadata::decoded(color, self.depth);
            m.quantizer = self.quantizer;
            m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
            m.decoded.presence.matrix = color.matrix != 2;
            m.decoded.presence.primaries = color.primaries != 2;
            m.decoded.presence.transfer = color.transfer != 2;
            m.decoded.presence.range = color.full_range;
            m
        }))
    }

    #[cfg(test)]
    pub(crate) fn poison(&self) {
        self.fail();
    }
}

#[cfg(test)]
mod sync_tests {
    use super::RefFrame;

    #[test]
    fn poisoned_ref_frame_unblocks_waiters_with_error() {
        let rf = RefFrame::new_pending(128, 128, 8, None, 1, 1);
        rf.poison();
        assert!(rf.wait_plane_row(0, 0).is_err());
        assert!(rf.wait_plane_row(1, 32).is_err());
        assert!(rf.wait_mi_row(0).is_err());
        assert!(rf.wait_all().is_err());
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::Frame;

    #[test]
    fn working_budget_keeps_4k_all_chroma_formats_and_bounds_large_pictures() {
        for sx in 0..=1 {
            for sy in 0..=1 {
                assert!(Frame::supported_allocation(3840, 2160, sx, sy));
            }
        }
        assert!(!Frame::supported_allocation(8192, 8192, 1, 1));
        assert!(Frame::supported_allocation(20400, 120, 1, 1));
        assert!(!Frame::supported_allocation(65537, 1, 1, 1));
        assert!(!Frame::supported_allocation(1, usize::MAX, 1, 1));
        assert!(!Frame::supported_allocation(64, 64, 2, 1));
        assert!(!Frame::supported_allocation(0, 64, 1, 1));
    }
}
