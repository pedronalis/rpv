//! The measured cost of a network plan's steps, kept per network, size, precision and device so the
//! next open makes its plan without measuring on the GPU. Pure file work: the player passes the
//! directory (tests a temporary one) and calls it from the plan worker, never from the render thread.
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Magic of the entries; the last byte is the format version. A change of what the costs mean (the
/// measuring runs, the band grain, key layout) is a change of the version: older entries are not read.
const MAGIC: &[u8; 5] = b"RPVN\x02";
/// Entries are small (two numbers per step); anything larger is not one of ours.
const MAX_FILE: u64 = 64 * 1024;
const MAX_STEPS: usize = 4096;

/// Only the application chooses the personal cache. Tests pass a temporary path.
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join(r"AppData\Local"))
        })
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        });
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        });
    base.map(|p| p.join("rpv/rede"))
}

/// Everything that changes the costs.
#[derive(Clone, Debug)]
pub struct Key {
    /// The model's listed SHA-256.
    pub model: [u8; 32],
    pub extent: [u32; 2],
    pub precision: rpv_nn::Precision,
    pub device: String,
    pub driver: u32,
    /// SHA-256 of the shaders selected for this mode (`rpv_nn::shaders_digest(coop, generic, paired)`).
    pub shaders: [u8; 32],
    /// Structural SHA-256 of the plan's op graph/layout (separates layouts sharing a model hash).
    pub plan_layout: [u8; 32],
    /// The "rife2x" RIFE plan, cut by its own slice budget: its entry is another file. An unpaired
    /// key's digest carries no mark.
    pub paired: bool,
}
impl Key {
    fn digest(&self) -> [u8; 32] {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(self.model);
        bytes.extend(self.extent[0].to_le_bytes());
        bytes.extend(self.extent[1].to_le_bytes());
        bytes.push(match self.precision {
            rpv_nn::Precision::Fp32 => 0,
            rpv_nn::Precision::Int8 => 1,
        });
        bytes.extend(self.driver.to_le_bytes());
        bytes.extend(self.shaders);
        bytes.extend(self.plan_layout);
        bytes.extend(self.device.as_bytes());
        if self.paired {
            // 0xFF never occurs in the UTF-8 device name: no unpaired key ends this way.
            // Distinguish the per-step minimum (with RIFE band splitting support) from earlier estimates.
            bytes.extend(b"\xffpaired-min-v2");
        }
        rpv_nn::sha256(&bytes)
    }
}

/// What a measurement leaves: the row-band count of each step of the unsplit plan, and the cost in
/// milliseconds of each step of the split one.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub counts: Vec<u32>,
    pub costs: Vec<f64>,
}
impl Entry {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend((self.counts.len() as u32).to_le_bytes());
        out.extend((self.costs.len() as u32).to_le_bytes());
        for c in &self.counts {
            out.extend(c.to_le_bytes());
        }
        for c in &self.costs {
            out.extend(c.to_le_bytes());
        }
        out
    }
    /// `None` for anything but a well-formed entry: lengths that do not add up, a band count outside
    /// `1..=MAX_BANDS`, a cost that is not a finite, non-negative number.
    fn decode(payload: &[u8]) -> Option<Self> {
        let n = u32::from_le_bytes(payload.get(0..4)?.try_into().ok()?) as usize;
        let m = u32::from_le_bytes(payload.get(4..8)?.try_into().ok()?) as usize;
        if n == 0 || n > MAX_STEPS || m < n || m > MAX_STEPS * rpv_nn::MAX_BANDS as usize {
            return None;
        }
        if payload.len() != 8 + 4 * n + 8 * m {
            return None;
        }
        let counts: Vec<u32> = payload[8..8 + 4 * n]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        let costs: Vec<f64> = payload[8 + 4 * n..]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| f64::from_le_bytes(*b))
            .collect();
        let counts_ok = counts.iter().all(|c| (1..=rpv_nn::MAX_BANDS).contains(c));
        let costs_ok = costs.iter().all(|c| c.is_finite() && *c >= 0.0);
        (counts_ok && costs_ok).then_some(Self { counts, costs })
    }
}

