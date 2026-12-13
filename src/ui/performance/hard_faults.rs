//! The hard-fault graph of the Memory card (#218): pages read back from disk per second, from
//! [`crate::metrics::faults`]. Kept apart from the card so the card only calls in here.

use super::{legend_row, plot, PlotCtx, PlotLine};
use crate::metrics::faults::FaultSource;
use crate::metrics::{History, Snapshot, SOURCES};
use crate::ui::theme;
use crate::ui::widgets;
use crate::ui::FrameData;
use eframe::egui::{self, pos2, vec2, Rect, Sense};

/// The graph's lowest top: an idle machine's handful of faults per second stays a low line.
const FLOOR: f32 = 100.0;
const GRAPH_H: f32 = 90.0;
/// The y labels' width, as the memory graph's above, so the two line up.
const GUTTER: f32 = 36.0;

/// What the system reports, when it shows: a source exists and has given a figure, or the first
/// sample is still to come (so the card does not grow a moment after it opens).
pub(super) fn shown(snap: &Snapshot, hist: &History) -> Option<FaultSource> {
    let src = SOURCES.hard_faults?;
    (snap.seq <= 1 || snap.memory.hard_faults.is_some() || hist.hard_faults.values.iter().any(|v| v.is_finite())).then_some(src)
}

/// The top of the y axis for a peak of `max` per second: 1, 2 or 4 times a power of ten, at
/// least [`FLOOR`], so the quarter labels are round numbers.
pub(super) fn axis_top(max: f32) -> f32 {
    let mut decade = FLOOR;
    loop {
        for m in [1.0, 2.0, 4.0] {
            // No peak (NaN) is the floor.
            if max.is_nan() || decade * m >= max {
                return decade * m;
            }
        }
        decade *= 10.0;
    }
}

/// A count in few characters: "75", "2.5k", "40k", "1.2M".
pub(super) fn count_text(v: f32) -> String {
    let short = |n: f32, unit: &str| {
        let s = if n < 10.0 { format!("{n:.1}") } else { format!("{n:.0}") };
        format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
    };
    if v >= 999_500.0 {
        short(v / 1e6, "M")
    } else if v >= 999.5 {
        short(v / 1e3, "k")
    } else if v < 10.0 && v > 0.0 {
        short(v, "")
    } else {
        format!("{v:.0}")
    }
}

/// A rate as the readouts and facts show it: "12/s"; "\u{2014}" without one.
pub(super) fn rate_text(v: Option<f32>) -> String {
    match v.filter(|v| v.is_finite()) {
        Some(v) => format!("{}/s", count_text(v)),
        None => "\u{2014}".to_string(),
    }
}

/// The fact for the card's list, when the graph shows.
pub(super) fn fact(fd: &FrameData<'_>) -> Option<(String, String)> {
    let src = shown(fd.snap, fd.hist)?;
    Some((src.label.to_string(), rate_text(fd.snap.memory.hard_faults)))
}

/// The "Pages read" fact to put beside [`fact`] and its tooltip, where the system counts the
/// pages apart from the reads (Windows) and the graph shows.
pub(super) fn pages_read_fact(fd: &FrameData<'_>) -> Option<((String, String), &'static str)> {
    let about = shown(fd.snap, fd.hist)?.pages_read?;
    Some((("Pages read".to_string(), rate_text(fd.snap.memory.pages_read)), about))
}

