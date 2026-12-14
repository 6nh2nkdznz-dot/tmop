//! The text of `TMOP --dump` (#243): a pure function of one sample, its processes, the OS and the
//! backend's [`Sources`], so what it prints can be checked against a fixed sample (the golden test
//! below). `main.rs` takes the two samples and hands the second one here.
//!
//! A value that may be missing is printed through [`Reading::plain`] or [`opt`]: the value, or
//! `n/a` (#110), never 0 and never Rust syntax.

use crate::metrics::drive_temp::DriveTemp;
use crate::metrics::reading::{Reading, NONE_PLAIN};
use crate::metrics::{GpuAdapter, GpuRead, Snapshot, Sources};
use crate::platform::Os;
use crate::pro::power::PowerInfo;
use crate::process::{group, power, ProcessRow};
use std::io::{self, Write};

/// A value that may be absent: the bare value, or `n/a`.
pub fn opt<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| NONE_PLAIN.to_string(), |v| v.to_string())
}

/// `(name, number)` pairs as `name 1.5<unit>, name 2.0<unit>`; `n/a` for none.
fn pairs(v: &[(String, f32)], unit: &str) -> String {
    if v.is_empty() {
        return NONE_PLAIN.to_string();
    }
    v.iter().map(|(k, n)| format!("{k} {n:.1}{unit}")).collect::<Vec<_>>().join(", ")
}

/// One GPU adapter as labelled fields; absent readings are `n/a` (#243, rule 42). Unified memory
/// (Apple Silicon) is printed as such, not as dedicated or shared (rule 43); a held reading or a
/// GPU asleep says so at the end (rule 44).
fn adapter_text(a: &GpuAdapter) -> String {
    let temps = if a.temps.is_empty() { NONE_PLAIN.to_string() } else { a.temps.iter().map(|t| format!("{} {:.1} C ({})", t.kind.label(), t.c, t.source)).collect::<Vec<_>>().join(", ") };
    let memory = if a.unified {
        format!("unified {} bytes", opt(a.shared_used))
    } else {
        format!("dedicated {} / {} bytes  shared {} / {} bytes", opt(a.dedicated_used), opt(a.dedicated_total), opt(a.shared_used), opt(a.shared_total))
    };
    let read = match a.read {
        GpuRead::Now => "",
        GpuRead::HeldTemps => "  read held temps",
        GpuRead::Held => "  read held",
        GpuRead::Asleep => "  read asleep",
    };
    format!(
        "id {}  name {}  utilization {}  engines {}  {memory}  temps {temps}  power {} W  clock {} MHz{read}",
        a.id,
        a.name,
        a.utilization().plain(|v| format!("{v:.1}%")),
        pairs(&a.engines, "%"),
        a.power().plain(|w| format!("{w:.1}")),
        a.clock().plain(|m| m.to_string()),
    )
}

/// A drive's temperature with its other sensors and its own limits; `n/a` for none.
fn drive_temp_text(t: Option<&DriveTemp>) -> String {
    let Some(t) = t else { return NONE_PLAIN.to_string() };
    let sensors = if t.sensors.is_empty() { String::new() } else { format!("  sensors {}", t.sensors.iter().map(|c| format!("{c:.1} C")).collect::<Vec<_>>().join(", ")) };
    format!("{:.1} C{sensors}  warning {}  critical {}  level {:?} ({})", t.c, opt(t.warning_c.map(|c| format!("{c:.0} C"))), opt(t.critical_c.map(|c| format!("{c:.0} C"))), t.level(), t.source)
}

/// A share as the report prints it, right-aligned in `width` characters: "  5.8%", "   n/a".
fn share(r: Reading<f32>, width: usize) -> String {
    format!("{:>width$}", r.plain(|v| format!("{v:.1}%")))
}

/// A rate in whole units as the report prints it: "1024 B/s", or "n/a" without a reading.
fn rate(r: Reading<f64>, unit: &str) -> String {
    r.plain(|v| format!("{v:.0} {unit}"))
}

