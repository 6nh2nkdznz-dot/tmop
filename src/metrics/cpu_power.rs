//! CPU package power (#216): the processor's own estimate of what it draws (RAPL), in watts.
//!
//! Sources, best first, each only where the system offers it without extra rights:
//! * Windows 11: the processor driver's energy meter, read as the PDH counter set "Energy Meter"
//!   (instances `RAPL_Package<N>_PKG`, counters Energy in pWh and Time in ms; `metrics::win`).
//! * Linux: powercap, `/sys/class/powercap/intel-rapl:<N>/energy_uj` of the `package-<N>` zones
//!   (also on AMD). Readable by root only since 2020 (CVE-2020-8694), so usually nothing.
//! * Windows without the meter: HWiNFO's shared memory, its "CPU Package Power" reading.
//!
//! Energy counters are turned into watts here: the energy used between two readings over the
//! counter's own time between them. That is the true average over any interval, so a slower or
//! changed sampling rate needs no care; a counter that wrapped, was reset or jumped gives no
//! value for that sample rather than a spike or a negative figure.

use std::path::{Path, PathBuf};

/// The CPU's package power in one sample.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuPower {
    /// All packages added up.
    pub watts: f32,
    /// (package number, watts) of each package, by number.
    pub packages: Vec<(u32, f32)>,
    /// Where it comes from, for the details and `--dump`.
    pub source: &'static str,
}

/// Source names.
pub const SOURCE_WINDOWS: &str = "Windows energy meter (RAPL)";
pub const SOURCE_POWERCAP: &str = "Linux powercap (RAPL)";
pub const SOURCE_HWINFO: &str = "HWiNFO";

/// One reading of a package's energy counter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnergyReading {
    pub package: u32,
    /// The counter, in joules.
    pub joules: f64,
    /// When it was read, in seconds on the counter's own clock (Windows: the meter's time; Linux:
    /// [`super::sample_time`], which counts suspended time).
    pub secs: f64,
    /// Where the counter wraps to 0, in joules; `None` when it does not (in practice).
    pub range: Option<f64>,
}

/// More than this per package is a broken reading, not power: no desktop or server CPU package
/// draws a kilowatt.
const MAX_PLAUSIBLE_W: f64 = 1000.0;
/// A longer time between two readings (a pause, a sleep) gives no value: an average over minutes
/// is not what the graph's point stands for, and a counter could wrap more than once unseen.
const MAX_SPAN_SECS: f64 = 60.0;

/// Watts from the change of energy counters between calls.
#[derive(Clone, Debug, Default)]
pub struct EnergyMeter {
    prev: Vec<EnergyReading>,
}

impl EnergyMeter {
    /// The power of each package since the previous call, by package number, and their sum; `None`
    /// on the first call and whenever a package has no value this time (first reading, counter
    /// reset, an implausible jump or too long a span), so a sum never leaves a package out.
    pub fn update(&mut self, now: &[EnergyReading]) -> Option<(f32, Vec<(u32, f32)>)> {
        let mut packages = Vec::with_capacity(now.len());
        let mut next = Vec::with_capacity(now.len());
        let mut complete = !now.is_empty();
        for r in now {
            let prev = self.prev.iter().find(|p| p.package == r.package).copied();
            match prev.map(|p| delta_watts(&p, r)) {
                // The counter has not moved on (read twice within its update period): keep the
                // older reading, so the next value covers the whole time.
                Some(Delta::Same) => {
                    next.push(prev.unwrap_or(*r));
                    complete = false;
                }
                Some(Delta::Watts(w)) => {
                    packages.push((r.package, w as f32));
                    next.push(*r);
                }
                Some(Delta::Invalid) | None => {
                    next.push(*r);
                    complete = false;
                }
            }
        }
        // A package read last time but not now: a sum without it would be a dip.
        if self.prev.iter().any(|p| !now.iter().any(|r| r.package == p.package)) {
            complete = false;
        }
        self.prev = next;
        packages.sort_by_key(|p| p.0);
        complete.then(|| (packages.iter().map(|p| p.1).sum(), packages))
    }
}

enum Delta {
    Same,
    Watts(f64),
    Invalid,
}

