//! Pure parsers behind the Linux (sysfs, power-profiles-daemon) and macOS (`pmset`, `ioreg`)
//! power readers and the Windows battery health (tested on every host).

use super::{describe, Battery, PolicyRow};
use crate::pro::sysfmt::Plist;

/// A sysfs directory: attribute file name to its trimmed content.
pub type Attr<'a> = &'a dyn Fn(&str) -> Option<String>;

/// One `/sys/class/power_supply/<name>` as read through `attr` (file name to trimmed content).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Supply {
    /// "Mains", "USB", "Battery", ...
    pub kind: String,
    pub online: Option<bool>,
    pub battery: Option<Battery>,
}

/// Reads a supply. Batteries of devices (`scope` = Device: mice, headsets) are skipped.
pub fn supply(attr: Attr) -> Supply {
    let kind = attr("type").unwrap_or_default();
    let num = |k: &str| attr(k).and_then(|v| v.trim().parse::<i64>().ok());
    let mut s = Supply { online: num("online").map(|v| v == 1), ..Default::default() };
    if kind == "Battery" && attr("scope").is_none_or(|s| s != "Device") && attr("present").is_none_or(|p| p == "1") {
        // energy_* in µWh and power_now in µW, or charge_* in µAh and current_now in µA (times µV).
        // Charges become energies at the design voltage where the driver gives one (as upower
        // does), else at the present voltage; one voltage for all of them keeps full against
        // design a true ratio. The power uses the present voltage.
        let positive = |k: &str| num(k).filter(|v| *v > 0);
        let volts = positive("voltage_now").map(|v| v as f64 / 1e6);
        let cap_volts = positive("voltage_min_design").map(|v| v as f64 / 1e6).or(volts);
        let wh = |e: &str, c: &str| num(e).map(|v| v as f64 / 1e6).or_else(|| Some(num(c)? as f64 / 1e6 * cap_volts?));
        let now = wh("energy_now", "charge_now");
        let full = wh("energy_full", "charge_full");
        // A design capacity of 0 is a driver that does not know it.
        let design = positive("energy_full_design").map(|v| v as f64 / 1e6).or_else(|| Some(positive("charge_full_design")? as f64 / 1e6 * cap_volts?));
        // Many laptops report cycle_count as 0 (or not at all) because the firmware does not
        // count cycles; 0 is treated as unknown rather than as a new battery.
        let cycles = positive("cycle_count").map(|c| c as u32);
        let watts = num("power_now").map(|v| v.unsigned_abs() as f64 / 1e6).or_else(|| Some(num("current_now")?.unsigned_abs() as f64 / 1e6 * volts?));
        let status = attr("status").unwrap_or_default();
        let charging = status == "Charging";
        // The capacity, else the charge from the energies, as `charge_percent` reads a percent.
        let percent = match num("capacity") {
            Some(c) => charge_percent(c),
            None => now.zip(full.filter(|f| *f > 0.0)).and_then(|(n, f)| charge_percent((n / f * 100.0).round() as i64)),
        };
        let mw = watts.map(|w| (w * 1000.0).round() as i32);
        let rate_mw = match status.as_str() {
            "Charging" => mw,
            "Discharging" => mw.map(|m| -m),
            // The status says no energy flows: a rate of 0 the system reported.
            "Full" | "Not charging" => Some(0),
            _ => None,
        };
        let seconds_left = num("time_to_empty_now").filter(|s| *s > 0).map(|s| s as u32).or_else(|| match (status.as_str(), now, watts) {
            ("Discharging", Some(e), Some(w)) if w > 0.05 => Some((e / w * 3600.0) as u32),
            _ => None,
        });
        s.battery = Some(Battery {
            percent,
            charging,
            rate_mw,
            remaining_mwh: now.map(|e| (e * 1000.0) as u32),
            full_mwh: full.map(|e| (e * 1000.0) as u32).filter(|f| *f > 0),
            seconds_left,
            design_mwh: design.map(|e| (e * 1000.0) as u32).filter(|d| *d > 0),
            cycles,
            relative_health: None,
        });
    }
    s.kind = kind;
    s
}

/// The most a fuel gauge may report over 100 % and still be read as full.
pub const CHARGE_OVERSHOOT: i64 = 110;

/// A battery charge in percent as a system reports it (#243, rule 49): 0-100 as it is; a little
/// over 100 (up to [`CHARGE_OVERSHOOT`]: a fuel gauge just past the full charge it learned, which
/// upower shows as 100 % and the energy figures give anyway) is 100; anything else (Windows' 255
/// for "unknown", a negative or far-off value) is no reading.
pub fn charge_percent(v: i64) -> Option<u8> {
    match v {
        0..=100 => u8::try_from(v).ok(),
        101..=CHARGE_OVERSHOOT => Some(100),
        _ => None,
    }
}

