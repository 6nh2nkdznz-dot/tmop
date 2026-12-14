//! Plain data types for engine objects, shared by the Docker backend and the UI.
//!
//! Nothing here depends on `bollard`; the client converts API responses into these types.

use crate::metrics::reading::Reading;
use std::collections::{BTreeMap, BTreeSet};

/// Engine-wide facts from the system info endpoint.
#[derive(Clone, Debug, Default)]
pub struct EngineInfo {
    pub id: String,
    pub name: String,
    pub server_version: String,
    pub api_version: String,
    pub os: String,
    pub os_type: String,
    pub arch: String,
    pub kernel: String,
    /// The engine's host figures and counts are what its info says; one it leaves out is `None`,
    /// shown "—" (or its row left out), never 0 (#269, rule 68). A CPU count or a memory size of 0
    /// is no figure of a host that runs anything.
    pub cpus: Option<u64>,
    pub mem_total: Option<u64>,
    pub containers: Option<u64>,
    pub containers_running: Option<u64>,
    pub containers_paused: Option<u64>,
    pub containers_stopped: Option<u64>,
    pub images: Option<u64>,
    pub driver: String,
    pub docker_root: String,
    pub cgroup_version: String,
    pub swarm: String,
    pub warnings: Vec<String>,
}

impl EngineInfo {
    /// The host's logical CPUs: measured.
    pub fn cpus(&self) -> Reading<u64> {
        Reading::measured(self.cpus)
    }

    /// The host's memory, in bytes: measured.
    pub fn mem_total(&self) -> Reading<u64> {
        Reading::measured(self.mem_total)
    }

    /// The images the engine holds: measured.
    pub fn images(&self) -> Reading<u64> {
        Reading::measured(self.images)
    }

    /// "3 running, 0 paused, 2 stopped" with the parts the engine gave; `None` (no row) when it
    /// gave none of them.
    pub fn containers_by_state(&self) -> Option<String> {
        let parts: Vec<String> = [(self.containers_running, "running"), (self.containers_paused, "paused"), (self.containers_stopped, "stopped")]
            .into_iter()
            .filter_map(|(n, what)| n.map(|n| format!("{n} {what}")))
            .collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// "3 running of 5", "3 running" or "5 in all" with what the engine gave; `None` (no row)
    /// when it gave neither the running nor the total count.
    pub fn containers_running_of_all(&self) -> Option<String> {
        match (self.containers_running, self.containers) {
            (Some(r), Some(all)) => Some(format!("{r} running of {all}")),
            (Some(r), None) => Some(format!("{r} running")),
            (None, Some(all)) => Some(format!("{all} in all")),
            (None, None) => None,
        }
    }
}

/// Container lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ContainerState {
    #[default]
    Unknown,
    Created,
    Running,
    Paused,
    Restarting,
    Removing,
    Exited,
    Dead,
}

impl ContainerState {
    /// Parses the engine's state string (case-insensitive). Unrecognised values are `Unknown`.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "created" => Self::Created,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "restarting" => Self::Restarting,
            "removing" => Self::Removing,
            "exited" => Self::Exited,
            "dead" => Self::Dead,
            _ => Self::Unknown,
        }
    }

    /// Lower-case label as the engine writes it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Created => "created",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Restarting => "restarting",
            Self::Removing => "removing",
            Self::Exited => "exited",
            Self::Dead => "dead",
        }
    }

    /// True only for `Running`; paused and restarting containers are not counted as running.
    pub fn is_running(self) -> bool {
        self == Self::Running
    }
}

/// One published or exposed port.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortMapping {
    pub ip: String,
    pub private_port: u16,
    pub public_port: Option<u16>,
    pub proto: String,
}

