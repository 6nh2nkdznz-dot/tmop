//! Readings: measured, estimated or unavailable (#243).
//!
//! A value TMOP shows, records or prints is one of three things: a measurement (read from the
//! system as it is, or an exact rate of a counter), an estimate (a model: the "Power (est.)"
//! column, a time remaining) or no reading at all (no source on this system, no second sample to
//! take a share from). The last two must never look like the first, and no reading must never
//! look like 0 (#13, #33, #110).
//!
//! The design: whether a value is there varies at run time, so the snapshot holds it as an
//! `Option` (never a 0 or another default standing in for "none"). Whether a value is measured or
//! estimated does not vary: it is a property of the field, stated once in the field's accessor
//! ([`crate::metrics::CpuSample::total`], ...) that wraps the `Option` in a [`Reading`]. A
//! [`Reading`] is the only way from such a field to text, a CSV cell or a graph value:
//! * text: the value, an estimate followed by [`ESTIMATE_MARK`] (" (est.)", the wording of the
//!   "Power (est.)" column), no reading as [`NONE_TEXT`] ("—"; `--dump` writes [`NONE_PLAIN`],
//!   "n/a", as since #110);
//! * a CSV cell: the value, an empty cell for no reading (the column's name says what it is);
//! * a graph value: the value, NaN for no reading, which the graphs never draw (rule 26).
//!
//! A value that is not finite (NaN, infinite) is no reading as well: the constructors drop it.
//!
//! **Rules** (continuing the list of [`super::props`] and [`crate::ui::graph_map`]; checked by
//! property tests below, in [`crate::pro::recorder`] and in [`crate::alerts`]):
//! 33. No reading (none, NaN, infinite) is never shown as a number, whatever its kind and format:
//!     "—" in text, "n/a" in `--dump`, an empty CSV cell, no unit, an empty bar and NaN in
//!     a graph, which never draws it (rule 26).
//! 34. A reading with a value shows that value: the text is the format of it, the graph value is
//!     the value.
//! 35. An estimate always carries [`ESTIMATE_MARK`] in text; a measurement never does.
//! 36. A CSV cell reads back as written: no reading stays none, a value comes back within the
//!     rounding of its format; a Flight Recorder row keeps whether each CPU share, the current
//!     clock, each disk and network figure and the GPU utilisation was there, and rows written
//!     before #243 (always a number) still load, a clock of 0 in them as no reading (no running
//!     CPU reads 0 MHz); a GPU of 0 in them stays 0 (it cannot be told from an idle GPU).
//! 37. An alert takes no input from no reading: such samples alone never fire or re-arm it, and
//!     leaving up to [`crate::alerts::MAX_MISSING`] of them in a row out of any sequence changes
//!     none of its events. More in a row break a stretch above the limit, so an alert fires only
//!     on a stretch its values stand for, never on a few values far apart.
//! 38. The base clock is never shown, drawn, recorded or printed as the current clock. The current
//!     clock is a live reading or no reading (Windows without its performance counters, macOS,
//!     Linux without cpufreq); a base or nominal clock is its own fact under its own label
//!     ("Base speed", "Base 3.40 GHz"), never the value of the current one. Checked in
//!     [`crate::metrics`], [`crate::ui`] (`speed_text`), [`crate::pro::recorder`] and
//!     [`crate::dump`].
//! 39. A rate needs two readings of the same counters. The first sample, two readings without
//!     time between them, a sample in which no disk or interface was read both times and a sample
//!     whose counters could not be read give no reading (never 0) for disk and network, as for the
//!     CPU and hard faults; a disk that is gone is no reading in its history. A disk or interface
//!     read both times that moved nothing is 0. Checked in [`super::props`] and [`crate::metrics`].
//! 40. Network utilisation exists only with a known link speed and both rates: an unknown link
//!     speed is no reading (never "0 b/s") and gives no utilisation (never 0 %). Checked in
//!     [`super::props`].
//! 41. The health verdict speaks only of the inputs it has: a resource without a reading has no
//!     level, and when one is missing the verdict that nothing is under pressure names what it
//!     covers ("Memory and CPU look good.") instead of "Everything looks good.", and says which
//!     reading is missing. Before the second sample a missing CPU or disk reading is not yet
//!     measured: the headline says the first readings are being taken. Checked in
//!     [`crate::ui::health`].
//! 42. A GPU figure the system does not report (utilisation of the whole, of a GPU or of an
//!     engine; memory in use or its size; temperature, power, fan, clock; a process's GPU use
//!     where it cannot be read) is no reading, never 0 or "0 B": "—" in a card that is shown,
//!     n/a in `--dump`, an empty CSV cell, a gap in a graph. A GPU without engine counters, one
//!     asleep and one that is gone have no utilisation; a GPU read that no process uses is 0. A
//!     machine on which no GPU is listed and none was ever read shows no GPU panel, ring, tile,
//!     card, column or trace; a popout skin keeps its GPU tile ("N/A") so its layout never
//!     changes. Checked in [`crate::metrics`], [`crate::metrics::common`],
//!     [`crate::metrics::procfs`], [`crate::pro::recorder`] and [`crate::dump`].
//! 43. Memory a GPU shares with the system as its only memory (Apple Silicon) is "Unified
//!     memory", never dedicated memory and never next to a "Shared" figure. Checked in
//!     [`crate::metrics::mac_parse`] and [`crate::dump`].
//! 44. A GPU's figures that are its last reading (an idle GPU that may power down, read only now
//!     and then) are marked as held, and a GPU asleep is marked as asleep and has no figures:
//!     a note on its card, "read held" / "read asleep" in `--dump`. Checked in
//!     [`crate::metrics::procfs`] and [`crate::dump`].

