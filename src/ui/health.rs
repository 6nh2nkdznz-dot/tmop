//! A one-glance verdict on how the machine is doing, built only from the numbers in the
//! snapshot and the process list (Summary hero, popout health line), and the process list
//! grouped into apps (Summary top consumers, Performance top CPU consumers).

use crate::metrics::reading::{pct0, Total};
use crate::alerts::{MAX_GAP, MAX_MISSING};
use crate::metrics::{History, Snapshot};
use crate::process::ProcessRow;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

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
/// How long each resource has been at its level, timed by sample stamps (rule 52).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lasting {
    /// CPU and disk at their Critical level without a break (zero when they are not): what
    /// [`settled`] waits [`CRITICAL_AFTER`] for.
    pub cpu: Duration,
    pub disk: Duration,
    /// How long each resource has shown the level the newest sample shows it at (after
    /// [`settled`]), in the order of [`LEVELS`]: CPU, memory, disk, GPU. "Elevated for 3 min",
    /// "This has lasted 3 min". Zero without a reading.
    pub at_level: [Duration; 4],
}

/// The resources [`Pressure`] follows, and the thresholds of each, in the order of
/// [`Lasting::at_level`].
pub const LEVELS: [(f32, f32); 4] = [CPU_LEVELS, MEMORY_LEVELS, DISK_LEVELS, GPU_LEVELS];

/// A stretch during which something stayed the same (a level), timed by the stamps of the samples
/// that saw it, never by a clock read while drawing. The pure core of "busy for N min".
///
/// Rule 52 (#253): a stretch of `key` starts at the first sample with that key and lasts while
/// the samples after it have the same key. Its length is the time from its first sample to the
/// newest sample with a reading, so it never exceeds the time since its first sample, and never
/// goes down while it continues.
///
/// * It ENDS at a sample taken more than [`MAX_GAP`] (30 s, the alerts' limit, one number for
///   both) after the stretch's newest sample with a reading: the PC slept (the stamps count the
///   time asleep, [`crate::metrics::sample_time`]), updates were paused for longer, the sampler
///   stalled. What happened in between is not known, and a stretch before it is not joined to one
///   after it. Exactly [`MAX_GAP`] is still one stretch, as for the alerts.
/// * A late sample, a short pause, slow samples (low-power mode, a hidden window, a changed refresh
///   interval) are less than that, and the stretch runs through them: a busy machine delays its
///   samples, and that must not reset "busy for N min" or the wait before Critical. (This is not
///   the graphs' gap rule, which breaks the line at about twice the interval.)
/// * It ENDS at a sample whose time is before the stretch's newest one (a clock that went back):
///   the two have nothing in common.
/// * It ENDS at a different key.
/// * A sample without a reading is no input (rules 37, 41): up to [`MAX_MISSING`] in a row change
///   nothing (the length stays where it was, as the alerts' hold timers do) and are neither
///   "calm" evidence nor busy; the sample that makes more than [`MAX_MISSING`] in a row ends it.
/// * Paused updates: no samples arrive, the length stays where the last sample left it (what the
///   page shows is as old as that sample); the first sample after the pause continues the
///   stretch when it comes within [`MAX_GAP`] and starts a new one otherwise.
/// * Samples the page never saw ([`Pressure::update`]: the history dropped them before it was
///   read) end it too: the stretch starts again at the oldest sample still there. That never
///   makes it longer than what was seen, only shorter.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stretch<K> {
    run: Option<Run<K>>,
    missing: u32,
}

#[derive(Clone, Copy, Debug)]
struct Run<K> {
    key: K,
    start: f64,
    newest: f64,
}

impl<K: Copy + PartialEq> Stretch<K> {
    /// Feeds the next sample (taken at `t` seconds on the sample clock, `key`: `None` without a
    /// reading). Returns the current stretch's key and length, if there is one.
    pub fn step(&mut self, t: f64, key: Option<K>) -> Option<(K, Duration)> {
        if self.run.is_some_and(|r| breaks(r.newest, t)) {
            self.run = None;
            self.missing = 0;
        }
        match key {
            None => {
                self.missing = self.missing.saturating_add(1);
                if self.missing > MAX_MISSING {
                    self.run = None;
                }
            }
            Some(k) => {
                self.missing = 0;
                match &mut self.run {
                    Some(r) if r.key == k => r.newest = t,
                    run => *run = Some(Run { key: k, start: t, newest: t }),
                }
            }
        }
        self.run.map(|r| (r.key, Duration::from_secs_f64((r.newest - r.start).max(0.0))))
    }
}

