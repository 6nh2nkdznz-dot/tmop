//! A one-glance verdict on how the machine is doing, built only from the numbers in the
//! snapshot and the process list (Summary hero, popout health line), and the process list
//! grouped into apps (Summary top consumers, Performance top CPU consumers).

use crate::metrics::reading::{pct0, Total};
use crate::metrics::Snapshot;
use crate::process::ProcessRow;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Memory use (percent) from which the machine counts as elevated / critical.
pub const MEMORY_LEVELS: (f32, f32) = (75.0, 90.0);
/// CPU use (percent).
pub const CPU_LEVELS: (f32, f32) = (80.0, 95.0);
/// Disk active time (percent).
pub const DISK_LEVELS: (f32, f32) = (60.0, 90.0);
/// GPU use (percent). Only marks the resource; the verdict ignores it (a game at 99% is fine).
pub const GPU_LEVELS: (f32, f32) = CPU_LEVELS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    #[default]
    Good,
    Elevated,
    Critical,
}

/// The resource that decided a verdict that is not [`Level::Good`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bottleneck {
    Memory,
    Cpu,
    Disk,
}

/// The verdict: a level, a headline and a sentence of detail, and the busiest app.
#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub level: Level,
    /// "Everything looks good.", "Memory is almost full."
    pub headline: String,
    /// The part of the headline to highlight ("good", "almost full"); a substring of it.
    pub emphasis: &'static str,
    pub detail: String,
    /// What the verdict is about; `None` when everything is fine.
    pub bottleneck: Option<Bottleneck>,
    /// Display name of the app group using the most CPU (summed over its processes).
    pub busiest: Option<String>,
    /// That group's CPU use in percent.
    pub busiest_cpu: f32,
}

/// The level of one resource at `pct` against its (elevated, critical) thresholds.
pub fn level_of(pct: f32, (elevated, critical): (f32, f32)) -> Level {
    if pct >= critical {
        Level::Critical
    } else if pct >= elevated {
        Level::Elevated
    } else {
        Level::Good
    }
}

/// How long CPU or disk load must stay at its Critical level before the verdict calls it Critical;
/// a shorter spike (an app launch, a scan burst) stays Elevated. Memory is Critical at once.
pub const CRITICAL_AFTER: Duration = Duration::from_secs(30);

/// How long CPU and disk have been at their Critical level without a break (zero when they are not).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lasting {
    pub cpu: Duration,
    pub disk: Duration,
}

/// Follows [`Lasting`] from one sample to the next.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tracker {
    cpu: Option<Instant>,
    disk: Option<Instant>,
}

impl Tracker {
    pub fn update(&mut self, snap: &Snapshot, now: Instant) -> Lasting {
        // No reading (`None`) is no input (#243): it neither starts nor ends a stretch.
        fn track(since: &mut Option<Instant>, pct: Option<f32>, levels: (f32, f32), now: Instant) -> Duration {
            let Some(pct) = pct else {
                return since.map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
            };
            if level_of(pct, levels) == Level::Critical {
                now.saturating_duration_since(*since.get_or_insert(now))
            } else {
                *since = None;
                Duration::ZERO
            }
        }
        Lasting { cpu: track(&mut self.cpu, snap.cpu.total().value(), CPU_LEVELS, now), disk: track(&mut self.disk, snap.disk.active().value(), DISK_LEVELS, now) }
    }
}

/// `level` for a CPU or disk load that has been at its Critical level for `held`: Critical only
/// from [`CRITICAL_AFTER`] on, Elevated before.
pub fn settled(level: Level, held: Duration) -> Level {
    if level == Level::Critical && held < CRITICAL_AFTER {
        Level::Elevated
    } else {
        level
    }
}

/// One app: the processes sharing an image name, summed.
#[derive(Clone, Debug, PartialEq)]
pub struct AppGroup {
    /// Lowercase image name, the group's identity.
    pub key: String,
    /// Description of the image when it has one, else its name.
    pub name: String,
    pub count: usize,
    /// CPU share of the members with a reading (rule 47).
    pub cpu: Total,
    /// Private working set, bytes, of the members with a reading.
    pub memory: Total,
    /// Read plus write rate, bytes/s, of the members with a reading.
    pub io_bps: Total,
    /// GPU use of the busiest member with a reading.
    pub gpu: Total,
    /// Some member owns a window.
    pub has_window: bool,
    /// The image lives under %SystemRoot% (off Windows: [`crate::process::is_os_process`]).
    pub system: bool,
    /// Index (into the rows the groups were built from) of the member using the most CPU.
    pub top: usize,
    /// Index of the member to end to close the whole app: the heaviest one that was not started
    /// by another member.
    pub root: usize,
    /// Index of the first member with an image path (for the icon).
    pub icon: Option<usize>,
}

