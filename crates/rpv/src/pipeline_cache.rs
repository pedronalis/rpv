//! Persistent Vulkan `VkPipelineCache` storage keyed by physical device and driver UUID.
//!
//! Layout on disk (`~/.cache/rpv/vk-pipeline-cache.bin` or `%LOCALAPPDATA%\rpv\vk-pipeline-cache.bin`):
//! - `[0..8]`   magic `b"RPVPC\0\x02\0"`
//! - `[8..12]`  `vendor_id` (little-endian `u32`)
//! - `[12..16]` `device_id` (little-endian `u32`)
//! - `[16..20]` `driver_version` (little-endian `u32`)
//! - `[20..36]` `pipeline_cache_uuid` (`[u8; 16]`)
//! - `[36..68]` SHA-256 digest of the opaque driver payload
//! - `[68..]`   opaque driver blob returned by `vkGetPipelineCacheData`

use ash::vk;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

const MAGIC: &[u8; 8] = b"RPVPC\0\x02\0";
const HEADER_LEN: usize = 8 + 4 + 4 + 4 + 16 + 32;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheKey {
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_version: u32,
    pub pipeline_cache_uuid: [u8; 16],
}

impl CacheKey {
    pub fn from_properties(props: &vk::PhysicalDeviceProperties) -> Self {
        Self {
            vendor_id: props.vendor_id,
            device_id: props.device_id,
            driver_version: props.driver_version,
            pipeline_cache_uuid: props.pipeline_cache_uuid,
        }
    }
}

/// Default per-user cache file path (`%LOCALAPPDATA%` on Windows, `XDG_CACHE_HOME` / `~/.cache` on Unix).
pub fn cache_path() -> Option<PathBuf> {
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
    base.map(|p| p.join("rpv").join("vk-pipeline-cache.bin"))
}

pub fn encode(key: CacheKey, payload: &[u8]) -> Vec<u8> {
    let digest = rpv_nn::sha256(payload);
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&key.vendor_id.to_le_bytes());
    out.extend_from_slice(&key.device_id.to_le_bytes());
    out.extend_from_slice(&key.driver_version.to_le_bytes());
    out.extend_from_slice(&key.pipeline_cache_uuid);
    out.extend_from_slice(&digest);
    out.extend_from_slice(payload);
    out
}

pub fn decode(bytes: &[u8], expected: CacheKey) -> Option<&[u8]> {
    if bytes.len() <= HEADER_LEN || &bytes[..8] != MAGIC {
        return None;
    }
    let vendor_id = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let device_id = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    let driver_version = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&bytes[20..36]);
    let found = CacheKey {
        vendor_id,
        device_id,
        driver_version,
        pipeline_cache_uuid: uuid,
    };
    if found != expected {
        return None;
    }
    let payload = &bytes[HEADER_LEN..];
    if bytes[36..68] != rpv_nn::sha256(payload) {
        return None;
    }
    Some(payload)
}

/// Reads and validates the cache blob for `expected`, returning empty on missing,
/// oversized, mismatched, or corrupted files.
pub fn load_bytes(path: &Path, expected: CacheKey) -> Vec<u8> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BYTES {
        return Vec::new();
    }
    let Ok(raw) = fs::read(path) else {
        return Vec::new();
    };
    decode(&raw, expected)
        .map(<[u8]>::to_vec)
        .unwrap_or_default()
}

