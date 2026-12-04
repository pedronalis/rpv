//! Proof output of the classic in-between path, off unless `RPV_INTERP_DEBUG` names a directory.
//!
//! `pairs.csv`: one row per pair the analysis answered (the time of its second picture, verdict and
//! statistics). `blends.csv`: one row per blend tried. With `RPV_INTERP_DUMP_EVERY=<n>` (0, the
//! default, dumps nothing) every n-th pair that gets in-between pictures is also built at three
//! fixed fractions, with the shift the camera path gives there, and saved beside its two pictures
//! as raw 8-bit 4:2:0 (`<a_ns>-<q12>.yuv`, size in `dumps.csv`): the same instants in any run.
//! Downloads wait for the card: a run with dumps proves pictures, never timing.
use rpv_vkvideo::{GpuFrame, PairStats};
use std::{fs::File, io::Write, path::PathBuf};

pub struct Debug {
    dir: PathBuf,
    pairs: File,
    blends: File,
    dumps: File,
    every: u64,
    seen: u64,
    last_a: Option<i64>,
    skipped: Option<String>,
}

/// The fractions each dumped pair is built at.
pub const DUMP_ALPHAS: [f32; 3] = [0.25, 0.5, 0.75];

impl Debug {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("RPV_INTERP_DEBUG")?);
        std::fs::create_dir_all(&dir).ok()?;
        let file = |name: &str, head: &str| {
            let mut f = File::create(dir.join(name)).ok()?;
            writeln!(f, "{head}").ok()?;
            Some(f)
        };
        Some(Self {
            pairs: file(
                "pairs.csv",
                "b_ns,verdict,gx,gy,consistent,camera,diff_mean,diff_max",
            )?,
            blends: file("blends.csv", "ns,result,taps")?,
            dumps: file(
                "dumps.csv",
                "a_ns,b_ns,q12,shift_x,shift_y,taps_a,taps_b,w,h",
            )?,
            every: std::env::var("RPV_INTERP_DUMP_EVERY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            seen: 0,
            last_a: None,
            skipped: None,
            dir,
        })
    }
    pub fn pair(&mut self, b_ns: i64, s: &PairStats) {
        let _ = writeln!(
            self.pairs,
            "{b_ns},{:?},{:.3},{:.3},{:.3},{:.3},{:.2},{:.2}",
            s.verdict(),
            s.global[0],
            s.global[1],
            s.consistent,
            s.camera,
            s.diff_mean,
            s.diff_max
        );
    }
    /// Why no blend was tried, written when the reason changes.
    pub fn skip(&mut self, why: &str) {
        if self.skipped.as_deref() != Some(why) {
            let _ = writeln!(self.blends, "-1,{why},0");
            self.skipped = Some(why.to_string());
        }
    }
    pub fn blend(&mut self, ns: i64, result: &str, taps: u8) {
        self.skipped = None;
        let _ = writeln!(self.blends, "{ns},{result},{taps}");
    }
    /// Whether the pair starting at `a_ns` is one to dump (asked once per pair).
    pub fn wants(&mut self, a_ns: i64) -> bool {
        if self.every == 0 || self.last_a == Some(a_ns) {
            return false;
        }
        self.last_a = Some(a_ns);
        self.seen += 1;
        self.seen % self.every == 1 || self.every == 1
    }
    #[allow(clippy::too_many_arguments)] // one row of the dump index
    pub fn save(
        &mut self,
        name: &str,
        f: &GpuFrame,
        a_ns: i64,
        b_ns: i64,
        q12: i64,
        shift: [f32; 2],
        taps: (u8, u8),
    ) {
        let v = f.download();
        let ten = !matches!(v.format, rpv_core::PixelFormat::Yuv420p);
        let (w, h) = (v.width as usize, v.height as usize);
        let mut out = Vec::with_capacity(w * h * 3 / 2);
        for (k, p) in v.planes.iter().enumerate().take(3) {
            let (pw, ph) = if k == 0 {
                (w, h)
            } else {
                (w.div_ceil(2), h.div_ceil(2))
            };
            for y in 0..ph {
                for x in 0..pw {
                    out.push(if ten {
                        let at = y * p.stride + x * 2;
                        let raw = u16::from_le_bytes([p.data[at], p.data[at + 1]]);
                        ((f32::from(raw) * 255.0 / 1023.0).round()).min(255.0) as u8
                    } else {
                        p.data[y * p.stride + x]
                    });
                }
            }
        }
        let _ = std::fs::write(self.dir.join(format!("{name}.yuv")), out);
        let _ = writeln!(
            self.dumps,
            "{a_ns},{b_ns},{q12},{:.3},{:.3},{},{},{w},{h}",
            shift[0], shift[1], taps.0, taps.1
        );
    }
}