/// Whether a sample at `t` ends a stretch whose newest sample with a reading was at `newest`
/// (rule 52): more than [`MAX_GAP`] later, or earlier.
fn breaks(newest: f64, t: f64) -> bool {
    t < newest || t - newest > MAX_GAP.as_secs_f64()
}

/// Follows [`Lasting`] from one sample to the next (rule 52): per resource, the stretch at its
/// raw level (what [`settled`] needs) and the stretch at the level shown.
#[derive(Clone, Debug, Default)]
pub struct Pressure {
    /// Samples of the history taken in so far (`Series::pushed`).
    seen: u64,
    raw: [Stretch<Level>; 4],
    shown: [Stretch<Level>; 4],
    now: Lasting,
}

impl Pressure {
    /// Takes in the samples of `hist` that came since the last call, oldest first, and returns
    /// the state after the newest. Between samples it is the same, whatever the frame rate.
    ///
    /// Samples that left the history before they were seen (frames stopped for longer than the
    /// history holds: 960 samples in the app, 16 min at 1 s) are not guessed at: every stretch
    /// ends, and starts again from the oldest sample still there (rule 52), so it is never
    /// longer than what was seen. A history with fewer samples pushed than already seen is a new
    /// one (tests; the app keeps one history for its lifetime): it starts from scratch.
    pub fn update(&mut self, hist: &History) -> Lasting {
        let n = hist.times.len();
        let pushed = hist.cpu.pushed;
        let oldest = pushed.saturating_sub(n as u64);
        if pushed < self.seen || self.seen < oldest {
            *self = Self { seen: oldest, ..Self::default() };
        }
        if pushed == self.seen {
            return self.now;
        }
        for abs in self.seen..pushed {
            let i = (abs - oldest) as usize;
            // The series line up with the stamps at the newest end; one that started later is shorter.
            let value = |s: &crate::metrics::Series| i.checked_sub(n.saturating_sub(s.values.len())).and_then(|j| s.values.get(j)).copied().filter(|v| v.is_finite());
            self.sample(hist.times[i].t, [value(&hist.cpu), value(&hist.memory), value(&hist.disk), value(&hist.gpu)]);
        }
        self.seen = pushed;
        self.now
    }

    /// One sample, taken at `t` seconds on the sample clock, with the use of CPU, memory, disk
    /// and GPU in percent (`None`: no reading).
    pub fn sample(&mut self, t: f64, pct: [Option<f32>; 4]) -> Lasting {
        let mut now = Lasting::default();
        for (i, pct) in pct.into_iter().enumerate() {
            let level = pct.map(|p| level_of(p, LEVELS[i]));
            let critical = self.raw[i].step(t, level).filter(|(k, _)| *k == Level::Critical).map_or(Duration::ZERO, |(_, d)| d);
            // Only CPU and disk wait for CRITICAL_AFTER.
            let shown = level.map(|l| if i == 0 || i == 2 { settled(l, critical) } else { l });
            now.at_level[i] = self.shown[i].step(t, shown).filter(|(k, _)| Some(*k) == shown).map_or(Duration::ZERO, |(_, d)| d);
            match i {
                0 => now.cpu = critical,
                2 => now.disk = critical,
                _ => {}
            }
        }
        self.now = now;
        now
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

/// " This has lasted 3 min." for a level that has held for `held` (rule 52); nothing under 10 s.
fn lasted(held: Duration) -> String {
    match held {
        d if d >= Duration::from_secs(60) => format!(" This has lasted {} min.", d.as_secs() / 60),
        d if d >= Duration::from_secs(10) => format!(" This has lasted {} s.", d.as_secs()),
        _ => String::new(),
    }
}

/// How the machine is doing. `lasting` says how long each resource has been at its level (rule 52):
/// CPU and disk need to be Critical for [`CRITICAL_AFTER`] before the verdict is, and a Critical
/// verdict says how long it has lasted.
pub fn health(snap: &Snapshot, rows: &[ProcessRow], lasting: Lasting) -> Health {
    health_with(snap, busiest_app(rows), lasting)
}

/// [`health`] with the busiest app (name, CPU %) given by the caller, e.g. smoothed over several samples.
pub fn health_with(snap: &Snapshot, busiest: Option<(String, Total)>, lasting: Lasting) -> Health {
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
            format!("{} of memory is in use, so {} moves data to disk to free some, which makes apps feel slow.{}", snap.memory.used().text(pct0), crate::platform::os_subject(), lasted(lasting.at_level[1])),
        ),
        (Level::Elevated, 1) => ("CPU is busy.".into(), "busy", format!("The processor is at {cpu}. {}", busy.unwrap_or_default()).trim().to_string()),
        (Level::Critical, 1) => ("CPU is under heavy load.".into(), "under heavy load", format!("The processor is at {cpu}. {}{}", busy.unwrap_or_default(), lasted(lasting.at_level[0])).trim().to_string()),
        (Level::Elevated, _) => ("Disk is busy.".into(), "busy", format!("The disk is active {disk} of the time. {}", busy.unwrap_or_default()).trim().to_string()),
        (Level::Critical, _) => ("Disk is saturated.".into(), "saturated", format!("The disk is active {disk} of the time, so anything waiting for it feels slow.{}", lasted(lasting.at_level[2]))),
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
mod props;

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, name: &str, cpu: f32, desc: Option<&str>) -> ProcessRow {
        ProcessRow { pid, name: name.into(), cpu_pct: Some(cpu), private_working_set: Some(0), description: desc.map(String::from), ..Default::default() }
    }

