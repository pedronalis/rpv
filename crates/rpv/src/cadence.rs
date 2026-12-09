//! 24 fps animation stored at ~29.97 fps with one repeated picture in every five: the rate
//! gate, the repeat measure and the per-file verdict, decided in the background at low priority
//! with its own entry in the scan's cache directory.
use crate::grain_scan::{Software, check, identity, low_priority};
use rpv_core::{Demuxer, PixelFormat, SeekMode, StreamInfo, StreamKind, VideoFrame};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Size of the reduced luma the repeat measure compares (`grupos.py`).
pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 180;
/// A picture whose mean absolute difference to its predecessor, in 8-bit codes, lies below
/// this is a repeat.
pub const REPEAT_BELOW: f64 = 0.3;
/// A group of five is moving when at least [`MOVING_COUNT`] of its differences exceed this.
pub const MOVING_ABOVE: f64 = 1.0;
pub const MOVING_COUNT: usize = 3;
/// Pictures decoded per stretch: 240 differences, 48 groups of five.
pub const STRETCH: usize = 241;
/// Stretches tried at most; a stretch with fewer moving groups than [`MIN_MOVING`] is undecided.
pub const MAX_STRETCHES: usize = 6;
pub const MIN_MOVING: usize = 10;
/// A decided stretch passes when this share of its moving groups holds exactly one repeat.
/// Set on the acceptance set (`etapa6/aceitacao.tsv`): the lowest decided stretch of a known
/// 1-in-5 file is 75 % (Shurato E10, 9 of 12 groups). It does not exclude Kaiji season 1,
/// whose moving groups score 80-92 % like the positives.
pub const PASS_SHARE: f64 = 0.70;
/// Where the stretches sit, in order of use (fractions of the duration; credits kept out).
const POSITIONS: [f64; MAX_STRETCHES] = [0.30, 0.60, 0.45, 0.75, 0.15, 0.88];
/// The stored rate the gate takes: 30000/1001 within 1 % (19001/634 and 30/1 included).
const RATE: f64 = 30000.0 / 1001.0;
const RATE_TOLERANCE: f64 = 0.01;
const MAX_WIDTH: u32 = 1920;
const MAX_HEIGHT: u32 = 1088;
/// Entry magic; the last byte is the format version. Grain entries are never touched.
const MAGIC: &[u8; 5] = b"RPVK\x01";

/// A file inside the rate gate: the video stream and its stored picture step.
#[derive(Clone, Debug)]
pub struct Gate {
    pub stream: StreamInfo,
    /// Stored picture step in seconds, from the first packets' timestamps.
    pub step: f64,
}

/// The video stream's rate from its first packets' timestamps: the span of the lowest
/// three quarters (past any reordering) over their count, so millisecond-rounded Matroska
/// times still give the rate within 0.1 %. `None` when the packets do not tell.
fn stored_step(demux: &mut dyn Demuxer, stream: &StreamInfo) -> Option<f64> {
    let mut times = Vec::new();
    for _ in 0..4096 {
        let Some(packet) = demux.read_packet().ok()? else {
            break;
        };
        if packet.stream != stream.index {
            continue;
        }
        if let Some(pts) = packet.pts {
            times.push(crate::playback::seconds(pts, stream.time_base));
            if times.len() == 64 {
                break;
            }
        }
    }
    if times.len() < 16 {
        return None;
    }
    times.sort_by(f64::total_cmp);
    let kept = times.len() * 3 / 4;
    let step = (times[kept - 1] - times[0]) / (kept - 1) as f64;
    (step > 0.0).then_some(step)
}

/// A tick longer than a sixteenth of the step rounds the re-timed pictures back to an uneven
/// cadence (one tick per picture gives 33/67/33/33 ms).
fn too_coarse(time_base: rpv_core::Rational, step: f64) -> bool {
    crate::playback::seconds(1, time_base) > step / 16.0
}

/// True when `path` starts with the Matroska/WebM EBML header.
pub(crate) fn is_mkv(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|()| magic == [0x1a, 0x45, 0xdf, 0xa3])
}