/// What the worker does with what it found on disk.
#[derive(Debug, PartialEq)]
pub enum Source {
    /// Split with these counts and take these costs; no measuring.
    Cached(Entry),
    Measure,
}
/// The decision, before the plan is split: an entry is used only when it has one band count per
/// step of the plan in hand.
pub fn source(entry: Option<Entry>, steps: usize) -> Source {
    match entry {
        Some(e) if e.counts.len() == steps => Source::Cached(e),
        _ => Source::Measure,
    }
}
/// The check after the split: one cost per step of the split plan.
pub fn costs_fit(entry: &Entry, steps_after_split: usize) -> bool {
    entry.costs.len() == steps_after_split
}

/// Whether a measurement is kept: only when every step fits the slice budget. A busy card can show
/// one step above it; saving that would refuse the network again at the next open, from the cache.
pub fn worth_storing(costs: &[f64], budget_ms: f64) -> bool {
    !costs.is_empty() && costs.iter().all(|&c| c <= budget_ms)
}

pub struct PairedCosts {
    pub steps: Vec<f64>,
    /// The entry holding these costs, from a cache hit or a successful fresh write.
    pub path: Option<PathBuf>,
    pub cached: bool,
}

/// Read one cost per step from the cache or measure again. A measurement that would refuse
/// the plan is never stored.
pub fn paired_costs<E>(
    cache: Option<&(Cache, Key)>,
    steps: usize,
    budget_ms: f64,
    measure: impl FnMut() -> Result<Vec<f64>, E>,
) -> Result<PairedCosts, E> {
    paired_costs_banded(cache, steps, budget_ms, |_| Ok(steps), measure)
}

/// Like [`paired_costs`], supporting `band_counts` + `split` across slow convolution steps of `Rife`.
pub fn paired_costs_banded<E>(
    cache: Option<&(Cache, Key)>,
    steps: usize,
    budget_ms: f64,
    mut split: impl FnMut(&[u32]) -> Result<usize, E>,
    mut measure: impl FnMut() -> Result<Vec<f64>, E>,
) -> Result<PairedCosts, E> {
    let store = |counts: &[u32], costs: &[f64]| -> Option<PathBuf> {
        let (cache, key) = cache?;
        if costs.is_empty() || crate::neural_slices::paired_step_above(costs, budget_ms).is_some() {
            return None;
        }
        let entry = Entry {
            counts: counts.to_vec(),
            costs: costs.to_vec(),
        };
        cache.save(key, &entry).ok().map(|()| cache.path(key))
    };
    if let Some((c, key)) = cache
        && let Source::Cached(entry) = source(c.load(key), steps)
    {
        let post_steps = if entry.counts.iter().any(|&n| n > 1) {
            split(&entry.counts)?
        } else {
            steps
        };
        if costs_fit(&entry, post_steps) {
            return Ok(PairedCosts {
                steps: entry.costs,
                path: Some(c.path(key)),
                cached: true,
            });
        }
        if post_steps != steps {
            let costs = measure()?;
            let path = if costs.len() == post_steps {
                store(&entry.counts, &costs)
            } else {
                None
            };
            return Ok(PairedCosts {
                steps: costs,
                path,
                cached: false,
            });
        }
    }
    let mut costs = measure()?;
    let mut counts = vec![1u32; steps];
    if costs.len() == steps {
        let cand = rpv_nn::band_counts(&costs, rpv_nn::BAND_GRAIN_MS, rpv_nn::MAX_BANDS);
        if cand.iter().any(|&n| n > 1) {
            let post_steps = split(&cand)?;
            if post_steps != steps {
                counts = cand;
                costs = measure()?;
            }
        }
    }
    let path = store(&counts, &costs);
    Ok(PairedCosts {
        steps: costs,
        path,
        cached: false,
    })
}

