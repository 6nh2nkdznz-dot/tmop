//! Background worker for the Docker feature.
//!
//! [`Backend::start`] spawns a thread that owns a tokio runtime and one engine
//! connection. The worker publishes a [`Shared`] snapshot that the UI reads under a
//! short lock, and executes the [`Command`]s the UI sends. Every publish calls the
//! `on_change` callback so the UI can repaint.
//!
//! Per-session tasks (poller, event stream, one stats stream per tracked container)
//! are aborted when the session ends. Each task also checks a generation counter
//! before writing, so a context switch cannot leave stale values in the snapshot.
//!
//! **Rules of the container stats** (#256; continuing the numbered list of
//! [`crate::ui::graph_map`], checked by the tests below and the live test in
//! `tests/docker_stats.rs`):
//! 63. A sample's figures come from one stats message and the one before it in the same stream:
//!     the CPU share from the engine's own pair (`cpu_stats` against `precpu_stats`), the network
//!     and block I/O rates from the counters' change over the time between the two messages'
//!     `read` stamps (the engine's clock; the time between their arrival only where the engine
//!     stamps none). The first message of a stream, a counter that went back, no time between the
//!     two and a figure the message does not carry give no reading, never 0; a counter read both
//!     times that did not move is 0. Rates are finite and never negative. A message that carries
//!     no stats (what the engine streams for a stopped container) is not a sample.
//! 64. Each sample is placed by the engine's `read` stamp, on an axis that never goes back (rule
//!     60). A gap lies before it when it is the first of a new stream (the container started,
//!     restarted or was unpaused; the engine reconnected), when a message was missed (its
//!     `preread` lies between the `read` of the one before and its own: the engine took one in
//!     between), when it is late (more than 1.5 typical intervals plus [`GAP_SLACK`] after the
//!     one before: a stalled engine, the PC asleep) and when the engine's clock went back. The
//!     typical interval is the median of the container's last [`INTERVALS_KEPT`] intervals, at
//!     least [`STATS_STEP`]: an engine that streams more slowly (Podman: every 5 s; Docker under
//!     load: 1 s plus the time to collect every container) is not a gap at every sample, and a
//!     `preread` that does not chain (an engine that sends none, or another time) never breaks
//!     the line. A container that stops or pauses keeps its history while it exists, so its
//!     graphs continue after a gap.
//! 65. A total over the containers (CPU, memory, rates) is the sum over the tracked containers
//!     that have that reading; it is no reading only when none of them has it, and 0 with none
//!     running. (A container without networking, or without block I/O figures, has none of them
//!     for good, and one that just started has no CPU share for a second: a total that waited
//!     for every container would be "—" for good, or at every start.) Totals are placed by when
//!     they were summed, on TMOP's sample clock, a gap after a late poll.
//!
//! **Rules of #269** (what a missing value is; each is checked by the tests named):
//! 66. A Windows container's figures are read as `docker stats` reads them, by the OS its message
//!     names (`os_type`), else by the engine's ([`Platform::of`]); a Linux container's figures
//!     are not touched. CPU: its time counts 100 ns, so the share is the change of the counter
//!     over the 100 ns units between the engine's `preread` and `read` times `num_procs`
//!     ([`windows_cpu_percent`]; no reading without a `preread`, a processor count, the counter of
//!     the message before, or when the counter went back). Memory: the private working set, with
//!     no limit and so no share of one. Block I/O: the storage's read and write bytes, as rates
//!     like every counter (rule 63). Network as for Linux. PIDs: none. Fixtures:
//!     `fixtures/stats_windows.json`; property: `docker::props`.
//! 67. The Flight Recorder's Docker columns (`docker_cpu_pct`, `docker_memory_bytes`) hold what
//!     the totals say: a total no container has the figure for, or no engine at all, is an empty
//!     cell, never 0; an empty cell (or one that is not a number, or a column that is not there)
//!     loads as no reading and never drops the row; a 0 an older TMOP wrote stays 0; a nothing
//!     running total is 0, a real reading (and never "-0.00"). TMOP 0.24.0 reads an empty cell
//!     as 0 and keeps the row. Checked in [`crate::pro::recorder`].
//! 68. A figure the engine's info or lists leave out is no reading, never 0 (and never 1970 for
//!     a time): the CPU count, the memory size (0 of either is none too), the counts of
//!     containers (by state and in all) and images, a container's creation time and restart
//!     count are `None`, shown "—" in the Engine and Local Docker pages and the containers
//!     table; a row that is only counts of what the engine did not give is left out. The text of
//!     a prune names a size only where the engine gave one: "Pruned 3 networks", never
//!     "reclaimed 0 B" for a size it did not say; a size it did say as 0 is "reclaimed 0 B". Its
//!     list of what it removed is `null` when it removed nothing (Go's nil slice), so no list is
//!     "No containers to prune", not an unknown count. Checked here and in `docker::props`.
//! 69. A header field a file listing or a pull does not give is no reading ("—"), never "0 B",
//!     "----------" or 1970: an archive entry's mode (unreadable), its time (unreadable, or 0 for
//!     "never set") and an `ls` line's size (unreadable) are `None`; a pull layer whose message
//!     gives a total but no bytes done is a layer without progress (it is neither 0 % nor done,
//!     and with no layer that has both the bar is indeterminate), and its "Download complete" or
//!     "Pull complete" (no count; the containerd store's last count is short of the total) makes
//!     it done, so a finished pull is at 100 %; a search result without a star
//!     count has none and is listed last. Checked in [`super::files`] and [`super::run`].
//! 70. The newest sample of a container is its current value only while its stream is on time.
//!     Later than [`lateness_limit`] after its newest message (the limit of the gap rule, 64: 1.5
//!     typical intervals plus [`GAP_SLACK`], [`SLOWEST_STREAM`] before an interval is known) the
//!     current value in table cells, detail tiles and totals is no reading in every figure
//!     ([`ContainerStats::current`], [`totals_at`]; a stalled container adds nothing to a sum, and
//!     when it is the only one the total is "—"), and the next message brings it back. Time is
//!     the sample clock passed in (no test sleeps); the history graphs keep what they drew.
//!     Checked here, in `docker::props` and in `crate::ui::docker`.
//! 71. Starting a container that is running, or stopping one that is stopped, is information
//!     ([`NoticeKind::Info`]: "name is already running", "name is already stopped"), not an error
//!     and not "Could not start name: " with no reason; any other failure keeps the engine's words.
//! 72. Opening a recording reads and prepares it on a worker thread: the click only starts it
//!     (microseconds on the UI thread, where a week of rows at one a second took about 0.4 s), the
//!     card says "Loading", and picking another file or "Cancel" tells the worker to give up and
//!     drops its result (Cancel shows again what was there before); a worker that panics is an
//!     error, and an error is the page's status as before. Checked in
//!     [`crate::ui::recorder_page`] (the worker waits for the test's own signal; no sleeps).

use super::client::{self, Connection};
use super::context::Context;
use super::files;
use super::model::{
    cpu_percent, engine_time_nanos, parse_engine_time, rate, stacks_from, Container, ContainerState, EngineInfo, EngineStatus, Image,
    Network, PortMapping, Stack, StatsSample, Totals, Volume,
};
use super::MAX_TRACKED;
use crate::metrics::{Clock, Series, Stamp};
use bollard::container::{StartContainerResult, StopContainerResult};
use bollard::errors::Error as BollardError;
use bollard::models as api;
use bollard::query_parameters::{
    ListContainersOptions, ListImagesOptions, ListVolumesOptions, PruneBuildOptions, PruneContainersOptions,
    PruneImagesOptions, PruneNetworksOptions, PruneVolumesOptions, RemoveContainerOptions, RemoveImageOptions,
    RestartContainerOptions, StartContainerOptions, StatsOptions, StopContainerOptions,
};
use bollard::Docker;
use futures_util::StreamExt;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{self, MissedTickBehavior};

/// Samples kept per container series and per totals series.
pub const HISTORY_LEN: usize = 240;
/// Interval between container, image, volume and network list refreshes.
pub const LIST_INTERVAL: Duration = Duration::from_secs(2);
/// Interval between totals recomputations (and the poller's wake-ups).
pub const STATS_INTERVAL: Duration = Duration::from_secs(1);

const PING_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_INTERVAL: Duration = Duration::from_secs(10);
const EVENT_RECONNECT: Duration = Duration::from_secs(3);
/// Minimum gap between two list refreshes requested by events or commands.
const LIST_DEBOUNCE: Duration = Duration::from_millis(500);
/// Consecutive failed list refreshes before the connection is treated as lost.
const LIST_FAILURES_BEFORE_LOST: u32 = 3;
const STOP_TIMEOUT_SECS: i32 = 10;
const EVENTS_KEPT: usize = 500;
const NOTICES_KEPT: usize = 50;
const ALERTS_KEPT: usize = 100;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const RESTART_DEATHS: usize = 3;
const RESTART_ALERT_COOLDOWN: Duration = Duration::from_secs(300);
/// A non-zero exit within this time after a `kill` event is the stop that was asked for.
const KILL_EXIT_WINDOW: Duration = Duration::from_secs(20);
/// A non-zero exit within this time after a stop, kill, restart or remove sent by TMOP is expected.
const REQUESTED_STOP_WINDOW: Duration = Duration::from_secs(60);
/// Event actions that change the container list.
const REFRESH_ACTIONS: [&str; 8] = ["start", "die", "destroy", "create", "pause", "unpause", "rename", "oom"];

const LABEL_PROJECT: &str = "com.docker.compose.project";
const LABEL_SERVICE: &str = "com.docker.compose.service";
const LABEL_CONFIG_FILES: &str = "com.docker.compose.project.config_files";
const LABEL_WORKING_DIR: &str = "com.docker.compose.project.working_dir";

/// Seconds the time axis of the Docker graphs counts in: the engine streams stats once a second.
pub const STATS_STEP: f32 = 1.0;

/// How a stats message came: what the stamp of its sample is worked out from (rules 60, 64).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Arrival {
    /// The engine's `preread`: when it took the message before this one (`None` in a stream's
    /// first message, or when it sends none).
    pub preread: Option<f64>,
    /// The first message of a stats stream (a container started, unpaused, a reconnect).
    pub fresh: bool,
    /// When it came, on TMOP's suspend-counting sample clock ([`crate::metrics::sample_time`]),
    /// in seconds: the time of a message the engine stamped no `read` on.
    pub local: f64,
}

/// The clock a stamp was read from.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StampSource {
    Engine(f64),
    Local(f64),
}

/// Where the newest sample of a container sits (for the next one's stamp).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StampState {
    /// Its time on the graph's axis.
    t: f64,
    source: StampSource,
    /// The last intervals between two samples of the container on the same clock (seconds,
    /// oldest first; `0.0` where there is none yet), for the typical interval.
    intervals: [f64; INTERVALS_KEPT],
}

/// How many intervals between samples decide a container's typical interval (rule 64).
pub const INTERVALS_KEPT: usize = 5;

impl StampState {
    /// The median of the kept intervals, at least [`STATS_STEP`]; `None` before the first.
    fn typical(&self) -> Option<f64> {
        let mut v: Vec<f64> = self.intervals.iter().copied().filter(|d| *d > 0.0).collect();
        if v.is_empty() {
            return None;
        }
        v.sort_unstable_by(f64::total_cmp);
        Some(v[v.len() / 2].max(STATS_STEP as f64))
    }

    fn with_interval(mut self, dt: f64) -> Self {
        self.intervals.rotate_left(1);
        self.intervals[INTERVALS_KEPT - 1] = dt;
        self
    }
}

/// The stamp of a stats sample taken at the engine's `read` (else at `arrival.local`), after the
/// sample of `prev` (rules 60 and 64). Its time on the axis follows the engine's clock and never
/// goes back: a step back of that clock, or a change between the engine's clock and the local one,
/// puts it one [`STATS_STEP`] after the one before, after a gap. A gap also lies before it when it
/// is the first of a new stream, when a message was missed (its `preread` lies strictly between the
/// `read` of the one before and its own), or when it is late (more than 1.5 typical intervals plus
/// [`GAP_SLACK`] after the one before; before the container's first interval is known, the typical
/// interval is taken as [`SLOWEST_STREAM`]).
pub fn stats_stamp(prev: Option<&StampState>, read: Option<f64>, arrival: Arrival) -> (Stamp, StampState) {
    let source = match read {
        Some(r) if r.is_finite() => StampSource::Engine(r),
        _ => StampSource::Local(arrival.local),
    };
    let fresh_state = |t: f64| StampState { t, source, intervals: [0.0; INTERVALS_KEPT] };
    let Some(p) = prev else {
        let t = match source {
            StampSource::Engine(v) | StampSource::Local(v) => v,
        };
        return (Stamp { t, gap: false }, fresh_state(t));
    };
    let step = STATS_STEP as f64;
    match (p.source, source) {
        (StampSource::Engine(a), StampSource::Engine(b)) | (StampSource::Local(a), StampSource::Local(b)) if b > a && (b - a).is_finite() => {
            let dt = b - a;
            // The engine took a message between the one before and this one (1 ms of slack for
            // the rounding of the stamps). A `preread` outside that span (none, the zero time, a
            // stamp that does not chain) says nothing.
            let missed = matches!((p.source, arrival.preread), (StampSource::Engine(a), Some(pre)) if pre > a + 1e-3 && pre < b - 1e-3);
            let late = dt > lateness_limit(p.typical());
            let t = p.t + dt;
            (Stamp { t, gap: arrival.fresh || missed || late }, StampState { t, source, ..p.with_interval(dt) })
        }
        // A change of clock: the intervals kept say nothing about the new one.
        (StampSource::Engine(_), StampSource::Local(_)) | (StampSource::Local(_), StampSource::Engine(_)) => {
            let t = p.t + step;
            (Stamp { t, gap: true }, fresh_state(t))
        }
        // The clock went back (or stood still).
        _ => {
            let t = p.t + step;
            (Stamp { t, gap: true }, StampState { t, source, ..*p })
        }
    }
}

/// How long after a container's newest message the next one is late, in seconds: 1.5 typical
/// intervals plus [`GAP_SLACK`]; before the container's first interval is known, the typical
/// interval is taken as [`SLOWEST_STREAM`]. Past it a sample comes after a gap (rule 64), and
/// while none has come, the newest one is no longer current (rule 70): one threshold for both.
pub fn lateness_limit(typical: Option<f64>) -> f64 {
    1.5 * typical.unwrap_or(SLOWEST_STREAM) + GAP_SLACK
}

/// The typical interval of a container whose first interval is not known yet, in seconds: the
/// slowest stats stream of a known engine (Podman's compat API streams every 5 s).
pub const SLOWEST_STREAM: f64 = 5.0;

/// Slack on top of 1.5 stats intervals before a sample counts as late (a gap).
pub const GAP_SLACK: f64 = 0.25;

/// Per-container resource history: one value per stats sample in each series, and the time of
/// each in `times` (#256), so the graphs place them by time with a gap where samples are missing.
#[derive(Clone, Debug)]
pub struct ContainerStats {
    /// The newest sample; all `None` while the container is not tracked (stopped, paused).
    pub last: StatsSample,
    pub cpu: Series,
    pub mem_pct: Series,
    pub net_rx: Series,
    pub net_tx: Series,
    pub blk_read: Series,
    pub blk_write: Series,
    /// When each sample was taken, oldest first, on the axis of [`stats_stamp`].
    pub times: VecDeque<Stamp>,
    stamp: Option<StampState>,
    pub updated: Option<Instant>,
    /// When the newest message came, on TMOP's sample clock in seconds ([`Arrival::local`]); what
    /// [`ContainerStats::current`] ages the sample by (rule 70).
    arrived: Option<f64>,
    /// A stats stream runs for it; its newest sample counts in the totals.
    pub tracked: bool,
}

