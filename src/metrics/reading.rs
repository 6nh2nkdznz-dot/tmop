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
//! 35. An estimate is always marked with [`ESTIMATE_MARK`], by its label or right after its value;
//!     a measurement never is.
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
//!     card, column or trace; a popout skin keeps its GPU tile ("—", rule 50) so its layout never
//!     changes. Whether a GPU is shown is decided by the session, not by one sample
//!     ([`crate::metrics::History::gpu_shown`]): shown before the first sample, and for the rest
//!     of the session once a sample lists or reads one. Checked in [`crate::metrics`],
//!     [`crate::metrics::common`], [`crate::metrics::procfs`], [`crate::pro::recorder`] and
//!     [`crate::dump`].
//! 43. Memory a GPU shares with the system as its only memory (Apple Silicon) is "Unified
//!     memory", never dedicated memory and never next to a "Shared" figure. Checked in
//!     [`crate::metrics::mac_parse`] and [`crate::dump`].
//! 44. A GPU's figures that are its last reading (an idle GPU that may power down, read only now
//!     and then) are marked as held, and a GPU asleep is marked as asleep and has no figures:
//!     a note on its card, "read held" / "read asleep" in `--dump`. What is held is told apart:
//!     the temperature alone (Windows asks an idle laptop GPU for it only now and then; Linux
//!     reads a sleepy GPU's hwmon chip seldom: [`crate::metrics::GpuRead::HeldTemps`], "read
//!     held temps") or every figure (Linux reads a sleepy GPU seldom: `Held`). Each place marks
//!     exactly the figures it shows that are held, and never a live one: the temperature in
//!     Thermals ("· held" after it, and after the hottest reading's source), the popout's TEMP
//!     tile and its GPU tile ("held" under a held utilisation), the header readout (drawn faint,
//!     with a hover), the Summary GPU card ("Held ·" when its utilisation is held). A held
//!     temperature is no input to the temperature alert, which takes the readings of this sample
//!     only ([`crate::metrics::ThermalSample::hottest_now`]): repeated, a GPU's last reading would
//!     set the alert off or hold it up while the idle GPU cools. Checked in [`crate::metrics`],
//!     [`crate::metrics::procfs`], [`crate::ui`] (popout), [`crate::alerts`] and [`crate::dump`].
//! 45. The estimate mark goes in a label (a card title, a tile label, a column header: "CPU
//!     package power (est.)", "Power (est.)") or after the value in running text ("1 h 30 min
//!     left (est.)"), never in a unit slot or a narrow cell: [`Reading::text_unit`] never marks,
//!     [`Reading::label`] does. Estimates: the CPU package power (RAPL, the processor's own
//!     model), the per-process power split, a battery's time left and time to full, and its
//!     health (the fuel gauge's learned full-charge capacity). Not estimates: network
//!     utilisation (two readings divided) and per-process GPU and network use (counted by the
//!     OS). Checked below and in [`crate::dump`].
//! 46. A figure of one process that TMOP could not read is no reading, never 0: another user's
//!     process without the rights (Linux: its I/O and open files; macOS: its CPU, memory,
//!     threads, page faults, open files and disk I/O), a figure the system keeps no value of for
//!     it (Windows: the System Idle Process's CPU share, whose "CPU time" is idle time; it was 0),
//!     and a rate before TMOP has two readings of its process list (the first sample after
//!     start). It is "—" in the table and the details, an empty CSV cell, `n/a` in `--dump` and a
//!     gap in its trend, and it never names a process as the busiest (alerts, Summary, popout,
//!     Flight Recorder). A process read that used nothing is 0. A process started since the
//!     last reading has its rates from its counters alone: they started at 0 with it, inside the
//!     interval, so they are exact. Checked in [`crate::process`] and [`crate::dump`].
//! 47. A figure of several processes (a group row, a user, an app, the Summary's consumers) is the
//!     figure of the members with a reading: their sum ([`Total::sum`]). When some member has no
//!     reading it is a lower bound and marked so ([`LOWER_BOUND_MARK`]: "≥ 1.2 GB"); when no
//!     member has one it is no reading. GPU use is not a sum: a process's figure is the share of
//!     its busiest engine type on its busiest GPU (Windows and Linux alike; Task Manager also
//!     takes the busiest engine across all GPUs, but does not add up engines of one type on a
//!     GPU as TMOP does); two members on one engine add up, two on different engines (3D and
//!     video decode) do not, and a member's figure does not say which engine it is. So the
//!     group's figure is the busiest member's ([`Total::busiest`]), which the group certainly
//!     uses (their sum, capped at 100 %, could overstate it). It is a lower bound, marked as
//!     such, when the other members together used [`BUSIEST_SLACK`] (0.05 points) or more: less
//!     cannot change the figure as the finest column shows it (0.1 %), and a Chromium-style app
//!     whose GPU process does the work stays unmarked when the others show only traces. Every
//!     surface takes it this way: group rows, apps on the Summary and "What is my PC doing?". A
//!     peak ([`Total::max`]: App history's peak memory) is exact and never marked for having
//!     several members or samples. A figure never exceeds what its known members give, and it is
//!     unmarked only when it is exact to within the step shown. Checked below, in
//!     [`crate::metrics::common`] and in [`crate::ui`] (processes, health, App history).
//! 48. Sorting by a figure puts no reading after every value, whichever the direction (a list
//!     sorted to find the smallest does not open on a screen of dashes); a group sorts by what
//!     its row shows (a lower bound by its known part). The order is total, and equal figures
//!     fall back to the name and PID, so the list does not shuffle between samples. Checked in
//!     [`crate::process`] and [`crate::ui`] (processes).
//! 49. Every battery figure (charge, rate, energy now and when full, time left) is a reading the
//!     system may not give: its "unknown" values (Windows: a charge of 255, a rate of
//!     `BATTERY_UNKNOWN_RATE`, capacities of `BATTERY_UNKNOWN_CAPACITY`; Linux: a missing
//!     `capacity`, `power_now`/`current_now` or `energy_*`/`charge_*`; macOS: a missing charge or
//!     amperage) and a charge far outside 0-100 % are no reading, never 0 or 100 %: "—" in the
//!     battery tile with no unit after it, `n/a` in `--dump`. A charge just over 100 % (up to
//!     110: a fuel gauge past the full charge it learned) is 100 %. A rate of 0 is shown only
//!     where the system reported it (or said that no energy flows). Several batteries add up a
//!     figure only when each has it, and their time left is all their energy at their combined
//!     rate. A machine without a battery shows no battery figures, only the power source. The
//!     low-power mode's "on battery" takes no battery figure: it follows the power source alone,
//!     and an unknown source counts as mains, so a missing reading never switches it on. Checked
//!     in [`crate::pro::power`] and [`crate::dump`].
//! 50. One wording for no reading. A value slot (a card's or tile's figure, a table cell, a fact,
//!     a hover readout, a popout tile, the header readout) shows [`NONE_TEXT`] ("—") and no unit;
//!     a caption under a figure or a status line says [`NONE_CAPTION`] ("No reading"), or, before
//!     the second sample, that the first readings are being taken; running text says what has no
//!     reading ("The disk has no reading."). A figure this system can never give is hidden
//!     (CONTRIBUTING: hidden, not zeros), with at most one sentence per card saying why. Machine
//!     output writes [`NONE_PLAIN`] (`--dump`, a diagnostics log line) or an empty cell (CSV,
//!     the Flight Recorder; a table exported as CSV turns a "—" cell into an empty one). Words
//!     stay words only where they are the system's own answer or a reason, not a reading: a
//!     state or type the system reports as unknown or that TMOP has no name for (a service's
//!     "Unknown" state, a TCP state, a firmware type), "Access denied" for a path, a list of
//!     sources that is empty ("GPU: none"). Never "N/A", "no sensor", "not reported",
//!     "(unavailable)" or 0 for no reading. Popout skins get the same text as the app ("—" in a
//!     tile without a reading, also the GPU tile of a machine without a GPU), so a skin's layout
//!     never changes. Checked below (every format, and a scan of the source for the spellings it
//!     replaced, with the exceptions listed and counted per file) and in [`crate::dump`].
//! 51. The placeholder before the first sample (`Snapshot::default()`, sample 0) carries no
//!     readings, and every page shows it so: no "RAM 0%", "0 B", "0 processes" or "Up time
//!     00:00:00", but "—", no unit and an empty bar; the Processes page and the Summary's app
//!     list say the processes are being read; the verdict says the first readings are being
//!     taken. Memory in use, the up time and the process and thread counts are each `None`
//!     without a reading (also a read that failed later), like every other figure; physical
//!     memory is 0 only when it was not read. Checked in [`crate::metrics`] (the placeholder's
//!     readings), [`crate::ui`] (health, summary) and by renders of every page at sample 0.

