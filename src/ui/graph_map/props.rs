//! Property tests of the graph mapping: rules 24-32 of the list in [`super`] (the list goes on
//! from the time and rate core's, [`crate::metrics::props`]). Same settings as there: a fixed
//! seed and 256 cases unless `PROPTEST_RNG_SEED` / `PROPTEST_CASES` say otherwise; a failure
//! writes its seed to `proptest-regressions/ui/graph_map/props.txt`.
//!
//! The checks compare with what the rule says, worked out another way where that is possible:
//! a sample's age straight from its stamp, the runs from the NaN and gap marks, the nearest
//! sample by trying every one, the axis top by looking at every value. The formula of the mapping
//! itself is not written out a second time.
//!
//! **Inputs left out, and why**: as in the core's tests, sample times only move forward (a
//! monotonic clock) and intervals are at least 1 ms. Rects are at least 4 px each way: a graph is
//! never laid out smaller.

use super::*;
use crate::metrics::props::{config, gap_ms};
use crate::metrics::{History, Snapshot};
use proptest::prelude::*;
use std::time::Duration;

const CASES: u32 = 256;

/// One sample: how long after the one before, at which interval, with which value.
#[derive(Clone, Debug)]
struct Sample {
    after_ms: u64,
    interval: Option<Duration>,
    value: f32,
}

fn value() -> impl Strategy<Value = f32> {
    prop_oneof![10 => 0.0..100.0f32, 2 => -50.0..300.0f32, 2 => Just(f32::NAN), 1 => Just(0.0f32), 1 => Just(f32::INFINITY)]
}

fn interval() -> impl Strategy<Value = Option<Duration>> {
    prop_oneof![1 => Just(None), 8 => prop_oneof![Just(1000u64), Just(500), Just(250), Just(2000), 1..5_000u64].prop_map(|ms| Some(Duration::from_millis(ms)))]
}

fn sample() -> impl Strategy<Value = Sample> {
    // Mostly on time; now and then a pause, a sleep or two samples close together.
    let after = prop_oneof![6 => Just(None), 3 => gap_ms().prop_map(Some)];
    (after, interval(), value()).prop_map(|(after, interval, value)| Sample { after_ms: after.unwrap_or_else(|| interval.map_or(1000, |d| d.as_millis() as u64)), interval, value })
}

/// A history of `samples` with their values in `cpu`, at most `cap` kept.
fn history(samples: &[Sample], cap: usize) -> History {
    let mut h = History::new(cap);
    let mut ms = 0u64;
    for s in samples {
        ms += s.after_ms;
        let mut snap = Snapshot::default();
        snap.cpu.total_pct = Some(s.value);
        h.push_at(&snap, ms as f64 / 1000.0, s.interval);
    }
    h
}

/// A graph's frame: where, how large, how fast, how it moves and how it is scaled.
#[derive(Clone, Copy, Debug)]
struct View {
    rect: Rect,
    p: f32,
    regions: u32,
    phase: f32,
    glide: bool,
    smooth: bool,
    scale: YScale,
}

fn view() -> impl Strategy<Value = View> {
    let rect = (-300.0..300.0f32, -300.0..300.0f32, 4.0..900.0f32, 4.0..300.0f32).prop_map(|(x, y, w, h)| Rect::from_min_size(pos2(x, y), egui::vec2(w, h)));
    let p = prop_oneof![2 => Just(MIN_PX_PER_UPDATE), 6 => 0.02..40.0f32];
    let scale = prop_oneof![6 => Just((0.0, 100.0)), 2 => (-100.0..100.0f32, 0.0..400.0f32).prop_map(|(lo, span)| (lo, lo + span)), 1 => Just((5.0, 5.0)), 1 => Just((10.0, 0.0))];
    (rect, p, 1..5u32, prop_oneof![Just(0.0f32), 0.0..1.0f32], any::<bool>(), any::<bool>(), scale)
        .prop_map(|(rect, p, regions, phase, glide, smooth, scale)| View { rect, p, regions, phase, glide, smooth, scale: YScale::new(scale) })
}

use eframe::egui;

impl View {
    fn axis(&self) -> TimeAxis {
        TimeAxis::new(self.rect.right(), self.rect.width(), self.p, self.regions)
    }
    fn at<'a>(&self, clock: Option<Clock<'a>>, n: usize) -> Placement<'a> {
        Placement { clock, axis: self.axis(), offset: glide_offset(self.phase, self.glide, n) }
    }
}

/// Newest first: each sample's age in updates straight from its stamp (one update apart where the
/// stamps do not cover the series), and whether a gap lies before it.
fn ages_from_stamps(h: &History, n: usize) -> Vec<(f64, bool)> {
    let len = h.times.len();
    if h.step > 0.0 && n <= len {
        let newest = h.times[len - 1].t;
        (0..n).map(|k| ((newest - h.times[len - 1 - k].t) / h.step as f64, h.times[len - 1 - k].gap)).collect()
    } else {
        (0..n).map(|k| (k as f64, false)).collect()
    }
}

/// The runs the rules ask for, newest first, as sample numbers (0 = newest): broken at every
/// sample without a reading and after every sample with a gap before it.
fn expected_runs(values: &VecDeque<f32>, ages: &[(f64, bool)]) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<usize>> = vec![vec![]];
    for (k, v) in values.iter().rev().enumerate() {
        if v.is_nan() {
            runs.push(vec![]);
            continue;
        }
        runs.last_mut().expect("a run").push(k);
        if ages[k].1 {
            runs.push(vec![]);
        }
    }
    runs.retain(|r| !r.is_empty());
    runs
}

fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol * (1.0 + a.abs().max(b.abs()))
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rules 24-26 on the raw runs: x by capture time, the newest at the right edge, the window
    /// clipped, runs broken at gaps and NaN.
    #[test]
    fn points_sit_at_their_capture_time(samples in prop::collection::vec(sample(), 1..70), cap in 2..80usize, v in view(), cut in 0..3usize) {
        let h = history(&samples, cap);
        // The history's own series, one that started later (shorter), or a preview longer than
        // the stamps (one update apart).
        let mut series = h.cpu.values.clone();
        match cut {
            1 => { series.drain(..series.len() / 2); }
            2 => series.extend([1.0, 2.0, 3.0]),
            _ => {}
        }
        let n = series.len();
        let clock = h.sample_clock();
        let at = v.at(clock, n);
        let axis = at.axis;
        let x_min = v.rect.left() - v.p;
        let runs = raw_runs_of(&series, &at, x_min, |x| x);
        let ages = ages_from_stamps(&h, n);
        let want = expected_runs(&series, &ages);
        // Every point, newest first, against its sample.
        let got: Vec<Pos2> = runs.iter().flatten().copied().collect();
        let want_flat: Vec<usize> = want.iter().flatten().copied().collect();
        prop_assert!(got.len() <= want_flat.len());
        for (pt, k) in got.iter().zip(&want_flat) {
            let age = ages[*k].0 as f32;
            prop_assert_eq!(pt.y.to_bits(), series[n - 1 - k].to_bits(), "rule 26: sample {} drawn with its own value", k);
            // Rule 24: x from the age (by time), never from the index where the clock covers.
            let x = axis.x_of(age + at.offset);
            prop_assert!(close(pt.x, x, 1e-4), "rule 24: sample {} (age {}) at {} instead of {}", k, age, pt.x, x);
        }
        // Rule 24: later samples never left of earlier ones.
        prop_assert!(got.windows(2).all(|w| w[0].x >= w[1].x), "x grows with capture time");
        // Rule 25: the newest at the right edge (moved by the glide only); clipped at the left.
        if let (Some(first), Some(0)) = (got.first(), want_flat.first()) {
            // At the edge itself without the glide: x_of(0) is the right edge.
            prop_assert_eq!(axis.x_of(0.0), v.rect.right());
            prop_assert!(close(first.x, axis.x_of(at.offset), 1e-5), "the newest at {} (edge {})", first.x, v.rect.right());
        }
        let beyond = got.iter().filter(|p| p.x < x_min).count();
        prop_assert!(beyond <= 1 && got.iter().take(got.len().saturating_sub(1)).all(|p| p.x >= x_min), "only the last point lies beyond the window");
        for k in &want_flat[got.len()..] {
            let x = axis.x_of(ages[*k].0 as f32 + at.offset);
            prop_assert!(x < x_min + 1e-4 * (1.0 + x_min.abs()), "sample {} at {} left out, though inside the window ({})", k, x, x_min);
        }
        // Rule 26: the runs are the stretches between gaps and NaN (the last one cut by the window).
        let mut left = got.len();
        for (r, w) in runs.iter().zip(&want) {
            prop_assert_eq!(r.len(), w.len().min(left), "runs broken where the rules break them");
            left -= r.len();
        }
        // Uncompressed time: x is proportional to the time back from the newest sample.
        if v.regions == 1 && clock.is_some_and(|c| c.covers(n)) {
            for (pt, k) in got.iter().zip(&want_flat) {
                let secs = h.times[h.times.len() - 1].t - h.times[h.times.len() - 1 - k].t;
                let want_x = v.rect.right() - (secs as f32 / h.step + at.offset) * v.p;
                prop_assert!(close(pt.x, want_x, 1e-4), "rule 24: proportional to time");
            }
        }
    }

    /// Rule 25, the glide, worked out without `glide_offset`: gliding, the newest sample enters one
    /// update beyond the right edge at phase 0 and reaches the edge as the phase reaches 1; still,
    /// the trace moves left by the phase. Either way a later phase never moves a point right.
    #[test]
    fn the_glide_scrolls_the_newest_in_from_the_right(samples in prop::collection::vec(sample(), 1..40), v in view(), a in 0.0..=1.0f32, b in 0.0..=1.0f32) {
        let h = history(&samples, 64);
        let series = &h.cpu.values;
        let n = series.len();
        let (lo, hi) = (a.min(b), a.max(b));
        let place = |phase: f32| -> Vec<f32> {
            let w = View { phase, ..v };
            raw_runs_of(series, &w.at(h.sample_clock(), n), f32::NEG_INFINITY, |x| x).into_iter().flatten().map(|p| p.x).collect()
        };
        let (early, late) = (place(lo), place(hi));
        prop_assert_eq!(early.len(), late.len());
        for (e, l) in early.iter().zip(&late) {
            prop_assert!(*l <= *e + 1e-3 * (1.0 + e.abs()), "rule 25: phase {} put a point at {}, phase {} at {}", hi, l, lo, e);
        }
        // The newest sample, where it has a reading: within the live part the axis is p px per update.
        if let (Some(&x), false) = (late.first(), series[n - 1].is_nan()) {
            let r = v.rect.right();
            let want = if v.glide && n >= 2 { r + v.p * (1.0 - hi) } else { r - v.p * hi };
            if v.p * hi <= v.rect.width() / v.regions as f32 {
                prop_assert!(close(x, want, 1e-4), "rule 25: the newest at {} instead of {} (glide {}, phase {})", x, want, v.glide, hi);
            }
        }
    }

    /// Rule 24, metamorphic: a sample's x depends on its own time, not on how many samples lie
    /// between it and the newest. Leaving samples out of the history moves none of the others.
    #[test]
    fn leaving_samples_out_moves_no_other(samples in prop::collection::vec(sample(), 2..60), keep in prop::collection::vec(any::<bool>(), 60), v in view()) {
        // Same interval throughout, so both histories have the same step.
        let samples: Vec<Sample> = samples.into_iter().map(|s| Sample { interval: Some(Duration::from_secs(1)), after_ms: s.after_ms.max(1), ..s }).collect();
        let mut ms = 0u64;
        let times: Vec<u64> = samples.iter().map(|s| { ms += s.after_ms; ms }).collect();
        let (mut all, mut some) = (History::new(64), History::new(64));
        for (i, (s, t)) in samples.iter().zip(&times).enumerate() {
            let mut snap = Snapshot::default();
            snap.cpu.total_pct = Some(i as f32);
            all.push_at(&snap, *t as f64 / 1000.0, s.interval);
            if keep[i] || i + 1 == samples.len() {
                some.push_at(&snap, *t as f64 / 1000.0, s.interval);
            }
        }
        let place = |h: &History| -> Vec<(u32, f32)> {
            let at = Placement { clock: h.sample_clock(), axis: v.axis(), offset: 0.0 };
            raw_runs_of(&h.cpu.values, &at, f32::NEG_INFINITY, |x| x).into_iter().flatten().map(|p| (p.y as u32, p.x)).collect()
        };
        let a = place(&all);
        for (i, x) in place(&some) {
            let other = a.iter().find(|(j, _)| *j == i).map(|(_, x)| *x);
            prop_assert_eq!(other, Some(x), "sample {} moved", i);
        }
    }

    /// Rules 26-28 and the current value of rule 31 on the drawn trace.
    #[test]
    fn every_run_leaves_a_mark_inside_the_rect(samples in prop::collection::vec(sample(), 1..70), cap in 2..80usize, v in view()) {
        let h = history(&samples, cap);
        let series = &h.cpu.values;
        let n = series.len();
        let at = v.at(h.sample_clock(), n);
        let mut t = Trace::default();
        trace(&mut t, series, &at, v.rect, v.scale, v.smooth);
        let r = v.rect;
        let raw: Vec<Vec<Pos2>> = raw_runs_of(series, &at, r.left() - v.p, |x| v.scale.y(x, r));
        let leftmost = raw.iter().flatten().map(|p| p.x).fold(f32::INFINITY, f32::min);
        prop_assert!(t.runs.len() <= raw.len(), "rule 26: no more runs than the gaps make");
        for (pts, run) in t.iter() {
            prop_assert!(!pts.is_empty());
            for p in pts {
                // Rule 28.
                prop_assert!(p.x.is_finite() && p.y.is_finite(), "a point {:?}", p);
                // (bottom - height is the top up to the rounding of f32)
                let eps = 1e-5 * (1.0 + r.top().abs().max(r.bottom().abs()));
                prop_assert!(p.y >= r.top() - eps && p.y <= r.bottom() + eps, "rule 28: y {} outside {:?}", p.y, r);
                prop_assert!(p.x <= r.right() + if run.dot { 0.5 } else { 1e-3 }, "rule 28: x {} right of {}", p.x, r.right());
                prop_assert!(p.x >= leftmost - 1e-3, "rule 28: x {} left of the clipped sample {}", p.x, leftmost);
                if run.dot {
                    prop_assert!(p.x >= r.left() - 0.5, "rule 28: a dot at {} left of the rect {}", p.x, r.left());
                }
            }
            // Rule 27: a line has two points at least, a dot one.
            prop_assert!(if run.dot { pts.len() == 1 } else { pts.len() >= 2 }, "rule 27: a run of {} points (dot: {})", pts.len(), run.dot);
            prop_assert!(pts.windows(2).all(|w| w[0].x <= w[1].x + 1e-3), "oldest first");
        }
        // Rule 27: every run with a sample inside the rect is drawn.
        for run in &raw {
            if run.iter().any(|p| p.x >= r.left() && p.x <= r.right()) {
                let (lo, hi) = run.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| (lo.min(p.x), hi.max(p.x)));
                let shown = t.iter().any(|(pts, _)| pts.iter().any(|p| p.x >= lo - 0.5 && p.x <= hi.max(r.right()) + 0.5));
                prop_assert!(shown, "rule 27: the run at {}..{} left no mark", lo, hi);
            }
        }
        // Rule 31: the current run ends on the newest value, held to the right edge.
        let now = current(series);
        let cur: Vec<_> = t.iter().filter(|(_, run)| run.current).collect();
        prop_assert!(cur.len() <= 1);
        prop_assert_eq!(now.is_some() && !cur.is_empty(), cur.len() == 1);
        if let (Some(v_now), Some((pts, run))) = (now, cur.first()) {
            prop_assert_eq!(t.runs.first().map(|r| r.start), Some(run.start), "the newest run comes first");
            let end = pts[pts.len() - 1];
            if at.offset >= 0.0 && !run.dot {
                prop_assert!(end.x >= r.right() - 0.5 && end.x <= r.right(), "held to the right edge (within half a pixel): {}", end.x);
                // (the smoothing clamps to the rect, which bottom - height misses by an f32 rounding)
                prop_assert!((end.y - v.scale.y(v_now, r)).abs() <= 1e-5 * (1.0 + end.y.abs()), "rule 31: the line ends at {}, the current value at {}", end.y, v.scale.y(v_now, r));
            }
        }
        if series.back().is_some_and(|x| x.is_nan()) {
            prop_assert!(now.is_none() && cur.is_empty(), "rule 26/31: no reading now: nothing current, not 0");
        }
    }

    /// Rule 29: moving the rect moves the points, scaling it (and the px per update with its
    /// width) scales them, unsmoothed; smoothed, a move is still a move.
    #[test]
    fn resizing_the_rect_maps_the_points_affinely(samples in prop::collection::vec(sample(), 1..50), v in view(), sx in 0.5..4.0f32, sy in 0.5..4.0f32, dx in -200.0..200.0f32, dy in -200.0..200.0f32) {
        let h = history(&samples, 64);
        let series = &h.cpu.values;
        let draw = |v: &View| {
            let mut t = Trace::default();
            trace(&mut t, series, &v.at(h.sample_clock(), series.len()), v.rect, v.scale, v.smooth);
            t.iter().map(|(p, r)| (p.to_vec(), r.dot, r.current)).collect::<Vec<_>>()
        };
        let a = draw(&v);
        let moved = |sx: f32, sy: f32, smooth: bool| {
            let r = v.rect;
            View { rect: Rect::from_min_size(r.min + egui::vec2(dx, dy), egui::vec2(r.width() * sx, r.height() * sy)), p: v.p * sx, smooth, ..v }
        };
        let map = |q: Pos2, w: &View, sx: f32, sy: f32| pos2(w.rect.left() + (q.x - v.rect.left()) * sx, w.rect.top() + (q.y - v.rect.top()) * sy);
        for (w, sx, sy) in [(moved(sx, sy, false), sx, sy), (moved(1.0, 1.0, v.smooth), 1.0, 1.0)] {
            let a = if w.smooth == v.smooth { a.clone() } else { draw(&View { smooth: w.smooth, ..v }) };
            let b = draw(&w);
            // The edge rules work in whole pixels (a dot may touch the edge by half a pixel, the
            // newest is held to the edge when it is more than half a pixel short of it, points
            // closer than 0.05 px merge), so near those the two sizes may differ in a point.
            prop_assume!(a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x.0.len() == y.0.len() && x.1 == y.1));
            let tol = 2e-3 * (1.0 + sx.max(sy)) * (1.0 + v.rect.width().max(v.rect.height()) / 100.0);
            for ((pa, _, _), (pb, _, _)) in a.iter().zip(&b) {
                for (q, r) in pa.iter().zip(pb) {
                    let m = map(*q, &w, sx, sy);
                    // A point where the line is cut at the right edge is interpolated over the last
                    // segment, which the glide can make a fraction of a pixel long: its height then
                    // carries the rounding of that division, so only its x is compared.
                    let cut = r.x == w.rect.right() && q.x == v.rect.right();
                    prop_assert!((m.x - r.x).abs() <= tol * (1.0 + m.x.abs() / 100.0) && (cut || (m.y - r.y).abs() <= tol * (1.0 + m.y.abs() / 100.0)), "rule 29: {:?} maps to {:?}, drawn at {:?}", q, m, r);
                }
            }
        }
    }

    /// Rule 31: the sample read out under the pointer is the one whose point is nearest on screen
    /// (tried against every sample), none more than half an update beyond the oldest.
    #[test]
    fn the_pointer_reads_the_nearest_sample(samples in prop::collection::vec(sample(), 1..70), v in view(), f in 0.0..=1.0f32) {
        let h = history(&samples, 128);
        let n = h.cpu.values.len();
        let clock = h.sample_clock();
        let at = v.at(clock, n);
        let ages = ages_from_stamps(&h, n);
        let x_of = |k: usize| at.axis.x_of(ages[k].0 as f32 + at.offset);
        let px = v.rect.left() + f * v.rect.width();
        match hover(&at, n, px) {
            Some(hv) => {
                prop_assert!(hv.age < n);
                let best = (0..n).map(|k| (x_of(k) - px).abs()).fold(f32::INFINITY, f32::min);
                let got = (x_of(hv.age) - px).abs();
                prop_assert!(got <= best + 1e-3 * (1.0 + best), "rule 31: sample {} is {} px from the pointer, another {} px", hv.age, got, best);
                prop_assert_eq!(hv.x, x_of(hv.age).min(v.rect.right()));
            }
            None => {
                let u = at.axis.age_at(v.rect.right() - px) - at.offset;
                prop_assert!(u as f64 >= ages[n - 1].0 - 1e-3 + 0.5 - 1e-3 * (1.0 + u.abs() as f64), "rule 31: nothing read at {} though the oldest is at {}", u, ages[n - 1].0);
            }
        }
    }

    /// Rule 30: the top of an auto-scaled axis is never below a value drawn, and a new value no
    /// larger than the peak leaves it where it was. (Values are finite or NaN: no reader gives an
    /// infinite rate or size.)
    #[test]
    fn the_axis_top_holds_every_value(values in prop::collection::vec(prop_oneof![8 => -1e6..1e6f32, 1 => Just(f32::NAN)], 0..60), floor_exp in 0..4i32, extra in prop_oneof![3 => 0.0..1.0f32, 1 => Just(f32::NAN)], min_span in 0.0..1000.0f32) {
        let mut vals: VecDeque<f32> = values.into();
        let floor = 10f32.powi(floor_exp + 1);
        let finite: Vec<f32> = vals.iter().copied().filter(|v| !v.is_nan()).collect();
        let top = round_top(peak(&vals, floor), floor);
        let (lo, hi) = auto_range(&vals, min_span);
        prop_assert!(top >= floor && hi - lo >= min_span.max(1.0) * (1.0 - 1e-6));
        for v in &finite {
            prop_assert!(peak(&vals, floor) >= *v && top >= *v, "rule 30: top {} below {}", top, v);
            prop_assert!(*v <= hi && *v >= lo, "rule 30: range {:?} misses {}", (lo, hi), v);
        }
        // A value between the least and the largest so far (or no reading) changes nothing.
        let (min, max) = finite.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
        let small = if extra.is_nan() || finite.is_empty() { f32::NAN } else { min + extra * (max - min) };
        let before = (peak(&vals, floor), top, (lo, hi));
        vals.push_back(small);
        let after = (peak(&vals, floor), round_top(peak(&vals, floor), floor), auto_range(&vals, min_span));
        prop_assert_eq!(before, after, "rule 30: appending {} moved the axis", small);
    }
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rule 31 for a rate: the text printed for the newest network sample is the text of the
    /// sample the graph draws (and the hover readout prints).
    #[test]
    fn a_rate_prints_as_its_graph_draws_it(bps in prop_oneof![2 => 0.0..2048.0f64, 2 => 0.0..1e10f64, 3 => half_step()]) {
        let mut h = History::new(8);
        let mut snap = Snapshot::default();
        snap.network.rx_bps = Some(bps);
        // As the sampler publishes it.
        snap.round_rates_as_stored();
        h.push(&snap);
        let drawn = current(&h.net_rx.values).expect("a reading");
        prop_assert_eq!(snap.network.rx().text(crate::process::format_rate), crate::process::format_rate(drawn as f64));
    }
}

