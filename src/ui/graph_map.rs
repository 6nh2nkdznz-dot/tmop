//! From stored samples to screen points (#242): the one mapping every graph of TMOP goes
//! through. Plain data in (the values of a series, the times they were taken, the rectangle, the
//! value scale), plain data out (runs of points, dots, the sample under the pointer, the top of
//! the axis). Nothing here reads a clock, takes a lock or touches egui's `Ui`, `Painter` or
//! `Context`; the painting functions in [`super::widgets`] call it and hand the points over.
//!
//! The rules it keeps continue the numbered list of [`crate::metrics::props`] (rules 1-23: the time
//! and rate core) and are checked in [`props`] below, with generated inputs:
//!
//! **Graphs: from samples to points**
//! 24. A sample's x is fixed by its capture time: by its age back from the newest sample on the
//!     clock where the clock covers the series (one update apart only without one). Later samples
//!     never sit left of earlier ones, and on uncompressed time x is proportional to the age: equal
//!     times, equal distances, whatever the indices.
//! 25. The newest sample sits at the right edge, moved only by the glide (`offset`, under one
//!     update). A sample older than the window lies left of the left edge and is clipped by the
//!     painter, never squeezed in; of those only the first is kept, so the line enters the frame.
//! 26. A gap in the clock (a pause, a sleep, a stretch a ring was not extended in) and a sample
//!     without a reading (NaN) end a run: no segment joins two runs. NaN is never drawn, and never
//!     as 0.
//! 27. Every run leaves a mark inside the rect: a lone sample, or a run whose points fall within
//!     the 0.05 px the smoothing merges, is a dot; a longer one a line.
//! 28. Every drawn point lies inside the rect vertically: values beyond the scale sit on its top
//!     or bottom edge. Nothing is drawn right of the right edge (lines are cut there, dots may
//!     touch it by half a pixel); left of the left edge lie only the points of rule 25.
//! 29. Moving the rect moves every point with it; resizing it (and the px per update with its
//!     width) scales the points with it, an affine map, as long as the curve is not smoothed.
//! 30. The top of an auto-scaled axis is never below the largest value drawn, and appending a
//!     value no larger than the peak leaves it where it was (the graph does not jump).
//! 31. The value printed as current is the newest sample, the one at the right end of the line,
//!     formatted by the same rule; with no reading there it is a dash, never 0. The sample the
//!     pointer reads out is the one whose point lies nearest to it on screen; none more than half
//!     an update beyond the oldest.
//! 32. The whole chain, with fixed readings: counters through the collector's rate and share
//!     maths, the sampler's publication into the history, and this mapping give exactly the
//!     expected points and text.
//!
//! Animation is left out of these rules on purpose: an auto-scaled top eases towards its target
//! over half a second ([`super::widgets::eased`]), so for that half second the line may touch the
//! top; the target obeys rule 30.

use crate::metrics::Clock;
use eframe::egui::{pos2, Pos2, Rect};
use std::collections::VecDeque;

/// Smallest px per update a graph is drawn at: a long history squeezed into a small sparkline
/// stays complete (the point vector is still only a few thousand entries).
pub const MIN_PX_PER_UPDATE: f32 = 0.02;

/// Points closer than this in x are merged by the smoothing (one would hide the other).
const MERGE_PX: f32 = 0.05;

/// Maps a sample's age (updates, fractional) to x. The newest `width / regions` (the live part)
/// advances `p` px per update. Older time is compressed continuously: the px-per-update rate
/// decays exponentially with distance, so spacing never jumps. The decay is chosen so the whole
/// width holds as much history as `regions` equal regions of 1x, 2x, 4x, 8x... would.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeAxis {
    right: f32,
    p: f32,
    /// Width of the uncompressed live part.
    live: f32,
    /// Decay rate per px beyond the live part (0 = uniform time).
    k: f32,
}