pub struct Cache {
    root: PathBuf,
}
impl Cache {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    pub fn path(&self, key: &Key) -> PathBuf {
        let digest = key.digest();
        self.root.join(format!(
            "{}.cost2",
            digest[..16]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ))
    }
    /// Removes retired `.cost1` cache files and orphaned `.tmp-*` write files from `self.root`
    /// that belong to another process and are older than 5 minutes.
    pub fn prune_stale(&self) -> usize {
        self.prune_stale_with_age(std::time::Duration::from_secs(300))
    }
    fn prune_stale_with_age(&self, min_age: std::time::Duration) -> usize {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return 0;
        };
        let my_pid = std::process::id();
        let now = std::time::SystemTime::now();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let stale = if name.ends_with(".cost1") {
                true
            } else if let Some((_, rest)) = name.split_once(".tmp-") {
                let pid = rest.split('-').next().and_then(|s| s.parse::<u32>().ok());
                let other_pid = pid != Some(my_pid);
                let old_enough = min_age.is_zero()
                    || meta
                        .modified()
                        .ok()
                        .and_then(|t| now.duration_since(t).ok())
                        .is_some_and(|age| age >= min_age);
                other_pid && old_enough
            } else {
                false
            };
            if stale && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }
    pub fn load(&self, key: &Key) -> Option<Entry> {
        let mut bytes = Vec::new();
        File::open(self.path(key))
            .ok()?
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_FILE || bytes.get(..5)? != MAGIC {
            return None;
        }
        if bytes.get(5..37)? != key.digest() {
            return None;
        }
        let payload = bytes.get(69..)?;
        if bytes.get(37..69)? != rpv_nn::sha256(payload) {
            return None;
        }
        Entry::decode(payload)
    }
    /// Written to a temporary file and renamed; a failure leaves no partial file behind.
    pub fn save(&self, key: &Key, entry: &Entry) -> std::io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(&self.root)?;
        let path = self.path(key);
        let temporary = path.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let payload = entry.encode();
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(MAGIC)?;
            file.write_all(&key.digest())?;
            file.write_all(&rpv_nn::sha256(&payload))?;
            file.write_all(&payload)?;
            file.sync_all()?;
            drop(file);
            crate::settings::atomic_rename(&temporary, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}
