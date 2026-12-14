//! Process table model, enumeration and actions.
//!
//! The model, the action dispatcher ([`actions::run`]) and the per-OS predicates live here. One
//! backend per target supplies the [`Enumerator`] and the action primitives (`sys::{terminate,
//! suspend, resume, set_priority, set_efficiency, open_location}`): `win.rs`
//! (`NtQuerySystemInformation`, `TerminateProcess`, `NtSuspendProcess`/`NtResumeProcess`,
//! `SetPriorityClass`, EcoQoS via `SetProcessInformation`), `linux.rs` (`/proc`, signals through
//! pidfd, nice and `SCHED_IDLE`; its pure parsers in `procfs.rs`), `macos.rs` (libproc, `sysctl`,
//! signals, `setpriority`, `PRIO_DARWIN_BG`; its pure parts in `darwin.rs`) and `stub.rs` for
//! targets without a backend yet.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;
pub mod affinity;
pub mod group;
pub mod highlight;
pub mod netio;
pub mod power;
mod procfs;
pub mod tree;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as imp;
#[cfg(any(target_os = "macos", test))]
mod darwin;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
#[path = "stub.rs"]
mod imp;

pub use imp::Enumerator;
/// Moved to the metrics backend; kept here for old callers.
#[cfg(windows)]
pub use crate::metrics::query_processor_performance;

pub use crate::platform::caps::ProcCaps;
use crate::platform::{Os, OS};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, OnceLock};

/// How a backend reports that the OS refused an action for lack of rights (EPERM, ACCESS_DENIED).
pub const ACCESS_DENIED: &str = "Access denied";

/// What the process backend of this build can do (columns, menu items).
pub fn caps() -> ProcCaps {
    crate::platform::Caps::get().proc
}

/// Process, thread and handle counts of one enumeration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub processes: usize,
    pub threads: usize,
    pub handles: usize,
}

/// Processes this app put into efficiency mode, keyed by (pid, creation time).
static EFFICIENCY: LazyLock<Mutex<HashSet<(u32, i64)>>> = LazyLock::new(Default::default);

/// The (pid, creation time) of the processes this app put into efficiency mode; an
/// [`Enumerator`] sets [`ProcessRow::efficiency`] from it.
pub fn efficiency_marks() -> HashSet<(u32, i64)> {
    EFFICIENCY.lock().map(|g| g.clone()).unwrap_or_default()
}

/// Forgets the efficiency marks of processes that are gone (`alive` is false).
pub fn retain_efficiency(alive: impl Fn(&(u32, i64)) -> bool) {
    if let Ok(mut g) = EFFICIENCY.lock() {
        g.retain(|k| alive(k));
    }
}

fn mark_efficiency(key: (u32, i64), on: bool) {
    if let Ok(mut g) = EFFICIENCY.lock() {
        if on {
            g.insert(key);
        } else {
            g.remove(&key);
        }
    }
}

/// What efficiency mode is called here: EcoQoS on Windows, `SCHED_IDLE` on Linux,
/// `PRIO_DARWIN_BG` on macOS.
pub const fn efficiency_word() -> &'static str {
    match OS {
        Os::Linux => "Idle priority",
        Os::MacOs => "Background priority",
        _ => "Efficiency mode",
    }
}

/// What [`ProcessRow::handles`] counts: "handles", or "open files" (file descriptors).
pub const fn handles_word() -> &'static str {
    match OS {
        Os::Windows => "handles",
        _ => "open files",
    }
}

/// The filter tab of the operating system's own processes: "Windows", else "System".
pub const fn os_group() -> &'static str {
    match OS {
        Os::Windows => "Windows",
        _ => "System",
    }
}

/// [`os_group`] in capitals, for row badges.
pub const fn os_badge() -> &'static str {
    match OS {
        Os::Windows => "WINDOWS",
        _ => "SYSTEM",
    }
}

/// Accounts of the Unix base system and common daemons (besides `root`, `_*` and `systemd-*`).
const UNIX_SYSTEM_ACCOUNTS: [&str; 18] =
    ["daemon", "bin", "sys", "nobody", "messagebus", "dbus", "polkitd", "avahi", "colord", "rtkit", "syslog", "kernoops", "whoopsie", "gdm", "sddm", "lightdm", "chrony", "uuidd"];

/// Runs as a built-in system account: SYSTEM, LOCAL SERVICE or NETWORK SERVICE on Windows (with
/// or without the domain); root and the daemon accounts on Linux and macOS.
pub fn is_system_account(user: Option<&str>) -> bool {
    system_account(OS, user)
}

fn system_account(os: Os, user: Option<&str>) -> bool {
    let Some(user) = user else { return false };
    match os {
        Os::Windows => {
            let name = user.rsplit('\\').next().unwrap_or(user).trim();
            ["SYSTEM", "LOCAL SERVICE", "NETWORK SERVICE"].iter().any(|a| name.eq_ignore_ascii_case(a))
        }
        _ => {
            let name = user.trim();
            name == "root" || name.starts_with('_') || name.starts_with("systemd-") || UNIX_SYSTEM_ACCOUNTS.contains(&name)
        }
    }
}

/// Folders of the operating system's own programs: `%SystemRoot%` (lower case) on Windows.
fn os_roots(os: Os) -> Vec<String> {
    match os {
        Os::Windows => vec![crate::platform::system_root().trim_end_matches('\\').to_lowercase()],
        Os::Linux => ["/usr/lib/systemd", "/lib/systemd", "/usr/libexec", "/usr/sbin", "/sbin"].map(String::from).to_vec(),
        Os::MacOs => ["/System", "/usr/libexec", "/usr/sbin", "/sbin"].map(String::from).to_vec(),
        Os::Other => Vec::new(),
    }
}

/// Whether `path` lies under the folder `root`: case-insensitive below `\` on Windows (`root` in
/// lower case), exact below `/` elsewhere.
fn path_under(os: Os, path: &str, root: &str) -> bool {
    let (p, r) = (path.as_bytes(), root.as_bytes());
    if p.len() <= r.len() {
        return false;
    }
    match os {
        Os::Windows => p[..r.len()].eq_ignore_ascii_case(r) && p[r.len()] == b'\\',
        _ => &p[..r.len()] == r && p[r.len()] == b'/',
    }
}

/// A process of the operating system itself (the [`os_group`] tab): its image lies under the OS
/// folders; without a path also the Linux kernel threads (`kthreadd`, pid 2, and its children)
/// and macOS `kernel_task` (pid 0).
pub fn is_os_process(r: &ProcessRow) -> bool {
    static ROOTS: OnceLock<Vec<String>> = OnceLock::new();
    os_process(OS, r, ROOTS.get_or_init(|| os_roots(OS)))
}

