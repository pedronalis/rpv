#![allow(unsafe_code)]
//! Monotonic clock in nanoseconds.
//!
//! On Unix this reads `CLOCK_MONOTONIC`, and on Windows it reads `QueryPerformanceCounter`
//! scaled by `QueryPerformanceFrequency` in 128-bit arithmetic — the same host clock domains
//! Vulkan `present_timing` and `calibrated_timestamps` expose on each platform.

/// Converts a Windows `QueryPerformanceCounter` tick count to nanoseconds using `u128` arithmetic.
pub fn qpc_to_ns(count: i64, freq: i64) -> u64 {
    if count <= 0 || freq <= 0 {
        return 0;
    }
    let val = (count as u128).saturating_mul(1_000_000_000) / (freq as u128);
    u64::try_from(val).unwrap_or(u64::MAX)
}

/// Converts nanoseconds into Windows `QueryPerformanceCounter` ticks using `u128` arithmetic.
pub fn ns_to_qpc(ns: u64, freq: i64) -> u64 {
    if freq <= 0 {
        return 0;
    }
    let val = (ns as u128).saturating_mul(freq as u128) / 1_000_000_000;
    u64::try_from(val).unwrap_or(u64::MAX)
}

#[cfg(windows)]
mod win_qpc {
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
        fn QueryPerformanceCounter(performance_count: *mut i64) -> i32;
    }

    pub fn frequency() -> Option<i64> {
        static FREQ: OnceLock<i64> = OnceLock::new();
        let f = *FREQ.get_or_init(|| {
            let mut v: i64 = 0;
            // SAFETY: valid aligned pointer; QueryPerformanceFrequency never fails since WinXP.
            if unsafe { QueryPerformanceFrequency(&raw mut v) } != 0 && v > 0 {
                v
            } else {
                0
            }
        });
        (f > 0).then_some(f)
    }

    pub fn counter() -> i64 {
        let mut v: i64 = 0;
        // SAFETY: valid aligned pointer; QueryPerformanceCounter never fails since WinXP.
        let _ = unsafe { QueryPerformanceCounter(&raw mut v) };
        v
    }
}

/// Returns the Windows QPC frequency in Hz, or `None` on non-Windows platforms.
pub fn qpc_frequency() -> Option<i64> {
    #[cfg(windows)]
    {
        win_qpc::frequency()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(unix)]
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // CLOCK_MONOTONIC is always available; the call cannot fail with a valid pointer.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    debug_assert_eq!(rc, 0);
    (ts.tv_sec.max(0) as u64) * 1_000_000_000 + ts.tv_nsec.max(0) as u64
}

#[cfg(windows)]
pub fn monotonic_ns() -> u64 {
    if let Some(freq) = win_qpc::frequency() {
        return qpc_to_ns(win_qpc::counter(), freq);
    }
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[cfg(all(not(unix), not(windows)))]
pub fn monotonic_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::{monotonic_ns, ns_to_qpc, qpc_to_ns};

    #[test]
    fn never_goes_backwards() {
        let mut last = monotonic_ns();
        for _ in 0..100_000 {
            let now = monotonic_ns();
            assert!(now >= last);
            last = now;
        }
    }

    #[test]
    fn qpc_conversion_is_exact_and_overflow_free() {
        // Standard 10 MHz Windows QPC frequency (100 ns per tick).
        let freq_10m = 10_000_000_i64;
        assert_eq!(qpc_to_ns(0, freq_10m), 0);
        assert_eq!(qpc_to_ns(-5, freq_10m), 0);
        assert_eq!(qpc_to_ns(10, 0), 0);
        assert_eq!(qpc_to_ns(10_000_000, freq_10m), 1_000_000_000);
        assert_eq!(ns_to_qpc(1_000_000_000, freq_10m), 10_000_000);
        assert_eq!(ns_to_qpc(16_666_600, freq_10m), 166_666);

        // Multi-year uptime at 24 MHz must not overflow u64 intermediate math.
        let freq_24m = 24_000_000_i64;
        let ten_years_ticks = freq_24m * 86_400 * 365 * 10;
        let ten_years_ns = qpc_to_ns(ten_years_ticks, freq_24m);
        assert_eq!(ten_years_ns, 86_400_u64 * 365 * 10 * 1_000_000_000);
        assert_eq!(ns_to_qpc(ten_years_ns, freq_24m), ten_years_ticks as u64);

        // Classic 3.579545 MHz ACPI/HPET timer round-trip within 1 tick (~280 ns).
        let freq_acpi = 3_579_545_i64;
        let t_ns = qpc_to_ns(1_000_000, freq_acpi);
        let back = ns_to_qpc(t_ns, freq_acpi);
        assert!(back.abs_diff(1_000_000) <= 1);
    }

    #[cfg(unix)]
    #[test]
    fn agrees_with_av_gettime_relative_within_a_millisecond() {
        let before = rpv_bridge::monotonic_ns();
        let own = monotonic_ns();
        let after = rpv_bridge::monotonic_ns();
        assert!(own + 1_000_000 >= before, "own {own} before {before}");
        assert!(own <= after + 1_000_000, "own {own} after {after}");
    }
}
