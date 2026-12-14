//! Property tests of the time and rate core (#241): the pure logic between a raw counter the
//! system reports and a sample stored in the history. Each property states a rule for every
//! input the generators make, the awkward ones included (counters that go back or wrap, no time
//! or very long times between readings, equal time stamps, NaN and infinite floats, very long
//! histories, capacities of 0 and 1, the first reading). This list is the start of TMOP's
//! written specification; the tests below check it.
//!
//! **Rates of cumulative counters**
//! 1. A rate is never negative, NaN or infinite.
//! 2. Where both readings are valid, a rate is the change of the counter divided by the real time
//!    between the two readings.
//! 3. The first reading gives no rate: no value at all, never 0 (#243; rule 39 in
//!    [`super::reading`]). Nor do two readings without time between them, and for network and
//!    disks a sample in which no interface or disk was read both times (another set of disks on
//!    Linux). A counter that went back (reset, a 32- or 64-bit counter that wrapped, a device
//!    replaced) gives no rate, never a spike: hard faults ([`super::faults::CounterRate`]) have
//!    no value for that sample; a network interface or disk whose counter went back counts as
//!    nothing moved (0) beside the others measured.
//! 4. Hard faults: readings less than 0.2 s apart give no rate and the older reading is kept, so
//!    the next rate covers the whole time; after a pause the rate is the average over the pause,
//!    so rate x time is exactly what the counter moved.
//! 5. Network: each interface is compared only with its own earlier reading. One that was not
//!    counted before (new, or up again) and one whose counter went back add nothing, so its
//!    traffic since boot can never show as one sample's burst.
//! 6. Disks: a disk is only measured against its own earlier reading; one that is new adds
//!    nothing, and one whose idle time went back (Windows) is left out rather than read as
//!    100 % active. Throughput of the grouped view is the sum of the disks'.
//!
//! **CPU percentages from tick counters**
//! 7. Busy and kernel shares lie within 0-100 %, and the kernel share never exceeds the busy one.
//! 8. No time passed, or any of the counters went back: no share at all (`None`, never a made-up
//!    100 %). The collectors keep it as no reading (#243): a gap in the graph, "—" in
//!    text, an empty cell in a recording, no input to an alert; never 0 %.
//! 9. Where the counters are consistent, busy = (time - idle) / time and kernel = (kernel time -
//!    idle) / time.
//! 10. The share of all processors together lies between the least and the most busy processor:
//!     a part is never busier than the whole allows, nor the whole busier than its busiest part.
//! 11. Disk active time lies within 0-100 %; the grouped view's lies between its disks' least and
//!     most active, and is their average where no disk is cut off at 100 %.
//!
//! **CPU package power from energy counters**
//! 12. Watts are never negative, NaN or infinite, and never above 1000 W per package.
//! 13. A value is energy used / counter time between two readings, a counter with a known range
//!     followed over one wrap.
//! 14. No value on the first reading, after a counter reset (going back without a known range),
//!     after a reading with no or negative time, or over more than 60 s (a pause or sleep).
//! 15. The total is the sum of the packages, and there is a total only when every package read
//!     now has a value.
//!
//! **History, stamps and gaps**
//! 16. A series keeps the newest values it was given, in order, at most its capacity of them (at
//!     least 2); filling or shrinking it drops only the oldest.
//! 17. Every series of the history and its time stamps stay in step: the newest value of each
//!     belongs to the newest stamp, and a series that started later is just shorter.
//! 18. Stamps never go back in time.
//! 19. A gap lies between two samples exactly when both were taken while paused, or the time
//!     between them is more than twice the slower of their intervals plus 0.25 s. So a late
//!     sample is no gap, and a pause or sleep is one of its real length: the clock places every
//!     sample at its real time, never one update after the one before.
//! 20. A sample without a reading (no temperature, power, fault rate, CPU share, current clock,
//!     network or disk rate; a disk that is gone) is stored as a gap (NaN), never as 0.
//! 21. The clock: the newest sample has age 0, ages grow towards the older samples and are the
//!     real time back from the newest in updates; the sample it finds nearest to a time is the
//!     nearest one.
//! 22. Stamps kept beside the history for the UI's own rings carry the history's times; they
//!     have a gap wherever the history had one between two taken samples (never bridging a
//!     pause), none between two samples taken one after the other unless the history has one,
//!     and none where a single frame came too late at a steady interval.
//! 23. Sample times include the time the machine was suspended ([`super::sample_time`]): a sleep
//!     between two samples is a gap of its real length, in the history and in the UI's stamps,
//!     never a sample on time. Rates of counters that only move while the machine is awake are
//!     timed by `Instant` (on Linux and macOS the time awake, on Windows the whole time: either
//!     way no spike); the CPU package power, whose counter may run on through a sleep, is timed
//!     by the sample clock, so a sleep is a span over its 60 s limit and gives no value (rule 14).
//!
//! Rules 24-32 (from stored samples to points on screen, and the text printed beside them) carry
//! the list on in [`crate::ui::graph_map`]; rules 33-41 (a reading is measured, estimated or
//! unavailable, #243) in [`super::reading`].
//!
//! **Inputs left out, and why** (each is noted at its generator): a monotonic clock does not run
//! backwards and does not give NaN, so sample times and the hard-fault clock only move forward;
//! sampling intervals are at least 1 ms; one reading never lists the same CPU package twice (both readers
//! drop duplicates).
//!
//! Runs are deterministic: a fixed seed and a bounded number of cases ([`config`]). To search
//! further, set `PROPTEST_RNG_SEED` (any number) and `PROPTEST_CASES`. A failure writes its seed
//! to `proptest-regressions/metrics/props.txt`. Commit that file with the fix (every run replays it
//! first), and keep the smallest failing case as a named `#[test]` beside the code it concerns.

use super::common::{disk_deltas, group_disks, net_delta, tick_delta_pct, DiskCounters, NetMark, Ticks};
use super::cpu_power::{EnergyMeter, EnergyReading};
use super::faults::{CounterRate, MIN_RATE_SECS};
use super::{is_gap, Clock, History, SampleStamps, Series, Snapshot, Stamp};
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Cases per property unless `PROPTEST_CASES` says otherwise: enough to hit the edges the
/// generators lean towards, few enough that the whole module runs in well under a second.
const CASES: u32 = 256;

/// A fixed seed unless `PROPTEST_RNG_SEED` is set, so CI runs the same cases every time.
pub(crate) fn config(cases: u32) -> ProptestConfig {
    let mut c = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        c.cases = cases;
    }
    if std::env::var_os("PROPTEST_RNG_SEED").is_none() {
        c.rng_seed = RngSeed::Fixed(0x7140_2410);
    }
    c.failure_persistence = Some(Box::new(FileFailurePersistence::SourceParallel("proptest-regressions")));
    c
}

