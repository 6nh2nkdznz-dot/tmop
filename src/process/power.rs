//! Estimated power per process (#226): the "Power (est.)" column.
//!
//! No operating system measures power per process. What TMOP has is the CPU package power of a
//! sample ([`crate::metrics::cpu_power`]) and the CPU time each process used in the same sample
//! ([`ProcessRow::cpu_pct`], its share of all logical CPUs). The estimate splits part of the
//! package power between the processes by their CPU time:
//!
//! * The part given out is the package power above the machine's idle level: `package - idle`,
//!   where `idle` is a low package reading of the recent past (the [`IDLE_PERCENTILE`] of the last
//!   [`IDLE_WINDOW`] readings, once there are [`IDLE_MIN_READINGS`]). It is never less than the
//!   processes' share of the CPU's capacity of the package power (`package x busy share`), which is
//!   all that is given out while no idle level is known yet.
//! * Each process gets that part in proportion to its CPU time in the sample, out of all the CPU's
//!   busy time (`CpuSample::total_pct`), not only the listed processes' time.
//! * The rest, idle and base power and the work of no listed process (interrupts, programs that
//!   started and ended within the sample), goes to no process and is shown as "not attributed".
//! * The idle level is learned while TMOP runs, from its own samples (a window in samples, so a
//!   slower update speed makes it longer in time). The same work therefore reads lower right after
//!   start (capacity share only), in a short session that was busy throughout, and after a long
//!   steady load; the header's tooltip shows the idle level in use.
//!
//! Why not the plain alternatives: splitting the whole package power by CPU time (Scaphandre)
//! hands an idle machine's 25-30 W to whatever tiny process happened to run. Splitting by share of
//! the CPU's capacity only (Kepler's ratio model) leaves the idle power out, but also most of what a
//! busy thread adds: one core at full speed raised this 16-thread desktop's package from 30 to 44 W
//! while its capacity share (6 %) gave it 2.7 W. Power above idle gave it about 9 W.
//!
//! Only the CPU package is covered: the screen, graphics card, disks, memory and the power supply's
//! own losses are not in it, so the figures are less than what a UPS or a wall meter sees. The
//! values are per sample, like the CPU column: no extra smoothing, the package figure already being
//! the average over the sample (energy counter difference). Arithmetic on data the sample already
//! holds: no system call.

use super::ProcessRow;
use std::collections::VecDeque;

/// Package readings the idle level is taken from (an hour at the default one-second update; a
/// slower update makes it longer, a paused one adds nothing, and a sleep gives no reading).
pub const IDLE_WINDOW: usize = 3600;
/// Readings needed before there is an idle level.
pub const IDLE_MIN_READINGS: usize = 10;
/// The idle level is this low a reading (a fraction of the readings lies below it): low enough to
/// find the quiet moments of a busy hour, high enough that one odd reading does not set it.
pub const IDLE_PERCENTILE: f32 = 0.05;

/// What two sentences say about the column: its header, the Columns menu.
pub const ABOUT: &str = "Estimate: the CPU's own power figure above its idle level, split by CPU time. \
                         It leaves out the screen, graphics card and disks, so it is less than what a UPS or wall meter sees.";

/// The package readings of the recent past and the split of each sample (one per sampler).
#[derive(Clone, Debug, Default)]
pub struct PowerSplit {
    readings: VecDeque<f32>,
}

impl PowerSplit {
    /// Adds the sample's package reading (`None`: none this time) to the recent past and sets
    /// [`ProcessRow::power_w`] of every row ([`split`]; `cpu_total_pct` is the whole CPU's busy
    /// share in the same sample). Returns the idle level used, `None` while it is not known yet.
    pub fn attribute(&mut self, rows: &mut [ProcessRow], package_w: Option<f32>, cpu_total_pct: f32) -> Option<f32> {
        if let Some(w) = valid(package_w) {
            if self.readings.len() == IDLE_WINDOW {
                self.readings.pop_front();
            }
            self.readings.push_back(w);
        }
        let idle = self.idle_w();
        split(rows, package_w, idle, cpu_total_pct);
        idle
    }

    /// The idle level: a low reading of the recent past; `None` until there are enough.
    pub fn idle_w(&self) -> Option<f32> {
        if self.readings.len() < IDLE_MIN_READINGS {
            return None;
        }
        let mut v: Vec<f32> = self.readings.iter().copied().collect();
        let k = ((v.len() - 1) as f32 * IDLE_PERCENTILE).round() as usize;
        Some(*v.select_nth_unstable_by(k, f32::total_cmp).1)
    }
}

fn valid(w: Option<f32>) -> Option<f32> {
    w.filter(|w| w.is_finite() && *w >= 0.0)
}