/// A rate on the edge between two printed figures: half a step of the last digit shown ("12 B/s",
/// "1.5 KB/s", "3.2 MB/s"), where rounding decides.
fn half_step() -> impl Strategy<Value = f64> {
    (0..4i32, 0..10_000u32, -1e-6..1e-6f64).prop_map(|(unit, k, nudge)| {
        let step = if unit == 0 { 1.0 } else { 0.1 * 1024f64.powi(unit) };
        ((k as f64 + 0.5) * step) * (1.0 + nudge)
    })
}

/// A collector with fixed readings and a sample clock with fixed times, for the whole chain
/// (rule 32): each sample's CPU ticks and received bytes go through the collectors' own share and
/// rate maths ([`tick_delta_pct`], [`net_delta`]), as a system collector's would.
struct FixedSource {
    /// Readings of the sample clock: the sampler's start, then one per sample.
    clock: VecDeque<Duration>,
    /// Per sample: the tick counters and the received-bytes counter.
    readings: VecDeque<(Ticks, u64)>,
    /// When each reading is taken on the rates' clock: the same offsets as the sample clock.
    at: VecDeque<Duration>,
    start: Option<Duration>,
    t0: std::time::Instant,
    prev: Option<(Ticks, NetMark<u32>)>,
    seq: u64,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Source for FixedSource {
    fn now(&mut self) -> Duration {
        let t = self.clock.pop_front().unwrap_or(Duration::from_secs(1_000_000));
        self.start.get_or_insert(t);
        t
    }

    fn collect(&mut self) -> (Snapshot, Vec<crate::process::ProcessRow>) {
        let (Some((ticks, rx)), Some(at)) = (self.readings.pop_front(), self.at.pop_front()) else {
            // Readings used up: wait until the test has read the history.
            while !self.done.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            return (Snapshot::default(), Vec::new());
        };
        let now = self.t0 + at;
        let counters = vec![(0u32, rx, 0u64)];
        let mut snap = Snapshot::default();
        self.seq += 1;
        snap.seq = self.seq;
        // As the collectors do: no share without an earlier reading, no reading (rule 8, #243).
        snap.cpu.total_pct = self.prev.as_ref().and_then(|(p, _)| tick_delta_pct(*p, ticks)).map(|(busy, _)| busy);
        snap.network = net_delta(self.prev.as_ref().map(|(_, m)| m), now, &counters, 0);
        self.prev = Some((ticks, (now, counters)));
        (snap, Vec::new())
    }
}

use crate::metrics::common::{net_delta, tick_delta_pct, NetMark, Ticks};
use crate::metrics::{Sampler, Source};
use crate::process::format_rate;

/// Rule 32: fixed readings through the real sampler and history to points and text. Eight
/// samples 125 ms apart with a pause of one second after the fourth; CPU from tick counters,
/// a network rate from a byte counter.
#[test]
fn the_whole_chain_gives_the_expected_points_and_text() {
    // Offsets of the eight samples, in eighths of a second: 0, 1, 2, 3, then 11, 12, 13, 14.
    let offsets: Vec<Duration> = [0u64, 1, 2, 3, 11, 12, 13, 14].iter().map(|e| Duration::from_millis(e * 125)).collect();
    let epoch = Duration::from_secs(5_000);
    // Idle ticks of each 1000; received bytes since the sample before.
    let idle = [0u64, 750, 500, 900, 0, 1000, 250, 600];
    let bytes = [0u64, 128_000, 25_600, 64, 1_000_000, 0, 12_800, 128];
    let (mut tick, mut rx) = (Ticks { idle: 0, kernel: 0, user: 0 }, 0u64);
    let mut readings = VecDeque::new();
    for i in 0..8 {
        // Kernel time counts the idle time (the Windows convention of `Ticks`).
        tick = Ticks { idle: tick.idle + idle[i], kernel: tick.kernel + 1000, user: tick.user };
        rx += bytes[i];
        readings.push_back((tick, rx));
    }
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let source = FixedSource {
        clock: std::iter::once(epoch).chain(offsets.iter().map(|o| epoch + *o)).collect(),
        readings,
        at: offsets.iter().copied().collect(),
        start: None,
        t0: std::time::Instant::now(),
        prev: None,
        seq: 0,
        done: done.clone(),
    };
    let (tx, rx_seq) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let sampler = Sampler::start_with(Some(Duration::from_millis(125)), 64, move || source, move |snap, _| {
        let _ = tx.lock().map(|t| t.send(snap.seq));
    });
    for want in 1..=8u64 {
        assert_eq!(rx_seq.recv_timeout(Duration::from_secs(20)), Ok(want), "sample {want} published");
    }
    let (snap, hist) = {
        let g = sampler.shared.lock().expect("the sampler's lock");
        (g.latest.clone(), g.history.clone())
    };
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(sampler);

    // The history: the stamps are the sample clock's times, a gap after the pause.
    assert_eq!(hist.step, 0.125);
    assert_eq!(hist.times.iter().map(|s| s.t).collect::<Vec<_>>(), offsets.iter().map(|o| o.as_secs_f64()).collect::<Vec<_>>());
    assert_eq!(hist.times.iter().map(|s| s.gap).collect::<Vec<_>>(), [false, false, false, false, true, false, false, false]);
    // The first sample has no share: a gap (NaN), not 0 % (#243).
    let cpu: Vec<f32> = hist.cpu.values.iter().copied().collect();
    assert!(cpu[0].is_nan(), "{cpu:?}");
    assert_eq!(cpu[1..], [25.0, 50.0, 10.0, 100.0, 0.0, 75.0, 40.0]);
    let net: Vec<f32> = hist.net_rx.values.iter().copied().collect();
    // Bytes over 0.125 s, and over the 1 s of the pause. The first sample has no rate: a gap,
    // not 0 (#243, rule 39).
    assert!(net[0].is_nan(), "{net:?}");
    assert_eq!(net[1..], [1_024_000.0, 204_800.0, 512.0, 1_000_000.0, 0.0, 102_400.0, 1024.0]);

    // The points: 400 x 100 px, 10 px per update, uncompressed, still.
    let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 100.0));
    let at = Placement { clock: hist.sample_clock(), axis: TimeAxis::new(400.0, 400.0, 10.0, 1), offset: glide_offset(0.0, false, 8) };
    let mut t = Trace::default();
    let points = |t: &mut Trace, values: &VecDeque<f32>, top: f32| {
        trace(t, values, &at, rect, YScale::new((0.0, top)), false);
        t.iter().map(|(p, r)| (p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>(), r.current)).collect::<Vec<_>>()
    };
    assert_eq!(
        points(&mut t, &hist.cpu.values, 100.0),
        vec![
            (vec![(370.0, 0.0), (380.0, 100.0), (390.0, 25.0), (400.0, 60.0)], true),
            (vec![(270.0, 75.0), (280.0, 50.0), (290.0, 90.0)], false),
        ],
        "CPU: by time, broken at the pause, no point for the first sample"
    );
    let top = round_top(peak(&hist.net_rx.values, 1024.0), 1024.0);
    assert_eq!(top, 1_024_000.0, "the peak is a round top already");
    assert_eq!(
        points(&mut t, &hist.net_rx.values, top),
        vec![
            (vec![(370.0, 100.0 - 100.0 * 1_000_000.0 / 1_024_000.0), (380.0, 100.0), (390.0, 90.0), (400.0, 99.9)], true),
            (vec![(270.0, 0.0), (280.0, 80.0), (290.0, 99.95)], false),
        ],
        "network: by time, broken at the pause, no point for the first sample"
    );

    // The text: what the cards print from the snapshot is the newest drawn sample's text.
    assert_eq!(snap.cpu.total().text(crate::metrics::reading::pct0), "40%");
    assert_eq!(format!("{:.0}%", current(&hist.cpu.values).expect("a reading")), "40%");
    assert_eq!(snap.network.rx().text(format_rate), "1.0 KB/s");
    assert_eq!(format_rate(current(&hist.net_rx.values).expect("a reading") as f64), "1.0 KB/s");
    // The pointer at x = 372 reads the first sample after the pause, 1.375 s in.
    let hv = hover(&at, 8, 372.0).expect("a sample");
    assert_eq!((hv.age, hv.x), (3, 370.0));
    assert_eq!((value_at(&hist.cpu.values, hv.age), value_at(&hist.net_rx.values, hv.age)), (Some(100.0), Some(1_000_000.0)));
    assert_eq!(format_rate(value_at(&hist.net_rx.values, hv.age).unwrap() as f64), "976.6 KB/s");
    // Within the pause there is no sample to read: the nearest on screen is one of its ends.
    assert_eq!(hover(&at, 8, 331.0).map(|h| h.age), Some(3));
    assert_eq!(hover(&at, 8, 329.0).map(|h| h.age), Some(4));
}