/// Whether `a` and `b` agree to a relative `tol` (or absolutely, near 0).
fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol * a.abs().max(b.abs()).max(1.0)
}

/// Milliseconds between two readings, leaning on the edges: none at all, just under and over the
/// hard-fault minimum, a normal second, a pause of minutes, a sleep of a day.
pub(crate) fn gap_ms() -> impl Strategy<Value = u64> {
    prop_oneof![
        2 => Just(0u64),
        3 => 1..400u64,
        6 => 400..3_000u64,
        2 => 3_000..600_000u64,
        1 => 600_000..86_400_000u64,
    ]
}

// ---------------------------------------------------------------------------------------------
// Rates of cumulative counters (rules 1-6)

/// The next reading of a counter: unreadable, moved on by a little, an arbitrary value (reset,
/// a replaced device, a big jump), or moved on within 32 bits (wraps like a `ULONG` counter).
#[derive(Clone, Debug)]
enum Next {
    Missing,
    Add(u64),
    Any(u64),
    Wrap32(u64),
}

fn next_reading() -> impl Strategy<Value = Next> {
    prop_oneof![
        1 => Just(Next::Missing),
        8 => (0..5_000_000u64).prop_map(Next::Add),
        2 => any::<u64>().prop_map(Next::Any),
        2 => (0..5_000_000u64).prop_map(Next::Wrap32),
    ]
}