/// Sets [`ProcessRow::power_w`] of every row from the package power of the same sample
/// (`package_w`; `None` or not finite: no reading this time, and every row gets `None`) and the
/// idle level (`idle_w`, `None` while unknown). `cpu_total_pct` is the busy share of the whole CPU
/// in the sample (0 or less than the processes' sum: not known): the power above idle is split by
/// all CPU work, so the part of work no listed process did (interrupts, processes that started and
/// ended within the sample) stays unattributed instead of going to the listed ones. See the module
/// text for the model. The processes never get more than the package drew.
pub fn split(rows: &mut [ProcessRow], package_w: Option<f32>, idle_w: Option<f32>, cpu_total_pct: f32) {
    let Some(package) = valid(package_w) else {
        for r in rows.iter_mut() {
            r.power_w = None;
        }
        return;
    };
    // A process without a CPU reading (another user's on macOS, the first sample) gets no share
    // and no figure (#243, rule 46): its work stays with what is not attributed.
    let share = |r: &ProcessRow| r.cpu().value().map(|c| c.max(0.0));
    // Shares can add up to a little more than the machine (readings a moment apart).
    let busy: f32 = rows.iter().filter_map(share).sum();
    let capacity_part = package * (busy / 100.0).min(1.0);
    // The listed processes' part of all the CPU's work in the sample.
    let listed = if cpu_total_pct.is_finite() && cpu_total_pct > busy { busy / cpu_total_pct } else { 1.0 };
    let above_idle = valid(idle_w).map_or(0.0, |idle| (package - idle) * listed);
    let given = capacity_part.max(above_idle).clamp(0.0, package);
    for r in rows.iter_mut() {
        r.power_w = share(r).map(|s| if busy > 0.0 { given * s / busy } else { 0.0 });
    }
}

/// The package power the processes in `rows` were not given: idle and base power, and the work of
/// no listed process. `None` without a package reading.
pub fn unattributed(rows: &[ProcessRow], package_w: Option<f32>) -> Option<f32> {
    let package = valid(package_w)?;
    let given: f32 = rows.iter().filter_map(|r| r.power_w).sum();
    Some((package - given).max(0.0))
}

/// Watts as the column shows them: tenths below 10 W ("0.4 W"), whole watts above ("23 W"); a dash
/// without a figure (no package reading this sample), never 0.
pub fn format_watts(w: Option<f32>) -> String {
    match w.filter(|w| w.is_finite()) {
        Some(w) if w < 9.95 => format!("{:.1} W", w.max(0.0)),
        Some(w) => format!("{w:.0} W"),
        None => crate::metrics::reading::NONE_TEXT.to_string(),
    }
}