/// The `Battery` line (#243, rule 49): every figure the system reports, `n/a` for one it does not
/// ("unknown" values included), "none" without a battery. `power` is what
/// [`crate::pro::power::read`] gave. The time left and the health are estimates, marked.
pub fn battery_line(power: &Result<PowerInfo, String>) -> String {
    let info = match power {
        Ok(info) => info,
        Err(e) => return format!("Battery  {NONE_PLAIN} ({e})"),
    };
    let ac = opt(info.ac_online.map(|a| if a { "yes" } else { "no" }));
    let Some(b) = &info.battery else { return format!("Battery  none  ac {ac}") };
    let state = if b.charging { "charging" } else { "not charging" };
    let charge = b.charge().plain(|p| format!("{p}%"));
    let rate = b.rate_w().plain(|w| format!("{w:.1}"));
    let (now, full) = (b.remaining().plain(|e| e.to_string()), b.full().plain(|e| e.to_string()));
    let left = b.time_left().plain(|s| format!("{s} s"));
    let health = Reading::estimated(b.health()).plain(|h| format!("{h}%"));
    format!("Battery  {charge}  {state}  rate {rate} W  energy {now} / {full} mWh  left {left}  health {health}  cycles {}  ac {ac}", opt(b.cycles))
}

/// Writes the report of sample `s` and its processes `procs` (whose "Power (est.)" figures it
/// sets, as the sampler would without an idle level) on `os`, whose backend names its sources in
/// `sources`, with the battery from `power` after the power lines.
pub fn report(out: &mut dyn Write, s: &Snapshot, procs: &mut [ProcessRow], os: Os, sources: &Sources, power: &Result<PowerInfo, String>) -> io::Result<()> {
    let package_w = s.cpu.power.as_ref().map(|p| p.watts);
    // Two samples hold no idle level: the estimate here is the capacity share only.
    power::split(procs, package_w, None, s.cpu.total_pct.unwrap_or(f32::NAN));
    writeln!(out, "CPU     {}  kernel {}  cores {}  clock {} MHz", share(s.cpu.total(), 6), share(s.cpu.kernel(), 5), s.cpu.per_core_pct.len(), s.cpu.clock().plain(|m| m.to_string()))?;
    // Whether the clock above is a live one; without, there is none (#243, rule 38).
    let live = s.cpu.clock().value().is_some();
    if os == Os::Windows {
        writeln!(
            out,
            "Clock    base {} MHz  MaxMhz {}  MhzLimit {}  %ProcessorPerformance {}  ProcessorFrequency {}  live {}",
            opt(s.cpu.base_mhz),
            opt(s.cpu.max_mhz),
            opt(s.cpu.mhz_limit),
            opt(s.cpu.perf_pct),
            opt(s.cpu.pdh_freq_mhz),
            live
        )?;
    } else {
        let diag: String = s.cpu.diag.iter().map(|(k, v)| format!("  {k} {v}")).collect();
        writeln!(out, "Clock    base {} MHz  max {}  boost {}  live {}{diag}", opt(s.cpu.base_mhz), opt(s.cpu.max_mhz), opt(s.cpu.boost_mhz), live)?;
    }
    // The processor's own model: an estimate, marked in its label (rule 45).
    let package = s.cpu.package_power().label("CPU package");
    match &s.cpu.power {
        Some(p) => {
            let packages: String = p.packages.iter().map(|(n, w)| format!("  package {n} {w:.1} W")).collect();
            writeln!(out, "Power    {package} {:.1} W{packages}  [{}]", p.watts, p.source)?;
        }
        None => writeln!(out, "Power    {package} {NONE_PLAIN}")?,
    }
    if package_w.is_some() {
        // The "Power (est.)" column (#226): the biggest estimates and what no process was given.
        let mut by_power: Vec<_> = procs.iter().filter(|p| p.power_w.is_some_and(|w| w > 0.0)).collect();
        by_power.sort_by(|a, b| b.power_w.unwrap_or(0.0).total_cmp(&a.power_w.unwrap_or(0.0)));
        let given: f32 = procs.iter().filter_map(|p| p.power_w).sum();
        let unattributed = power::unattributed(procs, package_w);
        let top: Vec<String> = by_power.iter().take(5).map(|p| format!("{} ({}) {} {}", p.name, p.pid, p.cpu().plain(|c| format!("{c:.1}%")), power::format_watts(p.power_w))).collect();
        writeln!(out, "Power    est. per process (no idle level yet): attributed {given:.2} W, not attributed {:.2} W; top: {}", unattributed.unwrap_or(0.0), top.join(", "))?;
    }
    writeln!(out, "{}", battery_line(power))?;
    writeln!(out, "Memory   {}  {} / {} bytes", share(s.memory.used(), 6), s.memory.in_use().plain(|b| b.to_string()), s.memory.total_bytes().plain(|b| b.to_string()))?;
    if os != Os::Windows {
        writeln!(out, "Swap     {} / {} bytes  commit {} / {}", opt(s.memory.swap_used), opt(s.memory.swap_total), opt(s.memory.commit_used), opt(s.memory.commit_limit))?;
    }
    if let Some(f) = sources.hard_faults {
        let pages = f.pages_read.map(|_| format!("  pages read {}", opt(s.memory.pages_read.map(|r| format!("{r:.1}/s"))))).unwrap_or_default();
        writeln!(out, "Faults   {} {}{pages}", f.label.to_lowercase(), opt(s.memory.hard_faults.map(|r| format!("{r:.1}/s"))))?;
    }
    writeln!(out, "Disk     {}  read {}  write {}", share(s.disk.active(), 6), rate(s.disk.read(), "B/s"), rate(s.disk.write(), "B/s"))?;
    for d in &s.disk.drives {
        let space = d.space.map(|(used, total)| format!("  {used} / {total} bytes")).unwrap_or_default();
        let firmware = if d.firmware.is_empty() { String::new() } else { format!("  firmware {}", d.firmware) };
        writeln!(out, "  {}  [{}]{firmware}  {}  read {}  write {}{space}  temp {}", d.title, d.model, share(d.active(), 6), rate(d.read(), "B/s"), rate(d.write(), "B/s"), drive_temp_text(d.temperature.as_ref()))?;
    }
    writeln!(out, "Network  rx {}  tx {}  link {}", rate(s.network.rx(), "B/s"), rate(s.network.tx(), "B/s"), rate(s.network.link(), "b/s"))?;
    writeln!(out, "GPU      {}  available {}  engines {}", share(s.gpu.utilization(), 6), s.gpu.known(), pairs(&s.gpu.engines, "%"))?;
    for (i, a) in s.gpu.adapters.iter().enumerate() {
        writeln!(out, "GPU {i}    {}", adapter_text(a))?;
    }
    writeln!(out, "GPU      {} processes", s.gpu.processes.len())?;
    if let Some(note) = &s.gpu.note {
        writeln!(out, "GPU      {note}")?;
    }
    let cpu_temp = s.thermal.cpu.as_ref().map(|(label, c)| format!("{label} {c:.1} C"));
    let gpu_temps: Vec<(String, f32)> = s.thermal.gpu.iter().map(|g| (g.label.clone(), g.c)).collect();
    let hottest = s.thermal.hottest().map(|h| format!("{} {:.1} C ({})", h.what, h.c, h.source));
    writeln!(out, "Thermal  {}  cpu {}  gpu {}  hottest {}  [{}]", pairs(&s.thermal.zones, " C"), opt(cpu_temp), pairs(&gpu_temps, " C"), opt(hottest), s.thermal.sources)?;
    let handles = s.handle_count.map(|h| format!(", {h} {}", sources.handles.to_lowercase())).unwrap_or_default();
    writeln!(out, "Procs    {} processes, {} threads{handles}", opt(s.process_count), opt(s.thread_count))?;
    // The largest first; a process whose memory could not be read after every one that was
    // (rule 48), its figure n/a (rule 46).
    let mut top: Vec<_> = procs.iter().collect();
    top.sort_by_key(|p| std::cmp::Reverse(p.private_working_set));
    for p in top.iter().take(5) {
        writeln!(out, "  {:>6} {:<28} {:>10} KB  user {}", p.pid, p.name, p.memory().plain(|m| (m / 1024).to_string()), opt(p.user.as_deref()))?;
    }
    // Processes with a figure TMOP could not read (another user's without the rights): how
    // many, and the first few, so a dump shows what the table shows as "—" (rule 46). The first
    // sample's rates are not counted: they have no reading for every process alike.
    let unread: Vec<&ProcessRow> = procs.iter().filter(|p| p.memory().value().is_none() || p.thread_count().value().is_none() || p.handle_count().value().is_none() || p.cpu_total().value().is_none()).collect();
    let named: Vec<String> = unread.iter().take(5).map(|p| format!("{} ({})", p.name, p.pid)).collect();
    writeln!(out, "Unread   {} processes with figures TMOP cannot read{}{}", unread.len(), if named.is_empty() { "" } else { ": " }, named.join(", "))?;
    // The entries of the Processes page with Group by app, largest first.
    let all: Vec<usize> = (0..procs.len()).collect();
    let groups = group::groups(os, procs, &all);
    let largest: Vec<String> = groups.iter().take(8).map(|(i, n)| format!("{} ({}) {n}", procs[*i].name, procs[*i].pid)).collect();
    writeln!(out, "Groups   {} by app, largest: {}", groups.len(), largest.join(", "))?;
    for e in &s.errors {
        writeln!(out, "error: {e}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::cpu_power::CpuPower;
    use crate::pro::power::Battery;
    use crate::metrics::faults::FaultSource;
    use crate::metrics::{DiskDrive, GpuTemp, GpuTempKind, GpuThermal};

    #[test]
    fn opt_prints_the_bare_value_or_na() {
        assert_eq!(opt(Some(4700u32)), "4700");
        assert_eq!(opt(Some(0u64)), "0");
        assert_eq!(opt(Some("x")), "x");
        assert_eq!(opt(None::<u32>), "n/a");
    }

    #[test]
    fn pairs_are_a_plain_list() {
        assert_eq!(pairs(&[], "%"), "n/a");
        assert_eq!(pairs(&[("3D".into(), 2.53), ("Copy".into(), 0.0)], "%"), "3D 2.5%, Copy 0.0%");
    }

    #[test]
    fn adapter_text_has_no_rust_syntax() {
        let a = GpuAdapter { id: "0x1".into(), name: "Card".into(), dedicated_used: Some(5), ..Default::default() };
        let t = adapter_text(&a);
        assert!(t.contains("name Card") && t.contains("dedicated 5 / n/a bytes") && t.contains("clock n/a MHz"), "{t}");
        assert!(!t.contains("Some(") && !t.contains("None") && !t.contains(char::from(34)) && !t.contains(char::from(91)), "{t}");
    }

    const FAULTS: FaultSource = FaultSource { label: "Hard faults", about: "", pages_read: Some("") };

    fn sources(hard_faults: Option<FaultSource>, handles: &'static str) -> Sources {
        Sources { disk: "d", network: "n", gpu: "g", no_gpu: "none", thermal: "t", thermal_hint: "h", sensor: "Sensor", handles, hard_faults }
    }

    fn proc_row(pid: u32, name: &str, cpu: f32, kb: u64, user: Option<&str>) -> ProcessRow {
        ProcessRow { pid, name: name.into(), cpu_pct: Some(cpu), private_working_set: Some(kb * 1024), threads: Some(4), handles: Some(90), cpu_time: Some(0), user: user.map(String::from), ..Default::default() }
    }

    fn processes() -> Vec<ProcessRow> {
        vec![
            proc_row(4, "System", 3.0, 100, None),
            proc_row(1200, "busy.exe", 12.0, 250_000, Some("ann")),
            proc_row(1300, "idle.exe", 0.0, 4_000, Some("ann")),
        ]
    }

    /// A sample with measured values (CPU shares, the current clock, memory, a disk, the
    /// network, a GPU), an estimate (the "Power (est.)" split of a package reading, itself the
    /// processor's estimate) and values without a reading (swap, a drive temperature, GPU memory
    /// sizes, hard faults).
    fn full() -> Snapshot {
        let mut s = Snapshot::default();
        s.cpu.total_pct = Some(25.0);
        s.cpu.kernel_pct = Some(5.5);
        s.cpu.per_core_pct = vec![Some(30.0), Some(20.0)];
        s.cpu.logical_count = 2;
        s.cpu.base_mhz = Some(3000);
        s.cpu.max_mhz = Some(4000);
        s.cpu.current_mhz = Some(3400);
        s.cpu.perf_pct = Some(113.3);
        s.cpu.power = Some(CpuPower { watts: 20.0, packages: vec![(0, 20.0)], source: "RAPL" });
        s.memory.total = 16 << 30;
        s.memory.available = 12 << 30;
        s.memory.used_pct = Some(25.0);
        s.memory.swap_total = Some(1 << 30);
        s.memory.pages_read = Some(2.5);
        s.disk.active_pct = Some(3.25);
        s.disk.read_bps = Some(1024.0);
        s.disk.write_bps = Some(2048.0);
        s.disk.drives = vec![DiskDrive { id: "0".into(), name: "Disk 0".into(), title: "Disk 0 (C:)".into(), model: "SSD".into(), active_pct: Some(3.25), read_bps: Some(1024.0), write_bps: Some(2048.0), space: Some((100, 400)), ..Default::default() }];
        s.network.rx_bps = Some(500.0);
        s.network.tx_bps = Some(250.0);
        s.network.link_bps = Some(1e9);
        s.network.utilization_pct = Some(0.0);
        s.gpu.utilization_pct = Some(7.0);
        s.gpu.engines = vec![("3D".into(), 7.0)];
        let temp = GpuTemp { kind: GpuTempKind::Gpu, c: 45.0, source: "WDDM" };
        s.gpu.adapters = vec![GpuAdapter { id: "g0".into(), name: "Card".into(), utilization_pct: Some(7.0), engines: vec![("3D".into(), 7.0)], dedicated_used: Some(1 << 20), temperature_c: Some(45.0), temps: vec![temp], ..Default::default() }];
        s.thermal.cpu = Some(("Package".into(), 55.0));
        s.thermal.cpu_source = Some("PawnIO".into());
        s.thermal.gpu = vec![GpuThermal { label: "Card \u{b7} GPU (WDDM)".into(), kind: GpuTempKind::Gpu, c: 45.0, source: "WDDM", held: false }];
        s.thermal.sources = "PawnIO".into();
        s.process_count = Some(3);
        s.thread_count = Some(40);
        s.handle_count = Some(900);
        s
    }

    /// A laptop on battery with every figure reported.
    fn laptop() -> PowerInfo {
        let b = Battery {
            percent: Some(64),
            charging: false,
            rate_mw: Some(-9200),
            remaining_mwh: Some(32_000),
            full_mwh: Some(49_420),
            seconds_left: Some(12_600),
            design_mwh: Some(57_000),
            cycles: Some(245),
            relative_health: None,
        };
        PowerInfo { ac_online: Some(false), battery: Some(b), ..Default::default() }
    }

    /// The battery line (#243, rule 49) of a battery with an unknown charge and rate (Windows
    /// 255 % and `BATTERY_UNKNOWN_RATE`, Linux without `capacity` and `power_now`), of a desktop
    /// without one, and of a read that failed: n/a, never 0 or 100 %.
    #[test]
    fn the_battery_line() {
        use crate::pro::power::parse::{windows_battery, WinState, WinStatus, BATTERY_UNKNOWN, BATTERY_UNKNOWN_RATE};
        assert_eq!(battery_line(&Ok(laptop())), "Battery  64%  not charging  rate -9.2 W  energy 32000 / 49420 mWh  left 12600 s (est.)  health 87% (est.)  cycles 245  ac no");
        let unknown = windows_battery(
            WinStatus { battery_flag: 1, life_percent: 255, life_time: u32::MAX },
            Some(WinState { charging: false, max_capacity: BATTERY_UNKNOWN, remaining_capacity: BATTERY_UNKNOWN, rate: BATTERY_UNKNOWN_RATE }),
        );
        let info = PowerInfo { ac_online: None, battery: unknown, ..Default::default() };
        assert_eq!(battery_line(&Ok(info)), "Battery  n/a  not charging  rate n/a W  energy n/a / n/a mWh  left n/a  health n/a  cycles n/a  ac n/a");
        // A rate of 0 the system reported is 0.
        let idle = PowerInfo { ac_online: Some(true), battery: Some(Battery { percent: Some(100), rate_mw: Some(0), ..Default::default() }), ..Default::default() };
        assert!(battery_line(&Ok(idle)).starts_with("Battery  100%  not charging  rate 0.0 W  energy n/a / n/a mWh"));
        let desktop = PowerInfo { ac_online: Some(true), battery: None, ..Default::default() };
        assert_eq!(battery_line(&Ok(desktop)), "Battery  none  ac yes");
        assert_eq!(battery_line(&Err("not implemented".into())), "Battery  n/a (not implemented)");
        // In the report, after the power lines.
        let mut out = Vec::new();
        report(&mut out, &full(), &mut processes(), Os::Windows, &sources(Some(FAULTS), "Handles"), &Ok(PowerInfo::default())).expect("written to memory");
        let got = String::from_utf8(out).expect("UTF-8");
        assert!(got.contains("[RAPL]\nPower    est.") && got.contains("\nBattery  none  ac n/a\nMemory "), "{got}");
    }

    fn text(s: &Snapshot, os: Os, sources: &Sources) -> String {
        let mut out = Vec::new();
        report(&mut out, s, &mut processes(), os, sources, &Ok(laptop())).expect("written to memory");
        String::from_utf8(out).expect("UTF-8")
    }

    /// The golden test of `--dump` (#243): a change in what is printed must change this text.
    #[test]
    fn the_report_of_a_fixed_sample() {
        let want = "\
CPU      25.0%  kernel  5.5%  cores 2  clock 3400 MHz
Clock    base 3000 MHz  MaxMhz 4000  MhzLimit n/a  %ProcessorPerformance 113.3  ProcessorFrequency n/a  live true
Power    CPU package (est.) 20.0 W  package 0 20.0 W  [RAPL]
Power    est. per process (no idle level yet): attributed 3.00 W, not attributed 17.00 W; top: busy.exe (1200) 12.0% 2.4 W, System (4) 3.0% 0.6 W
Battery  64%  not charging  rate -9.2 W  energy 32000 / 49420 mWh  left 12600 s (est.)  health 87% (est.)  cycles 245  ac no
Memory    25.0%  4294967296 / 17179869184 bytes
Faults   hard faults n/a  pages read 2.5/s
Disk       3.2%  read 1024 B/s  write 2048 B/s
  Disk 0 (C:)  [SSD]    3.2%  read 1024 B/s  write 2048 B/s  100 / 400 bytes  temp n/a
Network  rx 500 B/s  tx 250 B/s  link 1000000000 b/s
GPU        7.0%  available true  engines 3D 7.0%
GPU 0    id g0  name Card  utilization 7.0%  engines 3D 7.0%  dedicated 1048576 / n/a bytes  shared n/a / n/a bytes  temps GPU 45.0 C (WDDM)  power n/a W  clock n/a MHz
GPU      0 processes
Thermal  n/a  cpu Package 55.0 C  gpu Card \u{b7} GPU (WDDM) 45.0 C  hottest CPU 55.0 C (PawnIO)  [PawnIO]
Procs    3 processes, 40 threads, 900 handles
    1200 busy.exe                         250000 KB  user ann
    1300 idle.exe                           4000 KB  user ann
       4 System                              100 KB  user n/a
Unread   0 processes with figures TMOP cannot read
Groups   3 by app, largest: System (4) 1, busy.exe (1200) 1, idle.exe (1300) 1
";
        assert_eq!(text(&full(), Os::Windows, &sources(Some(FAULTS), "Handles")), want);
    }

    /// The same without readings: the first sample (no CPU share), no package power (so no
    /// estimate either), no hard-fault counter; on Linux, with its own lines.
    #[test]
    fn the_report_of_a_sample_without_readings() {
        let mut s = full();
        s.cpu.total_pct = None;
        s.cpu.kernel_pct = None;
        s.cpu.per_core_pct = vec![None, None];
        s.cpu.power = None;
        s.cpu.diag = vec![("scaling", 1.5)];
        s.handle_count = None;
        s.errors = vec!["no sensors".into()];
        let got = text(&s, Os::Linux, &sources(None, "Open files"));
        let want = "\
CPU        n/a  kernel   n/a  cores 2  clock 3400 MHz
Clock    base 3000 MHz  max 4000  boost n/a  live true  scaling 1.5
Power    CPU package (est.) n/a
Battery  64%  not charging  rate -9.2 W  energy 32000 / 49420 mWh  left 12600 s (est.)  health 87% (est.)  cycles 245  ac no
Memory    25.0%  4294967296 / 17179869184 bytes
Swap     n/a / 1073741824 bytes  commit n/a / n/a
";
        assert!(got.starts_with(want), "{got}");
        assert!(got.contains("\nProcs    3 processes, 40 threads\n"), "{got}");
        assert!(got.ends_with("\nerror: no sensors\n"), "{got}");
        assert!(!got.contains("Faults"), "no counter, no line: {got}");
        // No reading is never a number and never Rust syntax (#110).
        assert!(!got.contains("Some(") && !got.contains("None") && !got.contains("NaN"), "{got}");
    }

    /// Processes TMOP cannot read all of (#243, rule 46): on macOS another user's process has
    /// no CPU, memory or threads; on Linux its open files and I/O. Their figures are n/a, never 0,
    /// the largest-memory list puts the unreadable one last, the per-process power split gives it
    /// nothing and names only processes with a reading.
    #[test]
    fn the_report_of_processes_it_cannot_read() {
        let mut procs = processes();
        // launchd of root, read by a user without root on macOS.
        procs.push(ProcessRow { pid: 1, name: "launchd".into(), user: Some("root".into()), ..Default::default() });
        // A Linux daemon of another account: memory read, open files not.
        procs.push(ProcessRow { pid: 900, name: "sshd".into(), cpu_pct: Some(0.0), private_working_set: Some(2048 * 1024), threads: Some(1), cpu_time: Some(10), user: Some("root".into()), ..Default::default() });
        let mut out = Vec::new();
        report(&mut out, &full(), &mut procs, Os::MacOs, &sources(None, "Open files"), &Ok(laptop())).expect("written to memory");
        let got = String::from_utf8(out).expect("UTF-8");
        let want = "\
Power    est. per process (no idle level yet): attributed 3.00 W, not attributed 17.00 W; top: busy.exe (1200) 12.0% 2.4 W, System (4) 3.0% 0.6 W
    1200 busy.exe                         250000 KB  user ann
    1300 idle.exe                           4000 KB  user ann
     900 sshd                               2048 KB  user root
       4 System                              100 KB  user n/a
       1 launchd                             n/a KB  user root
Unread   2 processes with figures TMOP cannot read: launchd (1), sshd (900)
";
        assert_eq!(lines_of(&got, &["Power    est.", "    ", "Unread"]), want);
        assert!(!got.contains("launchd (1) 0"), "an unread process is never in the power list: {got}");
    }

    /// The lines of `got` that start with one of `heads`, in order.
    fn lines_of(got: &str, heads: &[&str]) -> String {
        got.lines().filter(|l| heads.iter().any(|h| l.starts_with(h))).map(|l| format!("{l}\n")).collect()
    }

    /// No live clock (Windows without the performance counter, an Intel Mac, Linux without
    /// cpufreq): the base clock stays the base clock, the current one is n/a (#243, rule 38).
    #[test]
    fn the_report_without_a_live_clock() {
        let mut s = full();
        s.cpu.current_mhz = None;
        s.cpu.perf_pct = None;
        let want = "\
CPU      25.0%  kernel  5.5%  cores 2  clock n/a MHz
Clock    base 3000 MHz  MaxMhz 4000  MhzLimit n/a  %ProcessorPerformance n/a  ProcessorFrequency n/a  live false
";
        assert_eq!(lines_of(&text(&s, Os::Windows, &sources(Some(FAULTS), "Handles")), &["CPU ", "Clock "]), want);
        s.cpu.boost_mhz = Some(4200);
        let want = "\
CPU      25.0%  kernel  5.5%  cores 2  clock n/a MHz
Clock    base 3000 MHz  max 4000  boost 4200  live false
";
        assert_eq!(lines_of(&text(&s, Os::MacOs, &sources(None, "Open files")), &["CPU ", "Clock "]), want);
    }

    /// Disk counters that could not be read (#243, rule 39): n/a, never 0; the drive's other
    /// facts stay.
    #[test]
    fn the_report_with_the_disk_unreadable() {
        let mut s = full();
        s.disk.active_pct = None;
        s.disk.read_bps = None;
        s.disk.write_bps = None;
        for d in &mut s.disk.drives {
            (d.active_pct, d.read_bps, d.write_bps) = (None, None, None);
        }
        let want = "\
Disk        n/a  read n/a  write n/a
  Disk 0 (C:)  [SSD]     n/a  read n/a  write n/a  100 / 400 bytes  temp n/a
Network  rx 500 B/s  tx 250 B/s  link 1000000000 b/s
";
        assert_eq!(lines_of(&text(&s, Os::Windows, &sources(Some(FAULTS), "Handles")), &["Disk ", "  Disk ", "Network "]), want);
    }

    /// Network counters that could not be read, and a link speed not reported (rules 39 and 40).
    #[test]
    fn the_report_with_the_network_unreadable() {
        let mut s = full();
        s.network = crate::metrics::NetworkSample::default();
        let want = "\
Disk       3.2%  read 1024 B/s  write 2048 B/s
Network  rx n/a  tx n/a  link n/a
";
        assert_eq!(lines_of(&text(&s, Os::Linux, &sources(None, "Open files")), &["Disk ", "Network "]), want);
    }

    /// The first sample: no rate yet anywhere (rule 39) and no CPU share (rule 33); the link
    /// speed and the clock are no rates and are there.
    #[test]
    fn the_report_of_the_first_sample() {
        let mut s = full();
        s.cpu.total_pct = None;
        s.cpu.kernel_pct = None;
        s.cpu.per_core_pct = vec![None, None];
        s.disk.active_pct = None;
        s.disk.read_bps = None;
        s.disk.write_bps = None;
        for d in &mut s.disk.drives {
            (d.active_pct, d.read_bps, d.write_bps) = (None, None, None);
        }
        (s.network.rx_bps, s.network.tx_bps, s.network.utilization_pct) = (None, None, None);
        let want = "\
CPU        n/a  kernel   n/a  cores 2  clock 3400 MHz
Disk        n/a  read n/a  write n/a
  Disk 0 (C:)  [SSD]     n/a  read n/a  write n/a  100 / 400 bytes  temp n/a
Network  rx n/a  tx n/a  link 1000000000 b/s
";
        let got = text(&s, Os::Windows, &sources(Some(FAULTS), "Handles"));
        assert_eq!(lines_of(&got, &["CPU ", "Disk ", "  Disk ", "Network "]), want);
        assert!(!got.contains(" 0 B/s") && !got.contains("NaN"), "{got}");
    }

    /// GPUs (#243, rules 42 to 44): none at all; one with a utilisation but no memory figures;
    /// one asleep beside one held; unified memory (Apple Silicon). No reading is n/a, never 0.
    #[test]
    fn the_report_of_each_gpu_case() {
        let heads = ["GPU"];
        let os = Os::Windows;
        let src = sources(Some(FAULTS), "Handles");
        // No GPU: no counters, no adapter.
        let mut s = full();
        s.gpu = crate::metrics::GpuSample::default();
        s.thermal.gpu.clear();
        let want = "\
GPU         n/a  available false  engines n/a
GPU      0 processes
";
        assert_eq!(lines_of(&text(&s, os, &src), &heads), want);

        // A utilisation, no memory figures, no sensors.
        let mut s = full();
        s.gpu.adapters = vec![GpuAdapter { id: "g0".into(), name: "Card".into(), utilization_pct: Some(7.0), engines: vec![("3D".into(), 7.0)], ..Default::default() }];
        let want = "\
GPU        7.0%  available true  engines 3D 7.0%
GPU 0    id g0  name Card  utilization 7.0%  engines 3D 7.0%  dedicated n/a / n/a bytes  shared n/a / n/a bytes  temps n/a  power n/a W  clock n/a MHz
GPU      0 processes
";
        assert_eq!(lines_of(&text(&s, os, &src), &heads), want);

        // A hybrid laptop: the integrated GPU read now and idle, the discrete one asleep (its
        // name and size kept, no figure); then the discrete one held while idle.
        let mut s = full();
        s.gpu.utilization_pct = Some(0.0);
        s.gpu.engines = vec![("3D".into(), 0.0)];
        let igpu = GpuAdapter { id: "i".into(), name: "iGPU".into(), utilization_pct: Some(0.0), engines: vec![("3D".into(), 0.0)], ..Default::default() };
        let dgpu = GpuAdapter { id: "d".into(), name: "dGPU".into(), dedicated_total: Some(8 << 30), read: GpuRead::Asleep, ..Default::default() };
        s.gpu.adapters = vec![igpu, dgpu];
        let want = "\
GPU        0.0%  available true  engines 3D 0.0%
GPU 0    id i  name iGPU  utilization 0.0%  engines 3D 0.0%  dedicated n/a / n/a bytes  shared n/a / n/a bytes  temps n/a  power n/a W  clock n/a MHz
GPU 1    id d  name dGPU  utilization n/a  engines n/a  dedicated n/a / 8589934592 bytes  shared n/a / n/a bytes  temps n/a  power n/a W  clock n/a MHz  read asleep
GPU      0 processes
";
        let got = text(&s, os, &src);
        assert_eq!(lines_of(&got, &heads), want);
        let d = &mut s.gpu.adapters[1];
        (d.utilization_pct, d.dedicated_used, d.temperature_c, d.read) = (Some(0.0), Some(1 << 20), Some(38.0), GpuRead::Held);
        d.temps = vec![GpuTemp { kind: GpuTempKind::Gpu, c: 38.0, source: "NVML" }];
        assert!(text(&s, os, &src).contains("\nGPU 1    id d  name dGPU  utilization 0.0%  engines n/a  dedicated 1048576 / 8589934592 bytes  shared n/a / n/a bytes  temps GPU 38.0 C (NVML)  power n/a W  clock n/a MHz  read held\n"));
        // Only its temperature held (Windows WDDM on battery): said apart (rule 44).
        s.gpu.adapters[1].read = GpuRead::HeldTemps;
        assert!(text(&s, os, &src).contains("clock n/a MHz  read held temps\n"));

        // Apple Silicon: the memory is unified, neither dedicated nor shared.
        let mut s = full();
        s.gpu.adapters = vec![GpuAdapter { id: "m".into(), name: "Apple M3".into(), utilization_pct: Some(7.0), shared_used: Some(3 << 30), unified: true, ..Default::default() }];
        let got = text(&s, Os::MacOs, &sources(None, "Open files"));
        assert!(got.contains("\nGPU 0    id m  name Apple M3  utilization 7.0%  engines n/a  unified 3221225472 bytes  temps n/a  power n/a W  clock n/a MHz\n"), "{got}");
        assert!(!got.contains("dedicated"), "{got}");
    }
}