impl TimeAxis {
    pub fn new(right: f32, width: f32, p: f32, regions: u32) -> Self {
        let r = regions.max(1);
        let live = width / r as f32;
        if r == 1 {
            return Self { right, p, live: width, k: 0.0 };
        }
        // Updates held, in units of `live / p`: 1 + (b^(r-1) - 1) / ln b for decay base b over
        // each further `live` px. Solve for b so it equals 2^r - 1 (the stepped layout's total).
        let target = (1u32 << r) as f32 - 1.0;
        let held = |b: f32| 1.0 + (b.powi(r as i32 - 1) - 1.0) / b.ln();
        let (mut lo, mut hi) = (1.0001_f32, 64.0_f32);
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if held(mid) < target { lo = mid } else { hi = mid }
        }
        Self { right, p, live, k: (0.5 * (lo + hi)).ln() / live }
    }

    /// Px per update of the live part.
    pub fn px_per_update(&self) -> f32 {
        self.p
    }

    /// Distance from the right edge of a sample `age` updates old.
    fn dist(&self, age: f32) -> f32 {
        let u = age * self.p;
        if self.k == 0.0 || u <= self.live {
            return u;
        }
        // Beyond the live part: age = live/p + (e^(k*(d - live)) - 1) / (k*p), inverted.
        self.live + (1.0 + self.k * (u - self.live)).ln() / self.k
    }

    pub fn x_of(&self, age: f32) -> f32 {
        self.right - self.dist(age)
    }

    /// Age (updates, fractional) of the sample drawn `d` px from the right edge; inverse of [`Self::x_of`].
    pub fn age_at(&self, d: f32) -> f32 {
        let d = d.max(0.0);
        if self.k == 0.0 || d <= self.live {
            return d / self.p;
        }
        (self.live + ((self.k * (d - self.live)).exp() - 1.0) / self.k) / self.p
    }

    /// Pixels per update at distance `d` from the right edge.
    pub fn px_per_update_at(&self, d: f32) -> f32 {
        if self.k == 0.0 || d <= self.live { self.p } else { self.p * (-self.k * (d - self.live)).exp() }
    }
}

/// How values map to heights: `lo` at the bottom edge, `hi` at the top, clamped to the rect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct YScale {
    pub lo: f32,
    pub hi: f32,
}

impl YScale {
    pub fn new((lo, hi): (f32, f32)) -> Self {
        Self { lo, hi }
    }

    /// The y of `v` in `rect` (rule 28: inside it). An empty or inverted scale counts as one unit.
    pub fn y(&self, v: f32, rect: Rect) -> f32 {
        let span = if self.hi > self.lo { self.hi - self.lo } else { 1.0 };
        rect.bottom() - ((v - self.lo) / span).clamp(0.0, 1.0) * rect.height()
    }
}

/// Where the newest sample sits in updates past the right edge's time (the glide): with `glide`
/// (and two samples to glide between) it starts one update beyond the edge and scrolls in as
/// `phase` goes from 0 to 1; without, the whole trace moves left by `phase`.
pub fn glide_offset(phase: f32, glide: bool, n: usize) -> f32 {
    let shift = phase.clamp(0.0, 1.0);
    if glide && n >= 2 { shift - 1.0 } else { shift }
}

/// Px per update that fits `n` samples across `width`: their time span where `clock` covers
/// them, else `n - 1` updates (one per sample). Evenly spaced, the two are the same.
pub fn fit_px(width: f32, n: usize, clock: Option<Clock<'_>>) -> f32 {
    let n = n.max(2);
    let span = clock.filter(|c| c.covers(n)).map(|c| c.age(n - 1)).filter(|a| *a > 0.0).unwrap_or((n - 1) as f32);
    width / span
}

/// How the samples of one line are placed.
#[derive(Clone, Copy, Debug)]
pub struct Placement<'a> {
    /// When the samples were taken; places a series it covers by time (rule 24).
    pub clock: Option<Clock<'a>>,
    pub axis: TimeAxis,
    /// [`glide_offset`].
    pub offset: f32,
}