/// The header's hover text: [`ABOUT`], where the rest of the package power went in the newest
/// sample, and the idle level it was measured against (`idle_w`, `None` while not known yet).
pub fn header_note(package_w: Option<f32>, unattributed_w: Option<f32>, idle_w: Option<f32>) -> String {
    let idle = match valid(idle_w) {
        Some(i) => format!("Idle level in use: {}, learned while TMOP runs. The higher it is, the fewer watts the same work shows.", format_watts(Some(i))),
        None => format!("The idle level is not known yet (TMOP needs {IDLE_MIN_READINGS} updates): until then each program gets only its share of the CPU's capacity, which is less."),
    };
    match (valid(package_w), unattributed_w) {
        (Some(p), Some(u)) => {
            // The package figure is itself an estimate (rule 45).
            let package = crate::metrics::reading::Reading::estimated(Some(p)).text(|w| format_watts(Some(w)));
            format!("{ABOUT}\n\nCPU package now: {package} \u{b7} system idle / not attributed: {}\n{idle}", format_watts(Some(u)))
        }
        _ => format!("{ABOUT}\n\nNo CPU power reading in the newest sample."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, cpu: f32) -> ProcessRow {
        ProcessRow { pid, create_time: pid as i64, cpu_pct: Some(cpu), ..Default::default() }
    }

    fn watts(rows: &[ProcessRow]) -> Vec<f32> {
        rows.iter().map(|r| r.power_w.expect("a figure")).collect()
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    /// A split that has seen `idle` watts often enough to know it as the idle level.
    fn learned(idle: f32) -> PowerSplit {
        let mut s = PowerSplit::default();
        for _ in 0..IDLE_MIN_READINGS {
            s.attribute(&mut [], Some(idle), 0.0);
        }
        s
    }

    /// 30 W at about 1 % load, the idle level 29 W: the processes share 1 W, not 30 W.
    #[test]
    fn an_idle_machine_gives_its_idle_power_to_no_process() {
        let mut rows = vec![row(0, 0.0), row(4, 0.4), row(100, 0.5), row(200, 0.1)];
        split(&mut rows, Some(30.0), Some(29.0), 0.0);
        let w = watts(&rows);
        assert!(close(w[0], 0.0) && close(w[1], 0.4) && close(w[2], 0.5) && close(w[3], 0.1), "{w:?}");
        assert!(close(unattributed(&rows, Some(30.0)).unwrap(), 29.0));
        // Without an idle level yet: the capacity share, 1 % of 30 W.
        split(&mut rows, Some(30.0), None, 0.0);
        assert!(close(watts(&rows).iter().sum(), 0.3));
        // A reading below the idle level: never less than the capacity share either.
        split(&mut rows, Some(27.0), Some(29.0), 0.0);
        assert!(close(watts(&rows).iter().sum(), 0.27));
    }

    /// The real case on a 16-thread desktop: a PowerShell loop on one core (6.1 %) and the rest of
    /// the system (3.4 %) at 44.2 W, idle about 29 W. The loop gets most of the 15 W above idle.
    #[test]
    fn one_busy_process_on_many_cores() {
        let mut rows = vec![row(10, 6.1), row(11, 3.4)];
        split(&mut rows, Some(44.2), Some(29.0), 0.0);
        let w = watts(&rows);
        assert!(close(w[0], 15.2 * 6.1 / 9.5) && close(w[1], 15.2 * 3.4 / 9.5), "{w:?}");
        assert!(close(unattributed(&rows, Some(44.2)).unwrap(), 29.0));
        // All cores busy with it: the whole package (its capacity share is all of it).
        let mut rows = vec![row(10, 100.0)];
        split(&mut rows, Some(120.0), Some(29.0), 0.0);
        assert!(close(rows[0].power_w.unwrap(), 120.0));
        assert!(close(unattributed(&rows, Some(120.0)).unwrap(), 0.0));
    }

    #[test]
    fn the_processes_never_get_more_than_the_package() {
        // Shares that add up to more than the machine (readings a moment apart).
        let mut rows: Vec<ProcessRow> = (1..=40).map(|p| row(p, 3.0)).collect();
        split(&mut rows, Some(90.0), None, 0.0);
        let sum: f32 = watts(&rows).iter().sum();
        assert!(sum <= 90.0 + 1e-3 && close(sum, 90.0), "{sum}");
        assert_eq!(unattributed(&rows, Some(90.0)), Some(0.0));
        // Whatever the idle level, even a broken one, and with broken shares: a share that is not a
        // number is no CPU reading and gets no figure (rule 46), a negative one counts as none.
        let mut rows = vec![row(1, f32::NAN), row(2, -5.0), row(3, 50.0)];
        for idle in [None, Some(-10.0), Some(f32::NAN), Some(0.0)] {
            split(&mut rows, Some(60.0), idle, 0.0);
            let w: Vec<Option<f32>> = rows.iter().map(|r| r.power_w).collect();
            assert!(w[0].is_none() && w[1] == Some(0.0) && w[2].is_some_and(|w| w <= 60.0), "{idle:?}: {w:?}");
        }
        // Nothing ran: nothing given.
        let mut rows = vec![row(1, 0.0)];
        split(&mut rows, Some(30.0), Some(20.0), 0.0);
        assert_eq!(watts(&rows), [0.0]);
    }

    #[test]
    fn no_package_reading_gives_no_figure_not_zero() {
        let mut s = learned(29.0);
        let mut rows = vec![row(1, 50.0), row(2, 0.0)];
        s.attribute(&mut rows, Some(40.0), 0.0);
        assert!(rows[0].power_w.is_some());
        s.attribute(&mut rows, None, 0.0);
        assert!(rows.iter().all(|r| r.power_w.is_none()), "the last sample's figures are not kept");
        s.attribute(&mut rows, Some(f32::NAN), 0.0);
        assert!(rows.iter().all(|r| r.power_w.is_none()));
        assert_eq!(unattributed(&rows, None), None);
        assert_eq!(format_watts(rows[0].power_w), "\u{2014}");
        assert_eq!(s.idle_w(), Some(29.0), "gaps are not readings");
    }

    /// A process that exited is not in the sample and gets nothing; a new process under a reused
    /// PID starts at 0 % CPU (the collectors check the creation time) and so at 0 W, never with the
    /// old one's figure.
    #[test]
    fn exited_processes_and_reused_pids() {
        let mut first = vec![row(7, 40.0), row(8, 10.0)];
        split(&mut first, Some(50.0), None, 0.0);
        assert!(close(first[0].power_w.unwrap(), 20.0));
        let reused = ProcessRow { pid: 7, create_time: 99, cpu_pct: Some(0.0), ..Default::default() };
        let mut second = vec![reused, row(8, 10.0)];
        split(&mut second, Some(50.0), None, 0.0);
        assert_eq!(second[0].power_w, Some(0.0));
        assert!(close(second[1].power_w.unwrap(), 5.0));
        assert!(close(unattributed(&second, Some(50.0)).unwrap(), 45.0));
    }

    #[test]
    fn the_idle_level_is_a_low_reading_of_the_recent_past() {
        let mut s = PowerSplit::default();
        for w in 0..IDLE_MIN_READINGS - 1 {
            s.attribute(&mut [], Some(30.0 + w as f32), 0.0);
        }
        assert_eq!(s.idle_w(), None, "too few readings");
        s.attribute(&mut [], Some(31.0), 0.0);
        assert_eq!(s.idle_w(), Some(30.0));
        // One odd low reading among a hundred does not set it.
        let mut s = PowerSplit::default();
        s.attribute(&mut [], Some(3.0), 0.0);
        for k in 0..99 {
            s.attribute(&mut [], Some(30.0 + (k % 5) as f32), 0.0);
        }
        assert_eq!(s.idle_w(), Some(30.0));
        // An hour of load moves it up: then the capacity share is what is given out.
        for _ in 0..IDLE_WINDOW {
            s.attribute(&mut [], Some(90.0), 0.0);
        }
        assert_eq!(s.idle_w(), Some(90.0));
        let mut rows = vec![row(1, 50.0)];
        s.attribute(&mut rows, Some(90.0), 0.0);
        assert!(close(rows[0].power_w.unwrap(), 45.0));
    }

    #[test]
    fn formatting() {
        assert_eq!(format_watts(Some(0.0)), "0.0 W");
        assert_eq!(format_watts(Some(0.04)), "0.0 W");
        assert_eq!(format_watts(Some(3.12)), "3.1 W");
        assert_eq!(format_watts(Some(9.94)), "9.9 W");
        assert_eq!(format_watts(Some(9.96)), "10 W");
        assert_eq!(format_watts(Some(23.4)), "23 W");
        assert_eq!(format_watts(Some(-0.0)), "0.0 W");
        assert_eq!(format_watts(None), "\u{2014}");
        assert_eq!(format_watts(Some(f32::NAN)), "\u{2014}");
        let note = header_note(Some(31.2), Some(29.9), Some(29.4));
        assert!(note.starts_with(ABOUT) && note.contains("UPS") && note.contains("CPU package now: 31 W (est.) \u{b7} system idle / not attributed: 30 W\n"), "{note}");
        assert!(note.contains("Idle level in use: 29 W, learned while TMOP runs."), "the session-dependent level is shown: {note}");
        let note = header_note(Some(31.2), Some(30.9), None);
        assert!(note.contains("not known yet (TMOP needs 10 updates)") && note.contains("share of the CPU's capacity"), "{note}");
        assert!(header_note(None, None, Some(29.0)).ends_with("No CPU power reading in the newest sample."));
    }

    /// Power above idle is split by all the CPU's work, not only the listed processes': work no
    /// listed process did (interrupts, a build's compilers that came and went within the sample)
    /// keeps its part unattributed instead of inflating the processes that are listed. Measured on
    /// this PC: 11 % CPU busy, 3.5 % of it by listed processes, 43 W against an idle level of 27 W;
    /// Defender at 1 % got 4.6 W of the 16 W before.
    #[test]
    fn work_of_no_listed_process_is_not_given_to_the_listed_ones() {
        let mut rows = vec![row(1, 1.0), row(2, 2.5)];
        split(&mut rows, Some(43.0), Some(27.0), 11.0);
        let w = watts(&rows);
        assert!(close(w[0], 16.0 * 1.0 / 11.0) && close(w[1], 16.0 * 2.5 / 11.0), "{w:?}");
        assert!(close(unattributed(&rows, Some(43.0)).unwrap(), 43.0 - 16.0 * 3.5 / 11.0));
        // Never below the capacity share, and an unknown or smaller total changes nothing.
        split(&mut rows, Some(43.0), Some(27.0), 100.0);
        assert!(close(watts(&rows).iter().sum(), 43.0 * 0.035));
        for total in [0.0, 3.0, f32::NAN] {
            split(&mut rows, Some(43.0), Some(27.0), total);
            assert!(close(watts(&rows).iter().sum(), 16.0), "{total}");
        }
        // Through the sampler's entry: it also reports the idle level it used.
        let mut s = learned(27.0);
        assert_eq!(s.attribute(&mut rows, Some(43.0), 11.0), Some(27.0));
        assert!(close(watts(&rows).iter().sum(), 16.0 * 3.5 / 11.0));
        assert_eq!(PowerSplit::default().attribute(&mut rows, Some(43.0), 11.0), None);
    }
}