/// A container, as shown in lists and details.
#[derive(Clone, Debug, Default)]
pub struct Container {
    pub id: String,
    /// First 12 characters of `id`.
    pub short_id: String,
    /// Name without the leading `/`.
    pub name: String,
    pub image: String,
    pub image_id: String,
    pub command: String,
    /// Creation time, unix seconds; `None` when the engine gave none (#269, rule 68), shown "—".
    pub created: Option<i64>,
    pub state: ContainerState,
    pub status: String,
    pub ports: Vec<PortMapping>,
    pub labels: BTreeMap<String, String>,
    /// Compose project (`com.docker.compose.project`).
    pub stack: Option<String>,
    /// Compose service (`com.docker.compose.service`).
    pub service: Option<String>,
    /// Compose file list (`com.docker.compose.project.config_files`).
    pub compose_file: Option<String>,
    /// Compose working directory (`com.docker.compose.project.working_dir`).
    pub compose_dir: Option<String>,
    pub exit_code: Option<i64>,
    pub oom_killed: bool,
    /// Times the engine restarted it, from its inspect data; `None` without (rule 68).
    pub restart_count: Option<u64>,
}

/// A local image.
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub id: String,
    pub short_id: String,
    pub repo_tags: Vec<String>,
    pub repo_digests: Vec<String>,
    /// Creation time, unix seconds.
    pub created: i64,
    pub size: u64,
    pub shared_size: i64,
    /// Number of containers using the image; -1 when unknown.
    pub containers: i64,
    pub dangling: bool,
    pub labels: BTreeMap<String, String>,
}

impl Image {
    /// The containers that use the image; no reading where the engine did not work it out (-1).
    pub fn container_count(&self) -> Reading<u64> {
        Reading::measured(u64::try_from(self.containers).ok())
    }

    /// First real tag, or `<none>` when the image has none.
    pub fn display_name(&self) -> String {
        self.repo_tags
            .iter()
            .find(|t| t.as_str() != "<none>:<none>")
            .cloned()
            .unwrap_or_else(|| "<none>".into())
    }
}

/// A volume.
#[derive(Clone, Debug, Default)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub created: Option<String>,
    pub scope: String,
    pub labels: BTreeMap<String, String>,
    pub size: Option<u64>,
    pub ref_count: Option<i64>,
    pub stack: Option<String>,
}

/// A network.
#[derive(Clone, Debug, Default)]
pub struct Network {
    pub id: String,
    pub short_id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
    pub internal: bool,
    pub attachable: bool,
    pub ipv6: bool,
    pub subnets: Vec<String>,
    pub gateways: Vec<String>,
    pub created: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// Names of attached containers.
    pub containers: Vec<String>,
    pub stack: Option<String>,
}

impl Network {
    /// The networks Docker creates itself.
    pub fn is_builtin(&self) -> bool {
        matches!(self.name.as_str(), "bridge" | "host" | "none")
    }
}

/// A Compose project, grouped from containers by the `com.docker.compose.project` label.
#[derive(Clone, Debug, Default)]
pub struct Stack {
    pub name: String,
    pub compose_file: Option<String>,
    pub working_dir: Option<String>,
    /// Unique service names, sorted.
    pub services: Vec<String>,
    /// Container ids.
    pub containers: Vec<String>,
    pub running: usize,
    pub total: usize,
}

/// Groups containers by stack label. Stacks are sorted by name.
pub fn stacks_from(containers: &[Container]) -> Vec<Stack> {
    let mut by_name: BTreeMap<&str, (Stack, BTreeSet<String>)> = BTreeMap::new();
    for c in containers {
        let Some(name) = c.stack.as_deref() else {
            continue;
        };
        let (stack, services) = by_name.entry(name).or_insert_with(|| {
            (Stack { name: name.to_string(), ..Default::default() }, BTreeSet::new())
        });
        if stack.compose_file.is_none() {
            stack.compose_file = c.compose_file.clone();
        }
        if stack.working_dir.is_none() {
            stack.working_dir = c.compose_dir.clone();
        }
        if let Some(svc) = &c.service {
            services.insert(svc.clone());
        }
        stack.containers.push(c.id.clone());
        stack.total += 1;
        if c.state.is_running() {
            stack.running += 1;
        }
    }
    by_name
        .into_values()
        .map(|(mut stack, services)| {
            stack.services = services.into_iter().collect();
            stack
        })
        .collect()
}

/// One sample of a container's resource use (#256). A figure the engine did not send, or a rate
/// or share that needs a message before this one (the first of a stream), is `None`: no reading,
/// never 0 (#243). Shown, drawn and summed only through the accessors, which wrap it in a
/// [`Reading`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatsSample {
    pub cpu_pct: Option<f32>,
    pub mem_used: Option<u64>,
    pub mem_limit: Option<u64>,
    pub mem_pct: Option<f32>,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
    pub blk_read_bps: Option<f64>,
    pub blk_write_bps: Option<f64>,
    pub pids: Option<u64>,
    /// When the engine took the sample (its `read` stamp), in seconds since 1970; `None` when the
    /// message carries none.
    pub read: Option<f64>,
}

