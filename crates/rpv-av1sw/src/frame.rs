//! Frame buffers and the per-frame decoding state (AV1 specification
//! sections 5.11 and 7; names follow the specification where practical).
use crate::cdf::Cdfs;
use rpv_core::{Error, Result};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

pub const NONE: i8 = -1;

/// One plane of 16-bit samples with a padded allocation.
#[derive(Clone, Default)]
pub struct Plane {
    pub data: Vec<u16>,
    pub stride: usize,
    /// Allocated rows.
    pub rows: usize,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            data: vec![0; width * height],
            stride: width,
            rows: height,
        }
    }
    pub fn ensure_zeroed(&mut self, width: usize, height: usize) {
        let len = width * height;
        self.data.resize(len, 0);
        self.data.fill(0);
        self.stride = width;
        self.rows = height;
    }
    pub fn ensure_like(&mut self, other: &Self) {
        self.ensure_zeroed(other.stride, other.rows);
    }
    pub fn clear_storage(&mut self) {
        self.data.clear();
        self.stride = 0;
        self.rows = 0;
    }
    #[inline(always)]
    pub fn at(&self, x: usize, y: usize) -> u16 {
        self.data[y * self.stride + x]
    }
    #[inline(always)]
    pub fn set(&mut self, x: usize, y: usize, v: u16) {
        self.data[y * self.stride + x] = v;
    }
}

/// Row access shared by working planes and published reference planes.
pub trait Rows {
    /// Samples of row `y`, starting at column 0.
    fn row(&self, y: usize) -> &[u16];
}

impl Rows for Plane {
    #[inline(always)]
    fn row(&self, y: usize) -> &[u16] {
        &self.data[y * self.stride..]
    }
}

/// Rows of the final (post-filtered) frame per loop-restoration stripe:
/// 64 luma rows offset upwards by 8, so that each stripe is published as
/// soon as it is final while the frame is still being reconstructed.
pub struct ChunkedPlane {
    pub width: usize,
    pub height: usize,
    /// Rows per chunk and the offset of row 0 within chunk 0.
    ch: usize,
    off: usize,
    chunks: Vec<OnceLock<Box<[u16]>>>,
}

impl ChunkedPlane {
    pub fn new(width: usize, height: usize, sub_y: usize) -> Self {
        let ch = 64 >> sub_y;
        let off = 8 >> sub_y;
        Self {
            width,
            height,
            ch,
            off,
            chunks: (0..(height + off).div_ceil(ch))
                .map(|_| OnceLock::new())
                .collect(),
        }
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Rows `start..end` of chunk `c`, clipped to the plane.
    pub fn chunk_rows(&self, c: usize) -> (usize, usize) {
        let start = (c * self.ch).saturating_sub(self.off);
        let end = ((c + 1) * self.ch - self.off).min(self.height);
        (start, end)
    }

    /// Publishes chunk `c` from `src` (row y of the plane is `src.row(y)`).
    pub fn publish<R: Rows + ?Sized>(&self, c: usize, src: &R) {
        let (start, end) = self.chunk_rows(c);
        let mut data = vec![0u16; self.ch * self.width].into_boxed_slice();
        for y in start..end {
            let r = y + self.off - c * self.ch;
            data[r * self.width..(r + 1) * self.width].copy_from_slice(&src.row(y)[..self.width]);
        }
        // A chunk is published once; a second publication is a logic error
        // that would only repeat identical rows.
        let _ = self.chunks[c].set(data);
    }

    #[inline(always)]
    pub fn at(&self, x: usize, y: usize) -> u16 {
        self.row(y)[x]
    }
}

impl Rows for ChunkedPlane {
    #[inline(always)]
    fn row(&self, y: usize) -> &[u16] {
        let v = y + self.off;
        let c = v / self.ch;
        let r = v - c * self.ch;
        let data = self.chunks[c]
            .get()
            .expect("AV1 reference rows read before publication");
        &data[r * self.width..(r + 1) * self.width]
    }
}

/// Reconstruction progress of a frame: the number of published chunks, or
/// failure. Readers wait for the chunks they need.
#[derive(Default)]
pub struct Progress {
    done: AtomicU32,
    state: Mutex<(u32, bool)>,
    cv: Condvar,
}

/// Marks a failed frame (error or panic) so that waiters never block.
pub const FAILED: u32 = u32::MAX;

impl Progress {
    /// Publishes that the first `n` chunks are final.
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

    /// Waits until at least `n` chunks are published.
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
                    "AV1 reference frame failed to decode".into(),
                ));
            }
            if s.0 >= n {
                return Ok(());
            }
            s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Published chunks, or None after failure.
    pub fn get(&self) -> Option<u32> {
        let d = self.done.load(Ordering::Acquire);
        (d != FAILED).then_some(d)
    }
}

/// Mode info stored for every 4x4 luma position.
#[derive(Clone, Copy)]
pub struct Mi {
    pub y_mode: u8,
    pub uv_mode: u8,
    pub ref_frame: [i8; 2],
    pub mv: [[i32; 2]; 2],
    pub comp_group_idx: u8,
    pub compound_idx: u8,
    pub interp_filter: [u8; 2],
    pub is_inter: bool,
    pub skip_mode: bool,
    pub skip: bool,
    pub tx_size: u8,
    pub mi_size: u8,
    pub segment_id: u8,
    pub palette_size: [u8; 2],
    pub delta_lf: [i8; 4],
    pub motion_mode: u8,
    pub interintra: bool,
    /// RefFrames was written for this frame (scan point and warp samples).
    pub written: bool,
}

impl Default for Mi {
    fn default() -> Self {
        Self {
            y_mode: 0,
            uv_mode: 0,
            ref_frame: [0, NONE],
            mv: [[0; 2]; 2],
            comp_group_idx: 0,
            compound_idx: 0,
            interp_filter: [0; 2],
            is_inter: false,
            skip_mode: false,
            skip: false,
            tx_size: 0,
            mi_size: 0,
            segment_id: 0,
            palette_size: [0; 2],
            delta_lf: [0; 4],
            motion_mode: 0,
            interintra: false,
            written: false,
        }
    }
}

/// A decoded frame kept for reference and output, with the state that later
/// frames load from it (section 7.20).
pub struct RefFrame {
    /// The final planes, published stripe by stripe during reconstruction.
    pub planes: [ChunkedPlane; 3],
    pub progress: Progress,
    pub bit_depth: u8,
    pub sub_x: u8,
    pub sub_y: u8,
    pub num_planes: usize,
    pub upscaled_width: usize,
    pub frame_height: usize,
    pub mi_rows: usize,
    pub mi_cols: usize,
    pub frame_type: u32,
    pub saved_order_hints: [u8; 8],
    pub cdfs: Box<Cdfs>,
    pub mf_ref_frames: Vec<i8>,
    pub mf_mvs: Vec<[i32; 2]>,
    pub segment_ids: Vec<u8>,
    pub header: std::sync::Arc<rpv_av1::header::Header>,
}

/// Loop restoration parameters for one plane.
#[derive(Clone, Default)]
pub struct LrPlane {
    pub unit_rows: usize,
    pub unit_cols: usize,
    pub kind: Vec<u8>,
    pub wiener: Vec<[[i32; 3]; 2]>,
    pub sgr_set: Vec<u8>,
    pub sgr_xqd: Vec<[i32; 2]>,
}