/// The AC state and the combined battery of all supplies.
pub fn combine(supplies: &[Supply]) -> (Option<bool>, Option<Battery>) {
    let batteries: Vec<&Battery> = supplies.iter().filter_map(|s| s.battery.as_ref()).collect();
    let mains: Vec<bool> = supplies.iter().filter(|s| matches!(s.kind.as_str(), "Mains" | "USB" | "USB_C" | "USB_PD")).filter_map(|s| s.online).collect();
    let mut ac = if mains.is_empty() { None } else { Some(mains.iter().any(|o| *o)) };
    let battery = match batteries.as_slice() {
        [] => None,
        [one] => Some((*one).clone()),
        many => {
            // A sum only when every battery has the figure: a partial sum would pass for the
            // whole (#243, rule 49).
            let all = |f: fn(&Battery) -> Option<u32>| many.iter().map(|b| f(b)).sum::<Option<u32>>();
            let (full, now) = (all(|b| b.full_mwh), all(|b| b.remaining_mwh));
            let percent = match (now, full) {
                (Some(n), Some(f)) if f > 0 => Some((n as u64 * 100 / f as u64).min(100) as u8),
                _ => many.iter().map(|b| b.charge().value()).sum::<Option<u32>>().map(|s| (s / many.len() as u32) as u8),
            };
            let rate_mw: Option<i32> = many.iter().map(|b| b.rate_mw).sum();
            Some(Battery {
                percent,
                charging: many.iter().any(|b| b.charging),
                rate_mw,
                remaining_mwh: now,
                full_mwh: full,
                // All the energy at the combined rate, only when every battery gives both: a sum
                // of the times some batteries give would pass for the whole (one discharging
                // while the other waits has no time of its own; rule 49).
                seconds_left: match (now, rate_mw) {
                    (Some(e), Some(r)) if r < -50 => u32::try_from(u64::from(e) * 3600 / u64::from(r.unsigned_abs())).ok(),
                    _ => None,
                },
                // Design capacities are summed like the full charges, but only when every
                // battery reports one (a partial sum would understate the design and inflate
                // the health). No single cycle count describes several batteries: none is shown.
                design_mwh: many.iter().map(|b| b.design_mwh).sum(),
                cycles: None,
                relative_health: None,
            })
        }
    };
    if ac.is_none() {
        if let Some(b) = &battery {
            ac = if b.rate_mw.is_some_and(|r| r < 0) { Some(false) } else if b.charging { Some(true) } else { None };
        }
    }
    (ac, battery)
}

/// `powerprofilesctl list`: (profile, active), the active one marked with `*`.
pub fn parse_profiles(text: &str) -> Vec<(String, bool)> {
    text.lines()
        .filter_map(|l| {
            let active = l.starts_with('*');
            let name = l.trim_start_matches('*').trim().strip_suffix(':')?;
            (!name.is_empty() && !l.starts_with("    ") && !l.starts_with('\t') && !name.contains(' ')).then(|| (name.to_string(), active))
        })
        .collect()
}

/// `"power-saver"` to `"Power saver"`, `"low-power"` to `"Low power"`.
pub fn profile_title(id: &str) -> String {
    let words = id.replace(['-', '_'], " ");
    let mut c = words.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// kHz (cpufreq) as GHz text.
pub fn khz_text(khz: &str) -> Option<String> {
    khz.trim().parse::<u64>().ok().filter(|k| *k > 0).map(|k| format!("{:.2} GHz", k as f64 / 1e6))
}

/// The cpufreq policy rows from `/sys/devices/system/cpu/cpufreq` (paths relative to it). The
/// governors of all policies are listed when they differ. No AC/DC split on Linux: `dc` is empty.
pub fn cpufreq_policy(policies: &[Attr], global: Attr) -> Vec<PolicyRow> {
    let mut rows = Vec::new();
    let mut row = |name: &'static str, v: String| {
        if !v.is_empty() {
            rows.push(PolicyRow { name, ac: v, dc: String::new() });
        }
    };
    let all = |k: &str| {
        let mut vals: Vec<String> = Vec::new();
        for p in policies {
            if let Some(v) = p(k).filter(|v| !v.is_empty()) {
                if !vals.contains(&v) {
                    vals.push(v);
                }
            }
        }
        vals.join(", ")
    };
    let first = |k: &str| policies.iter().find_map(|p| p(k)).unwrap_or_default();
    row("Scaling driver", all("scaling_driver"));
    row("Governor", all("scaling_governor"));
    row("Minimum frequency", khz_text(&first("scaling_min_freq")).unwrap_or_default());
    row("Maximum frequency", khz_text(&first("scaling_max_freq")).unwrap_or_default());
    row("Energy performance preference", all("energy_performance_preference"));
    let boost = global("boost").map(|b| b == "1").or_else(|| global("../intel_pstate/no_turbo").map(|n| n == "0"));
    row("Performance boost", boost.map(|b| if b { "Enabled" } else { "Disabled" }.to_string()).unwrap_or_default());
    rows
}

/// Battery state from `pmset -g batt`, and whether power comes from AC.
pub fn parse_pmset_batt(text: &str) -> (Option<bool>, Option<Battery>) {
    let ac = text.lines().find_map(|l| l.split_once("drawing from '")).map(|(_, r)| r.starts_with("AC"));
    let line = text.lines().find(|l| l.contains("InternalBattery") || (l.contains('%') && l.contains(';')));
    let Some(line) = line else { return (ac, None) };
    let parts: Vec<&str> = line.split(['\t', ';']).map(str::trim).collect();
    // A charge pmset leaves out, or one `charge_percent` does not take, is no reading; the battery
    // is still there (#243, rule 49).
    let percent = parts.iter().find_map(|p| p.strip_suffix('%').and_then(|n| n.rsplit(' ').next()?.parse::<u32>().ok()));
    if percent.is_none() && !line.contains("InternalBattery") {
        return (ac, None);
    }
    let percent = percent.and_then(|p| charge_percent(i64::from(p)));
    let state = parts.iter().find(|p| ["charging", "discharging", "charged", "finishing charge", "AC attached"].iter().any(|s| p.starts_with(s))).copied().unwrap_or("");
    let left = parts.iter().find_map(|p| {
        let t = p.split_whitespace().next()?;
        let (h, m) = t.split_once(':')?;
        let secs = h.parse::<u32>().ok()? * 3600 + m.parse::<u32>().ok()? * 60;
        p.contains("remaining").then_some(secs)
    });
    let charging = state.starts_with("charging") || state.starts_with("finishing");
    let battery = Battery { percent, charging, seconds_left: left.filter(|s| *s > 0 && !charging), ..Default::default() };
    (ac, Some(battery))
}