/// Groups `rows` by lowercase image name. The idle process is left out, and so is TMOP itself
/// unless `show_self`.
pub fn app_groups(rows: &[ProcessRow], show_self: bool) -> Vec<AppGroup> {
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase();
    let me = std::process::id();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<AppGroup> = Vec::new();
    let mut members: Vec<Vec<usize>> = Vec::new();
    let mut described: Vec<bool> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        if r.pid == 0 || (!show_self && r.pid == me) {
            continue;
        }
        let key = r.name.to_lowercase();
        let g = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(AppGroup {
                key,
                name: r.name.clone(),
                count: 0,
                cpu: Total::default(),
                memory: Total::default(),
                io_bps: Total::default(),
                gpu: Total::default(),
                has_window: false,
                system: if cfg!(windows) { r.path.as_deref().is_some_and(|p| p.to_lowercase().starts_with(&system_root)) } else { crate::process::is_os_process(r) },
                top: i,
                root: i,
                icon: None,
            });
            members.push(Vec::new());
            described.push(false);
            groups.len() - 1
        });
        let e = &mut groups[g];
        if let Some(d) = r.description.as_deref().filter(|d| !d.is_empty()) {
            if !described[g] {
                e.name = d.to_string();
                described[g] = true;
            }
        }
        e.count += 1;
        // Only the processes with a reading add up, and a figure some member lacks is a lower
        // bound (#243, rule 47). GPU use is the busiest member's, as on the Processes page; the
        // Summary shows that column only where the system has per-process GPU figures.
        e.cpu = e.cpu.sum(Total::of_reading(r.cpu()));
        e.memory = e.memory.sum(Total::of_reading(r.memory()));
        e.io_bps = e.io_bps.sum(Total::of_reading(r.disk()));
        e.gpu = e.gpu.busiest(Total::of_reading(r.gpu()));
        e.has_window |= r.has_window;
        if e.icon.is_none() && r.path.is_some() {
            e.icon = Some(i);
        }
        // The busiest member; one without a CPU reading only when no member has one.
        let t = &rows[e.top];
        let key = |r: &ProcessRow| (crate::process::sort_key(r, crate::process::Column::Cpu), r.private_working_set);
        if key(r).0 > key(t).0 || (key(r).0 == key(t).0 && key(r).1 > key(t).1) {
            e.top = i;
        }
        members[g].push(i);
    }
    for (g, m) in groups.iter_mut().zip(&members) {
        let pids: HashSet<u32> = m.iter().map(|i| rows[*i].pid).collect();
        g.root = m.iter().copied().filter(|i| !pids.contains(&rows[*i].parent_pid) || rows[*i].parent_pid == rows[*i].pid).max_by_key(|i| rows[*i].private_working_set).unwrap_or(g.top);
    }
    groups
}

/// The app group with the most CPU: processes are grouped by lowercase image name, a group is
/// named after its description (else its image name).
/// How fast [`Steady`] follows a new sample (share of the difference per sample).
const STEADY_K: f32 = 0.25;

/// App groups averaged over the last few samples, in an order that changes only when an app
/// clearly overtakes another, so lists and "the busiest app" don't reshuffle on every refresh.
#[derive(Default)]
pub struct Steady {
    seq: u64,
    /// key -> averaged (CPU %, I/O bytes/s, GPU %), each with the members' readings as in the
    /// last sample (rule 47).
    avg: HashMap<String, (Total, Total, Total)>,
    order: Vec<String>,
}

/// `now` followed by [`STEADY_K`] from `before`: a figure without a reading in this sample stays
/// without one, and one without an earlier reading starts at its value.
fn follow(before: Total, now: Total) -> Total {
    match before.value() {
        Some(b) => now.map(|v| b + (v - b) * STEADY_K as f64),
        None => now,
    }
}

