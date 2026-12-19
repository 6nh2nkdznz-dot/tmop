//! Property tests of rule 52 (#253), how long a level has lasted ([`super::Stretch`],
//! [`super::Pressure`]). Same settings as [`crate::metrics::props`]: a fixed seed and 256 cases
//! unless `PROPTEST_RNG_SEED` / `PROPTEST_CASES` say otherwise; a failure writes its seed to
//! `proptest-regressions/ui/health/props.txt`.
//!
//! The stretch is checked against an oracle that works the answer out another way: from all the
//! samples at once, looking back from the newest one, instead of step by step.
//!
//! The sample times are generated in whole milliseconds and lean on the edges: the same time
//! again, a step back (a clock that went back), steps around [`MAX_GAP`], and sleeps of hours.
//! The history is sometimes small enough to drop samples before the page reads them.

use super::*;
use crate::metrics::props::{config, gap_ms};
use proptest::prelude::*;

const CASES: u32 = 256;

/// Milliseconds from one sample to the next: forward as the gap rule's generator does, the same
/// time again, a step back, or just under, at and just over [`MAX_GAP`].
fn step_ms() -> impl Strategy<Value = i64> {
    let limit = MAX_GAP.as_millis() as i64;
    prop_oneof![
        8 => gap_ms().prop_map(|ms| ms as i64),
        1 => Just(0i64),
        1 => -5_000..0i64,
        2 => (limit - 2)..=(limit + 2),
    ]
}

/// Sample times in seconds, from steps in milliseconds (whole milliseconds, so the oracle and the
/// stretch subtract the same numbers).
fn times(steps: &[i64]) -> Vec<f64> {
    let mut ms = 0i64;
    steps
        .iter()
        .map(|d| {
            ms += d;
            ms as f64 / 1000.0
        })
        .collect()
}

/// One sample of a [`Stretch`]: when, and its key (`None`: no reading).
type Step = (f64, Option<bool>);

fn steps() -> impl Strategy<Value = Vec<Step>> {
    // No reading one in four.
    proptest::collection::vec((step_ms(), prop::option::weighted(0.75, any::<bool>())), 1..60).prop_map(|v| {
        let t = times(&v.iter().map(|s| s.0).collect::<Vec<_>>());
        t.into_iter().zip(v).map(|(t, (_, key))| (t, key)).collect()
    })
}

/// Whether the samples in `between` keep a stretch whose newest reading was at `newest` going:
/// none of them earlier than it or more than MAX_GAP after it.
fn holds(newest: f64, between: &[Step]) -> bool {
    between.iter().all(|s| s.0 >= newest && s.0 - newest <= MAX_GAP.as_secs_f64())
}