/// A 64-bit counter, now and then just short of wrapping.
fn counter64() -> impl Strategy<Value = u64> {
    prop_oneof![3 => any::<u64>(), 1 => (u64::MAX - 10_000_000)..=u64::MAX]
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rules 1-4 for [`CounterRate`].
    #[test]
    fn hard_fault_rates_follow_the_counter_and_the_real_time(start in any::<u32>(), steps in prop::collection::vec((gap_ms(), next_reading()), 1..40)) {
        let t0 = Instant::now();
        let mut r = CounterRate::default();
        let (mut ms, mut counter) = (0u64, start as u64);
        // The reading a rate is measured from: (ms, value). What the type promises, written out.
        let mut mark: Option<(u64, u64)> = None;
        for (i, (adv, next)) in steps.into_iter().enumerate() {
            ms += adv;
            let value = match next {
                Next::Missing => None,
                Next::Add(d) => Some(counter.saturating_add(d)),
                Next::Any(v) => Some(v),
                Next::Wrap32(d) => Some((counter % (1 << 32) + d) % (1 << 32)),
            };
            if let Some(v) = value {
                counter = v;
            }
            let got = r.update(t0 + Duration::from_millis(ms), value);
            if let Some(rate) = got {
                prop_assert!(rate.is_finite() && rate >= 0.0, "rule 1: {rate}");
            }
            match (mark, value) {
                (_, None) => {
                    prop_assert_eq!(got, None, "an unreadable counter");
                    mark = None;
                }
                (None, Some(v)) => {
                    prop_assert_eq!(got, None, "step {}: the first reading", i);
                    mark = Some((ms, v));
                }
                (Some((_, before)), Some(v)) if v < before => {
                    prop_assert_eq!(got, None, "went back: a reset or a wrap");
                    mark = Some((ms, v));
                }
                (Some((at, before)), Some(v)) => {
                    let dt = (ms - at) as f64 / 1000.0;
                    if dt < MIN_RATE_SECS {
                        prop_assert_eq!(got, None, "too soon after the reading before");
                    } else {
                        let rate = got.expect("a rate");
                        prop_assert!(close(rate, (v - before) as f64 / dt, 1e-9), "rule 2: {rate} vs {}", (v - before) as f64 / dt);
                        prop_assert!(close(rate * dt, (v - before) as f64, 1e-9), "never more than the counter moved");
                        mark = Some((ms, v));
                    }
                }
            }
        }
    }

    /// Rules 1-3 and 5 for [`net_delta`].
    #[test]
    fn network_rates_measure_each_interface_against_itself(
        before in prop::collection::btree_map(0..6u8, (counter64(), counter64()), 0..5),
        moves in prop::collection::btree_map(0..8u8, (next_reading(), next_reading()), 0..7),
        adv in gap_ms(),
        first in any::<bool>(),
        link in prop_oneof![Just(0u64), 1..100_000_000_000u64],
    ) {
        let t0 = Instant::now();
        let now = t0 + Duration::from_millis(adv);
        let step = |c: u64, n: &Next| match n {
            Next::Missing => c,
            Next::Add(d) => c.saturating_add(*d),
            Next::Any(v) => *v,
            // Network counters are 64-bit: they wrap there.
            Next::Wrap32(d) => c.wrapping_add(*d),
        };
        let prev: NetMark<u8> = (t0, before.iter().map(|(id, (r, s))| (*id, *r, *s)).collect());
        let ifs: Vec<(u8, u64, u64)> = moves
            .iter()
            .map(|(id, (nr, ns))| {
                let (r, s) = before.get(id).copied().unwrap_or((0, 0));
                (*id, step(r, nr), step(s, ns))
            })
            .collect();
        let n = net_delta(if first { None } else { Some(&prev) }, now, &ifs, link);
        for v in [n.rx_bps, n.tx_bps].into_iter().flatten() {
            prop_assert!(v.is_finite() && v >= 0.0, "rule 1: {v}");
        }
        prop_assert_eq!(n.rx_bps.is_some(), n.tx_bps.is_some());
        // Rule 40: a link speed only where one is reported, never 0; utilisation only with it and
        // the rates, within 0-100 %.
        prop_assert_eq!(n.link_bps, (link > 0).then_some(link as f64), "rule 40");
        prop_assert_eq!(n.utilization_pct.is_some(), link > 0 && n.rx_bps.is_some(), "rule 40: {:?}", n.utilization_pct);
        if let Some(u) = n.utilization_pct {
            prop_assert!((0.0..=100.0).contains(&u), "{u}");
        }
        if first {
            prop_assert_eq!((n.rx_bps, n.tx_bps), (None, None), "rule 3: the first reading has no rate, not 0");
            return Ok(());
        }
        // Interfaces read both times; with none (and some up) or without time: no reading.
        let counted = ifs.iter().filter(|i| before.contains_key(&i.0)).count();
        if adv == 0 || (counted == 0 && !ifs.is_empty()) {
            prop_assert_eq!((n.rx_bps, n.tx_bps), (None, None), "rule 3: nothing to compare");
            return Ok(());
        }
        let (Some(rx), Some(tx)) = (n.rx_bps, n.tx_bps) else {
            return Err(TestCaseError::fail("rule 2: two readings of the same interfaces give a rate"));
        };
        let dt = (adv as f64 / 1000.0).max(1e-3);
        let moved = |pick: fn(&(u8, u64, u64)) -> u64, old: fn(&(u64, u64)) -> u64| -> f64 {
            ifs.iter().filter_map(|i| before.get(&i.0).map(|b| pick(i).saturating_sub(old(b)) as f64)).sum()
        };
        prop_assert!(close(rx, moved(|i| i.1, |b| b.0) / dt, 1e-9), "rule 2/5: rx {rx}");
        prop_assert!(close(tx, moved(|i| i.2, |b| b.1) / dt, 1e-9), "rule 2/5: tx {tx}");
        if let Some(u) = n.utilization_pct {
            let want = ((rx + tx) * 8.0 / link as f64 * 100.0).min(100.0);
            prop_assert!(close(u as f64, want, 1e-5), "{u} vs {want}");
        }
        // An interface not seen before, with any counters at all, changes nothing; next to none
        // counted (no interface was up before) it is no reading.
        let mut more = ifs.clone();
        more.push((200, u64::MAX, u64::MAX / 3));
        let m = net_delta(Some(&prev), now, &more, link);
        let want = if counted > 0 { (n.rx_bps, n.tx_bps) } else { (None, None) };
        prop_assert_eq!((m.rx_bps, m.tx_bps), want, "rule 5: a new interface");
    }

    /// Rules 1, 3 and 6 for the disks of each backend.
    #[test]
    fn disk_rates_and_active_time_stay_in_range(
        // Not constrained: the counters come from drivers, so any value at all, the ends of the
        // range included (the subtraction and sums saturate).
        prev in prop::collection::btree_map(0..5u32, (counter64(), counter64(), any::<i64>(), any::<i64>()), 0..5),
        moves in prop::collection::btree_map(0..6u32, (next_reading(), next_reading(), -50_000_000..50_000_000i64, -50_000_000..50_000_000i64), 0..6),
        adv in gap_ms(),
        same_disks in any::<bool>(),
    ) {
        let step = |c: u64, n: &Next| match n {
            Next::Missing => c,
            Next::Add(d) | Next::Wrap32(d) => c.saturating_add(*d),
            Next::Any(v) => *v,
        };
        // Windows: `disk_deltas` and `group_disks`.
        let c = |(read, written, idle, query): (u64, u64, i64, i64)| DiskCounters { read, written, idle, query };
        let p: Vec<(u32, DiskCounters)> = prev.iter().map(|(id, v)| (*id, c(*v))).collect();
        let now: Vec<(u32, DiskCounters)> = moves
            .iter()
            .map(|(id, (r, w, di, dq))| {
                let b = prev.get(id).copied().unwrap_or((0, 0, 1 << 40, 1 << 40));
                (*id, c((step(b.0, r), step(b.1, w), b.2.saturating_add(*di), b.3.saturating_add(*dq))))
            })
            .collect();
        let each = disk_deltas(&p, &now);
        for d in &each {
            prop_assert!(prev.contains_key(&d.0) && moves.contains_key(&d.0), "rule 6: only disks read both times");
            let (b, n) = (c(prev[&d.0]), now.iter().find(|n| n.0 == d.0).expect("read now").1);
            prop_assert!(n.idle >= b.idle, "rule 3: an idle counter that went back measures nothing, not 100 %");
            prop_assert!((0.0..=100.0).contains(&d.2), "rule 11: {}", d.2);
            prop_assert!(d.3.is_finite() && d.3 >= 0.0 && d.4.is_finite() && d.4 >= 0.0, "rule 1");
        }
        if let Some((active, read, write)) = group_disks(&each) {
            let (lo, hi) = each.iter().fold((f32::MAX, f32::MIN), |(lo, hi), d| (lo.min(d.2), hi.max(d.2)));
            prop_assert!(active >= lo - 1e-3 && active <= hi + 1e-3, "rule 11: {active} outside {lo}..{hi}");
            prop_assert!(close(read, each.iter().map(|d| d.3).sum(), 1e-12) && close(write, each.iter().map(|d| d.4).sum(), 1e-12), "rule 6");
        } else {
            prop_assert!(each.is_empty());
        }
        // Linux: `disk_delta` over the summed counters and `disk_drives` per disk.
        use super::procfs::{disk_delta, disk_drives, DiskStat, DiskTotals};
        let stat = |id: &u32, (r, w, io): (u64, u64, u64)| DiskStat { name: format!("sd{id}"), sectors_read: r >> 10, sectors_written: w >> 10, io_ms: io >> 30 };
        let lp: Vec<DiskStat> = prev.iter().map(|(id, v)| stat(id, (v.0, v.1, v.2 as u64))).collect();
        let lc: Vec<DiskStat> = if same_disks {
            // The same disks, each moved on (or reset); busy time grows by up to about 3 s.
            lp.iter()
                .zip(moves.values().cycle())
                .map(|(d, (r, w, di, _))| DiskStat { sectors_read: step(d.sectors_read, r) >> 10, sectors_written: step(d.sectors_written, w) >> 10, io_ms: d.io_ms + (di.unsigned_abs() >> 14), ..d.clone() })
                .collect()
        } else {
            now.iter().map(|(id, n)| stat(id, (n.read, n.written, n.idle as u64))).collect()
        };
        let dt = Duration::from_millis(adv);
        let total = disk_delta(Some(&DiskTotals::of(&lp)), &DiskTotals::of(&lc), dt);
        // Rule 3: another set of disks, no disks or no time: nothing to measure, no reading (not 0).
        let comparable = DiskTotals::of(&lp).disks == DiskTotals::of(&lc).disks && adv > 0 && !lc.is_empty();
        prop_assert_eq!((total.active_pct.is_some(), total.read_bps.is_some(), total.write_bps.is_some()), (comparable, comparable, comparable), "rule 3");
        prop_assert!(total.active_pct.is_none_or(|a| (0.0..=100.0).contains(&a)));
        prop_assert!([total.read_bps, total.write_bps].into_iter().flatten().all(|v| v.is_finite() && v >= 0.0), "rule 1");
        let drives = disk_drives(&lp, &lc, dt);
        prop_assert_eq!(drives.len(), lc.len());
        for d in &drives {
            prop_assert!(d.active_pct.is_none_or(|a| (0.0..=100.0).contains(&a)));
            prop_assert!([d.read_bps, d.write_bps].into_iter().flatten().all(|v| v.is_finite() && v >= 0.0), "rule 1");
            let read_before = lp.iter().any(|p| p.name == d.id) && adv > 0;
            prop_assert_eq!((d.active_pct.is_some(), d.read_bps.is_some(), d.write_bps.is_some()), (read_before, read_before, read_before), "rule 6: a new disk has no reading, never 0");
        }
        // Rule 11 between the two Linux views: over the same disks the total's active time lies
        // between its disks' and is their average where none of them is cut off at 100 %.
        if same_disks && adv > 0 && !drives.is_empty() {
            let each: Vec<f32> = drives.iter().filter_map(|d| d.active_pct).collect();
            let Some(total_active) = total.active_pct.filter(|_| each.len() == drives.len()) else {
                return Err(TestCaseError::fail("the same disks over time have a reading"));
            };
            let (lo, hi) = each.iter().fold((f32::MAX, f32::MIN), |(lo, hi), a| (lo.min(*a), hi.max(*a)));
            prop_assert!(total_active >= lo - 1e-3 && total_active <= hi + 1e-3, "rule 11: {total_active} outside {lo}..{hi}");
            if hi < 100.0 {
                let mean = each.iter().map(|a| *a as f64).sum::<f64>() / each.len() as f64;
                prop_assert!(close(total_active as f64, mean, 1e-4), "rule 11: {total_active} vs the disks' average {mean}");
            }
        }
        // macOS: `disk_rates` and `disk_drives` keyed by registry id.
        use super::mac_parse::{disk_drives as mac_drives, disk_rates, DiskCounters as MacCounters};
        let mc = |(r, w, busy): (u64, u64, u64)| MacCounters { read_bytes: r, write_bytes: w, busy_ns: busy };
        let mp: std::collections::HashMap<u64, MacCounters> = prev.iter().map(|(id, v)| (*id as u64, mc((v.0, v.1, v.2 as u64)))).collect();
        // Busy time moves on by up to about 3 s (more than a short interval holds, which each
        // disk must cut off at 100 % on its own), or goes back.
        let mn: std::collections::HashMap<u64, MacCounters> = now
            .iter()
            .zip(moves.values())
            .map(|((id, n), (_, _, di, _))| {
                let busy = mp.get(&(*id as u64)).map_or(0, |p| p.busy_ns);
                (*id as u64, mc((n.read, n.written, if *di >= 0 { busy.saturating_add(*di as u64 * 64) } else { busy / 2 })))
            })
            .collect();
        let rates = disk_rates(&mp, &mn, dt);
        let mut measured: Vec<(f32, f64, f64)> = Vec::new();
        for d in mac_drives(&mp, &mn, dt) {
            let read_before = mp.contains_key(&d.id.parse::<u64>().expect("a registry id")) && adv > 0;
            match (d.active_pct, d.read_bps, d.write_bps) {
                (Some(a), Some(r), Some(w)) => {
                    prop_assert!(read_before, "rule 6: a new disk has no reading");
                    prop_assert!((0.0..=100.0).contains(&a) && r.is_finite() && r >= 0.0 && w.is_finite() && w >= 0.0);
                    measured.push((a, r, w));
                }
                (None, None, None) => prop_assert!(!read_before, "rule 3: a disk read both times has a reading"),
                other => return Err(TestCaseError::fail(format!("all of a disk's figures or none: {other:?}"))),
            }
        }
        // Rule 3: no disk read both times, or no time: no reading, never 0.
        let Some((active, read, write)) = rates else {
            prop_assert!(measured.is_empty(), "rule 3: disks were measured, yet no grouped reading");
            return Ok(());
        };
        prop_assert!(!measured.is_empty(), "rule 3: a grouped reading without a disk measured");
        prop_assert!((0.0..=100.0).contains(&active) && read.is_finite() && read >= 0.0 && write.is_finite() && write >= 0.0);
        // Rules 6 and 11 between the two macOS views: the grouped active time is the average of
        // the disks measured, each cut off at 100 % on its own, and the rates are their sum.
        let mean = measured.iter().map(|d| d.0 as f64).sum::<f64>() / measured.len() as f64;
        prop_assert!(close(active as f64, mean, 1e-4), "rule 11: {active} vs the disks' average {mean}");
        // (Unless the bytes of one interval pass u64::MAX, where the sum saturates.)
        let secs = dt.as_secs_f64().max(1e-3);
        for (got, each) in [(read, measured.iter().map(|d| d.1).sum::<f64>()), (write, measured.iter().map(|d| d.2).sum())] {
            if each * secs < u64::MAX as f64 {
                prop_assert!(close(got, each, 1e-9), "rule 6: {got} vs the disks' sum {each}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// CPU percentages (rules 7-10)

/// Consistent tick deltas of one processor: kernel time includes idle.
fn consistent_delta() -> impl Strategy<Value = Ticks> {
    (0..1u64 << 40, 0..1u64 << 40, 0..1u64 << 40).prop_map(|(idle, busy_kernel, user)| Ticks { idle, kernel: idle + busy_kernel, user })
}

fn add(a: Ticks, b: Ticks) -> Ticks {
    Ticks { idle: a.idle.wrapping_add(b.idle), kernel: a.kernel.wrapping_add(b.kernel), user: a.user.wrapping_add(b.user) }
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rules 7 and 8 for any two readings at all.
    #[test]
    fn cpu_shares_stay_within_0_and_100(a in any::<(u64, u64, u64)>(), b in any::<(u64, u64, u64)>()) {
        let t = |(idle, kernel, user)| Ticks { idle, kernel, user };
        let (prev, cur) = (t(a), t(b));
        let went_back = cur.idle < prev.idle || cur.kernel < prev.kernel || cur.user < prev.user;
        match tick_delta_pct(prev, cur) {
            Some((busy, kernel)) => {
                prop_assert!(!went_back, "rule 8: a counter went back, yet ({busy}, {kernel})");
                prop_assert!((0.0..=100.0).contains(&busy) && (0.0..=100.0).contains(&kernel), "rule 7: ({busy}, {kernel})");
                prop_assert!(kernel <= busy, "rule 7: kernel {kernel} above busy {busy}");
            }
            None => prop_assert!(went_back || (cur.kernel == prev.kernel && cur.user == prev.user), "None only for no time or a counter that went back"),
        }
    }

    /// Rule 9: consistent counters give the exact shares, wherever the readings themselves are.
    /// (100 ns tick counters in 64 bits do not wrap in practice; one that did went back: rule 8.)
    #[test]
    fn consistent_counters_give_the_exact_shares(start in any::<(u64, u64, u64)>(), d in consistent_delta()) {
        let start = Ticks { idle: start.0 >> 2, kernel: start.1 >> 2, user: start.2 >> 2 };
        let got = tick_delta_pct(start, add(start, d));
        let total = (d.kernel + d.user) as f64;
        if total == 0.0 {
            prop_assert_eq!(got, None);
            return Ok(());
        }
        let (busy, kernel) = got.expect("a share");
        prop_assert!(close(busy as f64, (total - d.idle as f64) / total * 100.0, 1e-5), "{busy}");
        prop_assert!(close(kernel as f64, (d.kernel - d.idle) as f64 / total * 100.0, 1e-5), "{kernel}");
    }

    /// Rule 10: all processors together (their ticks added up, as macOS and `GetSystemTimes`
    /// count them) lie between the least and the most busy processor.
    #[test]
    fn the_whole_cpu_lies_between_its_cores(cores in prop::collection::vec(consistent_delta(), 1..16)) {
        let shares: Vec<(f32, f32)> = cores.iter().filter_map(|d| tick_delta_pct(Ticks::default(), *d)).collect();
        let all = tick_delta_pct(Ticks::default(), super::mac_parse::sum_ticks(cores.iter().copied()));
        let Some((busy, kernel)) = all else {
            prop_assert!(shares.is_empty());
            return Ok(());
        };
        let range = |f: fn(&(f32, f32)) -> f32| shares.iter().map(f).fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
        let ((blo, bhi), (klo, khi)) = (range(|s| s.0), range(|s| s.1));
        prop_assert!(busy >= blo - 1e-3 && busy <= bhi + 1e-3, "busy {busy} outside {blo}..{bhi}");
        prop_assert!(kernel >= klo - 1e-3 && kernel <= khi + 1e-3, "kernel {kernel} outside {klo}..{khi}");
    }

    /// Rule 3 for macOS's 32-bit mach tick counters: a wrap is followed, not taken as a reset.
    #[test]
    fn mach_ticks_are_followed_across_a_32_bit_wrap(prev in any::<[u32; 4]>(), d in any::<[u16; 4]>()) {
        use super::mac_parse::{load_delta, CPU_STATE_IDLE, CPU_STATE_NICE, CPU_STATE_SYSTEM, CPU_STATE_USER};
        let cur: [u32; 4] = std::array::from_fn(|i| prev[i].wrapping_add(d[i] as u32));
        let t = load_delta(prev, cur);
        let (u, s, i, n) = (d[CPU_STATE_USER] as u64, d[CPU_STATE_SYSTEM] as u64, d[CPU_STATE_IDLE] as u64, d[CPU_STATE_NICE] as u64);
        prop_assert_eq!(t, Ticks { idle: i, kernel: s + i, user: u + n });
    }
}

// ---------------------------------------------------------------------------------------------
// CPU package power (rules 12-15)

/// What happens to one package between two calls.
#[derive(Clone, Debug)]
enum Energy {
    /// A normal reading: seconds later and watts drawn meanwhile.
    Steady(f64, f64),
    /// Read again before the counter moved on.
    Same,
    /// The counter's clock stood still, or went back (the meter restarted).
    Clock(f64),
    /// The counter went back to `fraction` of its value (a reset; a wrap with a known range).
    Back(f64, f64),
    /// A broken reading.
    Broken(f64, f64),
    /// Not read this time.
    Gone,
}

fn energy() -> impl Strategy<Value = Energy> {
    prop_oneof![
        8 => (prop_oneof![0.001..2.0f64, 2.0..60.0f64, 60.0..90.0f64], 0.0..1200.0f64).prop_map(|(dt, w)| Energy::Steady(dt, w)),
        1 => Just(Energy::Same),
        1 => prop_oneof![Just(0.0f64), -100.0..0.0f64].prop_map(Energy::Clock),
        2 => (0.5..5.0f64, 0.0..1.0f64).prop_map(|(dt, f)| Energy::Back(dt, f)),
        1 => (prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(-1.0f64)], prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(1.0f64)]).prop_map(|(j, s)| Energy::Broken(j, s)),
        1 => Just(Energy::Gone),
    ]
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rules 12-15 for [`EnergyMeter`].
    #[test]
    fn package_watts_are_plausible_or_absent(
        // Constrained: each package once per reading. `windows_readings` and `powercap_zones`
        // both keep the first instance of a package number and drop the rest.
        packages in prop::collection::btree_map(0..4u32, (0.0..1e6f64, 0.0..1e5f64, prop::option::of(1e3..1e6f64)), 1..4),
        calls in prop::collection::vec(prop::collection::vec(energy(), 4), 1..20),
    ) {
        let mut m = EnergyMeter::default();
        let mut state: Vec<(u32, f64, f64, Option<f64>)> = packages.iter().map(|(p, (j, s, r))| (*p, r.map_or(*j, |r| j % r), *s, *r)).collect();
        // The meter's earlier reading of each package, as the type promises to keep it.
        let mut kept: Vec<EnergyReading> = Vec::new();
        for (call, events) in calls.iter().enumerate() {
            let mut now = Vec::new();
            for ((package, joules, secs, range), e) in state.iter_mut().zip(events) {
                let (mut j, mut s) = (*joules, *secs);
                match e {
                    Energy::Steady(dt, w) => {
                        s += dt;
                        j += w * dt;
                        if let Some(r) = range {
                            j %= *r;
                        }
                    }
                    Energy::Same => {}
                    Energy::Clock(dt) => {
                        s += dt;
                        j += 1.0;
                    }
                    Energy::Back(dt, f) => {
                        s += dt;
                        j *= f;
                    }
                    Energy::Broken(bj, bs) => {
                        j = *bj;
                        s = *bs;
                    }
                    Energy::Gone => continue,
                }
                let r = EnergyReading { package: *package, joules: j, secs: s, range: *range };
                now.push(r);
                if j.is_finite() && s.is_finite() {
                    (*joules, *secs) = (j, s);
                }
            }
            let got = m.update(&now);
            // What each package's reading gives, by the rules.
            let mut expect = Vec::new();
            let mut complete = !now.is_empty();
            for r in &now {
                let prev = kept.iter().find(|p| p.package == r.package).copied();
                let Some(p) = prev else {
                    complete = false;
                    continue;
                };
                let dt = r.secs - p.secs;
                if dt == 0.0 && r.joules == p.joules {
                    complete = false;
                    continue;
                }
                let mut de = r.joules - p.joules;
                if de < 0.0 {
                    de += r.range.filter(|x| p.joules <= *x).unwrap_or(f64::NAN);
                }
                let w = de / dt;
                if dt > 0.0 && dt <= 60.0 && w.is_finite() && (0.0..=1000.0).contains(&w) {
                    expect.push((r.package, w));
                } else {
                    complete = false;
                }
            }
            if kept.iter().any(|p| !now.iter().any(|r| r.package == p.package)) {
                complete = false;
            }
            match &got {
                Some((sum, each)) => {
                    prop_assert!(complete, "call {call}: a value where a rule says none: {got:?}");
                    prop_assert!(call > 0, "rule 14: the first reading");
                    prop_assert!(sum.is_finite() && *sum >= 0.0, "rule 12: {sum}");
                    prop_assert_eq!(each.len(), now.len(), "rule 15: every package read");
                    for (w, (p, want)) in each.iter().zip(&expect) {
                        prop_assert_eq!(w.0, *p);
                        prop_assert!(w.1.is_finite() && (0.0..=1000.0).contains(&w.1), "rule 12: {}", w.1);
                        prop_assert!(close(w.1 as f64, *want, 1e-5), "rule 13: {} vs {want}", w.1);
                    }
                    prop_assert!(each.windows(2).all(|w| w[0].0 < w[1].0), "by package number");
                    prop_assert!(close(*sum as f64, each.iter().map(|w| w.1 as f64).sum(), 1e-5), "rule 15: {sum}");
                }
                None => prop_assert!(!complete, "call {call}: no value though every rule holds: {now:?} after {kept:?}"),
            }
            // The meter keeps the older reading of a counter that has not moved on.
            kept = now.iter().map(|r| match kept.iter().find(|p| p.package == r.package) {
                Some(p) if r.secs == p.secs && r.joules == p.joules => *p,
                _ => *r,
            }).collect();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// History, stamps and gaps (rules 16-23)

/// A float that may be anything a reading could carry, NaN and infinities included.
fn any_value() -> impl Strategy<Value = f32> {
    prop_oneof![8 => -1e6..1e6f32, 1 => Just(f32::NAN), 1 => Just(f32::INFINITY), 1 => Just(f32::NEG_INFINITY)]
}

/// A sampling interval: `None` while paused. Constrained: the sampler's interval is whole
/// milliseconds and above 0 (0 ms means paused, `None`).
fn interval() -> impl Strategy<Value = Option<Duration>> {
    prop_oneof![1 => Just(None), 6 => prop_oneof![Just(1000u64), Just(500), Just(250), 1..10_000u64].prop_map(|ms| Some(Duration::from_millis(ms)))]
}

/// One sample for the history: time since the one before (constrained: the sampler's clock is
/// monotonic, so never back, never NaN), interval, cores, a fault rate, and maybe a resize.
#[derive(Clone, Debug)]
struct Push {
    after_ms: u64,
    interval: Option<Duration>,
    cores: usize,
    faults: Option<f32>,
    resize: Option<usize>,
}

fn push() -> impl Strategy<Value = Push> {
    (gap_ms(), interval(), 0..4usize, prop::option::of(0.0..1e5f32), prop::option::weighted(0.05, 0..12usize))
        .prop_map(|(after_ms, interval, cores, faults, resize)| Push { after_ms, interval, cores, faults, resize })
}

/// Rule 19, written out.
fn want_gap(dt: f64, before: Option<Duration>, now: Option<Duration>) -> bool {
    match (before, now) {
        (None, None) => true,
        _ => dt > 2.0 * before.max(now).map_or(0.0, |d| d.as_secs_f64()) + 0.25,
    }
}

/// The values a series of capacity `cap` keeps of `pushed`: the newest `max(cap, 2)`.
fn newest(pushed: &[f32], cap: usize) -> Vec<u32> {
    pushed[pushed.len().saturating_sub(cap.max(2))..].iter().map(|v| v.to_bits()).collect()
}

fn bits(s: &Series) -> Vec<u32> {
    s.values.iter().map(|v| v.to_bits()).collect()
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rule 16 for [`Series`], capacities 0 and 1 included.
    #[test]
    fn a_series_keeps_its_newest_values(cap in 0..10usize, values in prop::collection::vec(any_value(), 0..40), shrink in 0..12usize) {
        let mut s = Series::new(cap);
        for v in &values {
            s.push(*v);
        }
        prop_assert_eq!(s.capacity, cap.max(2));
        prop_assert_eq!(s.pushed, values.len() as u64);
        prop_assert_eq!(bits(&s), newest(&values, cap));
        s.resize(shrink);
        prop_assert_eq!(bits(&s), newest(&values, cap.min(shrink.max(2))), "only the oldest dropped");
        prop_assert!(s.max() >= 0.0 && !s.max().is_nan());
    }

    /// Rule 19 for [`is_gap`], and that it only grows with the time between samples.
    #[test]
    fn a_gap_is_more_than_twice_the_slower_interval(dt in prop_oneof![0.0..30.0f64, 0.0..1e7f64], before in interval(), now in interval(), more in 0.0..100.0f64) {
        prop_assert_eq!(is_gap(dt, before, now), want_gap(dt, before, now));
        if is_gap(dt, before, now) {
            prop_assert!(is_gap(dt + more, before, now), "a longer pause is a gap too");
        }
        if let Some(iv) = before.max(now) {
            prop_assert!(!is_gap(iv.as_secs_f64(), before, now), "a sample on time is no gap");
        }
    }

    /// Rules 17-21 for [`History`] and its [`Clock`]: long histories, small capacities, resizes,
    /// pauses, sleeps and samples at the same instant.
    #[test]
    fn the_history_keeps_its_series_and_stamps_in_step(cap in 0..24usize, pushes in prop::collection::vec(push(), 1..80), probe in prop::collection::vec(-5.0..120.0f32, 4)) {
        let mut h = History::new(cap);
        prop_assert_eq!(h.capacity(), cap.max(2));
        // Every sample pushed: (time, the cpu value that marks it, gap by rule 19).
        let mut all: Vec<(f64, f32, bool)> = Vec::new();
        let mut faults: Vec<f32> = Vec::new();
        let (mut ms, mut last_iv, mut step) = (0u64, None, 0.0f32);
        for (i, p) in pushes.iter().enumerate() {
            ms += p.after_ms;
            let t = ms as f64 / 1000.0;
            let mut snap = Snapshot::default();
            snap.cpu.total_pct = Some(i as f32);
            snap.cpu.per_core_pct = vec![Some(i as f32); p.cores];
            snap.memory.hard_faults = p.faults;
            // The same samples without a network or disk rate and without a current clock (rules
            // 20 and 38-39, #243).
            snap.network.rx_bps = p.faults.map(f64::from);
            snap.disk.active_pct = p.faults;
            snap.cpu.current_mhz = p.faults.map(|f| f as u32 + 1);
            // Every third sample without a kernel share (rule 20, #243).
            snap.cpu.kernel_pct = (!i.is_multiple_of(3)).then_some(i as f32);
            let gap = all.last().is_some_and(|b| want_gap(t - b.0, last_iv, p.interval));
            h.push_at(&snap, t, p.interval);
            all.push((t, i as f32, gap));
            faults.push(p.faults.unwrap_or(f32::NAN));
            last_iv = p.interval;
            if let Some(iv) = p.interval {
                step = iv.as_secs_f32();
            }
            if let Some(c) = p.resize {
                h.resize(c);
                prop_assert_eq!(h.capacity(), c.max(2));
            }
            let n = h.times.len();
            // Rule 17: every series in step with the stamps.
            prop_assert!(n <= h.capacity(), "{n} stamps, capacity {}", h.capacity());
            for s in [&h.cpu, &h.kernel, &h.memory, &h.disk, &h.disk_read, &h.disk_write, &h.net_rx, &h.net_tx, &h.gpu, &h.thermal, &h.clock, &h.clock_max, &h.memory_bytes, &h.cpu_power, &h.hard_faults] {
                prop_assert_eq!(s.values.len(), n, "a series out of step with the stamps");
            }
            for s in h.per_core.iter().chain(&h.per_core_kernel) {
                prop_assert!(s.values.len() <= n, "a series that started later is shorter, never longer");
            }
            // The newest values belong to the newest stamps, and the stamps are the real times.
            let kept = &all[all.len() - n..];
            for (k, (stamp, cpu)) in h.times.iter().zip(&h.cpu.values).enumerate() {
                prop_assert_eq!(stamp.t, kept[k].0);
                prop_assert_eq!(*cpu, kept[k].1, "rule 17: value {} sits at the stamp of sample {}", cpu, kept[k].1);
                // Rule 19: the first sample ever has no gap before it; one that lost its
                // predecessor to the capacity keeps the gap it had.
                prop_assert_eq!(stamp.gap, kept[k].2, "rule 19 at t = {}", stamp.t);
            }
            for (k, v) in h.hard_faults.values.iter().enumerate() {
                prop_assert_eq!(v.to_bits(), faults[faults.len() - n + k].to_bits(), "rule 20: no rate is NaN, not 0");
            }
            for (k, ((rx, disk), clock)) in h.net_rx.values.iter().zip(&h.disk.values).zip(&h.clock.values).enumerate() {
                let want = faults[faults.len() - n + k];
                prop_assert_eq!((rx.to_bits(), disk.to_bits()), (want.to_bits(), want.to_bits()), "rule 20: no network or disk rate is NaN, not 0");
                prop_assert_eq!(clock.is_nan(), want.is_nan(), "rules 20 and 38: no current clock is NaN, not 0");
                prop_assert!(h.net_tx.values[k].is_nan() && h.disk_read.values[k].is_nan(), "never set: no reading");
            }
            for (k, v) in h.kernel.values.iter().enumerate() {
                let i = kept[k].1 as usize;
                prop_assert_eq!(v.to_bits(), (if !i.is_multiple_of(3) { i as f32 } else { f32::NAN }).to_bits(), "rule 20: no CPU share is NaN, not 0");
            }
            // Rule 18.
            prop_assert!(h.times.iter().zip(h.times.iter().skip(1)).all(|(a, b)| a.t <= b.t));
            prop_assert_eq!(h.step, step);
        }
        // Rule 21: the clock.
        let Some(c) = h.sample_clock() else {
            prop_assert_eq!(h.step, 0.0, "a clock once any sample had an interval");
            return Ok(());
        };
        let newest_t = h.times.back().expect("a sample").t;
        let ages: Vec<(f32, bool)> = c.ages().collect();
        prop_assert_eq!(ages.len(), h.times.len());
        prop_assert_eq!(ages[0].0, 0.0, "the newest sample has age 0");
        for (k, (age, gap)) in ages.iter().enumerate() {
            let s = h.times[h.times.len() - 1 - k];
            prop_assert!(age.is_finite() && *age >= 0.0);
            prop_assert_eq!(*gap, s.gap);
            prop_assert!(close(*age as f64, (newest_t - s.t) / c.step() as f64, 1e-6), "rule 19/21: a pause keeps its real length");
            prop_assert_eq!(c.secs(k), newest_t - s.t);
        }
        prop_assert!(ages.windows(2).all(|w| w[0].0 <= w[1].0), "ages grow towards the older samples");
        prop_assert_eq!(c.secs(h.times.len() + 3), c.secs(h.times.len() - 1), "beyond the oldest: the oldest");
        // The sample found nearest to a time is the nearest one, for a whole and a short series.
        for n in [h.times.len(), h.times.len().div_ceil(2)] {
            for u in &probe {
                let oldest = (newest_t - h.times[h.times.len() - n].t) / c.step() as f64;
                let dist = |k: usize| ((newest_t - h.times[h.times.len() - 1 - k].t) / c.step() as f64 - *u as f64).abs();
                match c.nearest(*u, n) {
                    Some(k) => {
                        prop_assert!(k < n);
                        let best = (0..n).map(dist).fold(f64::MAX, f64::min);
                        prop_assert!(dist(k) <= best + 1e-3 * (1.0 + u.abs() as f64), "u {u}: sample {k} at {} while one is at {best}", dist(k));
                    }
                    None => prop_assert!(*u as f64 >= oldest + 0.5 - 1e-3 * (1.0 + oldest), "u {u}: none though the oldest is at {oldest}"),
                }
                let span = c.span(n, u.abs());
                prop_assert!(span >= 0.0 && span <= c.secs(n - 1));
            }
        }
    }

    /// Rule 22 for [`SampleStamps`]: frames take some samples of the history, at capacities that
    /// change now and then.
    #[test]
    fn stamps_beside_the_history_follow_its_times_and_gaps(pushes in prop::collection::vec((push(), prop::bool::weighted(0.7), prop_oneof![8 => Just(64usize), 1 => 0..6usize]), 1..60)) {
        let mut h = History::new(256);
        let mut s = SampleStamps::default();
        prop_assert!(s.clock().is_none());
        let mut ms = 0u64;
        // Taken samples: (seq, time); every sample: its interval.
        let mut taken: Vec<(u64, f64)> = Vec::new();
        let mut ivs: Vec<Option<Duration>> = Vec::new();
        for (i, (p, take, cap)) in pushes.iter().enumerate() {
            // Constrained: here two samples are never at the same instant. The sampler stamps
            // each one with `sample_time::now()` (sub-microsecond) before a collect that takes
            // milliseconds. `SampleStamps::take` finds the samples between two taken ones by their
            // time, so a skipped sample at exactly the time of the one taken before would have its
            // gap overlooked; harmless (a zero-length gap) and unreachable.
            ms += p.after_ms.max(1);
            let seq = i as u64 + 1;
            h.push_at(&Snapshot::default(), ms as f64 / 1000.0, p.interval);
            ivs.push(p.interval);
            if !take {
                continue;
            }
            prop_assert!(s.take(&h, seq, *cap), "a new generation is taken");
            prop_assert!(!s.take(&h, seq, *cap), "and only once");
            let now = *h.times.back().expect("a stamp");
            let got = *s.times.back().expect("a stamp");
            prop_assert_eq!(got.t, now.t, "the history's time");
            prop_assert!(s.times.len() <= (*cap).max(2));
            prop_assert!(s.times.iter().zip(s.times.iter().skip(1)).all(|(a, b)| a.t <= b.t), "rule 18");
            if s.times.len() == 1 {
                prop_assert!(!got.gap, "the first stamp has nothing to break from");
            } else if let Some(&(pseq, pt)) = taken.last() {
                // The history's samples after the one taken before, up to this one (the history
                // is long enough to keep them all, so sample `seq` sits at index `seq - 1`).
                let between: Vec<Stamp> = h.times.range(pseq as usize..seq as usize).copied().collect();
                if between.iter().any(|b| b.gap) {
                    prop_assert!(got.gap, "never bridging a pause in the history");
                }
                if seq == pseq + 1 && now.t > pt {
                    prop_assert_eq!(got.gap, now.gap, "one after the other: the history's gap");
                }
                let steady = ivs[pseq as usize - 1..seq as usize].windows(2).all(|w| w[0] == w[1]);
                if let (true, Some(iv), false) = (steady, p.interval, between.iter().any(|b| b.gap)) {
                    // A microsecond's margin: the stamps keep the interval as f32 seconds.
                    if now.t > pt && now.t - pt <= 2.0 * iv.as_secs_f64() + 0.25 - 1e-6 {
                        prop_assert!(!got.gap, "a frame too late at a steady interval keeps the trace");
                    }
                }
            }
            // The ring keeps the newest of what was taken.
            taken.push((seq, now.t));
            let ts: Vec<f64> = s.times.iter().map(|x| x.t).collect();
            let want: Vec<f64> = taken[taken.len() - ts.len()..].iter().map(|x| x.1).collect();
            prop_assert_eq!(ts, want, "only the oldest dropped");
        }
    }

    /// Rule 23 at the seam: two samples whose readings of the sample clock lie one interval plus
    /// a sleep apart (the time on the clock since boot anything) are a gap of that length, in the
    /// history and in the stamps beside it, though they were taken one after the other.
    #[test]
    fn a_sleep_between_two_samples_is_a_gap_of_its_length(
        boot_s in 0..10_000_000u64,
        iv_ms in prop_oneof![Just(1000u64), Just(500), 50..10_000u64],
        sleep_s in prop_oneof![Just(8 * 3600u64), 30..172_800u64],
    ) {
        let iv = Duration::from_millis(iv_ms);
        let epoch = Duration::from_secs(boot_s);
        let before = epoch + iv;
        let after = before + iv + Duration::from_secs(sleep_s);
        prop_assume!(sleep_s as f64 > iv.as_secs_f64() + 0.25, "a sleep longer than a late sample may be");
        let (mut h, mut s) = (History::new(64), SampleStamps::default());
        for (seq, at) in [(1, before), (2, after)] {
            h.push_at(&Snapshot::default(), super::sample_secs(epoch, at), Some(iv));
            prop_assert!(s.take(&h, seq, 64));
        }
        prop_assert!(h.times[1].gap, "the first sample after the sleep comes after a gap");
        prop_assert!(s.times[1].gap, "the UI's rings do not bridge it either");
        let real = (after - before).as_secs_f64();
        let c = h.sample_clock().expect("a clock");
        prop_assert!(close(c.secs(1), real, 1e-9), "the sleep keeps its real length: {} s for {} s", c.secs(1), real);
    }
}

/// Rule 23, the case of #250: a laptop sampling every second sleeps for eight hours.
#[test]
fn eight_hours_of_sleep_are_a_gap_not_a_sample_on_time() {
    let iv = Some(Duration::from_secs(1));
    let epoch = Duration::from_secs(5_000);
    let (mut h, mut s) = (History::new(16), SampleStamps::default());
    let times = [epoch + Duration::from_secs(10), epoch + Duration::from_secs(11), epoch + Duration::from_secs(11 + 8 * 3600 + 1), epoch + Duration::from_secs(11 + 8 * 3600 + 2)];
    for (seq, at) in (1..).zip(times) {
        h.push_at(&Snapshot::default(), super::sample_secs(epoch, at), iv);
        assert!(s.take(&h, seq, 16));
    }
    let gaps = |t: &VecDeque<Stamp>| t.iter().map(|x| x.gap).collect::<Vec<_>>();
    assert_eq!(gaps(&h.times), [false, false, true, false]);
    assert_eq!(gaps(&s.times), [false, false, true, false], "no line drawn across the sleep");
    let c = h.sample_clock().expect("a clock");
    assert_eq!(c.secs(2) - c.secs(1), 8.0 * 3600.0 + 1.0, "the time axis holds the eight hours");
}

proptest! {
    // Few cases, also when `PROPTEST_CASES` asks for more: each fills a history of up to 15,360
    // samples (`history_capacity(240)`).
    #![proptest_config(ProptestConfig { cases: 6, ..config(6) })]

    /// Rules 16-18 at the longest history Settings allow: full, it drops one sample per sample
    /// and keeps its series and stamps in step.
    #[test]
    fn a_long_history_stays_in_step(multiplier in prop_oneof![Just(240u32), 1..240u32], extra in 1..300usize) {
        let cap = super::history_capacity(multiplier);
        let mut h = History::new(cap);
        let mut snap = Snapshot::default();
        let n = cap + extra;
        for i in 0..n {
            snap.cpu.total_pct = Some(i as f32);
            h.push_at(&snap, i as f64 * 0.5, Some(Duration::from_millis(500)));
        }
        prop_assert_eq!((h.times.len(), h.cpu.values.len(), h.cpu.pushed), (cap, cap, n as u64));
        prop_assert_eq!(h.cpu.values.front().copied(), Some((n - cap) as f32), "only the oldest dropped");
        prop_assert_eq!(h.times.front().map(|s| s.t), Some((n - cap) as f64 * 0.5));
        prop_assert!(h.times.iter().all(|s| !s.gap));
        let c = h.sample_clock().expect("a clock");
        prop_assert_eq!(c.age(cap - 1), (cap - 1) as f32, "evenly spaced: ages count samples");
    }
}

/// A clock needs a positive interval and a sample; a NaN or negative one gives none.
#[test]
fn a_clock_needs_a_sample_and_a_positive_step() {
    let times: VecDeque<Stamp> = [Stamp { t: 1.0, gap: false }].into();
    for step in [0.0, -1.0, f32::NAN, f32::NEG_INFINITY] {
        assert!(Clock::new(&times, step).is_none(), "{step}");
    }
    assert!(Clock::new(&VecDeque::new(), 1.0).is_none());
    assert!(Clock::new(&times, 0.5).is_some());
}