use std::fmt;

/// The text for no reading.
pub const NONE_TEXT: &str = "\u{2014}";
/// The same in plain text (`--dump`).
pub const NONE_PLAIN: &str = "n/a";
/// What follows an estimate in text, as in the "Power (est.)" column's title.
pub const ESTIMATE_MARK: &str = " (est.)";

/// How a field's values come about; fixed per field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Read from the system as it is, or an exact rate or share of its counters.
    Measured,
    /// A model's figure: shown with [`ESTIMATE_MARK`].
    Estimated,
}

/// A number a reading can hold.
pub trait Value: Copy {
    fn to_f64(self) -> f64;
}

macro_rules! value {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn to_f64(self) -> f64 {
                self as f64
            }
        }
    )*};
}
value!(f32, f64, u32, u64, usize);

/// One value of one field, ready to show: the value when there is one, and its kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading<T> {
    value: Option<T>,
    kind: Kind,
}

impl<T: Value> Reading<T> {
    /// A value of `kind`; `None` or a value that is not finite is no reading.
    pub fn new(value: Option<T>, kind: Kind) -> Self {
        Self { value: value.filter(|v| v.to_f64().is_finite()), kind }
    }

    pub fn measured(value: Option<T>) -> Self {
        Self::new(value, Kind::Measured)
    }

    pub fn estimated(value: Option<T>) -> Self {
        Self::new(value, Kind::Estimated)
    }

    /// The value, `None` for no reading.
    pub fn value(self) -> Option<T> {
        self.value
    }

    pub fn kind(self) -> Kind {
        self.kind
    }

    /// Text for the UI: `fmt` of the value (marked when an estimate), or [`NONE_TEXT`].
    pub fn text(self, fmt: impl FnOnce(T) -> String) -> String {
        self.with(NONE_TEXT, fmt)
    }

    /// Plain text for `--dump`: as [`Reading::text`], [`NONE_PLAIN`] for no reading.
    pub fn plain(self, fmt: impl FnOnce(T) -> String) -> String {
        self.with(NONE_PLAIN, fmt)
    }

    /// A CSV cell: `fmt` of the value, empty for no reading. An estimate is not marked here: a
    /// column holds one field, and its name says what it is.
    pub fn cell(self, fmt: impl FnOnce(T) -> String) -> String {
        self.value.map(fmt).unwrap_or_default()
    }