impl Steady {
    /// The groups of sample `seq` with averaged CPU, I/O and GPU, busiest (CPU) first.
    pub fn update(&mut self, seq: u64, mut groups: Vec<AppGroup>) -> Vec<AppGroup> {
        let fresh = seq != self.seq || self.order.is_empty() || groups.iter().any(|g| !self.avg.contains_key(&g.key));
        if fresh {
            // After a gap (another page was open, the window was minimized) the old averages are stale.
            if seq != self.seq.wrapping_add(1) {
                self.avg.clear();
            }
            self.seq = seq;
            let mut next = HashMap::with_capacity(groups.len());
            for g in &groups {
                let v = match self.avg.get(&g.key) {
                    Some(&(c, io, gpu)) => (follow(c, g.cpu), follow(io, g.io_bps), follow(gpu, g.gpu)),
                    None => (g.cpu, g.io_bps, g.gpu),
                };
                next.insert(g.key.clone(), v);
            }
            self.avg = next;
        }
        for g in &mut groups {
            if let Some(&(c, io, gpu)) = self.avg.get(&g.key) {
                (g.cpu, g.io_bps, g.gpu) = (c, io, gpu);
            }
        }
        if fresh {
            self.order = sticky_order(&self.order, &groups);
        }
        let rank: HashMap<&str, usize> = self.order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        groups.sort_by_key(|g| rank.get(g.key.as_str()).copied().unwrap_or(usize::MAX));
        groups
    }
}

/// `prev` with gone groups dropped and new ones appended (busiest first); an app moves up only when
/// it uses clearly more CPU than the one above it.
fn sticky_order(prev: &[String], groups: &[AppGroup]) -> Vec<String> {
    // An app without a CPU reading ranks as using none (rule 48: below every figure).
    let cpu: HashMap<&str, f32> = groups.iter().map(|g| (g.key.as_str(), g.cpu.bar())).collect();
    let mut order: Vec<String> = prev.iter().filter(|k| cpu.contains_key(k.as_str())).cloned().collect();
    let known: HashSet<&str> = order.iter().map(String::as_str).collect();
    let mut new: Vec<&AppGroup> = groups.iter().filter(|g| !known.contains(g.key.as_str())).collect();
    new.sort_by(|a, b| b.cpu.key().total_cmp(&a.cpu.key()).then(b.memory.key().total_cmp(&a.memory.key())));
    order.extend(new.into_iter().map(|g| g.key.clone()));
    // Grows with the load but stays reachable: a busy app can still be overtaken.
    let lead = |a: f32| (0.5 + 0.2 * a).min(5.0);
    for _ in 0..order.len() {
        let mut swapped = false;
        for i in 1..order.len() {
            let (a, b) = (cpu[order[i - 1].as_str()], cpu[order[i].as_str()]);
            if b > a + lead(a) {
                order.swap(i - 1, i);
                swapped = true;
            }
        }
        if !swapped {
            break;
        }
    }
    order
}

/// An app's CPU share for lists that refresh every sample: one decimal below 10%, whole
/// percents above, so the busy rows don't flicker in the last digit.
pub fn cpu_text(pct: f32) -> String {
    // Rounded first, so 9.97% reads "10%" and not "10.0%".
    if (pct * 10.0).round() < 100.0 {
        format!("{pct:.1}%")
    } else {
        format!("{pct:.0}%")
    }
}

/// The app using the most CPU, of those with a reading above 0 (rule 46), and its share: a lower
/// bound when some of its processes have no reading (rule 47).
pub fn busiest_app(rows: &[ProcessRow]) -> Option<(String, Total)> {
    app_groups(rows, true)
        .into_iter()
        .filter(|g| g.cpu.value().is_some_and(|c| c > 0.0))
        .max_by(|a, b| a.cpu.key().total_cmp(&b.cpu.key()).then_with(|| b.name.cmp(&a.name)))
        .map(|g| (g.name, g.cpu))
}