/// The file's demuxer and its video stream (not an attached picture).
/// For Matroska files this uses the lightweight open that skips font attachments, chapters and
/// tail duration probes, avoiding tens of megabytes of extra disk I/O just to inspect packet timing.
fn video(path: &Path) -> Result<(Box<dyn Demuxer>, StreamInfo), String> {
    let demux: Box<dyn Demuxer> = match is_mkv(path)
        .then(|| rpv_mkv::MkvDemuxer::open_subtitle_only(path))
        .transpose()
    {
        Ok(Some(mkv)) => crate::playback_source::rebase(Box::new(mkv)),
        _ => {
            let source = crate::playback_source::open(path).map_err(|e| e.to_string())?;
            crate::playback_source::rebase(source.demux)
        }
    };
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video && demux.attached_picture(s.index).is_none())
        .ok_or("no video")?
        .clone();
    Ok((demux, stream))
}

/// The video's nominal picture step in seconds ([`stored_step`]), for any file; `None` for a
/// still image or a file whose first packets do not tell.
pub fn nominal_step(path: &Path) -> Option<f64> {
    let (mut demux, stream) = video(path).ok()?;
    stored_step(demux.as_mut(), &stream)
}

/// Why a file is outside the gate, or the gate it passes.
pub fn gate(path: &Path) -> Result<Gate, String> {
    let (mut demux, stream) = video(path)?;
    if !Software::supports(&stream.codec) {
        return Err(format!("no software decoder for {:?}", stream.codec));
    }
    if stream.width == 0
        || stream.height == 0
        || stream.width > MAX_WIDTH
        || stream.height > MAX_HEIGHT
    {
        return Err(format!("size {}x{}", stream.width, stream.height));
    }
    let step = stored_step(demux.as_mut(), &stream).ok_or("rate unknown")?;
    if too_coarse(stream.time_base, step) {
        return Err(format!(
            "time base too coarse ({}/{})",
            stream.time_base.num, stream.time_base.den
        ));
    }
    if (1.0 / step / RATE - 1.0).abs() > RATE_TOLERANCE {
        return Err(format!("rate {:.3}", 1.0 / step));
    }
    Ok(Gate { stream, step })
}

/// Source samples and weights of each output sample of an area average from `from` to `to`.
fn area_taps(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f64 / to as f64;
    (0..to)
        .map(|o| {
            let (a, b) = (o as f64 * scale, (o + 1) as f64 * scale);
            let mut taps = Vec::new();
            let mut i = a.floor() as usize;
            while (i as f64) < b && i < from {
                let w = (b.min(i as f64 + 1.0) - a.max(i as f64)) / scale;
                if w > 1e-9 {
                    taps.push((i, w as f32));
                }
                i += 1;
            }
            taps
        })
        .collect()
}

/// The picture's luma reduced to [`WIDTH`]×[`HEIGHT`] by area average, in 8-bit codes.
/// `None` for a picture without a luma plane the measure reads.
#[allow(clippy::chunks_exact_to_as_chunks)]
pub fn reduce(frame: &VideoFrame) -> Option<Vec<u8>> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (bytes, shift) = match frame.format {
        PixelFormat::Gbrp10 | PixelFormat::Gbrp12 => return None,
        PixelFormat::P010 => (2, 8),
        f => match f.bit_depth() {
            8 => (1, 0),
            d => (2, u32::from(d) - 8),
        },
    };
    let plane = frame.planes.first()?;
    if w == 0 || h == 0 || plane.stride < w * bytes || plane.data.len() < plane.stride * h {
        return None;
    }
    let across = area_taps(w, WIDTH);
    let mut down = vec![Vec::new(); h];
    for (o, taps) in area_taps(h, HEIGHT).into_iter().enumerate() {
        for (i, weight) in taps {
            down[i].push((o, weight));
        }
    }
    let scale = (1u32 << shift) as f32;
    let mut row = vec![0f32; w];
    let mut reduced = vec![0f32; WIDTH];
    let mut out = vec![0f32; WIDTH * HEIGHT];
    for (y, targets) in down.iter().enumerate() {
        if targets.is_empty() {
            continue;
        }
        let line = &plane.data[y * plane.stride..][..w * bytes];
        if bytes == 1 {
            for (v, &b) in row.iter_mut().zip(line) {
                *v = f32::from(b);
            }
        } else {
            for (v, b) in row.iter_mut().zip(line.chunks_exact(2)) {
                *v = f32::from(u16::from_le_bytes([b[0], b[1]])) / scale;
            }
        }
        for (r, taps) in reduced.iter_mut().zip(&across) {
            *r = taps.iter().map(|&(i, wt)| row[i] * wt).sum();
        }
        for &(o, weight) in targets {
            for (v, r) in out[o * WIDTH..][..WIDTH].iter_mut().zip(&reduced) {
                *v += r * weight;
            }
        }
    }
    Some(
        out.iter()
            .map(|v| v.round().clamp(0.0, 255.0) as u8)
            .collect(),
    )
}