fn delta_watts(prev: &EnergyReading, now: &EnergyReading) -> Delta {
    let dt = now.secs - prev.secs;
    if dt == 0.0 && now.joules == prev.joules {
        return Delta::Same;
    }
    if !(dt > 0.0 && dt <= MAX_SPAN_SECS) || !now.joules.is_finite() || !prev.joules.is_finite() {
        return Delta::Invalid;
    }
    let mut de = now.joules - prev.joules;
    if de < 0.0 {
        // A counter with a known range wrapped once; any other going back is a reset.
        match now.range.filter(|r| *r > 0.0 && prev.joules <= *r) {
            Some(r) => de += r,
            None => return Delta::Invalid,
        }
    }
    let w = de / dt;
    if (0.0..=MAX_PLAUSIBLE_W).contains(&w) {
        Delta::Watts(w)
    } else {
        Delta::Invalid
    }
}

/// The package number of an Energy Meter instance `RAPL_Package<N>_PKG` (a duplicate instance may
/// carry a `#k` suffix); `None` for the per-core and other channels.
pub fn windows_package(instance: &str) -> Option<u32> {
    let name = instance.split('#').next()?;
    name.strip_prefix("RAPL_Package")?.strip_suffix("_PKG")?.parse().ok()
}

/// Joules in a picowatt-hour, the Energy Meter's unit.
pub const JOULES_PER_PWH: f64 = 3.6e-9;

/// One package's readings from the Energy Meter's raw `Energy` (pWh) and `Time` (ms) counters,
/// matched by instance; each package once, the first instance of it counting.
pub fn windows_readings(energy: &[(String, i64)], time: &[(String, i64)]) -> Vec<EnergyReading> {
    let mut out: Vec<EnergyReading> = Vec::new();
    for (name, pwh) in energy {
        let Some(package) = windows_package(name) else { continue };
        let Some((_, ms)) = time.iter().find(|(n, _)| n == name) else { continue };
        if *pwh < 0 || *ms <= 0 || out.iter().any(|r| r.package == package) {
            continue;
        }
        out.push(EnergyReading { package, joules: *pwh as f64 * JOULES_PER_PWH, secs: *ms as f64 / 1000.0, range: None });
    }
    out
}

/// A powercap package zone: its number and the files to read.
#[derive(Clone, Debug, PartialEq)]
pub struct PowercapZone {
    pub package: u32,
    pub energy: PathBuf,
    /// Where the counter wraps, in joules.
    pub range: Option<f64>,
}

/// The package number of a powercap zone named `package-<N>`; `None` for `psys`, `dram` and the
/// sub-zones (`core`, `uncore`).
pub fn powercap_package(name: &str) -> Option<u32> {
    name.trim().strip_prefix("package-")?.parse().ok()
}

/// Joules from a microjoule counter file's text.
pub fn parse_microjoules(text: &str) -> Option<f64> {
    text.trim().parse::<u64>().ok().map(|uj| uj as f64 / 1e6)
}

/// The package zones under `root` (`/sys/class/powercap`) whose energy counter this process can
/// read: top-level `intel-rapl:<N>` zones (the kernel uses that name on AMD too) named
/// `package-<N>`. Empty where powercap is missing or root-only.
pub fn powercap_zones(root: &Path) -> Vec<PowercapZone> {
    let Ok(dir) = std::fs::read_dir(root) else { return Vec::new() };
    let mut zones: Vec<PowercapZone> = Vec::new();
    for e in dir.flatten() {
        if !is_top_zone(&e.file_name().to_string_lossy()) {
            continue;
        }
        let path = e.path();
        let Some(package) = std::fs::read_to_string(path.join("name")).ok().and_then(|n| powercap_package(&n)) else { continue };
        let energy = path.join("energy_uj");
        if std::fs::read_to_string(&energy).ok().and_then(|t| parse_microjoules(&t)).is_none() || zones.iter().any(|z| z.package == package) {
            continue;
        }
        let range = std::fs::read_to_string(path.join("max_energy_range_uj")).ok().and_then(|t| parse_microjoules(&t)).filter(|r| *r > 0.0);
        zones.push(PowercapZone { package, energy, range });
    }
    zones.sort_by_key(|z| z.package);
    zones
}