/// The headline and closing sentence of a good verdict, which speaks only of the readings it has
/// (#243, rule 41): with CPU and disk "Everything looks good."; without one of them the resources
/// it did judge, and which has no reading. Memory is read every sample, so it has no reading only
/// in the placeholder before the first sample or when its read failed (rule 51). (The GPU only
/// marks its card and is never part of the verdict.)
///
/// `first`: the placeholder or the first sample, which cannot have a CPU share or a disk rate yet.
/// A reading missing there is not yet measured, not unmeasurable: the headline says the first
/// readings are being taken, so it does not read "Memory looks good." for one sample and change
/// to "Everything looks good." with the second at every start.
///
/// Returns the headline, the part of it to highlight and the closing sentence.
pub fn good_verdict(memory: bool, cpu: bool, disk: bool, first: bool) -> (String, &'static str, String) {
    let parts = [("Memory", "the memory", memory), ("CPU", "the CPU", cpu), ("disk", "the disk", disk)];
    let missing: Vec<&str> = parts.iter().filter(|p| !p.2).map(|p| p.1).collect();
    let (one, many) = if first { ("is measured from the next sample on.", "are measured from the next sample on.") } else { ("has no reading.", "have no reading.") };
    let note = match missing.as_slice() {
        [] => "No resource is under pressure.".to_string(),
        [m] => upper_first(&format!("{m} {one}")),
        [rest @ .., last] => upper_first(&format!("{} and {last} {many}", rest.join(", "))),
    };
    if first && !missing.is_empty() {
        return ("Taking the first readings.".into(), "", note);
    }
    let good: Vec<&str> = parts.iter().filter(|p| p.2).map(|p| p.0).collect();
    let headline = match good.as_slice() {
        [] => return ("Nothing could be read.".into(), "", note),
        [_, _, _, ..] => "Everything looks good.".to_string(),
        [g] => format!("{g} looks good."),
        [a, b] => upper_first(&format!("{a} and {b} look good.")),
    };
    (headline, "good", note)
}

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn lasted(since: Option<Instant>) -> String {
    match since.map(|t| t.elapsed()) {
        Some(d) if d >= Duration::from_secs(60) => format!(" This has lasted {} min.", d.as_secs() / 60),
        Some(d) if d >= Duration::from_secs(10) => format!(" This has lasted {} s.", d.as_secs()),
        _ => String::new(),
    }
}

/// How the machine is doing. `since` is when the current Critical level began, if the caller
/// tracks it; `lasting` says how long CPU and disk have been at their Critical level, which they
/// need to be for [`CRITICAL_AFTER`] before the verdict is Critical.
pub fn health(snap: &Snapshot, rows: &[ProcessRow], since: Option<Instant>, lasting: Lasting) -> Health {
    health_with(snap, busiest_app(rows), since, lasting)
}