/// Mean absolute difference of two reduced pictures, in 8-bit codes.
pub fn difference(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    sum as f64 / a.len().max(1) as f64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    Undecided,
}

/// One stretch's numbers.
#[derive(Clone, Debug)]
pub struct Stretch {
    /// Time of its first picture, seconds.
    pub at: f64,
    pub pictures: usize,
    pub moving: usize,
    /// Moving groups with no, exactly one, and two or more repeats.
    pub repeats: [usize; 3],
}
impl Stretch {
    /// The numbers of the consecutive pictures' `differences` (each to its predecessor),
    /// in groups of five from the first.
    #[allow(clippy::chunks_exact_to_as_chunks)]
    pub fn of(at: f64, differences: &[f64]) -> Self {
        let mut s = Self {
            at,
            pictures: differences.len() + usize::from(!differences.is_empty()),
            moving: 0,
            repeats: [0; 3],
        };
        for group in differences.chunks_exact(5) {
            if group.iter().filter(|&&d| d > MOVING_ABOVE).count() >= MOVING_COUNT {
                s.moving += 1;
                let n = group.iter().filter(|&&d| d < REPEAT_BELOW).count();
                s.repeats[n.min(2)] += 1;
            }
        }
        s
    }
    /// Share of the moving groups that hold exactly one repeat.
    pub fn share(&self) -> f64 {
        self.repeats[1] as f64 / self.moving.max(1) as f64
    }
    pub fn outcome(&self) -> Outcome {
        if self.moving < MIN_MOVING {
            Outcome::Undecided
        } else if self.share() >= PASS_SHARE {
            Outcome::Pass
        } else {
            Outcome::Fail
        }
    }
}

/// The final verdict of the stretches measured so far: a failed stretch is `no` at once;
/// after all [`MAX_STRETCHES`], `yes` needs at least two passed. `None` until then.
pub fn verdict(stretches: &[Stretch]) -> Option<bool> {
    if stretches.iter().any(|s| s.outcome() == Outcome::Fail) {
        return Some(false);
    }
    (stretches.len() >= MAX_STRETCHES).then(|| provisional(stretches))
}

/// Two passed stretches and no failed one so far: the player may start the removal.
pub fn provisional(stretches: &[Stretch]) -> bool {
    let count = |o| stretches.iter().filter(|s| s.outcome() == o).count();
    count(Outcome::Pass) >= 2 && count(Outcome::Fail) == 0
}