/// Draws the graph and its legend at (`x`, `y`), `w` wide; returns the height used (0 where the
/// system has no such figure).
pub(super) fn section(ui: &mut egui::Ui, pc: &PlotCtx<'_>, fd: &FrameData<'_>, x: f32, y: f32, w: f32) -> f32 {
    let Some(src) = shown(fd.snap, fd.hist) else { return 0.0 };
    let pal = fd.pal;
    let p = ui.painter().clone();
    let c = theme::status(&pal).warn;
    let series = &fd.hist.hard_faults;
    let top = widgets::eased(ui.ctx(), "perf-hard-faults", axis_top(series.max()));
    let labels = [1.0, 0.75, 0.5, 0.25, 0.0].map(|f| count_text(top * f));
    let lines = [PlotLine::new(series, c, (0.0, top))];
    let readout = |age: usize| {
        let v = series.values.len().checked_sub(1 + age).and_then(|i| series.values.get(i)).copied();
        format!("{} \u{b7} {}", pc.ago(age), rate_text(v))
    };
    let mut cy = y + 6.0;
    let (ph, hover) = plot(ui, pc, "hard-faults", x, cy, w, GRAPH_H, GUTTER, &labels, &lines, &readout);
    cy += ph + 10.0;
    let legend = format!("{} per second", src.label);
    legend_row(&p, &pal, x + GUTTER, cy + 12.0, &[(legend.as_str(), c, false)], hover.as_deref(), x + w);
    // The legend explains the figure on hover; the graph keeps its own hover readout.
    let tip = Rect::from_min_size(pos2(x + GUTTER, cy), vec2(22.0 + widgets::text_width(&p, &legend, theme::ui(12.0)), 24.0));
    ui.interact(tip, ui.scope_id().with("hard-faults-about"), Sense::hover()).on_hover_text(src.about);
    cy += 24.0;
    cy - y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_axis_has_a_floor_and_round_steps() {
        assert_eq!(axis_top(0.0), 100.0, "idle");
        assert_eq!(axis_top(f32::NAN), 100.0);
        assert_eq!(axis_top(100.0), 100.0);
        assert_eq!(axis_top(101.0), 200.0);
        assert_eq!(axis_top(350.0), 400.0);
        assert_eq!(axis_top(401.0), 1000.0);
        assert_eq!(axis_top(19_408.0), 20_000.0);
        assert_eq!(axis_top(25_000.0), 40_000.0);
    }

    /// The graph draws with the first sample's gap, a burst and a pause in its history, reads out
    /// on hover, and lists the current rate among the facts. Where the system has no counter, or
    /// has given no figure beyond the first sample, it is left out.
    #[test]
    fn the_graph_draws_its_history_and_hides_without_a_figure() {
        use crate::ui::theme;
        use std::time::Duration;
        let ctx = egui::Context::default();
        let pal = theme::DARK;
        pal.apply(&ctx);
        theme::install_fonts(&ctx, None);
        let mut hist = History::new(64);
        let one = Some(Duration::from_secs(1));
        let mut snap = Snapshot::default();
        for i in 0..40u64 {
            snap.seq = i + 1;
            snap.memory.hard_faults = (i > 0).then_some(if (20..23).contains(&i) { 2500.0 } else { 3.0 });
            // A pause of a minute after sample 30.
            let t = if i > 30 { i as f64 + 60.0 } else { i as f64 };
            hist.push_at(&snap, t, one);
        }
        assert!(hist.hard_faults.values[0].is_nan(), "the first sample has no rate");
        assert_eq!(hist.hard_faults.max(), 2500.0);
        assert_eq!(axis_top(hist.hard_faults.max()), 4000.0);
        let smooth = crate::ui::Smooth::default();
        let fd = FrameData { snap: &snap, hist: &hist, rows: &[], smooth: &smooth, pal, metric_colors: Default::default(), bloom: 0.0, phase: 0.0, glide: false, time: 0.0, show_self: false, lasting: Default::default(), gpus_separated: false, disks_separated: false };
        let pc = PlotCtx { pal: &pal, smooth: true, bloom: 0.0, neutral: false, regions: 1, px_per_update: 16.0, interval: one, phase: 0.0, glide: false, clock: hist.sample_clock() };
        let mut heights = Vec::new();
        for i in 0..3 {
            let mut input = egui::RawInput::default();
            if i > 0 {
                input.events.push(egui::Event::PointerMoved(pos2(400.0, 60.0)));
            }
            ctx.run_ui(input, |root| {
                egui::CentralPanel::default().show(root, |ui| heights.push(section(ui, &pc, &fd, 20.0, 20.0, 600.0)));
            })
            .drop_without_applying_deltas();
        }
        if SOURCES.hard_faults.is_some() {
            assert!(heights.iter().all(|h| *h > GRAPH_H), "{heights:?}");
            assert_eq!(fact(&fd).map(|f| f.1), Some("3/s".to_string()));
        } else {
            assert!(heights.iter().all(|h| *h == 0.0) && fact(&fd).is_none());
        }
        // No figure yet beyond the first sample: shown only while one may still come.
        let mut blank = History::new(8);
        let mut s = Snapshot::default();
        for seq in 1..=3 {
            s.seq = seq;
            blank.push(&s);
            assert_eq!(shown(&s, &blank).is_some(), SOURCES.hard_faults.is_some() && seq == 1, "sample {seq}");
        }
    }

    /// "Pages read" shows beside the hard faults only where the system counts pages apart from
    /// the reads (Windows), as a rate or a dash (no zero) while there is none, and goes with the
    /// graph when that hides.
    #[test]
    fn pages_read_shows_only_where_counted_and_with_the_graph() {
        let mut hist = History::new(8);
        let mut snap = Snapshot::default();
        let smooth = crate::ui::Smooth::default();
        let pal = theme::DARK;
        let fact_of = |snap: &Snapshot, hist: &History| {
            let fd = FrameData { snap, hist, rows: &[], smooth: &smooth, pal, metric_colors: Default::default(), bloom: 0.0, phase: 0.0, glide: false, time: 0.0, show_self: false, lasting: Default::default(), gpus_separated: false, disks_separated: false };
            pages_read_fact(&fd)
        };
        let counted = SOURCES.hard_faults.and_then(|s| s.pages_read);
        assert_eq!(counted.is_some(), cfg!(windows), "Windows only");
        snap.seq = 1;
        hist.push(&snap);
        let first = fact_of(&snap, &hist);
        assert_eq!(first.as_ref().map(|f| f.0.clone()), counted.map(|_| ("Pages read".to_string(), "\u{2014}".to_string())), "the first sample: a dash");
        snap.seq = 2;
        snap.memory.hard_faults = Some(3.0);
        snap.memory.pages_read = Some(14.6);
        hist.push(&snap);
        let f = fact_of(&snap, &hist);
        assert_eq!(f.as_ref().map(|f| f.0 .1.as_str()), counted.map(|_| "15/s"));
        if let Some((_, about)) = f {
            assert_eq!(about.matches(". ").count(), 0, "one sentence: {about}");
            assert!(about.ends_with("Pages Input/sec."));
        }
        // No figure at all beyond the first sample: no graph, no fact.
        let mut blank = History::new(8);
        let mut s = Snapshot::default();
        for seq in 1..=3 {
            s.seq = seq;
            blank.push(&s);
        }
        assert!(fact_of(&s, &blank).is_none());
    }

    #[test]
    fn counts_stay_short() {
        assert_eq!([0.0, 0.3, 2.7, 25.0, 75.0, 999.0].map(count_text), ["0", "0.3", "2.7", "25", "75", "999"]);
        assert_eq!([1000.0, 2500.0, 19_408.0, 40_000.0, 1_200_000.0].map(count_text), ["1k", "2.5k", "19k", "40k", "1.2M"]);
        assert_eq!(rate_text(Some(12.0)), "12/s");
        assert_eq!(rate_text(None), "\u{2014}");
        assert_eq!(rate_text(Some(f32::NAN)), "\u{2014}", "a sample without a rate");
    }
}