impl StatsSample {
    /// CPU share of the host (% of one CPU per CPU: can exceed 100): measured.
    pub fn cpu(&self) -> Reading<f32> {
        Reading::measured(self.cpu_pct)
    }
    pub fn mem_used(&self) -> Reading<u64> {
        Reading::measured(self.mem_used)
    }
    pub fn mem_limit(&self) -> Reading<u64> {
        Reading::measured(self.mem_limit)
    }
    pub fn mem_pct(&self) -> Reading<f32> {
        Reading::measured(self.mem_pct)
    }
    pub fn net_rx(&self) -> Reading<f64> {
        Reading::measured(self.net_rx_bps)
    }
    pub fn net_tx(&self) -> Reading<f64> {
        Reading::measured(self.net_tx_bps)
    }
    pub fn blk_read(&self) -> Reading<f64> {
        Reading::measured(self.blk_read_bps)
    }
    pub fn blk_write(&self) -> Reading<f64> {
        Reading::measured(self.blk_write_bps)
    }
    pub fn pids(&self) -> Reading<u64> {
        Reading::measured(self.pids)
    }
}

/// Sums over all containers (rule 65): each the sum over the tracked containers that have that
/// reading, no reading (`None`) only when none of them has it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub containers: usize,
    pub running: usize,
    pub paused: usize,
    pub stopped: usize,
    pub cpu_pct: Option<f32>,
    pub mem_used: Option<u64>,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
    pub blk_read_bps: Option<f64>,
    pub blk_write_bps: Option<f64>,
}

impl Totals {
    /// The totals of `samples` (the tracked containers' newest samples), each the sum of the
    /// samples that have that reading (rule 65): a container without networking or without
    /// block I/O figures, or one in its first second (no CPU share yet), leaves the others' sum
    /// standing. No reading only when no sample has one; with no sample at all, nothing runs and
    /// every sum is 0.
    pub fn sum<'a>(mut self, samples: impl IntoIterator<Item = &'a StatsSample> + Clone) -> Self {
        fn all<T: std::iter::Sum<T> + Default>(it: impl Iterator<Item = Option<T>>) -> Option<T> {
            let mut it = it.peekable();
            if it.peek().is_none() {
                // Not an empty `sum()`: that is -0.0 for a float, and printed "-0.00".
                return Some(T::default());
            }
            let known: Vec<T> = it.flatten().collect();
            (!known.is_empty()).then(|| known.into_iter().sum())
        }
        let s = samples;
        self.cpu_pct = all(s.clone().into_iter().map(|x| x.cpu().value()));
        self.mem_used = all(s.clone().into_iter().map(|x| x.mem_used().value()));
        self.net_rx_bps = all(s.clone().into_iter().map(|x| x.net_rx().value()));
        self.net_tx_bps = all(s.clone().into_iter().map(|x| x.net_tx().value()));
        self.blk_read_bps = all(s.clone().into_iter().map(|x| x.blk_read().value()));
        self.blk_write_bps = all(s.into_iter().map(|x| x.blk_write().value()));
        self
    }

    pub fn cpu(&self) -> Reading<f32> {
        Reading::measured(self.cpu_pct)
    }
    pub fn mem_used(&self) -> Reading<u64> {
        Reading::measured(self.mem_used)
    }
    pub fn net_rx(&self) -> Reading<f64> {
        Reading::measured(self.net_rx_bps)
    }
    pub fn net_tx(&self) -> Reading<f64> {
        Reading::measured(self.net_tx_bps)
    }
    pub fn blk_read(&self) -> Reading<f64> {
        Reading::measured(self.blk_read_bps)
    }
    pub fn blk_write(&self) -> Reading<f64> {
        Reading::measured(self.blk_write_bps)
    }
}

/// Connection state of the engine, as shown in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EngineStatus {
    #[default]
    Unknown,
    Connecting,
    Connected,
    Unreachable,
}