impl Default for ContainerStats {
    fn default() -> Self {
        Self {
            last: StatsSample::default(),
            cpu: Series::new(HISTORY_LEN),
            mem_pct: Series::new(HISTORY_LEN),
            net_rx: Series::new(HISTORY_LEN),
            net_tx: Series::new(HISTORY_LEN),
            blk_read: Series::new(HISTORY_LEN),
            blk_write: Series::new(HISTORY_LEN),
            times: VecDeque::with_capacity(HISTORY_LEN),
            stamp: None,
            updated: None,
            arrived: None,
            tracked: false,
        }
    }
}

impl ContainerStats {
    /// Adds a sample (no reading is NaN in the series, a gap) with its time.
    pub fn push(&mut self, s: StatsSample, arrival: Arrival, now: Instant) {
        self.cpu.push(s.cpu().graph());
        self.mem_pct.push(s.mem_pct().graph());
        self.net_rx.push(s.net_rx().graph());
        self.net_tx.push(s.net_tx().graph());
        self.blk_read.push(s.blk_read().graph());
        self.blk_write.push(s.blk_write().graph());
        let (stamp, state) = stats_stamp(self.stamp.as_ref(), s.read, arrival);
        if self.times.len() >= HISTORY_LEN {
            self.times.pop_front();
        }
        self.times.push_back(stamp);
        self.stamp = Some(state);
        self.last = s;
        self.updated = Some(now);
        self.arrived = Some(arrival.local);
    }

    /// Whether the stream has stalled at `now` (seconds on the sample clock, `metrics::sample_time`):
    /// the newest message is later than [`lateness_limit`] of the container's
    /// typical interval ago (rule 70). A container with no message yet has not stalled: it has
    /// no sample to age.
    pub fn stalled(&self, now: f64) -> bool {
        match (self.arrived, &self.stamp) {
            (Some(at), Some(stamp)) => now - at > lateness_limit(stamp.typical()),
            _ => false,
        }
    }

    /// The newest sample as the current value of table cells, detail tiles and totals at `now`:
    /// no reading in any figure once the stream has stalled (rule 70), and again the newest
    /// sample with the next message. The history graphs keep what they drew.
    pub fn current(&self, now: f64) -> StatsSample {
        if self.stalled(now) {
            StatsSample::default()
        } else {
            self.last
        }
    }

    /// Where the samples sit in time, in steps of [`STATS_STEP`].
    pub fn clock(&self) -> Option<Clock<'_>> {
        Clock::new(&self.times, STATS_STEP)
    }

    /// The container is no longer tracked: no newest sample; the history stays, and the next
    /// sample (a new stream) comes after a gap.
    fn untrack(&mut self) {
        self.last = StatsSample::default();
        self.tracked = false;
    }
}

/// Engine-wide totals over time, one value per poll in each series and its time in `times` (on
/// TMOP's sample clock, so a sleep or a pause of the poll is a gap).
#[derive(Clone, Debug)]
pub struct TotalsHistory {
    pub cpu: Series,
    /// Bytes as f32.
    pub mem_used: Series,
    pub net_rx: Series,
    pub net_tx: Series,
    pub blk_read: Series,
    pub blk_write: Series,
    pub times: VecDeque<Stamp>,
}

impl Default for TotalsHistory {
    fn default() -> Self {
        let s = || Series::new(HISTORY_LEN);
        Self { cpu: s(), mem_used: s(), net_rx: s(), net_tx: s(), blk_read: s(), blk_write: s(), times: VecDeque::with_capacity(HISTORY_LEN) }
    }
}

impl TotalsHistory {
    /// Adds the totals of one poll taken at `t` seconds of the sample clock.
    pub fn push(&mut self, t: &Totals, at: f64) {
        self.cpu.push(t.cpu().graph());
        self.mem_used.push(t.mem_used().graph());
        self.net_rx.push(t.net_rx().graph());
        self.net_tx.push(t.net_tx().graph());
        self.blk_read.push(t.blk_read().graph());
        self.blk_write.push(t.blk_write().graph());
        let prev = self.times.back().map(|s| s.t);
        // The poll runs every STATS_INTERVAL; the same rule as a container's samples.
        let (t_axis, gap) = match prev {
            None => (at, false),
            Some(p) if at > p => (at, at - p > 1.5 * STATS_INTERVAL.as_secs_f64() + GAP_SLACK),
            Some(p) => (p + STATS_STEP as f64, true),
        };
        if self.times.len() >= HISTORY_LEN {
            self.times.pop_front();
        }
        self.times.push_back(Stamp { t: t_axis, gap });
    }

    pub fn clock(&self) -> Option<Clock<'_>> {
        Clock::new(&self.times, STATS_STEP)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Error,
}

/// A short message for the UI to show as a toast.
#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    UnexpectedExit { code: i64 },
    OomKilled,
    RestartLoop,
}

/// An event that should reach the user as a system notification.
#[derive(Clone, Debug)]
pub struct Alert {
    pub kind: AlertKind,
    /// Container name.
    pub container: String,
    pub context: String,
    pub at: Instant,
}

/// One entry of the engine event stream.
#[derive(Clone, Debug)]
pub struct EngineEvent {
    pub at: Instant,
    /// Event type, such as `container`.
    pub kind: String,
    pub action: String,
    /// Container or object name, or its id when no name is known.
    pub actor: String,
}

/// Everything the UI reads. Written only by the worker and by [`Backend::notify`] and [`Backend::set_busy`].
#[derive(Debug, Default)]
pub struct Shared {
    pub contexts: Vec<Context>,
    pub active: String,
    pub status: EngineStatus,
    pub error: Option<String>,
    pub read_only: bool,
    pub page_open: bool,
    pub info: Option<EngineInfo>,
    pub api_version: String,
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub volumes: Vec<Volume>,
    pub networks: Vec<Network>,
    pub stacks: Vec<Stack>,
    /// Keyed by full container id; only the tracked (running, at most `MAX_TRACKED`) containers.
    pub stats: BTreeMap<String, ContainerStats>,
    pub totals: Totals,
    pub totals_hist: TotalsHistory,
    pub list_seq: u64,
    pub stats_seq: u64,
    /// Last 500 engine events.
    pub events: VecDeque<EngineEvent>,
    /// Drained by the UI and shown as toasts.
    pub notices: VecDeque<Notice>,
    /// Drained by the UI for system notifications.
    pub alerts: VecDeque<Alert>,
    /// Object id or name to the label of the action in progress.
    pub busy: BTreeMap<String, String>,
    pub last_list_at: Option<Instant>,
    pub last_error_at: Option<Instant>,
}

#[derive(Clone, Debug)]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Kill,
    Pause,
    Unpause,
    Remove { force: bool, volumes: bool },
}

#[derive(Clone, Debug)]
pub enum PruneKind {
    Containers,
    /// Dangling images only.
    Images,
    /// All images without a container.
    ImagesAll,
    Volumes,
    Networks,
    BuildCache,
}

#[derive(Debug)]
pub enum Command {
    SwitchContext(String),
    /// Replaces the contexts the worker resolves names against; the active session is kept.
    SetContexts(Vec<Context>),
    Refresh,
    SetPageOpen(bool),
    SetReadOnly(bool),
    Container { id: String, name: String, action: ContainerAction },
    RemoveImage { id: String, name: String, force: bool },
    RemoveVolume { name: String, force: bool },
    RemoveNetwork { id: String, name: String },
    Prune(PruneKind),
    Stop,
}

/// Cheap clone of the live connection for other modules (logs, files, stacks) to run their own tasks.
#[derive(Clone)]
pub struct Engine {
    pub docker: Docker,
    pub runtime: Handle,
    pub context: String,
    pub read_only: bool,
}

/// Result slot for a one-off engine task started from the UI thread.
///
/// The future runs on the worker runtime; the UI polls [`Task::take`] once per frame.
/// Dropping the handle does not cancel the task, so actions always run to completion.
pub struct Task<T> {
    slot: Arc<Mutex<Option<T>>>,
    handle: JoinHandle<()>,
    started: Instant,
}

impl<T: Send + 'static> Task<T> {
    /// Spawns `fut` on `runtime` and returns the handle used to collect its result.
    pub fn spawn<F>(runtime: &Handle, fut: F) -> Task<T>
    where
        F: std::future::Future<Output = T> + Send + 'static,
    {
        let slot = Arc::new(Mutex::new(None));
        let sink = slot.clone();
        let handle = runtime.spawn(async move {
            let value = fut.await;
            *sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        });
        Task { slot, handle, started: Instant::now() }
    }

    /// Returns the result once it is available; later calls return `None` again.
    pub fn take(&mut self) -> Option<T> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn is_done(&self) -> bool {
        self.handle.is_finished()
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Cancels the task; the slot stays empty.
    pub fn abort(&self) {
        self.handle.abort();
    }
}

/// Handle to the worker. Dropping it asks the worker to stop; the thread is not joined.
pub struct Backend {
    pub shared: Arc<Mutex<Shared>>,
    tx: UnboundedSender<Command>,
    inner: Arc<Inner>,
}

/// State shared by the worker and its session tasks.
struct Inner {
    shared: Arc<Mutex<Shared>>,
    engine: Arc<Mutex<Option<Engine>>>,
    on_change: Arc<dyn Fn() + Send + Sync>,
    /// Container id to the time TMOP last sent a stop, kill, restart or remove for it.
    requested_stops: Mutex<HashMap<String, Instant>>,
    /// Bumped whenever a session ends; tasks stop writing when their captured value is stale.
    gen: AtomicU64,
}