/// Rate, remaining and full charge from `ioreg -rn AppleSmartBattery -a` (an array of dicts):
/// `(rate_mw, remaining_mwh, full_mwh)`, each `None` when not reported (#243, rule 49); the rate
/// is negative while discharging. All need the present `Voltage`.
pub fn ioreg_battery(p: &Plist) -> (Option<i32>, Option<u32>, Option<u32>) {
    let b = p.array().first().unwrap_or(p);
    let get = |k: &str| b.get(k).and_then(Plist::int);
    let Some(v) = get("Voltage").filter(|mv| *mv > 0).map(|mv| mv as f64 / 1000.0) else { return (None, None, None) };
    let rate = get("InstantAmperage").or_else(|| get("Amperage")).map(|amps| (amps as f64 * v).round() as i32);
    let now = get("AppleRawCurrentCapacity").or_else(|| get("CurrentCapacity")).map(|c| (c as f64 * v) as u32);
    let full = get("AppleRawMaxCapacity").or_else(|| get("MaxCapacity")).map(|c| (c as f64 * v) as u32).filter(|f| *f > 0);
    (rate, now, full)
}

/// Design capacity (mWh) and cycle count from the same `ioreg` output, each `None` when not
/// reported. The design is converted at the present `Voltage`, like the full charge of
/// [`ioreg_battery`], so the two give a true ratio. It is left out when the full charge that
/// [`ioreg_battery`] pairs it with is not in mAh: on Apple Silicon `MaxCapacity` is a percentage,
/// so without `AppleRawMaxCapacity` a `MaxCapacity` of 100 or less beside a larger design is not
/// a capacity. A `CycleCount` of 0 counts as unknown, as on the other systems.
pub fn ioreg_health(p: &Plist) -> (Option<u32>, Option<u32>) {
    let b = p.array().first().unwrap_or(p);
    let positive = |d: &Plist, k: &str| d.get(k).and_then(Plist::int).filter(|v| *v > 0);
    let cycles = positive(b, "CycleCount").or_else(|| b.get("BatteryData").and_then(|d| positive(d, "CycleCount"))).and_then(|c| u32::try_from(c).ok());
    let design_mah = positive(b, "DesignCapacity").or_else(|| b.get("BatteryData").and_then(|d| positive(d, "DesignCapacity")));
    let full_is_mah = match (positive(b, "AppleRawMaxCapacity"), positive(b, "MaxCapacity"), design_mah) {
        (Some(_), _, _) => true,
        (None, Some(max), Some(design)) => !(max <= 100 && design > 100),
        _ => false,
    };
    let design = match (design_mah, positive(b, "Voltage")) {
        (Some(mah), Some(mv)) if full_is_mah => u32::try_from(mah * mv / 1000).ok().filter(|d| *d > 0),
        _ => None,
    };
    (design, cycles)
}

/// One battery's `BATTERY_INFORMATION` from the Windows battery driver, the fields health needs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    /// `BATTERY_CAPACITY_RELATIVE`: the capacities are in the driver's own units, not mWh.
    pub relative: bool,
    pub designed: u32,
    pub full_charged: u32,
    /// 0 when the battery does not count cycles.
    pub cycles: u32,
}

/// The health facts of all of the Windows batteries together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellHealth {
    /// Summed design and full-charge capacities in mWh, both or neither.
    pub capacities: Option<(u32, u32)>,
    /// Health in percent when the capacities are relative (no mWh to show).
    pub relative_health: Option<u32>,
    pub cycles: Option<u32>,
}

/// The Windows battery driver's "unknown" for a capacity (`BATTERY_UNKNOWN_CAPACITY`, 0xFFFFFFFF;
/// the Windows reader checks at compile time that it matches). Defined here because this module
/// builds on every system. Also treated as unknown for `CycleCount`.
pub const BATTERY_UNKNOWN: u32 = u32::MAX;

/// A driver value that means something: neither 0 nor [`BATTERY_UNKNOWN`].
fn known(v: u32) -> Option<u32> {
    (v != 0 && v != BATTERY_UNKNOWN).then_some(v)
}

/// Several batteries are summed (as the system's composite battery does). Each must report a
/// design and a full charge (0 and [`BATTERY_UNKNOWN`] are unknown), and all in the same kind of
/// unit, else nothing is known; a sum that does not fit is unknown too, never a clamped value.
/// A cycle count is kept only for a single battery that counts cycles.
pub fn cell_health(cells: &[Cell]) -> CellHealth {
    let mut h = CellHealth { cycles: match cells {
        [one] => known(one.cycles),
        _ => None,
    }, ..Default::default() };
    let sum = |f: fn(&Cell) -> u32| cells.iter().try_fold(0u32, |acc, c| acc.checked_add(known(f(c))?)).and_then(known);
    let (Some(design), Some(full)) = (sum(|c| c.designed), sum(|c| c.full_charged)) else { return h };
    if cells.iter().all(|c| !c.relative) {
        h.capacities = Some((design, full));
    } else if cells.iter().all(|c| c.relative) {
        h.relative_health = super::health_percent(full, design);
    }
    h
}

/// Puts the Windows health facts into the battery. The driver's full-charge capacity replaces
/// the one of `SystemBatteryState` so that full and design come from the same source.
pub fn apply_cells(b: &mut Battery, h: &CellHealth) {
    if let Some((design, full)) = h.capacities {
        b.design_mwh = Some(design);
        b.full_mwh = Some(full);
    }
    b.relative_health = h.relative_health;
    b.cycles = h.cycles;
}

/// `GetSystemPowerStatus`'s battery fields.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WinStatus {
    pub battery_flag: u8,
    pub life_percent: u8,
    pub life_time: u32,
}

/// `CallNtPowerInformation(SystemBatteryState)`'s fields, when the call succeeded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WinState {
    pub charging: bool,
    pub max_capacity: u32,
    pub remaining_capacity: u32,
    pub rate: u32,
}

/// `BATTERY_UNKNOWN_RATE` (0x80000000) as `SystemBatteryState` gives it.
pub const BATTERY_UNKNOWN_RATE: u32 = 0x8000_0000;

