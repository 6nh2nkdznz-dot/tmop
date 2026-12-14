//! Flight recorder and CSV recording.
//!
//! The flight recorder always keeps the most recent samples (and process start/exit
//! events) in memory, so the moments before a problem can be saved after the fact.
//! Recording writes every sample to a CSV file in `recordings` under
//! [`crate::platform::data_dir`]
//! (or a folder the user picks) until stopped or until an optional time limit.

use crate::docker::model::Totals;
use crate::metrics::reading::{parse_cell, Reading};
use crate::metrics::Snapshot;
use crate::process::ProcessRow;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const CSV_HEADER: &str = "time,cpu_pct,kernel_pct,clock_mhz,memory_pct,memory_used_bytes,disk_active_pct,disk_read_bps,disk_write_bps,net_rx_bps,net_tx_bps,gpu_pct,temperature_c,processes,top_processes,docker_running,docker_cpu_pct,docker_memory_bytes,hard_faults_per_s,cpu_package_w";

/// One recorded sample.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// Local time `YYYY-MM-DD HH:MM:SS`.
    pub time: String,
    /// CPU busy and kernel share (%); `None`, an empty cell, for a sample without a share (#243).
    pub cpu: Option<f32>,
    pub kernel: Option<f32>,
    /// The current clock (MHz); `None`, an empty cell, without a live one (#243, rule 38). Never
    /// the base clock. In files written before, 0 (which no running CPU reads) loads as none.
    pub clock_mhz: Option<u32>,
    /// `None` for no reading (a failed memory read, #243 rule 51): an empty cell.
    pub mem_pct: Option<f32>,
    pub mem_used: Option<u64>,
    /// Disk active time (%) and rates, network rates (B/s); `None`, an empty cell, for a sample
    /// without a reading (#243, rule 39).
    pub disk_pct: Option<f32>,
    pub disk_read: Option<f64>,
    pub disk_write: Option<f64>,
    pub net_rx: Option<f64>,
    pub net_tx: Option<f64>,
    /// GPU utilisation (%); `None`, an empty cell, for a sample without a reading (#243, rule 42).
    /// In files written before, 0 stays 0: there it was also written for "no reading", which
    /// cannot be told from an idle GPU.
    pub gpu: Option<f32>,
    pub temp_c: Option<f32>,
    pub processes: Option<usize>,
    /// Top three processes by CPU, `name 12.3%|name 4.0%|...`.
    pub top: String,
    /// Running Docker containers; 0 when the engine is not connected.
    pub docker_running: u32,
    /// Summed CPU of the running containers, in percent (can exceed 100); `None`, an empty cell,
    /// when no container has the figure or no engine is connected (#269, rule 67). In files
    /// written before, a number (0 for "none"), which stays as it was.
    pub docker_cpu: Option<f32>,
    /// Summed memory of the running containers, in bytes; `None` like [`Record::docker_cpu`].
    pub docker_mem: Option<u64>,
    /// Hard faults per second (pages read back from disk; see [`crate::metrics::faults`]); `None`
    /// without a figure. After the Docker columns, so files written before it still load.
    pub hard_faults: Option<f32>,
    /// CPU package power in watts, where the system reports it (#216); an empty field otherwise.
    /// The last column, after the hard faults.
    pub cpu_power_w: Option<f32>,
}

impl Record {
    /// The CPU busy share: measured, as [`crate::metrics::CpuSample::total`].
    pub fn cpu_reading(&self) -> Reading<f32> {
        Reading::measured(self.cpu)
    }

    /// Memory in use: measured, as [`crate::metrics::MemorySample::used`].
    pub fn mem_reading(&self) -> Reading<f32> {
        Reading::measured(self.mem_pct)
    }

    /// The CPU kernel share: measured.
    pub fn kernel_reading(&self) -> Reading<f32> {
        Reading::measured(self.kernel)
    }

    /// The current clock: measured, as [`crate::metrics::CpuSample::clock`].
    pub fn clock_reading(&self) -> Reading<u32> {
        Reading::measured(self.clock_mhz.filter(|m| *m > 0))
    }

    /// Disk active time: measured, as [`crate::metrics::DiskSample::active`].
    pub fn disk_reading(&self) -> Reading<f32> {
        Reading::measured(self.disk_pct)
    }

    /// GPU utilisation: measured, as [`crate::metrics::GpuSample::utilization`].
    pub fn gpu_reading(&self) -> Reading<f32> {
        Reading::measured(self.gpu)
    }

    /// The summed CPU of the running containers: measured, as [`crate::docker::model::Totals::cpu`].
    /// Its graph value is NaN without a reading, so a viewer draws a gap (rule 67).
    pub fn docker_cpu_reading(&self) -> Reading<f32> {
        Reading::measured(self.docker_cpu)
    }

    /// The summed memory of the running containers: measured.
    pub fn docker_mem_reading(&self) -> Reading<u64> {
        Reading::measured(self.docker_mem)
    }