fn os_process(os: Os, r: &ProcessRow, roots: &[String]) -> bool {
    match &r.path {
        Some(p) => roots.iter().any(|root| path_under(os, p, root)),
        None => match os {
            Os::Linux => r.pid == 2 || r.parent_pid == 2,
            Os::MacOs => r.pid == 0,
            _ => false,
        },
    }
}

/// A background service (the "Services" tab): a windowless process of a system account; off
/// Windows it must also have been started by init or launchd (parent pid 1).
pub fn is_service(r: &ProcessRow) -> bool {
    service(OS, r)
}

fn service(os: Os, r: &ProcessRow) -> bool {
    !r.has_window && system_account(os, r.user.as_deref()) && (os == Os::Windows || r.parent_pid == 1)
}

/// One process of one sample.
///
/// Every figure that can be missing is an `Option` (#243, rule 46): `None` where TMOP could not
/// read it (another user's process without the rights, a figure the system keeps none of for the
/// process) and for a rate before the second reading of the process list. Never 0 for that: a
/// `Some(0)` is a process read that used nothing. The accessors below ([`ProcessRow::cpu`], ...)
/// are the way from a figure to text, a CSV cell or a trend ([`crate::metrics::reading`]).
///
/// What each backend reads, and what it cannot:
/// * Windows: every figure comes from `NtQuerySystemInformation`, which reports all processes,
///   protected ones (System, Registry, Memory Compression, anti-cheat and antivirus services)
///   included. What needs `OpenProcess` and fails for those without administrator rights is
///   text: the user, image path, command line, architecture and description.
/// * Linux: `/proc/<pid>/stat` and `status` are readable for every process; `io` (disk read and
///   write) and `fd` (open files) of another user's process are not without root.
/// * macOS: `proc_pidinfo(PROC_PIDTASKALLINFO)` and `proc_pid_rusage` answer only for the
///   user's own processes (or as root): for the others there is no CPU time or share, memory,
///   threads, page faults, open files or disk I/O.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessRow {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    pub user: Option<String>,
    pub path: Option<String>,
    pub threads: Option<u32>,
    /// Handles (Windows) or open file descriptors.
    pub handles: Option<u32>,
    pub session_id: u32,
    /// The OS's own scheduling number: the NT base priority on Windows, the nice value on Linux
    /// and macOS ([`Priority::from_row`] names it).
    pub base_priority: i32,
    /// A priority class the backend already knows; when None, [`Priority::from_row`] derives
    /// it from `base_priority`.
    pub priority: Option<Priority>,
    /// Private working set (bytes) - what Windows Task Manager shows as "Memory".
    pub private_working_set: Option<u64>,
    pub working_set: Option<u64>,
    /// Commit charge (private bytes).
    pub commit: Option<u64>,
    /// Share of all logical CPUs in the sample (%).
    pub cpu_pct: Option<f32>,
    /// Total CPU time in 100 ns units (backends convert clock ticks or Mach time).
    pub cpu_time: Option<u64>,
    /// Read+write transfer rate (bytes/s); includes non-disk I/O.
    pub io_bps: Option<f64>,
    /// GPU use (%): the busiest engine type's running time on the process's behalf, as the OS
    /// counts it per process (Windows: the GPU engine counters). `None` without a reading: no
    /// per-process source on this system (macOS), a process TMOP could not read (Linux), no
    /// engine counters this sample (#243); never 0 for "no reading". Shown through
    /// [`ProcessRow::gpu`].
    pub gpu_pct: Option<f32>,
    /// Creation FILETIME (100 ns since 1601), used to detect PID reuse. Other backends give a
    /// start stamp in the same unit.
    pub create_time: i64,
    /// Efficiency mode was turned on for this process by this app.
    pub efficiency: bool,
    /// Owns a visible top-level window ("Apps" group).
    pub has_window: bool,
    pub status: Status,
    /// Read / write transfer rates (bytes/s), including non-disk I/O.
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    /// Network send / receive rates (bytes/s), loopback left out; `None` while [`netio::state`]
    /// is not `Running` and where there is no per-process source (Linux, macOS). Measured, not an
    /// estimate: the bytes the OS counted for the process (rule 45).
    pub net_send_bps: Option<f64>,
    pub net_recv_bps: Option<f64>,
    pub peak_working_set: Option<u64>,
    pub page_faults: Option<u32>,
    pub command_line: Option<String>,
    /// "x64", "x86", "ARM64" or empty when unknown.
    pub arch: &'static str,
    /// Estimated share of the CPU package power (W) in this sample ([`power::attribute`]); `None`
    /// without a package reading.
    pub power_w: Option<f32>,
    /// FileDescription of the image.
    pub description: Option<String>,
}

/// The figures of a process as readings (#243): all of them measured (counted by the OS for the
/// process) except the power, the model of [`power`]. The GPU share is the engines' running time
/// the OS counts for the process: its own attribution of counted time, not a model, so it
/// carries no estimate mark.
impl ProcessRow {
    pub fn gpu(&self) -> Reading<f32> {
        Reading::measured(self.gpu_pct)
    }

    /// Share of all logical CPUs (%).
    pub fn cpu(&self) -> Reading<f32> {
        Reading::measured(self.cpu_pct)
    }

    /// CPU time in 100 ns units.
    pub fn cpu_total(&self) -> Reading<u64> {
        Reading::measured(self.cpu_time)
    }

    /// Private working set (the Memory column).
    pub fn memory(&self) -> Reading<u64> {
        Reading::measured(self.private_working_set)
    }

    pub fn working(&self) -> Reading<u64> {
        Reading::measured(self.working_set)
    }

    pub fn peak_memory(&self) -> Reading<u64> {
        Reading::measured(self.peak_working_set)
    }

    pub fn commit_size(&self) -> Reading<u64> {
        Reading::measured(self.commit)
    }

    pub fn faults(&self) -> Reading<u32> {
        Reading::measured(self.page_faults)
    }

    pub fn thread_count(&self) -> Reading<u32> {
        Reading::measured(self.threads)
    }

    pub fn handle_count(&self) -> Reading<u32> {
        Reading::measured(self.handles)
    }

    /// Read plus write (bytes/s).
    pub fn disk(&self) -> Reading<f64> {
        Reading::measured(self.io_bps)
    }

    pub fn disk_read(&self) -> Reading<f64> {
        Reading::measured(self.read_bps)
    }

    pub fn disk_write(&self) -> Reading<f64> {
        Reading::measured(self.write_bps)
    }

    /// Sent plus received (bytes/s); a reading only with both.
    pub fn net(&self) -> Reading<f64> {
        Reading::measured(self.net_send_bps.zip(self.net_recv_bps).map(|(s, r)| s + r))
    }

    /// The "Power (est.)" share, an estimate ([`power`]).
    pub fn power(&self) -> Reading<f32> {
        Reading::estimated(self.power_w)
    }
}