/// [`health`] with the busiest app (name, CPU %) given by the caller, e.g. smoothed over several samples.
pub fn health_with(snap: &Snapshot, busiest: Option<(String, Total)>, since: Option<Instant>, lasting: Lasting) -> Health {
    // No memory reading (the placeholder, a failed read) says nothing about the memory (rule 51).
    let mem = snap.memory.used().value();
    // A sample without a CPU share or disk reading says nothing about the CPU or the disk (#243):
    // neither is under pressure, and a good verdict says what it covers (rule 41).
    let cpu_level = snap.cpu.total().value().map_or(Level::Good, |c| settled(level_of(c, CPU_LEVELS), lasting.cpu));
    let disk_level = snap.disk.active().value().map_or(Level::Good, |d| settled(level_of(d, DISK_LEVELS), lasting.disk));
    let cpu = snap.cpu.total().text(pct0);
    let disk = snap.disk.active().text(pct0);
    let levels = [(mem.map_or(Level::Good, |m| level_of(m, MEMORY_LEVELS)), 0), (cpu_level, 1), (disk_level, 2)];
    // The worst resource decides; on a tie memory beats CPU beats disk.
    let (level, which) = levels.iter().rev().fold((Level::Good, 0), |best, &(l, i)| if l >= best.0 && l != Level::Good { (l, i) } else { best });
    // "at least" where some of its processes have no reading (rule 47).
    let busy = busiest.as_ref().map(|(n, c)| format!("{n} is the busiest app right now ({} CPU).", c.words(|v| format!("{v:.0}%"))));
    let (headline, emphasis, detail) = match (level, which) {
        (Level::Good, _) => {
            let (headline, emphasis, note) = good_verdict(snap.memory.used().value().is_some(), snap.cpu.total().value().is_some(), snap.disk.active().value().is_some(), snap.seq <= 1);
            (headline, emphasis, format!("{} {note}", busy.unwrap_or_default()).trim().to_string())
        }
        (Level::Elevated, 0) => ("Memory is getting full.".into(), "getting full", format!("{} of memory is in use. {}", snap.memory.used().text(pct0), busy.unwrap_or_default()).trim().to_string()),
        (Level::Critical, 0) => (
            "Memory is almost full.".into(),
            "almost full",
            format!("{} of memory is in use, so {} moves data to disk to free some, which makes apps feel slow.{}", snap.memory.used().text(pct0), crate::platform::os_subject(), lasted(since)),
        ),
        (Level::Elevated, 1) => ("CPU is busy.".into(), "busy", format!("The processor is at {cpu}. {}", busy.unwrap_or_default()).trim().to_string()),
        (Level::Critical, 1) => ("CPU is under heavy load.".into(), "under heavy load", format!("The processor is at {cpu}. {}{}", busy.unwrap_or_default(), lasted(since)).trim().to_string()),
        (Level::Elevated, _) => ("Disk is busy.".into(), "busy", format!("The disk is active {disk} of the time. {}", busy.unwrap_or_default()).trim().to_string()),
        (Level::Critical, _) => ("Disk is saturated.".into(), "saturated", format!("The disk is active {disk} of the time, so anything waiting for it feels slow.{}", lasted(since))),
    };
    let bottleneck = match (level, which) {
        (Level::Good, _) => None,
        (_, 0) => Some(Bottleneck::Memory),
        (_, 1) => Some(Bottleneck::Cpu),
        _ => Some(Bottleneck::Disk),
    };
    let (busiest, busiest_cpu) = match busiest {
        Some((n, c)) => (Some(n), c.bar()),
        None => (None, 0.0),
    };
    Health { level, headline, emphasis, detail, bottleneck, busiest, busiest_cpu }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, name: &str, cpu: f32, desc: Option<&str>) -> ProcessRow {
        ProcessRow { pid, name: name.into(), cpu_pct: Some(cpu), private_working_set: Some(0), description: desc.map(String::from), ..Default::default() }
    }

    /// CPU and disk have been critical for as long as it takes to count.
    const LONG: Lasting = Lasting { cpu: CRITICAL_AFTER, disk: CRITICAL_AFTER };

    fn snap(mem: f32, cpu: f32, disk: f32) -> Snapshot {
        // A sample after the first: one taken after start could have every reading.
        let mut s = Snapshot { seq: 5, ..Default::default() };
        s.memory.used_pct = Some(mem);
        s.cpu.total_pct = Some(cpu);
        s.disk.active_pct = Some(disk);
        s
    }

    #[test]
    fn thresholds_pick_the_level() {
        assert_eq!(level_of(74.9, MEMORY_LEVELS), Level::Good);
        assert_eq!(level_of(75.0, MEMORY_LEVELS), Level::Elevated);
        assert_eq!(level_of(90.0, MEMORY_LEVELS), Level::Critical);
        assert_eq!(level_of(80.0, CPU_LEVELS), Level::Elevated);
        assert_eq!(level_of(95.0, CPU_LEVELS), Level::Critical);
        assert_eq!(level_of(60.0, DISK_LEVELS), Level::Elevated);
        assert_eq!(level_of(90.0, DISK_LEVELS), Level::Critical);
    }

    #[test]
    fn steady_order_needs_a_clear_lead_and_averages() {
        let groups = |a: f32, b: f32| app_groups(&[row(1, "a.exe", a, None), row(2, "b.exe", b, None)], true);
        let keys = |g: &[AppGroup]| g.iter().map(|g| g.key.clone()).collect::<Vec<_>>();
        let mut s = Steady::default();
        assert_eq!(keys(&s.update(1, groups(2.0, 1.0))), ["a.exe", "b.exe"]);
        // A small lead does not reorder; the values are averaged.
        let g = s.update(2, groups(1.0, 2.2));
        assert_eq!(keys(&g), ["a.exe", "b.exe"]);
        assert!((g[0].cpu.value().unwrap() - 1.75).abs() < 1e-4);
        // The same sample drawn again changes nothing.
        assert_eq!(s.update(2, groups(1.0, 2.2))[0].cpu, g[0].cpu);
        // A clear, lasting lead does.
        for seq in 3..10 {
            s.update(seq, groups(1.0, 8.0));
        }
        assert_eq!(keys(&s.update(10, groups(1.0, 8.0))), ["b.exe", "a.exe"]);
        // An app gone quiet is overtaken by a slightly busier one; a busy app can still be passed.
        let prev = ["a.exe".to_string(), "b.exe".to_string()];
        let order = |a: f32, b: f32| sticky_order(&prev, &groups(a, b));
        assert_eq!(order(0.1, 1.0), ["b.exe", "a.exe"]);
        assert_eq!(order(90.0, 96.0), ["b.exe", "a.exe"]);
        assert_eq!(order(90.0, 94.0), ["a.exe", "b.exe"]);
        // After a gap (seq jumps) the raw values count again.
        let g = s.update(20, groups(5.0, 1.0));
        assert_eq!((g[0].key.as_str(), g[0].cpu.value()), ("a.exe", Some(5.0)));
    }

    #[test]
    fn cpu_text_rounds_before_choosing_decimals() {
        assert_eq!(cpu_text(0.34), "0.3%");
        assert_eq!(cpu_text(9.94), "9.9%");
        assert_eq!(cpu_text(9.97), "10%");
        assert_eq!(cpu_text(42.6), "43%");
    }

    #[test]
    fn busiest_app_sums_a_group() {
        let rows = [row(1, "chrome.exe", 4.0, Some("Google Chrome")), row(2, "Chrome.exe", 9.0, None), row(3, "code.exe", 10.0, None), row(4, "idle.exe", 0.0, None)];
        assert_eq!(busiest_app(&rows), Some(("Google Chrome".to_string(), Total::of(Some(13.0)))));
        assert_eq!(busiest_app(&[row(1, "a.exe", 0.0, None)]), None);
    }

    #[test]
    fn groups_sum_members_and_name_them() {
        let mut a = row(10, "app.exe", 3.0, None);
        a.private_working_set = Some(100);
        a.has_window = true;
        let mut b = row(11, "APP.exe", 5.0, Some("The App"));
        b.private_working_set = Some(300);
        b.parent_pid = 10;
        let mut c = row(12, "other.exe", 1.0, None);
        c.private_working_set = Some(50);
        let idle = row(0, "System Idle Process", 90.0, None);
        let rows = [a, b, c, idle];
        let groups = app_groups(&rows, true);
        assert_eq!(groups.len(), 2, "the idle process is not an app");
        let g = groups.iter().find(|g| g.key == "app.exe").expect("group");
        assert_eq!((g.name.as_str(), g.count, g.cpu.value(), g.memory.value(), g.has_window), ("The App", 2, Some(8.0), Some(400.0), true));
        assert!(g.cpu.complete() && g.memory.complete(), "every member has a reading: no mark");
        // The heaviest member is the child, but the one to end is its parent (the root).
        assert_eq!((rows[g.top].pid, rows[g.root].pid), (11, 10));
    }

    #[test]
    fn an_app_with_unread_members_is_a_lower_bound_and_never_the_busiest() {
        // svchost: one member read (2% CPU, 10 MB), one of another account unreadable.
        let mut read = row(20, "svchost.exe", 2.0, None);
        read.private_working_set = Some(10 << 20);
        let unread = ProcessRow { pid: 21, name: "svchost.exe".into(), ..Default::default() };
        // A process nothing could be read of.
        let blind = ProcessRow { pid: 22, name: "secret.exe".into(), ..Default::default() };
        let groups = app_groups(&[read, unread, blind.clone()], true);
        let svc = groups.iter().find(|g| g.key == "svchost.exe").expect("group");
        assert_eq!((svc.cpu.value(), svc.cpu.partial()), (Some(2.0), true));
        assert_eq!(svc.memory.text(|b| format!("{b}")), format!("\u{2265} {}", 10 << 20));
        let none = groups.iter().find(|g| g.key == "secret.exe").expect("group");
        assert_eq!((none.cpu.value(), none.memory.text(|_| "x".into())), (None, "\u{2014}".to_string()));
        // Only an app with a reading is named the busiest.
        assert_eq!(busiest_app(std::slice::from_ref(&blind)), None);
        // A partial app is named with "at least" (rule 47), in words rather than the mark.
        let mut busy = row(30, "svchost.exe", 12.0, None);
        busy.private_working_set = Some(1);
        let partial = health(&snap(40.0, 20.0, 5.0), &[busy, ProcessRow { pid: 31, name: "svchost.exe".into(), ..Default::default() }], None, Lasting::default());
        assert!(partial.detail.starts_with("svchost.exe is the busiest app right now (at least 12% CPU)."), "{}", partial.detail);
        // The calm order keeps an app without a reading below the others.
        let mut s = Steady::default();
        let order: Vec<String> = s.update(1, groups).iter().map(|g| g.key.clone()).collect();
        assert_eq!(order, ["svchost.exe", "secret.exe"]);
    }

    #[test]
    fn system_groups_and_wording_follow_the_os() {
        let full = health(&snap(95.0, 10.0, 10.0), &[], None, LONG);
        let mut daemon = row(5, "daemon", 0.0, None);
        let mut app = row(6, "app", 0.0, None);
        if cfg!(windows) {
            assert!(full.detail.contains("so Windows moves data to disk"), "{}", full.detail);
            daemon.path = Some(format!(r"{}\System32\svchost.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())));
            app.path = Some(r"C:\Program Files\App\app.exe".into());
        } else {
            assert!(!full.detail.contains("Windows") && full.detail.contains("so the system moves data to disk"), "{}", full.detail);
            assert_ne!(crate::process::os_group(), "Windows");
            assert_eq!(crate::platform::paging_word(), "swapping");
            daemon.path = Some("/usr/sbin/daemon".into());
            app.path = Some("/home/me/bin/app".into());
        }
        let groups = app_groups(&[daemon, app], true);
        let system = |key: &str| groups.iter().find(|g| g.key == key).expect("group").system;
        assert!(system("daemon") && !system("app"));
    }

    #[test]
    fn verdict_names_the_worst_resource() {
        let rows = [row(1, "chrome.exe", 18.0, Some("Chrome"))];
        let good = health(&snap(40.0, 20.0, 5.0), &rows, None, Lasting::default());
        assert_eq!((good.level, good.headline.as_str(), good.emphasis, good.bottleneck), (Level::Good, "Everything looks good.", "good", None));
        assert!(good.detail.starts_with("Chrome is the busiest app right now (18% CPU)."), "{}", good.detail);
        assert_eq!((good.busiest.as_deref(), good.busiest_cpu), (Some("Chrome"), 18.0));
        let slow = health(&snap(93.0, 97.0, 10.0), &rows, None, LONG);
        assert_eq!((slow.level, slow.headline.as_str(), slow.bottleneck), (Level::Critical, "Memory is almost full.", Some(Bottleneck::Memory)));
        let cpu = health(&snap(50.0, 97.0, 10.0), &rows, None, LONG);
        assert_eq!((cpu.headline.as_str(), cpu.bottleneck), ("CPU is under heavy load.", Some(Bottleneck::Cpu)));
        assert_eq!(health(&snap(80.0, 10.0, 10.0), &[], None, LONG).level, Level::Elevated);
        assert_eq!(health(&snap(10.0, 10.0, 65.0), &[], None, LONG).headline, "Disk is busy.");
        assert_eq!(health(&snap(10.0, 10.0, 10.0), &[], None, LONG).detail, "No resource is under pressure.");
    }

    #[test]
    fn a_short_spike_is_not_critical() {
        let spike = snap(40.0, 99.0, 95.0);
        let fresh = health(&spike, &[], None, Lasting::default());
        assert_eq!((fresh.level, fresh.headline.as_str(), fresh.bottleneck), (Level::Elevated, "CPU is busy.", Some(Bottleneck::Cpu)));
        let old = health(&spike, &[], None, Lasting { cpu: CRITICAL_AFTER, disk: Duration::ZERO });
        assert_eq!((old.level, old.headline.as_str()), (Level::Critical, "CPU is under heavy load."));
        let disk = health(&snap(40.0, 10.0, 95.0), &[], None, Lasting { cpu: Duration::ZERO, disk: CRITICAL_AFTER });
        assert_eq!((disk.level, disk.headline.as_str()), (Level::Critical, "Disk is saturated."));
        // Memory does not wait.
        assert_eq!(health(&snap(95.0, 10.0, 10.0), &[], None, Lasting::default()).level, Level::Critical);
    }

    #[test]
    fn the_tracker_counts_an_unbroken_critical_stretch() {
        let t0 = Instant::now();
        let secs = Duration::from_secs;
        let mut t = Tracker::default();
        assert_eq!(t.update(&snap(10.0, 99.0, 10.0), t0).cpu, Duration::ZERO);
        assert_eq!(t.update(&snap(10.0, 99.0, 10.0), t0 + secs(31)).cpu, secs(31));
        assert_eq!(t.update(&snap(10.0, 50.0, 10.0), t0 + secs(32)), Lasting::default());
        assert_eq!(t.update(&snap(10.0, 99.0, 10.0), t0 + secs(33)).cpu, Duration::ZERO, "a break restarts the count");
    }

    /// Rule 41: without a CPU or disk reading the verdict does not say everything looks good; it
    /// names what it covers and what has no reading. A missing reading is never pressure, and the
    /// stretch above a limit neither starts nor ends on one.
    #[test]
    fn a_verdict_speaks_only_of_the_readings_it_has() {
        let rows = [row(1, "chrome.exe", 18.0, Some("Chrome"))];
        let mut s = snap(40.0, 20.0, 5.0);
        s.disk.active_pct = None;
        let h = health(&s, &rows, None, LONG);
        assert_eq!((h.level, h.headline.as_str(), h.emphasis, h.bottleneck), (Level::Good, "Memory and CPU look good.", "good", None));
        assert_eq!(h.detail, "Chrome is the busiest app right now (18% CPU). The disk has no reading.");
        s.cpu.total_pct = None;
        let h = health(&s, &[], None, LONG);
        assert_eq!((h.headline.as_str(), h.detail.as_str()), ("Memory looks good.", "The CPU and the disk have no reading."));
        let mut s = snap(40.0, 20.0, 5.0);
        s.cpu.total_pct = None;
        assert_eq!(health(&s, &[], None, LONG).headline, "Memory and disk look good.");
        // Memory still decides when it is under pressure.
        s.memory.used_pct = Some(95.0);
        s.disk.active_pct = None;
        assert_eq!(health(&s, &[], None, LONG).headline, "Memory is almost full.");
        // No memory reading (a failed read, rule 51): nothing is said of the memory either.
        let mut s = snap(40.0, 20.0, 5.0);
        s.memory.used_pct = None;
        let h = health(&s, &[], None, LONG);
        assert_eq!((h.level, h.headline.as_str(), h.detail.as_str()), (Level::Good, "CPU and disk look good.", "The memory has no reading."));
        s.disk.active_pct = None;
        assert_eq!(health(&s, &[], None, LONG).detail, "The memory and the disk have no reading.");
        s.cpu.total_pct = None;
        let h = health(&s, &[], None, LONG);
        assert_eq!((h.headline.as_str(), h.detail.as_str()), ("Nothing could be read.", "The memory, the CPU and the disk have no reading."));
        // The placeholder: nothing read yet.
        let h = health(&crate::metrics::Snapshot::default(), &[], None, LONG);
        assert_eq!((h.headline.as_str(), h.detail.as_str()), ("Taking the first readings.", "The memory, the CPU and the disk are measured from the next sample on."));
        // A missing disk reading inside a critical stretch neither ends nor restarts it.
        let t0 = Instant::now();
        let mut t = Tracker::default();
        t.update(&snap(10.0, 10.0, 99.0), t0);
        let mut gap = snap(10.0, 10.0, 0.0);
        gap.disk.active_pct = None;
        assert_eq!(t.update(&gap, t0 + Duration::from_secs(20)).disk, Duration::from_secs(20));
        assert_eq!(t.update(&snap(10.0, 10.0, 99.0), t0 + Duration::from_secs(40)).disk, Duration::from_secs(40));
    }

    /// At every start the placeholder and the first sample have no CPU share and (on Linux and
    /// macOS) no disk rate: not yet measured, not unmeasurable. The headline says the first
    /// readings are being taken instead of "Memory looks good." for one sample (rule 41 still
    /// holds: it claims nothing about CPU or disk), and the second sample gives the verdict.
    #[test]
    fn the_first_sample_does_not_rewrite_the_headline() {
        let mut s = snap(40.0, 20.0, 5.0);
        (s.cpu.total_pct, s.disk.active_pct) = (None, None);
        for seq in [0, 1] {
            s.seq = seq;
            let h = health(&s, &[], None, LONG);
            assert_eq!((h.level, h.headline.as_str(), h.detail.as_str()), (Level::Good, "Taking the first readings.", "The CPU and the disk are measured from the next sample on."), "seq {seq}");
            assert!(!h.headline.contains("good"), "{}", h.headline);
            assert!(h.headline.contains(h.emphasis));
        }
        // Windows' first sample has a disk reading from PDH, not yet a CPU share.
        s.disk.active_pct = Some(5.0);
        assert_eq!(health(&s, &[], None, LONG).detail, "The CPU is measured from the next sample on.");
        // A first sample with every reading, or memory under pressure, gives the verdict at once.
        s.cpu.total_pct = Some(20.0);
        assert_eq!(health(&s, &[], None, LONG).headline, "Everything looks good.");
        (s.cpu.total_pct, s.memory.used_pct) = (None, Some(95.0));
        assert_eq!(health(&s, &[], None, LONG).headline, "Memory is almost full.");
        // From the second sample on a missing reading cannot be measured: rule 41's wording.
        (s.seq, s.memory.used_pct) = (2, Some(40.0));
        assert_eq!(health(&s, &[], None, LONG).headline, "Memory and disk look good.");
    }

    #[test]
    fn the_emphasis_is_part_of_the_headline() {
        for s in [snap(10.0, 10.0, 10.0), snap(80.0, 10.0, 10.0), snap(95.0, 10.0, 10.0), snap(10.0, 85.0, 10.0), snap(10.0, 99.0, 10.0), snap(10.0, 10.0, 65.0), snap(10.0, 10.0, 95.0)] {
            let h = health(&s, &[], None, LONG);
            assert!(h.headline.contains(h.emphasis), "{} / {}", h.headline, h.emphasis);
        }
    }
}