// ---------------------------------------------------------------------------------------------
// Rules 60-62: recordings by their wall-clock time, clocks that jump, dense series (#256)
// ---------------------------------------------------------------------------------------------

/// What happens between two stretches of a recording.
#[derive(Clone, Copy, Debug)]
enum Break {
    /// Nothing: the sampling rate may change, the recording goes on.
    None,
    /// Interrupted for this many seconds (TMOP closed, a sleep, recording paused, the clock set
    /// forward): at least 20 s, up to three days.
    Pause(f64),
    /// The clock went back by this many seconds (set back, the end of summer time).
    Back(f64),
}

/// A recording as stretches of rows taken at a steady interval (with a little jitter), each
/// at least six rows long, and what lies between them.
#[derive(Clone, Debug)]
struct Recording {
    stretches: Vec<(f64, usize, Vec<f64>)>,
    breaks: Vec<Break>,
}

fn recording() -> impl Strategy<Value = Recording> {
    let interval = prop_oneof![Just(0.25f64), Just(0.5), Just(1.0), Just(2.0), Just(5.0)];
    let stretch = (interval, 6..40usize).prop_flat_map(|(iv, n)| (Just(iv), Just(n), prop::collection::vec(0.0..0.3f64, n)));
    let brk = prop_oneof![3 => Just(Break::None), 3 => (20.0..259_200.0f64).prop_map(Break::Pause), 1 => prop_oneof![Just(3600.0f64), 1.0..7200.0f64].prop_map(Break::Back)];
    (prop::collection::vec(stretch, 1..5), prop::collection::vec(brk, 4)).prop_map(|(stretches, breaks)| Recording { stretches, breaks })
}