/// Relative age, such as "3 days ago" or "just now".
pub fn format_age(created_unix: i64, now_unix: i64) -> String {
    let secs = now_unix.saturating_sub(created_unix);
    if secs < 60 {
        return "just now".into();
    }
    let plural = |n: i64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    let minutes = secs / 60;
    if minutes < 60 {
        return plural(minutes, "minute");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return plural(hours, "hour");
    }
    plural(hours / 24, "day")
}

/// Human-readable byte count (`crate::process::format_bytes`).
pub fn format_bytes(b: u64) -> String {
    crate::process::format_bytes(b as f64)
}

/// CPU percentage from two consecutive readings of the CPU counters (the engine's `cpu_stats` and
/// `precpu_stats`), using the Docker stats formula `cpu_delta / system_delta * online_cpus * 100`.
/// No reading (rule 63) without both readings (the first message of a stream has no
/// `precpu_stats`, or zeros there), without system time between them, or when a counter went back
/// (a restarted container); a container that used no CPU in between is 0.
pub fn cpu_percent(cpu_total: Option<u64>, cpu_total_prev: Option<u64>, system: Option<u64>, system_prev: Option<u64>, online_cpus: u64) -> Option<f32> {
    let (cpu, cpu_prev, sys, sys_prev) = (cpu_total?, cpu_total_prev?, system?, system_prev?);
    if sys_prev == 0 || sys <= sys_prev || cpu < cpu_prev {
        return None;
    }
    let pct = ((cpu - cpu_prev) as f64 / (sys - sys_prev) as f64) * online_cpus as f64 * 100.0;
    Some(pct as f32).filter(|p| p.is_finite())
}

/// Per-second rate between two readings of a cumulative counter `dt_secs` apart. No reading
/// (rule 63) without both readings, without time between them, or when the counter went back.
pub fn rate(cur: Option<u64>, prev: Option<u64>, dt_secs: Option<f64>) -> Option<f64> {
    let (cur, prev, dt) = (cur?, prev?, dt_secs?);
    if !(dt > 0.0 && dt.is_finite()) || cur < prev {
        return None;
    }
    Some((cur - prev) as f64 / dt)
}

/// Seconds since 1970 (UTC) of an RFC 3339 time as the engine writes it
/// (`2026-12-14T10:00:00.123456789Z`, or with an offset such as `+01:00`). `None` for anything
/// else and for the engine's "no time" (`0001-01-01T00:00:00Z`, the `preread` of a stream's first
/// message): any time before 1971.
pub fn parse_engine_time(s: &str) -> Option<f64> {
    engine_time_nanos(s).map(|ns| (ns / 1_000) as f64 / 1e6 + (ns % 1_000) as f64 / 1e9)
}