use crate::metrics::reading::Reading;

/// The rates of a process from two readings of its counters (#243, rules 39 and 46), in the
/// units of the counters per second: `prev` is the reading of the last enumeration, `None` when
/// the process was not in it. Without a last enumeration at all (`elapsed_s` is `None`: the
/// first one) there is no rate. A process not in the last enumeration started since: its
/// counters started at 0 with it, inside the interval, so they are the rate's whole numerator.
/// A counter that went back (a reused PID is filtered out before, by the start time) gives 0.
pub(crate) fn counter_rate(prev: Option<u64>, now: u64, elapsed_s: Option<f64>) -> Option<f64> {
    let secs = elapsed_s.filter(|s| *s > 0.0)?;
    Some(now.saturating_sub(prev.unwrap_or(0)) as f64 / secs.max(1e-3))
}

/// CPU share (%) of all `logical` CPUs from two readings of a process's CPU time (100 ns units),
/// as [`counter_rate`].
pub(crate) fn cpu_share(prev: Option<u64>, now: u64, elapsed_s: Option<f64>, logical: usize) -> Option<f32> {
    counter_rate(prev, now, elapsed_s).map(|per_s| (per_s / 1e7 / logical.max(1) as f64 * 100.0).clamp(0.0, 100.0) as f32)
}

/// Status values: Running, Suspended, Not responding (Stopped/Exited are not shown; Unix
/// backends report a zombie as Running and a stopped process as Suspended).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    #[default]
    Running,
    Suspended,
    NotResponding,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "Running",
            Status::Suspended => "Suspended",
            Status::NotResponding => "Not responding",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    Name,
    Pid,
    Status,
    User,
    Cpu,
    Memory,
    DiskRead,
    DiskWrite,
    Threads,
    Gpu,
    PeakMemory,
    CpuTime,
    PageFaults,
    Handles,
    Priority,
    Architecture,
    CommandLine,
    Disk,
    Session,
    ParentPid,
    Commit,
    Path,
    Description,
    Network,
    /// Estimated power (#226), offered only where the CPU package power is read.
    Power,
}

impl Column {
    /// Display order; the visible-by-default columns come first.
    pub const ALL: [Column; 25] = [
        Column::Name,
        Column::Pid,
        Column::Status,
        Column::User,
        Column::Cpu,
        Column::Memory,
        Column::DiskRead,
        Column::DiskWrite,
        Column::Threads,
        Column::Gpu,
        Column::PeakMemory,
        Column::CpuTime,
        Column::PageFaults,
        Column::Handles,
        Column::Priority,
        Column::Architecture,
        Column::CommandLine,
        Column::Disk,
        Column::Session,
        Column::ParentPid,
        Column::Commit,
        Column::Path,
        Column::Description,
        Column::Network,
        Column::Power,
    ];

    /// Stable id used in `processTableHiddenColumns`, `processTableColumnWidths` and `processTableColumnOrder`.
    pub fn id(self) -> &'static str {
        match self {
            Column::Name => "name",
            Column::Pid => "pid",
            Column::Status => "status",
            Column::User => "user",
            Column::Cpu => "cpu",
            Column::Memory => "memory",
            Column::DiskRead => "diskRead",
            Column::DiskWrite => "diskWrite",
            Column::PeakMemory => "peakMemory",
            Column::PageFaults => "pageFaults",
            Column::Architecture => "architecture",
            Column::CommandLine => "commandLine",
            Column::Description => "description",
            Column::Disk => "disk",
            Column::Gpu => "gpu",
            Column::Threads => "threads",
            Column::Handles => "handles",
            Column::Session => "session",
            Column::Priority => "basePriority",
            Column::ParentPid => "parentPid",
            Column::CpuTime => "cpuTime",
            Column::Commit => "commitSize",
            Column::Path => "imagePath",
            Column::Network => "network",
            Column::Power => "powerEstimate",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Column::Name => "Name",
            Column::Pid => "PID",
            Column::Status => "Status",
            Column::User => "User name",
            Column::Cpu => "CPU",
            Column::Memory => "Memory",
            Column::DiskRead => "Disk read",
            Column::DiskWrite => "Disk write",
            Column::PeakMemory => "Peak memory",
            Column::PageFaults => "Page faults",
            Column::Architecture => "Architecture",
            Column::CommandLine => "Command",
            Column::Description => "Description",
            Column::Disk => "Disk",
            Column::Gpu => "GPU",
            Column::Threads => "Threads",
            Column::Handles => "Handles",
            Column::Session => "Session",
            Column::Priority => "Priority",
            Column::ParentPid => "Parent PID",
            Column::CpuTime => "CPU time",
            Column::Commit => "Commit size",
            Column::Path => "Image path",
            Column::Network => "Network",
            Column::Power => "Power (est.)",
        }
    }

    pub fn default_width(self) -> f32 {
        match self {
            Column::Name => 160.0,
            Column::Path | Column::CommandLine => 300.0,
            Column::Description => 220.0,
            Column::User => 82.0,
            Column::Pid => 52.0,
            Column::Status | Column::Architecture => 70.0,
            Column::Cpu | Column::Gpu | Column::Threads | Column::Handles | Column::Priority | Column::Session => 56.0,
            Column::Memory | Column::DiskRead | Column::DiskWrite | Column::Disk | Column::Network => 76.0,
            // Room for its title and the sort arrow ("POWER (EST.) ↓", about 100 px at 11 pt).
            Column::Power => 120.0,
            _ => 84.0,
        }
    }

    /// Hidden unless the user enables them.
    pub fn hidden_by_default(self) -> bool {
        matches!(self, Column::Disk | Column::Session | Column::ParentPid | Column::Commit | Column::Path | Column::Description | Column::Network | Column::Power)
    }

    pub fn numeric(self) -> bool {
        !matches!(self, Column::Name | Column::User | Column::Path | Column::Status | Column::Architecture | Column::CommandLine | Column::Description)
    }
}

/// The order of `a` and `b` by `col`, smallest first. No reading sorts below every figure (rule
/// 48; `Option`'s order puts `None` first, and [`sort_key`] maps it below every number), and the
/// order is total: no NaN reaches a comparison.
pub fn compare(a: &ProcessRow, b: &ProcessRow, col: Column) -> Ordering {
    match col {
        Column::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)),
        Column::Pid => a.pid.cmp(&b.pid),
        Column::Status => a.status.cmp(&b.status),
        Column::User => a.user.cmp(&b.user),
        Column::Architecture => a.arch.cmp(b.arch),
        Column::CommandLine => a.command_line.cmp(&b.command_line),
        Column::Description => a.description.cmp(&b.description),
        Column::Session => a.session_id.cmp(&b.session_id),
        Column::Priority => a.base_priority.cmp(&b.base_priority),
        Column::ParentPid => a.parent_pid.cmp(&b.parent_pid),
        Column::Path => a.path.cmp(&b.path),
        _ => sort_key(a, col).total_cmp(&sort_key(b, col)),
    }
}

