//! Property tests of rule 52 (#253), how long a level has lasted ([`super::Stretch`],
//! [`super::Pressure`]). Same settings as [`crate::metrics::props`]: a fixed seed and 256 cases
//! unless `PROPTEST_RNG_SEED` / `PROPTEST_CASES` say otherwise; a failure writes its seed to
//! `proptest-regressions/ui/health/props.txt`.
//!
//! The stretch is checked against an oracle that works the answer out another way: from all the
//! samples at once, looking back from the newest one, instead of step by step.
//!
//! **Inputs left out, and why**: sample times only move forward (a monotonic clock).

use super::*;
use crate::metrics::props::{config, gap_ms};
use proptest::prelude::*;

const CASES: u32 = 256;

/// One sample of a [`Stretch`]: when, whether a gap lies before it, and its key (`None`: no reading).
type Step = (f64, bool, Option<bool>);

fn steps() -> impl Strategy<Value = Vec<Step>> {
    // 1 ms steps up to a day; a gap after about one in eight; no reading one in four.
    proptest::collection::vec((gap_ms(), prop::bool::weighted(0.12), prop::option::weighted(0.75, any::<bool>())), 1..60).prop_map(|v| {
        let mut t = 0.0;
        v.into_iter()
            .map(|(ms, gap, key)| {
                t += ms as f64 / 1000.0;
                (t, gap, key)
            })
            .collect()
    })
}

/// The stretch that `samples` end in, from all of them at once: its key, and the times of its
/// first and its newest sample with a reading. Looks back from the newest reading: the stretch
/// reaches back over samples with the same key, with no more than [`MAX_MISSING`] without a
/// reading in a row, and stops at a gap (before the sample the gap flag is on).
fn oracle(samples: &[Step]) -> Option<(bool, f64, f64)> {
    let last = samples.iter().rposition(|s| s.2.is_some())?;
    // After the newest reading: too many without one, or a gap, ends it.
    let after = &samples[last + 1..];
    if after.len() > MAX_MISSING as usize || after.iter().any(|s| s.1) {
        return None;
    }
    let key = samples[last].2?;
    let (mut first, mut missing, mut i) = (last, 0u32, last);
    loop {
        // A gap flag on a sample (with or without a reading) ends the stretch at it.
        if samples[i].1 || i == 0 {
            break;
        }
        i -= 1;
        match samples[i].2 {
            None => {
                missing += 1;
                if missing > MAX_MISSING {
                    break;
                }
            }
            Some(k) if k == key => {
                missing = 0;
                first = i;
            }
            Some(_) => break,
        }
    }
    Some((key, samples[first].0, samples[last].0))
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rule 52: after every sample the stretch is what the oracle says (so it starts at the first
    /// sample of its key after the last gap or break, ends at a gap or at more than MAX_MISSING
    /// samples without a reading, and a few missing ones change nothing), is never longer than
    /// the time since its first sample, and never gets shorter while it continues.
    #[test]
    fn a_stretch_is_timed_by_its_samples(samples in steps()) {
        let mut s = Stretch::<bool>::default();
        let mut prev: Option<(bool, Duration)> = None;
        for n in 1..=samples.len() {
            let (t, gap, key) = samples[n - 1];
            let got = s.step(Stamp { t, gap }, key);
            let want = oracle(&samples[..n]);
            prop_assert_eq!(got.map(|(k, _)| k), want.map(|(k, ..)| k), "sample {}: the stretch", n);
            if let (Some((_, d)), Some((_, first, newest))) = (got, want) {
                prop_assert!((d.as_secs_f64() - (newest - first)).abs() < 1e-6, "sample {}: {:?} for {} to {}", n, d, first, newest);
                prop_assert!(first + d.as_secs_f64() <= t + 1e-6, "never longer than the time since its first sample");
                if let Some((k, before)) = prev {
                    // A sample without a reading leaves a stretch as it is; one with a reading
                    // either extends it (same key, no gap) or starts another at itself.
                    if k == got.unwrap().0 && !gap {
                        prop_assert!(d >= before, "sample {}: {:?} then {:?} while it continued", n, before, d);
                    }
                }
            }
            prev = got;
        }
    }
}

/// One sample of a history: how long after the one before, at which interval, with what CPU use.
fn history_steps() -> impl Strategy<Value = Vec<(u64, Option<Duration>, Option<f32>)>> {
    let interval = prop_oneof![
        4 => Just(Some(Duration::from_secs(1))),
        2 => Just(Some(Duration::from_secs(5))),
        1 => Just(Some(Duration::from_millis(500))),
        1 => Just(None),
    ];
    let cpu = prop::option::weighted(0.8, prop_oneof![3 => Just(99.0f32), 1 => Just(85.0), 1 => Just(10.0)]);
    proptest::collection::vec((gap_ms(), interval, cpu), 1..60)
}

fn history_of(steps: &[(u64, Option<Duration>, Option<f32>)], upto: usize) -> History {
    let mut h = History::new(1024);
    let mut t = 0.0;
    for &(ms, iv, cpu) in &steps[..upto] {
        t += ms as f64 / 1000.0;
        let mut s = Snapshot { seq: 5, ..Default::default() };
        s.cpu.total_pct = cpu;
        h.push_at(&s, t, iv);
    }
    h
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rule 52 through the history: how long CPU has been at its level is never more than the
    /// time since the first sample, is zero right after a gap whatever the interval (sleep, pause,
    /// a changed interval that is no gap is not one), and does not depend on how often the page
    /// is drawn: reading after every sample, after some, or only at the end gives the same.
    #[test]
    fn the_time_at_a_level_follows_the_samples_not_the_frames(steps in history_steps(), every in 1usize..5) {
        let mut each = Pressure::default();
        let mut sometimes = Pressure::default();
        let mut wall = 0.0;
        for n in 1..=steps.len() {
            wall += steps[n - 1].0 as f64 / 1000.0;
            let hist = history_of(&steps, n);
            let now = each.update(&hist);
            // Drawing again without a new sample changes nothing.
            prop_assert_eq!(each.update(&hist), now);
            if n % every == 0 || n == steps.len() {
                prop_assert_eq!(sometimes.update(&hist), now, "after sample {}", n);
            }
            prop_assert!(now.at_level[0].as_secs_f64() <= wall + 1e-6, "{:?} after {} s", now.at_level, wall);
            prop_assert!(now.cpu.as_secs_f64() <= wall + 1e-6);
            if hist.times.back().is_some_and(|s| s.gap) {
                prop_assert_eq!(now.at_level, [Duration::ZERO; 4], "a stretch does not reach over a gap");
            }
        }
    }
}