impl Placement<'_> {
    /// Newest first: each of `n` samples' age in updates and whether a gap lies between it and the
    /// next older one. One update apart where the clock does not cover the series.
    fn ages(&self, n: usize) -> impl Iterator<Item = (f32, bool)> + '_ {
        let mut timed = self.clock.filter(|c| c.covers(n)).map(|c| c.ages());
        (0..n).map(move |k| timed.as_mut().and_then(|a| a.next()).unwrap_or((k as f32, false)))
    }
}

/// One run of a [`Trace`]: `pts[start..end]` of the trace's points, oldest first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Run {
    pub start: usize,
    pub end: usize,
    /// A lone sample: a dot at the one point.
    pub dot: bool,
    /// The run that ends at the newest sample (its value is the current one, it gets the marker).
    pub current: bool,
}

/// The geometry of one line of a graph, newest run first. Kept between frames to reuse its
/// buffers: [`trace`] clears it.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub pts: Vec<Pos2>,
    pub runs: Vec<Run>,
    /// Newest first, the raw points of the runs; `bounds` ends each run.
    raw: Vec<Pos2>,
    bounds: Vec<usize>,
    /// One run, oldest first, before smoothing; and the smoothing's own buffers.
    run: Vec<Pos2>,
    merged: Vec<Pos2>,
    slopes: Vec<f32>,
}

impl Trace {
    /// Each run and its points, newest run first.
    pub fn iter(&self) -> impl Iterator<Item = (&[Pos2], Run)> + '_ {
        self.runs.iter().map(|r| (&self.pts[r.start..r.end], *r))
    }
}

/// The raw points of the trace of `values` (oldest first), newest first, in runs of samples to
/// connect (rules 24-26): `out.raw`, each run ended at an index in `out.bounds`. A sample `a`
/// updates old sits at `axis.x_of(a + offset)`. Stops at the first point left of `x_min`.
fn raw_runs(out: &mut Trace, values: &VecDeque<f32>, at: &Placement<'_>, x_min: f32, y_of: impl Fn(f32) -> f32) {
    out.raw.clear();
    out.bounds.clear();
    let mut open = false;
    for (v, (age, gap)) in values.iter().rev().zip(at.ages(values.len())) {
        let x = at.axis.x_of(age + at.offset);
        if v.is_nan() {
            if open {
                out.bounds.push(out.raw.len());
                open = false;
            }
        } else {
            out.raw.push(pos2(x, y_of(*v)));
            open = true;
            if gap {
                out.bounds.push(out.raw.len());
                open = false;
            }
        }
        if x < x_min {
            break;
        }
    }
    if open {
        out.bounds.push(out.raw.len());
    }
}

/// The geometry of a line of `values` in `rect`, newest run first (rules 24-28): runs between
/// gaps oldest first, the run ending at the newest sample held to the right edge, smoothed if
/// `smooth`, cut at the right edge; a lone sample as a dot.
pub fn trace(out: &mut Trace, values: &VecDeque<f32>, at: &Placement<'_>, rect: Rect, scale: YScale, smooth: bool) {
    out.pts.clear();
    out.runs.clear();
    if values.is_empty() {
        return;
    }
    raw_runs(out, values, at, rect.left() - at.axis.p, |v| scale.y(v, rect));
    let ends_at_newest = values.back().is_some_and(|v| !v.is_nan());
    let y_clamp = (rect.top(), rect.bottom());
    let mut from = 0;
    for i in 0..out.bounds.len() {
        let to = out.bounds[i];
        out.run.clear();
        out.run.extend(out.raw[from..to].iter().rev());
        from = to;
        let newest = *out.run.last().expect("non-empty");
        let current = i == 0 && ends_at_newest;
        // Only the run that reaches the newest sample is held to the right edge, so the trace
        // always meets the marker.
        if current && newest.x < rect.right() - 0.5 {
            out.run.push(pos2(rect.right(), newest.y));
        }
        let start = out.pts.len();
        if out.run.len() == 1 {
            // A lone sample between gaps has no line to sit on: a dot.
            if newest.x <= rect.right() + 0.5 {
                out.pts.push(newest);
                out.runs.push(Run { start, end: start + 1, dot: true, current });
            }
            continue;
        }
        if smooth {
            smooth_into(&out.run, y_clamp, &mut out.pts, &mut out.merged, &mut out.slopes);
        } else {
            out.pts.extend_from_slice(&out.run);
        }
        cut_at_x(&mut out.pts, start, rect.right());
        out.runs.push(Run { start, end: out.pts.len(), dot: false, current });
    }
}