impl Recording {
    /// The recorded times (to the second) and, for each row, what lies before it: `Some(break)`
    /// for the first row of a stretch after the first.
    fn rows(&self) -> (Vec<Option<i64>>, Vec<Option<Break>>) {
        let mut t = 1_797_242_400.0; // 2026-12-14 10:00:00
        let (mut secs, mut before) = (Vec::new(), Vec::new());
        for (i, (iv, n, jitter)) in self.stretches.iter().enumerate() {
            let brk = (i > 0).then(|| self.breaks[i - 1]);
            match brk {
                Some(Break::Pause(s)) => t += s,
                Some(Break::Back(s)) => t -= s,
                _ => {}
            }
            for (k, j) in jitter.iter().enumerate().take(*n) {
                secs.push(Some((t + j * iv).floor() as i64));
                before.push(if k == 0 { brk } else { None });
                t += iv;
            }
        }
        (secs, before)
    }
}

/// Each row's recorded time spread over its second, as rule 61 says, worked out here row by row.
fn spread(secs: &[Option<i64>]) -> Vec<f64> {
    secs.iter()
        .enumerate()
        .map(|(i, s)| {
            let s = s.expect("a time");
            let first = (0..=i).rev().take_while(|k| secs[*k] == Some(s)).count() - 1;
            let count = secs[i - first..].iter().take_while(|x| **x == Some(s)).count();
            s as f64 + first as f64 / count as f64
        })
        .collect()
}

