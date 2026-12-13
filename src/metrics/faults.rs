//! Hard faults: pages a program needed that were no longer in memory and had to be read back
//! from disk (#218). Each backend reads one cumulative counter per sample; [`CounterRate`] turns
//! it into a rate over the real time between samples, and the pure decoders below read the
//! counter out of what the system returns.
//!
//! * Windows: `PageReadIoCount` of `NtQuerySystemInformation(SystemPerformanceInformation)`, the
//!   number of disk reads made to resolve hard faults (one read may bring in several pages). It
//!   is the raw counter behind Performance Monitor's `\Memory\Page Reads/sec`. The same call
//!   also gives `PageReadCount`, the pages those reads brought in (`\Memory\Pages Input/sec`),
//!   shown as the "Pages read" fact.
//! * Linux: `pgmajfault` in `/proc/vmstat`, major (hard) faults. No "Pages read": `pgpgin` is
//!   all block input in KiB and `pswpin` only pages read from swap (not those of programs' own
//!   files), so neither is the pages read for hard faults.
//! * macOS: `pageins` of `host_statistics64(HOST_VM_INFO64)`, pages read in (what `vm_stat`
//!   prints as "Pageins"); a count of pages, not of faults, so the UI calls it page-ins.

use std::time::Instant;

/// What the hard-fault figure of a backend counts, for the UI ([`super::Sources::hard_faults`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultSource {
    /// The figure's name in the graph legend and the facts: "Hard faults", "Page-ins".
    pub label: &'static str,
    /// The tooltip: what the figure counts and where it comes from.
    pub about: &'static str,
    /// The tooltip of the "Pages read" fact beside the hard faults
    /// ([`super::MemorySample::pages_read`]); `None` where the backend has no such count.
    pub pages_read: Option<&'static str>,
}

/// Readings closer together than this give no rate: a handful of faults in a few milliseconds
/// (a refresh right after a sample) would read as a burst. The older reading is kept, so the
/// next one is measured from it.
pub const MIN_RATE_SECS: f64 = 0.2;

/// A per-second rate of a cumulative counter, from the change between two readings over the real
/// time between them. No rate on the first reading, after the counter went back (a reset or a
/// 32-bit counter that wrapped) or after a reading that failed; after a pause the rate is the
/// average over the pause, never more than the counter moved.
#[derive(Clone, Copy, Debug, Default)]
pub struct CounterRate {
    mark: Option<(Instant, u64)>,
}

impl CounterRate {
    /// Takes the reading `value` (`None`: it could not be read) taken at `now`; returns the rate
    /// since the reading before it, when there is one.
    pub fn update(&mut self, now: Instant, value: Option<u64>) -> Option<f64> {
        let Some(value) = value else {
            self.mark = None;
            return None;
        };
        let Some((t, before)) = self.mark else {
            self.mark = Some((now, value));
            return None;
        };
        if value < before {
            self.mark = Some((now, value));
            return None;
        }
        let dt = now.saturating_duration_since(t).as_secs_f64();
        if dt < MIN_RATE_SECS {
            return None;
        }
        self.mark = Some((now, value));
        Some((value - before) as f64 / dt)
    }
}

/// `pgmajfault` of `/proc/vmstat`: major (hard) faults since boot.
pub fn vmstat_pgmajfault(text: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let mut f = l.split_ascii_whitespace();
        (f.next()? == "pgmajfault").then(|| f.next()?.parse().ok()).flatten()
    })
}

/// Byte offset of `PageReadIoCount` in `SYSTEM_PERFORMANCE_INFORMATION` (ntexapi.h): four
/// `LARGE_INTEGER`s, then `ULONG`s from `IoReadOperationCount` on (`CommittedPages` at 48,
/// `PageReadCount` at 80). The same on 32- and 64-bit Windows.
pub const PERF_PAGE_READ_IO_COUNT: usize = 84;

/// Byte offset of `PageReadCount`: the pages the reads at [`PERF_PAGE_READ_IO_COUNT`] brought in.
pub const PERF_PAGE_READ_COUNT: usize = 80;

/// Byte offset of `CommittedPages`, for checking the layout against `GlobalMemoryStatusEx`.
pub const PERF_COMMITTED_PAGES: usize = 48;