/// Whether a powercap directory is a top-level RAPL zone: `intel-rapl:0`, not the sub-zone
/// `intel-rapl:0:0`, the control type `intel-rapl` or the MMIO interface `intel-rapl-mmio:0`.
pub fn is_top_zone(dir: &str) -> bool {
    dir.strip_prefix("intel-rapl:").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The current readings of `zones`, at `secs`; a zone that cannot be read is left out (and
/// [`EnergyMeter::update`] then gives no value).
pub fn powercap_readings(zones: &[PowercapZone], secs: f64) -> Vec<EnergyReading> {
    zones.iter().filter_map(|z| Some(EnergyReading { package: z.package, joules: parse_microjoules(&std::fs::read_to_string(&z.energy).ok()?)?, secs, range: z.range })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(package: u32, joules: f64, secs: f64) -> EnergyReading {
        EnergyReading { package, joules, secs, range: None }
    }

    #[test]
    fn the_first_reading_gives_no_value_then_watts_follow() {
        let mut m = EnergyMeter::default();
        assert_eq!(m.update(&[r(0, 100.0, 10.0)]), None, "nothing to compare with");
        assert_eq!(m.update(&[r(0, 125.0, 11.0)]), Some((25.0, vec![(0, 25.0)])));
        assert_eq!(m.update(&[r(0, 145.0, 11.5)]), Some((40.0, vec![(0, 40.0)])));
        assert_eq!(m.update(&[]), None, "the source is gone");
        assert_eq!(m.update(&[r(0, 150.0, 12.0)]), None, "and starts over");
    }

    /// Two samples at 250 ms, one at 5 s (hidden in the notification area), one at 1 s: each is
    /// the average over its own span, so the same steady 30 W reads 30 W throughout.
    #[test]
    fn mixed_intervals_read_the_same_steady_power() {
        let mut m = EnergyMeter::default();
        let mut t = 0.0;
        let mut e = 0.0;
        m.update(&[r(0, e, t)]);
        for dt in [0.25, 0.25, 5.0, 1.0, 2.0] {
            t += dt;
            e += 30.0 * dt;
            let (w, _) = m.update(&[r(0, e, t)]).expect("a value");
            assert!((w - 30.0).abs() < 1e-3, "{dt} s: {w}");
        }
    }

    #[test]
    fn a_counter_that_wraps_is_followed_a_reset_is_not() {
        let mut m = EnergyMeter::default();
        let wrap = |j, s| EnergyReading { package: 0, joules: j, secs: s, range: Some(1000.0) };
        m.update(&[wrap(990.0, 0.0)]);
        // 990 -> 1000 -> 20: 30 J in 1 s.
        assert_eq!(m.update(&[wrap(20.0, 1.0)]).map(|v| v.0), Some(30.0));
        // Without a range going back is a reset: no value, then from the new start.
        let mut m = EnergyMeter::default();
        m.update(&[r(0, 5000.0, 0.0)]);
        assert_eq!(m.update(&[r(0, 10.0, 1.0)]), None);
        assert_eq!(m.update(&[r(0, 30.0, 2.0)]).map(|v| v.0), Some(20.0));
        // The clock going back (meter restarted) is a reset too.
        assert_eq!(m.update(&[r(0, 50.0, 0.5)]), None);
        assert_eq!(m.update(&[r(0, 60.0, 1.0)]).map(|v| v.0), Some(20.0));
    }

    #[test]
    fn a_pause_and_an_implausible_jump_give_no_value() {
        let mut m = EnergyMeter::default();
        m.update(&[r(0, 0.0, 0.0)]);
        // Paused for five minutes: no value for the refresh, a normal one after it.
        assert_eq!(m.update(&[r(0, 9000.0, 300.0)]), None);
        assert_eq!(m.update(&[r(0, 9030.0, 301.0)]).map(|v| v.0), Some(30.0));
        // A counter that jumps by megajoules is broken, not a 5 MW CPU.
        assert_eq!(m.update(&[r(0, 5e6, 302.0)]), None);
        assert_eq!(m.update(&[r(0, 5e6 + 10.0, 303.0)]).map(|v| v.0), Some(10.0));
    }

    #[test]
    fn a_counter_that_has_not_moved_on_waits_for_the_next_reading() {
        let mut m = EnergyMeter::default();
        m.update(&[r(0, 0.0, 0.0)]);
        assert_eq!(m.update(&[r(0, 0.0, 0.0)]), None, "same reading");
        assert_eq!(m.update(&[r(0, 40.0, 2.0)]).map(|v| v.0), Some(20.0), "over both intervals");
    }

    #[test]
    fn two_packages_add_up_and_both_must_read() {
        let mut m = EnergyMeter::default();
        m.update(&[r(1, 0.0, 0.0), r(0, 0.0, 0.0)]);
        assert_eq!(m.update(&[r(1, 40.0, 1.0), r(0, 25.0, 1.0)]), Some((65.0, vec![(0, 25.0), (1, 40.0)])));
        // Package 1 not read this time: no sum that leaves it out.
        assert_eq!(m.update(&[r(0, 50.0, 2.0)]), None);
        // A package that appears is new: no value until it has a second reading.
        assert_eq!(m.update(&[r(0, 75.0, 3.0), r(1, 80.0, 3.0)]), None);
        assert_eq!(m.update(&[r(0, 100.0, 4.0), r(1, 120.0, 4.0)]).map(|v| v.0), Some(65.0));
    }

    #[test]
    fn energy_meter_instances_name_the_packages() {
        assert_eq!(windows_package("RAPL_Package0_PKG"), Some(0));
        assert_eq!(windows_package("RAPL_Package1_PKG#1"), Some(1));
        assert_eq!(windows_package("RAPL_Package0_Core3_CORE"), None);
        assert_eq!(windows_package("RAPL_Package0_DRAM"), None);
        let energy = vec![
            ("RAPL_Package0_Core0_CORE".to_string(), 5_000_000_000),
            ("RAPL_Package0_PKG".to_string(), 107_488_657_558_333),
            ("RAPL_Package0_PKG#1".to_string(), 1),
            ("RAPL_Package1_PKG".to_string(), 1_000_000_000_000),
        ];
        let time = vec![("RAPL_Package0_PKG".to_string(), 8_293_096), ("RAPL_Package0_PKG#1".to_string(), 1), ("RAPL_Package1_PKG".to_string(), 8_293_100)];
        let got = windows_readings(&energy, &time);
        assert_eq!(got.iter().map(|r| r.package).collect::<Vec<_>>(), [0, 1]);
        assert!((got[0].joules - 386_959.17).abs() < 0.01, "{}", got[0].joules);
        assert_eq!(got[0].secs, 8293.096);
        // One watt-hour is 3600 J.
        assert!((1e12 * JOULES_PER_PWH - 3600.0).abs() < 1e-9);
    }

    #[test]
    fn powercap_names_pick_the_package_zones() {
        assert_eq!(powercap_package("package-0\n"), Some(0));
        assert_eq!(powercap_package("package-1"), Some(1));
        assert_eq!(powercap_package("psys"), None);
        assert_eq!(powercap_package("core"), None);
        assert_eq!(parse_microjoules("262143328850\n"), Some(262_143.328_85));
        assert_eq!(parse_microjoules(""), None);
        assert!(is_top_zone("intel-rapl:0") && is_top_zone("intel-rapl:12"));
        assert!(!is_top_zone("intel-rapl:0:0") && !is_top_zone("intel-rapl") && !is_top_zone("intel-rapl-mmio:0") && !is_top_zone("intel-rapl:"));
    }

    /// A powercap tree like the kernel's (directory names with `:` cannot be made on Windows).
    #[cfg(unix)]
    #[test]
    fn powercap_zones_from_a_sysfs_tree() {
        let root = std::env::temp_dir().join(format!("tmop-powercap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let zone = |dir: &str, files: &[(&str, &str)]| {
            let d = root.join(dir);
            std::fs::create_dir_all(&d).unwrap();
            for (f, v) in files {
                std::fs::write(d.join(f), v).unwrap();
            }
        };
        zone("intel-rapl", &[]);
        zone("intel-rapl:0", &[("name", "package-0\n"), ("energy_uj", "1000000\n"), ("max_energy_range_uj", "262143328850\n")]);
        zone("intel-rapl:0:0", &[("name", "core\n"), ("energy_uj", "5\n")]);
        zone("intel-rapl:1", &[("name", "psys\n"), ("energy_uj", "7\n")]);
        // Root-only counter, as since CVE-2020-8694: an unreadable (here: missing) file.
        zone("intel-rapl:2", &[("name", "package-1\n")]);
        zone("intel-rapl-mmio:0", &[("name", "package-0\n"), ("energy_uj", "9\n")]);
        let zones = powercap_zones(&root);
        assert_eq!(zones.len(), 1, "{zones:?}");
        assert_eq!((zones[0].package, zones[0].range), (0, Some(262_143.328_85)));
        let got = powercap_readings(&zones, 4.0);
        assert_eq!(got, [EnergyReading { package: 0, joules: 1.0, secs: 4.0, range: Some(262_143.328_85) }]);
        assert!(powercap_zones(&root.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