/// A history of a dense series (values, NaN and gaps) for the decimation tests.
fn dense_history(values: &[f32], gaps: &[bool]) -> History {
    let mut h = History::new(values.len().max(2));
    let mut t = 0.0;
    for (v, g) in values.iter().zip(gaps) {
        t += if *g { 30.0 } else { 1.0 };
        let mut snap = Snapshot::default();
        snap.cpu.total_pct = Some(*v);
        h.push_at(&snap, t, Some(Duration::from_secs(1)));
    }
    h
}

proptest! {
    #![proptest_config(config(CASES))]

    /// Rules 60 and 61 on a recording: the axis rises; a row sits after the row before by just
    /// as long as their recorded times (spread over the second) say; there is a gap exactly where
    /// the recording was interrupted or the clock went back, never inside a stretch, also where
    /// the sampling rate changes; after a step back the axis goes on by one typical spacing.
    #[test]
    fn recorded_rows_sit_at_their_time(rec in recording()) {
        let (secs, before) = rec.rows();
        let w = wall_times(&secs);
        let wall = spread(&secs);
        prop_assert_eq!(w.stamps.len(), secs.len());
        prop_assert!(!w.stamps[0].gap);
        for k in 1..secs.len() {
            let (a, b) = (w.stamps[k - 1], w.stamps[k]);
            prop_assert!(b.t > a.t, "the axis rises at row {}: {} then {}", k, a.t, b.t);
            let d = wall[k] - wall[k - 1];
            match before[k] {
                Some(Break::Back(_)) if d <= 0.0 => {
                    prop_assert!(b.gap, "row {}: the clock went back by {}", k, -d);
                    // The longest interval is 5 s; with jitter and the rounding to the second, two
                    // rows lie at most 7 s apart.
                    prop_assert!(b.t - a.t <= 7.0 + 1e-9, "a step back adds one typical spacing, not {}", b.t - a.t);
                }
                Some(Break::Pause(_)) => {
                    prop_assert!(b.gap, "row {}: interrupted for {} s", k, d);
                    prop_assert!((b.t - a.t - d).abs() < 1e-6, "the interruption keeps its length");
                }
                _ => {
                    prop_assert!(!b.gap, "row {}: no gap inside a recording ({} s after the one before)", k, d);
                    prop_assert!((b.t - a.t - d).abs() < 1e-6, "row {}: {} s on the axis for {} s recorded", k, b.t - a.t, d);
                }
            }
        }
    }

    /// Rule 60 for the labels: a label anywhere on the graph, printed as the nearest row's time
    /// plus the distance to it, lies between the recorded times of the rows on either side (where
    /// the clock did not go back between them), and at a row it is that row's time.
    #[test]
    fn time_labels_agree_with_the_rows(rec in recording(), width in 40.0..1600.0f32, f in 0.0..=1.0f32) {
        let (secs, _) = rec.rows();
        let w = wall_times(&secs);
        let wall = spread(&secs);
        let n = secs.len();
        let clock = w.clock().expect("a clock");
        let rect = Rect::from_min_size(pos2(10.0, 0.0), egui::vec2(width, 100.0));
        let at = Placement { clock: Some(clock), axis: TimeAxis::new(rect.right(), width, fit_px(width, n, Some(clock)), 1), offset: 0.0 };
        let x = rect.left() + f * width;
        let (age, off) = time_at(&at, n, x).expect("inside the recording");
        let label = wall[n - 1 - age] + off;
        // The rows on either side of x on the axis.
        let u = (rect.right() - x) as f64 / at.axis.px_per_update() as f64 * clock.step() as f64;
        let t_x = w.stamps[n - 1].t - u;
        let right = w.stamps.iter().position(|s| s.t >= t_x - 1e-6).unwrap_or(n - 1);
        let left = right.saturating_sub(1);
        let forward = wall[right] >= wall[left];
        if forward && right > 0 {
            let tol = 1e-3 * (1.0 + (w.stamps[n - 1].t / width as f64));
            prop_assert!(label >= wall[left] - tol && label <= wall[right] + tol, "label {} between rows {} and {}", label, wall[left], wall[right]);
        }
        // At a row, the label is its time.
        let row_x = at.axis.x_of(clock.age(n - 1 - right));
        if let Some((a2, off2)) = time_at(&at, n, row_x) {
            if a2 == n - 1 - right {
                prop_assert!(off2.abs() < 1e-2 * (1.0 + w.stamps[n - 1].t / width as f64), "at its row the label is that row's time ({} off)", off2);
            }
        }
    }

    /// Rule 62: drawn dense, each run keeps every column's highest and lowest value, at most four
    /// points per column, each a point of the plain trace; the same runs and dots as the plain
    /// trace (a gap stays a gap).
    #[test]
    fn a_dense_trace_keeps_every_peak(
        values in prop::collection::vec(prop_oneof![10 => 0.0..100.0f32, 1 => Just(f32::NAN)], 1..2000),
        gap_at in prop::collection::vec(prop::bool::weighted(0.01), 2000),
        width in 4.0..400.0f32,
    ) {
        let h = dense_history(&values, &gap_at[..values.len()]);
        let rect = Rect::from_min_size(pos2(-50.0, 0.0), egui::vec2(width, 80.0));
        let clock = h.sample_clock();
        let n = h.cpu.values.len();
        let at = Placement { clock, axis: TimeAxis::new(rect.right(), width, fit_px(width, n, clock), 1), offset: 0.0 };
        let scale = YScale::new((0.0, 100.0));
        let (mut plain, mut dense) = (Trace::default(), Trace::default());
        trace(&mut plain, &h.cpu.values, &at, rect, scale, false);
        trace_dense(&mut dense, &h.cpu.values, &at, rect, scale);
        prop_assert_eq!(plain.runs.len(), dense.runs.len(), "the same runs");
        for ((pp, pr), (dp, dr)) in plain.iter().zip(dense.iter()) {
            prop_assert_eq!((pr.dot, pr.current), (dr.dot, dr.current));
            let mut cols: std::collections::BTreeMap<i64, (Vec<f32>, usize)> = Default::default();
            for q in pp {
                cols.entry(q.x.floor() as i64).or_default().0.push(q.y);
            }
            for q in dp {
                prop_assert!(pp.contains(q), "{:?} is a point of the plain trace", q);
                let c = cols.get_mut(&(q.x.floor() as i64)).expect("a column of the plain trace");
                c.1 += 1;
            }
            for (col, (ys, drawn)) in &cols {
                prop_assert!(*drawn >= 1 && *drawn <= 4, "column {}: {} points", col, drawn);
                let in_col = |y: &f32| dp.iter().any(|q| q.x.floor() as i64 == *col && q.y == *y);
                let hi = ys.iter().copied().fold(f32::INFINITY, f32::min);
                let lo = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                prop_assert!(in_col(&hi) && in_col(&lo), "column {}: the peak and the dip are drawn", col);
            }
        }
        let cols = width.ceil() as usize + 2;
        prop_assert!(dense.pts.len() <= 4 * cols * dense.runs.len().max(1), "{} points for {} columns", dense.pts.len(), cols);
    }
}