/// A `ULONG` at `offset` of a `SYSTEM_PERFORMANCE_INFORMATION` the system returned (`len` bytes
/// of `buf` filled); `None` when it did not fill that far.
pub fn perf_info_u32(buf: &[u8], len: usize, offset: usize) -> Option<u32> {
    let b = buf.get(offset..offset + 4).filter(|_| offset + 4 <= len)?;
    Some(u32::from_ne_bytes(b.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(start: Instant, secs: f64) -> Instant {
        start + Duration::from_secs_f64(secs)
    }

    #[test]
    fn the_first_reading_has_no_rate() {
        let t = Instant::now();
        let mut r = CounterRate::default();
        assert_eq!(r.update(t, Some(1_000_000)), None, "a counter since boot is not a burst");
        assert_eq!(r.update(at(t, 1.0), Some(1_000_050)), Some(50.0));
    }

    #[test]
    fn rates_follow_the_real_time_between_readings() {
        let t = Instant::now();
        let mut r = CounterRate::default();
        r.update(t, Some(0));
        assert_eq!(r.update(at(t, 0.5), Some(100)), Some(200.0), "half a second");
        assert_eq!(r.update(at(t, 2.5), Some(300)), Some(100.0), "two seconds");
        assert_eq!(r.update(at(t, 3.5), Some(300)), Some(0.0), "idle");
        assert_eq!(r.update(at(t, 8.5), Some(800)), Some(100.0), "five seconds");
    }

    #[test]
    fn a_pause_averages_instead_of_spiking() {
        let t = Instant::now();
        let mut r = CounterRate::default();
        r.update(t, Some(0));
        r.update(at(t, 1.0), Some(10));
        // Ten minutes paused with 6000 faults in a burst somewhere: the average, not 6000/s.
        assert_eq!(r.update(at(t, 601.0), Some(6010)), Some(10.0));
    }

    #[test]
    fn a_reading_right_after_another_waits_for_the_next() {
        let t = Instant::now();
        let mut r = CounterRate::default();
        r.update(t, Some(0));
        assert_eq!(r.update(at(t, 0.05), Some(5)), None, "a refresh 50 ms later");
        assert_eq!(r.update(at(t, 1.0), Some(20)), Some(20.0), "measured from the older reading");
    }

    #[test]
    fn a_reset_or_a_failed_reading_starts_over() {
        let t = Instant::now();
        let mut r = CounterRate::default();
        r.update(t, Some(4_294_967_000));
        assert_eq!(r.update(at(t, 1.0), Some(200)), None, "went back: wrapped or reset");
        assert_eq!(r.update(at(t, 2.0), Some(260)), Some(60.0));
        assert_eq!(r.update(at(t, 3.0), None), None, "could not be read");
        assert_eq!(r.update(at(t, 4.0), Some(9_999)), None, "a new first reading");
        assert_eq!(r.update(at(t, 5.0), Some(10_000)), Some(1.0));
    }

    #[test]
    fn vmstat_gives_major_faults() {
        let text = "nr_free_pages 123\npgfault 98765432\npgmajfault 4321\npgmajfault_s 1\npswpin 0\n";
        assert_eq!(vmstat_pgmajfault(text), Some(4321));
        assert_eq!(vmstat_pgmajfault("pgfault 1\n"), None, "an old kernel without it");
        assert_eq!(vmstat_pgmajfault("pgmajfault x\n"), None);
        assert_eq!(vmstat_pgmajfault(""), None);
    }

    #[test]
    fn performance_information_reads_its_counters_where_filled() {
        let mut buf = vec![0u8; 128];
        buf[PERF_PAGE_READ_IO_COUNT..PERF_PAGE_READ_IO_COUNT + 4].copy_from_slice(&123_456u32.to_ne_bytes());
        assert_eq!(perf_info_u32(&buf, 128, PERF_PAGE_READ_IO_COUNT), Some(123_456));
        assert_eq!(perf_info_u32(&buf, 86, PERF_PAGE_READ_IO_COUNT), None, "the system filled less");
        assert_eq!(perf_info_u32(&buf[..60], 128, PERF_PAGE_READ_IO_COUNT), None, "a short buffer");
        buf[PERF_PAGE_READ_COUNT..PERF_PAGE_READ_COUNT + 4].copy_from_slice(&654_321u32.to_ne_bytes());
        assert_eq!(perf_info_u32(&buf, 128, PERF_PAGE_READ_COUNT), Some(654_321), "pages read, just before the reads");
        assert_eq!(perf_info_u32(&buf, 128, PERF_PAGE_READ_IO_COUNT), Some(123_456), "the reads unchanged");
        assert_eq!(perf_info_u32(&buf, 84, PERF_PAGE_READ_COUNT), Some(654_321), "filled just far enough");
        assert_eq!(perf_info_u32(&buf, 83, PERF_PAGE_READ_COUNT), None);
    }
}