    pub fn from_snapshot(s: &Snapshot, rows: &[ProcessRow]) -> Self {
        // The busiest processes with a CPU reading; one without is never listed (#243, rule 46),
        // so every entry keeps the "name 1.2%" form older versions read.
        let mut top: Vec<(&ProcessRow, f32)> = rows.iter().filter(|r| r.pid != 0).filter_map(|r| Some((r, r.cpu().value()?))).collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top = top.iter().take(3).map(|(r, c)| format!("{} {c:.1}%", r.name.replace([',', '|', '\n'], " "))).collect::<Vec<_>>().join("|");
        Record {
            time: super::display_stamp(),
            cpu: s.cpu.total().value(),
            kernel: s.cpu.kernel().value(),
            clock_mhz: s.cpu.clock().value(),
            mem_pct: s.memory.used().value(),
            mem_used: s.memory.in_use().value(),
            disk_pct: s.disk.active().value(),
            disk_read: s.disk.read().value(),
            disk_write: s.disk.write().value(),
            net_rx: s.network.rx().value(),
            net_tx: s.network.tx().value(),
            gpu: s.gpu.utilization().value(),
            temp_c: s.thermal.max_c(),
            hard_faults: s.memory.hard_faults,
            processes: s.process_count,
            top,
            cpu_power_w: s.cpu.power.as_ref().map(|p| p.watts),
            ..Default::default()
        }
    }

    pub fn to_csv(&self) -> String {
        format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            self.time,
            self.cpu_reading().cell(|v| format!("{v:.2}")),
            self.kernel_reading().cell(|v| format!("{v:.2}")),
            self.clock_reading().cell(|m| m.to_string()),
            Reading::measured(self.mem_pct).cell(|v| format!("{v:.2}")),
            Reading::measured(self.mem_used).cell(|v| v.to_string()),
            self.disk_reading().cell(|v| format!("{v:.2}")),
            rate_cell(self.disk_read),
            rate_cell(self.disk_write),
            rate_cell(self.net_rx),
            rate_cell(self.net_tx),
            self.gpu_reading().cell(|v| format!("{v:.2}")),
            self.temp_c.map(|t| format!("{t:.1}")).unwrap_or_default(),
            Reading::measured(self.processes).cell(|v| v.to_string()),
            self.top,
            self.docker_running,
            self.docker_cpu_reading().cell(|v| format!("{v:.2}")),
            self.docker_mem_reading().cell(|v| v.to_string()),
            self.hard_faults.map(|r| format!("{r:.1}")).unwrap_or_default(),
            self.cpu_power_w.map(|w| format!("{w:.1}")).unwrap_or_default()
        )
    }

    /// Parses a CSV row. Rows written before the Docker columns were added (15 fields) parse
    /// with zero Docker totals, rows from before the hard-fault column (18) without hard faults,
    /// and those from before the CPU power column (19) without power.
    pub fn from_csv(line: &str) -> Option<Self> {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 14 {
            return None;
        }
        Some(Record {
            time: f[0].to_string(),
            // An empty cell is no reading (#243); older files always have a number here.
            cpu: parse_cell(f[1])?,
            kernel: parse_cell(f[2])?,
            // Empty is no reading (#243). These cells never dropped a row and do not now: one
            // that is not a number is no reading as well. A clock of 0 (files written before #243
            // for a system without clocks) is none, as no running CPU reads 0 MHz.
            clock_mhz: parse_cell::<u32>(f[3]).flatten().filter(|m| *m > 0),
            // Empty is no reading (#243, rule 51); a cell that is not a number drops the row, as before.
            mem_pct: parse_cell(f[4])?,
            mem_used: parse_cell(f[5]).flatten(),
            disk_pct: parse_cell(f[6]).flatten(),
            disk_read: parse_cell(f[7]).flatten(),
            disk_write: parse_cell(f[8]).flatten(),
            net_rx: parse_cell(f[9]).flatten(),
            net_tx: parse_cell(f[10]).flatten(),
            // Empty is no reading (#243); never drops the row, as before.
            gpu: parse_cell(f[11]).flatten(),
            temp_c: f[12].parse().ok(),
            processes: parse_cell(f[13]).flatten(),
            top: f.get(14).map(|s| s.to_string()).unwrap_or_default(),
            docker_running: f.get(15).and_then(|s| s.parse().ok()).unwrap_or(0),
            // Empty (no container had it) or not a number is no reading, and never drops the row;
            // a column that is not there (files before the Docker columns) has none either.
            docker_cpu: f.get(16).and_then(|s| parse_cell(s)).flatten(),
            docker_mem: f.get(17).and_then(|s| parse_cell(s)).flatten(),
            hard_faults: f.get(18).and_then(|s| s.trim().parse().ok()),
            cpu_power_w: f.get(19).and_then(|s| s.trim().parse().ok()),
        })
    }
}