/// The figure of `r` a numeric column sorts by: below every figure (`-inf`) for no reading (rule
/// 48). Not finite values do not occur (the readings drop them).
pub fn sort_key(r: &ProcessRow, col: Column) -> f64 {
    let v = match col {
        Column::Cpu => r.cpu().value().map(f64::from),
        Column::Memory => r.memory().value().map(|v| v as f64),
        Column::DiskRead => r.disk_read().value(),
        Column::DiskWrite => r.disk_write().value(),
        Column::Disk => r.disk().value(),
        Column::Network => r.net().value(),
        Column::Gpu => r.gpu().value().map(f64::from),
        Column::Power => r.power().value().map(f64::from),
        Column::PeakMemory => r.peak_memory().value().map(|v| v as f64),
        Column::PageFaults => r.faults().value().map(f64::from),
        Column::Threads => r.thread_count().value().map(f64::from),
        Column::Handles => r.handle_count().value().map(f64::from),
        Column::CpuTime => r.cpu_total().value().map(|v| v as f64),
        Column::Commit => r.commit_size().value().map(|v| v as f64),
        Column::Pid => Some(f64::from(r.pid)),
        Column::ParentPid => Some(f64::from(r.parent_pid)),
        Column::Session => Some(f64::from(r.session_id)),
        Column::Priority => Some(f64::from(r.base_priority)),
        _ => None,
    };
    v.unwrap_or(f64::NEG_INFINITY)
}

/// `pid` and all descendants (children first), using parent links validated by
/// creation time (a child must have been created after its parent).
pub fn tree_of(rows: &[ProcessRow], pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    fn walk(rows: &[ProcessRow], pid: u32, out: &mut Vec<u32>, depth: usize) {
        if depth > 64 || out.contains(&pid) {
            return;
        }
        let Some(parent) = rows.iter().find(|r| r.pid == pid) else { return };
        for child in rows.iter().filter(|r| r.parent_pid == pid && r.pid != pid && r.create_time >= parent.create_time) {
            walk(rows, child.pid, out, depth + 1);
        }
        out.push(pid);
    }
    walk(rows, pid, &mut out, 0);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Idle,
    BelowNormal,
    Normal,
    AboveNormal,
    High,
    Realtime,
}

impl Priority {
    pub const ALL: [Priority; 6] =
        [Priority::Realtime, Priority::High, Priority::AboveNormal, Priority::Normal, Priority::BelowNormal, Priority::Idle];
    pub fn label(self) -> &'static str {
        match self {
            Priority::Idle => "Low",
            Priority::BelowNormal => "Below normal",
            Priority::Normal => "Normal",
            Priority::AboveNormal => "Above normal",
            Priority::High => "High",
            Priority::Realtime => "Realtime",
        }
    }

    /// The nice value a Unix backend sets for this class. Realtime has none; -20 comes closest.
    pub const fn nice(self) -> i32 {
        match self {
            Priority::Idle => 19,
            Priority::BelowNormal => 10,
            Priority::Normal => 0,
            Priority::AboveNormal => -5,
            Priority::High => -10,
            Priority::Realtime => -20,
        }
    }

    /// The class of `r` ([`ProcessRow::base_priority`]), when it is exactly one of the classes.
    pub fn from_row(r: &ProcessRow) -> Option<Priority> {
        r.priority.or_else(|| Self::from_value(OS, r.base_priority))
    }

    fn from_value(os: Os, v: i32) -> Option<Priority> {
        match os {
            Os::Windows => match v {
                4 => Some(Priority::Idle),
                6 => Some(Priority::BelowNormal),
                8 => Some(Priority::Normal),
                10 => Some(Priority::AboveNormal),
                13 => Some(Priority::High),
                24 => Some(Priority::Realtime),
                _ => None,
            },
            // A nice of -20 is not Realtime.
            _ => Priority::ALL.into_iter().filter(|p| *p != Priority::Realtime).find(|p| p.nice() == v),
        }
    }
}

/// A signal of the "Send signal" submenu (Linux and macOS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Term,
    Kill,
    Int,
    Hup,
    Quit,
    Usr1,
    Usr2,
    Stop,
    Cont,
}

impl Signal {
    pub const ALL: [Signal; 9] = [Signal::Term, Signal::Kill, Signal::Int, Signal::Hup, Signal::Quit, Signal::Usr1, Signal::Usr2, Signal::Stop, Signal::Cont];