    /// A number and its unit for a readout that sets them apart ("42" "%"): for no reading
    /// [`NONE_TEXT`] and no unit, for an estimate the unit followed by [`ESTIMATE_MARK`].
    pub fn text_unit(self, fmt: impl FnOnce(T) -> String, unit: &str) -> (String, String) {
        match (self.value, self.kind) {
            (None, _) => (NONE_TEXT.to_string(), String::new()),
            (Some(v), Kind::Measured) => (fmt(v), unit.to_string()),
            (Some(v), Kind::Estimated) => (fmt(v), format!("{unit}{ESTIMATE_MARK}")),
        }
    }

    /// The length of a bar, ring or meter beside the text: the value, 0 (empty) for no reading,
    /// as the text beside it says ([`Reading::text`]). Never a number shown on its own.
    pub fn bar(self) -> f32 {
        self.value.map_or(0.0, |v| v.to_f64() as f32)
    }

    /// The value a graph draws: NaN for no reading, a gap and never 0 (rule 26).
    pub fn graph(self) -> f32 {
        self.value.map_or(f32::NAN, |v| v.to_f64() as f32)
    }

    fn with(self, none: &str, fmt: impl FnOnce(T) -> String) -> String {
        match (self.value, self.kind) {
            (None, _) => none.to_string(),
            (Some(v), Kind::Measured) => fmt(v),
            (Some(v), Kind::Estimated) => format!("{}{ESTIMATE_MARK}", fmt(v)),
        }
    }
}

/// A percentage as the UI writes it: whole percent ("42%").
pub fn pct0(v: f32) -> String {
    format!("{v:.0}%")
}

/// A clock as the UI writes it, from MHz: "4.81 GHz".
pub fn ghz(mhz: u32) -> String {
    format!("{:.2} GHz", mhz as f32 / 1000.0)
}

impl<T: Value + fmt::Display> fmt::Display for Reading<T> {
    /// The value as `Display` writes it, through [`Reading::text`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text(|v| v.to_string()))
    }
}