/// A rate's cell: whole bytes per second, empty for no reading.
fn rate_cell(v: Option<f64>) -> String {
    Reading::measured(v).cell(|v| format!("{v:.0}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    Started,
    Exited,
    Note,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub time: String,
    pub kind: EventKind,
    pub text: String,
}

struct RecFile {
    path: PathBuf,
    out: std::io::BufWriter<std::fs::File>,
    events: Option<std::io::BufWriter<std::fs::File>>,
    started: Instant,
    rows: u64,
    limit: Option<Duration>,
}

pub struct Recorder {
    /// Flight recorder ring of recent samples.
    pub ring: VecDeque<Record>,
    pub ring_capacity: usize,
    pub events: VecDeque<Event>,
    known: HashMap<u32, (i64, String)>,
    file: Option<RecFile>,
    /// Folder new recordings go to.
    pub dir: PathBuf,
    pub last_error: Option<String>,
    pub last_saved: Option<PathBuf>,
    /// Docker totals for the next sample; `None` when the engine is not connected.
    pub docker: Option<Totals>,
}

impl Default for Recorder {
    fn default() -> Self {
        Self {
            ring: VecDeque::new(),
            ring_capacity: 3600,
            events: VecDeque::new(),
            known: HashMap::new(),
            file: None,
            dir: default_dir(),
            last_error: None,
            last_saved: None,
            docker: None,
        }
    }
}

/// `recordings` in [`crate::platform::data_dir`] (Windows: `%LOCALAPPDATA%\TMOP\recordings`)
pub fn default_dir() -> PathBuf {
    crate::platform::data_dir().join("recordings")
}

impl Recorder {
    /// Feeds one sample (called once per sampler generation).
    pub fn on_sample(&mut self, snap: &Snapshot, rows: &[ProcessRow]) {
        if snap.seq == 0 {
            return;
        }
        let mut rec = Record::from_snapshot(snap, rows);
        if let Some(t) = self.docker {
            rec.docker_running = t.running as u32;
            // A total without a reading (rule 65: no container has the figure) is an empty cell, not 0.
            rec.docker_cpu = t.cpu_pct;
            rec.docker_mem = t.mem_used;
        }
        self.track_processes(&rec.time, rows);
        if let Some(f) = &mut self.file {
            let res = writeln!(f.out, "{}", rec.to_csv()).and_then(|_| {
                f.rows += 1;
                if f.rows % 10 == 0 {
                    f.out.flush()
                } else {
                    Ok(())
                }
            });
            if let Err(e) = res {
                self.last_error = Some(format!("Recording stopped: {e}"));
                self.stop();
            }
        }
        if self.file.as_ref().and_then(|f| f.limit.map(|l| f.started.elapsed() >= l)).unwrap_or(false) {
            self.stop();
        }
        self.ring.push_back(rec);
        while self.ring.len() > self.ring_capacity {
            self.ring.pop_front();
        }
    }

    fn track_processes(&mut self, time: &str, rows: &[ProcessRow]) {
        let first = self.known.is_empty();
        let mut now: HashMap<u32, (i64, String)> = HashMap::with_capacity(rows.len());
        for r in rows.iter().filter(|r| r.pid != 0) {
            now.insert(r.pid, (r.create_time, r.name.clone()));
        }
        if !first {
            let mut new_events = Vec::new();
            for (pid, (ct, name)) in &now {
                if self.known.get(pid).map(|k| k.0 != *ct).unwrap_or(true) {
                    new_events.push(Event { time: time.to_string(), kind: EventKind::Started, text: format!("{name} ({pid})") });
                }
            }
            for (pid, (ct, name)) in &self.known {
                if now.get(pid).map(|n| n.0 != *ct).unwrap_or(true) {
                    new_events.push(Event { time: time.to_string(), kind: EventKind::Exited, text: format!("{name} ({pid})") });
                }
            }
            new_events.sort_by(|a, b| a.text.cmp(&b.text));
            for e in new_events {
                self.push_event(e);
            }
        }
        self.known = now;
    }

    /// Starts the process timeline over: the next sample is the new baseline and lists no
    /// starts or exits. For a gap without samples, whose changes would all carry the time of
    /// the first sample after it; `note` says so in the timeline.
    pub fn resync_processes(&mut self, note: &str) {
        if self.known.is_empty() {
            return;
        }
        self.known.clear();
        let time = self.ring.back().map(|r| r.time.clone()).unwrap_or_default();
        self.push_event(Event { time, kind: EventKind::Note, text: note.to_string() });
    }

    pub fn push_event(&mut self, e: Event) {
        if let Some(f) = self.file.as_mut().and_then(|f| f.events.as_mut()) {
            let tag = match e.kind {
                EventKind::Started => "started",
                EventKind::Exited => "exited",
                EventKind::Note => "note",
            };
            let _ = writeln!(f, "{},{tag},{}", e.time, e.text.replace(',', " "));
        }
        self.events.push_back(e);
        while self.events.len() > 1000 {
            self.events.pop_front();
        }
    }

    pub fn is_recording(&self) -> bool {
        self.file.is_some()
    }

    /// Time since the recording started.
    pub fn elapsed(&self) -> Option<Duration> {
        self.file.as_ref().map(|f| f.started.elapsed())
    }

    pub fn recording_path(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    pub fn recorded_rows(&self) -> u64 {
        self.file.as_ref().map(|f| f.rows).unwrap_or(0)
    }

    pub fn limit(&self) -> Option<Duration> {
        self.file.as_ref().and_then(|f| f.limit)
    }

    /// Starts writing samples to a new CSV in `self.dir`.
    pub fn start(&mut self, limit: Option<Duration>) -> Result<PathBuf, String> {
        if self.file.is_some() {
            return Err("already recording".into());
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let stem = format!("tmop-{}", super::file_stamp());
        let path = self.dir.join(format!("{stem}.csv"));
        let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut out = std::io::BufWriter::new(file);
        writeln!(out, "{CSV_HEADER}").map_err(|e| e.to_string())?;
        let events = std::fs::File::create(self.dir.join(format!("{stem}-events.csv"))).ok().map(|f| {
            let mut w = std::io::BufWriter::new(f);
            let _ = writeln!(w, "time,event,process");
            w
        });
        self.file = Some(RecFile { path: path.clone(), out, events, started: Instant::now(), rows: 0, limit });
        self.last_error = None;
        self.push_event(Event { time: super::display_stamp(), kind: EventKind::Note, text: format!("Recording started: {}", path.display()) });
        Ok(path)
    }

    /// Stops recording; returns the finished file.
    pub fn stop(&mut self) -> Option<PathBuf> {
        let mut f = self.file.take()?;
        let _ = f.out.flush();
        if let Some(e) = f.events.as_mut() {
            let _ = e.flush();
        }
        self.last_saved = Some(f.path.clone());
        self.push_event(Event { time: super::display_stamp(), kind: EventKind::Note, text: format!("Recording saved: {} ({} samples)", f.path.display(), f.rows) });
        Some(f.path)
    }

    /// Writes the flight recorder ring to a new CSV.
    pub fn save_flight(&mut self) -> Result<PathBuf, String> {
        if self.ring.is_empty() {
            return Err("the flight recorder is empty".into());
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let path = self.dir.join(format!("tmop-flight-{}.csv", super::file_stamp()));
        let mut text = String::with_capacity(self.ring.len() * 120);
        text.push_str(CSV_HEADER);
        text.push('\n');
        for r in &self.ring {
            text.push_str(&r.to_csv());
            text.push('\n');
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        self.last_saved = Some(path.clone());
        Ok(path)
    }
}

/// A recording on disk.
#[derive(Clone, Debug)]
pub struct RecordingInfo {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// Sample CSVs in `dir`, newest first.
pub fn list(dir: &Path) -> Vec<RecordingInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<RecordingInfo> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.ends_with(".csv") && !n.ends_with("-events.csv")
        })
        .filter_map(|e| {
            let md = e.metadata().ok()?;
            Some(RecordingInfo { path: e.path(), name: e.file_name().to_string_lossy().to_string(), size: md.len(), modified: md.modified().ok() })
        })
        .collect();
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.name.cmp(&a.name)));
    out
}

/// Reads a recording written by [`Recorder`]. Lines that do not parse are skipped.
pub fn load(path: &Path) -> Result<Vec<Record>, String> {
    load_until(path, &AtomicBool::new(false))
}

/// What [`load_until`] returns when `cancel` was set: the reader stopped, no rows.
pub const LOAD_CANCELLED: &str = "cancelled";

/// [`load`] that gives up (with [`LOAD_CANCELLED`]) soon after `cancel` is set: it looks before
/// the file is read, and then every few thousand rows (#269, rule 72: a recording is opened on a
/// worker, and the user may pick another or close it before it is read).
pub fn load_until(path: &Path, cancel: &AtomicBool) -> Result<Vec<Record>, String> {
    let stop = || cancel.load(Ordering::Relaxed);
    if stop() {
        return Err(LOAD_CANCELLED.into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut lines = text.lines();
    match lines.next() {
        Some(h) if h.starts_with("time,cpu_pct") => {}
        _ => return Err("not a TMOP recording".into()),
    }
    let mut rows = Vec::new();
    for (i, line) in lines.enumerate() {
        if i % 8192 == 0 && stop() {
            return Err(LOAD_CANCELLED.into());
        }
        rows.extend(Record::from_csv(line));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(seq: u64, cpu: f32) -> Snapshot {
        let mut s = Snapshot { seq, ..Default::default() };
        s.cpu.total_pct = Some(cpu);
        s.memory.total = 1000;
        s.memory.available = 400;
        s.memory.used_pct = Some(60.0);
        s
    }

    fn row(pid: u32, name: &str, cpu: f32) -> ProcessRow {
        ProcessRow { pid, name: name.into(), cpu_pct: Some(cpu), create_time: pid as i64, ..Default::default() }
    }

    #[test]
    fn csv_roundtrip() {
        let mut r = Record::from_snapshot(&snap(1, 12.5), &[row(4, "a,b.exe", 3.0), row(8, "c.exe", 9.0)]);
        assert!(r.top.starts_with("c.exe 9.0%|a b.exe"));
        // A process without a CPU reading is never listed (rule 46), so every entry keeps the
        // "name 1.2%" form v0.24.0 writes and reads (it stores the field as text).
        let unread = ProcessRow { pid: 9, name: "secret".into(), create_time: 9, ..Default::default() };
        assert_eq!(Record::from_snapshot(&snap(1, 12.5), &[unread.clone(), row(8, "c.exe", 9.0)]).top, "c.exe 9.0%");
        assert_eq!(Record::from_snapshot(&snap(1, 12.5), &[unread]).top, "");
        r.docker_running = 3;
        r.docker_cpu = Some(42.5);
        r.docker_mem = Some(512 * 1024 * 1024);
        r.hard_faults = Some(12.25);
        let back = Record::from_csv(&r.to_csv()).unwrap();
        assert_eq!(back.cpu, Some(12.5));
        assert_eq!(back.mem_used, Some(600));
        assert_eq!(back.top, r.top);
        assert_eq!(back.docker_running, 3);
        assert_eq!(back.docker_cpu, Some(42.5));
        assert_eq!(back.docker_mem, Some(512 * 1024 * 1024));
        assert_eq!(back.hard_faults, Some(12.2), "one decimal");
        let mut none = r.clone();
        none.hard_faults = None;
        assert_eq!(Record::from_csv(&none.to_csv()).unwrap().hard_faults, None, "no figure: an empty field");
        assert_eq!(back.cpu_power_w, None, "no power reported: an empty field");
        assert_eq!(CSV_HEADER.split(',').count(), 20);
        assert!(CSV_HEADER.ends_with(",docker_memory_bytes,hard_faults_per_s,cpu_package_w"));
        assert_eq!(r.to_csv().split(',').count(), 20);
        r.cpu_power_w = Some(37.26);
        // 20 fields: hard faults and power, each in its own column.
        assert_eq!(Record::from_csv(&r.to_csv()).map(|o| (o.hard_faults, o.cpu_power_w)), Some((Some(12.2), Some(37.3))));
        // 19 fields (a recording from before the power column): hard faults, no power.
        let before_power = r.to_csv().split(',').take(19).collect::<Vec<_>>().join(",");
        assert_eq!(Record::from_csv(&before_power).map(|o| (o.hard_faults, o.cpu_power_w)), Some((Some(12.2), None)));
        // 18 fields (before the hard-fault column): neither.
        let before_faults = r.to_csv().split(',').take(18).collect::<Vec<_>>().join(",");
        assert_eq!(Record::from_csv(&before_faults).map(|o| (o.docker_mem, o.hard_faults, o.cpu_power_w)), Some((Some(512 * 1024 * 1024), None, None)));
    }

    /// A sample without a CPU share (#243) is recorded as empty cells and loads as no reading,
    /// not as 0 %; a cell that is not a number drops the row, as before.
    #[test]
    fn a_sample_without_a_cpu_share_is_an_empty_cell() {
        let mut s = snap(1, 0.0);
        s.cpu.total_pct = None;
        let r = Record::from_snapshot(&s, &[]);
        assert_eq!((r.cpu, r.kernel), (None, None));
        let line = r.to_csv();
        assert!(line.split(',').nth(1) == Some("") && line.split(',').nth(2) == Some(""), "{line}");
        let back = Record::from_csv(&line).unwrap();
        assert_eq!((back.cpu, back.kernel, back.mem_pct), (None, None, Some(60.0)));
        let garbage = line.replacen(",,", ",x,", 1);
        assert_eq!(Record::from_csv(&garbage), None);
    }

    /// A failed memory read or process count (rule 51) is recorded as empty cells, never 0 %, 0
    /// bytes or 0 processes, and loads as no reading. (Older TMOP drops such a row: it required a
    /// number there; only a failed read writes one, the placeholder is never recorded.)
    #[test]
    fn no_memory_or_process_count_is_an_empty_cell() {
        let mut s = snap(1, 10.0);
        s.memory.used_pct = None;
        let r = Record::from_snapshot(&s, &[]);
        assert_eq!((r.mem_pct, r.mem_used, r.processes), (None, None, None));
        let line = r.to_csv();
        let cells: Vec<&str> = line.split(',').collect();
        assert_eq!((cells[4], cells[5], cells[13]), ("", "", ""), "{line}");
        let back = Record::from_csv(&line).expect("loads");
        assert_eq!((back.mem_pct, back.mem_used, back.processes), (None, None, None));
        assert!(back.mem_reading().graph().is_nan(), "a gap in the timeline");
    }

    /// A sample with only a base clock and without disk and network readings (rules 38 and 39)
    /// is recorded as empty cells and loads as no reading, never as 0.
    #[test]
    fn no_clock_disk_or_network_reading_is_an_empty_cell() {
        let mut s = snap(1, 10.0);
        s.cpu.base_mhz = Some(3400);
        let r = Record::from_snapshot(&s, &[]);
        assert_eq!((r.clock_mhz, r.disk_pct, r.disk_read, r.disk_write, r.net_rx, r.net_tx, r.gpu), (None, None, None, None, None, None, None));
        let line = r.to_csv();
        let cells: Vec<&str> = line.split(',').collect();
        assert_eq!(&cells[3..4], [""], "the base clock is not the current clock: {line}");
        assert_eq!(&cells[6..12], ["", "", "", "", "", ""], "no GPU reading either (rule 42): {line}");
        let back = Record::from_csv(&line).expect("loads");
        assert_eq!((back.clock_mhz, back.disk_pct, back.net_rx, back.gpu), (None, None, None, None));
        assert_eq!(back.mem_pct, Some(60.0));
        // With readings: the cells as before (#243 changed nothing there).
        s.cpu.current_mhz = Some(4812);
        s.disk = crate::metrics::DiskSample { active_pct: Some(3.25), read_bps: Some(1024.0), write_bps: Some(0.0), ..Default::default() };
        s.network.rx_bps = Some(0.0);
        s.network.tx_bps = Some(512.4);
        s.gpu.utilization_pct = Some(0.0);
        let line = Record::from_snapshot(&s, &[]).to_csv();
        assert_eq!(line.split(',').skip(3).take(9).collect::<Vec<_>>(), ["4812", "60.00", "600", "3.25", "1024", "0", "0", "512", "0.00"], "{line}");
    }

    /// Files written before #243 always hold a number in these columns. A clock of 0 was written
    /// for a sample without one and no running CPU reads 0 MHz: it loads as no reading. A rate
    /// or active time of 0 can be real and loads as 0.
    #[test]
    fn an_old_row_with_a_zero_clock_has_no_clock() {
        let old = "2026-10-15 10:00:00,12.50,3.00,0,55.00,1000,0.00,0,0,0,0,0.00,,120,a 1.0%";
        let r = Record::from_csv(old).expect("an old row loads");
        assert_eq!(r.clock_mhz, None);
        assert_eq!((r.disk_pct, r.disk_read, r.net_rx, r.net_tx), (Some(0.0), Some(0.0), Some(0.0), Some(0.0)));
        // A GPU of 0 was written for an idle GPU and for none alike: it stays 0 (#243).
        assert_eq!(r.gpu, Some(0.0));
        // A cell that is not a number in these columns never dropped a row and does not now.
        let odd = old.replacen(",0,55.00,1000,0.00,", ",x,55.00,1000,y,", 1).replacen(",0.00,,120,", ",z,,120,", 1);
        assert_eq!(Record::from_csv(&odd).map(|r| (r.clock_mhz, r.disk_pct, r.gpu)), Some((None, None, None)));
    }

    proptest::proptest! {
        #![proptest_config(crate::metrics::props::config(256))]

        /// Rule 36 for a Flight Recorder row: whether each CPU share, the clock, each disk and
        /// network figure and the GPU utilisation was there survives the file.
        #[test]
        fn a_row_keeps_whether_each_reading_was_there(
            cpu in proptest::option::of(0.0..100.0f32),
            kernel in proptest::option::of(0.0..100.0f32),
            disk in proptest::option::of(0.0..100.0f32),
            clock in proptest::option::of(1..10_000u32),
            gpu in proptest::option::of(0.0..100.0f32),
            rates in proptest::collection::vec(proptest::option::of(0.0..1e10f64), 4),
            docker_cpu in proptest::option::of(0.0..1e4f32),
            docker_mem in proptest::option::of(0..1u64 << 45),
        ) {
            let r = Record { time: "2026-12-13 10:00:00".into(), cpu, kernel, clock_mhz: clock, disk_pct: disk, disk_read: rates[0], disk_write: rates[1], net_rx: rates[2], net_tx: rates[3], gpu, docker_cpu, docker_mem, ..Default::default() };
            let back = Record::from_csv(&r.to_csv()).expect("a row TMOP wrote loads");
            for (was, is) in [(cpu, back.cpu), (kernel, back.kernel), (disk, back.disk_pct), (gpu, back.gpu)] {
                proptest::prop_assert_eq!(was.is_some(), is.is_some());
                if let (Some(a), Some(b)) = (was, is) {
                    proptest::prop_assert!((a - b).abs() <= 0.005 + a * f32::EPSILON * 4.0, "{a} came back as {b}");
                }
            }
            proptest::prop_assert_eq!(back.clock_mhz, clock, "rule 38: no current clock stays none");
            proptest::prop_assert_eq!(back.docker_mem, docker_mem, "rule 67: no Docker memory total stays none");
            proptest::prop_assert_eq!(back.docker_cpu.is_some(), docker_cpu.is_some(), "rule 67: no Docker CPU total stays none");
            if let (Some(a), Some(b)) = (docker_cpu, back.docker_cpu) {
                proptest::prop_assert!((a - b).abs() <= 0.005 + a * f32::EPSILON * 4.0, "{a} came back as {b}");
            }
            for (was, is) in rates.iter().zip([back.disk_read, back.disk_write, back.net_rx, back.net_tx]) {
                proptest::prop_assert_eq!(was.is_some(), is.is_some(), "rule 39: no rate stays none");
                if let (Some(a), Some(b)) = (was, is) {
                    proptest::prop_assert!((a - b).abs() <= 0.5 + a * f64::EPSILON * 4.0, "{a} came back as {b}");
                }
            }
        }
    }

    #[test]
    fn legacy_csv_row_parses_without_docker_totals() {
        let legacy = "2026-10-15 10:00:00,12.50,3.00,2400,55.00,1000,1.00,0,0,0,0,0.00,45.0,120,a 1.0%|b 2.0%";
        let r = Record::from_csv(legacy).unwrap();
        assert_eq!(r.cpu, Some(12.5));
        assert_eq!(r.processes, Some(120));
        assert_eq!(r.top, "a 1.0%|b 2.0%");
        // A row with no Docker columns recorded no Docker figure: no reading (it was 0 before #269,
        // which a Docker total of 0 could not be told from).
        assert_eq!((r.docker_running, r.docker_cpu, r.docker_mem), (0, None, None));
        assert_eq!(r.hard_faults, None);
        let before_faults = format!("{legacy},2,7.50,100");
        assert_eq!(Record::from_csv(&before_faults).map(|r| (r.docker_running, r.hard_faults)), Some((2, None)), "18 fields");
    }

    /// Rule 67: no container has the figure (or no engine is connected) is an empty cell, not 0,
    /// and an empty cell, or one that is not a number, loads as no reading without dropping the row;
    /// a 0 written by an older TMOP stays 0; a viewer's graph value is NaN, a gap.
    #[test]
    fn a_docker_total_without_a_reading_is_an_empty_cell() {
        let mut rec = Recorder::default();
        // No engine connected: no Docker figure.
        rec.on_sample(&snap(1, 5.0), &[]);
        let r = rec.ring.back().unwrap().clone();
        assert_eq!((r.docker_cpu, r.docker_mem), (None, None));
        let line = r.to_csv();
        let cells: Vec<&str> = line.split(',').collect();
        assert_eq!(&cells[15..18], ["0", "", ""], "running 0, no figures: {line}");
        // Engine connected, containers running, none with a CPU share yet (just started).
        rec.docker = Some(Totals { running: 2, cpu_pct: None, mem_used: Some(100), ..Default::default() });
        rec.on_sample(&snap(2, 5.0), &[]);
        let line = rec.ring.back().unwrap().to_csv();
        assert_eq!(&line.split(',').collect::<Vec<_>>()[15..18], ["2", "", "100"], "{line}");
        // Engine connected and nothing running: the sums are 0, a reading.
        rec.docker = Some(Totals::default().sum(std::iter::empty()));
        rec.on_sample(&snap(3, 5.0), &[]);
        let line = rec.ring.back().unwrap().to_csv();
        assert_eq!(&line.split(',').collect::<Vec<_>>()[15..18], ["0", "0.00", "0"], "{line}");
        // Reading back.
        let back = Record::from_csv(&r.to_csv()).expect("the row loads");
        assert_eq!((back.docker_cpu, back.docker_mem), (None, None));
        assert!(back.docker_cpu_reading().graph().is_nan() && back.docker_mem_reading().graph().is_nan(), "a gap, never a 0 line");
        assert_eq!(back.docker_cpu_reading().text(|v| format!("{v:.1} %")), "\u{2014}");
        // An old file's 0 is a 0; a cell that is not a number is no reading and the row stays.
        let old = "2026-10-15 10:00:00,12.50,3.00,2400,55.00,1000,1.00,0,0,0,0,0.00,45.0,120,a 1.0%,2,0.00,0,1.5,3.0";
        let r = Record::from_csv(old).unwrap();
        assert_eq!((r.docker_running, r.docker_cpu, r.docker_mem, r.hard_faults), (2, Some(0.0), Some(0), Some(1.5)));
        let odd = old.replace(",2,0.00,0,", ",2,x,NaN,");
        let r = Record::from_csv(&odd).expect("an odd Docker cell never dropped the row");
        assert_eq!((r.docker_cpu, r.docker_mem, r.hard_faults, r.cpu_power_w), (None, None, Some(1.5), Some(3.0)));
        assert_eq!(Record::from_csv(&old.replace(",2,0.00,0,", ",2,,,")).map(|r| (r.docker_cpu, r.docker_mem)), Some((None, None)));
    }

    /// What TMOP 0.24.0 makes of the empty Docker cells this version writes: its reader takes
    /// them as 0 (`parse().ok()` fails on an empty cell, then `unwrap_or(0)`) and keeps the row.
    /// The same code as v0.24.0's `from_csv` for these two columns (`git show
    /// v0.24.0:src/pro/recorder.rs`, lines 131-132), on the cells of a row written now.
    #[test]
    fn an_older_reader_takes_the_empty_docker_cells_as_zero_and_keeps_the_row() {
        let line = Record { time: "2026-12-14 10:00:00".into(), cpu: Some(1.0), kernel: Some(1.0), mem_pct: Some(40.0), processes: Some(100), ..Default::default() }.to_csv();
        let f: Vec<&str> = line.split(',').collect();
        assert_eq!(f.len(), 20, "the same 20 columns as 0.24.0");
        assert_eq!((f[16], f[17]), ("", ""));
        let docker_cpu: f32 = f.get(16).and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let docker_mem: u64 = f.get(17).and_then(|s| s.parse().ok()).unwrap_or(0);
        assert_eq!((docker_cpu, docker_mem), (0.0, 0));
        // And the rest of the row is where 0.24.0 expects it: its numbered fields parse.
        assert!(f[1].parse::<f32>().is_ok() && f[4].parse::<f32>().is_ok() && f[13].parse::<usize>().is_ok());
    }

    #[test]
    fn records_to_folder_and_tracks_events() {
        let dir = std::env::temp_dir().join(format!("tmop-rec-test-{}", std::process::id()));
        let mut rec = Recorder { dir: dir.clone(), ..Default::default() };
        rec.on_sample(&snap(1, 5.0), &[row(10, "a.exe", 1.0)]);
        let path = rec.start(None).unwrap();
        assert!(rec.is_recording());
        rec.on_sample(&snap(2, 6.0), &[row(10, "a.exe", 1.0), row(11, "b.exe", 2.0)]);
        rec.docker = Some(Totals { running: 2, cpu_pct: Some(7.5), mem_used: Some(100), ..Default::default() });
        rec.on_sample(&snap(3, 7.0), &[row(11, "b.exe", 2.0)]);
        assert_eq!(rec.ring.back().map(|r| (r.docker_running, r.docker_cpu, r.docker_mem)), Some((2, Some(7.5), Some(100))));
        assert!(rec.events.iter().any(|e| e.kind == EventKind::Started && e.text.starts_with("b.exe")));
        assert!(rec.events.iter().any(|e| e.kind == EventKind::Exited && e.text.starts_with("a.exe")));
        assert_eq!(rec.stop(), Some(path.clone()));
        let rows = load(&path).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].cpu, Some(7.0));
        let flight = rec.save_flight().unwrap();
        assert_eq!(load(&flight).unwrap().len(), 3);
        assert!(list(&dir).len() >= 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After a gap without samples the timeline starts over with a note, instead of listing
    /// every change in the gap at the time of the first sample after it.
    #[test]
    fn a_resync_lists_no_catch_up_burst() {
        let mut rec = Recorder::default();
        rec.resync_processes("gap");
        assert!(rec.events.is_empty(), "nothing to start over before the first sample");
        rec.on_sample(&snap(1, 5.0), &[row(10, "a.exe", 1.0), row(11, "b.exe", 1.0)]);
        rec.resync_processes("gap");
        rec.on_sample(&snap(2, 5.0), &[row(12, "c.exe", 1.0), row(13, "d.exe", 1.0)]);
        let kinds: Vec<_> = rec.events.iter().map(|e| (e.kind.clone(), e.text.as_str())).collect();
        assert_eq!(kinds, [(EventKind::Note, "gap")]);
        // Afterwards changes are listed again.
        rec.on_sample(&snap(3, 5.0), &[row(12, "c.exe", 1.0)]);
        assert!(rec.events.iter().any(|e| e.kind == EventKind::Exited && e.text.starts_with("d.exe")));
    }

    #[test]
    fn time_limit_stops_recording() {
        let dir = std::env::temp_dir().join(format!("tmop-rec-limit-{}", std::process::id()));
        let mut rec = Recorder { dir: dir.clone(), ..Default::default() };
        rec.start(Some(Duration::from_millis(1))).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        rec.on_sample(&snap(1, 1.0), &[]);
        assert!(!rec.is_recording());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