/// The text for no reading.
pub const NONE_TEXT: &str = "\u{2014}";
/// The same in plain text (`--dump`).
pub const NONE_PLAIN: &str = "n/a";
/// A caption or status line for no reading (rule 50): the tile's figure above it is [`NONE_TEXT`].
pub const NONE_CAPTION: &str = "No reading";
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

impl Kind {
    /// A label for a field of this kind: an estimate's carries [`ESTIMATE_MARK`] (rule 45).
    pub fn label(self, base: &str) -> String {
        match self {
            Kind::Measured => base.to_string(),
            Kind::Estimated => format!("{base}{ESTIMATE_MARK}"),
        }
    }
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
    /// [`NONE_TEXT`] and no unit. Neither carries the estimate mark, a unit slot has no room for
    /// it (rule 45): such a readout is under a label, and for an estimate that label is
    /// [`Reading::label`] ("CPU package power (est.)").
    pub fn text_unit(self, fmt: impl FnOnce(T) -> String, unit: &str) -> (String, String) {
        match self.value {
            None => (NONE_TEXT.to_string(), String::new()),
            Some(v) => (fmt(v), unit.to_string()),
        }
    }

    /// The label of this field: `base`, followed by [`ESTIMATE_MARK`] for an estimate ("Power
    /// (est.)"). By the field's kind, so it does not change with the value (no layout jump).
    pub fn label(self, base: &str) -> String {
        self.kind.label(base)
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

/// What goes in front of a figure of several processes of which some have no reading: it is the
/// figure of the others, a lower bound (rule 47).
pub const LOWER_BOUND_MARK: &str = "\u{2265} ";

/// How much the members other than the busiest must have used together before a busiest-member
/// figure ([`Total::busiest`]: GPU use, in percentage points) is a lower bound: half the 0.1 %
/// step of the finest GPU column. Less cannot change the figure as shown, so a group whose one GPU
/// process does the work (a browser, a Chromium app) shows a plain figure (rule 47).
pub const BUSIEST_SLACK: f64 = 0.05;

/// A figure of several processes (a group, a user, an app), some of which may have no reading
/// (rule 47): the sum (or maximum) of the members with one, whether any has one, and whether any
/// has none. Copy and allocation free, so a table of hundreds of rows can build one per row.
/// The default is the figure of no members: no reading, nothing missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Total {
    value: f64,
    known: bool,
    missing: bool,
    /// [`Total::busiest`]: what the members other than the busiest used, added up. When it could
    /// change the figure shown ([`BUSIEST_SLACK`] or more) the figure is a lower bound as well.
    spare: f64,
}

impl Total {
    /// One member's figure: `None` or a value that is not finite is a member without a reading.
    pub fn of(v: Option<f64>) -> Self {
        match v.filter(|v| v.is_finite()) {
            Some(value) => Self { value, known: true, missing: false, spare: 0.0 },
            None => Self { value: 0.0, known: false, missing: true, spare: 0.0 },
        }
    }