/// A CSV cell back to a reading's value: an empty cell is no reading (`Some(None)`), a number is
/// that value (one that is not finite, as "NaN", no reading), anything else does not parse (`None`).
pub fn parse_cell<T: std::str::FromStr + Value>(cell: &str) -> Option<Option<T>> {
    let cell = cell.trim();
    if cell.is_empty() {
        return Some(None);
    }
    cell.parse::<T>().ok().map(|v| Some(v).filter(|v| v.to_f64().is_finite()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_kinds_as_text() {
        assert_eq!(Reading::measured(Some(42.4f32)).text(pct0), "42%");
        assert_eq!(Reading::estimated(Some(3.0f32)).text(|w| format!("{w:.1} W")), "3.0 W (est.)");
        assert_eq!(Reading::<f32>::measured(None).text(pct0), "\u{2014}");
        assert_eq!(Reading::<f32>::estimated(None).text(pct0), "\u{2014}", "no reading is not an estimate of anything");
        assert_eq!(Reading::<f32>::measured(None).plain(pct0), "n/a");
        assert_eq!(Reading::measured(Some(f32::NAN)).text(pct0), "\u{2014}", "NaN is no reading");
        assert_eq!(Reading::measured(Some(f32::INFINITY)).graph().to_bits(), f32::NAN.to_bits());
        assert_eq!(Reading::measured(Some(7u32)).to_string(), "7");
    }

    #[test]
    fn cells_and_graph_values() {
        assert_eq!(Reading::measured(Some(12.345f32)).cell(|v| format!("{v:.2}")), "12.35");
        assert_eq!(Reading::<f32>::measured(None).cell(|v| format!("{v:.2}")), "");
        assert!(Reading::<f32>::measured(None).graph().is_nan());
        assert_eq!(Reading::measured(Some(0.0f32)).graph(), 0.0, "a measured 0 stays 0");
        assert_eq!(parse_cell::<f32>(""), Some(None));
        assert_eq!(parse_cell::<f32>(" 12.5 "), Some(Some(12.5)));
        assert_eq!(parse_cell::<f32>("x"), None);
        assert_eq!(parse_cell::<f32>("NaN"), Some(None), "not a number: no reading");
    }
}

/// Rules 33-36 with generated values: finite ones, the edges, NaN and the infinities.
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    fn value() -> impl Strategy<Value = Option<f32>> {
        prop_oneof![
            2 => Just(None),
            6 => prop_oneof![-1e9..1e9f32, 0.0..100.0f32, Just(0.0f32), Just(-0.0f32), Just(f32::MAX), Just(f32::MIN_POSITIVE)].prop_map(Some),
            2 => prop_oneof![Just(f32::NAN), Just(f32::INFINITY), Just(f32::NEG_INFINITY)].prop_map(Some),
        ]
    }

    fn kind() -> impl Strategy<Value = Kind> {
        prop_oneof![Just(Kind::Measured), Just(Kind::Estimated)]
    }

    /// The formats the UI, `--dump` and the recorder use.
    fn formats() -> [fn(f32) -> String; 4] {
        [pct0, |v| format!("{v:.1}%"), |v| format!("{v:.2}"), |v| format!("{v:.1} W")]
    }

    proptest! {
        #![proptest_config(crate::metrics::props::config(512))]

        /// Rules 33 and 34.
        #[test]
        fn no_reading_is_never_a_number_and_a_value_is_itself(v in value(), kind in kind()) {
            let r = Reading::new(v, kind);
            let finite = v.filter(|v| v.is_finite());
            prop_assert_eq!(r.value(), finite);
            for fmt in formats() {
                match finite {
                    None => {
                        prop_assert_eq!(r.text(fmt), NONE_TEXT);
                        prop_assert_eq!(r.plain(fmt), NONE_PLAIN);
                        prop_assert_eq!(r.cell(fmt), "");
                        prop_assert_eq!(r.text_unit(fmt, "%"), (NONE_TEXT.to_string(), String::new()));
                        prop_assert!(!r.text(fmt).chars().any(|c| c.is_ascii_digit()));
                    }
                    Some(x) => {
                        prop_assert!(r.text(fmt).starts_with(&fmt(x)));
                        prop_assert!(r.plain(fmt).starts_with(&fmt(x)));
                        prop_assert_eq!(r.cell(fmt), fmt(x));
                        prop_assert_eq!(r.text_unit(fmt, "%").0, fmt(x));
                    }
                }
            }
            match finite {
                None => {
                    prop_assert!(r.graph().is_nan(), "rule 33: drawn as a gap");
                    prop_assert_eq!(r.bar(), 0.0);
                }
                Some(x) => {
                    prop_assert_eq!(r.graph().to_bits(), x.to_bits());
                    prop_assert_eq!(r.bar().to_bits(), x.to_bits());
                }
            }
        }

        /// Rule 35.
        #[test]
        fn an_estimate_carries_its_mark_and_a_measurement_does_not(v in value()) {
            let (est, meas) = (Reading::estimated(v), Reading::measured(v));
            for fmt in formats() {
                if est.value().is_some() {
                    prop_assert!(est.text(fmt).ends_with(ESTIMATE_MARK));
                    prop_assert!(est.plain(fmt).ends_with(ESTIMATE_MARK));
                    prop_assert!(est.text_unit(fmt, "W").1.ends_with(ESTIMATE_MARK));
                }
                prop_assert!(!meas.text(fmt).contains(ESTIMATE_MARK.trim()));
                prop_assert!(!meas.text_unit(fmt, "W").1.contains(ESTIMATE_MARK.trim()));
            }
        }

        /// Rule 36 for one cell, at the recorder's two decimals.
        #[test]
        fn a_cell_reads_back_as_written(v in value(), kind in kind()) {
            let r = Reading::new(v, kind);
            let back = parse_cell::<f32>(&r.cell(|v| format!("{v:.2}")));
            match r.value() {
                None => prop_assert_eq!(back, Some(None), "no reading stays none"),
                Some(x) => {
                    let y = back.flatten();
                    prop_assert!(y.is_some(), "a value stays a value");
                    let y = y.unwrap_or_default();
                    prop_assert!((y - x).abs() <= 0.005 + x.abs() * f32::EPSILON * 4.0, "{x} came back as {y}");
                }
            }
        }
    }
}
