//! The clock sample times are read from (#250): monotonic, and counting the time the machine
//! was suspended (sleep, hibernation), so a sleep between two samples is as long on the history's
//! time axis as it really was, and the gap rule ([`super::is_gap`]) sees it.
//!
//! `std::time::Instant` does not promise this ("not specified whether system suspends count as
//! elapsed time"), and on two of the three systems it does not count it:
//!
//! * Linux: `Instant` reads `CLOCK_MONOTONIC`, which stops during suspend; read here:
//!   `CLOCK_BOOTTIME` (since Linux 2.6.39), the same clock plus the time suspended.
//! * macOS: `Instant` reads `CLOCK_UPTIME_RAW` (`mach_absolute_time`), which stops during sleep;
//!   read here: `CLOCK_MONOTONIC_RAW`, which Apple's Libc answers from `mach_continuous_time`
//!   (macOS 10.12), the same ticks plus the time asleep.
//! * Windows: `Instant` reads `QueryPerformanceCounter`, which counts sleep and hibernation;
//!   read here: `Instant` itself.
//!
//! Sources: clock_gettime(2) on Linux; Apple's Libc `gen/clock_gettime.c` (`CLOCK_MONOTONIC_RAW`
//! reads `mach_continuous_time`) and xnu `mach_time.h` ("like mach_absolute_time, but advances
//! during sleep"); Microsoft's "Acquiring high-resolution time stamps" (QPC counts "the time when
//! the machine was in a sleep state such as standby, hibernate, or connected standby").
//!
//! Only sample times and what is measured against them use this clock: the history's stamps, the
//! alerts' hold times, the CPU package power's span. Waits, timeouts, animation and repaint
//! scheduling stay on `Instant`, the clock the system's own timers run on. So do the counter
//! rates; what multiplies a rate by a time span (App history's bytes) takes the span on their
//! clock, `Snapshot::rate_secs`, not from the sample times.

use std::time::Duration;

/// Time on the suspend-counting monotonic clock since an arbitrary fixed point (the boot on
/// Linux and macOS). Never goes back; only differences mean anything.
pub fn now() -> Duration {
    imp::now()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod imp {
    use std::time::Duration;

    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    // Apple's Libc answers CLOCK_MONOTONIC_RAW from mach_continuous_time, which advances during
    // sleep. (CLOCK_MONOTONIC there is the wall clock minus the boot time, so it moves with
    // changes of the system time.)
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;

    pub fn now() -> Duration {
        // Not a struct literal: on some targets (32-bit musl, glibc with 64-bit time) libc's
        // timespec has private padding fields, and a literal would not compile there.
        let mut ts = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: `ts` points to writable memory of a timespec's size and alignment for the
        // duration of the call; on success (0) the call has written all of it.
        if unsafe { libc::clock_gettime(CLOCK, ts.as_mut_ptr()) } == 0 {
            // SAFETY: initialised by the successful call above.
            let ts = unsafe { ts.assume_init() };
            // Both are non-negative and tv_nsec is below 10^9 on success (POSIX).
            Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
        } else {
            // Not reached on any supported kernel; the clock that does not count suspend is
            // better than none.
            super::fallback()
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    /// Windows: `Instant` is `QueryPerformanceCounter`, which counts sleep and hibernation.
    pub fn now() -> std::time::Duration {
        super::fallback()
    }
}

/// `Instant`, as a duration since the first call in this process.
fn fallback() -> Duration {
    use std::sync::OnceLock;
    use std::time::Instant;
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// The clock never goes back and keeps pace with `Instant` while the machine is awake.
    #[test]
    fn advances_at_the_rate_of_real_time() {
        // Each reading of this clock is bracketed by two of `Instant`, so the check holds however
        // long the thread is descheduled between reads (a loaded CI runner): awake, both clocks
        // run at the same rate (Linux: BOOTTIME is MONOTONIC plus the time suspended; macOS:
        // the same mach ticks plus the time asleep; elsewhere the same clock).
        let i0 = Instant::now();
        let a = now();
        let i1 = Instant::now();
        let mut prev = a;
        for _ in 0..1000 {
            let t = now();
            assert!(t >= prev, "went back: {prev:?} -> {t:?}");
            prev = t;
        }
        std::thread::sleep(Duration::from_millis(200));
        let i2 = Instant::now();
        let b = now();
        let i3 = Instant::now();
        let d = b - a;
        // Clock resolutions and rounding to whole nanoseconds; a sleep may end a tick early.
        let slack = Duration::from_millis(2);
        assert!(d + slack >= Duration::from_millis(200), "{d:?} over a 200 ms sleep");
        let (inner, outer) = (i2 - i1, i3 - i0);
        assert!(d + slack >= inner && d <= outer + slack, "this clock {d:?}, Instant between {inner:?} and {outer:?}");
    }

    /// On Linux it is CLOCK_BOOTTIME, the clock `/proc/uptime` is read from (the kernel's
    /// `ktime_get_boottime`): both are the time since boot, suspend included.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_reads_the_time_since_boot_as_proc_uptime_does() {
        let before = now();
        let uptime: f64 = std::fs::read_to_string("/proc/uptime").unwrap().split_whitespace().next().unwrap().parse().unwrap();
        let after = now();
        // /proc/uptime has two decimals.
        assert!(uptime >= before.as_secs_f64() - 0.02 && uptime <= after.as_secs_f64() + 0.02, "/proc/uptime {uptime}, this clock {before:?}..{after:?}");
    }
}