/// The Windows battery from the two calls, `None` without a system battery (`BatteryFlag` 128 no
/// battery, 255 unknown). Each of the system's "unknown" values is no reading (#243, rule 49):
/// a `BatteryLifePercent` of 255 (or anything else [`charge_percent`] does not take), a rate of [`BATTERY_UNKNOWN_RATE`], a
/// capacity of [`BATTERY_UNKNOWN`] (or 0 for the full charge), a `BatteryLifeTime` of
/// 0xFFFFFFFF; without `SystemBatteryState` the rate and capacities are none and charging comes
/// from `BatteryFlag` (8). A rate of 0 is the system's own figure and stays 0.
pub fn windows_battery(st: WinStatus, state: Option<WinState>) -> Option<Battery> {
    if st.battery_flag == 128 || st.battery_flag == 255 {
        return None;
    }
    let cap = |v: u32| (v != BATTERY_UNKNOWN).then_some(v);
    Some(Battery {
        percent: charge_percent(i64::from(st.life_percent)),
        charging: state.map_or(st.battery_flag & 8 != 0, |s| s.charging),
        rate_mw: state.and_then(|s| (s.rate != BATTERY_UNKNOWN_RATE).then_some(s.rate as i32)),
        remaining_mwh: state.and_then(|s| cap(s.remaining_capacity)),
        full_mwh: state.and_then(|s| cap(s.max_capacity).filter(|m| *m > 0)),
        seconds_left: (st.life_time != u32::MAX).then_some(st.life_time),
        ..Default::default()
    })
}

/// `pmset -g custom`: the settings per source, ("AC Power" | "Battery Power" | "UPS Power", pairs).
pub fn parse_pmset_custom(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some(src) = line.trim().strip_suffix(':') {
                out.push((src.to_string(), Vec::new()));
            }
            continue;
        }
        let mut it = line.split_whitespace();
        if let (Some(k), Some(v), Some(cur)) = (it.next(), it.next(), out.last_mut()) {
            cur.1.push((k.to_string(), v.to_string()));
        }
    }
    out
}

/// The `pmset` settings shown as policy rows, AC and battery side by side.
pub fn pmset_policy(custom: &[(String, Vec<(String, String)>)]) -> Vec<PolicyRow> {
    const ROWS: [(&str, &str, &str); 6] = [
        ("Sleep after", "sleep", "min"),
        ("Display sleep after", "displaysleep", "min"),
        ("Disk sleep after", "disksleep", "min"),
        ("Low Power Mode", "lowpowermode", "flag"),
        ("Power Nap", "powernap", "flag"),
        ("Wake for network access", "womp", "flag"),
    ];
    let value = |src: &str, key: &str, kind: &str| -> String {
        let Some(v) = custom.iter().find(|c| c.0.starts_with(src)).and_then(|c| c.1.iter().find(|(k, _)| k == key)).map(|(_, v)| v.as_str()) else { return String::new() };
        match (kind, v.parse::<u32>()) {
            ("min", Ok(m)) => describe("sleep", m * 60),
            ("flag", Ok(f)) => if f == 0 { "Off" } else { "On" }.into(),
            _ => v.to_string(),
        }
    };
    let has_battery = custom.iter().any(|c| c.0.starts_with("Battery"));
    ROWS.iter()
        .filter_map(|(name, key, kind)| {
            let ac = value("AC", key, kind);
            let dc = value("Battery", key, kind);
            if ac.is_empty() && dc.is_empty() {
                return None;
            }
            let dash = |s: String| if s.is_empty() { crate::metrics::reading::NONE_TEXT.to_string() } else { s };
            Some(PolicyRow { name, ac: dash(ac), dc: if has_battery { dash(dc) } else { String::new() } })
        })
        .collect()
}