/// Decodes up to [`STRETCH`] consecutive pictures from the keyframe before `at` seconds and
/// returns their differences and the first picture's time.
fn stretch(
    demux: &mut dyn Demuxer,
    stream: &StreamInfo,
    at: f64,
    cancel: &AtomicBool,
) -> Result<(f64, Vec<f64>), String> {
    demux
        .seek(Duration::from_secs_f64(at.max(0.0)), SeekMode::Keyframe)
        .map_err(|e| e.to_string())?;
    let mut decoder = Software::with_threads(stream, THREADS).map_err(|e| e.to_string())?;
    let mut first = None;
    let mut previous: Option<Vec<u8>> = None;
    let mut differences = Vec::with_capacity(STRETCH);
    let mut keyed = false;
    let mut take = |frame: VideoFrame, differences: &mut Vec<f64>| -> bool {
        if let Some(luma) = reduce(&frame) {
            first.get_or_insert(crate::playback::seconds(frame.pts, stream.time_base));
            if let Some(p) = &previous {
                differences.push(difference(p, &luma));
            }
            previous = Some(luma);
        }
        differences.len() + 1 >= STRETCH
    };
    for _ in 0..16_384 {
        check(cancel)?;
        let Some(packet) = demux.read_packet().map_err(|e| e.to_string())? else {
            decoder.finish().map_err(|e| e.to_string())?;
            while let Some(frame) = decoder.decoder().receive().map_err(|e| e.to_string())? {
                if take(frame, &mut differences) {
                    break;
                }
            }
            break;
        };
        if packet.stream != stream.index || !(keyed || packet.keyframe) {
            continue;
        }
        keyed = true;
        // A damaged picture ends the stretch's decoding, not the scan.
        if decoder.decoder().send(&packet).is_err() {
            break;
        }
        let mut full = false;
        while let Some(frame) = decoder.decoder().receive().ok().flatten() {
            if take(frame, &mut differences) {
                full = true;
                break;
            }
        }
        if full {
            break;
        }
    }
    Ok((first.unwrap_or(at), differences))
}

/// The stretches of `gate`'s file in order, stopping at a failed one unless `all` is set (the
/// probe); `each` sees the stretches after every one.
pub fn measure(
    path: &Path,
    gate: &Gate,
    all: bool,
    cancel: &AtomicBool,
    mut each: impl FnMut(&[Stretch]),
) -> Result<Vec<Stretch>, String> {
    let source = crate::playback_source::open(path).map_err(|e| e.to_string())?;
    let mut demux = crate::playback_source::rebase(source.demux);
    let duration = demux
        .duration()
        .ok_or("cadence scan has no duration")?
        .as_secs_f64();
    let mut stretches = Vec::new();
    for fraction in POSITIONS {
        check(cancel)?;
        let (at, differences) = stretch(demux.as_mut(), &gate.stream, duration * fraction, cancel)?;
        stretches.push(Stretch::of(at, &differences));
        each(&stretches);
        if !all && verdict(&stretches).is_some() {
            break;
        }
    }
    Ok(stretches)
}