/// Rule 60 at a named case: the end of summer time (the clock goes back an hour) in the middle of
/// a recording at 1 s. The line breaks there but the axis goes on by one second, the hour is not
/// drawn twice, and the labels on each side print the time the rows were written with.
#[test]
fn the_end_of_summer_time_is_a_gap_not_an_hour_back() {
    let start = 1_797_242_400i64; // 10:00:00
    let mut secs: Vec<Option<i64>> = (0..10).map(|k| Some(start + k)).collect();
    secs.extend((0..10).map(|k| Some(start - 3600 + 10 + k)));
    let w = wall_times(&secs);
    assert!(w.stamps[10].gap && !w.stamps[9].gap && !w.stamps[11].gap);
    assert_eq!(w.stamps[10].t - w.stamps[9].t, 1.0, "one typical step on");
    assert_eq!(w.stamps[19].t, 19.0);
    let clock = w.clock().expect("a clock");
    let at = Placement { clock: Some(clock), axis: TimeAxis::new(190.0, 190.0, 10.0, 1), offset: 0.0 };
    let label = |x: f32| time_at(&at, 20, x).map(|(age, off)| secs[19 - age].unwrap() + off.round() as i64);
    assert_eq!(label(0.0), Some(start), "the first row: 10:00:00");
    assert_eq!(label(90.0), Some(start + 9), "the last row before: 10:00:09");
    assert_eq!(label(100.0), Some(start - 3600 + 10), "the first row after: 09:00:10");
    assert_eq!(label(190.0), Some(start - 3600 + 19));
}