/// The same time in whole nanoseconds since 1970: what a Windows container's CPU share is worked
/// out from (its stamps count 100 ns, finer than an `f64` of seconds since 1970 holds).
pub fn engine_time_nanos(s: &str) -> Option<i128> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> { s.get(a..z).filter(|t| t.bytes().all(|c| c.is_ascii_digit())).and_then(|t| t.parse().ok()) };
    let (y, mo, d, h, mi, sec) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut nanos: i128 = 0;
    if let Some(r) = rest.strip_prefix('.') {
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        // Up to nine digits count; the rest is below a nanosecond.
        let kept = &r[..digits.min(9)];
        nanos = kept.parse::<i128>().ok()? * 10i128.pow(9 - kept.len() as u32);
        rest = &r[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        o if o.len() == 6 && matches!(&o[..1], "+" | "-") && &o[3..4] == ":" => {
            let (oh, om) = (o[1..3].parse::<i64>().ok()?, o[4..6].parse::<i64>().ok()?);
            let v = oh * 3600 + om * 60;
            if o.starts_with('-') { -v } else { v }
        }
        _ => return None,
    };
    // Days from the civil date (proleptic Gregorian), counted from 1970-01-01.
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let secs = (era * 146_097 + doe - 719_468) * 86_400 + h * 3600 + mi * 60 + sec - offset;
    (secs >= 365 * 86_400).then_some(secs as i128 * 1_000_000_000 + nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(id: &str, stack: Option<&str>, service: Option<&str>, state: ContainerState) -> Container {
        Container {
            id: id.into(),
            stack: stack.map(str::to_string),
            service: service.map(str::to_string),
            state,
            compose_file: stack.map(|s| format!("/src/{s}/compose.yaml")),
            compose_dir: stack.map(|s| format!("/src/{s}")),
            ..Default::default()
        }
    }

    #[test]
    fn stacks_group_by_label() {
        let containers = vec![
            container("c1", Some("web"), Some("nginx"), ContainerState::Running),
            container("c2", Some("web"), Some("api"), ContainerState::Exited),
            container("c3", Some("web"), Some("nginx"), ContainerState::Running),
            container("c4", Some("db"), Some("postgres"), ContainerState::Paused),
            container("c5", None, None, ContainerState::Running),
        ];
        let stacks = stacks_from(&containers);
        let names: Vec<&str> = stacks.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["db", "web"]);
        let web = &stacks[1];
        assert_eq!(web.services, ["api", "nginx"]);
        assert_eq!(web.containers, ["c1", "c2", "c3"]);
        assert_eq!((web.running, web.total), (2, 3));
        assert_eq!(web.compose_file.as_deref(), Some("/src/web/compose.yaml"));
        assert_eq!(web.working_dir.as_deref(), Some("/src/web"));
        assert_eq!((stacks[0].running, stacks[0].total), (0, 1));
        assert!(stacks_from(&[]).is_empty());
    }

    #[test]
    fn container_state_parses() {
        assert_eq!(ContainerState::parse("running"), ContainerState::Running);
        assert_eq!(ContainerState::parse("Exited"), ContainerState::Exited);
        assert_eq!(ContainerState::parse(" dead "), ContainerState::Dead);
        assert_eq!(ContainerState::parse("bogus"), ContainerState::Unknown);
        assert_eq!(ContainerState::parse(""), ContainerState::Unknown);
        assert!(ContainerState::Running.is_running());
        assert!(!ContainerState::Paused.is_running());
        assert_eq!(ContainerState::Restarting.label(), "restarting");
        assert_eq!(ContainerState::default(), ContainerState::Unknown);
    }

    #[test]
    fn age_text() {
        let now = 1_000_000_000;
        assert_eq!(format_age(now - 5, now), "just now");
        assert_eq!(format_age(now + 100, now), "just now", "future timestamps");
        assert_eq!(format_age(now - 60, now), "1 minute ago");
        assert_eq!(format_age(now - 15 * 60, now), "15 minutes ago");
        assert_eq!(format_age(now - 2 * 3600, now), "2 hours ago");
        assert_eq!(format_age(now - 3 * 86400, now), "3 days ago");
        assert_eq!(format_age(now - 86400, now), "1 day ago");
    }

    #[test]
    fn cpu_formula() {
        // cpu delta 500, system delta 2000, 4 online cpus: 500 / 2000 * 4 * 100 = 100.
        assert!((cpu_percent(Some(1500), Some(1000), Some(12_000), Some(10_000), 4).unwrap() - 100.0).abs() < 1e-4);
        assert_eq!(cpu_percent(Some(1000), Some(1000), Some(12_000), Some(10_000), 4), Some(0.0), "an idle container is 0");
        // No reading, never 0 (rule 63):
        assert_eq!(cpu_percent(Some(1500), Some(1000), Some(10_000), Some(10_000), 4), None, "no system time in between");
        assert_eq!(cpu_percent(Some(1000), Some(1500), Some(12_000), Some(10_000), 4), None, "counter went backwards");
        assert_eq!(cpu_percent(Some(1500), Some(0), Some(12_000), Some(0), 4), None, "the first message: precpu is zeros");
        assert_eq!(cpu_percent(Some(1500), None, Some(12_000), None, 4), None, "the first message: no precpu");
        assert_eq!(cpu_percent(None, Some(1000), Some(12_000), Some(10_000), 4), None, "no usage sent");
    }

    #[test]
    fn rate_is_per_second() {
        assert_eq!(rate(Some(3000), Some(1000), Some(2.0)), Some(1000.0));
        assert_eq!(rate(Some(1000), Some(1000), Some(2.0)), Some(0.0), "nothing moved: 0");
        assert_eq!(rate(Some(1000), Some(3000), Some(2.0)), None, "counter went back");
        assert_eq!(rate(Some(3000), Some(1000), Some(0.0)), None, "no time between");
        assert_eq!(rate(Some(3000), Some(1000), Some(-1.0)), None);
        assert_eq!(rate(Some(3000), None, Some(1.0)), None, "the first message");
        assert_eq!(rate(None, Some(1000), Some(1.0)), None, "field not sent");
        assert_eq!(rate(Some(3000), Some(1000), None), None, "no interval");
    }

    #[test]
    fn engine_times_parse() {
        assert_eq!(parse_engine_time("1970-01-02T00:00:00Z"), None, "before 1971: no time");
        assert_eq!(parse_engine_time("0001-01-01T00:00:00Z"), None, "the engine's zero time");
        assert_eq!(parse_engine_time("2026-12-14T10:00:00Z"), Some(1_797_242_400.0));
        let t = parse_engine_time("2026-12-14T10:00:00.123456789Z").unwrap();
        assert!((t - 1_797_242_400.123_456_8).abs() < 1e-6, "{t}");
        assert_eq!(parse_engine_time("2026-12-14T11:30:00+01:30"), Some(1_797_242_400.0));
        assert_eq!(parse_engine_time("2026-12-14T08:00:00-02:00"), Some(1_797_242_400.0));
        for bad in ["", "now", "2026-12-14", "2026-12-14T10:00:00", "2026-13-14T10:00:00Z", "2026-12-14T10:00:00.Z", "2026-12-14T1a:00:00Z"] {
            assert_eq!(parse_engine_time(bad), None, "{bad:?}");
        }
    }

    /// Rule 65: a total is the sum over the containers that have that reading, no reading only
    /// when none has it; with no container to sum it is 0 (nothing runs).
    #[test]
    fn totals_sum_the_containers_with_a_reading() {
        let a = StatsSample { cpu_pct: Some(10.0), mem_used: Some(100), net_rx_bps: Some(5.0), ..Default::default() };
        let b = StatsSample { cpu_pct: Some(2.5), mem_used: None, net_rx_bps: Some(1.0), ..Default::default() };
        let t = Totals::default().sum([&a, &b]);
        assert_eq!((t.cpu_pct, t.mem_used, t.net_rx_bps, t.net_tx_bps), (Some(12.5), Some(100), Some(6.0), None));
        assert_eq!(t.net_tx().text(|v| v.to_string()), crate::metrics::reading::NONE_TEXT, "no container has it");
        // 30 containers, one just started (no CPU share, no rates yet) and one without networking:
        // the totals stay the sum of the others, never "—" and never 0.
        let mut many: Vec<StatsSample> = (0..28).map(|_| StatsSample { cpu_pct: Some(1.0), mem_used: Some(10), net_rx_bps: Some(2.0), blk_read_bps: Some(3.0), ..Default::default() }).collect();
        many.push(StatsSample { mem_used: Some(10), ..Default::default() });
        many.push(StatsSample { cpu_pct: Some(1.0), mem_used: Some(10), blk_read_bps: Some(3.0), ..Default::default() });
        let t = Totals::default().sum(&many);
        assert_eq!((t.cpu_pct, t.mem_used, t.net_rx_bps, t.blk_read_bps), (Some(29.0), Some(300), Some(56.0), Some(87.0)));
        let none = Totals::default().sum(std::iter::empty::<&StatsSample>());
        assert_eq!((none.cpu_pct, none.mem_used, none.blk_write_bps), (Some(0.0), Some(0), Some(0.0)));
        assert!(none.cpu_pct.unwrap().is_sign_positive() && none.blk_write_bps.unwrap().is_sign_positive(), "an empty float sum is -0.0, which prints as \"-0.00\"");
    }

    #[test]
    fn image_display_name() {
        let mut img = Image::default();
        assert_eq!(img.display_name(), "<none>");
        img.repo_tags = vec!["<none>:<none>".into()];
        assert_eq!(img.display_name(), "<none>");
        img.repo_tags = vec!["<none>:<none>".into(), "nginx:latest".into(), "nginx:1".into()];
        assert_eq!(img.display_name(), "nginx:latest");
    }

    #[test]
    fn builtin_networks() {
        let mut n = Network { name: "bridge".into(), ..Default::default() };
        assert!(n.is_builtin());
        n.name = "app_default".into();
        assert!(!n.is_builtin());
    }
}