/// Truncates the polyline `pts[start..]` (ordered by x) at `x_max`, ending exactly on the edge
/// (interpolated).
fn cut_at_x(pts: &mut Vec<Pos2>, start: usize, x_max: f32) {
    if let Some(i) = pts[start..].iter().position(|q| q.x > x_max).map(|i| i + start) {
        if i > start {
            let (a, b) = (pts[i - 1], pts[i]);
            let t = (x_max - a.x) / (b.x - a.x).max(1e-6);
            pts.truncate(i);
            pts.push(a + (b - a) * t);
        } else {
            pts.truncate(start + 1);
        }
    }
}

/// Cubic Hermite smoothing of a polyline ordered by x. The curve passes through every sample.
/// Tangents are Catmull-Rom tangents with the Fritsch-Carlson limit on rising/falling runs, so
/// there is no overshoot there. Peaks keep a soft, rounded tangent, and flat runs (for example
/// idle at 0%) stay flat, so the curve never dips below the floor. `y_clamp` guards the bounds.
pub fn smooth_points(pts: &[Pos2], y_clamp: (f32, f32)) -> Vec<Pos2> {
    let mut out = Vec::new();
    smooth_into(pts, y_clamp, &mut out, &mut Vec::new(), &mut Vec::new());
    out
}

/// [`smooth_points`], appended to `out`, with buffers kept by the caller.
fn smooth_into(pts: &[Pos2], y_clamp: (f32, f32), out: &mut Vec<Pos2>, merged: &mut Vec<Pos2>, f: &mut Vec<f32>) {
    merged.clear();
    for &p in pts {
        match merged.last_mut() {
            Some(q) if p.x - q.x < MERGE_PX => *q = p,
            _ => merged.push(p),
        }
    }
    let pts = &merged[..];
    let n = pts.len();
    if n < 3 {
        out.extend_from_slice(pts);
        return;
    }
    // h: x steps, d: secant slopes, m: tangents.
    f.clear();
    f.resize(3 * n - 2, 0.0);
    let (h, rest) = f.split_at_mut(n - 1);
    let (d, m) = rest.split_at_mut(n - 1);
    for i in 0..n - 1 {
        h[i] = pts[i + 1].x - pts[i].x;
    }
    for i in 0..n - 1 {
        d[i] = (pts[i + 1].y - pts[i].y) / h[i];
    }
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for i in 1..n - 1 {
        let (d0, d1) = (d[i - 1], d[i]);
        if d0.abs() < 1e-4 || d1.abs() < 1e-4 {
            continue; // next to a flat run: stay flat
        }
        let catmull = (pts[i + 1].y - pts[i - 1].y) / (pts[i + 1].x - pts[i - 1].x);
        m[i] = if d0 * d1 > 0.0 {
            catmull.signum() * catmull.abs().min(3.0 * d0.abs().min(d1.abs()))
        } else {
            0.35 * catmull // local peak/dip: rounded, with only a slight lean
        };
    }
    out.push(pts[0]);
    for i in 0..n - 1 {
        let (p1, p2, dx) = (pts[i], pts[i + 1], h[i]);
        let steps = ((dx / 2.0).ceil() as usize).clamp(1, 16);
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            let (t2, t3) = (t * t, t * t * t);
            let y = (2.0 * t3 - 3.0 * t2 + 1.0) * p1.y + (t3 - 2.0 * t2 + t) * dx * m[i] + (-2.0 * t3 + 3.0 * t2) * p2.y + (t3 - t2) * dx * m[i + 1];
            out.push(pos2(p1.x + dx * t, y.clamp(y_clamp.0, y_clamp.1)));
        }
    }
}

