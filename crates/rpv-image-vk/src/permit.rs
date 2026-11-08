//! A standalone GPU proof needs a live guardian and the shared isolate lock.
use crate::{Error, Result};
use std::path::PathBuf;
pub struct Permit {
    path: PathBuf,
    nonce: String,
    #[cfg(unix)]
    lock: std::fs::File,
}
impl Permit {
    pub fn from_env() -> Result<Self> {
        #[cfg(not(unix))]
        {
            Err(Error::Guard("offscreen proof guard requires Unix".into()))
        }
        #[cfg(unix)]
        {
            use std::os::fd::FromRawFd;
            let path = std::env::var_os("RPV_IMAGE_LEASE").ok_or_else(|| {
                Error::Guard("run through scripts/phase7-offscreen-guard.py".into())
            })?;
            let nonce = std::env::var("RPV_IMAGE_NONCE")
                .map_err(|_| Error::Guard("missing nonce".into()))?;
            let fd = std::env::var("RPV_IMAGE_LOCK_FD")
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
                .filter(|fd| *fd >= 3)
                .ok_or_else(|| Error::Guard("missing lock fd".into()))?;
            let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
            if duplicate < 0 {
                return Err(Error::Guard("invalid inherited lock".into()));
            }
            let permit = Self {
                path: PathBuf::from(path),
                nonce,
                lock: unsafe { std::fs::File::from_raw_fd(duplicate) },
            };
            permit.check()?;
            Ok(permit)
        }
    }
    pub fn check(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
            let path = PathBuf::from(
                std::env::var_os("HOME").ok_or_else(|| Error::Guard("HOME missing".into()))?,
            )
            .join(".local/share/hypr-isolado/.gpu.lock");
            let expected = std::fs::metadata(path)?;
            let actual = self.lock.metadata()?;
            if actual.dev() != expected.dev()
                || actual.ino() != expected.ino()
                || unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
            {
                return Err(Error::Guard("wrong or occupied GPU lock".into()));
            }
        }
        let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&self.path)?)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| Error::Guard(e.to_string()))?
            .as_secs_f64();
        let valid = data["nonce"].as_str() == Some(&self.nonce)
            && data["unix"]
                .as_f64()
                .is_some_and(|t| t.is_finite() && (now - t).abs() < 5.0);
        #[cfg(unix)]
        let valid = valid && data["parent"].as_u64() == Some(unsafe { libc::getppid() } as u64);
        #[cfg(target_os = "linux")]
        let valid = valid
            && data["scope"].as_str().is_some_and(|scope| {
                scope.starts_with("rpv-phase7-offscreen-")
                    && scope.ends_with(".scope")
                    && std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|groups| {
                        groups
                            .lines()
                            .any(|line| line.ends_with(&format!("/{scope}")))
                    })
            });
        if !valid {
            return Err(Error::Guard("stale or mismatched guardian".into()));
        }
        Ok(())
    }
}