/// Rule 61 at named cases: a recording at 250 ms written to the second spreads each second's rows
/// over it; a sleep of 20 minutes is a gap of 20 minutes; a pause of one sample's worth is not.
#[test]
fn rows_of_one_second_spread_and_a_sleep_is_a_gap() {
    let s = 1_797_242_400i64;
    let mut secs: Vec<Option<i64>> = (0..12).map(|k| Some(s + k / 4)).collect();
    let w = wall_times(&secs);
    assert_eq!(w.step, 0.25);
    assert!(w.stamps.iter().all(|x| !x.gap));
    assert_eq!(w.stamps.iter().map(|x| x.t).collect::<Vec<_>>(), (0..12).map(|k| k as f64 * 0.25).collect::<Vec<_>>());
    secs.extend((0..8).map(|k| Some(s + 3 + 1200 + k / 4)));
    let w = wall_times(&secs);
    assert!(w.stamps[12].gap);
    assert_eq!(w.stamps[12].t - w.stamps[11].t, 1200.25);
    // At 1 s, one row missing (2 s apart) is not a gap; four missing (5 s) is.
    let one: Vec<Option<i64>> = [0, 1, 2, 4, 5, 6, 7, 8, 13, 14, 15, 16].iter().map(|k| Some(s + k)).collect();
    let w = wall_times(&one);
    assert_eq!(w.stamps.iter().map(|x| x.gap).collect::<Vec<_>>(), [false, false, false, false, false, false, false, false, true, false, false, false]);
    // A row whose time does not read: after a gap, one step on.
    let w = wall_times(&[Some(s), Some(s + 1), None, Some(s + 3), Some(s + 4)]);
    assert_eq!(w.stamps.iter().map(|x| (x.t, x.gap)).collect::<Vec<_>>(), [(0.0, false), (1.0, false), (2.0, true), (3.0, true), (4.0, false)]);
}

/// Rule 61 at a named case (#273, found by the nightly run): the rate drops from 4 to 1 per second
/// and the recording ends five rows later. The first rows at 1 s share their second with rows at
/// 250 ms, so the steps before row 9 all read 250 ms; its own time skips a second (2 s after the
/// row before), which is the slower rate and not a gap. A real interruption there still is one.
#[test]
fn a_skipped_second_after_the_rate_drops_is_not_a_gap() {
    let s = 1_797_242_400i64;
    let rows = |offs: &[i64]| offs.iter().map(|k| Some(s + k)).collect::<Vec<Option<i64>>>();
    let w = wall_times(&rows(&[0, 0, 0, 0, 1, 1, 1, 1, 2, 4, 4, 5, 6]));
    assert!(w.stamps.iter().all(|x| !x.gap), "{:?}", w.stamps.iter().map(|x| x.gap).collect::<Vec<_>>());
    assert_eq!(w.stamps[9].t - w.stamps[8].t, 2.0, "the two seconds keep their length");
    // The same rows with half a minute missing before row 9.
    let w = wall_times(&rows(&[0, 0, 0, 0, 1, 1, 1, 1, 2, 34, 34, 35, 36]));
    assert_eq!(w.stamps.iter().position(|x| x.gap), Some(9));
    assert_eq!(w.stamps.iter().filter(|x| x.gap).count(), 1);
}
