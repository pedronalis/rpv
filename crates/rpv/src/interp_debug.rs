//! Proof output of the classic in-between path, off unless `RPV_INTERP_DEBUG` names a directory.
//!
//! `pairs.csv`: one row per pair the analysis answered (the time of its second picture, verdict,
//! statistics and whether CamFlow ran). `blends.csv`: one row per blend tried. Pairs that get
//! in-between pictures are also built at three fixed fractions, with the shift the camera path
//! gives there, and saved beside their two pictures as raw 8-bit 4:2:0 (`<a_ns>-<q12>.yuv`, size in
//! `dumps.csv`), chosen by source time so any run picks the same ones:
//! `RPV_INTERP_DUMP_PTS=<ms>,<ms>,...` the pairs whose first picture is at those times (±1 ms);
//! else `RPV_INTERP_DUMP_EVERY=<n>` (0, the default, dumps nothing; 1, every pair) the pair holding
//! each multiple of n/24 s. Downloads wait for the card: a run with dumps proves pictures, never
//! timing. With RPV_TEST_AUDIO_CLOCK, proof readback pauses the simulated playback clock.
use rpv_vkvideo::{GpuFrame, PairStats};
use std::{fs::File, io::Write, path::PathBuf};

pub struct Debug {
    dir: PathBuf,
    pairs: File,
    blends: File,
    dumps: File,
    every: u64,
    pts: Vec<i64>,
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
                "b_ns,verdict,gx,gy,consistent,camera,diff_mean,diff_max,camflow,is_pan,run,m_cam,sigma_bg,stride",
            )?,
            blends: file("blends.csv", "ns,result,taps")?,
            dumps: file(
                "dumps.csv",
                "a_ns,b_ns,q12,shift_x,shift_y,taps_a,taps_b,w,h,camflow",
            )?,
            every: std::env::var("RPV_INTERP_DUMP_EVERY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            pts: std::env::var("RPV_INTERP_DUMP_PTS")
                .map(|v| parse_pts(&v))
                .unwrap_or_default(),
            last_a: None,
            skipped: None,
            dir,
        })
    }
    pub fn pair(&mut self, b_ns: i64, s: &PairStats, camflow: bool) {
        let _ = writeln!(
            self.pairs,
            "{b_ns},{:?},{:.3},{:.3},{:.3},{:.3},{:.2},{:.2},{},0,0,0,0,1",
            s.verdict(),
            s.global[0],
            s.global[1],
            s.consistent,
            s.camera,
            s.diff_mean,
            s.diff_max,
            u8::from(camflow)
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub fn pair_camera_rife(
        &mut self,
        b_ns: i64,
        verdict: &str,
        gx: f32,
        gy: f32,
        is_pan: bool,
        run: u32,
        m_cam: f32,
        sigma_bg: f32,
        stride: u8,
    ) {
        let _ = writeln!(
            self.pairs,
            "{b_ns},{verdict},{gx:.3},{gy:.3},0,0,0,0,0,{},{run},{m_cam:.4},{sigma_bg:.4},{stride}",
            u8::from(is_pan)
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub fn save_yuv420_bytes(
        &mut self,
        name: &str,
        bytes: &[u8],
        a_ns: i64,
        b_ns: i64,
        q12: i64,
        shift: [f32; 2],
        w: u32,
        h: u32,
    ) {
        let _ = std::fs::write(self.dir.join(format!("{name}.yuv")), bytes);
        let _ = writeln!(
            self.dumps,
            "{a_ns},{b_ns},{q12},{:.3},{:.3},1,1,{w},{h},0",
            shift[0], shift[1]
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
    /// Whether the pair from `a_ns` to `b_ns` is one to dump (true once per pair).
    pub fn wants(&mut self, a_ns: i64, b_ns: i64) -> bool {
        if self.last_a == Some(a_ns) {
            return false;
        }
        self.last_a = Some(a_ns);
        picks(&self.pts, self.every, a_ns, b_ns)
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
        camflow: bool,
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
            "{a_ns},{b_ns},{q12},{:.3},{:.3},{},{},{w},{h},{}",
            shift[0],
            shift[1],
            taps.0,
            taps.1,
            u8::from(camflow)
        );
    }
}

/// `RPV_INTERP_DUMP_PTS`: milliseconds, comma separated, as nanoseconds.
fn parse_pts(list: &str) -> Vec<i64> {
    list.split(',')
        .filter_map(|v| v.trim().parse::<f64>().ok())
        .map(|ms| (ms * 1e6).round() as i64)
        .collect()
}

/// The dump choice by source time alone, so runs that show different pairs still agree on these.
fn picks(pts: &[i64], every: u64, a_ns: i64, b_ns: i64) -> bool {
    if !pts.is_empty() {
        return pts.iter().any(|&t| (t - a_ns).abs() <= 1_000_000);
    }
    match every {
        0 => false,
        1 => true,
        n => {
            let slot = (n as i64).saturating_mul(1_000_000_000) / 24;
            (b_ns - 1).div_euclid(slot) > (a_ns - 1).div_euclid(slot)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_pts, picks};

    #[test]
    fn listed_times_pick_their_pairs_only() {
        let pts = parse_pts("123332, 123457.0,x");
        assert_eq!(pts, [123_332_000_000, 123_457_000_000]);
        assert!(picks(&pts, 1, 123_332_000_000, 123_373_000_000));
        assert!(picks(&pts, 0, 123_457_000_400, 123_498_000_000));
        assert!(!picks(&pts, 1, 123_415_000_000, 123_457_000_000));
    }

    #[test]
    fn every_n_takes_the_pair_holding_each_slot() {
        // 10.01 s of 23.976 fps pictures from 100.5 s, as pairs of one picture (2s) or three (3s).
        let picked = |n, span: i64| {
            let step = 41_708_333 * span;
            (0..240 / span)
                .filter(|&i| {
                    let a = 100_500_000_000 + i * step;
                    picks(&[], n, a, a + step)
                })
                .count()
        };
        assert_eq!(picked(0, 1), 0);
        assert_eq!(picked(1, 1), 240);
        // One pair for each second boundary, however long the pairs are.
        assert_eq!(picked(24, 1), 10);
        assert_eq!(picked(24, 3), 10);
    }
}