    /// CPU and disk have been critical for as long as it takes to count.
    const LONG: Lasting = Lasting { cpu: CRITICAL_AFTER, disk: CRITICAL_AFTER, at_level: [Duration::ZERO; 4] };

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
        let partial = health(&snap(40.0, 20.0, 5.0), &[busy, ProcessRow { pid: 31, name: "svchost.exe".into(), ..Default::default() }], Lasting::default());
        assert!(partial.detail.starts_with("svchost.exe is the busiest app right now (at least 12% CPU)."), "{}", partial.detail);
        // The calm order keeps an app without a reading below the others.
        let mut s = Steady::default();
        let order: Vec<String> = s.update(1, groups).iter().map(|g| g.key.clone()).collect();
        assert_eq!(order, ["svchost.exe", "secret.exe"]);
    }

    #[test]
    fn system_groups_and_wording_follow_the_os() {
        let full = health(&snap(95.0, 10.0, 10.0), &[], LONG);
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
        let good = health(&snap(40.0, 20.0, 5.0), &rows, Lasting::default());
        assert_eq!((good.level, good.headline.as_str(), good.emphasis, good.bottleneck), (Level::Good, "Everything looks good.", "good", None));
        assert!(good.detail.starts_with("Chrome is the busiest app right now (18% CPU)."), "{}", good.detail);
        assert_eq!((good.busiest.as_deref(), good.busiest_cpu), (Some("Chrome"), 18.0));
        let slow = health(&snap(93.0, 97.0, 10.0), &rows, LONG);
        assert_eq!((slow.level, slow.headline.as_str(), slow.bottleneck), (Level::Critical, "Memory is almost full.", Some(Bottleneck::Memory)));
        let cpu = health(&snap(50.0, 97.0, 10.0), &rows, LONG);
        assert_eq!((cpu.headline.as_str(), cpu.bottleneck), ("CPU is under heavy load.", Some(Bottleneck::Cpu)));
        assert_eq!(health(&snap(80.0, 10.0, 10.0), &[], LONG).level, Level::Elevated);
        assert_eq!(health(&snap(10.0, 10.0, 65.0), &[], LONG).headline, "Disk is busy.");
        assert_eq!(health(&snap(10.0, 10.0, 10.0), &[], LONG).detail, "No resource is under pressure.");
    }

    #[test]
    fn a_short_spike_is_not_critical() {
        let spike = snap(40.0, 99.0, 95.0);
        let fresh = health(&spike, &[], Lasting::default());
        assert_eq!((fresh.level, fresh.headline.as_str(), fresh.bottleneck), (Level::Elevated, "CPU is busy.", Some(Bottleneck::Cpu)));
        let old = health(&spike, &[], Lasting { cpu: CRITICAL_AFTER, ..Lasting::default() });
        assert_eq!((old.level, old.headline.as_str()), (Level::Critical, "CPU is under heavy load."));
        let disk = health(&snap(40.0, 10.0, 95.0), &[], Lasting { disk: CRITICAL_AFTER, ..Lasting::default() });
        assert_eq!((disk.level, disk.headline.as_str()), (Level::Critical, "Disk is saturated."));
        // Memory does not wait.
        assert_eq!(health(&snap(95.0, 10.0, 10.0), &[], Lasting::default()).level, Level::Critical);
    }
    /// The pressure after feeding CPU readings (percent, `None` without one) at `(second, reading)`.
    fn feed(p: &mut Pressure, samples: &[(u64, Option<f32>)]) -> Lasting {
        let mut last = Lasting::default();
        for &(t, cpu) in samples {
            last = p.sample(t as f64, [cpu, Some(10.0), Some(10.0), None]);
        }
        last
    }

    #[test]
    fn the_tracker_counts_an_unbroken_critical_stretch() {
        let secs = Duration::from_secs;
        let mut p = Pressure::default();
        assert_eq!(feed(&mut p, &[(0, Some(99.0))]).cpu, Duration::ZERO);
        assert_eq!(feed(&mut p, &[(10, Some(99.0)), (20, Some(99.0)), (31, Some(99.0))]).cpu, secs(31));
        assert_eq!(feed(&mut p, &[(32, Some(50.0))]).cpu, Duration::ZERO);
        assert_eq!(feed(&mut p, &[(33, Some(99.0))]).cpu, Duration::ZERO, "a break restarts the count");
    }

    /// The pure stretch: one key, steps of `(seconds, key)`, the length after the last.
    fn stretch(steps: &[(f64, Option<u8>)]) -> Option<(u8, Duration)> {
        let mut s = Stretch::default();
        steps.iter().map(|&(t, k)| s.step(t, k)).last().flatten()
    }

    /// A clock that goes back has nothing in common with the stretch before: it starts again at
    /// the sample that went back (M3 of the review: without that, 0..10 then 5, 8 would be 8 s).
    #[test]
    fn a_sample_earlier_than_the_stretch_starts_a_new_one() {
        let busy = Some(1);
        assert_eq!(stretch(&[(0.0, busy), (10.0, busy)]), Some((1, SECS(10))));
        assert_eq!(stretch(&[(0.0, busy), (10.0, busy), (5.0, busy)]), Some((1, Duration::ZERO)));
        assert_eq!(stretch(&[(0.0, busy), (10.0, busy), (5.0, busy), (8.0, busy)]), Some((1, SECS(3))));
        // Even a sample without a reading that goes back ends it.
        assert_eq!(stretch(&[(0.0, busy), (10.0, busy), (5.0, None)]), None);
        // The same time again is not back: it continues, and adds nothing.
        assert_eq!(stretch(&[(0.0, busy), (10.0, busy), (10.0, busy)]), Some((1, SECS(10))));
    }

    /// Rule 52's limit is the alerts' MAX_GAP, compared with the time since the stretch's newest
    /// sample with a reading: exactly MAX_GAP is one stretch, a millisecond more is not.
    #[test]
    fn a_stretch_ends_only_after_more_than_max_gap() {
        let busy = Some(1);
        let limit = MAX_GAP.as_secs_f64();
        assert_eq!(limit, 30.0, "one number, the alerts'");
        assert_eq!(stretch(&[(0.0, busy), (limit, busy)]), Some((1, MAX_GAP)), "exactly the limit: one stretch");
        assert_eq!(stretch(&[(0.0, busy), (limit + 0.001, busy)]), Some((1, Duration::ZERO)), "just over: a new one");
        // Measured from the newest reading, not from a sample without one in between.
        assert_eq!(stretch(&[(0.0, busy), (20.0, None), (limit + 1.0, busy)]), Some((1, Duration::ZERO)));
        // A sample without a reading that comes too late ends it too.
        assert_eq!(stretch(&[(0.0, busy), (limit + 1.0, None)]), None);
    }

    /// A history of CPU readings, one `(seconds since the start, interval, CPU %)` at a time, read
    /// by a [`Pressure`] after each sample: the CPU's `Lasting` as the page would show it.
    struct Run {
        hist: History,
        pressure: Pressure,
    }

    impl Run {
        fn new() -> Self {
            Self::with_capacity(4096)
        }

        fn with_capacity(cap: usize) -> Self {
            Self { hist: History::new(cap), pressure: Pressure::default() }
        }

        /// Pushes a sample without reading the history.
        fn push(&mut self, t: f64, interval: Option<Duration>, cpu: Option<f32>) {
            let mut s = Snapshot { seq: 5, ..Default::default() };
            s.cpu.total_pct = cpu;
            self.hist.push_at(&s, t, interval);
        }

        fn sample_at(&mut self, t: f64, interval: Option<Duration>, cpu: Option<f32>) -> Lasting {
            self.push(t, interval, cpu);
            self.pressure.update(&self.hist)
        }

        fn sample(&mut self, t: u64, interval: Option<u64>, cpu: Option<f32>) -> Lasting {
            self.sample_at(t as f64, interval.map(Duration::from_secs), cpu)
        }

        /// 1 s samples at CPU `cpu` from `from` to `to` (seconds), the last one's state.
        fn at_1s(&mut self, from: u64, to: u64, cpu: Option<f32>) -> Lasting {
            (from..=to).map(|t| self.sample(t, Some(1), cpu)).last().unwrap()
        }
    }

    const SECS: fn(u64) -> Duration = Duration::from_secs;
    const BUSY: Option<f32> = Some(99.0);

    /// Rule 52 (#253): the count of a busy stretch stops at a sleep. Three minutes busy, eight
    /// hours asleep (the sample clock counts them), busy again: the stretch begins after the
    /// sleep, at the first sample there, and says so in words ("busy for 481 min" never).
    #[test]
    fn a_busy_stretch_does_not_reach_across_a_sleep() {
        let mut r = Run::new();
        let before = r.at_1s(0, 210, BUSY);
        assert_eq!(before.at_level[0], SECS(180), "critical for three minutes after the 30 s that make it critical");
        assert!(health(&snap(10.0, 99.0, 10.0), &[], before).detail.contains("This has lasted 3 min."));
        let woke = 210 + 8 * 3600;
        let first_after = r.sample(woke, Some(1), BUSY);
        assert_eq!(first_after, Lasting::default(), "the first sample after the sleep starts a stretch of length 0");
        let later = r.at_1s(woke + 1, woke + 100, BUSY);
        assert_eq!(later.at_level[0], SECS(70), "counted from the sleep: 100 s busy, the first 30 of them not yet critical");
        let text = health(&snap(10.0, 99.0, 10.0), &[], later).detail;
        assert!(text.contains("This has lasted 1 min.") && !text.contains("481"), "{text}");
    }

    /// A busy machine delays its samples. One late sample under load is no break of the stretch
    /// (review finding A): at the fast rate (250 ms) a step of 0.85 s, at 1 s a step of 2.3 s,
    /// both more than the graphs' gap rule allows, after 60 s at 99 %.
    #[test]
    fn one_late_sample_under_load_keeps_the_stretch() {
        let ms = |n: u64| Duration::from_millis(n);
        for (step, late) in [(ms(250), 0.85), (ms(1000), 2.3)] {
            assert!(crate::metrics::is_gap(late, Some(step), Some(step)), "the graphs break the line here");
            let mut r = Run::new();
            let dt = step.as_secs_f64();
            let mut t = 0.0;
            for i in 0..=(60.0 / dt) as u64 {
                t = i as f64 * dt;
                r.sample_at(t, Some(step), BUSY);
            }
            let late_one = r.sample_at(t + late, Some(step), BUSY);
            let held = t + late;
            assert!((late_one.cpu.as_secs_f64() - held).abs() < 1e-6, "{step:?}: {:?} after {held} s", late_one.cpu);
            assert!((late_one.at_level[0].as_secs_f64() - (held - 30.0)).abs() < 1e-6, "{step:?}: still critical, {:?}", late_one.at_level[0]);
            let next = r.sample_at(t + late + dt, Some(step), BUSY);
            assert!(next.cpu > late_one.cpu, "and it goes on");
        }
    }

    /// 31 s without a sample ends the stretch, 30 s does not, and neither does a sleep of 8 h
    /// fail to (the same rule, through the history).
    #[test]
    fn a_pause_longer_than_max_gap_ends_the_stretch() {
        for (pause, ends) in [(30, false), (31, true), (8 * 3600, true)] {
            let mut r = Run::new();
            r.at_1s(0, 60, BUSY);
            let after = r.sample(60 + pause, Some(1), BUSY);
            if ends {
                assert_eq!(after, Lasting::default(), "{pause} s missing: a new stretch");
            } else {
                assert_eq!((after.cpu, after.at_level[0]), (SECS(60 + pause), SECS(60 + pause - 30)), "{pause} s: one stretch");
            }
        }
    }

    /// One sample without a reading in between is no evidence either way: one stretch. Up to
    /// MAX_MISSING in a row are the same; one more ends it, as the alerts' hold timers end.
    #[test]
    fn missing_readings_neither_extend_nor_end_a_stretch_until_there_are_too_many() {
        for missing in 0..=MAX_MISSING as u64 + 2 {
            let mut r = Run::new();
            r.at_1s(0, 59, BUSY);
            for i in 0..missing {
                let held = r.sample(60 + i, Some(1), None);
                assert_eq!(held.at_level[0], Duration::ZERO, "no reading now: nothing to say about the level");
            }
            let after = r.sample(60 + missing, Some(1), BUSY);
            if missing <= MAX_MISSING as u64 {
                assert_eq!(after.at_level[0], SECS(60 + missing - 30), "{missing} missing: one stretch, counted from 30 s in (critical)");
            } else {
                assert_eq!(after.at_level[0], Duration::ZERO, "{missing} missing in a row: a new stretch");
            }
        }
    }

    /// A missing reading is no "calm" evidence: it does not start a calm stretch either, and a
    /// calm sample after it ends the busy one at once.
    #[test]
    fn a_calm_reading_ends_the_stretch_and_a_missing_one_does_not() {
        let mut r = Run::new();
        r.at_1s(0, 40, BUSY);
        r.sample(41, Some(1), None);
        assert_eq!(r.sample(42, Some(1), Some(10.0)).at_level[0], Duration::ZERO);
        assert_eq!(r.sample(43, Some(1), BUSY).cpu, Duration::ZERO, "busy again: a new stretch");
    }

    /// Paused updates: no sample arrives, so nothing moves (not the frame clock either). A pause
    /// of up to MAX_GAP and then a refresh continues the stretch; a longer one ends it.
    #[test]
    fn a_pause_ends_a_stretch_only_when_it_is_long() {
        let mut r = Run::new();
        let held = r.at_1s(0, 100, BUSY);
        assert_eq!(r.pressure.update(&r.hist), held, "frames without a sample change nothing");
        // Paused at 100 (a refresh has no interval), a refresh 20 s later: the same stretch.
        assert_eq!(r.sample(120, None, BUSY).cpu, SECS(120), "a short pause continues it");
        // Resumed a minute later: a new one.
        assert_eq!(r.sample(180, None, BUSY).at_level[0], Duration::ZERO, "a refresh after a long pause starts a stretch");
        assert_eq!(r.sample(181, Some(1), BUSY).at_level[0], SECS(1), "and sampling again continues it");
    }

    /// A changed refresh interval is no gap: 1 s to 5 s (and back), and a slow low-power cadence,
    /// run through one stretch.
    #[test]
    fn a_changed_interval_is_no_gap() {
        let mut r = Run::new();
        r.at_1s(0, 40, BUSY);
        let at5 = (1..=12).map(|i| r.sample(40 + 5 * i, Some(5), BUSY)).last().unwrap();
        assert_eq!(at5.at_level[0], SECS(100 - 30), "still one stretch after the change to 5 s: 100 s since 0, critical after 30");
        let back = r.at_1s(101, 105, BUSY);
        assert_eq!(back.at_level[0], SECS(105 - 30));
        // Low power: 2 s samples after 1 s ones.
        let mut r = Run::new();
        r.at_1s(0, 40, BUSY);
        let slow = (1..=30).map(|i| r.sample(40 + 2 * i, Some(2), BUSY)).last().unwrap();
        assert_eq!(slow.at_level[0], SECS(100 - 30));
    }

    /// Whatever the page does between samples, the state is the samples': several frames per
    /// sample and a page that skipped some samples (hidden) end in the same place.
    #[test]
    fn frames_between_samples_change_nothing() {
        let mut r = Run::new();
        let a = r.at_1s(0, 60, BUSY);
        assert_eq!(r.pressure.update(&r.hist), a);
        let mut hidden = Pressure::default();
        assert_eq!(hidden.update(&r.hist), a, "read once at the end");
    }

    /// Samples that left the history before the page read them are not guessed at (review
    /// finding D, M8): the stretch starts again at the oldest sample still there, so it is never
    /// longer than what was seen. A history of 8 samples, read each second from 0 to 10 s while
    /// busy, then not until 30 s (the window was not drawn): 7 s (the 8 samples there), not 30 s,
    /// although no sample is more than MAX_GAP from the one before.
    #[test]
    fn samples_the_page_never_saw_end_the_stretch() {
        let mut r = Run::with_capacity(8);
        r.at_1s(0, 10, BUSY);
        for t in 11..=30 {
            r.push(t as f64, Some(Duration::from_secs(1)), BUSY);
        }
        let read = r.pressure.update(&r.hist);
        assert_eq!((read.cpu, read.at_level[0]), (SECS(7), SECS(7)), "critical for 7 s seen, shown Elevated (under 30 s)");
        // Read in time, the same history gives the whole stretch.
        let mut every = Run::with_capacity(8);
        let whole = every.at_1s(0, 40, BUSY);
        assert_eq!((whole.cpu, whole.at_level[0]), (SECS(40), SECS(10)));
    }

    /// A history with fewer samples pushed than the pressure has seen is a new one (M10): the
    /// pressure starts from scratch, as a fresh one reading it would.
    #[test]
    fn a_new_history_starts_from_scratch() {
        let mut r = Run::new();
        r.at_1s(0, 60, BUSY);
        let mut new = Run::new();
        new.push(1000.0, Some(Duration::from_secs(1)), BUSY);
        new.push(1001.0, Some(Duration::from_secs(1)), BUSY);
        let got = r.pressure.update(&new.hist);
        assert_eq!(got, Pressure::default().update(&new.hist));
        assert_eq!(got.cpu, SECS(1));
    }

    /// Lasting's contract: `cpu` and `disk` are the time at the Critical level and zero when not
    /// critical (M13), and the disk waits CRITICAL_AFTER before it is shown Critical, as the CPU
    /// does (M12): after 40 s at 99 % it has been shown Critical for 10 s, not 40.
    #[test]
    fn cpu_and_disk_wait_and_count_only_critical() {
        let mut p = Pressure::default();
        let mut last = Lasting::default();
        for t in 0..=60 {
            last = p.sample(t as f64, [Some(85.0), Some(10.0), Some(85.0), None]);
        }
        assert_eq!((last.cpu, last.disk), (Duration::ZERO, Duration::ZERO), "Elevated: not critical");
        assert_eq!((last.at_level[0], last.at_level[2]), (SECS(60), SECS(60)), "but Elevated for a minute");
        let mut p = Pressure::default();
        for t in 0..=40 {
            last = p.sample(t as f64, [Some(99.0), Some(10.0), Some(99.0), None]);
        }
        assert_eq!((last.cpu, last.disk), (SECS(40), SECS(40)));
        assert_eq!((last.at_level[0], last.at_level[2]), (SECS(10), SECS(10)), "shown Critical from 30 s on, both");
        // Memory and the GPU do not wait.
        for t in 41..=50 {
            last = p.sample(t as f64, [Some(10.0), Some(95.0), Some(10.0), Some(99.0)]);
        }
        assert_eq!((last.at_level[1], last.at_level[3]), (SECS(9), SECS(9)));
    }

    /// The memory and the disk headline say how long their own resource has lasted, not the
    /// CPU's (M17, M18).
    #[test]
    fn each_headline_tells_its_own_resources_time() {
        let lasting = Lasting { cpu: SECS(300), disk: SECS(300), at_level: [SECS(240), SECS(120), SECS(45), SECS(600)] };
        assert!(health(&snap(95.0, 10.0, 10.0), &[], lasting).detail.ends_with("This has lasted 2 min."));
        assert!(health(&snap(10.0, 10.0, 95.0), &[], lasting).detail.ends_with("This has lasted 45 s."));
        assert!(health(&snap(10.0, 99.0, 10.0), &[], lasting).detail.ends_with("This has lasted 4 min."));
    }

    /// The time is said from 10 s on, in minutes from 60 s on (M19).
    #[test]
    fn lasted_starts_at_ten_seconds() {
        assert_eq!(lasted(Duration::from_millis(9_999)), "");
        assert_eq!(lasted(SECS(10)), " This has lasted 10 s.");
        assert_eq!(lasted(Duration::from_millis(59_999)), " This has lasted 59 s.");
        assert_eq!(lasted(SECS(60)), " This has lasted 1 min.");
    }

    /// Rule 41: without a CPU or disk reading the verdict does not say everything looks good; it
    /// names what it covers and what has no reading. A missing reading is never pressure, and the
    /// stretch above a limit neither starts nor ends on one.
    #[test]
    fn a_verdict_speaks_only_of_the_readings_it_has() {
        let rows = [row(1, "chrome.exe", 18.0, Some("Chrome"))];
        let mut s = snap(40.0, 20.0, 5.0);
        s.disk.active_pct = None;
        let h = health(&s, &rows, LONG);
        assert_eq!((h.level, h.headline.as_str(), h.emphasis, h.bottleneck), (Level::Good, "Memory and CPU look good.", "good", None));
        assert_eq!(h.detail, "Chrome is the busiest app right now (18% CPU). The disk has no reading.");
        s.cpu.total_pct = None;
        let h = health(&s, &[], LONG);
        assert_eq!((h.headline.as_str(), h.detail.as_str()), ("Memory looks good.", "The CPU and the disk have no reading."));
        let mut s = snap(40.0, 20.0, 5.0);
        s.cpu.total_pct = None;
        assert_eq!(health(&s, &[], LONG).headline, "Memory and disk look good.");
        // Memory still decides when it is under pressure.
        s.memory.used_pct = Some(95.0);
        s.disk.active_pct = None;
        assert_eq!(health(&s, &[], LONG).headline, "Memory is almost full.");
        // No memory reading (a failed read, rule 51): nothing is said of the memory either.
        let mut s = snap(40.0, 20.0, 5.0);
        s.memory.used_pct = None;
        let h = health(&s, &[], LONG);
        assert_eq!((h.level, h.headline.as_str(), h.detail.as_str()), (Level::Good, "CPU and disk look good.", "The memory has no reading."));
        s.disk.active_pct = None;
        assert_eq!(health(&s, &[], LONG).detail, "The memory and the disk have no reading.");
        s.cpu.total_pct = None;
        let h = health(&s, &[], LONG);
        assert_eq!((h.headline.as_str(), h.detail.as_str()), ("Nothing could be read.", "The memory, the CPU and the disk have no reading."));
        // The placeholder: nothing read yet.
        let h = health(&crate::metrics::Snapshot::default(), &[], LONG);
        assert_eq!((h.headline.as_str(), h.detail.as_str()), ("Taking the first readings.", "The memory, the CPU and the disk are measured from the next sample on."));
        // A missing disk reading inside a critical stretch neither ends nor restarts it.
        let mut p = Pressure::default();
        let disk = |p: &mut Pressure, t: u64, v: Option<f32>| p.sample(t as f64, [Some(10.0), Some(10.0), v, None]).disk;
        disk(&mut p, 0, Some(99.0));
        assert_eq!(disk(&mut p, 10, None), Duration::from_secs(0), "the length stays where the last reading left it");
        assert_eq!(disk(&mut p, 20, Some(99.0)), Duration::from_secs(20));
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
            let h = health(&s, &[], LONG);
            assert_eq!((h.level, h.headline.as_str(), h.detail.as_str()), (Level::Good, "Taking the first readings.", "The CPU and the disk are measured from the next sample on."), "seq {seq}");
            assert!(!h.headline.contains("good"), "{}", h.headline);
            assert!(h.headline.contains(h.emphasis));
        }
        // Windows' first sample has a disk reading from PDH, not yet a CPU share.
        s.disk.active_pct = Some(5.0);
        assert_eq!(health(&s, &[], LONG).detail, "The CPU is measured from the next sample on.");
        // A first sample with every reading, or memory under pressure, gives the verdict at once.
        s.cpu.total_pct = Some(20.0);
        assert_eq!(health(&s, &[], LONG).headline, "Everything looks good.");
        (s.cpu.total_pct, s.memory.used_pct) = (None, Some(95.0));
        assert_eq!(health(&s, &[], LONG).headline, "Memory is almost full.");
        // From the second sample on a missing reading cannot be measured: rule 41's wording.
        (s.seq, s.memory.used_pct) = (2, Some(40.0));
        assert_eq!(health(&s, &[], LONG).headline, "Memory and disk look good.");
    }

    #[test]
    fn the_emphasis_is_part_of_the_headline() {
        for s in [snap(10.0, 10.0, 10.0), snap(80.0, 10.0, 10.0), snap(95.0, 10.0, 10.0), snap(10.0, 85.0, 10.0), snap(10.0, 99.0, 10.0), snap(10.0, 10.0, 65.0), snap(10.0, 10.0, 95.0)] {
            let h = health(&s, &[], LONG);
            assert!(h.headline.contains(h.emphasis), "{} / {}", h.headline, h.emphasis);
        }
    }
}