/// Drops an entry that did not hold up (a plan made from it was refused for the file).
pub fn remove(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        Key {
            model: [7; 32],
            extent: [1280, 720],
            precision: rpv_nn::Precision::Int8,
            device: "NVIDIA GeForce RTX 3080 Ti".into(),
            driver: 0x1234_5678,
            shaders: [9; 32],
            plan_layout: [3; 32],
            paired: false,
        }
    }
    fn entry() -> Entry {
        Entry {
            counts: vec![1, 3, 1, 2],
            costs: vec![0.26, 0.4, 0.4, 0.4, 0.1, 0.5, 0.5],
        }
    }
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rpv-plan-cost-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn an_entry_round_trips() {
        let d = dir("round");
        let cache = Cache::new(d.clone());
        assert_eq!(cache.load(&key()), None, "nothing yet");
        cache.save(&key(), &entry()).unwrap();
        assert_eq!(cache.load(&key()), Some(entry()));
        // saved again over the first: still one file, the new content
        let mut other = entry();
        other.costs[0] = 0.3;
        cache.save(&key(), &other).unwrap();
        assert_eq!(cache.load(&key()), Some(other));
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_entry_of_other_shaders_is_not_read() {
        let d = dir("shaders");
        let cache = Cache::new(d.clone());
        cache.save(&key(), &entry()).unwrap();
        let mut shaders = key().shaders;
        shaders[0] ^= 1;
        let updated = Key { shaders, ..key() };
        assert_eq!(cache.load(&updated), None);
        let mut plan_layout = key().plan_layout;
        plan_layout[0] ^= 1;
        let other_layout = Key {
            plan_layout,
            ..key()
        };
        assert_eq!(cache.load(&other_layout), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_entry_gives_nothing() {
        let d = dir("damaged");
        let cache = Cache::new(d.clone());
        cache.save(&key(), &entry()).unwrap();
        let path = cache.path(&key());
        let good = fs::read(&path).unwrap();
        let mut cases: Vec<(&str, Vec<u8>)> = vec![
            ("truncated", good[..good.len() - 3].to_vec()),
            ("empty", vec![]),
            ("header only", good[..20].to_vec()),
        ];
        let mut version = good.clone();
        version[4] = 1;
        cases.push(("wrong version", version));
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;
        cases.push(("bit flip", flipped));
        let mut long = good.clone();
        long.push(0);
        cases.push(("trailing byte", long));
        for (name, bytes) in cases {
            fs::write(&path, bytes).unwrap();
            assert_eq!(cache.load(&key()), None, "{name}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// An entry whose payload is well-formed for the file but not for the plan.
    #[test]
    fn lengths_that_do_not_fit_and_bad_numbers_give_no_entry() {
        let d = dir("numbers");
        let cache = Cache::new(d.clone());
        let mut tries = vec![];
        let mut nan = entry();
        nan.costs[2] = f64::NAN;
        tries.push(("NaN", nan));
        let mut inf = entry();
        inf.costs[2] = f64::INFINITY;
        tries.push(("infinite", inf));
        let mut negative = entry();
        negative.costs[1] = -0.1;
        tries.push(("negative", negative));
        let mut zero = entry();
        zero.counts[0] = 0;
        tries.push(("band count 0", zero));
        let mut huge = entry();
        huge.counts[0] = rpv_nn::MAX_BANDS + 1;
        tries.push(("band count above the cap", huge));
        tries.push((
            "fewer costs than counts",
            Entry {
                counts: vec![1, 1, 1],
                costs: vec![0.1, 0.1],
            },
        ));
        tries.push((
            "no steps",
            Entry {
                counts: vec![],
                costs: vec![],
            },
        ));
        for (name, bad) in tries {
            cache.save(&key(), &bad).unwrap();
            assert_eq!(cache.load(&key()), None, "{name}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn another_extent_hash_precision_or_device_is_another_file() {
        let cache = Cache::new(PathBuf::from("/nonexistent"));
        let base = cache.path(&key());
        let mut variants = vec![];
        let mut k = key();
        k.extent = [1920, 1080];
        variants.push(("extent", k));
        let mut k = key();
        k.extent = [720, 1280];
        variants.push(("swapped extent", k));
        let mut k = key();
        k.model[31] ^= 1;
        variants.push(("model hash", k));
        let mut k = key();
        k.precision = rpv_nn::Precision::Fp32;
        variants.push(("precision", k));
        let mut k = key();
        k.device.push('x');
        variants.push(("device name", k));
        let mut k = key();
        k.driver += 1;
        variants.push(("driver", k));
        let mut seen = vec![base.clone()];
        for (name, k) in variants {
            let p = cache.path(&k);
            assert!(!seen.contains(&p), "{name} shares a file");
            seen.push(p);
        }
        // and an entry under one key is not served for another
        let d = dir("keys");
        let cache = Cache::new(d.clone());
        cache.save(&key(), &entry()).unwrap();
        let mut other = key();
        other.extent = [1920, 1080];
        assert_eq!(cache.load(&other), None);
        // a file of another key copied under the other key's name is refused by the digest inside
        fs::copy(cache.path(&key()), cache.path(&other)).unwrap();
        assert_eq!(cache.load(&other), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_write_leaves_no_partial_file() {
        // the folder cannot be made: a file stands where it should be
        let d = dir("blocked");
        fs::create_dir_all(&d).unwrap();
        let blocker = d.join("rede");
        fs::write(&blocker, b"not a folder").unwrap();
        assert!(Cache::new(blocker.clone()).save(&key(), &entry()).is_err());
        assert_eq!(fs::read(&blocker).unwrap(), b"not a folder");
        // the rename fails: a folder stands where the entry should be
        let root = d.join("root");
        let cache = Cache::new(root.clone());
        fs::create_dir_all(cache.path(&key())).unwrap();
        assert!(cache.save(&key(), &entry()).is_err());
        let left: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 1, "only the folder in the way: {left:?}");
        assert!(cache.path(&key()).is_dir());
        assert_eq!(cache.load(&key()), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn remove_drops_the_entry_and_tolerates_its_absence() {
        let d = dir("remove");
        let cache = Cache::new(d.clone());
        cache.save(&key(), &entry()).unwrap();
        remove(&cache.path(&key()));
        assert_eq!(cache.load(&key()), None);
        remove(&cache.path(&key()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_entry_is_used_only_when_it_fits_the_plan_in_hand() {
        let e = entry();
        assert_eq!(source(Some(e.clone()), 4), Source::Cached(e.clone()));
        assert_eq!(source(Some(e.clone()), 5), Source::Measure, "more steps");
        assert_eq!(source(Some(e.clone()), 3), Source::Measure, "fewer steps");
        assert_eq!(source(None, 4), Source::Measure, "nothing on disk");
        // after the split: counts [1, 3, 1, 2] make 1 + 3 + 1 + 2 = 7 steps
        assert!(costs_fit(&e, 7));
        assert!(!costs_fit(&e, 6), "a step could not be banded");
        assert!(!costs_fit(&e, 8));
    }

    #[test]
    fn a_measurement_with_a_step_above_the_slice_is_not_stored() {
        assert!(
            worth_storing(&[0.5, 2.0, 0.1], 2.0),
            "at the budget is fine"
        );
        assert!(!worth_storing(&[0.5, 2.01, 0.1], 2.0));
        assert!(!worth_storing(&[0.5, f64::NAN], 2.0));
        assert!(!worth_storing(&[], 2.0));
        assert!(worth_storing(&[2.5], 6.0), "the budget is the one in force");
    }

    #[test]
    fn the_rife2x_costs_are_measured_once_per_key_and_a_refusal_is_not_stored() {
        let cache = Cache::new(dir("rife2x"));
        let paired = Key {
            paired: true,
            ..key()
        };
        let pair = (cache, paired);
        let measured = std::cell::Cell::new(0);
        let measure = |costs: Vec<f64>| {
            measured.set(measured.get() + 1);
            Ok::<_, ()>(costs)
        };
        // A busy card: one step above the 3 ms slice. Refused by the caller, not stored.
        let cost = paired_costs(Some(&pair), 2, 3.0, || measure(vec![1.0, 3.5])).unwrap();
        assert_eq!(cost.steps, vec![1.0, 3.5]);
        assert!(!cost.cached && cost.path.is_none());
        assert!(
            pair.0.load(&pair.1).is_none(),
            "a refusal by cost is not cached"
        );
        // The next file measures again; this time it passes and is stored.
        let cost = paired_costs(Some(&pair), 2, 3.0, || measure(vec![1.0, 2.5])).unwrap();
        assert_eq!(cost.steps, vec![1.0, 2.5]);
        assert!(!cost.cached);
        assert_eq!(cost.path, Some(pair.0.path(&pair.1)));
        assert_eq!(measured.get(), 2);
        // Then it comes from the cache, without measuring.
        let cost = paired_costs(Some(&pair), 2, 3.0, || measure(vec![9.0, 9.0])).unwrap();
        assert_eq!(cost.steps, vec![1.0, 2.5]);
        assert!(cost.cached);
        assert_eq!(cost.path, Some(pair.0.path(&pair.1)));
        assert_eq!(measured.get(), 2, "measured once per bundle, size and card");
        // A plan of another step count does not take it.
        let cost = paired_costs(Some(&pair), 3, 3.0, || measure(vec![1.0; 3])).unwrap();
        assert_eq!(cost.steps, vec![1.0; 3]);
        assert!(!cost.cached);
        // The unpaired key of the same model never sees the paired entry.
        assert!(pair.0.load(&key()).is_none());
        let _ = std::fs::remove_dir_all(dir("rife2x"));
    }

    #[test]
    fn paired_costs_banded_splits_and_replays_cached_bands() {
        let cache = Cache::new(dir("rife2x-banded"));
        let paired = Key {
            paired: true,
            ..key()
        };
        let pair = (cache, paired);
        let measure_calls = std::cell::Cell::new(0usize);
        let expected_post_steps = std::cell::Cell::new(2usize);
        let mut applied: Vec<Vec<u32>> = Vec::new();
        let res = paired_costs_banded(
            Some(&pair),
            2,
            1.5,
            |counts| {
                applied.push(counts.to_vec());
                expected_post_steps.set(counts.iter().sum::<u32>() as usize);
                Ok::<_, ()>(expected_post_steps.get())
            },
            || {
                measure_calls.set(measure_calls.get() + 1);
                if measure_calls.get() == 1 {
                    Ok(vec![0.4, 2.0])
                } else {
                    Ok(vec![0.4; expected_post_steps.get()])
                }
            },
        )
        .unwrap();
        assert!(!res.cached);
        assert_eq!(measure_calls.get(), 2);
        assert_eq!(applied.len(), 1);
        assert_eq!(res.steps, vec![0.4; expected_post_steps.get()]);
        let cached = paired_costs_banded(
            Some(&pair),
            2,
            1.5,
            |counts| {
                applied.push(counts.to_vec());
                Ok::<_, ()>(counts.iter().sum::<u32>() as usize)
            },
            || -> Result<Vec<f64>, ()> { panic!("must not re-measure on cache hit") },
        )
        .unwrap();
        assert!(cached.cached);
        assert_eq!(cached.steps, vec![0.4; expected_post_steps.get()]);
        assert_eq!(applied[0], applied[1]);
        let _ = std::fs::remove_dir_all(dir("rife2x-banded"));
    }

    #[test]
    fn a_paired_entry_and_an_unpaired_one_never_cross() {
        let unpaired = key();
        let paired = Key {
            paired: true,
            ..key()
        };
        let cache = Cache::new(dir("paired"));
        assert_ne!(cache.path(&unpaired), cache.path(&paired));
        cache.save(&paired, &entry()).unwrap();
        assert_eq!(cache.load(&paired), Some(entry()));
        assert_eq!(
            cache.load(&unpaired),
            None,
            "a paired entry never serves the unpaired plan"
        );
        // the unpaired digest has no mark of its own
        let mut bytes = MAGIC.to_vec();
        bytes.extend(unpaired.model);
        bytes.extend(1280u32.to_le_bytes());
        bytes.extend(720u32.to_le_bytes());
        bytes.push(1);
        bytes.extend(unpaired.driver.to_le_bytes());
        bytes.extend(unpaired.shaders);
        bytes.extend(unpaired.plan_layout);
        bytes.extend(unpaired.device.as_bytes());
        assert_eq!(unpaired.digest(), rpv_nn::sha256(&bytes));
        let _ = std::fs::remove_dir_all(dir("paired"));
    }

    #[test]
    fn prune_stale_removes_cost1_and_tmp_files_only() {
        let d = dir("prune");
        let cache = Cache::new(d.clone());
        cache.save(&key(), &entry()).unwrap();
        let keep = cache.path(&key());
        assert_eq!(keep.extension().and_then(|e| e.to_str()), Some("cost2"));
        fs::write(d.join("legacy.cost1"), b"old").unwrap();
        let other_pid = std::process::id().wrapping_add(1);
        let other_tmp = d.join(format!("dead.tmp-{other_pid}-0"));
        let own_tmp = d.join(format!("live.tmp-{}-0", std::process::id()));
        fs::write(&other_tmp, b"orphan").unwrap();
        fs::write(&own_tmp, b"active").unwrap();
        // Default 5-minute grace removes `.cost1` immediately while leaving fresh `.tmp-*` files alone.
        assert_eq!(cache.prune_stale(), 1);
        assert!(!d.join("legacy.cost1").exists());
        assert!(other_tmp.exists());
        assert!(own_tmp.exists());
        // Once past the grace period, another process's `.tmp-*` is pruned while our own PID stays intact.
        assert_eq!(cache.prune_stale_with_age(std::time::Duration::ZERO), 1);
        assert!(keep.is_file());
        assert!(!other_tmp.exists());
        assert!(own_tmp.exists());
        assert_eq!(cache.load(&key()), Some(entry()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn shaders_digest_separates_generic_coop_and_paired() {
        let r_std = rpv_nn::shaders_digest(false, false, false);
        let r_gen = rpv_nn::shaders_digest(false, true, false);
        let r_coop = rpv_nn::shaders_digest(true, false, false);
        let p_std = rpv_nn::shaders_digest(false, false, true);
        assert_ne!(r_std, r_gen);
        assert_ne!(r_std, r_coop);
        assert_ne!(r_std, p_std);
        assert_ne!(rpv_nn::RESTORE_SHADERS_DIGEST, rpv_nn::RIFE_SHADERS_DIGEST);
    }
}
