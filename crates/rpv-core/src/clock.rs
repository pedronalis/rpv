//! Monotonic clock in nanoseconds.
//!
//! On Unix this reads `CLOCK_MONOTONIC`, the clock Vulkan `present_timing` and Wayland
//! presentation feedback report in, so values compare directly with display timestamps.
//! Windows has no such shared domain here: it uses a process epoch (Rust's `Instant`), and only
//! differences of these values are consumed.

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

#[cfg(not(unix))]
pub fn monotonic_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::monotonic_ns;

    #[test]
    fn never_goes_backwards() {
        let mut last = monotonic_ns();
        for _ in 0..100_000 {
            let now = monotonic_ns();
            assert!(now >= last);
            last = now;
        }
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