/// The sample under the pointer: how many samples back from the newest, and the x of its point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hover {
    pub age: usize,
    /// Where its point is drawn (not beyond the right edge, where the line is cut).
    pub x: f32,
}

/// The sample of a series of `n` values whose point lies nearest to `pointer_x` (rule 31): placed
/// as [`trace`] places them. `None` more than half an update beyond the oldest, as there is no
/// sample there.
pub fn hover(at: &Placement<'_>, n: usize, pointer_x: f32) -> Option<Hover> {
    if n == 0 {
        return None;
    }
    let axis = &at.axis;
    let u = axis.age_at(axis.right - pointer_x) - at.offset;
    let clock = at.clock.filter(|c| c.covers(n));
    let age_of = |a: usize| clock.map_or(a as f32, |c| c.age(a));
    // The sample nearest in time.
    let best = match clock {
        Some(c) => c.nearest(u, n)?,
        None => Some(u.round().max(0.0) as usize).filter(|a| *a < n)?,
    };
    Some(Hover { age: best, x: axis.x_of(age_of(best) + at.offset).min(axis.right) })
}

/// The value printed as current (rule 31): the newest sample, if it has a reading.
pub fn current(values: &VecDeque<f32>) -> Option<f32> {
    values.back().copied().filter(|v| !v.is_nan())
}

/// The value `age` samples back from the newest, if it has a reading.
pub fn value_at(values: &VecDeque<f32>, age: usize) -> Option<f32> {
    values.len().checked_sub(1 + age).and_then(|i| values.get(i)).copied().filter(|v| !v.is_nan())
}

/// The largest value of `values` that has a reading, at least `floor` (rule 30).
pub fn peak(values: &VecDeque<f32>, floor: f32) -> f32 {
    values.iter().copied().fold(floor, f32::max)
}

/// The top of an axis for a peak of `max`: 1, 2 or 4 times a power of ten, at least `floor` (a
/// power of ten), so the quarter labels are round numbers. No peak (NaN) is the floor.
pub fn round_top(max: f32, floor: f32) -> f32 {
    let mut decade = floor;
    loop {
        for m in [1.0, 2.0, 4.0] {
            if max.is_nan() || decade * m >= max {
                return decade * m;
            }
        }
        decade *= 10.0;
    }
}

/// Value range of `values` with room around it, at least `min_span` wide, so small moves show.
pub fn auto_range(values: &VecDeque<f32>, min_span: f32) -> (f32, f32) {
    let lo = values.iter().copied().fold(f32::MAX, f32::min);
    let hi = values.iter().copied().fold(0.0, f32::max);
    if lo > hi {
        return (0.0, min_span.max(1.0));
    }
    let span = (hi - lo).max(min_span.max(1.0));
    let mid = (hi + lo) / 2.0;
    (mid - span * 0.6, mid + span * 0.6)
}

/// The raw runs of `values` as vectors, newest first (tests).
#[cfg(test)]
pub(crate) fn raw_runs_of(values: &VecDeque<f32>, at: &Placement<'_>, x_min: f32, y_of: impl Fn(f32) -> f32) -> Vec<Vec<Pos2>> {
    let mut t = Trace::default();
    raw_runs(&mut t, values, at, x_min, y_of);
    let mut from = 0;
    t.bounds.iter().map(|&to| std::mem::replace(&mut from, to)..to).map(|r| t.raw[r].to_vec()).collect()
}