    /// The name without `SIG`, as `kill -s` takes it.
    pub const fn short(self) -> &'static str {
        match self {
            Signal::Term => "TERM",
            Signal::Kill => "KILL",
            Signal::Int => "INT",
            Signal::Hup => "HUP",
            Signal::Quit => "QUIT",
            Signal::Usr1 => "USR1",
            Signal::Usr2 => "USR2",
            Signal::Stop => "STOP",
            Signal::Cont => "CONT",
        }
    }

    pub fn name(self) -> String {
        format!("SIG{}", self.short())
    }

    /// The number on this platform (USR1, USR2, STOP and CONT differ between Linux and macOS).
    #[cfg(unix)]
    pub const fn number(self) -> Option<i32> {
        Some(match self {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
            Signal::Int => libc::SIGINT,
            Signal::Hup => libc::SIGHUP,
            Signal::Quit => libc::SIGQUIT,
            Signal::Usr1 => libc::SIGUSR1,
            Signal::Usr2 => libc::SIGUSR2,
            Signal::Stop => libc::SIGSTOP,
            Signal::Cont => libc::SIGCONT,
        })
    }

    #[cfg(not(unix))]
    pub const fn number(self) -> Option<i32> {
        None
    }

    /// The menu label: `SIGHUP (1)`.
    pub fn label(self) -> String {
        match self.number() {
            Some(n) => format!("SIG{} ({n})", self.short()),
            None => self.name(),
        }
    }

    /// Whether the process ends by default on it, so picking it asks first like End task.
    pub const fn ends(self) -> bool {
        matches!(self, Signal::Term | Signal::Kill | Signal::Int | Signal::Hup | Signal::Quit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    EndTask,
    EndTree,
    Suspend,
    Resume,
    SetPriority(Priority),
    Efficiency(bool),
    OpenFileLocation,
    /// The shell's file Properties dialog of the executable (Windows).
    Properties,
    /// Exactly this one signal (Linux and macOS): no SIGCONT first, no SIGKILL after.
    Signal(Signal),
}

impl Action {
    /// Whether a backend with `caps` can do this.
    pub fn supported(self, caps: &ProcCaps) -> bool {
        match self {
            Action::Suspend | Action::Resume => caps.suspend,
            Action::Efficiency(_) => caps.efficiency,
            Action::SetPriority(Priority::Realtime) => caps.realtime,
            Action::Properties => caps.properties,
            Action::Signal(_) => caps.signals,
            _ => true,
        }
    }
}

impl Column {
    /// Whether a backend with `caps` fills this column (the others are not offered).
    pub fn supported(self, caps: &ProcCaps) -> bool {
        match self {
            Column::Handles => caps.handles,
            Column::Session => caps.session,
            Column::Architecture => caps.arch,
            Column::Gpu => caps.gpu,
            Column::Network => caps.network,
            _ => true,
        }
    }
}

pub mod actions {
    use super::{caps, imp, mark_efficiency, tree_of, Action, Priority, ProcCaps, ProcessRow, Signal};

    /// The primitives [`run`] drives: the backend's `sys` functions, or a fake in tests. `start`
    /// is the target's [`ProcessRow::create_time`]: a backend that addresses processes by pid
    /// alone (Unix) checks it, so a reused pid is never hit.
    pub(crate) trait Sys {
        fn terminate(&self, pid: u32, start: i64) -> Result<(), String>;
        fn suspend(&self, pid: u32, start: i64) -> Result<(), String>;
        fn resume(&self, pid: u32, start: i64) -> Result<(), String>;
        fn set_priority(&self, pid: u32, start: i64, p: Priority) -> Result<(), String>;
        fn set_efficiency(&self, pid: u32, start: i64, on: bool) -> Result<(), String>;
        fn open_location(&self, path: &str) -> Result<(), String>;
        fn properties(&self, path: &str) -> Result<(), String>;
        fn signal(&self, pid: u32, start: i64, sig: Signal) -> Result<(), String>;
    }

    struct Native;

    impl Sys for Native {
        fn terminate(&self, pid: u32, start: i64) -> Result<(), String> {
            imp::sys::terminate(pid, start)
        }
        fn suspend(&self, pid: u32, start: i64) -> Result<(), String> {
            imp::sys::suspend(pid, start)
        }
        fn resume(&self, pid: u32, start: i64) -> Result<(), String> {
            imp::sys::resume(pid, start)
        }
        fn set_priority(&self, pid: u32, start: i64, p: Priority) -> Result<(), String> {
            imp::sys::set_priority(pid, start, p)
        }
        fn set_efficiency(&self, pid: u32, start: i64, on: bool) -> Result<(), String> {
            imp::sys::set_efficiency(pid, start, on)
        }
        fn open_location(&self, path: &str) -> Result<(), String> {
            imp::sys::open_location(path)
        }
        #[cfg(windows)]
        fn properties(&self, path: &str) -> Result<(), String> {
            imp::sys::properties(path)
        }
        #[cfg(not(windows))]
        fn properties(&self, _path: &str) -> Result<(), String> {
            Err(format!("not available on {}", crate::platform::os_name()))
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn signal(&self, pid: u32, start: i64, sig: Signal) -> Result<(), String> {
            imp::sys::send_signal(pid, start, sig.number().ok_or("unknown signal")?)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        fn signal(&self, _pid: u32, _start: i64, _sig: Signal) -> Result<(), String> {
            Err(format!("not available on {}", crate::platform::os_name()))
        }
    }

    /// Runs `action` against `row`; `rows` is needed for process trees.
    pub fn run(action: Action, row: &ProcessRow, rows: &[ProcessRow]) -> Result<String, String> {
        run_with(&Native, &caps(), action, row, rows)
    }

    pub(crate) fn run_with(sys: &impl Sys, caps: &ProcCaps, action: Action, row: &ProcessRow, rows: &[ProcessRow]) -> Result<String, String> {
        if !action.supported(caps) {
            return Err(format!("not available on {}", crate::platform::os_name()));
        }
        let start_of = |pid: u32| if pid == row.pid { row.create_time } else { rows.iter().find(|r| r.pid == pid).map_or(0, |r| r.create_time) };
        let end = |pid: u32| if pid == std::process::id() { Err("refusing to terminate TMOP itself".to_string()) } else { sys.terminate(pid, start_of(pid)) };
        match action {
            Action::EndTask => end(row.pid).map(|_| format!("Ended {} ({})", row.name, row.pid)),
            Action::EndTree => {
                let pids = tree_of(rows, row.pid);
                let failed: Vec<String> = pids.iter().filter_map(|p| end(*p).err().map(|e| format!("{p}: {e}"))).collect();
                if failed.is_empty() {
                    Ok(format!("Ended {} process(es)", pids.len()))
                } else {
                    Err(failed.join("; "))
                }
            }
            Action::Suspend => sys.suspend(row.pid, row.create_time).map(|_| format!("Suspended {}", row.name)),
            Action::Resume => sys.resume(row.pid, row.create_time).map(|_| format!("Resumed {}", row.name)),
            Action::SetPriority(p) => sys.set_priority(row.pid, row.create_time, p).map(|_| format!("{} priority: {}", row.name, p.label())),
            Action::Efficiency(on) => {
                sys.set_efficiency(row.pid, row.create_time, on)?;
                mark_efficiency((row.pid, row.create_time), on);
                Ok(format!("{} {} for {}", super::efficiency_word(), if on { "on" } else { "off" }, row.name))
            }
            Action::OpenFileLocation => match &row.path {
                Some(p) => sys.open_location(p).map(|_| String::new()),
                None => Err("Image path unavailable".into()),
            },
            Action::Properties => match &row.path {
                Some(p) => sys.properties(p).map(|_| String::new()),
                None => Err("Image path unavailable".into()),
            },
            Action::Signal(sig) if row.pid == std::process::id() => Err(format!("refusing to send {} to TMOP itself", sig.name())),
            Action::Signal(sig) => sys.signal(row.pid, row.create_time, sig).map(|_| format!("Sent {} to {} ({})", sig.name(), row.name, row.pid)),
        }
    }
}

/// The address of a web search for a process name: only the image name goes out, never its path or
/// command line.
pub fn search_url(name: &str) -> String {
    let mut url = String::from("https://www.bing.com/search?q=");
    for b in name.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

/// Whether a services list holds a service that runs in the process `pid` (0 is "not running").
pub fn hosts_services(pids: impl IntoIterator<Item = u32>, pid: u32) -> bool {
    pid != 0 && pids.into_iter().any(|p| p == pid)
}

/// Memory dumps of a process (Windows: `MiniDumpWriteDump`).
pub mod dump {
    use std::path::{Path, PathBuf};

    /// The file name of a dump of `name`: the image name without characters a file name cannot
    /// hold, with `.DMP` (`svchost.exe` becomes `svchost.exe.DMP`), or `process.DMP` for nothing
    /// usable. `n` > 0 numbers it: `svchost.exe (2).DMP`.
    pub fn file_name(name: &str, n: u32) -> String {
        let stem: String = name.trim().chars().filter(|c| !c.is_control() && !"<>:\"\\/|?*".contains(*c)).collect();
        let stem = stem.trim().trim_end_matches('.');
        let stem = if stem.is_empty() { "process" } else { stem };
        if n == 0 {
            format!("{stem}.DMP")
        } else {
            format!("{stem} ({n}).DMP")
        }
    }

    /// The first file in `dir` for a dump of `name` that `taken` does not report as existing.
    pub fn free_path(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
        (0u32..).map(|n| dir.join(file_name(name, n))).find(|p| !taken(p)).expect("an unbounded range")
    }

    /// Writes a full memory dump of `pid` into `dir` (never over an existing file) and returns
    /// where it went; `start` is the row create_time, re-checked against the live process (0: unknown, unchecked). Blocks while the dump is written: call it off the UI thread.
    #[cfg(windows)]
    pub fn create(pid: u32, start: i64, name: &str, dir: &Path) -> Result<PathBuf, String> {
        if pid == std::process::id() {
            return Err("refusing to dump TMOP itself".into());
        }
        super::imp::sys::create_dump(pid, start, name, dir)
    }

    #[cfg(not(windows))]
    pub fn create(_pid: u32, _start: i64, _name: &str, _dir: &Path) -> Result<PathBuf, String> {
        Err(format!("not available on {}", crate::platform::os_name()))
    }
}

/// Retrying an action the OS refused ([`ACCESS_DENIED`]) as administrator: through `pkexec` on
/// Linux (one `kill` or `renice` run from an argument vector, never a shell string). Never
/// offered elsewhere.
pub mod elevated {
    #[cfg(target_os = "linux")]
    pub use super::imp::elevated::{offered, run};

    #[cfg(not(target_os = "linux"))]
    use super::{Action, ProcessRow};

    /// Whether the failure `err` of `action` can be retried as administrator here.
    #[cfg(not(target_os = "linux"))]
    pub fn offered(_action: Action, _err: &str) -> bool {
        false
    }

    /// Runs `action` on `row` (its tree from `rows`) as administrator. Blocks until the
    /// authorization prompt is answered; call it off the UI thread.
    #[cfg(not(target_os = "linux"))]
    pub fn run(_action: Action, _row: &ProcessRow, _rows: &[ProcessRow]) -> Result<String, String> {
        Err(format!("not available on {}", crate::platform::os_name()))
    }
}

pub fn format_bytes(b: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn format_rate(bps: f64) -> String {
    format!("{}/s", format_bytes(bps))
}

/// `%llu:%02llu:%02llu` style CPU time.
pub fn format_cpu_time(t100ns: u64) -> String {
    let s = t100ns / 10_000_000;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, ppid: u32, ct: i64) -> ProcessRow {
        ProcessRow { pid, parent_pid: ppid, create_time: ct, name: format!("p{pid}"), ..Default::default() }
    }

    /// Rates of one process between two enumerations (#243, rule 46): none before the second
    /// enumeration; a process seen before from the difference; one that started since from its
    /// counters alone (they started at 0 inside the interval), so a new process is not "no
    /// reading" for a sample.
    #[test]
    fn rates_need_two_enumerations_and_a_new_process_counts_from_zero() {
        assert_eq!(counter_rate(None, 500, None), None, "the first enumeration");
        assert_eq!(counter_rate(Some(100), 500, Some(2.0)), Some(200.0));
        assert_eq!(counter_rate(None, 500, Some(2.0)), Some(250.0), "started since the last one");
        assert_eq!(counter_rate(Some(900), 500, Some(2.0)), Some(0.0), "a counter never runs back");
        // 1 s of CPU time (1e7 x 100 ns) in 2 s on 4 logical processors: 12.5 %.
        assert_eq!(cpu_share(Some(0), 10_000_000, Some(2.0), 4), Some(12.5));
        assert_eq!(cpu_share(Some(0), 10_000_000, None, 4), None);
        // A real 0 stays 0.
        assert_eq!(cpu_share(Some(7), 7, Some(1.0), 4), Some(0.0));
    }

    /// No reading sorts below every figure, 0 included (rule 48).
    #[test]
    fn no_reading_sorts_below_zero() {
        let mut a = row(1, 0, 1);
        a.cpu_pct = None;
        let mut b = row(2, 0, 1);
        b.cpu_pct = Some(0.0);
        assert_eq!(compare(&a, &b, Column::Cpu), Ordering::Less);
        assert_eq!(compare(&b, &a, Column::Cpu), Ordering::Greater);
        assert_eq!(compare(&a, &a, Column::Memory), Ordering::Equal);
    }

    #[test]
    fn tree_walk_respects_creation_order() {
        let rows = vec![row(1, 0, 10), row(2, 1, 20), row(3, 2, 30), row(4, 1, 5) /* reused pid, older */];
        assert_eq!(tree_of(&rows, 1), vec![3, 2, 1]);
    }

    #[test]
    fn search_url_encodes_only_the_name() {
        assert_eq!(search_url("svchost.exe"), "https://www.bing.com/search?q=svchost.exe");
        assert_eq!(search_url(" My App & Co+1.exe "), "https://www.bing.com/search?q=My%20App%20%26%20Co%2B1.exe");
        assert_eq!(search_url("caf\u{e9}"), "https://www.bing.com/search?q=caf%C3%A9");
    }

    #[test]
    fn services_are_found_by_pid() {
        assert!(hosts_services([0, 5, 8], 8));
        assert!(!hosts_services([0, 5, 8], 6));
        assert!(!hosts_services([0, 5], 0), "a stopped service has pid 0");
        assert!(!hosts_services([], 8));
    }

    #[test]
    fn dump_names_do_not_clobber() {
        use std::path::Path;
        assert_eq!(dump::file_name("svchost.exe", 0), "svchost.exe.DMP");
        assert_eq!(dump::file_name("a<b>:c/d\\e|f?g*h\"", 0), "abcdefgh.DMP");
        assert_eq!(dump::file_name("  ", 0), "process.DMP");
        assert_eq!(dump::file_name("x.exe", 2), "x.exe (2).DMP");
        let dir = Path::new("tmp");
        let taken = [dir.join("x.exe.DMP"), dir.join("x.exe (1).DMP")];
        assert_eq!(dump::free_path(dir, "x.exe", |p| taken.iter().any(|t| t == p)), dir.join("x.exe (2).DMP"));
        assert_eq!(dump::free_path(dir, "y.exe", |p| taken.iter().any(|t| t == p)), dir.join("y.exe.DMP"));
    }

    /// Dumps a child this test starts itself (never another process) into a folder of its own.
    #[cfg(windows)]
    #[test]
    fn dumps_a_child_process_without_clobbering() {
        let dir = std::env::temp_dir().join(format!("tmop-dump-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut child, _) = win::tests::started_child();
        let first = dump::create(child.id(), 0, "ping.exe", &dir);
        let second = dump::create(child.id(), 0, "ping.exe", &dir);
        let _ = child.kill();
        let _ = child.wait();
        let own = dump::create(std::process::id(), 0, "tmop", &dir);
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(first.file_name().unwrap(), "ping.exe.DMP");
        assert_eq!(second.file_name().unwrap(), "ping.exe (1).DMP");
        assert!(std::fs::metadata(&first).unwrap().len() > 0);
        assert!(own.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn properties_need_a_path_and_the_cap() {
        let sys = FakeSys::default();
        let mut r = row(5, 1, 1);
        assert_eq!(actions::run_with(&sys, &ALL_CAPS, Action::Properties, &r, &[]).unwrap_err(), "Image path unavailable");
        r.path = Some("C:\\x\\a.exe".into());
        assert!(actions::run_with(&sys, &ALL_CAPS, Action::Properties, &r, &[]).is_ok());
        assert_eq!(sys.calls(), vec!["properties C:\\x\\a.exe"]);
        let none = ProcCaps { properties: false, ..ALL_CAPS };
        assert!(actions::run_with(&sys, &none, Action::Properties, &r, &[]).is_err());
        assert_eq!(sys.calls().len(), 1);
    }

    #[test]
    fn signals_go_out_once_and_only_where_supported() {
        use crate::platform::Caps;
        let rows = [row(900_001, 0, 10)];
        let sys = FakeSys::default();
        let unix = Caps::LINUX.proc;
        assert_eq!(actions::run_with(&sys, &unix, Action::Signal(Signal::Hup), &rows[0], &rows).unwrap(), "Sent SIGHUP to p900001 (900001)");
        assert_eq!(actions::run_with(&sys, &Caps::MACOS.proc, Action::Signal(Signal::Kill), &rows[0], &rows).unwrap(), "Sent SIGKILL to p900001 (900001)");
        // Exactly one call each: no CONT before, no KILL after.
        assert_eq!(sys.calls(), ["signal 900001@10 HUP", "signal 900001@10 KILL"]);
        for caps in [Caps::WINDOWS.proc, Caps::OTHER.proc] {
            for s in Signal::ALL {
                assert!(!Action::Signal(s).supported(&caps));
                assert!(actions::run_with(&sys, &caps, Action::Signal(s), &rows[0], &rows).unwrap_err().starts_with("not available on"));
            }
        }
        assert_eq!(sys.calls().len(), 2);
        // A refusal comes back as the backend's error (the retry keys on it); TMOP itself is never signalled.
        let refusing = FakeSys { fail: vec![900_001], ..Default::default() };
        assert_eq!(actions::run_with(&refusing, &unix, Action::Signal(Signal::Usr1), &rows[0], &rows).unwrap_err(), ACCESS_DENIED);
        let me = row(std::process::id(), 1, 5);
        assert!(actions::run_with(&sys, &unix, Action::Signal(Signal::Term), &me, &[]).unwrap_err().contains("TMOP itself"));
        assert_eq!(sys.calls().len(), 2);
    }

    #[test]
    fn signal_names_and_labels() {
        assert_eq!(Signal::Hup.name(), "SIGHUP");
        assert_eq!(Signal::ALL.map(Signal::short), ["TERM", "KILL", "INT", "HUP", "QUIT", "USR1", "USR2", "STOP", "CONT"]);
        #[cfg(unix)]
        {
            assert_eq!(Signal::Hup.label(), "SIGHUP (1)");
            assert_eq!(Signal::Kill.label(), "SIGKILL (9)");
            assert_eq!(Signal::Usr1.number(), Some(libc::SIGUSR1));
        }
        #[cfg(not(unix))]
        assert_eq!(Signal::Hup.label(), "SIGHUP");
        assert!(Signal::Term.ends() && Signal::Kill.ends() && !Signal::Stop.ends() && !Signal::Cont.ends() && !Signal::Usr1.ends());
    }

    #[test]
    fn formatting() {
        assert_eq!(format_bytes(512.0), "512 B");
        assert_eq!(format_bytes(1536.0), "1.5 KB");
        assert_eq!(format_cpu_time(36_610 * 10_000_000), "10:10:10");
    }

    /// Records the primitives it is asked for; pids in `fail` are refused.
    #[derive(Default)]
    struct FakeSys {
        calls: std::cell::RefCell<Vec<String>>,
        fail: Vec<u32>,
    }

    impl FakeSys {
        fn call(&self, what: String, pid: u32) -> Result<(), String> {
            self.calls.borrow_mut().push(what);
            if self.fail.contains(&pid) {
                Err("Access denied".into())
            } else {
                Ok(())
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl actions::Sys for FakeSys {
        fn terminate(&self, pid: u32, start: i64) -> Result<(), String> {
            self.call(format!("terminate {pid}@{start}"), pid)
        }
        fn suspend(&self, pid: u32, _start: i64) -> Result<(), String> {
            self.call(format!("suspend {pid}"), pid)
        }
        fn resume(&self, pid: u32, _start: i64) -> Result<(), String> {
            self.call(format!("resume {pid}"), pid)
        }
        fn set_priority(&self, pid: u32, _start: i64, p: Priority) -> Result<(), String> {
            self.call(format!("priority {pid} {}", p.label()), pid)
        }
        fn set_efficiency(&self, pid: u32, _start: i64, on: bool) -> Result<(), String> {
            self.call(format!("efficiency {pid} {on}"), pid)
        }
        fn open_location(&self, path: &str) -> Result<(), String> {
            self.call(format!("open {path}"), 0)
        }
        fn properties(&self, path: &str) -> Result<(), String> {
            self.call(format!("properties {path}"), 0)
        }
        fn signal(&self, pid: u32, start: i64, sig: Signal) -> Result<(), String> {
            self.call(format!("signal {pid}@{start} {}", sig.short()), pid)
        }
    }

    const ALL_CAPS: ProcCaps = crate::platform::Caps::WINDOWS.proc;

    #[test]
    fn dispatcher_drives_the_backend() {
        use actions::run_with;
        let me = std::process::id();
        // A tree with TMOP inside: everything else ends, children first; TMOP and a refused pid fail.
        let rows = vec![row(900_001, 0, 10), row(900_002, 900_001, 20), row(me, 900_001, 30), row(900_003, 900_002, 40)];
        let sys = FakeSys { fail: vec![900_003], ..Default::default() };
        let err = run_with(&sys, &ALL_CAPS, Action::EndTree, &rows[0], &rows).unwrap_err();
        assert_eq!(sys.calls(), ["terminate 900003@40", "terminate 900002@20", "terminate 900001@10"]);
        assert!(err.contains("900003: Access denied") && err.contains(&format!("{me}: refusing")), "{err}");
        let sys = FakeSys::default();
        assert_eq!(run_with(&sys, &ALL_CAPS, Action::EndTask, &rows[1], &rows).unwrap(), "Ended p900002 (900002)");
        assert!(run_with(&sys, &ALL_CAPS, Action::EndTask, &rows[2], &rows).is_err());
        assert_eq!(run_with(&sys, &ALL_CAPS, Action::SetPriority(Priority::High), &rows[1], &rows).unwrap(), "p900002 priority: High");
        assert_eq!(run_with(&sys, &ALL_CAPS, Action::Suspend, &rows[1], &rows).unwrap(), "Suspended p900002");
        assert_eq!(run_with(&sys, &ALL_CAPS, Action::OpenFileLocation, &rows[1], &rows).unwrap_err(), "Image path unavailable");
        let with_path = ProcessRow { path: Some("/x/y".into()), ..rows[1].clone() };
        assert!(run_with(&sys, &ALL_CAPS, Action::OpenFileLocation, &with_path, &rows).is_ok());
        assert_eq!(sys.calls(), ["terminate 900002@20", "priority 900002 High", "suspend 900002", "open /x/y"]);

        // Efficiency mode is remembered per (pid, creation time) until turned off.
        let key = (rows[1].pid, rows[1].create_time);
        assert!(run_with(&sys, &ALL_CAPS, Action::Efficiency(true), &rows[1], &rows).unwrap().ends_with(" on for p900002"));
        assert!(efficiency_marks().contains(&key));
        run_with(&sys, &ALL_CAPS, Action::Efficiency(false), &rows[1], &rows).unwrap();
        assert!(!efficiency_marks().contains(&key));
        // A failed call marks nothing.
        let refusing = FakeSys { fail: vec![900_002], ..Default::default() };
        assert!(run_with(&refusing, &ALL_CAPS, Action::Efficiency(true), &rows[1], &rows).is_err());
        assert!(!efficiency_marks().contains(&key));

        // What the backend cannot do is refused without asking it.
        let none = crate::platform::Caps::OTHER.proc;
        let sys = FakeSys::default();
        for a in [Action::Suspend, Action::Resume, Action::Efficiency(true), Action::SetPriority(Priority::Realtime)] {
            assert!(run_with(&sys, &none, a, &rows[1], &rows).unwrap_err().starts_with("not available on"));
        }
        assert!(sys.calls().is_empty());
        assert!(Action::SetPriority(Priority::Idle).supported(&none) && Action::EndTree.supported(&none));
    }

    #[test]
    fn priority_classes_per_os() {
        assert_eq!(Priority::from_value(Os::Windows, 8), Some(Priority::Normal));
        assert_eq!(Priority::from_value(Os::Windows, 24), Some(Priority::Realtime));
        assert_eq!(Priority::from_value(Os::Windows, 7), None);
        assert_eq!(Priority::from_value(Os::Linux, 19), Some(Priority::Idle));
        assert_eq!(Priority::from_value(Os::MacOs, -10), Some(Priority::High));
        assert_eq!(Priority::from_value(Os::Linux, -20), None);
        assert_eq!(Priority::from_value(Os::Linux, 8), None);
        for p in Priority::ALL.into_iter().filter(|p| *p != Priority::Realtime) {
            assert_eq!(Priority::from_value(Os::Linux, p.nice()), Some(p));
        }
    }

    #[test]
    fn system_accounts_per_os() {
        let w = |u| system_account(Os::Windows, Some(u));
        assert!(w("SYSTEM") && w(r"NT AUTHORITY\Local Service") && w("network service"));
        assert!(!w("alex") && !w("root") && !system_account(Os::Windows, None));
        let l = |u| system_account(Os::Linux, Some(u));
        assert!(l("root") && l("systemd-resolve") && l("messagebus") && l("_windowserver"));
        assert!(!l("alex") && !l("SYSTEM") && !l("rooted"));
    }

    #[test]
    fn os_processes_per_os() {
        let at = |path: Option<&str>| ProcessRow { pid: 50, parent_pid: 1, path: path.map(String::from), ..Default::default() };
        let win = [r"c:\windows".to_string()];
        assert!(os_process(Os::Windows, &at(Some(r"C:\Windows\System32\svchost.exe")), &win));
        assert!(!os_process(Os::Windows, &at(Some(r"C:\Windows2\x.exe")), &win) && !os_process(Os::Windows, &at(Some(r"C:\Program Files\x.exe")), &win));
        assert!(!os_process(Os::Windows, &at(None), &win));
        let linux = os_roots(Os::Linux);
        assert!(os_process(Os::Linux, &at(Some("/usr/lib/systemd/systemd-journald")), &linux));
        assert!(!os_process(Os::Linux, &at(Some("/usr/bin/firefox")), &linux) && !os_process(Os::Linux, &at(Some("/usr/sbinx/y")), &linux));
        assert!(!os_process(Os::Linux, &at(Some("/USR/SBIN/sshd")), &linux));
        let kworker = ProcessRow { pid: 80, parent_pid: 2, ..Default::default() };
        assert!(os_process(Os::Linux, &kworker, &linux) && !os_process(Os::Linux, &at(None), &linux));
        let mac = os_roots(Os::MacOs);
        assert!(os_process(Os::MacOs, &at(Some("/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder")), &mac));
        assert!(os_process(Os::MacOs, &ProcessRow::default(), &mac) && !os_process(Os::MacOs, &at(Some("/Applications/X.app/x")), &mac));
    }

    #[test]
    fn services_per_os() {
        let svc = ProcessRow { pid: 700, parent_pid: 600, user: Some("SYSTEM".into()), ..Default::default() };
        assert!(service(Os::Windows, &svc));
        assert!(!service(Os::Windows, &ProcessRow { has_window: true, ..svc.clone() }));
        let daemon = ProcessRow { pid: 700, parent_pid: 1, user: Some("root".into()), ..Default::default() };
        assert!(service(Os::Linux, &daemon) && service(Os::MacOs, &daemon));
        assert!(!service(Os::Linux, &ProcessRow { parent_pid: 650, ..daemon.clone() }));
        assert!(!service(Os::Linux, &ProcessRow { user: Some("alex".into()), ..daemon.clone() }));
    }

    #[test]
    fn columns_follow_caps() {
        let none = crate::platform::Caps::OTHER.proc;
        assert!(Column::ALL.iter().all(|c| c.supported(&ALL_CAPS)));
        assert!(!Column::Handles.supported(&none) && !Column::Gpu.supported(&none) && !Column::Network.supported(&none) && Column::Cpu.supported(&none));
    }
}