fn entry(root: &Path, key: &[u8; 16]) -> PathBuf {
    root.join(format!(
        "{}.cadence1",
        key.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

fn load(root: &Path, key: &[u8; 16]) -> Option<bool> {
    let mut bytes = Vec::new();
    File::open(entry(root, key))
        .ok()?
        .take(64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() != 22 || bytes[..5] != MAGIC[..] || bytes[5..21] != key[..] {
        return None;
    }
    match bytes[21] {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn save(root: &Path, key: &[u8; 16], yes: bool) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(root)?;
    let path = entry(root, key);
    // Not the grain cache's `<hex>.tmp-<pid>-<n>`, written in the same directory.
    let temporary = path.with_extension(format!(
        "cadence-tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(MAGIC)?;
        file.write_all(key)?;
        file.write_all(&[u8::from(yes)])?;
        file.sync_all()?;
        drop(file);
        crate::settings::atomic_rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// The software decoder refused the first picture of `path`: caches `no` so it plays as today
/// from now on. `false` when the `no` could not be stored (the caller must not retry then).
pub fn refuse(path: &Path, cache: &Path) -> bool {
    let saved = identity(path).and_then(|key| save(cache, &key, false));
    eprintln!("rpv: cadence-dedup refused by the software decoder, cached=no {saved:?}");
    saved.is_ok() && cached(path, cache) == Some(false)
}

/// The cached verdict of `path`: one stat and one read of a 22-byte file, for the open path.
pub fn cached(path: &Path, cache: &Path) -> Option<bool> {
    load(cache, &identity(path).ok()?)
}

/// What [`Scan`] publishes: not decided yet, final `yes` or `no`, or `yes` so far.
pub const UNKNOWN: u8 = 0;
pub const YES: u8 = 1;
pub const NO: u8 = 2;
pub const PROVISIONAL: u8 = 3;
/// The frame threads of the player's software decoders (`playback_video_cpu`).
const THREADS: usize = 4;

/// The background verdict of one open file; dropping it cancels the scan.
pub struct Scan {
    cancel: Arc<AtomicBool>,
    /// [`UNKNOWN`], [`PROVISIONAL`] after two passed stretches, then [`YES`] or [`NO`]; a failed
    /// scan is [`NO`].
    pub verdict: Arc<AtomicU8>,
}
impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
impl Scan {
    pub fn spawn(path: PathBuf, cache: PathBuf, gate: Gate) -> std::io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let decided = Arc::new(AtomicU8::new(UNKNOWN));
        let (stopped, published) = (cancel.clone(), decided.clone());
        std::thread::Builder::new()
            .name("rpv-cadence".into())
            .spawn(move || {
                low_priority();
                let start = Instant::now();
                let result = (|| {
                    let key = identity(&path).map_err(|e| e.to_string())?;
                    if let Some(yes) = load(&cache, &key) {
                        return Ok((yes, Vec::new()));
                    }
                    let stretches = measure(&path, &gate, false, &stopped, |so_far| {
                        if published.load(Ordering::Acquire) == UNKNOWN
                            && provisional(so_far)
                            && !stopped.load(Ordering::Acquire)
                        {
                            published.store(PROVISIONAL, Ordering::Release);
                            eprintln!(
                                "rpv: cadence-dedup provisional=yes after={} seconds={:.1}",
                                so_far.len(),
                                start.elapsed().as_secs_f64()
                            );
                        }
                    })?;
                    check(&stopped)?;
                    let yes = verdict(&stretches) == Some(true);
                    // Never publish a verdict under an identity changed during the scan.
                    if identity(&path).ok() != Some(key) {
                        return Err("file changed during cadence scan".to_owned());
                    }
                    let _ = save(&cache, &key, yes);
                    Ok((yes, stretches))
                })();
                if stopped.load(Ordering::Acquire) {
                    return;
                }
                let yes = match &result {
                    Ok((yes, stretches)) => {
                        let shares: Vec<_> = stretches
                            .iter()
                            .map(|s| format!("{:.0}%/{}", s.share() * 100.0, s.moving))
                            .collect();
                        eprintln!(
                            "rpv: cadence-dedup verdict={} stretches=[{}] seconds={:.1}",
                            if *yes { "yes" } else { "no" },
                            shares.join(" "),
                            start.elapsed().as_secs_f64()
                        );
                        *yes
                    }
                    Err(e) => {
                        eprintln!("rpv: cadence-dedup verdict=no ({e})");
                        false
                    }
                };
                published.store(if yes { YES } else { NO }, Ordering::Release);
            })?;
        Ok(Self {
            cancel,
            verdict: decided,
        })
    }
}

/// The cadence state of a file opened with `cadence-dedup=auto`.
pub struct Open {
    /// What [`Dedup`] reads at each group: [`YES`] from the cache, else the scan's.
    pub state: Arc<AtomicU8>,
    /// The stored picture step, seconds.
    pub step: f64,
    /// The running scan, cancelled when dropped; none for a cached verdict.
    pub scan: Option<Scan>,
}

/// At open: `None` plays the file as today (cached `no`, outside the gate); otherwise the
/// file decodes in software and a verdict not cached yet is measured in the background.
pub fn open(path: &Path, cache: PathBuf) -> Option<Open> {
    let cached = cached(path, &cache);
    if cached == Some(false) {
        eprintln!("rpv: cadence-dedup cached=no");
        return None;
    }
    let start = Instant::now();
    let gate = gate(path);
    eprintln!(
        "rpv: cadence-dedup gate seconds={:.3}",
        start.elapsed().as_secs_f64()
    );
    let gate = gate
        .map_err(|reason| eprintln!("rpv: cadence-dedup outside: {reason}"))
        .ok()?;
    let step = gate.step;
    if cached == Some(true) {
        eprintln!("rpv: cadence-dedup cached=yes step={:.3}ms", step * 1e3);
        return Some(Open {
            state: Arc::new(AtomicU8::new(YES)),
            step,
            scan: None,
        });
    }
    let scan = Scan::spawn(path.to_owned(), cache, gate)
        .map_err(|e| eprintln!("rpv: cadence-dedup scan: {e}"))
        .ok()?;
    eprintln!("rpv: cadence-dedup scan started step={:.3}ms", step * 1e3);
    Some(Open {
        state: scan.verdict.clone(),
        step,
        scan: Some(scan),
    })
}

/// Pictures in a removal group.
const GROUP: usize = 5;

struct Held<T> {
    pts: i64,
    difference: f64,
    /// `None` once queued ahead of the group (its first picture, without a predecessor).
    item: Option<T>,
}

/// The removal: fixed groups of five pictures in presentation order, the one closest to its
/// predecessor leaves and the four kept are spread evenly over the group's stored span.
pub struct Dedup<T> {
    state: Arc<AtomicU8>,
    step: f64,
    /// Seconds per tick of the times pushed.
    tick: f64,
    held: Vec<Held<T>>,
    previous: Option<Vec<u8>>,
}
impl<T> Dedup<T> {
    pub fn new(state: Arc<AtomicU8>, step: f64, time_base: rpv_core::Rational) -> Self {
        Self {
            state,
            step,
            tick: time_base.num as f64 / time_base.den as f64,
            held: Vec::with_capacity(GROUP),
            previous: None,
        }
    }
    fn active(&self) -> bool {
        matches!(self.state.load(Ordering::Acquire), YES | PROVISIONAL)
    }
    /// Takes the next picture and returns those to queue now, with their times.
    pub fn push(
        &mut self,
        pts: i64,
        item: T,
        luma: impl FnOnce(&T) -> Option<Vec<u8>>,
    ) -> Vec<(i64, T)> {
        // The verdict is read only where a group starts.
        if self.held.is_empty() && !self.active() {
            self.previous = None;
            return vec![(pts, item)];
        }
        let Some(luma) = luma(&item) else {
            let mut out = self.flush();
            out.push((pts, item));
            return out;
        };
        let difference = self
            .previous
            .as_ref()
            .map_or(f64::INFINITY, |p| difference(p, &luma));
        self.previous = Some(luma);
        let mut out = Vec::new();
        let mut held = Held {
            pts,
            difference,
            item: Some(item),
        };
        // Without a predecessor it never leaves and, as the group's first, keeps its time:
        // queued at once, start-up and a paused seek show it as fast as without the removal.
        if difference.is_infinite() {
            out.extend(held.item.take().map(|i| (pts, i)));
        }
        self.held.push(held);
        if self.held.len() == GROUP {
            out.extend(self.close());
        }
        out
    }
    fn close(&mut self) -> Vec<(i64, T)> {
        let group = std::mem::take(&mut self.held);
        let (t0, t4) = (group[0].pts, group[GROUP - 1].pts);
        let stored = (t4 - t0) as f64 * self.tick;
        if (stored - 4.0 * self.step).abs() > self.step / 2.0 {
            return group
                .into_iter()
                .filter_map(|h| Some((h.pts, h.item?)))
                .collect();
        }
        let leave = (0..GROUP)
            .min_by(|&a, &b| group[a].difference.total_cmp(&group[b].difference))
            .unwrap();
        // span = 5/4 (t4 - t0); kept j sits at t0 + j span / 4.
        let quarter = (t4 - t0) as f64 * 5.0 / 16.0;
        group
            .into_iter()
            .enumerate()
            .filter(|&(n, _)| n != leave)
            .enumerate()
            .filter_map(|(j, (_, h))| Some((t0 + (j as f64 * quarter).round() as i64, h.item?)))
            .collect()
    }
    /// End of file or of a stream segment: the partial group leaves unchanged.
    pub fn flush(&mut self) -> Vec<(i64, T)> {
        self.previous = None;
        std::mem::take(&mut self.held)
            .into_iter()
            .filter_map(|h| Some((h.pts, h.item?)))
            .collect()
    }
    /// Seek: the held group is discarded and the grouping anchors at the next picture.
    pub fn reset(&mut self) {
        self.held.clear();
        self.previous = None;
    }
}

#[cfg(test)]
#[path = "cadence_tests.rs"]
mod tests;