    /// One member's reading.
    pub fn of_reading<T: Value>(r: Reading<T>) -> Self {
        Self::of(r.value().map(Value::to_f64))
    }

    /// The same members' figure with its value changed (averaged over samples, scaled to another
    /// unit); which members have a reading stays.
    #[must_use]
    pub fn map(self, f: impl FnOnce(f64) -> f64) -> Self {
        if self.known {
            Self { value: f(self.value), ..self }
        } else {
            self
        }
    }

    /// Both together, added up.
    #[must_use]
    pub fn sum(self, o: Self) -> Self {
        Self { value: self.value + o.value, known: self.known || o.known, missing: self.missing || o.missing, spare: self.spare + o.spare }
    }

    /// Both together, the larger figure, exact: a peak (the largest reading seen), never marked
    /// for having several members.
    #[must_use]
    pub fn max(self, o: Self) -> Self {
        let value = match (self.known, o.known) {
            (true, true) => self.value.max(o.value),
            (true, false) => self.value,
            _ => o.value,
        };
        Self { value, known: self.known || o.known, missing: self.missing || o.missing, spare: 0.0 }
    }

    /// Both together, the busiest member's figure (GPU use, rule 47). Two members' figures may add
    /// up (on one engine) or not (on two), which the figures do not say, so what the others used
    /// is kept: when it could raise the figure by [`BUSIEST_SLACK`] or more (within 100 %), the
    /// figure is a lower bound.
    #[must_use]
    pub fn busiest(self, o: Self) -> Self {
        let smaller = if self.known && o.known { self.value.min(o.value).max(0.0) } else { 0.0 };
        Self { spare: self.spare + o.spare + smaller, ..self.max(o) }
    }