impl Inner {
    fn publish(&self) {
        (self.on_change)();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_current(inner: &Inner, gen: u64) -> bool {
    inner.gen.load(Ordering::SeqCst) == gen
}

fn push_notice(s: &mut Shared, kind: NoticeKind, text: String) {
    s.notices.push_back(Notice { kind, text, at: Instant::now() });
    while s.notices.len() > NOTICES_KEPT {
        s.notices.pop_front();
    }
}

fn notify_now(inner: &Inner, kind: NoticeKind, text: String) {
    push_notice(&mut lock(&inner.shared), kind, text);
    inner.publish();
}

impl Backend {
    /// Starts the worker thread. `on_change` runs after every publish; the UI passes `ctx.request_repaint`.
    pub fn start(
        contexts: Vec<Context>,
        active: String,
        read_only: bool,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Backend {
        let shared = Arc::new(Mutex::new(Shared { contexts, active, read_only, ..Default::default() }));
        let inner = Arc::new(Inner {
            shared: Arc::clone(&shared),
            engine: Arc::new(Mutex::new(None)),
            on_change: Arc::new(on_change),
            requested_stops: Mutex::new(HashMap::new()),
            gen: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let worker_inner = Arc::clone(&inner);
        let spawned = std::thread::Builder::new().name("tmop-docker".into()).spawn(move || {
            match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("tmop-docker-io")
                .enable_all()
                .build()
            {
                Ok(rt) => {
                    rt.block_on(worker(rx, worker_inner));
                    rt.shutdown_background();
                }
                Err(e) => {
                    let mut s = lock(&worker_inner.shared);
                    s.status = EngineStatus::Unreachable;
                    s.error = Some(format!("could not start the Docker runtime: {e}"));
                }
            }
        });
        if spawned.is_err() {
            notify_now(&inner, NoticeKind::Error, "Could not start the Docker worker thread".into());
        }
        Backend { shared, tx, inner }
    }

    /// Queues a command for the worker.
    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    /// The live connection, or `None` while not connected.
    pub fn engine(&self) -> Option<Engine> {
        lock(&self.inner.engine).clone()
    }

    /// `(list_seq, stats_seq)`; the UI compares these to detect new snapshots.
    pub fn snapshot_seq(&self) -> (u64, u64) {
        let s = lock(&self.shared);
        (s.list_seq, s.stats_seq)
    }

    /// Adds a notice for the UI to show.
    pub fn notify(&self, kind: NoticeKind, text: impl Into<String>) {
        notify_now(&self.inner, kind, text.into());
    }

    /// Marks an object as busy with `label`, or clears the mark when `label` is `None`.
    pub fn set_busy(&self, key: &str, label: Option<&str>) {
        let mut s = lock(&self.shared);
        match label {
            Some(l) => {
                s.busy.insert(key.to_string(), l.to_string());
            }
            None => {
                s.busy.remove(key);
            }
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
    }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// Messages from spawned tasks back to the worker loop.
enum Internal {
    Connected { attempt: u64, result: Result<Box<Connected>, String> },
    Lost { gen: u64, error: String },
}

struct Connected {
    conn: Connection,
    context: Context,
    info: EngineInfo,
    api_version: String,
}

/// A live session. Dropping it aborts its tasks and closes the connection.
struct Session {
    gen: u64,
    docker: Docker,
    notify: Arc<Notify>,
    stats: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
    tasks: Vec<JoinHandle<()>>,
    _conn: Connection,
}

impl Drop for Session {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        for (_, t) in lock(&self.stats).drain() {
            t.abort();
        }
    }
}

#[derive(Default)]
struct Link {
    session: Option<Session>,
    attempt: u64,
    connecting: bool,
    retry_at: Option<time::Instant>,
    /// Context name to connect to; empty means the current context.
    want: String,
}

async fn worker(mut rx: UnboundedReceiver<Command>, inner: Arc<Inner>) {
    let (tx, mut internal) = mpsc::unbounded_channel::<Internal>();
    let mut link = Link { want: lock(&inner.shared).active.clone(), ..Default::default() };

    reset_for_switch(&inner);
    start_attempt(&mut link, &inner, &tx);

    loop {
        let retry_at = link.retry_at;
        tokio::select! {
            cmd = rx.recv() => match cmd {
                None | Some(Command::Stop) => break,
                Some(cmd) => handle_command(&mut link, &inner, &tx, cmd),
            },
            msg = internal.recv() => {
                if let Some(msg) = msg {
                    handle_internal(&mut link, &inner, &tx, msg);
                }
            }
            _ = wait_until(retry_at) => {
                link.retry_at = None;
                if link.session.is_none() && !link.connecting {
                    start_attempt(&mut link, &inner, &tx);
                }
            }
        }
    }
    end_session(&mut link, &inner);
}

async fn wait_until(at: Option<time::Instant>) {
    match at {
        Some(t) => time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// Clears engine data and marks the status as connecting, before a switch or start.
fn reset_for_switch(inner: &Inner) {
    {
        let mut s = lock(&inner.shared);
        s.status = EngineStatus::Connecting;
        s.error = None;
        s.info = None;
        s.api_version.clear();
        s.containers.clear();
        s.images.clear();
        s.volumes.clear();
        s.networks.clear();
        s.stacks.clear();
        s.stats.clear();
        s.totals = Totals::default();
        s.totals_hist = TotalsHistory::default();
        s.events.clear();
        s.last_list_at = None;
        s.list_seq += 1;
        s.stats_seq += 1;
    }
    inner.publish();
}

fn start_attempt(link: &mut Link, inner: &Arc<Inner>, tx: &UnboundedSender<Internal>) {
    link.attempt += 1;
    link.connecting = true;
    link.retry_at = None;
    let attempt = link.attempt;
    let name = link.want.clone();
    let inner = Arc::clone(inner);
    let tx = tx.clone();
    tokio::spawn(async move {
        let result = connect_engine(&inner, &name).await;
        let _ = tx.send(Internal::Connected { attempt, result });
    });
}

/// Ends the session, if any. Stale tasks stop writing because the generation moves on.
fn end_session(link: &mut Link, inner: &Inner) {
    link.session = None;
    inner.gen.fetch_add(1, Ordering::SeqCst);
    *lock(&inner.engine) = None;
}

fn resolve_context(contexts: &[Context], name: &str) -> Result<Context, String> {
    let found = if name.is_empty() {
        contexts.iter().find(|c| c.current).or_else(|| contexts.iter().find(|c| c.name == "default"))
    } else {
        contexts.iter().find(|c| c.name == name)
    };
    found.cloned().ok_or_else(|| {
        if name.is_empty() {
            "no Docker context is configured".to_string()
        } else {
            format!("unknown Docker context {name}")
        }
    })
}

async fn connect_engine(inner: &Inner, name: &str) -> Result<Box<Connected>, String> {
    let context = {
        let s = lock(&inner.shared);
        resolve_context(&s.contexts, name)?
    };
    let endpoint = context.endpoint.clone();
    let mut conn = tokio::task::spawn_blocking(move || client::connect(&endpoint))
        .await
        .map_err(|e| e.to_string())??;
    let docker = time::timeout(PING_TIMEOUT, client::negotiate(conn.docker.clone()))
        .await
        .map_err(|_| "the engine did not answer within 5 seconds".to_string())?
        .map_err(|e| client::connect_error(&context.endpoint, &e))?;
    conn.docker = docker.clone();
    let version = docker.version().await.map_err(|e| err_text(&e))?;
    let info = docker.info().await.map_err(|e| err_text(&e))?;
    Ok(Box::new(Connected {
        info: map_info(&info, Some(&version)),
        api_version: version.api_version.clone().unwrap_or_default(),
        conn,
        context,
    }))
}

fn handle_internal(link: &mut Link, inner: &Arc<Inner>, tx: &UnboundedSender<Internal>, msg: Internal) {
    match msg {
        Internal::Connected { attempt, result } => {
            if attempt != link.attempt {
                // A newer attempt replaced this one; dropping the result closes its connection.
                return;
            }
            link.connecting = false;
            match result {
                Ok(c) => {
                    let gen = inner.gen.load(Ordering::SeqCst);
                    let remote = c.context.is_remote();
                    let docker = c.conn.docker.clone();
                    let notify = Arc::new(Notify::new());
                    let stats = Arc::new(Mutex::new(HashMap::new()));
                    let poller = tokio::spawn(poll_loop(Poller {
                        inner: Arc::clone(inner),
                        gen,
                        docker: docker.clone(),
                        remote,
                        notify: Arc::clone(&notify),
                        stats: Arc::clone(&stats),
                        internal: tx.clone(),
                    }));
                    let events = tokio::spawn(events_loop(docker.clone(), Arc::clone(inner), gen, Arc::clone(&notify)));
                    let read_only = lock(&inner.shared).read_only;
                    if !read_only {
                        // Stopped volume helpers of an earlier run keep their volumes in use.
                        let docker = docker.clone();
                        tokio::spawn(async move { files::remove_stopped_helpers(&docker).await });
                    }
                    *lock(&inner.engine) = Some(Engine {
                        docker: docker.clone(),
                        runtime: Handle::current(),
                        context: c.context.name.clone(),
                        read_only,
                    });
                    {
                        let mut s = lock(&inner.shared);
                        s.active = c.context.name.clone();
                        s.info = Some(c.info);
                        s.api_version = c.api_version;
                        s.status = EngineStatus::Connected;
                        s.error = None;
                    }
                    link.session = Some(Session {
                        gen,
                        docker,
                        notify,
                        stats,
                        tasks: vec![poller, events],
                        _conn: c.conn,
                    });
                    inner.publish();
                }
                Err(e) => {
                    {
                        let mut s = lock(&inner.shared);
                        s.status = EngineStatus::Unreachable;
                        s.error = Some(e);
                        s.last_error_at = Some(Instant::now());
                    }
                    link.retry_at = Some(time::Instant::now() + RETRY_INTERVAL);
                    inner.publish();
                }
            }
        }
        Internal::Lost { gen, error } => {
            if link.session.as_ref().is_some_and(|s| s.gen == gen) {
                end_session(link, inner);
                {
                    let mut s = lock(&inner.shared);
                    s.status = EngineStatus::Unreachable;
                    s.error = Some(error);
                    s.last_error_at = Some(Instant::now());
                }
                link.retry_at = Some(time::Instant::now() + RETRY_INTERVAL);
                inner.publish();
            }
        }
    }
}

fn handle_command(link: &mut Link, inner: &Arc<Inner>, tx: &UnboundedSender<Internal>, cmd: Command) {
    match cmd {
        Command::SwitchContext(name) => {
            end_session(link, inner);
            link.want = name;
            reset_for_switch(inner);
            start_attempt(link, inner, tx);
        }
        Command::SetContexts(contexts) => {
            lock(&inner.shared).contexts = contexts;
        }
        Command::Refresh => {
            if let Some(s) = link.session.as_ref() {
                s.notify.notify_one();
            } else if !link.connecting {
                start_attempt(link, inner, tx);
            }
        }
        Command::SetPageOpen(open) => {
            lock(&inner.shared).page_open = open;
            if open {
                if let Some(s) = link.session.as_ref() {
                    s.notify.notify_one();
                }
            }
            inner.publish();
        }
        Command::SetReadOnly(ro) => {
            lock(&inner.shared).read_only = ro;
            if let Some(e) = lock(&inner.engine).as_mut() {
                e.read_only = ro;
            }
            inner.publish();
        }
        cmd @ (Command::Container { .. }
        | Command::RemoveImage { .. }
        | Command::RemoveVolume { .. }
        | Command::RemoveNetwork { .. }
        | Command::Prune(_)) => run_mutation(link, inner, cmd),
        Command::Stop => {}
    }
}

/// Starts a mutating command in its own task, unless the context is read-only.
fn run_mutation(link: &Link, inner: &Arc<Inner>, cmd: Command) {
    let (read_only, context) = {
        let s = lock(&inner.shared);
        (s.read_only, s.active.clone())
    };
    if read_only {
        notify_now(inner, NoticeKind::Error, format!("Context {context} is read-only"));
        return;
    }
    let Some(session) = link.session.as_ref() else {
        notify_now(inner, NoticeKind::Error, "Not connected to Docker".into());
        return;
    };
    if let Some(key) = busy_key(&cmd) {
        lock(&inner.shared).busy.insert(key, progress_label(&cmd));
        inner.publish();
    }
    if let Command::Container { id, action, .. } = &cmd {
        if matches!(
            action,
            ContainerAction::Stop | ContainerAction::Kill | ContainerAction::Restart | ContainerAction::Remove { .. }
        ) {
            note_requested_stop(&mut lock(&inner.requested_stops), id, Instant::now());
        }
    }
    tokio::spawn(run_and_report(
        session.docker.clone(),
        Arc::clone(&session.notify),
        Arc::clone(inner),
        cmd,
    ));
}

async fn run_and_report(docker: Docker, notify: Arc<Notify>, inner: Arc<Inner>, cmd: Command) {
    let key = busy_key(&cmd);
    let result = run(&docker, &cmd).await;
    {
        let mut s = lock(&inner.shared);
        if let Some(k) = key {
            s.busy.remove(&k);
        }
        match result {
            Ok((kind, text)) => push_notice(&mut s, kind, text),
            Err(text) => push_notice(&mut s, NoticeKind::Error, text),
        }
    }
    notify.notify_one();
    inner.publish();
}

fn busy_key(cmd: &Command) -> Option<String> {
    match cmd {
        Command::Container { id, .. } | Command::RemoveImage { id, .. } | Command::RemoveNetwork { id, .. } => {
            Some(id.clone())
        }
        Command::RemoveVolume { name, .. } => Some(name.clone()),
        Command::Prune(kind) => Some(format!("prune:{kind:?}")),
        _ => None,
    }
}

fn progress_label(cmd: &Command) -> String {
    match cmd {
        Command::Container { action, .. } => match action {
            ContainerAction::Start => "Starting",
            ContainerAction::Stop => "Stopping",
            ContainerAction::Restart => "Restarting",
            ContainerAction::Kill => "Killing",
            ContainerAction::Pause => "Pausing",
            ContainerAction::Unpause => "Resuming",
            ContainerAction::Remove { .. } => "Removing",
        },
        Command::Prune(_) => "Pruning",
        _ => "Removing",
    }
    .to_string()
}

/// What a command reports: the kind of message and its text, or the reason it failed.
pub(super) type Outcome = Result<(NoticeKind, String), String>;

async fn run(docker: &Docker, cmd: &Command) -> Outcome {
    match cmd {
        Command::Container { id, name, action } => container_action(docker, id, name, action).await,
        other => run_plain(docker, other).await.map(|text| (NoticeKind::Success, text)),
    }
}

async fn run_plain(docker: &Docker, cmd: &Command) -> Result<String, String> {
    match cmd {
        Command::Container { .. } => Err("not a plain action".into()),
        Command::RemoveImage { id, name, force } => {
            let opts = RemoveImageOptions { force: *force, noprune: true, platforms: None };
            docker
                .remove_image(id, Some(opts), None)
                .await
                .map(|_| format!("Removed image {name}"))
                .map_err(|e| fail("remove image", name, &e))
        }
        Command::RemoveVolume { name, force } => files::remove_volume(docker, name, *force)
            .await
            .map(|_| format!("Removed volume {name}"))
            .map_err(|e| format!("Could not remove volume {name}: {e}")),
        Command::RemoveNetwork { id, name } => docker
            .remove_network(id)
            .await
            .map(|_| format!("Removed network {name}"))
            .map_err(|e| fail("remove network", name, &e)),
        Command::Prune(kind) => prune(docker, kind).await,
        _ => Err("not a Docker action".into()),
    }
}

/// What a container action did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// The container changed state (or the action ran).
    Done,
    /// It was in that state already (bollard 0.22 reports the engine's 304 as a result).
    Already,
}

async fn container_action(docker: &Docker, id: &str, name: &str, action: &ContainerAction) -> Outcome {
    let result: Result<Effect, BollardError> = match action {
        ContainerAction::Start => docker.start_container(id, None::<StartContainerOptions>).await.map(|r| match r {
            StartContainerResult::Started => Effect::Done,
            StartContainerResult::AlreadyStarted => Effect::Already,
        }),
        ContainerAction::Stop => {
            let opts = StopContainerOptions { t: Some(STOP_TIMEOUT_SECS), signal: None };
            docker.stop_container(id, Some(opts)).await.map(|r| match r {
                StopContainerResult::Stopped => Effect::Done,
                StopContainerResult::AlreadyStopped => Effect::Already,
            })
        }
        ContainerAction::Restart => {
            let opts = RestartContainerOptions { t: Some(STOP_TIMEOUT_SECS), signal: None };
            docker.restart_container(id, Some(opts)).await.map(|_| Effect::Done)
        }
        ContainerAction::Kill => docker.kill_container(id, None).await.map(|_| Effect::Done),
        ContainerAction::Pause => docker.pause_container(id).await.map(|_| Effect::Done),
        ContainerAction::Unpause => docker.unpause_container(id).await.map(|_| Effect::Done),
        ContainerAction::Remove { force, volumes } => {
            let opts = RemoveContainerOptions { v: *volumes, force: *force, link: false };
            docker.remove_container(id, Some(opts)).await.map(|_| Effect::Done)
        }
    };
    action_outcome(action, name, result)
}

/// The message of a container action (rule 71): done, failed with the engine's reason, or, for a
/// start or stop of a container already in that state, information: "name is already running".
pub(super) fn action_outcome(action: &ContainerAction, name: &str, result: Result<Effect, BollardError>) -> Outcome {
    let (verb, done) = match action {
        ContainerAction::Start => ("start", "Started"),
        ContainerAction::Stop => ("stop", "Stopped"),
        ContainerAction::Restart => ("restart", "Restarted"),
        ContainerAction::Kill => ("kill", "Killed"),
        ContainerAction::Pause => ("pause", "Paused"),
        ContainerAction::Unpause => ("resume", "Resumed"),
        ContainerAction::Remove { .. } => ("remove", "Removed"),
    };
    match result {
        Ok(Effect::Done) => Ok((NoticeKind::Success, format!("{done} {name}"))),
        Ok(Effect::Already) => {
            let state = if matches!(action, ContainerAction::Start) { "running" } else { "stopped" };
            Ok((NoticeKind::Info, format!("{name} is already {state}")))
        }
        Err(e) => Err(fail(verb, name, &e)),
    }
}

/// How many a prune removed. The engine writes the list as `null` when it removed nothing (a Go
/// nil slice: its prune reports have no `omitempty` and no other way to say "none"), so a list
/// that is not there is an empty one, not an unknown count (rule 68).
fn removed<T>(v: &Option<Vec<T>>) -> usize {
    v.as_ref().map_or(0, Vec::len)
}

async fn prune(docker: &Docker, kind: &PruneKind) -> Result<String, String> {
    match kind {
        PruneKind::Containers => docker
            .prune_containers(None::<PruneContainersOptions>)
            .await
            .map(|r| pruned("containers", removed(&r.containers_deleted), r.space_reclaimed))
            .map_err(|e| fail("prune", "containers", &e)),
        PruneKind::Images => docker
            .prune_images(None::<PruneImagesOptions>)
            .await
            .map(|r| pruned("images", removed(&r.images_deleted), r.space_reclaimed))
            .map_err(|e| fail("prune", "images", &e)),
        PruneKind::ImagesAll => {
            let filters = HashMap::from([("dangling".to_string(), vec!["false".to_string()])]);
            let opts = PruneImagesOptions { filters: Some(filters) };
            docker
                .prune_images(Some(opts))
                .await
                .map(|r| pruned("images", removed(&r.images_deleted), r.space_reclaimed))
                .map_err(|e| fail("prune", "images", &e))
        }
        PruneKind::Volumes => docker
            .prune_volumes(None::<PruneVolumesOptions>)
            .await
            .map(|r| pruned("volumes", removed(&r.volumes_deleted), r.space_reclaimed))
            .map_err(|e| fail("prune", "volumes", &e)),
        PruneKind::Networks => docker
            .prune_networks(None::<PruneNetworksOptions>)
            .await
            .map(|r| pruned("networks", removed(&r.networks_deleted), None))
            .map_err(|e| fail("prune", "networks", &e)),
        PruneKind::BuildCache => docker
            .prune_build(None::<PruneBuildOptions>)
            .await
            .map(|r| pruned("build cache entries", removed(&r.caches_deleted), r.space_reclaimed))
            .map_err(|e| fail("prune", "build cache", &e)),
    }
}

/// The result of a prune (rule 68): how many were removed and how much space it freed, the size
/// only where the engine gave one (the networks' prune has none; a negative one is none): then the
/// text says only what was removed, never "reclaimed 0 B". Nothing removed and nothing freed is
/// "No containers to prune".
pub(super) fn pruned(what: &str, removed: usize, reclaimed: Option<i64>) -> String {
    let size = reclaimed.and_then(|b| u64::try_from(b).ok());
    match (removed, size) {
        (0, None | Some(0)) => format!("No {what} to prune"),
        (0, Some(b)) => format!("No {what} removed, reclaimed {}", super::model::format_bytes(b)),
        (n, Some(b)) => format!("Pruned {n} {what}, reclaimed {}", super::model::format_bytes(b)),
        (n, None) => format!("Pruned {n} {what}"),
    }
}

fn fail(verb: &str, name: &str, e: &BollardError) -> String {
    format!("Could not {verb} {name}: {}", err_text(e))
}

/// The daemon's message for server errors, otherwise the error's display text.
pub fn err_text(e: &BollardError) -> String {
    match e {
        BollardError::DockerResponseServerError { message, .. } => message.trim().to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Polling
// ---------------------------------------------------------------------------

type InspectCache = HashMap<String, (String, api::ContainerInspectResponse)>;

struct Poller {
    inner: Arc<Inner>,
    gen: u64,
    docker: Docker,
    remote: bool,
    notify: Arc<Notify>,
    stats: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
    internal: UnboundedSender<Internal>,
}

/// Lists, stats and totals for one session. Runs until aborted or the connection is lost.
async fn poll_loop(p: Poller) {
    let mut tick = time::interval(STATS_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_list: Option<Instant> = None;
    let mut inspects = InspectCache::new();
    let mut failures = 0u32;
    loop {
        let forced = tokio::select! {
            _ = tick.tick() => false,
            _ = p.notify.notified() => {
                if let Some(t) = last_list {
                    let since = t.elapsed();
                    if since < LIST_DEBOUNCE {
                        time::sleep(LIST_DEBOUNCE - since).await;
                    }
                }
                true
            }
        };
        if !is_current(&p.inner, p.gen) {
            return;
        }
        // A remote engine is only polled while its page is open; the connection stays up.
        if p.remote && !lock(&p.inner.shared).page_open {
            abort_stats(&p.stats);
            continue;
        }
        let due = forced || last_list.is_none_or(|t| t.elapsed() >= LIST_INTERVAL);
        if due {
            last_list = Some(Instant::now());
            match refresh_lists(&p.docker, &mut inspects).await {
                Ok(lists) => {
                    failures = 0;
                    apply_lists(&p.inner, lists);
                }
                Err(error) => {
                    failures += 1;
                    {
                        let mut s = lock(&p.inner.shared);
                        s.error = Some(error.clone());
                        s.last_error_at = Some(Instant::now());
                    }
                    p.inner.publish();
                    if failures >= LIST_FAILURES_BEFORE_LOST {
                        let _ = p.internal.send(Internal::Lost { gen: p.gen, error });
                        return;
                    }
                }
            }
        }
        sync_stats(&p);
        publish_totals(&p.inner);
    }
}

struct Lists {
    containers: Vec<Container>,
    images: Vec<Image>,
    volumes: Vec<Volume>,
    networks: Vec<Network>,
}

async fn refresh_lists(docker: &Docker, inspects: &mut InspectCache) -> Result<Lists, String> {
    let raw = docker
        .list_containers(Some(ListContainersOptions { all: true, ..Default::default() }))
        .await
        .map_err(|e| err_text(&e))?;
    // TMOP's own volume helpers are not the user's containers.
    let raw: Vec<_> = raw.into_iter().filter(|c| !files::is_helper(c.labels.as_ref())).collect();
    let users = volume_users(&raw);

    let mut containers = Vec::with_capacity(raw.len());
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    let mut live = HashSet::new();
    for c in &raw {
        let id = c.id.clone().unwrap_or_default();
        let state = c.state.as_ref().map(ToString::to_string).unwrap_or_default();
        // Inspect only when the state changed since the last poll; exit code, OOM and restart count come from it.
        if inspects.get(&id).is_none_or(|(key, _)| *key != state) {
            if let Ok(info) = docker.inspect_container(&id, None).await {
                inspects.insert(id.clone(), (state, info));
            }
        }
        containers.push(map_container(c, inspects.get(&id).map(|(_, i)| i)));
        if let Some(nets) = c.network_settings.as_ref().and_then(|n| n.networks.as_ref()) {
            let name = c.names.iter().flatten().next().map(|n| n.trim_start_matches('/').to_string());
            for net in nets.keys() {
                let entry = members.entry(net.clone()).or_default();
                entry.push(name.clone().unwrap_or_else(|| id.clone()));
            }
        }
        live.insert(id);
    }
    inspects.retain(|id, _| live.contains(id));

    let images = docker
        .list_images(Some(ListImagesOptions { all: false, ..Default::default() }))
        .await
        .map_err(|e| err_text(&e))?
        .iter()
        .map(map_image)
        .collect();
    let volumes = docker
        .list_volumes(None::<ListVolumesOptions>)
        .await
        .map_err(|e| err_text(&e))?
        .volumes
        .unwrap_or_default()
        .iter()
        .map(|v| {
            let mut volume = map_volume(v);
            // The volume list carries no usage data; count the containers that mount the volume.
            volume.ref_count = volume.ref_count.or(Some(users.get(&volume.name).copied().unwrap_or(0)));
            volume
        })
        .collect();
    let networks = docker
        .list_networks(None)
        .await
        .map_err(|e| err_text(&e))?
        .iter()
        .map(|n| {
            let name = n.name.clone().unwrap_or_default();
            let attached = members.get(&name).cloned().unwrap_or_default();
            map_network(n, &attached)
        })
        .collect();
    Ok(Lists { containers, images, volumes, networks })
}

/// Number of containers that mount each named volume.
pub fn volume_users(containers: &[api::ContainerSummary]) -> HashMap<String, i64> {
    let mut users: HashMap<String, i64> = HashMap::new();
    for c in containers {
        let names: BTreeSet<&str> = c.mounts.iter().flatten().filter_map(|m| m.name.as_deref()).collect();
        for name in names {
            *users.entry(name.to_string()).or_default() += 1;
        }
    }
    users
}

fn apply_lists(inner: &Inner, lists: Lists) {
    {
        let mut s = lock(&inner.shared);
        s.stacks = stacks_from(&lists.containers);
        s.containers = lists.containers;
        s.images = lists.images;
        s.volumes = lists.volumes;
        s.networks = lists.networks;
        s.list_seq += 1;
        s.last_list_at = Some(Instant::now());
        s.error = None;
    }
    inner.publish();
}

/// Starts a stats stream for each tracked container and stops the others.
fn sync_stats(p: &Poller) {
    let tracked: BTreeSet<String> = {
        let s = lock(&p.inner.shared);
        let mut running: Vec<(&str, &str)> = s
            .containers
            .iter()
            .filter(|c| c.state.is_running())
            .map(|c| (c.name.as_str(), c.id.as_str()))
            .collect();
        running.sort();
        running.into_iter().take(MAX_TRACKED).map(|(_, id)| id.to_string()).collect()
    };

    {
        let mut tasks = lock(&p.stats);
        let stale: Vec<String> = tasks.keys().filter(|id| !tracked.contains(*id)).cloned().collect();
        for id in stale {
            if let Some(h) = tasks.remove(&id) {
                h.abort();
            }
        }
        for id in &tracked {
            if tasks.get(id).is_none_or(JoinHandle::is_finished) {
                let h = tokio::spawn(stats_task(p.docker.clone(), id.clone(), p.gen, Arc::clone(&p.inner)));
                tasks.insert(id.clone(), h);
            }
        }
    }

    let mut s = lock(&p.inner.shared);
    // A container that stops or pauses keeps its history while it exists (#256): when it runs
    // again its samples continue after a gap, instead of the graphs starting over.
    let existing: HashSet<String> = s.containers.iter().map(|c| c.id.clone()).collect();
    s.stats.retain(|id, _| tracked.contains(id) || existing.contains(id));
    for (id, st) in s.stats.iter_mut() {
        if !tracked.contains(id) {
            st.untrack();
        }
    }
    for id in &tracked {
        s.stats.entry(id.clone()).or_default().tracked = true;
    }
}

fn abort_stats(stats: &Mutex<HashMap<String, JoinHandle<()>>>) {
    for (_, h) in lock(stats).drain() {
        h.abort();
    }
}

async fn stats_task(docker: Docker, id: String, gen: u64, inner: Arc<Inner>) {
    let mut stream = Box::pin(docker.stats(&id, Some(StatsOptions { stream: true, one_shot: false })));
    // A message without an `os_type` (an engine before Docker 29) is read as the engine's OS.
    let engine_os = lock(&inner.shared).info.as_ref().map(|i| i.os_type.clone()).unwrap_or_default();
    let mut reader = StatsReader::on_engine(engine_os);
    while let Some(item) = stream.next().await {
        if !is_current(&inner, gen) {
            return;
        }
        let Ok(resp) = item else { return };
        let now = Instant::now();
        let Some((sample, arrival)) = reader.read(&resp, now, crate::metrics::sample_time::now().as_secs_f64()) else { continue };
        if let Some(entry) = lock(&inner.shared).stats.get_mut(&id) {
            entry.push(sample, arrival, now);
        }
    }
}

/// Turns the messages of one stats stream into samples (#256): keeps the counters of the message
/// before for the rates, and skips messages that are not samples.
#[derive(Debug, Default)]
pub struct StatsReader {
    prev: Option<PrevStats>,
    /// The engine's OS, for a message that carries no `os_type` of its own (rule 66).
    engine_os: String,
}

impl StatsReader {
    /// A reader of the stats of an engine whose OS is `engine_os` ("linux", "windows").
    pub fn on_engine(engine_os: impl Into<String>) -> Self {
        Self { prev: None, engine_os: engine_os.into() }
    }

    /// The sample of `resp`, which came at `now` (`local` seconds on the sample clock), and how it
    /// came; `None` for a message that carries no stats (the engine sends such empty messages for
    /// a container that has stopped).
    pub fn read(&mut self, resp: &api::ContainerStatsResponse, now: Instant, local: f64) -> Option<(StatsSample, Arrival)> {
        if is_empty_stats(resp) {
            return None;
        }
        let fresh = self.prev.is_none();
        let platform = Platform::of(resp.os_type.as_deref(), &self.engine_os);
        let (sample, next) = sample_from_stats_on(resp, self.prev.as_ref(), now, platform);
        self.prev = Some(next);
        let preread = resp.preread.as_deref().and_then(parse_engine_time);
        Some((sample, Arrival { preread, fresh, local }))
    }
}

/// A message without a sample: no time stamp from the engine and no CPU or memory figures (what
/// the engine sends for a container that is not running).
fn is_empty_stats(resp: &api::ContainerStatsResponse) -> bool {
    let no_read = resp.read.as_deref().and_then(parse_engine_time).is_none();
    let no_cpu = resp.cpu_stats.as_ref().and_then(|c| c.cpu_usage.as_ref()).and_then(|u| u.total_usage).is_none_or(|u| u == 0);
    // A Windows container's message has no `usage`: its memory is the private working set.
    let no_mem = resp.memory_stats.as_ref().is_none_or(|m| m.usage.is_none() && m.privateworkingset.is_none());
    no_read && no_cpu && no_mem
}

fn publish_totals(inner: &Inner) {
    {
        let mut s = lock(&inner.shared);
        let now = crate::metrics::sample_time::now().as_secs_f64();
        let t = totals_at(&s, now);
        s.totals_hist.push(&t, now);
        s.totals = t;
        s.stats_seq += 1;
    }
    inner.publish();
}

/// The totals of the snapshot at `now` (seconds on the sample clock): the counts of containers
/// by state, and the sums (rule 65) over the tracked containers' current samples, so a stalled
/// stream adds nothing (rule 70).
pub fn totals_at(s: &Shared, now: f64) -> Totals {
    let mut t = Totals { containers: s.containers.len(), ..Default::default() };
    for c in &s.containers {
        match c.state {
            ContainerState::Running => t.running += 1,
            ContainerState::Paused => t.paused += 1,
            _ => {}
        }
    }
    t.stopped = t.containers - t.running - t.paused;
    // The tracked containers: those with a stats stream (an untracked one keeps its history
    // but has no newest sample, and is not running).
    let tracked: Vec<StatsSample> = s.stats.values().filter(|st| st.tracked).map(|st| st.current(now)).collect();
    t.sum(&tracked)
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Tracks container deaths per container to detect restart loops.
#[derive(Debug, Default)]
pub struct RestartTracker {
    deaths: HashMap<String, VecDeque<Instant>>,
    alerted: HashMap<String, Instant>,
    /// Time of the last `kill` event per container.
    kills: HashMap<String, Instant>,
}

impl RestartTracker {
    /// Records a `kill` event for container `id`. Docker emits it before the `die` of a stop,
    /// kill or restart.
    pub fn note_kill(&mut self, id: &str, now: Instant) {
        self.kills.insert(id.to_string(), now);
    }

    /// Whether a non-zero exit of container `id` at `now` is a stop that was asked for: a
    /// `kill` event seen shortly before, or a stop TMOP sent (`requested`) shortly before.
    pub fn exit_expected(&self, id: &str, now: Instant, requested: &HashMap<String, Instant>) -> bool {
        let recent = |t: Option<&Instant>, window: Duration| t.is_some_and(|t| now.saturating_duration_since(*t) <= window);
        recent(self.kills.get(id), KILL_EXIT_WINDOW) || recent(requested.get(id), REQUESTED_STOP_WINDOW)
    }

    /// Records a `die` event for container `id`. Returns true when the container has died
    /// at least three times within the last minute and no restart-loop alert was raised for
    /// it in the last five minutes.
    pub fn record(&mut self, id: &str, now: Instant) -> bool {
        let times = self.deaths.entry(id.to_string()).or_default();
        times.push_back(now);
        while times.front().is_some_and(|t| now.saturating_duration_since(*t) > RESTART_WINDOW) {
            times.pop_front();
        }
        if times.len() < RESTART_DEATHS {
            return false;
        }
        if self.alerted.get(id).is_some_and(|t| now.saturating_duration_since(*t) < RESTART_ALERT_COOLDOWN) {
            return false;
        }
        self.alerted.insert(id.to_string(), now);
        true
    }
}

/// Records a stop, kill, restart or remove that TMOP sent for container `id` and forgets
/// entries older than [`REQUESTED_STOP_WINDOW`].
fn note_requested_stop(stops: &mut HashMap<String, Instant>, id: &str, now: Instant) {
    stops.retain(|_, t| now.saturating_duration_since(*t) <= REQUESTED_STOP_WINDOW);
    stops.insert(id.to_string(), now);
}

/// The result of decoding one engine event.
#[derive(Debug)]
pub struct Decoded {
    pub event: EngineEvent,
    /// Name (or id) of the container, used as the alert's container.
    pub container: String,
    pub alerts: Vec<AlertKind>,
    /// True when the event changes the container list.
    pub refresh: bool,
}

/// Turns an engine event into an [`EngineEvent`], alerts and a refresh request. `requested`
/// holds the stops TMOP sent, see [`RestartTracker::exit_expected`].
pub fn decode_event(
    msg: &api::EventMessage,
    restarts: &mut RestartTracker,
    requested: &HashMap<String, Instant>,
    now: Instant,
) -> Decoded {
    let kind = msg.typ.as_ref().map(ToString::to_string).unwrap_or_default();
    let action = msg.action.clone().unwrap_or_default();
    let verb = action.split(':').next().unwrap_or("").trim().to_string();
    let actor = msg.actor.as_ref();
    let id = actor.and_then(|a| a.id.clone()).unwrap_or_default();
    let attrs = actor.and_then(|a| a.attributes.as_ref());
    let name = attrs
        .and_then(|a| a.get("name"))
        .filter(|n| !n.is_empty())
        .cloned()
        .unwrap_or_else(|| id.clone());

    let mut alerts = Vec::new();
    let mut refresh = false;
    if kind == "container" {
        refresh = REFRESH_ACTIONS.contains(&verb.as_str());
        match verb.as_str() {
            "kill" => restarts.note_kill(&id, now),
            "die" => {
                if let Some(code) = attrs.and_then(|a| a.get("exitCode")).filter(|c| c.as_str() != "0") {
                    if !restarts.exit_expected(&id, now, requested) {
                        alerts.push(AlertKind::UnexpectedExit { code: code.parse().unwrap_or(-1) });
                    }
                }
                if restarts.record(&id, now) {
                    alerts.push(AlertKind::RestartLoop);
                }
            }
            "oom" => alerts.push(AlertKind::OomKilled),
            _ => {}
        }
    }
    Decoded {
        event: EngineEvent { at: now, kind, action, actor: name.clone() },
        container: name,
        alerts,
        refresh,
    }
}

/// Whether the event is about one of TMOP's own volume helpers. Container events carry
/// the container's labels as attributes.
pub fn is_helper_event(msg: &api::EventMessage) -> bool {
    files::is_helper(msg.actor.as_ref().and_then(|a| a.attributes.as_ref()))
}

async fn events_loop(docker: Docker, inner: Arc<Inner>, gen: u64, notify: Arc<Notify>) {
    let mut restarts = RestartTracker::default();
    loop {
        let mut stream = Box::pin(docker.events(None));
        while let Some(item) = stream.next().await {
            if !is_current(&inner, gen) {
                return;
            }
            let Ok(msg) = item else { break };
            if is_helper_event(&msg) {
                continue;
            }
            let decoded = {
                let requested = lock(&inner.requested_stops);
                decode_event(&msg, &mut restarts, &requested, Instant::now())
            };
            {
                let mut s = lock(&inner.shared);
                let context = s.active.clone();
                s.events.push_back(decoded.event);
                while s.events.len() > EVENTS_KEPT {
                    s.events.pop_front();
                }
                for kind in decoded.alerts {
                    s.alerts.push_back(Alert {
                        kind,
                        container: decoded.container.clone(),
                        context: context.clone(),
                        at: Instant::now(),
                    });
                }
                while s.alerts.len() > ALERTS_KEPT {
                    s.alerts.pop_front();
                }
            }
            if decoded.refresh {
                notify.notify_one();
            }
            inner.publish();
        }
        if !is_current(&inner, gen) {
            return;
        }
        time::sleep(EVENT_RECONNECT).await;
    }
}

// ---------------------------------------------------------------------------
// Mapping: bollard models to plain model types
// ---------------------------------------------------------------------------

fn short_id(id: &str) -> String {
    id.strip_prefix("sha256:").unwrap_or(id).chars().take(12).collect()
}

fn label(labels: &BTreeMap<String, String>, key: &str) -> Option<String> {
    labels.get(key).filter(|v| !v.is_empty()).cloned()
}

fn btree(m: &HashMap<String, String>) -> BTreeMap<String, String> {
    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Maps a container summary, with optional inspect data for exit code, OOM flag and restart count.
pub fn map_container(c: &api::ContainerSummary, inspect: Option<&api::ContainerInspectResponse>) -> Container {
    let id = c.id.clone().unwrap_or_default();
    let labels = c.labels.as_ref().map(btree).unwrap_or_default();
    let state = c.state.as_ref().map(|s| ContainerState::parse(s.as_ref())).unwrap_or_default();
    let ports = c
        .ports
        .iter()
        .flatten()
        .map(|p| PortMapping {
            ip: p.ip.clone().unwrap_or_default(),
            private_port: p.private_port,
            public_port: p.public_port,
            proto: p
                .typ
                .as_ref()
                .map(ToString::to_string)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "tcp".into())
                .to_ascii_lowercase(),
        })
        .collect();
    let name = c
        .names
        .iter()
        .flatten()
        .next()
        .map(|n| n.trim_start_matches('/').to_string())
        .unwrap_or_else(|| short_id(&id));
    let mut out = Container {
        short_id: short_id(&id),
        name,
        image: c.image.clone().unwrap_or_default(),
        image_id: c.image_id.clone().unwrap_or_default(),
        command: c.command.clone().unwrap_or_default(),
        created: c.created.filter(|t| *t > 0),
        state,
        status: c.status.clone().unwrap_or_default(),
        ports,
        stack: label(&labels, LABEL_PROJECT),
        service: label(&labels, LABEL_SERVICE),
        compose_file: label(&labels, LABEL_CONFIG_FILES),
        compose_dir: label(&labels, LABEL_WORKING_DIR),
        labels,
        id,
        ..Default::default()
    };
    if let Some(i) = inspect {
        out.exit_code = i.state.as_ref().and_then(|s| s.exit_code);
        out.oom_killed = i.state.as_ref().and_then(|s| s.oom_killed).unwrap_or(false);
        out.restart_count = i.restart_count.and_then(|n| u64::try_from(n).ok());
    }
    out
}

/// Maps an image. An image without a real tag is dangling.
pub fn map_image(i: &api::ImageSummary) -> Image {
    Image {
        id: i.id.clone(),
        short_id: short_id(&i.id),
        repo_tags: i.repo_tags.clone(),
        repo_digests: i.repo_digests.clone(),
        created: i.created,
        size: i.size.max(0) as u64,
        shared_size: i.shared_size,
        containers: i.containers,
        dangling: i.repo_tags.iter().all(|t| t == "<none>:<none>"),
        labels: btree(&i.labels),
    }
}

pub fn map_volume(v: &api::Volume) -> Volume {
    let labels = btree(&v.labels);
    let usage = v.usage_data.as_ref();
    Volume {
        name: v.name.clone(),
        driver: v.driver.clone(),
        mountpoint: v.mountpoint.clone(),
        created: v.created_at.as_ref().map(ToString::to_string),
        scope: v.scope.as_ref().map(ToString::to_string).unwrap_or_default(),
        size: usage.and_then(|u| u64::try_from(u.size).ok()),
        ref_count: usage.map(|u| u.ref_count),
        stack: label(&labels, LABEL_PROJECT),
        labels,
    }
}

/// Maps a network. `attached` holds the names of the containers connected to it.
pub fn map_network(n: &api::Network, attached: &[String]) -> Network {
    let labels = n.labels.as_ref().map(btree).unwrap_or_default();
    let id = n.id.clone().unwrap_or_default();
    let configs = n.ipam.as_ref().and_then(|i| i.config.as_ref()).map(Vec::as_slice).unwrap_or_default();
    Network {
        short_id: short_id(&id),
        id,
        name: n.name.clone().unwrap_or_default(),
        driver: n.driver.clone().unwrap_or_default(),
        scope: n.scope.clone().unwrap_or_default(),
        internal: n.internal.unwrap_or(false),
        attachable: n.attachable.unwrap_or(false),
        ipv6: n.enable_ipv6.unwrap_or(false),
        subnets: configs.iter().filter_map(|c| c.subnet.clone()).collect(),
        gateways: configs.iter().filter_map(|c| c.gateway.clone()).collect(),
        created: n.created.as_ref().map(ToString::to_string),
        containers: attached.to_vec(),
        stack: label(&labels, LABEL_PROJECT),
        labels,
    }
}

/// A count or size the engine gave: `None` where it left it out or gave a negative one (rule 68).
fn count(v: Option<i64>) -> Option<u64> {
    v.and_then(|n| u64::try_from(n).ok())
}

/// Maps engine info and version into [`EngineInfo`].
pub fn map_info(info: &api::SystemInfo, version: Option<&api::SystemVersion>) -> EngineInfo {
    EngineInfo {
        id: info.id.clone().unwrap_or_default(),
        name: info.name.clone().unwrap_or_default(),
        server_version: version
            .and_then(|v| v.version.clone())
            .or_else(|| info.server_version.clone())
            .unwrap_or_default(),
        api_version: version.and_then(|v| v.api_version.clone()).unwrap_or_default(),
        os: info.operating_system.clone().unwrap_or_default(),
        os_type: info.os_type.clone().unwrap_or_default(),
        arch: info.architecture.clone().unwrap_or_default(),
        kernel: info.kernel_version.clone().unwrap_or_default(),
        cpus: count(info.ncpu).filter(|n| *n > 0),
        mem_total: count(info.mem_total).filter(|n| *n > 0),
        containers: count(info.containers),
        containers_running: count(info.containers_running),
        containers_paused: count(info.containers_paused),
        containers_stopped: count(info.containers_stopped),
        images: count(info.images),
        driver: info.driver.clone().unwrap_or_default(),
        docker_root: info.docker_root_dir.clone().unwrap_or_default(),
        cgroup_version: info.cgroup_version.as_ref().map(ToString::to_string).unwrap_or_default(),
        swarm: info
            .swarm
            .as_ref()
            .and_then(|s| s.local_node_state.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default(),
        warnings: info.warnings.clone().unwrap_or_default(),
    }
}

/// Counters from the previous stats message of one container, for rates; `None` where that
/// message did not carry them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PrevStats {
    pub net_rx: Option<u64>,
    pub net_tx: Option<u64>,
    pub blk_read: Option<u64>,
    pub blk_write: Option<u64>,
    /// The engine's `read` stamp of that message (seconds since 1970).
    pub read: Option<f64>,
    /// When it came (for an engine that stamps no `read`).
    pub at: Option<Instant>,
}

/// Converts one stats message into a sample (rule 63). Returns the sample and the counters to keep
/// for the next call.
///
/// * CPU: the engine's own pair, `cpu_stats` against `precpu_stats` (its reading of the message
///   before), so the share covers the engine's interval. The first message of a stream has no
///   `precpu_stats` (or zeros): no reading.
/// * Network and block I/O: rates of the counters against those of the message before (`prev`),
///   over the time between the engine's `read` stamps of the two; only where a message has no
///   stamp, over the time between their arrival (`now`). The first message: no reading.
/// * A figure the message does not carry is no reading, never 0.
pub fn sample_from_stats(
    cur: &api::ContainerStatsResponse,
    prev: Option<&PrevStats>,
    now: Instant,
) -> (StatsSample, PrevStats) {
    sample_from_stats_on(cur, prev, now, Platform::of(cur.os_type.as_deref(), ""))
}

/// The operating system a container's stats message is read as (rule 66), chosen as `docker
/// stats` does (cli/command/container/stats_helpers.go): by the message's own `os_type` (engines
/// from Docker 29 send it); where it has none, by the engine's. Anything but "windows" is read
/// as a Linux container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Platform {
    #[default]
    Linux,
    Windows,
}

impl Platform {
    /// The platform of a message with `message_os` (its `os_type`) on an engine of `engine_os`.
    pub fn of(message_os: Option<&str>, engine_os: &str) -> Self {
        let os = message_os.map(str::trim).filter(|o| !o.is_empty()).unwrap_or(engine_os.trim());
        if os.eq_ignore_ascii_case("windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// A Windows container's CPU share (rule 66), as `calculateCPUPercentWindows` of the `docker
/// stats` CLI works it out: its CPU time is counted in 100 ns, between the engine's `preread`
/// and `read` it could have used `num_procs` of them per 100 ns. No reading without a `preread`
/// (the first message of a stream has the engine's "no time" there), without the processor count,
/// without the counter of the message before, and when the counter went back.
pub fn windows_cpu_percent(cur: &api::ContainerStatsResponse) -> Option<f32> {
    let read = cur.read.as_deref().and_then(engine_time_nanos)?;
    let preread = cur.preread.as_deref().and_then(engine_time_nanos)?;
    let procs = u128::from(cur.num_procs.filter(|n| *n > 0)?);
    let total = |c: Option<&api::ContainerCpuStats>| c.and_then(|c| c.cpu_usage.as_ref()).and_then(|u| u.total_usage);
    let (now_used, before) = (total(cur.cpu_stats.as_ref())?, total(cur.precpu_stats.as_ref())?);
    let possible = u128::try_from((read - preread) / 100).ok()?.checked_mul(procs)?;
    if possible == 0 || now_used < before {
        return None;
    }
    Some(((now_used - before) as f64 / possible as f64 * 100.0) as f32).filter(|p| p.is_finite())
}

/// [`sample_from_stats`] for a message of a known `platform` (rules 63 and 66). A Windows
/// container has no memory limit (so no share of it) and no PIDs figure: its memory is the
/// private working set; its block I/O is its storage's read and write bytes.
pub fn sample_from_stats_on(
    cur: &api::ContainerStatsResponse,
    prev: Option<&PrevStats>,
    now: Instant,
    platform: Platform,
) -> (StatsSample, PrevStats) {
    let windows = platform == Platform::Windows;
    let cpu = cur.cpu_stats.as_ref();
    let precpu = cur.precpu_stats.as_ref();
    let total = |c: Option<&api::ContainerCpuStats>| c.and_then(|c| c.cpu_usage.as_ref()).and_then(|u| u.total_usage);
    let system = |c: Option<&api::ContainerCpuStats>| c.and_then(|c| c.system_cpu_usage);
    let online = cpu
        .and_then(|c| c.online_cpus)
        .filter(|n| *n > 0)
        .map(u64::from)
        .or_else(|| {
            cpu.and_then(|c| c.cpu_usage.as_ref())
                .and_then(|u| u.percpu_usage.as_ref())
                .map(|v| v.len() as u64)
        })
        .unwrap_or(1)
        .max(1);
    let cpu_pct = if windows { windows_cpu_percent(cur) } else { cpu_percent(total(cpu), total(precpu), system(cpu), system(precpu), online) };

    let mem = cur.memory_stats.as_ref();
    // Page cache the kernel can drop is not counted as used (as `docker stats` does); a message
    // without the figure counts all of the usage. Windows: the private working set, no limit.
    let cache = mem.and_then(|m| m.stats.as_ref()).and_then(|s| s.get("inactive_file").or_else(|| s.get("cache")).copied()).unwrap_or(0);
    let mem_used = if windows { mem.and_then(|m| m.privateworkingset) } else { mem.and_then(|m| m.usage).map(|u| u.saturating_sub(cache)) };
    let mem_limit = if windows { None } else { mem.and_then(|m| m.limit).filter(|l| *l > 0) };
    let mem_pct = mem_used.zip(mem_limit).map(|(u, l)| (u as f64 * 100.0 / l as f64) as f32);

    // Summed over the interfaces; no reading when the message has none (no networking) or one
    // lacks a counter.
    let net = |f: fn(&api::ContainerNetworkStats) -> Option<u64>| cur.networks.as_ref().filter(|n| !n.is_empty()).and_then(|nets| nets.values().map(f).sum::<Option<u64>>());
    let (net_rx, net_tx) = (net(|n| n.rx_bytes), net(|n| n.tx_bytes));
    let blk = |want: &str| {
        cur.blkio_stats.as_ref().and_then(|b| b.io_service_bytes_recursive.as_ref()).and_then(|entries| {
            entries.iter().filter(|e| e.op.as_deref().is_some_and(|op| op.eq_ignore_ascii_case(want))).map(|e| e.value).sum::<Option<u64>>()
        })
    };
    let storage = cur.storage_stats.as_ref();
    let (blk_read, blk_write) =
        if windows { (storage.and_then(|s| s.read_size_bytes), storage.and_then(|s| s.write_size_bytes)) } else { (blk("read"), blk("write")) };

    let read = cur.read.as_deref().and_then(parse_engine_time);
    // The interval: between the engine's stamps; between arrivals only without them.
    let dt = prev.and_then(|p| match (read, p.read) {
        (Some(a), Some(b)) => Some(a - b),
        _ => p.at.map(|t| now.saturating_duration_since(t).as_secs_f64()),
    });
    let prev_counter = |f: fn(&PrevStats) -> Option<u64>| prev.and_then(f);
    let sample = StatsSample {
        cpu_pct,
        mem_used,
        mem_limit,
        mem_pct,
        net_rx_bps: rate(net_rx, prev_counter(|p| p.net_rx), dt),
        net_tx_bps: rate(net_tx, prev_counter(|p| p.net_tx), dt),
        blk_read_bps: rate(blk_read, prev_counter(|p| p.blk_read), dt),
        blk_write_bps: rate(blk_write, prev_counter(|p| p.blk_write), dt),
        pids: if windows { None } else { cur.pids_stats.as_ref().and_then(|p| p.current) },
        read,
    };
    let next = PrevStats { net_rx, net_tx, blk_read, blk_write, read, at: Some(now) };
    (sample, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> Option<HashMap<String, String>> {
        Some(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }

    #[test]
    fn container_maps_compose_labels_and_state() {
        let c = api::ContainerSummary {
            id: Some("0123456789abcdef0123".into()),
            names: Some(vec!["/shop-api-1".into()]),
            image: Some("shop-api:latest".into()),
            created: Some(1_700_000_000),
            state: Some(api::ContainerSummaryStateEnum::EXITED),
            status: Some("Exited (137) 2 minutes ago".into()),
            labels: labels(&[
                (LABEL_PROJECT, "shop"),
                (LABEL_SERVICE, "api"),
                (LABEL_CONFIG_FILES, "/src/shop/compose.yaml"),
                (LABEL_WORKING_DIR, "/src/shop"),
            ]),
            ports: Some(vec![api::PortSummary {
                ip: Some("0.0.0.0".into()),
                private_port: 8080,
                public_port: Some(80),
                typ: Some(api::PortSummaryTypeEnum::TCP),
            }]),
            ..Default::default()
        };
        let inspect = api::ContainerInspectResponse {
            state: Some(api::ContainerState { exit_code: Some(137), oom_killed: Some(true), ..Default::default() }),
            restart_count: Some(4),
            ..Default::default()
        };
        let m = map_container(&c, Some(&inspect));
        assert_eq!(m.name, "shop-api-1");
        assert_eq!(m.short_id, "0123456789ab");
        assert_eq!(m.state, ContainerState::Exited);
        assert_eq!(m.stack.as_deref(), Some("shop"));
        assert_eq!(m.service.as_deref(), Some("api"));
        assert_eq!(m.compose_file.as_deref(), Some("/src/shop/compose.yaml"));
        assert_eq!(m.compose_dir.as_deref(), Some("/src/shop"));
        assert_eq!(m.exit_code, Some(137));
        assert!(m.oom_killed);
        assert_eq!((m.restart_count, m.created), (Some(4), Some(1_700_000_000)));
        assert_eq!(m.ports[0].proto, "tcp");
        assert_eq!(m.ports[0].public_port, Some(80));
        assert_eq!(m.labels.len(), 4);
    }

    #[test]
    fn container_without_labels_or_inspect() {
        let c = api::ContainerSummary {
            id: Some("abc".into()),
            names: Some(vec!["loose".into()]),
            state: Some(api::ContainerSummaryStateEnum::EMPTY),
            labels: labels(&[(LABEL_PROJECT, "")]),
            ..Default::default()
        };
        let m = map_container(&c, None);
        assert_eq!(m.name, "loose");
        assert_eq!(m.state, ContainerState::Unknown);
        assert_eq!(m.stack, None, "empty label value is ignored");
        assert_eq!(m.exit_code, None);
        assert_eq!((m.restart_count, m.created), (None, None), "no inspect data and no time: no reading, never 0 and never 1970");
    }

    /// Rule 68: what the engine's info leaves out is no reading, not 0 (and a CPU count or memory
    /// size of 0, which no host that runs this has, is none too); a count of 0 is a count.
    #[test]
    fn engine_info_without_a_field_is_no_reading() {
        let m = map_info(&api::SystemInfo::default(), None);
        assert_eq!((m.cpus, m.mem_total, m.containers, m.containers_running, m.containers_paused, m.containers_stopped, m.images), (None, None, None, None, None, None, None));
        assert_eq!((m.containers_by_state(), m.containers_running_of_all()), (None, None), "no row without a count");
        assert_eq!((m.cpus().text(|v| v.to_string()), m.mem_total().text(crate::docker::model::format_bytes), m.images().text(|v| v.to_string())), ("\u{2014}".into(), "\u{2014}".into(), "\u{2014}".into()));
        let info = api::SystemInfo { ncpu: Some(0), mem_total: Some(0), containers: Some(0), containers_running: Some(0), images: Some(-1), ..Default::default() };
        let m = map_info(&info, None);
        assert_eq!((m.cpus, m.mem_total, m.containers, m.containers_running, m.images), (None, None, Some(0), Some(0), None));
        assert_eq!(m.containers_running_of_all().as_deref(), Some("0 running of 0"));
        assert_eq!(m.containers_by_state().as_deref(), Some("0 running"), "only the parts the engine gave");
        let full = api::SystemInfo { ncpu: Some(8), mem_total: Some(16 << 30), containers: Some(5), containers_running: Some(3), containers_paused: Some(0), containers_stopped: Some(2), images: Some(12), ..Default::default() };
        let m = map_info(&full, None);
        assert_eq!((m.cpus, m.mem_total, m.images), (Some(8), Some(16 << 30), Some(12)));
        assert_eq!(m.containers_by_state().as_deref(), Some("3 running, 0 paused, 2 stopped"));
        assert_eq!(m.containers_running_of_all().as_deref(), Some("3 running of 5"));
        let half = api::SystemInfo { containers: Some(5), ..Default::default() };
        assert_eq!(map_info(&half, None).containers_running_of_all().as_deref(), Some("5 in all"));
    }

    /// Rule 68: the text of a prune says only what the engine said.
    #[test]
    fn a_prune_says_only_what_the_engine_said() {
        let mib = Some(5 << 20);
        assert_eq!(pruned("containers", 3, mib), "Pruned 3 containers, reclaimed 5.0 MB");
        assert_eq!(pruned("containers", 3, Some(0)), "Pruned 3 containers, reclaimed 0 B", "the engine said 0: a reading");
        assert_eq!(pruned("networks", 3, None), "Pruned 3 networks", "no size given: no \"reclaimed 0 B\"");
        assert_eq!(pruned("containers", 3, Some(-1)), "Pruned 3 containers", "a size that cannot be: not given");
        assert_eq!(pruned("volumes", 0, Some(0)), "No volumes to prune", "what the engine says when there was nothing");
        assert_eq!(pruned("networks", 0, None), "No networks to prune");
        assert_eq!(pruned("images", 0, mib), "No images removed, reclaimed 5.0 MB");
    }

    /// Rule 68 on the engine's own reply: a prune that removed nothing sends its list as `null`
    /// (`{"ContainersDeleted":null,"SpaceReclaimed":0}`, a Go nil slice without `omitempty`): that
    /// is "nothing to prune", not a prune of an unknown number ("Pruned containers, reclaimed 0 B",
    /// or for networks "the engine did not say what was removed", as the first take of #269 read it).
    #[test]
    fn an_empty_prune_reply_is_nothing_to_prune() {
        let r: api::ContainerPruneResponse = serde_json::from_str(r#"{"ContainersDeleted":null,"SpaceReclaimed":0}"#).unwrap();
        assert_eq!(r.containers_deleted, None, "bollard reads the engine's null as no list");
        assert_eq!(pruned("containers", removed(&r.containers_deleted), r.space_reclaimed), "No containers to prune");
        let r: api::NetworkPruneResponse = serde_json::from_str(r#"{"NetworksDeleted":null}"#).unwrap();
        assert_eq!(pruned("networks", removed(&r.networks_deleted), None), "No networks to prune");
        let r: api::VolumePruneResponse = serde_json::from_str(r#"{"VolumesDeleted":["a","b"],"SpaceReclaimed":1024}"#).unwrap();
        assert_eq!(pruned("volumes", removed(&r.volumes_deleted), r.space_reclaimed), "Pruned 2 volumes, reclaimed 1.0 KB");
    }

    /// Rule 71: a start or stop of a container that is in that state already is information,
    /// "name is already running", not a failure with an empty reason.
    #[test]
    fn a_container_already_in_that_state_is_information() {
        let ok = |a: &ContainerAction, r| action_outcome(a, "web", Ok(r));
        assert_eq!(ok(&ContainerAction::Start, Effect::Already), Ok((NoticeKind::Info, "web is already running".to_string())));
        assert_eq!(ok(&ContainerAction::Stop, Effect::Already), Ok((NoticeKind::Info, "web is already stopped".to_string())));
        assert_eq!(ok(&ContainerAction::Start, Effect::Done), Ok((NoticeKind::Success, "Started web".to_string())));
        assert_eq!(ok(&ContainerAction::Stop, Effect::Done), Ok((NoticeKind::Success, "Stopped web".to_string())));
        assert_eq!(ok(&ContainerAction::Restart, Effect::Done), Ok((NoticeKind::Success, "Restarted web".to_string())));
        let refused = BollardError::DockerResponseServerError { status_code: 409, message: " conflict: removal in progress \n".into() };
        assert_eq!(action_outcome(&ContainerAction::Start, "web", Err(refused)), Err("Could not start web: conflict: removal in progress".to_string()), "a real failure is still one");
    }

    #[test]
    fn image_dangling_when_no_real_tag() {
        let mut img = api::ImageSummary {
            id: "sha256:abcdef1234567890".into(),
            repo_tags: vec![],
            containers: -1,
            size: 2048,
            ..Default::default()
        };
        let m = map_image(&img);
        assert!(m.dangling);
        assert_eq!(m.short_id, "abcdef123456");
        assert_eq!(m.size, 2048);
        assert_eq!(m.containers, -1);

        img.repo_tags = vec!["<none>:<none>".into()];
        assert!(map_image(&img).dangling);

        img.repo_tags = vec!["<none>:<none>".into(), "nginx:latest".into()];
        assert!(!map_image(&img).dangling);
    }

    #[test]
    fn restart_loop_needs_three_deaths_in_a_minute() {
        let mut t = RestartTracker::default();
        let t0 = Instant::now();
        assert!(!t.record("a", t0));
        assert!(!t.record("a", t0 + Duration::from_secs(10)));
        assert!(t.record("a", t0 + Duration::from_secs(20)), "third death in the window");
        assert!(!t.record("a", t0 + Duration::from_secs(30)), "alert cooldown");
        assert!(!t.record("b", t0), "other containers are counted separately");

        let mut slow = RestartTracker::default();
        assert!(!slow.record("c", t0));
        assert!(!slow.record("c", t0 + Duration::from_secs(41)));
        assert!(!slow.record("c", t0 + Duration::from_secs(82)), "first death fell out of the window");
        assert!(slow.record("c", t0 + Duration::from_secs(90)), "41, 82 and 90 are within a minute");
    }

    #[test]
    fn die_event_with_exit_code_alerts_and_refreshes() {
        let mut restarts = RestartTracker::default();
        let msg = api::EventMessage {
            typ: Some(api::EventMessageTypeEnum::CONTAINER),
            action: Some("die".into()),
            actor: Some(api::EventActor {
                id: Some("abc".into()),
                attributes: labels(&[("name", "web"), ("exitCode", "137")]),
            }),
            ..Default::default()
        };
        let none = HashMap::new();
        let d = decode_event(&msg, &mut restarts, &none, Instant::now());
        assert_eq!(d.container, "web");
        assert_eq!(d.event.actor, "web");
        assert_eq!(d.alerts, [AlertKind::UnexpectedExit { code: 137 }]);
        assert!(d.refresh);

        let clean = api::EventMessage {
            action: Some("die".into()),
            actor: Some(api::EventActor { id: Some("abd".into()), attributes: labels(&[("exitCode", "0")]) }),
            ..msg.clone()
        };
        let d = decode_event(&clean, &mut restarts, &none, Instant::now());
        assert!(d.alerts.is_empty(), "exit code 0 is not an alert");
        assert_eq!(d.container, "abd", "falls back to the id");
    }

    fn container_event(action: &str, id: &str, exit_code: Option<&str>) -> api::EventMessage {
        let mut attrs = vec![("name", "web")];
        if let Some(code) = exit_code {
            attrs.push(("exitCode", code));
        }
        api::EventMessage {
            typ: Some(api::EventMessageTypeEnum::CONTAINER),
            action: Some(action.into()),
            actor: Some(api::EventActor { id: Some(id.into()), attributes: labels(&attrs) }),
            ..Default::default()
        }
    }

    #[test]
    fn die_after_kill_is_not_alerted() {
        let mut restarts = RestartTracker::default();
        let none = HashMap::new();
        let t0 = Instant::now();
        let kill = decode_event(&container_event("kill", "k1", None), &mut restarts, &none, t0);
        assert!(kill.alerts.is_empty());
        let die = decode_event(&container_event("die", "k1", Some("137")), &mut restarts, &none, t0 + Duration::from_secs(1));
        assert!(die.alerts.is_empty(), "kill before die is a requested stop");

        let late = decode_event(&container_event("die", "k1", Some("137")), &mut restarts, &none, t0 + Duration::from_secs(25));
        assert_eq!(late.alerts, [AlertKind::UnexpectedExit { code: 137 }], "kill is only trusted for 20 s");
    }

    #[test]
    fn die_without_kill_with_code_137_is_alerted() {
        let mut restarts = RestartTracker::default();
        let d = decode_event(&container_event("die", "u1", Some("137")), &mut restarts, &HashMap::new(), Instant::now());
        assert_eq!(d.alerts, [AlertKind::UnexpectedExit { code: 137 }]);
    }

    #[test]
    fn die_with_code_zero_is_not_alerted() {
        let mut restarts = RestartTracker::default();
        let d = decode_event(&container_event("die", "z1", Some("0")), &mut restarts, &HashMap::new(), Instant::now());
        assert!(d.alerts.is_empty());
    }

    #[test]
    fn die_after_requested_stop_is_not_alerted() {
        let mut restarts = RestartTracker::default();
        let t0 = Instant::now();
        let mut requested = HashMap::new();
        note_requested_stop(&mut requested, "r1", t0);
        let d = decode_event(&container_event("die", "r1", Some("137")), &mut restarts, &requested, t0 + Duration::from_secs(5));
        assert!(d.alerts.is_empty(), "TMOP asked for the stop");
        let d = decode_event(&container_event("die", "r1", Some("137")), &mut restarts, &requested, t0 + Duration::from_secs(61));
        assert_eq!(d.alerts, [AlertKind::UnexpectedExit { code: 137 }], "request window is 60 s");
    }

    #[test]
    fn stats_sample_cpu_memory_and_rates() {
        let cpu = |total, system| api::ContainerCpuStats {
            cpu_usage: Some(api::ContainerCpuUsage { total_usage: Some(total), ..Default::default() }),
            system_cpu_usage: Some(system),
            online_cpus: Some(4),
            ..Default::default()
        };
        let stats = |rx: u64, read: u64| api::ContainerStatsResponse {
            cpu_stats: Some(cpu(1500, 12_000)),
            precpu_stats: Some(cpu(1000, 10_000)),
            memory_stats: Some(api::ContainerMemoryStats {
                usage: Some(500),
                limit: Some(1000),
                stats: Some(HashMap::from([("inactive_file".to_string(), 100u64)])),
                ..Default::default()
            }),
            networks: Some(HashMap::from([(
                "eth0".to_string(),
                api::ContainerNetworkStats { rx_bytes: Some(rx), tx_bytes: Some(rx / 2), ..Default::default() },
            )])),
            blkio_stats: Some(api::ContainerBlkioStats {
                io_service_bytes_recursive: Some(vec![
                    api::ContainerBlkioStatEntry { op: Some("Read".into()), value: Some(read), ..Default::default() },
                    api::ContainerBlkioStatEntry { op: Some("Write".into()), value: Some(10), ..Default::default() },
                ]),
                ..Default::default()
            }),
            pids_stats: Some(api::ContainerPidsStats { current: Some(7), limit: None }),
            ..Default::default()
        };
        let t0 = Instant::now();
        let (first, prev) = sample_from_stats(&stats(3000, 4000), None, t0);
        assert!((first.cpu_pct.unwrap() - 100.0).abs() < 1e-3, "500 / 2000 * 4 * 100");
        assert_eq!(first.mem_used, Some(400), "usage minus inactive file");
        assert!((first.mem_pct.unwrap() - 40.0).abs() < 1e-4);
        assert_eq!(first.net_rx_bps, None, "no rate without a previous sample (never 0)");
        assert_eq!(first.blk_write_bps, None);
        assert_eq!(first.pids, Some(7));
        assert_eq!(first.read, None, "no read stamp in this message");

        // Without engine stamps: over the time between arrivals.
        let (second, _) = sample_from_stats(&stats(5000, 8000), Some(&prev), t0 + Duration::from_secs(2));
        assert!((second.net_rx_bps.unwrap() - 1000.0).abs() < 1e-6, "(5000 - 3000) / 2 s");
        assert!((second.net_tx_bps.unwrap() - 500.0).abs() < 1e-6);
        assert!((second.blk_read_bps.unwrap() - 2000.0).abs() < 1e-6, "(8000 - 4000) / 2 s");
        assert_eq!(second.blk_write_bps, Some(0.0), "read both times, nothing moved: 0");
    }

    /// A stats message as the engine streams it: stamps, counters, CPU readings.
    fn message(read: &str, preread: &str, cpu: (u64, u64), precpu: Option<(u64, u64)>, rx: u64) -> api::ContainerStatsResponse {
        let c = |(total, system): (u64, u64)| api::ContainerCpuStats {
            cpu_usage: Some(api::ContainerCpuUsage { total_usage: Some(total), ..Default::default() }),
            system_cpu_usage: Some(system),
            online_cpus: Some(2),
            ..Default::default()
        };
        api::ContainerStatsResponse {
            read: Some(read.into()),
            preread: Some(preread.into()),
            cpu_stats: Some(c(cpu)),
            // The first message of a stream: zeros, as the engine sends them.
            precpu_stats: Some(precpu.map(c).unwrap_or_default()),
            memory_stats: Some(api::ContainerMemoryStats { usage: Some(1000), limit: Some(4000), ..Default::default() }),
            networks: Some(HashMap::from([("eth0".to_string(), api::ContainerNetworkStats { rx_bytes: Some(rx), tx_bytes: Some(0), ..Default::default() })])),
            ..Default::default()
        }
    }

    /// Rule 63: the rates run over the engine's own interval (its `read` stamps), not over when
    /// the messages came: two messages taken 1 s apart that arrive 3 s apart (a busy machine) give
    /// the counters' change per engine second. The first message has no CPU share and no rates.
    #[test]
    fn rates_use_the_engines_read_stamps() {
        let t0 = Instant::now();
        let mut reader = StatsReader::default();
        let zero = "0001-01-01T00:00:00Z";
        let (first, a) = reader.read(&message("2026-12-14T10:00:00.000000000Z", zero, (500, 10_000), None, 1000), t0, 50.0).expect("a sample");
        assert_eq!((first.cpu_pct, first.net_rx_bps), (None, None), "the first message: no reading, never 0");
        assert_eq!((first.mem_used, first.mem_pct), (Some(1000), Some(25.0)), "what one message holds is there");
        assert_eq!((a.fresh, a.preread), (true, None));
        let (second, b) = reader
            .read(&message("2026-12-14T10:00:01.000000000Z", "2026-12-14T10:00:00.000000000Z", (1500, 14_000), Some((500, 10_000)), 3000), t0 + Duration::from_secs(3), 53.0)
            .expect("a sample");
        assert_eq!(second.net_rx_bps, Some(2000.0), "(3000 - 1000) B over the engine's 1 s, not the 3 s between arrivals");
        assert_eq!(second.cpu_pct, Some(50.0), "1000 / 4000 * 2 CPUs * 100");
        assert!(!b.fresh);
        assert_eq!(b.preread, parse_engine_time("2026-12-14T10:00:00Z"));
        // The engine's message for a stopped container carries no stats: no sample.
        let empty = api::ContainerStatsResponse { read: Some(zero.into()), preread: Some(zero.into()), ..Default::default() };
        assert_eq!(reader.read(&empty, t0 + Duration::from_secs(4), 54.0), None);
    }

    /// A message without a figure gives no reading for it, never 0 (rule 63).
    #[test]
    fn a_missing_figure_is_no_reading() {
        let t0 = Instant::now();
        let bare = api::ContainerStatsResponse { read: Some("2026-12-14T10:00:00Z".into()), ..Default::default() };
        let (s, prev) = sample_from_stats(&bare, None, t0);
        assert_eq!(s, StatsSample { read: parse_engine_time("2026-12-14T10:00:00Z"), ..Default::default() });
        let (s, _) = sample_from_stats(&bare, Some(&prev), t0 + Duration::from_secs(1));
        assert_eq!((s.cpu_pct, s.mem_used, s.mem_limit, s.mem_pct, s.net_rx_bps, s.blk_read_bps, s.pids), (None, None, None, None, None, None, None));
        // A limit of 0 is no limit: no share of it.
        let mut m = message("2026-12-14T10:00:00Z", "2026-12-14T09:59:59Z", (1, 1), Some((1, 0)), 0);
        m.memory_stats = Some(api::ContainerMemoryStats { usage: Some(10), limit: Some(0), ..Default::default() });
        let (s, _) = sample_from_stats(&m, None, t0);
        assert_eq!((s.mem_used, s.mem_limit, s.mem_pct), (Some(10), None, None));
        // An interface without a counter: no network reading.
        m.networks = Some(HashMap::from([("eth0".to_string(), api::ContainerNetworkStats { rx_bytes: None, tx_bytes: Some(5), ..Default::default() })]));
        let (s, p) = sample_from_stats(&m, None, t0);
        assert_eq!((p.net_rx, p.net_tx), (None, Some(5)));
        assert_eq!(s.net_tx_bps, None, "first message");
    }

    fn windows_stream() -> Vec<api::ContainerStatsResponse> {
        serde_json::from_str(include_str!("fixtures/stats_windows.json")).expect("the fixture is a stats stream")
    }

    /// Rule 66: a Windows container's stream (the message shape of a Windows engine, see
    /// `fixtures/stats_windows.json`), read as `docker stats` reads it: CPU in 100 ns against the
    /// time between `preread` and `read` and `num_procs`, memory as the private working set with no
    /// limit, block I/O as the storage's bytes, the network as before. Its first message has no
    /// CPU share and no rates (never 0).
    #[test]
    fn a_windows_container_reads_as_docker_stats_reads_it() {
        let t0 = Instant::now();
        let mut reader = StatsReader::on_engine("windows");
        let msgs = windows_stream();
        let read = |reader: &mut StatsReader, i: usize| reader.read(&msgs[i], t0 + Duration::from_secs(i as u64), 0.0).expect("a sample").0;
        let first = read(&mut reader, 0);
        assert_eq!((first.cpu_pct, first.net_rx_bps, first.blk_read_bps, first.blk_write_bps), (None, None, None, None), "the first message: no share, no rates");
        assert_eq!((first.mem_used, first.mem_limit, first.mem_pct, first.pids), (Some(104_857_600), None, None, None), "a private working set, no limit");
        let second = read(&mut reader, 1);
        // 12,000,000 x 100 ns of CPU in 1.0020337 s of 4 processors (the CLI's formula, by hand).
        let want = 12_000_000.0 / (10_020_337.0 * 4.0) * 100.0;
        assert!((second.cpu_pct.expect("a share") as f64 - want).abs() < 1e-4, "{:?} vs {want}", second.cpu_pct);
        assert_eq!(second.mem_used, Some(125_829_120));
        let dt = 1.0020337;
        assert!((second.net_rx_bps.unwrap() - 20_000.0 / dt).abs() < 0.2, "network as for a Linux container");
        assert!((second.blk_read_bps.unwrap() - 2_000_000.0 / dt).abs() < 20.0, "the storage's read bytes");
        assert!((second.blk_write_bps.unwrap() - 500_000.0 / dt).abs() < 5.0);
        let third = read(&mut reader, 2);
        assert_eq!((third.cpu_pct, third.net_rx_bps, third.blk_read_bps), (Some(0.0), Some(0.0), Some(0.0)), "read both times, nothing moved: 0");
        // The same stream from an engine that sends no `os_type` (before Docker 29): the engine's
        // OS decides, as in the CLI. An engine of Linux reads the same bytes as a Linux container.
        let bare: Vec<_> = msgs.iter().cloned().map(|m| api::ContainerStatsResponse { os_type: None, ..m }).collect();
        let mut by_engine = StatsReader::on_engine("windows");
        by_engine.read(&bare[0], t0, 0.0);
        let (s, _) = by_engine.read(&bare[1], t0, 0.0).unwrap();
        assert_eq!(s, second);
        let mut linux = StatsReader::on_engine("linux");
        linux.read(&bare[0], t0, 0.0);
        let (s, _) = linux.read(&bare[1], t0, 0.0).unwrap();
        assert_eq!((s.cpu_pct, s.mem_used, s.blk_read_bps), (None, None, None), "read as Linux, the Windows fields say nothing");
        assert_eq!(Platform::of(Some("windows"), "linux"), Platform::Windows, "the message's own OS wins");
        assert_eq!(Platform::of(Some("linux"), "windows"), Platform::Linux);
        assert_eq!(Platform::of(Some(""), "Windows"), Platform::Windows);
        assert_eq!(Platform::of(None, ""), Platform::Linux);
    }

    /// Rule 66, the cases that give no CPU share: no processor count, no `preread`, no counter
    /// before, a counter that went back, no time between the stamps.
    #[test]
    fn a_windows_cpu_share_needs_everything_it_is_worked_out_from() {
        let m = &windows_stream()[1];
        assert!(windows_cpu_percent(m).is_some());
        let none = |f: &dyn Fn(&mut api::ContainerStatsResponse)| {
            let mut m = m.clone();
            f(&mut m);
            windows_cpu_percent(&m)
        };
        assert_eq!(none(&|m| m.num_procs = None), None);
        assert_eq!(none(&|m| m.num_procs = Some(0)), None, "the CLI divides by nothing there and prints 0");
        assert_eq!(none(&|m| m.preread = None), None);
        assert_eq!(none(&|m| m.preread = Some("0001-01-01T00:00:00Z".into())), None, "the first message of a stream");
        assert_eq!(none(&|m| m.read = m.preread.clone()), None, "no time between");
        assert_eq!(none(&|m| m.precpu_stats = None), None);
        assert_eq!(none(&|m| m.cpu_stats.as_mut().unwrap().cpu_usage.as_mut().unwrap().total_usage = Some(1)), None, "a counter that went back");
    }

    /// Rule 66: a Linux container's figures do not change with the Windows reading in the code
    /// (the existing Linux tests above stay as they were); the Windows memory fields on a Linux
    /// message are not looked at, and a message that is empty for Linux is empty for Windows.
    #[test]
    fn a_linux_message_ignores_the_windows_fields() {
        let t0 = Instant::now();
        let mut m = message("2026-12-14T10:00:00Z", "2026-12-14T09:59:59Z", (1500, 14_000), Some((500, 10_000)), 3000);
        m.num_procs = Some(8);
        m.memory_stats.as_mut().unwrap().privateworkingset = Some(7);
        m.storage_stats = Some(api::ContainerStorageStats { read_size_bytes: Some(9), write_size_bytes: Some(9), ..Default::default() });
        let (s, _) = sample_from_stats(&m, None, t0);
        assert_eq!((s.mem_used, s.mem_limit, s.blk_read_bps, s.cpu_pct), (Some(1000), Some(4000), None, Some(50.0)));
        let stopped = api::ContainerStatsResponse {
            read: Some("0001-01-01T00:00:00Z".into()),
            os_type: Some("windows".into()),
            memory_stats: Some(api::ContainerMemoryStats::default()),
            ..Default::default()
        };
        assert_eq!(StatsReader::on_engine("windows").read(&stopped, t0, 0.0), None, "a stopped container's message is not a sample");
    }

    /// Pushes samples of a steady stream: one every `dt` s on both clocks, `n` of them from `t0`.
    fn steady(n: usize, dt: f64, t0: f64) -> ContainerStats {
        let mut c = ContainerStats { tracked: true, ..Default::default() };
        let base = Instant::now();
        for k in 0..n {
            let t = t0 + dt * k as f64;
            let s = StatsSample { cpu_pct: Some(40.0), mem_used: Some(1000), net_rx_bps: Some(5.0), read: Some(1_800_000_000.0 + t), ..Default::default() };
            c.push(s, Arrival { preread: (k > 0).then_some(1_800_000_000.0 + t - dt), fresh: k == 0, local: t }, base);
        }
        c
    }

    /// Rule 70: the newest sample stays the current value only while the stream is on time, by the
    /// lateness limit the gap rule uses (1.5 typical intervals + 0.25 s; 5 s before an interval is
    /// known); then every figure of it is no reading, and the next message brings it back.
    #[test]
    fn a_stalled_stream_ages_out_of_the_current_value() {
        // One message so far: no interval known, so the 5 s default: 1.5 x 5 + 0.25 s.
        let first = steady(1, 1.0, 100.0);
        assert!(!first.stalled(107.75) && first.stalled(107.76));
        // A steady 1 s stream: 1.75 s.
        let mut c = steady(6, 1.0, 100.0);
        assert_eq!(lateness_limit(Some(1.0)), 1.75);
        assert_eq!(c.current(105.0).cpu_pct, Some(40.0), "the newest sample, as it came");
        assert_eq!(c.current(106.75).cpu_pct, Some(40.0), "exactly on the limit: not late");
        let gone = c.current(106.76);
        assert_eq!(gone, StatsSample::default(), "stalled: no figure of it is current");
        assert_eq!((gone.cpu().value(), gone.mem_used().value(), gone.net_rx().value()), (None, None, None));
        assert!(c.stalled(500.0), "and it stays so");
        // The history is what it was: the graphs still hold the samples.
        assert_eq!(c.cpu.values.iter().filter(|v| !v.is_nan()).count(), 6);
        // The next message brings it back, after a gap on the axis.
        let later = StatsSample { cpu_pct: Some(10.0), read: Some(1_800_000_000.0 + 120.0), ..Default::default() };
        c.push(later, Arrival { preread: Some(1_800_000_000.0 + 119.0), fresh: false, local: 120.0 }, Instant::now());
        assert_eq!(c.current(120.5).cpu_pct, Some(10.0));
        assert!(c.times.back().unwrap().gap, "late by the same rule");
        // A slow engine (Podman: every 5 s) is on time at 7 s and stalled after 7.75 s.
        let slow = steady(6, 5.0, 100.0);
        assert!(!slow.stalled(125.0 + 7.75) && slow.stalled(125.0 + 7.8));
        // Nothing yet, nothing to age.
        assert!(!ContainerStats::default().stalled(1e9) && ContainerStats::default().current(1e9) == StatsSample::default());
    }

    /// Rule 70: totals are summed over the current samples: a container whose stream stalled
    /// leaves the sum (and is no reading when it is the only one), and returns with its next message.
    #[test]
    fn a_stalled_container_leaves_the_totals() {
        let mut s = Shared::default();
        let id = |n: &str| n.to_string();
        s.containers = vec![
            Container { id: id("a"), state: ContainerState::Running, ..Default::default() },
            Container { id: id("b"), state: ContainerState::Running, ..Default::default() },
        ];
        s.stats.insert(id("a"), steady(6, 1.0, 100.0));
        let mut b = steady(6, 1.0, 100.0);
        s.stats.insert(id("b"), b.clone());
        let both = totals_at(&s, 106.0);
        assert_eq!((both.cpu_pct, both.mem_used, both.running), (Some(80.0), Some(2000), 2));
        // b's stream goes on for 4 more seconds with a smaller sample, a's stopped at 105.
        for k in 6..10 {
            let t = 100.0 + k as f64;
            b.push(StatsSample { cpu_pct: Some(10.0), mem_used: Some(500), read: Some(1_800_000_000.0 + t), ..Default::default() }, Arrival { preread: Some(1_800_000_000.0 + t - 1.0), fresh: false, local: t }, Instant::now());
        }
        s.stats.insert(id("b"), b);
        let after = totals_at(&s, 109.5);
        assert_eq!((after.cpu_pct, after.mem_used, after.net_rx_bps), (Some(10.0), Some(500), None), "a is late (105 + 1.75 < 109.5), b is on time");
        // Both stalled: containers are running, nothing current: no reading (not 0).
        let none = totals_at(&s, 200.0);
        assert_eq!((none.cpu_pct, none.mem_used, none.running), (None, None, 2));
        // Not tracked (stopped) containers are not summed whatever their age.
        s.stats.get_mut("b").unwrap().tracked = false;
        assert_eq!(totals_at(&s, 105.5).mem_used, Some(1000), "only a, which is on time at 105.5");
    }

    /// Rule 64 at the named cases: steady messages are one run; a missed message, a late one, a
    /// new stream (stop/start, pause, reconnect) and the engine's clock going back are gaps, and the
    /// axis never goes back.
    #[test]
    fn stats_stamps_break_where_samples_are_missing() {
        let eng = |t: f64, pre: Option<f64>, fresh: bool| (Some(t), Arrival { preread: pre, fresh, local: 0.0 });
        let run = |msgs: &[(Option<f64>, Arrival)]| {
            let mut st: Option<StampState> = None;
            msgs.iter()
                .map(|(r, a)| {
                    let (s, next) = stats_stamp(st.as_ref(), *r, *a);
                    st = Some(next);
                    s
                })
                .collect::<Vec<_>>()
        };
        let steady = run(&[eng(100.0, None, true), eng(101.0, Some(100.0), false), eng(102.02, Some(101.0), false)]);
        assert_eq!(steady.iter().map(|s| s.gap).collect::<Vec<_>>(), [false, false, false]);
        assert_eq!(steady.iter().map(|s| s.t).collect::<Vec<_>>(), [100.0, 101.0, 102.02]);
        let missed = run(&[eng(100.0, None, true), eng(102.0, Some(101.0), false)]);
        assert!(missed[1].gap, "the message of 101 s never came");
        let late = run(&[eng(100.0, None, true), eng(101.0, Some(100.0), false), eng(102.0, Some(101.0), false), eng(103.9, Some(102.0), false)]);
        assert_eq!(late.iter().map(|s| s.gap).collect::<Vec<_>>(), [false, false, false, true], "1.9 s after the one before, in a stream of 1 s");
        let restarted = run(&[eng(100.0, None, true), eng(101.0, None, true)]);
        assert!(restarted[1].gap, "a new stream");
        let back = run(&[eng(100.0, None, true), eng(50.0, Some(100.0), false), eng(51.0, Some(50.0), false)]);
        assert_eq!(back.iter().map(|s| (s.t, s.gap)).collect::<Vec<_>>(), [(100.0, false), (101.0, true), (102.0, false)], "one step on, after a gap");
        let switched = run(&[eng(100.0, None, true), (None, Arrival { preread: None, fresh: false, local: 7.0 }), (None, Arrival { preread: None, fresh: false, local: 8.0 })]);
        assert_eq!(switched.iter().map(|s| (s.t, s.gap)).collect::<Vec<_>>(), [(100.0, false), (101.0, true), (102.0, false)], "the local clock, without engine stamps");
    }

    /// Rule 64 for engines that do not stream like a local Docker: Podman sends a message every
    /// 5 s, Docker under load every 1 s plus the time it takes to collect all containers, and
    /// some engines send a `preread` that does not chain (none, the zero time, another clock).
    /// None of them is a gap at every sample (a graph of dots); a real hole still is.
    #[test]
    fn slow_or_unchained_streams_are_one_line() {
        let run = |msgs: &[(f64, Option<f64>)]| {
            let mut st: Option<StampState> = None;
            msgs.iter()
                .enumerate()
                .map(|(k, (r, pre))| {
                    let (s, next) = stats_stamp(st.as_ref(), Some(*r), Arrival { preread: *pre, fresh: k == 0, local: 0.0 });
                    st = Some(next);
                    s.gap
                })
                .collect::<Vec<_>>()
        };
        // Podman: every 5 s, `preread` the `read` before; a 30 s hole.
        let mut podman: Vec<(f64, Option<f64>)> = (0..8).map(|k| (5.0 * k as f64, (k > 0).then(|| 5.0 * (k - 1) as f64))).collect();
        podman.push((65.0, Some(35.0)));
        podman.push((70.0, Some(65.0)));
        assert_eq!(run(&podman), [false, false, false, false, false, false, false, false, true, false]);
        // Docker with 80 containers: 1.9 s between two messages of one container, with jitter.
        let busy: Vec<(f64, Option<f64>)> = (0..30).map(|k| (1.9 * k as f64 + 0.2 * ((k * 7) % 3) as f64, None)).collect();
        assert_eq!(run(&busy).iter().filter(|g| **g).count(), 0, "a busy engine's steady stream");
        // An engine whose `preread` is always the zero time (parsed as none), or never the `read`
        // before (another clock, rounding): no gap from it.
        let unchained: Vec<(f64, Option<f64>)> = (0..10).map(|k| (k as f64, Some(k as f64 - 1.0 - 0.37))).collect();
        assert_eq!(run(&unchained).iter().filter(|g| **g).count(), 0);
        let equal: Vec<(f64, Option<f64>)> = (0..10).map(|k| (k as f64, Some(k as f64))).collect();
        assert_eq!(run(&equal).iter().filter(|g| **g).count(), 0, "preread = read");
        // The speed of a stream changes (1 s to 5 s): a few gaps while it changes, then one line.
        let change: Vec<(f64, Option<f64>)> = (0..10).map(|k| (k as f64, None)).chain((1..12).map(|k| (9.0 + 5.0 * k as f64, None))).collect();
        let gaps = run(&change);
        assert!(gaps[..13].iter().filter(|g| **g).count() <= 3 && !gaps[13..].iter().any(|g| *g), "{gaps:?}");
    }

    /// Rules 63, 64 and the graph rules together: a container's CPU graph, fed message by message,
    /// is one line while the samples come each second, breaks at a 10 s hole and at a stop and
    /// start, has no point for the first sample of each stream (no reading), and the pointer over
    /// the hole reads a real sample next to it.
    #[test]
    fn a_containers_graph_breaks_where_samples_are_missing() {
        use crate::ui::graph_map::{self, Placement, TimeAxis, Trace, YScale};
        use eframe::egui::{pos2, vec2, Rect};
        let t0 = Instant::now();
        let mut hist = ContainerStats::default();
        let mut reader = StatsReader::default();
        let stamp = |s: f64| fmt_time(1_800_000_000.0 + s);
        let mut feed = |reader: &mut StatsReader, read: f64, pre: Option<f64>, cpu: u64| {
            let msg = message(&stamp(read), &pre.map_or("0001-01-01T00:00:00Z".to_string(), stamp), (cpu, read as u64 * 1000 + 1000), pre.map(|p| (cpu.saturating_sub(100), p as u64 * 1000 + 1000)), 0);
            let (s, a) = reader.read(&msg, t0, 0.0).expect("a sample");
            hist.push(s, a, t0);
        };
        // A stream: 0..4 s; then 10 s without a message (missed), 15..17 s.
        for k in 0..5 {
            feed(&mut reader, k as f64, (k > 0).then_some(k as f64 - 1.0), 1000 + 100 * k);
        }
        for k in 15..18 {
            feed(&mut reader, k as f64, Some(k as f64 - 1.0), 1000 + 100 * k);
        }
        // Stopped at 17 s, started again: a new stream from 30 s.
        let mut reader = StatsReader::default();
        for k in 30..33 {
            feed(&mut reader, k as f64, (k > 30).then_some(k as f64 - 1.0), 5000 + 100 * k);
        }
        assert_eq!(hist.times.iter().map(|s| s.gap).collect::<Vec<_>>(), [false, false, false, false, false, true, false, false, true, false, false]);
        let first_of_streams: Vec<bool> = hist.cpu.values.iter().map(|v| v.is_nan()).collect();
        assert_eq!(first_of_streams, [true, false, false, false, false, false, false, false, true, false, false], "no CPU share in a stream's first message");
        // 1 px per second, 40 px wide: the newest at 40, each sample at its second.
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 100.0));
        let at = Placement { clock: hist.clock(), axis: TimeAxis::new(40.0, 40.0, 1.0, 1), offset: 0.0 };
        let mut t = Trace::default();
        graph_map::trace(&mut t, &hist.cpu.values, &at, rect, YScale::new((0.0, 100.0)), false);
        let xs: Vec<Vec<f32>> = t.iter().map(|(p, _)| p.iter().map(|q| q.x).collect()).collect();
        assert_eq!(xs, [vec![39.0, 40.0], vec![23.0, 24.0, 25.0], vec![9.0, 10.0, 11.0, 12.0]], "three runs, placed by the engine's time");
        // The pointer in the hole between 12 and 23 reads the nearer real sample.
        let h = graph_map::hover(&at, hist.cpu.values.len(), 14.0).expect("a sample");
        assert_eq!((h.x, graph_map::value_at(&hist.cpu.values, h.age).is_some()), (12.0, true));
        let h = graph_map::hover(&at, hist.cpu.values.len(), 21.0).expect("a sample");
        assert_eq!(h.x, 23.0);
    }

    proptest::proptest! {
        #![proptest_config(crate::metrics::props::config(256))]

        /// Rule 64 for any stream: the axis rises strictly; a sample is after a gap exactly when it
        /// is the first of a new stream, the engine took a message between it and the one before
        /// (its `preread` strictly between their `read`s), it came more than 1.5 typical intervals
        /// + 0.25 s after the one before (the median of the last five forward intervals, at least
        /// 1 s; 5 s before the first), or the engine's clock went back (worked out here from the
        /// stamps, the oracle); a `preread` that is missing or does not chain is never a gap by
        /// itself; and a gap never moves a sample by more than one step.
        #[test]
        fn stats_stamps_follow_the_engines_clock(
            steps in proptest::collection::vec((-3.0..4.0f64, proptest::bool::weighted(0.1), 0u8..8), 1..60),
            scale in proptest::sample::select(vec![1.0f64, 1.9, 5.0]),
        ) {
            let mut st: Option<StampState> = None;
            let mut read = 1_800_000_000.0;
            let mut last: Option<(f64, f64)> = None; // (engine read, axis t)
            let mut forward: Vec<f64> = Vec::new();
            for (dt, fresh, how) in steps {
                let dt = dt * scale;
                let prev_read = read;
                read += dt;
                let pre = match how {
                    // A skipped message: the engine took one in between that never came.
                    0 => Some(prev_read + dt / 2.0),
                    // No `preread`, or one that does not chain.
                    1 => None,
                    2 => Some(prev_read - 0.37),
                    _ => Some(prev_read),
                };
                let (s, next) = stats_stamp(st.as_ref(), Some(read), Arrival { preread: pre, fresh, local: 0.0 });
                if let Some((r0, t0)) = last {
                    proptest::prop_assert!(s.t > t0, "the axis goes on: {} after {}", s.t, t0);
                    let d = read - r0;
                    let typical = {
                        let mut v: Vec<f64> = forward.iter().rev().take(5).copied().collect();
                        v.sort_by(f64::total_cmp);
                        v.get(v.len() / 2).map_or(5.0, |m| m.max(1.0))
                    };
                    let between = pre.is_some_and(|p| p > r0 + 1e-3 && p < read - 1e-3);
                    let want_gap = fresh || d <= 0.0 || between || d > 1.5 * typical + GAP_SLACK;
                    proptest::prop_assert_eq!(s.gap, want_gap, "step {} pre {:?} fresh {} typical {}", d, pre.map(|p| p - r0), fresh, typical);
                    if d > 0.0 {
                        proptest::prop_assert!((s.t - t0 - d).abs() < 1e-6, "x follows the engine's time");
                        forward.push(d);
                    } else {
                        proptest::prop_assert_eq!(s.t - t0, STATS_STEP as f64, "back: one step on");
                    }
                }
                last = Some((read, s.t));
                st = Some(next);
            }
        }

        /// Rule 63 for any pair of messages: rates are finite and never negative, a rate is there
        /// exactly when both messages carry the counter and the engine's time moved forward, and it
        /// is the change over the engine's interval.
        #[test]
        fn rates_are_counter_changes_over_the_engine_interval(
            a in proptest::option::of(0u64..1 << 40), b in proptest::option::of(0u64..1 << 40),
            dt in -2.0..5.0f64, arrival_secs in 0u64..10,
        ) {
            let t0 = Instant::now();
            let base = 1_800_000_000.0;
            let msg = |rx: Option<u64>, read: f64| api::ContainerStatsResponse {
                read: Some(fmt_time(read)),
                networks: rx.map(|rx| HashMap::from([("eth0".to_string(), api::ContainerNetworkStats { rx_bytes: Some(rx), ..Default::default() })])),
                ..Default::default()
            };
            let (_, prev) = sample_from_stats(&msg(a, base), None, t0);
            let (s, _) = sample_from_stats(&msg(b, base + dt), Some(&prev), t0 + Duration::from_secs(arrival_secs));
            let engine_dt = parse_engine_time(&fmt_time(base + dt)).unwrap() - parse_engine_time(&fmt_time(base)).unwrap();
            match (a, b) {
                (Some(a), Some(b)) if engine_dt > 0.0 && b >= a => {
                    let r = s.net_rx_bps.expect("a rate");
                    proptest::prop_assert!(r.is_finite() && r >= 0.0);
                    proptest::prop_assert!((r - (b - a) as f64 / engine_dt).abs() <= 1e-6 * r.max(1.0));
                }
                _ => proptest::prop_assert_eq!(s.net_rx_bps, None),
            }
        }
    }

    /// RFC 3339 with nanoseconds, as the engine writes its stamps.
    fn fmt_time(secs: f64) -> String {
        let whole = secs.floor() as i64;
        let nanos = ((secs - whole as f64) * 1e9).round().min(999_999_999.0) as i64;
        let (days, rem) = (whole.div_euclid(86_400), whole.rem_euclid(86_400));
        // Civil date from days since 1970 (inverse of the parser's formula).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{nanos:09}Z", rem / 3600, rem % 3600 / 60, rem % 60)
    }

    #[test]
    fn engine_stamps_round_trip() {
        for t in [1_797_242_400.0, 1_800_000_000.5, 1_830_000_000.123_456] {
            assert!((parse_engine_time(&fmt_time(t)).unwrap() - t).abs() < 1e-6, "{}", fmt_time(t));
        }
    }

    #[test]
    fn stacks_follow_container_labels() {
        let c = map_container(
            &api::ContainerSummary {
                id: Some("x".into()),
                labels: labels(&[(LABEL_PROJECT, "web"), (LABEL_SERVICE, "nginx")]),
                state: Some(api::ContainerSummaryStateEnum::RUNNING),
                ..Default::default()
            },
            None,
        );
        let stacks = stacks_from(&[c]);
        assert_eq!(stacks.len(), 1);
        assert_eq!(stacks[0].services, ["nginx"]);
    }

    #[test]
    fn server_error_text_is_the_daemon_message() {
        let e = BollardError::DockerResponseServerError { status_code: 409, message: " conflict: in use\n".into() };
        assert_eq!(err_text(&e), "conflict: in use");
    }

    #[test]
    fn context_resolution() {
        let ctx = |name: &str, current: bool| Context {
            name: name.into(),
            description: String::new(),
            endpoint: super::super::context::Endpoint::Unix("/x".into()),
            current,
        };
        let list = vec![ctx("default", false), ctx("work", true)];
        assert_eq!(resolve_context(&list, "").unwrap().name, "work");
        assert_eq!(resolve_context(&list, "default").unwrap().name, "default");
        assert!(resolve_context(&list, "missing").is_err());
        assert_eq!(resolve_context(&[ctx("default", false)], "").unwrap().name, "default");
        assert!(resolve_context(&[], "").is_err());
    }
}