fn prune_stale_tmp(parent: &Path, file_name: &str, my_pid: u32, min_age: Duration) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let prefix = format!("{file_name}.tmp.");
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix(&prefix) else {
            continue;
        };
        let pid = rest.split('.').next().and_then(|s| s.parse::<u32>().ok());
        if pid == Some(my_pid) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let old_enough = min_age.is_zero()
            || meta
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age >= min_age);
        if old_enough {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Atomically writes `payload` under `key` via a unique sibling temp file and `rename`.
pub fn save_bytes(path: &Path, key: CacheKey, payload: &[u8]) -> std::io::Result<()> {
    if payload.is_empty() {
        return Ok(());
    }
    if payload.len() as u64 + HEADER_LEN as u64 > MAX_BYTES {
        let _ = fs::remove_file(path);
        return Ok(());
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("vk-pipeline-cache.bin");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        prune_stale_tmp(
            parent,
            file_name,
            std::process::id(),
            Duration::from_secs(300),
        );
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
    let encoded = encode(key, payload);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&encoded)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = crate::settings::atomic_rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Returns `true` when `RPV_NO_PIPELINE_CACHE` disables disk and driver pipeline caching.
pub fn disabled_by_env() -> bool {
    std::env::var_os("RPV_NO_PIPELINE_CACHE").is_some()
}

/// Creates a `VkPipelineCache` seeded from `path` if valid for `props`.
/// Never fails device initialization: falls back to an empty cache or `VK_NULL_HANDLE`.
/// Returns `(cache, key, seeded)` where `seeded` is true only when validated disk data loaded.
pub fn create(
    device: &ash::Device,
    props: &vk::PhysicalDeviceProperties,
    path: Option<&Path>,
) -> (vk::PipelineCache, CacheKey, bool) {
    create_with_disabled(device, props, path, false)
}

/// Like [`create`], but skips creating or loading the driver cache when `disabled` is true.
pub fn create_with_disabled(
    device: &ash::Device,
    props: &vk::PhysicalDeviceProperties,
    path: Option<&Path>,
    disabled: bool,
) -> (vk::PipelineCache, CacheKey, bool) {
    let key = CacheKey::from_properties(props);
    if disabled || disabled_by_env() {
        return (vk::PipelineCache::null(), key, false);
    }
    let initial = path.map(|p| load_bytes(p, key)).unwrap_or_default();
    if !initial.is_empty() {
        let info = vk::PipelineCacheCreateInfo::default().initial_data(&initial);
        if let Ok(cache) = unsafe { device.create_pipeline_cache(&info, None) } {
            return (cache, key, true);
        }
    }
    let empty = vk::PipelineCacheCreateInfo::default();
    let cache =
        unsafe { device.create_pipeline_cache(&empty, None) }.unwrap_or(vk::PipelineCache::null());
    (cache, key, false)
}

/// Writes `bytes` for `key` unless a larger valid cache already exists for the exact same key.
/// NVIDIA's driver can return a smaller cache blob when a short session touched fewer pipelines
/// than were previously warmed on disk.
pub fn save_preserving_larger(path: &Path, key: CacheKey, bytes: &[u8]) -> std::io::Result<bool> {
    if bytes.is_empty() {
        return Ok(false);
    }
    let existing_len = load_bytes(path, key).len();
    if bytes.len() < existing_len {
        return Ok(false);
    }
    save_bytes(path, key, bytes)?;
    Ok(true)
}

/// Reads the current driver cache bytes under an exclusive lock and writes them atomically to `path`.
pub fn save(
    device: &ash::Device,
    cache_lock: &RwLock<vk::PipelineCache>,
    key: CacheKey,
    path: &Path,
) {
    let data = {
        let guard = cache_lock.write().unwrap_or_else(|e| e.into_inner());
        let handle = *guard;
        if handle == vk::PipelineCache::null() {
            return;
        }
        unsafe { device.get_pipeline_cache_data(handle) }
    };
    if let Ok(bytes) = data
        && let Err(e) = save_preserving_larger(path, key, &bytes)
    {
        eprintln!("rpv: pipeline cache save failed ({}): {e}", path.display());
    }
}

/// Destroys the pipeline cache under a write lock, swapping in `VK_NULL_HANDLE` first.
pub fn destroy(device: &ash::Device, cache_lock: &RwLock<vk::PipelineCache>) {
    let handle = {
        let mut guard = cache_lock.write().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *guard, vk::PipelineCache::null())
    };
    if handle != vk::PipelineCache::null() {
        unsafe { device.destroy_pipeline_cache(handle, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key() -> CacheKey {
        CacheKey {
            vendor_id: 0x10de,
            device_id: 0x2208,
            driver_version: 0x9100_0000,
            pipeline_cache_uuid: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        }
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rpv-pc-test-{}-{}-{name}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        dir.join("vk-pipeline-cache.bin")
    }

    #[test]
    fn encode_decode_roundtrip_and_mismatch_rejection() {
        let key = sample_key();
        let payload = b"driver-cache-blob-1234";
        let encoded = encode(key, payload);
        assert_eq!(decode(&encoded, key), Some(payload.as_slice()));

        let mut wrong_vendor = key;
        wrong_vendor.vendor_id ^= 1;
        assert_eq!(decode(&encoded, wrong_vendor), None);

        let mut wrong_device = key;
        wrong_device.device_id ^= 1;
        assert_eq!(decode(&encoded, wrong_device), None);

        let mut wrong_driver = key;
        wrong_driver.driver_version ^= 1;
        assert_eq!(decode(&encoded, wrong_driver), None);

        let mut wrong_uuid = key;
        wrong_uuid.pipeline_cache_uuid[15] ^= 0xff;
        assert_eq!(decode(&encoded, wrong_uuid), None);

        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert_eq!(decode(&bad_magic, key), None);

        let mut tampered_payload = encoded.clone();
        *tampered_payload.last_mut().unwrap() ^= 0xff;
        assert_eq!(decode(&tampered_payload, key), None);

        assert_eq!(decode(&encoded[..HEADER_LEN], key), None);
        assert_eq!(decode(&encoded[..10], key), None);
    }

    #[test]
    fn atomic_save_and_load_roundtrip_leaves_no_temp_files() {
        let path = temp_path("roundtrip");
        let dir = path.parent().unwrap().to_path_buf();
        let key = sample_key();
        let payload = vec![0xab; 4096];

        save_bytes(&path, key, &payload).unwrap();
        assert_eq!(load_bytes(&path, key), payload);

        let mut wrong = key;
        wrong.driver_version += 1;
        assert!(load_bytes(&path, wrong).is_empty());

        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["vk-pipeline-cache.bin"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_payload_is_not_written_and_corrupt_file_returns_empty() {
        let path = temp_path("empty-and-corrupt");
        let dir = path.parent().unwrap().to_path_buf();
        let key = sample_key();

        save_bytes(&path, key, &[]).unwrap();
        assert!(!path.exists());

        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, b"not a valid cache").unwrap();
        assert!(load_bytes(&path, key).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_preserving_larger_does_not_shrink_same_key_cache() {
        let path = temp_path("no-shrink");
        let dir = path.parent().unwrap().to_path_buf();
        let key = sample_key();
        let large = vec![0x11; 8192];
        let small = vec![0x22; 2048];
        let larger = vec![0x33; 12288];

        assert!(save_preserving_larger(&path, key, &large).unwrap());
        assert_eq!(load_bytes(&path, key), large);

        // Smaller blob for the same driver/device key is ignored to preserve warmed pipelines.
        assert!(!save_preserving_larger(&path, key, &small).unwrap());
        assert_eq!(load_bytes(&path, key), large);

        // Larger blob for the same key updates the cache.
        assert!(save_preserving_larger(&path, key, &larger).unwrap());
        assert_eq!(load_bytes(&path, key), larger);

        // Different driver key replaces the stale cache even when smaller.
        let mut new_driver = key;
        new_driver.driver_version += 1;
        assert!(save_preserving_larger(&path, new_driver, &small).unwrap());
        assert_eq!(load_bytes(&path, new_driver), small);

        let _ = fs::remove_dir_all(&dir);
    }
}