/// The `lowpowermode` (or `powermode`) value in effect, from `pmset -g`.
pub fn pmset_low_power(text: &str) -> Option<bool> {
    text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        match (it.next(), it.next()) {
            (Some("lowpowermode"), Some(v)) => Some(v != "0"),
            (Some("powermode"), Some(v)) => Some(v == "1"),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pro::sysfmt::parse_plist_xml;
    use std::collections::HashMap;

    fn sysfs(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k: &str| m.get(k).cloned()
    }

    #[test]
    fn sysfs_batteries() {
        // Energy-reporting battery, discharging at 12.5 W.
        let bat0 = supply(&sysfs(&[("type", "Battery"), ("status", "Discharging"), ("present", "1"), ("capacity", "80"), ("energy_now", "40000000"), ("energy_full", "50000000"), ("power_now", "12500000")]));
        let b = bat0.battery.clone().unwrap();
        assert_eq!((b.percent, b.charging, b.rate_mw, b.remaining_mwh, b.full_mwh), (Some(80), false, Some(-12_500), Some(40_000), Some(50_000)));
        assert_eq!(b.seconds_left, Some(11_520));
        // Charge-reporting battery, charging at 2 A x 12 V.
        let bat1 = supply(&sysfs(&[("type", "Battery"), ("status", "Charging"), ("charge_now", "2000000"), ("charge_full", "4000000"), ("current_now", "2000000"), ("voltage_now", "12000000")]));
        let b1 = bat1.battery.clone().unwrap();
        assert_eq!((b1.percent, b1.charging, b1.rate_mw, b1.remaining_mwh, b1.full_mwh, b1.seconds_left), (Some(50), true, Some(24_000), Some(24_000), Some(48_000), None));
        let mouse = supply(&sysfs(&[("type", "Battery"), ("scope", "Device"), ("capacity", "20")]));
        assert!(mouse.battery.is_none());
        let ac = supply(&sysfs(&[("type", "Mains"), ("online", "1")]));
        assert_eq!((ac.kind.as_str(), ac.online), ("Mains", Some(true)));

        assert_eq!(combine(&[]), (None, None));
        let (on_ac, one) = combine(&[ac.clone(), bat0.clone()]);
        assert_eq!((on_ac, one.map(|b| b.percent)), (Some(true), Some(Some(80))));
        let (on_ac, both) = combine(&[bat0, bat1, mouse]);
        let both = both.unwrap();
        assert_eq!((on_ac, both.full_mwh, both.remaining_mwh, both.percent, both.rate_mw), (Some(true), Some(98_000), Some(64_000), Some(65), Some(11_500)));
    }

    #[test]
    fn sysfs_health() {
        // A ThinkPad-style energy battery (µWh), worn to 86.7%, 312 cycles.
        let t14 = [
            ("type", "Battery"),
            ("status", "Discharging"),
            ("present", "1"),
            ("technology", "Li-poly"),
            ("cycle_count", "312"),
            ("voltage_min_design", "11580000"),
            ("voltage_now", "12110000"),
            ("power_now", "6510000"),
            ("energy_full_design", "47520000"),
            ("energy_full", "41210000"),
            ("energy_now", "30120000"),
            ("capacity", "73"),
        ];
        let b = supply(&sysfs(&t14)).battery.unwrap();
        assert_eq!((b.design_mwh, b.full_mwh, b.cycles, b.health()), (Some(47_520), Some(41_210), Some(312), Some(87)));
        // Firmware that does not count cycles reports 0: unknown, not a new battery.
        let mut no_cycles = t14.to_vec();
        no_cycles[4] = ("cycle_count", "0");
        assert_eq!(supply(&sysfs(&no_cycles)).battery.unwrap().cycles, None);
        // No design file at all, or a design of 0: health unknown.
        let no_design: Vec<_> = t14.iter().copied().filter(|(k, _)| *k != "energy_full_design" && *k != "cycle_count").collect();
        let b = supply(&sysfs(&no_design)).battery.unwrap();
        assert_eq!((b.design_mwh, b.cycles, b.health()), (None, None, None));
        let mut zero_design = t14.to_vec();
        zero_design[8] = ("energy_full_design", "0");
        assert_eq!(supply(&sysfs(&zero_design)).battery.unwrap().health(), None);

        // A charge battery (µAh), converted at the design voltage for full and design alike, so
        // the health is the charge ratio: 3680 / 4000 mAh = 92%.
        let charge = [
            ("type", "Battery"),
            ("status", "Charging"),
            ("cycle_count", "57"),
            ("voltage_min_design", "7600000"),
            ("voltage_now", "8350000"),
            ("current_now", "1500000"),
            ("charge_full_design", "4000000"),
            ("charge_full", "3680000"),
            ("charge_now", "1840000"),
        ];
        let b = supply(&sysfs(&charge)).battery.unwrap();
        assert_eq!((b.design_mwh, b.full_mwh, b.remaining_mwh, b.rate_mw, b.cycles, b.health()), (Some(30_400), Some(27_968), Some(13_984), Some(12_525), Some(57), Some(92)));
        // Without voltage_min_design the present voltage converts all capacities.
        let b = supply(&sysfs(&charge[..2].iter().chain(&charge[4..]).copied().collect::<Vec<_>>())).battery.unwrap();
        assert_eq!((b.design_mwh, b.full_mwh, b.health()), (Some(33_400), Some(30_728), Some(92)));
        // Without any voltage a charge cannot become an energy: no design, no health.
        let no_volts: Vec<_> = charge.iter().copied().filter(|(k, _)| !k.starts_with("voltage")).collect();
        assert_eq!(supply(&sysfs(&no_volts)).battery.unwrap().health(), None);
        // A new cell above its design is kept as it is.
        let fresh = supply(&sysfs(&[("type", "Battery"), ("energy_full_design", "50000000"), ("energy_full", "52300000"), ("energy_now", "52300000")])).battery.unwrap();
        assert_eq!(fresh.health(), Some(105));

        // Two batteries: capacities summed, no cycle count; one without a design: unknown.
        let a = Supply { kind: "Battery".into(), battery: Some(Battery { full_mwh: Some(20_000), design_mwh: Some(24_000), cycles: Some(100), ..Default::default() }), ..Default::default() };
        let b2 = Supply { kind: "Battery".into(), battery: Some(Battery { full_mwh: Some(22_000), design_mwh: Some(23_000), cycles: Some(80), ..Default::default() }), ..Default::default() };
        let both = combine(&[a.clone(), b2.clone()]).1.unwrap();
        assert_eq!((both.full_mwh, both.design_mwh, both.cycles, both.health()), (Some(42_000), Some(47_000), None, Some(89)));
        let mut c = b2;
        c.battery.as_mut().unwrap().design_mwh = None;
        assert_eq!(combine(&[a.clone(), c]).1.unwrap().design_mwh, None);
        // A single battery keeps its cycles.
        assert_eq!(combine(&[a]).1.unwrap().cycles, Some(100));
    }

    #[test]
    fn windows_cells() {
        let worn = Cell { relative: false, designed: 57_000, full_charged: 49_420, cycles: 0 };
        assert_eq!(cell_health(&[worn]), CellHealth { capacities: Some((57_000, 49_420)), relative_health: None, cycles: None });
        assert_eq!(cell_health(&[Cell { cycles: 245, ..worn }]).cycles, Some(245));
        // Two batteries (ThinkPad internal + bay): summed, no cycle count.
        let bay = Cell { relative: false, designed: 23_200, full_charged: 20_010, cycles: 30 };
        assert_eq!(cell_health(&[Cell { cycles: 245, ..worn }, bay]), CellHealth { capacities: Some((80_200, 69_430)), relative_health: None, cycles: None });
        // A battery with an unknown design spoils the sum.
        assert_eq!(cell_health(&[worn, Cell { designed: 0, ..bay }]).capacities, None);
        assert_eq!(cell_health(&[Cell { full_charged: 0, ..worn }]).capacities, None);
        // Relative capacities (some UPS and tablet drivers): the percent only.
        let rel = Cell { relative: true, designed: 100, full_charged: 91, cycles: 0 };
        assert_eq!(cell_health(&[rel]), CellHealth { capacities: None, relative_health: Some(91), cycles: None });
        // Mixed units cannot be added up.
        assert_eq!(cell_health(&[rel, worn]), CellHealth::default());
        assert_eq!(cell_health(&[]), CellHealth::default());

        // BATTERY_UNKNOWN_CAPACITY (0xFFFFFFFF) is unknown like 0: no tile, never millions of Wh.
        let unknown = BATTERY_UNKNOWN;
        assert_eq!(cell_health(&[Cell { designed: unknown, ..worn }]).capacities, None);
        assert_eq!(cell_health(&[Cell { full_charged: unknown, ..worn }]).capacities, None);
        assert_eq!(cell_health(&[Cell { designed: unknown, full_charged: unknown, ..worn }]), CellHealth::default());
        assert_eq!(cell_health(&[Cell { relative: true, designed: unknown, ..rel }]).relative_health, None);
        assert_eq!(cell_health(&[Cell { cycles: unknown, ..worn }]).cycles, None);
        // One of two batteries unknown spoils the sum.
        assert_eq!(cell_health(&[worn, Cell { designed: unknown, ..bay }]), CellHealth::default());
        assert_eq!(cell_health(&[worn, Cell { full_charged: unknown, ..bay }]), CellHealth::default());
        // A sum that does not fit in u32 (or lands on the sentinel) is unknown, not clamped.
        let huge = Cell { relative: false, designed: 3_000_000_000, full_charged: 2_900_000_000, cycles: 0 };
        assert_eq!(cell_health(&[huge, huge]), CellHealth::default());
        let edge = Cell { relative: false, designed: u32::MAX - 10, full_charged: 10, cycles: 0 };
        assert_eq!(cell_health(&[edge, Cell { designed: 10, ..edge }]).capacities, None);
        let mut b = Battery { percent: Some(60), full_mwh: Some(49_000), ..Default::default() };
        apply_cells(&mut b, &cell_health(&[Cell { designed: unknown, cycles: unknown, ..worn }]));
        assert_eq!((b.full_mwh, b.design_mwh, b.cycles, b.health()), (Some(49_000), None, None, None));

        // Applied to the battery: the driver's full charge replaces SystemBatteryState's.
        let mut b = Battery { percent: Some(60), full_mwh: Some(49_000), ..Default::default() };
        apply_cells(&mut b, &cell_health(&[Cell { cycles: 245, ..worn }]));
        assert_eq!((b.full_mwh, b.design_mwh, b.cycles, b.health()), (Some(49_420), Some(57_000), Some(245), Some(87)));
        let mut b = Battery { percent: Some(60), full_mwh: Some(49_000), ..Default::default() };
        apply_cells(&mut b, &cell_health(&[rel]));
        assert_eq!((b.full_mwh, b.design_mwh, b.health()), (Some(49_000), None, Some(91)));
        let mut b = Battery { percent: Some(60), full_mwh: Some(49_000), ..Default::default() };
        apply_cells(&mut b, &CellHealth::default());
        assert_eq!((b.full_mwh, b.health()), (Some(49_000), None));
    }

    /// Each "unknown" a system gives for a battery figure is no reading, never 0 or 100 (#243,
    /// rule 49); a 0 the system reported stays 0.
    #[test]
    fn unknown_battery_figures_are_no_reading() {
        // Windows: BatteryLifePercent 255, BATTERY_UNKNOWN_RATE, unknown capacities.
        let st = WinStatus { battery_flag: 1, life_percent: 255, life_time: u32::MAX };
        let state = WinState { charging: false, max_capacity: BATTERY_UNKNOWN, remaining_capacity: BATTERY_UNKNOWN, rate: BATTERY_UNKNOWN_RATE };
        let b = windows_battery(st, Some(state)).unwrap();
        assert_eq!((b.percent, b.rate_mw, b.remaining_mwh, b.full_mwh, b.seconds_left), (None, None, None, None, None));
        assert_eq!(b.charge().value(), None);
        // A full charge of 0 is a driver that does not know it; a rate of 0 is the system's own.
        let b = windows_battery(WinStatus { life_percent: 120, ..st }, Some(WinState { max_capacity: 0, remaining_capacity: 0, rate: 0, ..state })).unwrap();
        assert_eq!((b.percent, b.rate_mw, b.remaining_mwh, b.full_mwh), (None, Some(0), Some(0), None));
        // A gauge just past its learned full reads 100, on every system alike.
        assert_eq!(windows_battery(WinStatus { life_percent: 101, ..st }, None).unwrap().percent, Some(100));
        assert_eq!([-1, 0, 100, 101, 110, 111, 255].map(charge_percent), [None, Some(0), Some(100), Some(100), Some(100), None, None]);
        // Discharging at 9.2 W, 0x...: the rate is signed.
        let b = windows_battery(WinStatus { life_percent: 64, life_time: 5400, ..st }, Some(WinState { rate: (-9200i32) as u32, max_capacity: 50_000, remaining_capacity: 32_000, ..state })).unwrap();
        assert_eq!((b.percent, b.rate_mw, b.remaining_mwh, b.full_mwh, b.seconds_left), (Some(64), Some(-9200), Some(32_000), Some(50_000), Some(5400)));
        // SystemBatteryState failed: no rate or capacities, charging from BatteryFlag (8).
        let b = windows_battery(WinStatus { battery_flag: 8, life_percent: 40, life_time: u32::MAX }, None).unwrap();
        assert_eq!((b.percent, b.charging, b.rate_mw, b.full_mwh), (Some(40), true, None, None));
        // No system battery (128) or an unknown state (255): no battery at all.
        assert_eq!(windows_battery(WinStatus { battery_flag: 128, ..st }, None), None);
        assert_eq!(windows_battery(WinStatus { battery_flag: 255, ..st }, Some(state)), None);

        // Linux: a battery without power_now/current_now, energy_* and capacity.
        let bare = supply(&sysfs(&[("type", "Battery"), ("status", "Discharging"), ("present", "1")])).battery.unwrap();
        assert_eq!((bare.percent, bare.rate_mw, bare.remaining_mwh, bare.full_mwh, bare.seconds_left), (None, None, None, None, None));
        // A capacity far out of 0-100 is no reading, one just over 100 (as some ThinkPads report
        // after calibration) is full, as from the energies; "Full" or "Not charging" is a rate of 0.
        let odd = supply(&sysfs(&[("type", "Battery"), ("status", "Full"), ("capacity", "255")])).battery.unwrap();
        assert_eq!((odd.percent, odd.rate_mw), (None, Some(0)));
        let over = supply(&sysfs(&[("type", "Battery"), ("status", "Full"), ("capacity", "103")])).battery.unwrap();
        assert_eq!(over.percent, Some(100));
        let over = supply(&sysfs(&[("type", "Battery"), ("status", "Full"), ("energy_now", "51000000"), ("energy_full", "50000000")])).battery.unwrap();
        assert_eq!(over.percent, Some(100));
        let unknown = supply(&sysfs(&[("type", "Battery"), ("status", "Unknown"), ("capacity", "50"), ("power_now", "0")])).battery.unwrap();
        assert_eq!((unknown.percent, unknown.rate_mw), (Some(50), None));
        // A second battery without a rate or capacities: the sums are none, not partial.
        let full = supply(&sysfs(&[("type", "Battery"), ("status", "Discharging"), ("capacity", "80"), ("energy_now", "40000000"), ("energy_full", "50000000"), ("power_now", "12500000")]));
        let (_, both) = combine(&[full.clone(), Supply { kind: "Battery".into(), battery: Some(bare.clone()), ..Default::default() }]);
        let both = both.unwrap();
        // Nor is the time left the first battery's alone (it was before).
        assert_eq!((both.percent, both.rate_mw, both.remaining_mwh, both.full_mwh, both.seconds_left), (None, None, None, None, None));
        // The other battery's charge known as a percent only: the average of the percents.
        let (_, both) = combine(&[full.clone(), Supply { kind: "Battery".into(), battery: Some(Battery { percent: Some(40), ..bare }), ..Default::default() }]);
        assert_eq!(both.unwrap().percent, Some(60));
        // One discharging, the second waiting ("Not charging", no time of its own): all the
        // energy at the combined rate, 70 Wh at 12.5 W.
        let waiting = supply(&sysfs(&[("type", "Battery"), ("status", "Not charging"), ("energy_now", "30000000"), ("energy_full", "30000000")]));
        assert_eq!(waiting.battery.as_ref().unwrap().seconds_left, None);
        let both = combine(&[full, waiting]).1.unwrap();
        assert_eq!((both.remaining_mwh, both.rate_mw, both.seconds_left), (Some(70_000), Some(-12_500), Some(20_160)));

        // macOS: a battery line without a charge keeps the battery, without the figure.
        let (ac, b) = parse_pmset_batt("Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t(no estimate) present: true\n");
        assert_eq!((ac, b.map(|b| b.percent)), (Some(false), Some(None)));
        let (_, b) = parse_pmset_batt("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t140%; charging; present: true\n");
        assert_eq!(b.map(|b| b.percent), Some(None));
        // ioreg without an amperage: no rate (it was 0 before).
        let no_amps = smart_battery(&[("AppleRawCurrentCapacity", "3021"), ("AppleRawMaxCapacity", "4123"), ("Voltage", "12000")]);
        assert_eq!(ioreg_battery(&no_amps), (None, Some(36_252), Some(49_476)));
    }

    #[test]
    fn profiles() {
        let text = "  performance:\n    CpuDriver:\tamd_pstate\n    PlatformDriver:\tplatform_profile\n    Degraded:   no\n\n* balanced:\n    CpuDriver:\tamd_pstate\n\n  power-saver:\n    CpuDriver:\tamd_pstate\n";
        assert_eq!(parse_profiles(text), [("performance".to_string(), false), ("balanced".to_string(), true), ("power-saver".to_string(), false)]);
        assert_eq!(profile_title("power-saver"), "Power saver");
        assert_eq!(profile_title("balanced_performance"), "Balanced performance");
        assert_eq!(khz_text("3800000"), Some("3.80 GHz".into()));
        assert_eq!(khz_text("x"), None);
    }

    #[test]
    fn cpufreq_rows() {
        let p0 = sysfs(&[("scaling_driver", "amd-pstate-epp"), ("scaling_governor", "powersave"), ("scaling_min_freq", "400000"), ("scaling_max_freq", "5083000"), ("energy_performance_preference", "balance_performance")]);
        let p1 = sysfs(&[("scaling_driver", "amd-pstate-epp"), ("scaling_governor", "performance"), ("energy_performance_preference", "balance_performance")]);
        let global = sysfs(&[("boost", "1")]);
        let rows = cpufreq_policy(&[&p0, &p1], &global);
        let get = |n: &str| rows.iter().find(|r| r.name == n).map(|r| r.ac.clone()).unwrap_or_default();
        assert_eq!(get("Governor"), "powersave, performance");
        assert_eq!(get("Scaling driver"), "amd-pstate-epp");
        assert_eq!(get("Maximum frequency"), "5.08 GHz");
        assert_eq!(get("Performance boost"), "Enabled");
        assert!(rows.iter().all(|r| r.dc.is_empty()));
        let intel = cpufreq_policy(&[], &sysfs(&[("../intel_pstate/no_turbo", "1")]));
        assert_eq!((intel.len(), intel[0].ac.as_str()), (1, "Disabled"));
    }

    #[test]
    fn pmset() {
        let batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=4653155)\t85%; discharging; 4:12 remaining present: true\n";
        let (ac, b) = parse_pmset_batt(batt);
        let b = b.unwrap();
        assert_eq!((ac, b.percent, b.charging, b.seconds_left), (Some(false), Some(85), false, Some(4 * 3600 + 12 * 60)));
        let (ac, b) = parse_pmset_batt("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged; 0:00 remaining present: true\n");
        assert_eq!((ac, b.as_ref().map(|b| (b.percent, b.charging, b.seconds_left))), (Some(true), Some((Some(100), false, None))));
        let (ac, b) = parse_pmset_batt("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t42%; charging; (no estimate) present: true\n");
        assert_eq!((ac, b.map(|b| b.charging)), (Some(true), Some(true)));
        assert_eq!(parse_pmset_batt("Now drawing from 'AC Power'\n"), (Some(true), None));

        let custom = "Battery Power:\n Sleep On Power Button 1\n lowpowermode         1\n standby              1\n powernap             0\n sleep                1\n displaysleep         2\nAC Power:\n Sleep On Power Button 1\n lowpowermode         0\n powernap             1\n sleep                0 (sleep prevented by coreaudiod)\n displaysleep         10\n womp                 1\n";
        let parsed = parse_pmset_custom(custom);
        assert_eq!(parsed.len(), 2);
        let rows = pmset_policy(&parsed);
        let get = |n: &str| rows.iter().find(|r| r.name == n).map(|r| (r.ac.clone(), r.dc.clone())).unwrap();
        assert_eq!(get("Sleep after"), ("Never".into(), "1 min".into()));
        assert_eq!(get("Display sleep after"), ("10 min".into(), "2 min".into()));
        assert_eq!(get("Low Power Mode"), ("Off".into(), "On".into()));
        assert_eq!(get("Wake for network access"), ("On".into(), "\u{2014}".into()));
        let desktop = pmset_policy(&parse_pmset_custom("AC Power:\n sleep 0\n"));
        assert_eq!((desktop[0].ac.as_str(), desktop[0].dc.as_str()), ("Never", ""));
        assert_eq!(pmset_low_power("System-wide power settings:\nCurrently in use:\n standby 1\n lowpowermode 1\n"), Some(true));
        assert_eq!(pmset_low_power(" powermode 0\n"), Some(false));
        assert_eq!(pmset_low_power(""), None);
    }

    #[test]
    fn ioreg() {
        let p = parse_plist_xml("<plist><array><dict><key>Voltage</key><integer>12000</integer><key>InstantAmperage</key><integer>18446744073709550616</integer><key>AppleRawCurrentCapacity</key><integer>4000</integer><key>AppleRawMaxCapacity</key><integer>5000</integer></dict></array></plist>").unwrap();
        assert_eq!(ioreg_battery(&p), (Some(-12_000), Some(48_000), Some(60_000)));
        assert_eq!(ioreg_battery(&Plist::Array(vec![])), (None, None, None));
    }

    fn smart_battery(pairs: &[(&str, &str)]) -> Plist {
        let body: String = pairs
            .iter()
            .map(|(k, v)| if v.starts_with('<') { format!("<key>{k}</key>{v}") } else { format!("<key>{k}</key><integer>{v}</integer>") })
            .collect();
        parse_plist_xml(&format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><array><dict>{body}</dict></array></plist>")).unwrap()
    }

    #[test]
    fn ioreg_health_sources() {
        // Apple Silicon (MacBook Air M2): MaxCapacity is a percentage, the mAh are in
        // AppleRawMaxCapacity; DesignCapacity and CycleCount at the top level.
        let m2 = smart_battery(&[
            ("AppleRawCurrentCapacity", "3021"),
            ("AppleRawMaxCapacity", "4123"),
            ("CurrentCapacity", "73"),
            ("MaxCapacity", "100"),
            ("DesignCapacity", "4563"),
            ("CycleCount", "211"),
            ("Voltage", "12571"),
            ("InstantAmperage", "18446744073709550361"),
            ("IsCharging", "<false/>"),
        ]);
        let (rate, _now, full) = ioreg_battery(&m2);
        let (design, cycles) = ioreg_health(&m2);
        assert_eq!((design, cycles), (Some(57_361), Some(211)));
        assert!(rate.is_some_and(|r| r < 0));
        let b = Battery { full_mwh: full, design_mwh: design, ..Default::default() };
        assert_eq!((full, b.health()), (Some(51_830), Some(90)));
        // Intel (MacBook Pro 2019): MaxCapacity is in mAh, no AppleRawMaxCapacity.
        let intel = smart_battery(&[("CurrentCapacity", "4200"), ("MaxCapacity", "5603"), ("DesignCapacity", "6669"), ("CycleCount", "523"), ("Voltage", "12436"), ("Amperage", "0")]);
        let full = ioreg_battery(&intel).2;
        let (design, cycles) = ioreg_health(&intel);
        assert_eq!((design, cycles), (Some(82_935), Some(523)));
        assert_eq!(Battery { full_mwh: full, design_mwh: design, ..Default::default() }.health(), Some(84));
        // Newer macOS keeps DesignCapacity and CycleCount only inside BatteryData.
        let nested = smart_battery(&[
            ("AppleRawMaxCapacity", "4123"),
            ("AppleRawCurrentCapacity", "3021"),
            ("Voltage", "12571"),
            ("BatteryData", "<dict><key>DesignCapacity</key><integer>4563</integer><key>CycleCount</key><integer>12</integer></dict>"),
        ]);
        assert_eq!(ioreg_health(&nested), (Some(57_361), Some(12)));
        // A percentage MaxCapacity without the raw value is no capacity: no design shown.
        let percent_only = smart_battery(&[("CurrentCapacity", "73"), ("MaxCapacity", "100"), ("DesignCapacity", "4563"), ("CycleCount", "211"), ("Voltage", "12571")]);
        assert_eq!(ioreg_health(&percent_only), (None, Some(211)));
        // Zero, negative and missing values: unknown.
        let odd = smart_battery(&[("AppleRawMaxCapacity", "4123"), ("DesignCapacity", "0"), ("CycleCount", "0"), ("Voltage", "12571")]);
        assert_eq!(ioreg_health(&odd), (None, None));
        let no_volts = smart_battery(&[("AppleRawMaxCapacity", "4123"), ("DesignCapacity", "4563"), ("CycleCount", "-1")]);
        assert_eq!(ioreg_health(&no_volts), (None, None));
        assert_eq!(ioreg_health(&Plist::Array(vec![])), (None, None));
    }
}
