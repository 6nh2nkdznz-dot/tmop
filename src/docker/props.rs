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

proptest! {
    #![proptest_config(crate::metrics::props::config(256))]

    /// Rule 68: each count and size of the engine's info is there exactly when the engine gave it
    /// (not negative; a CPU count or memory size also not 0), as the same number; one it left out
    /// is never 0.
    #[test]
    fn the_engines_info_keeps_what_it_gave(
        given in proptest::collection::vec(proptest::option::of(-3i64..1 << 40), 7),
    ) {
        let info = api::SystemInfo {
            ncpu: given[0], mem_total: given[1], containers: given[2], containers_running: given[3],
            containers_paused: given[4], containers_stopped: given[5], images: given[6], ..Default::default()
        };
        let m = super::backend::map_info(&info, None);
        let count = |v: Option<i64>| v.and_then(|n| u64::try_from(n).ok());
        prop_assert_eq!(m.cpus, count(given[0]).filter(|n| *n > 0));
        prop_assert_eq!(m.mem_total, count(given[1]).filter(|n| *n > 0));
        prop_assert_eq!((m.containers, m.containers_running, m.containers_paused, m.containers_stopped, m.images),
            (count(given[2]), count(given[3]), count(given[4]), count(given[5]), count(given[6])));
        // A row of counts is there exactly when one of its parts is.
        prop_assert_eq!(m.containers_by_state().is_some(), given[3..6].iter().any(|v| count(*v).is_some()));
        prop_assert_eq!(m.containers_running_of_all().is_some(), count(given[2]).is_some() || count(given[3]).is_some());
    }

    /// Rule 68: a prune's text names the count removed, and a size only when the engine gave one
    /// that is not negative; "reclaimed" never stands before a size that was not given, and
    /// nothing removed with nothing freed is "No images to prune".
    #[test]
    fn a_prune_text_names_only_what_was_given(removed in prop_oneof![Just(0usize), 0usize..1000], reclaimed in proptest::option::of(prop_oneof![Just(0i64), -5i64..1 << 45])) {
        let text = super::backend::pruned("images", removed, reclaimed);
        let size = reclaimed.filter(|b| *b >= 0);
        prop_assert_eq!(text.contains("reclaimed"), size.is_some_and(|b| removed > 0 || b > 0), "{}", text);
        if removed > 0 {
            prop_assert!(text.starts_with(&format!("Pruned {removed} images")), "{}", text);
        } else if size.unwrap_or(0) == 0 {
            prop_assert_eq!(text.as_str(), "No images to prune");
        } else {
            prop_assert!(text.starts_with("No images removed, reclaimed "), "{}", text);
        }
        if size.is_none() {
            prop_assert!(!text.contains(" B"), "no size: {}", text);
        }
    }

    /// Rule 71: only a start or a stop of a container in that state already is information; every
    /// other result is a success or an error, and an error keeps the engine's words.
    #[test]
    fn only_an_already_state_is_information(which in 0usize..7, already in proptest::bool::ANY, failed in proptest::bool::weighted(0.3)) {
        use super::backend::{action_outcome, ContainerAction, Effect, NoticeKind};
        let action = [ContainerAction::Start, ContainerAction::Stop, ContainerAction::Restart, ContainerAction::Kill, ContainerAction::Pause, ContainerAction::Unpause, ContainerAction::Remove { force: false, volumes: false }].into_iter().nth(which).unwrap();
        let result = if failed {
            Err(bollard::errors::Error::DockerResponseServerError { status_code: 500, message: "boom".into() })
        } else {
            Ok(if already && which < 2 { Effect::Already } else { Effect::Done })
        };
        match action_outcome(&action, "c", result) {
            Ok((NoticeKind::Info, text)) => prop_assert!(which < 2 && already && !failed && text.starts_with("c is already "), "{}", text),
            Ok((kind, _)) => prop_assert!(kind == NoticeKind::Success && !failed),
            Err(text) => prop_assert!(failed && text.ends_with(": boom")),
        }
    }
}

proptest! {
    #![proptest_config(crate::metrics::props::config(256))]

    /// Rule 70: the stream stalls at exactly the lateness the gap rule (rule 64) uses: for any
    /// stream and any wait, the newest sample is no longer current after `wait` seconds exactly
    /// when a message arriving then would come after a gap for being late (times in quarters of a
    /// second, so the comparison at the limit is exact); a stalled container has no figure and a
    /// container on time shows its newest sample unchanged.
    #[test]
    fn a_stalled_stream_is_late_by_the_gap_rule(
        steps in proptest::collection::vec(1u32..24, 0..9), wait in 0u32..80,
    ) {
        use super::backend::{Arrival, ContainerStats};
        use super::model::StatsSample;
        let q = |n: u32| n as f64 / 4.0;
        let sample = |at: f64| StatsSample { cpu_pct: Some(12.5), mem_used: Some(7), read: Some(at), ..Default::default() };
        let mut c = ContainerStats::default();
        let mut at = 1000.0;
        c.push(sample(at), Arrival { preread: None, fresh: true, local: at }, Instant::now());
        for s in steps {
            let prev = at;
            at += q(s);
            c.push(sample(at), Arrival { preread: Some(prev), fresh: false, local: at }, Instant::now());
        }
        let now = at + q(wait);
        let stalled = c.stalled(now);
        let mut next = c.clone();
        next.push(sample(now), Arrival { preread: Some(at), fresh: false, local: now }, Instant::now());
        let late = wait > 0 && next.times.back().is_some_and(|s| s.gap);
        prop_assert_eq!(stalled, late, "waited {} s after {} samples", q(wait), c.times.len());
        if stalled {
            prop_assert_eq!(c.current(now), StatsSample::default());
        } else {
            prop_assert_eq!(c.current(now).cpu_pct, Some(12.5));
        }
        // The next message brings the current value back.
        prop_assert_eq!(next.current(now).cpu_pct, Some(12.5));
    }
}