    /// The busiest member's figure could be higher by at least [`BUSIEST_SLACK`].
    fn bound(self) -> bool {
        (self.value + self.spare).min(100.0) - self.value >= BUSIEST_SLACK
    }

    /// The figure of the members with a reading; `None` when none has one.
    pub fn value(self) -> Option<f64> {
        self.known.then_some(self.value)
    }

    /// The value is a lower bound: some members have no reading, or it is the busiest of
    /// members whose others used enough to raise it ([`Total::busiest`]).
    pub fn partial(self) -> bool {
        self.known && (self.missing || self.bound())
    }

    /// Every member has a reading (or there are none).
    pub fn complete(self) -> bool {
        !self.missing
    }

    /// Text for the UI: `fmt` of the value, after [`LOWER_BOUND_MARK`] when it is a lower bound,
    /// [`NONE_TEXT`] for no reading.
    pub fn text(self, fmt: impl FnOnce(f64) -> String) -> String {
        self.with(NONE_TEXT, fmt)
    }

    /// The same for a sentence ("Chrome is using at least 12% of the processor"): "at least"
    /// instead of the mark, which reads as a symbol in running text.
    pub fn words(self, fmt: impl FnOnce(f64) -> String) -> String {
        match self.value() {
            None => NONE_TEXT.to_string(),
            Some(v) if self.missing || self.bound() => format!("at least {}", fmt(v)),
            Some(v) => fmt(v),
        }
    }

    /// The same in plain text (`--dump`): `n/a` for no reading, ">=" for a lower bound.
    pub fn plain(self, fmt: impl FnOnce(f64) -> String) -> String {
        match self.value() {
            None => NONE_PLAIN.to_string(),
            Some(v) if self.missing || self.bound() => format!(">={}", fmt(v)),
            Some(v) => fmt(v),
        }
    }

    /// The key a table sorts by: the value, and below every value for no reading (rule 48).
    pub fn key(self) -> f64 {
        self.value().unwrap_or(f64::NEG_INFINITY)
    }

    /// The order of two figures in a table that reverses the order to list the largest first
    /// (`desc`): no reading after every value in both directions (rule 48).
    pub fn table_order(self, o: Self, desc: bool) -> std::cmp::Ordering {
        use std::cmp::Ordering::{Equal, Greater, Less};
        match (self.value(), o.value()) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (None, None) => Equal,
            (None, Some(_)) => if desc { Less } else { Greater },
            (Some(_), None) => if desc { Greater } else { Less },
        }
    }

