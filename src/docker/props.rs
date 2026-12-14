//! Property tests of the Docker rules of #269 (rules 66 and following, written out at the top of
//! [`super::backend`]). Run by `scripts/property-tests.sh` with the other `props` modules.

use super::backend::{windows_cpu_percent, Platform, StatsReader};
use bollard::models as api;
use proptest::prelude::*;
use std::time::Instant;

/// An RFC 3339 time with 100 ns digits, `base` seconds after 2026-12-14T09:00:00Z.
fn stamp(units_100ns: u64) -> String {
    let (secs, frac) = (units_100ns / 10_000_000, units_100ns % 10_000_000);
    format!("2026-12-14T{:02}:{:02}:{:02}.{frac:07}Z", 9 + secs / 3600, secs % 3600 / 60, secs % 60)
}

fn windows_message(read: u64, preread: u64, procs: Option<u32>, used: Option<u64>, before: Option<u64>) -> api::ContainerStatsResponse {
    let cpu = |t: Option<u64>| api::ContainerCpuStats { cpu_usage: Some(api::ContainerCpuUsage { total_usage: t, ..Default::default() }), ..Default::default() };
    api::ContainerStatsResponse {
        read: Some(stamp(read)),
        preread: Some(stamp(preread)),
        num_procs: procs,
        cpu_stats: Some(cpu(used)),
        precpu_stats: Some(cpu(before)),
        os_type: Some("windows".into()),
        ..Default::default()
    }
}

proptest! {
    #![proptest_config(crate::metrics::props::config(256))]

    /// Rule 66: a Windows container's CPU share is exactly what the `docker stats` CLI works out:
    /// the counter's change (100 ns units) over the 100 ns units between `preread` and `read`
    /// times `num_procs`, as a percentage; it is there only when the time moved forward, the
    /// processor count is more than 0 and both counters are there and did not go back; it is
    /// finite and never negative, and a container that used nothing is 0.
    #[test]
    fn a_windows_cpu_share_is_the_clis(
        preread in 0u64..1_000_000_000, step in 0u64..100_000_000, back in proptest::bool::weighted(0.1),
        procs in proptest::option::of(0u32..64),
        before in proptest::option::of(0u64..1 << 50), used_step in 0u64..1 << 40,
    ) {
        let read = if back { preread.saturating_sub(step) } else { preread + step };
        let used = before.map(|b| if back { b.saturating_sub(used_step / 2) } else { b + used_step });
        let m = windows_message(read, preread, procs, used, before);
        let got = windows_cpu_percent(&m);
        let possible = (read.saturating_sub(preread) as f64) * procs.unwrap_or(0) as f64;
        match (before, used, procs) {
            (Some(b), Some(u), Some(p)) if p > 0 && read > preread && u >= b && possible >= 1.0 => {
                let want = (u - b) as f64 / possible * 100.0;
                let got = got.expect("a share") as f64;
                prop_assert!(got.is_finite() && got >= 0.0);
                prop_assert!((got - want).abs() <= want.abs() * 1e-5 + 1e-6, "{got} vs {want}");
            }
            _ => prop_assert_eq!(got, None),
        }
    }

    /// Rule 66: the platform follows the message's own `os_type`, else the engine's; "windows" in
    /// any case is Windows and everything else is Linux.
    #[test]
    fn the_platform_is_the_messages_else_the_engines(
        message in proptest::option::of(prop::sample::select(vec!["windows", "Windows", "linux", "", " windows "])),
        engine in prop::sample::select(vec!["windows", "linux", "", "freebsd"]),
    ) {
        let own = message.map(str::trim).filter(|m| !m.is_empty());
        let says = own.unwrap_or(engine);
        let want = if says.eq_ignore_ascii_case("windows") { Platform::Windows } else { Platform::Linux };
        prop_assert_eq!(Platform::of(message, engine), want);
    }

    /// Rule 66 and 63: a Windows stream never gives a negative or non-finite figure, whatever
    /// the counters do, and its memory is exactly the private working set.
    #[test]
    fn a_windows_stream_has_no_negative_figures(
        counters in proptest::collection::vec((0u64..1 << 40, 0u64..1 << 40, 0u64..1 << 40, 0u64..1 << 40), 2..12),
    ) {
        let mut reader = StatsReader::on_engine("windows");
        let t0 = Instant::now();
        let mut read = 0u64;
        for (i, (cpu, rx, blk, pws)) in counters.into_iter().enumerate() {
            let preread = read;
            read += 10_000_000;
            let mut m = windows_message(read, if i == 0 { 0 } else { preread }, Some(4), Some(cpu), Some(cpu / 2));
            m.networks = Some([("e".to_string(), api::ContainerNetworkStats { rx_bytes: Some(rx), tx_bytes: Some(rx), ..Default::default() })].into());
            m.storage_stats = Some(api::ContainerStorageStats { read_size_bytes: Some(blk), write_size_bytes: Some(blk), ..Default::default() });
            m.memory_stats = Some(api::ContainerMemoryStats { privateworkingset: Some(pws), usage: Some(1), limit: Some(1), ..Default::default() });
            let (s, _) = reader.read(&m, t0, i as f64).expect("a sample");
            prop_assert_eq!(s.mem_used, Some(pws));
            prop_assert_eq!((s.mem_limit, s.mem_pct, s.pids), (None, None, None));
            for v in [s.net_rx_bps, s.blk_read_bps, s.blk_write_bps].into_iter().flatten() {
                prop_assert!(v.is_finite() && v >= 0.0);
            }
            if let Some(c) = s.cpu_pct {
                prop_assert!(c.is_finite() && c >= 0.0);
            }
        }
    }
}