/// The stretch that `samples` end in, from all of them at once: its key, and the indexes of its
/// first and its newest sample with a reading. Looks back from the newest reading: the stretch
/// reaches back to an earlier reading with the same key when every sample after that reading,
/// up to the stretch's first, keeps to its time (none earlier, none more than MAX_GAP later) and
/// no more than [`MAX_MISSING`] in a row have no reading.
fn oracle(samples: &[Step]) -> Option<(bool, usize, usize)> {
    let last = samples.iter().rposition(|s| s.1.is_some())?;
    let key = samples[last].1?;
    // After the newest reading: too many without one, or one out of time, ends it.
    let after = &samples[last + 1..];
    if after.len() > MAX_MISSING as usize || !holds(samples[last].0, after) {
        return None;
    }
    let mut first = last;
    while let Some(k) = samples[..first].iter().rposition(|s| s.1.is_some()) {
        let between = &samples[k + 1..=first];
        if samples[k].1 != Some(key) || between.len() - 1 > MAX_MISSING as usize || !holds(samples[k].0, between) {
            break;
        }
        first = k;
    }
    Some((key, first, last))
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rule 52: after every sample the stretch is what the oracle says (so it starts at the first
    /// sample of its key after the last break, ends at a sample more than MAX_GAP after its newest
    /// reading or earlier than it, at a different key and at more than MAX_MISSING samples without
    /// a reading, and a few missing ones change nothing), is never longer than the time since its
    /// first sample, and never gets shorter while it continues.
    #[test]
    fn a_stretch_is_timed_by_its_samples(samples in steps()) {
        let mut s = Stretch::<bool>::default();
        let mut prev: Option<(usize, Duration)> = None;
        for n in 1..=samples.len() {
            let (t, key) = samples[n - 1];
            let got = s.step(t, key);
            let want = oracle(&samples[..n]);
            prop_assert_eq!(got.map(|(k, _)| k), want.map(|(k, ..)| k), "sample {}: the stretch", n);
            if let (Some((_, d)), Some((_, first, newest))) = (got, want) {
                let (first_t, newest_t) = (samples[first].0, samples[newest].0);
                prop_assert!((d.as_secs_f64() - (newest_t - first_t)).abs() < 1e-6, "sample {}: {:?} for {} to {}", n, d, first_t, newest_t);
                prop_assert!(first_t + d.as_secs_f64() <= t + 1e-6, "never longer than the time since its first sample");
                if let Some((was_first, before)) = prev {
                    if was_first == first {
                        prop_assert!(d >= before, "sample {}: {:?} then {:?} while it continued", n, before, d);
                    }
                }
                prev = Some((first, d));
            } else {
                prev = None;
            }
        }
    }
}

/// One sample of a history: how long after the one before (ms, may be 0 or back), at which
/// interval, with what CPU use.
type HistStep = (i64, Option<Duration>, Option<f32>);

fn history_steps() -> impl Strategy<Value = Vec<HistStep>> {
    let interval = prop_oneof![
        4 => Just(Some(Duration::from_secs(1))),
        2 => Just(Some(Duration::from_secs(5))),
        1 => Just(Some(Duration::from_millis(250))),
        1 => Just(None),
    ];
    let cpu = prop::option::weighted(0.8, prop_oneof![3 => Just(99.0f32), 1 => Just(85.0), 1 => Just(10.0)]);
    proptest::collection::vec((step_ms(), interval, cpu), 1..60)
}

fn history_of(steps: &[HistStep], t: &[f64], upto: usize, cap: usize) -> History {
    let mut h = History::new(cap);
    for (&(_, iv, cpu), &t) in steps[..upto].iter().zip(t) {
        let mut s = Snapshot { seq: 5, ..Default::default() };
        s.cpu.total_pct = cpu;
        h.push_at(&s, t, iv);
    }
    h
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rule 52 through the history: how long CPU has been at its level is never more than the
    /// time since the earliest sample, is zero right after a sample that breaks the stretch (more
    /// than MAX_GAP after the newest reading before it, or earlier than it), and does not depend
    /// on how often the page is drawn while the history keeps every sample: reading after every
    /// sample, after some, or only at the end gives the same. When the history dropped samples
    /// before the page read them, the page's time is never longer than the reader that saw them
    /// all, and never longer than the samples still there span.
    #[test]
    fn the_time_at_a_level_follows_the_samples_not_the_frames(steps in history_steps(), every in 1usize..5, cap in prop_oneof![1 => 2usize..12, 1 => Just(1024usize)]) {
        let t = times(&steps.iter().map(|s| s.0).collect::<Vec<_>>());
        let mut each = Pressure::default();
        let mut sometimes = Pressure::default();
        let mut lost = false;
        let mut read = 0usize;
        for n in 1..=steps.len() {
            let hist = history_of(&steps, &t, n, cap);
            let now = each.update(&hist);
            // Drawing again without a new sample changes nothing.
            prop_assert_eq!(each.update(&hist), now);
            let earliest = t[..n].iter().copied().fold(f64::INFINITY, f64::min);
            prop_assert!(now.at_level[0].as_secs_f64() <= t[n - 1] - earliest + 1e-6, "{:?} at {} s", now.at_level, t[n - 1]);
            prop_assert!(now.cpu.as_secs_f64() <= t[n - 1] - earliest + 1e-6);
            if let Some(r) = steps[..n - 1].iter().rposition(|s| s.2.is_some()) {
                if t[n - 1] < t[r] || t[n - 1] - t[r] > MAX_GAP.as_secs_f64() {
                    prop_assert_eq!(now.cpu, Duration::ZERO, "a stretch does not reach over a break");
                    prop_assert_eq!(now.at_level[0], Duration::ZERO);
                }
            }
            if n % every == 0 || n == steps.len() {
                // Samples pushed since the page last read more than the history holds.
                let lost_now = n - read > hist.times.len();
                lost |= lost_now;
                read = n;
                let page = sometimes.update(&hist);
                if lost {
                    prop_assert!(page.cpu <= now.cpu, "after sample {}: {:?} > {:?}", n, page.cpu, now.cpu);
                }
                if lost_now {
                    let span = hist.times.back().map_or(0.0, |b| b.t) - hist.times.iter().map(|s| s.t).fold(f64::INFINITY, f64::min);
                    for d in page.at_level.iter().chain([&page.cpu, &page.disk]) {
                        prop_assert!(d.as_secs_f64() <= span + 1e-6, "after sample {}: {:?} over {} s seen", n, d, span);
                    }
                }
                if !lost {
                    prop_assert_eq!(page, now, "after sample {}", n);
                }
            }
        }
    }
}