    /// The length of a bar or the strength of a heat colour: the known part, 0 for no reading.
    pub fn bar(self) -> f32 {
        self.value().unwrap_or(0.0) as f32
    }

    fn with(self, none: &str, fmt: impl FnOnce(f64) -> String) -> String {
        match self.value() {
            None => none.to_string(),
            Some(v) if self.missing || self.bound() => format!("{LOWER_BOUND_MARK}{}", fmt(v)),
            Some(v) => fmt(v),
        }
    }
}

impl std::iter::Sum for Total {
    fn sum<I: Iterator<Item = Total>>(iter: I) -> Self {
        iter.fold(Total::default(), Total::sum)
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

    /// A table that reverses the order for "largest first" still lists no reading last (rule 48).
    #[test]
    fn no_reading_is_last_in_a_table_both_ways() {
        let figures = [Total::of(Some(3.0)), Total::default(), Total::of(Some(0.0)), Total::of(Some(7.0))];
        for desc in [false, true] {
            let mut v = figures.to_vec();
            v.sort_by(|a, b| if desc { a.table_order(*b, desc).reverse() } else { a.table_order(*b, desc) });
            let shown: Vec<Option<f64>> = v.iter().map(|t| t.value()).collect();
            let want = if desc { [Some(7.0), Some(3.0), Some(0.0), None] } else { [Some(0.0), Some(3.0), Some(7.0), None] };
            assert_eq!(shown, want, "desc {desc}");
        }
    }

    #[test]
    fn the_three_kinds_as_text() {
        assert_eq!(Reading::measured(Some(42.4f32)).text(pct0), "42%");
        assert_eq!(Reading::estimated(Some(3.0f32)).text(|w| format!("{w:.1} W")), "3.0 W (est.)");
        assert_eq!(Reading::<f32>::measured(None).text(pct0), "\u{2014}");
        assert_eq!(Reading::<f32>::estimated(None).text(pct0), "\u{2014}", "no reading is not an estimate of anything");
        assert_eq!(Reading::<f32>::measured(None).plain(pct0), "n/a");
        assert_eq!(Reading::measured(Some(f32::NAN)).text(pct0), "\u{2014}", "NaN is no reading");
        assert_eq!(Reading::measured(Some(f32::INFINITY)).graph().to_bits(), f32::NAN.to_bits());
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

        /// Rules 35 and 45: an estimate is marked after its value in text and in its label,
        /// whatever the value; a readout's number and unit slot never carry the mark.
        #[test]
        fn an_estimate_carries_its_mark_and_a_measurement_does_not(v in value(), base in "[A-Za-z ]{1,24}") {
            let (est, meas) = (Reading::estimated(v), Reading::measured(v));
            prop_assert_eq!(est.label(&base), format!("{base}{ESTIMATE_MARK}"));
            prop_assert_eq!(meas.label(&base), base.clone());
            for fmt in formats() {
                if est.value().is_some() {
                    prop_assert!(est.text(fmt).ends_with(ESTIMATE_MARK));
                    prop_assert!(est.plain(fmt).ends_with(ESTIMATE_MARK));
                }
                for r in [est, meas] {
                    let (value, unit) = r.text_unit(fmt, "W");
                    prop_assert!(!value.contains(ESTIMATE_MARK.trim()) && !unit.contains(ESTIMATE_MARK.trim()), "rule 45: {value} {unit}");
                }
                prop_assert!(!meas.text(fmt).contains(ESTIMATE_MARK.trim()));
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

        /// Rule 47: a figure of several members is the figure of the known ones, marked as a lower
        /// bound when some are missing and no reading when all are; whatever the missing members
        /// really used (`fill`, never below 0), the shown figure never exceeds the true one.
        #[test]
        fn a_total_is_what_its_known_members_give(members in proptest::collection::vec(prop_oneof![2 => Just(None), 6 => (0.0..1e9f64).prop_map(Some), 1 => Just(Some(f64::NAN))], 1..40), fill in proptest::collection::vec(0.0..1e9f64, 40)) {
            let known: Vec<f64> = members.iter().flatten().copied().filter(|v| v.is_finite()).collect();
            let missing = members.len() - known.len();
            let sum: Total = members.iter().map(|m| Total::of(*m)).sum();
            let max = members.iter().map(|m| Total::of(*m)).fold(Total::default(), Total::max);
            let busiest = members.iter().map(|m| Total::of(*m)).fold(Total::default(), Total::busiest);
            let fmt = |v: f64| format!("{v:.1} B");
            // The busiest member is a lower bound too when the others could raise it by
            // BUSIEST_SLACK or more (within 100); a peak (`max`) never is.
            let top = known.iter().copied().fold(0.0, f64::max);
            let others = known.iter().sum::<f64>() - top;
            let raised = (top + others).min(100.0) - top >= BUSIEST_SLACK;
            for (t, want, bound) in [(sum, known.iter().sum::<f64>(), false), (max, top, false), (busiest, top, raised)] {
                match (known.is_empty(), missing > 0 || bound) {
                    (true, _) => {
                        prop_assert_eq!(t.value(), None);
                        prop_assert_eq!(t.text(fmt), NONE_TEXT);
                        prop_assert_eq!(t.plain(fmt), NONE_PLAIN);
                        prop_assert_eq!(t.key(), f64::NEG_INFINITY, "rule 48: below every value");
                    }
                    (false, false) => {
                        prop_assert!(t.complete() && !t.partial());
                        prop_assert_eq!(t.text(fmt), fmt(want), "exact: no mark");
                    }
                    (false, true) => {
                        prop_assert!(t.partial());
                        prop_assert_eq!(t.complete(), missing == 0);
                        prop_assert_eq!(t.text(fmt), format!("{LOWER_BOUND_MARK}{}", fmt(want)));
                    }
                }
                if let Some(v) = t.value() {
                    prop_assert!((v - want).abs() <= want.abs() * 1e-9, "{v} vs {want}");
                }
            }
            // The true figures: the missing members filled in with anything they could have used.
            let mut fills = fill.iter();
            let truth: Vec<f64> = members.iter().map(|m| m.filter(|v| v.is_finite()).unwrap_or_else(|| *fills.next().unwrap_or(&0.0))).collect();
            let true_sum: f64 = truth.iter().sum();
            let true_max = truth.iter().copied().fold(0.0, f64::max);
            prop_assert!(sum.value().unwrap_or(0.0) <= true_sum * (1.0 + 1e-9), "never more than the members justify");
            prop_assert!(max.value().unwrap_or(0.0) <= true_max);
        }
    }
}

/// Rule 50 over the source: the spellings the one wording replaced do not come back. Every string
/// literal outside the tests is checked; an exception is listed here with its reason, so a new one
/// is a decision and not an accident.
#[cfg(test)]
mod wording {
    use super::*;

    /// (spelling, why it is banned). A quoted spelling is matched as that whole literal, exactly;
    /// a bare one anywhere in the code, in any case (inside a longer literal, a `format!`).
    const BANNED: [(&str, &str); 8] = [
        ("n/a", "a value slot shows NONE_TEXT, machine output NONE_PLAIN"),
        ("\"\\u{2014}\"", "write NONE_TEXT, the one constant"),
        ("\"\u{2014}\"", "write NONE_TEXT, the one constant"),
        ("(unavailable)", "a value slot shows NONE_TEXT"),
        ("\"no reading\"", "a value slot shows NONE_TEXT, a caption NONE_CAPTION"),
        ("\"Unknown\"", "a reading TMOP could not take is NONE_TEXT; only the system's own answer is a word"),
        ("no sensor", "a value slot shows NONE_TEXT; an empty list of sources says \"none\""),
        ("not reported", "a value slot shows NONE_TEXT, a caption NONE_CAPTION"),
    ];

    /// (file, spelling, how many times, why it stays). The count makes an exception cover the
    /// occurrences it was written for, not every later one in the same file.
    const ALLOWED: [(&str, &str, usize, &str); 11] = [
        ("src/metrics/reading.rs", "\"\\u{2014}\"", 1, "the definition of NONE_TEXT"),
        ("src/metrics/reading.rs", "n/a", 1, "the definition of NONE_PLAIN"),
        ("src/ui/performance.rs", "n/a", 3, "the Docker panel's host and engine, reworded with #269"),
        ("src/pro/drivers.rs", "\"Unknown\"", 3, "a service state or start type Windows reports that has no name"),
        ("src/pro/drivers/linux.rs", "\"Unknown\"", 2, "a unit state systemd reports that has no name"),
        ("src/pro/drivers/macos.rs", "\"Unknown\"", 1, "launchd does not show the state: the state shown, and the key control.rs matches"),
        ("src/pro/drivers/control.rs", "\"Unknown\"", 2, "matches the state above"),
        ("src/pro/connections.rs", "\"Unknown\"", 1, "a TCP state code without a name"),
        ("src/pro/inventory.rs", "\"Unknown\"", 1, "the firmware type Windows reports as unknown"),
        ("src/pro/power.rs", "\"Unknown\"", 1, "a boost policy value without a name"),
        ("src/ui/power_page.rs", "not reported", 2, "the one sentence of a card whose figures this system never gives"),
    ];

    fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// The code of a file without its test module and comments.
    fn code(text: &str) -> String {
        let mut out = String::new();
        let mut lines = text.lines().peekable();
        while let Some(l) = lines.next() {
            if l == "#[cfg(test)]" && lines.peek().is_some_and(|n| n.starts_with("mod ")) {
                break;
            }
            if !l.trim_start().starts_with("//") {
                out.push_str(l);
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn no_banned_spelling_for_no_reading() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        sources(&root.join("src"), &mut files);
        assert!(files.len() > 100, "the sources were found");
        let mut found = Vec::new();
        let mut seen = vec![0; ALLOWED.len()];
        for f in &files {
            let rel = f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/");
            let text = code(&std::fs::read_to_string(f).unwrap_or_default());
            let lower = text.to_lowercase();
            for (spelling, why) in BANNED {
                let hits = if spelling.starts_with('"') { text.matches(spelling).count() } else { lower.matches(spelling).count() };
                if hits == 0 {
                    continue;
                }
                match ALLOWED.iter().position(|(file, s, _, _)| *file == rel && *s == spelling) {
                    Some(i) => seen[i] = hits,
                    None => found.push(format!("{rel}: {spelling} ({why})")),
                }
            }
        }
        assert!(found.is_empty(), "rule 50:\n{}", found.join("\n"));
        let off: Vec<_> = ALLOWED.iter().zip(&seen).filter(|(a, n)| a.2 != **n).map(|(a, n)| format!("{}: {} found {n} times, listed {}", a.0, a.1, a.2)).collect();
        assert!(off.is_empty(), "rule 50: an exception covers exactly the occurrences listed (remove one no longer needed, never raise a count to pass): {off:#?}");
    }

    /// Every format the UI, `--dump` and a CSV cell use for no reading, and the caption.
    #[test]
    fn the_formats_of_no_reading() {
        let none = Reading::<f32>::measured(None);
        assert_eq!((none.text(pct0), none.plain(pct0), none.cell(pct0)), (NONE_TEXT.to_string(), NONE_PLAIN.to_string(), String::new()));
        assert_eq!(none.text_unit(pct0, "%"), (NONE_TEXT.to_string(), String::new()));
        let t = Total::default();
        assert_eq!((t.text(|v| v.to_string()), t.words(|v| v.to_string()), t.plain(|v| v.to_string())), (NONE_TEXT.to_string(), NONE_TEXT.to_string(), NONE_PLAIN.to_string()));
        for s in [NONE_TEXT, NONE_PLAIN, NONE_CAPTION] {
            for bad in ["N/A", "no sensor", "not reported", "unavailable", "0"] {
                assert!(!s.contains(bad), "{s}");
            }
        }
    }
}
