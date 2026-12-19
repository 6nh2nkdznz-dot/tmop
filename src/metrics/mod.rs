//! System metrics: snapshot types, history buffers and the background sampler.
//!
//! One backend per target, chosen at compile time like [`crate::platform`]: `win.rs`,
//! `linux.rs`, `macos.rs` and `stub.rs` for anything else. Each provides the same items:
//! * `Collector` with `new()` and `collect(&mut self) -> (Snapshot, Vec<ProcessRow>)`;
//! * `probe() -> Probe`, what this machine reports (narrows [`crate::platform::Caps`] once);
//! * `SOURCES: Sources`, how the UI names the backend's sources and gaps.
//!
//! Shared, pure helpers (CPUID brand, tick deltas, network rates, GPU fold, CPU temperature
//! labels) live in [`common`]. A value an OS cannot provide is `None` / `available: false` in the
//! snapshot, never 0, and the UI hides it.
//!
//! Windows sources:
//! * CPU total/kernel: `GetSystemTimes`; per logical CPU: `NtQuerySystemInformation`
//!   (`SystemProcessorPerformanceInformation`); clock: PDH `\Processor Information(*)\% Processor Performance` times the base clock of `CallNtPowerInformation(ProcessorInformation)`, whose own `CurrentMhz` stays at the base and is never the current clock (#243).
//! * Memory: `GlobalMemoryStatusEx`; hard faults: `NtQuerySystemInformation`
//!   (`SystemPerformanceInformation`, `PageReadIoCount`; see [`faults`]).
//! * Disk: PDH `\PhysicalDisk(_Total)\...` (aggregated over all disks) and `\PhysicalDisk(*)\...`
//!   (each disk); the disks' own counters while PDH's are missing or stay at zero. Each drive's
//!   temperature: `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceTemperatureProperty`, see
//!   [`drive_temp`]).
//! * Network: `GetIfTable2` octet deltas.
//! * GPU: PDH `\GPU Engine(*)\Utilization Percentage` and `\GPU Adapter Memory(*)\Dedicated Usage`.
//!   GPU temperature: NVML while it is open, else the driver's report to Windows
//!   (`D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA)` by LUID; on a machine with a battery
//!   an idle GPU driving no display is not asked, see `common::wddm_poll`); hot spot and memory
//!   temperatures from HWiNFO's shared memory when it runs, matched to a GPU by name.
//! * Thermal: PDH `\Thermal Zone Information(*)\Temperature` (ACPI firmware zones, Kelvin); CPU
//!   temperature from the PawnIO driver when switched on in Settings ([`pawnio`]), else from
//!   HWiNFO's shared memory ([`hwinfo`]).
//! * CPU package power: PDH `\Energy Meter(RAPL_Package*_PKG)\Energy` and `\Time` (Windows 11's
//!   processor driver), else HWiNFO's "CPU Package Power" ([`cpu_power`]).
//! * Processes: `NtQuerySystemInformation(SystemProcessInformation)`.

pub mod common;
pub mod cost;
pub mod cpu_power;
pub mod drive_temp;
pub mod drm_fdinfo;
pub mod faults;
pub mod hwinfo;
#[cfg(target_os = "linux")]
mod drm_clients;
pub mod pawnio;
pub mod procfs;
pub mod reading;
#[cfg(any(windows, target_os = "linux"))]
mod nvml;
pub mod mac_parse;
/// The written rules of the time and rate core, checked by property tests (#241).
#[cfg(test)]
pub(crate) mod props;
pub mod sample_time;

#[cfg_attr(windows, path = "win.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(not(any(windows, target_os = "linux", target_os = "macos")), path = "stub.rs")]
mod imp;

pub use imp::{probe, Collector, SOURCES};
#[cfg(windows)]
pub use imp::query_processor_performance;

use crate::process::ProcessRow;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct CpuSample {
    /// Busy share of all logical processors (%) since the sample before; `None` without one (the
    /// first sample) or when the counters give no share (no time passed, a counter went back;
    /// [`common::tick_delta_pct`]). Never 0 for "no reading" (#243); shown through
    /// [`CpuSample::total`].
    pub total_pct: Option<f32>,
    /// Kernel share of all logical processors (%); `None` like [`CpuSample::total_pct`].
    pub kernel_pct: Option<f32>,
    /// Busy share of each logical processor (%), `None` for one without a share this sample.
    pub per_core_pct: Vec<Option<f32>>,
    /// Kernel share of each logical processor (%), `None` like [`CpuSample::per_core_pct`].
    pub per_core_kernel_pct: Vec<Option<f32>>,
    /// The current average clock, read live (Windows: `% Processor Performance` times the base;
    /// Linux: cpufreq). `None` where nothing live is read: Windows without those counters, macOS
    /// (Intel Macs report only a nominal clock, Apple Silicon none), Linux without a cpufreq
    /// driver. Never the base clock standing in for it (#243, rule 38): that is
    /// [`CpuSample::base_mhz`], shown under its own label. Shown through [`CpuSample::clock`].
    pub current_mhz: Option<u32>,
    /// Highest clock a core may reach, as the OS reports it.
    pub max_mhz: Option<u32>,
    /// Base clock (Windows: registry `~MHz`, cross-checked with PDH; see `clock::clock_base`).
    pub base_mhz: Option<u32>,
    /// The boost clock: the maximum when it exceeds the base.
    pub boost_mhz: Option<u32>,
    /// Windows: `MhzLimit` from the power API (max over cores). None elsewhere.
    pub mhz_limit: Option<u32>,
    /// Windows: raw `\Processor Information(_Total)\% Processor Performance`. None elsewhere.
    pub perf_pct: Option<f64>,
    /// Windows: raw `\Processor Information(_Total)\Processor Frequency`. None elsewhere.
    pub pdh_freq_mhz: Option<u32>,
    /// Other backends' clock diagnostics for `--dump`, as (label, value).
    pub diag: Vec<(&'static str, f64)>,
    /// Logical processors; at least 1 in every published snapshot.
    pub logical_count: usize,
    /// Current clock of each logical processor (MHz), read live as [`CpuSample::current_mhz`];
    /// empty where it is not.
    pub per_core_mhz: Vec<u32>,
    /// Brand string ("AMD Ryzen 7 ..."), empty when unknown.
    pub name: String,
    /// Package power (#216), where the system reports it; see [`cpu_power`].
    pub power: Option<cpu_power::CpuPower>,
    /// The idle level the "Power (est.)" column measured this sample against (#226), set by the
    /// sampler; `None` while it is not known yet.
    pub power_idle_w: Option<f32>,
}

/// The kind of each CPU share is stated here, once (#243): all are measured, shares of the
/// system's tick counters.
impl CpuSample {
    /// The busy share of the whole CPU.
    pub fn total(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.total_pct)
    }

    /// The CPU package power (W): an estimate, the processor's own model (RAPL) of what the
    /// package draws, as its driver or HWiNFO passes it on; not measured at the wall (rule 45).
    pub fn package_power(&self) -> reading::Reading<f32> {
        reading::Reading::estimated(self.power.as_ref().map(|p| p.watts))
    }

    /// The kernel share of the whole CPU.
    pub fn kernel(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.kernel_pct)
    }

    /// The busy share of logical processor `i`; no reading for one the sample does not have.
    pub fn core(&self, i: usize) -> reading::Reading<f32> {
        reading::Reading::measured(self.per_core_pct.get(i).copied().flatten())
    }

    /// The kernel share of logical processor `i`.
    pub fn core_kernel(&self, i: usize) -> reading::Reading<f32> {
        reading::Reading::measured(self.per_core_kernel_pct.get(i).copied().flatten())
    }

    /// The current clock (MHz): measured live, or no reading (rule 38). A clock of 0 is none.
    pub fn clock(&self) -> reading::Reading<u32> {
        reading::Reading::measured(self.current_mhz.filter(|m| *m > 0))
    }

    /// The fastest core's current clock (MHz); no reading without per-core clocks.
    pub fn fastest_core(&self) -> reading::Reading<u32> {
        reading::Reading::measured(self.per_core_mhz.iter().copied().max().filter(|m| *m > 0))
    }
}

#[derive(Clone, Debug, Default)]
pub struct MemorySample {
    /// Physical memory; 0 when it was not read (no machine has none). Shown through
    /// [`MemorySample::total_bytes`].
    pub total: u64,
    /// Meaningful only with [`MemorySample::used_pct`]: shown through the accessors below.
    pub available: u64,
    /// The share in use; `None` without a reading: the placeholder before the first sample, a
    /// read that failed (#243, rule 51). Never 0 for "no reading".
    pub used_pct: Option<f32>,
    /// Committed memory and its limit (Windows commit charge, Linux `Committed_AS` /
    /// `CommitLimit`). None where the OS has no such figure (macOS).
    pub commit_used: Option<u64>,
    pub commit_limit: Option<u64>,
    /// File cache.
    pub cached: u64,
    /// Size of the page file (Windows) or swap, when known.
    pub swap_total: Option<u64>,
    /// Page file / swap bytes in use, when known.
    pub swap_used: Option<u64>,
    /// Hard faults per second since the sample before ([`faults`]; [`Sources::hard_faults`] says
    /// what exactly is counted). None on the first sample, where the system has no such counter
    /// and when it could not be read.
    pub hard_faults: Option<f32>,
    /// Pages read from disk per second for those hard faults, where the backend counts them
    /// apart from the reads ([`faults::FaultSource::pages_read`]: Windows); None like above.
    pub pages_read: Option<f32>,
}

/// The memory figures are measured; each is no reading without a read of the memory (the
/// placeholder before the first sample, a failed read): never "0 %" or "0 B" (#243, rule 51).
impl MemorySample {
    /// The share in use.
    pub fn used(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.used_pct)
    }

    /// Bytes in use.
    pub fn in_use(&self) -> reading::Reading<u64> {
        reading::Reading::measured(self.used_pct.map(|_| self.total.saturating_sub(self.available)))
    }

    /// Bytes available.
    pub fn available_bytes(&self) -> reading::Reading<u64> {
        reading::Reading::measured(self.used_pct.map(|_| self.available))
    }

    /// The file cache.
    pub fn cached_bytes(&self) -> reading::Reading<u64> {
        reading::Reading::measured(self.used_pct.map(|_| self.cached))
    }

    /// Physical memory (known even where the use could not be read, as on macOS).
    pub fn total_bytes(&self) -> reading::Reading<u64> {
        reading::Reading::measured((self.total > 0).then_some(self.total))
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiskSample {
    /// Active time of the disks (%), their average since the sample before. `None`, as the rates
    /// below, without a reading: the first sample, counters that could not be read this sample, no
    /// disk read both times (#243, rule 39); never 0 for "no reading". Shown through
    /// [`DiskSample::active`].
    pub active_pct: Option<f32>,
    /// Bytes read and written per second, all disks together; `None` like `active_pct`.
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    /// Used and total bytes of all the mounted file systems / volumes, each counted once (one that
    /// spans disks is not counted per disk). `None` when none can be asked.
    pub space: Option<(u64, u64)>,
    /// Each physical disk on its own; the fields above stay the grouped view.
    pub drives: Vec<DiskDrive>,
}

/// The disk figures are measured: shares and rates of the disks' own counters (#243).
impl DiskSample {
    pub fn active(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.active_pct)
    }

    pub fn read(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.read_bps)
    }

    pub fn write(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.write_bps)
    }

    /// Read and write together; no reading unless both are there.
    pub fn io(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.read_bps.zip(self.write_bps).map(|(r, w)| r + w))
    }

    /// Whether this sample has any disk figure at all.
    pub fn known(&self) -> bool {
        self.active_pct.is_some() || self.read_bps.is_some() || self.write_bps.is_some()
    }
}

/// One physical disk.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskDrive {
    /// Stable across samples (Windows: the disk number, Linux: the device name).
    pub id: String,
    /// "Disk 0" (Windows, macOS) or the device ("nvme0n1").
    pub name: String,
    /// The drive letters on it (Windows: "C: D:"); empty elsewhere and for a disk without one.
    pub volumes: String,
    /// The name with its volumes, as Windows Task Manager writes it: "Disk 0 (C: D:)". Without
    /// volumes the name.
    pub title: String,
    /// Empty when the system names none.
    pub model: String,
    /// The firmware revision the disk reports; empty when the system gives none.
    pub firmware: String,
    /// Used and total bytes of the mounted volumes lying wholly on this disk (Windows: those with a
    /// drive letter): their sum, not the size of the disk. A volume shared with other disks (RAID,
    /// LVM, spanned or mirrored) is left out, as its size is not this disk's. `None` when it has
    /// none or they cannot be asked.
    pub space: Option<(u64, u64)>,
    /// Active time and rates of this disk since the sample before; `None` for a disk not read
    /// both times (the first sample, one just plugged in), as [`DiskSample::active_pct`].
    pub active_pct: Option<f32>,
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    /// The temperature the drive itself reports ([`drive_temp`]); `None` when it reports none,
    /// while no page shows it, or on a system without a source (macOS).
    pub temperature: Option<drive_temp::DriveTemp>,
}

/// As [`DiskSample`]'s: measured.
impl DiskDrive {
    pub fn active(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.active_pct)
    }

    pub fn read(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.read_bps)
    }

    pub fn write(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.write_bps)
    }
}

#[derive(Clone, Debug, Default)]
pub struct NetworkSample {
    /// Bytes received and sent per second over the counted interfaces since the sample before.
    /// `None` without a reading: the first sample, counters that could not be read this sample, no
    /// interface read both times (#243, rule 39); never 0 for "no reading". Shown through
    /// [`NetworkSample::rx`] and [`NetworkSample::tx`].
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    /// Sum of the link speeds of the counted interfaces (bits/s); `None` when none reports one.
    pub link_bps: Option<f64>,
    /// Receive plus send over the link speed (%); `None` without a link speed or a rate (rule 40).
    pub utilization_pct: Option<f32>,
}

/// The network figures are measured: rates of the interfaces' own counters and the link speed
/// they report (#243).
impl NetworkSample {
    pub fn rx(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.rx_bps)
    }

    pub fn tx(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.tx_bps)
    }

    /// Receive and send together; no reading unless both are there.
    pub fn total(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.rx_bps.zip(self.tx_bps).map(|(r, t)| r + t))
    }

    pub fn link(&self) -> reading::Reading<f64> {
        reading::Reading::measured(self.link_bps.filter(|b| *b > 0.0))
    }

    /// Not an estimate: two readings (the rates and the link speed) divided (rule 45).
    pub fn utilization(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.utilization_pct)
    }

    /// Whether this sample has a network rate at all.
    pub fn known(&self) -> bool {
        self.rx_bps.is_some() || self.tx_bps.is_some()
    }
}

#[derive(Clone, Debug, Default)]
pub struct GpuSample {
    /// Busiest engine type of the busiest adapter (%), like Windows Task Manager. `None` without a
    /// reading: no utilisation counters on this system, none this sample, every GPU asleep
    /// (#243, rule 42); never 0 for "no reading". Shown through [`GpuSample::utilization`].
    pub utilization_pct: Option<f32>,
    /// Dedicated memory in use, the GPUs' figures added up; `None` when no GPU reports one (an
    /// integrated GPU, Apple Silicon's unified memory, no counter), never 0 for "none".
    pub dedicated_used: Option<u64>,
    /// The GPUs' dedicated memory added up, when a size is known.
    pub dedicated_total: Option<u64>,
    /// Shared (system) memory the GPUs use, added up; on Apple Silicon the unified memory in use
    /// ([`GpuAdapter::unified`]).
    pub shared_used: Option<u64>,
    /// How much system memory a GPU may share: the largest GPU's limit, as they draw on the same
    /// RAM.
    pub shared_total: Option<u64>,
    /// (engine type, %) for the busiest adapter.
    pub engines: Vec<(String, f32)>,
    /// Each GPU on its own; the fields above stay the grouped view.
    pub adapters: Vec<GpuAdapter>,
    /// What each process uses of each GPU (Windows, while [`gpu_detail`] is on); a process on two
    /// GPUs has an entry for each.
    pub processes: Vec<GpuProcessUsage>,
    /// One plain sentence about what the figures leave out, when they do (Linux Intel GPUs:
    /// other users' programs). Shown on the Performance GPU card and by `--dump` only.
    pub note: Option<String>,
}

/// The GPU figures are measured: shares of the engines' running time and the memory the driver
/// counts (#243). An engine's share is a share of time, so it is no estimate either.
impl GpuSample {
    pub fn utilization(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.utilization_pct)
    }

    /// Whether this sample has a GPU utilisation.
    pub fn known(&self) -> bool {
        self.utilization().value().is_some()
    }

    /// Whether there is a GPU to speak of: one listed (even without a reading this sample: asleep,
    /// no counters) or a utilisation read. Without, the pages show no GPU at all (rule 42).
    pub fn present(&self) -> bool {
        !self.adapters.is_empty() || self.known()
    }

    /// Whether the GPUs' memory is the system's own (Apple Silicon): then there is no dedicated
    /// memory, and [`GpuSample::shared_used`] is unified memory, labelled as such (rule 43).
    pub fn unified(&self) -> bool {
        !self.adapters.is_empty() && self.adapters.iter().all(|a| a.unified)
    }

    /// Whether any GPU's figures this sample are a held reading or none because it sleeps.
    pub fn not_read_now(&self) -> Option<GpuRead> {
        let reads = self.adapters.iter().map(|a| a.read);
        reads.filter(|r| *r != GpuRead::Now).max()
    }

    /// Whether the utilisation shown for all GPUs together is a held reading: it is the figure of
    /// a GPU whose figures are all its last reading ([`GpuRead::Held`]), and no GPU read now has
    /// the same figure. A live figure is never called held (rule 44).
    pub fn utilization_held(&self) -> bool {
        let Some(shown) = self.utilization_pct else { return false };
        let has = |a: &&GpuAdapter| a.utilization_pct == Some(shown);
        self.adapters.iter().filter(has).any(|a| a.read == GpuRead::Held) && !self.adapters.iter().filter(has).any(|a| a.read != GpuRead::Held)
    }
}

/// How this sample's figures of one GPU came about (#243). A GPU that may power down (the
/// discrete GPU of a hybrid laptop) is not woken to be read: TMOP reads it seldom while it is
/// idle and not at all while it sleeps. Which figures are held is part of it, so each place marks
/// only those (rule 44).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuRead {
    /// Read this sample.
    #[default]
    Now,
    /// Its temperatures are their last reading; utilisation, memory, power and clock are read
    /// now. Windows asks an idle laptop GPU for its temperature again only after
    /// [`common::WDDM_TEMP_HOLD`]; Linux reads the hwmon chip of a GPU that may power down only
    /// now and then. Marked on the temperatures only.
    HeldTemps,
    /// Every figure is its last reading, taken while it was idle: Linux reads such a GPU every
    /// [`procfs::SLEEPY_GPU_PERIOD`]. Marked on each figure shown.
    Held,
    /// Powered down and not woken to be read: no utilisation, memory in use, temperature, power
    /// or clock this sample (no reading, never 0); its name and sizes stay.
    Asleep,
}

impl GpuRead {
    /// The one line the GPU card shows about it; `None` for a GPU read now.
    pub fn note(self) -> Option<&'static str> {
        match self {
            GpuRead::Now => None,
            GpuRead::HeldTemps => Some("Idle, so its temperature is read only now and then: the temperature is its last reading."),
            GpuRead::Held => Some("Idle, so it is read only now and then and can power down: its figures are its last reading."),
            GpuRead::Asleep => Some("Asleep: TMOP does not wake it to read it, so it has no reading now."),
        }
    }

    /// Whether its temperatures are a held reading.
    pub fn temps_held(self) -> bool {
        matches!(self, GpuRead::HeldTemps | GpuRead::Held)
    }
}

/// One GPU. A figure its source does not report is `None`, never 0.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuAdapter {
    /// Stable across samples (Windows: the LUID).
    pub id: String,
    pub name: String,
    /// Busiest engine type (%); `None` without a reading (no engine counters this sample, asleep).
    /// An adapter no process uses while the others' counters are read is a measured 0.
    pub utilization_pct: Option<f32>,
    /// (engine type, %).
    pub engines: Vec<(String, f32)>,
    pub dedicated_used: Option<u64>,
    pub dedicated_total: Option<u64>,
    /// System memory this GPU uses; with [`GpuAdapter::unified`] the unified memory it has in use.
    pub shared_used: Option<u64>,
    /// System memory this GPU may use (Windows: DXGI's shared system memory, amdgpu: GTT).
    pub shared_total: Option<u64>,
    /// Its memory is the system's unified memory (Apple Silicon): no dedicated memory exists, and
    /// [`GpuAdapter::shared_used`] is what it has in use, shown as "Unified memory" (rule 43).
    pub unified: bool,
    /// The GPU temperature ([`GpuTempKind::Gpu`] of [`GpuAdapter::temps`]), kept for readers that
    /// want the one figure.
    pub temperature_c: Option<f32>,
    /// Each temperature a source reports for this GPU, one per kind; none is a 0 °C placeholder.
    pub temps: Vec<GpuTemp>,
    pub power_w: Option<f32>,
    pub clock_mhz: Option<u32>,
    /// Its figures cover only the processes TMOP could read ([`GpuSample::note`] says so).
    pub partial: bool,
    /// Read now, a held reading or asleep (rule 44).
    pub read: GpuRead,
}

/// As [`GpuSample`]'s: measured.
impl GpuAdapter {
    pub fn utilization(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.utilization_pct)
    }

    pub fn power(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.power_w)
    }

    /// The GPU clock; a clock of 0 is none.
    pub fn clock(&self) -> reading::Reading<u32> {
        reading::Reading::measured(self.clock_mhz.filter(|m| *m > 0))
    }

    /// The GPU's main temperature.
    pub fn temperature(&self) -> reading::Reading<f32> {
        reading::Reading::measured(self.temperature_c)
    }

    /// Whether it ever has dedicated memory to show: not with unified memory (rule 43).
    pub fn has_dedicated(&self) -> bool {
        !self.unified
    }
    /// The reading of `kind`, when a source reports one.
    pub fn temp(&self, kind: GpuTempKind) -> Option<&GpuTemp> {
        self.temps.iter().find(|t| t.kind == kind)
    }

    /// Sets the reading of `kind` unless one is already there: sources are offered best first.
    pub fn offer_temp(&mut self, kind: GpuTempKind, c: f32, source: &'static str) {
        if self.temp(kind).is_none() && c.is_finite() {
            self.temps.push(GpuTemp { kind, c, source });
            self.temps.sort_by_key(|t| t.kind);
            if kind == GpuTempKind::Gpu {
                self.temperature_c = Some(c);
            }
        }
    }
}

/// What a GPU temperature reading measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuTempKind {
    /// The GPU's main sensor: what the driver reports as the GPU temperature (amdgpu "edge",
    /// NVML's GPU die sensor, WDDM's main sensor).
    Gpu,
    /// The hottest point of the die (AMD "junction", HWiNFO "GPU Hot Spot Temperature").
    HotSpot,
    /// The graphics memory (amdgpu "mem", Intel xe "vram", HWiNFO "GPU Memory Temperature").
    Memory,
    /// The graphics memory's junction (HWiNFO "GPU Memory Junction Temperature", GDDR6X).
    MemoryJunction,
}

impl GpuTempKind {
    pub fn label(self) -> &'static str {
        match self {
            GpuTempKind::Gpu => "GPU",
            GpuTempKind::HotSpot => "Hot spot",
            GpuTempKind::Memory => "Memory",
            GpuTempKind::MemoryJunction => "Memory junction",
        }
    }
}

/// One temperature of one GPU: what it measures, °C, and where it came from ("WDDM", "NVML",
/// "HWiNFO", "hwmon amdgpu").
#[derive(Clone, Debug, PartialEq)]
pub struct GpuTemp {
    pub kind: GpuTempKind,
    pub c: f32,
    pub source: &'static str,
}

/// One process on one GPU.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuProcessUsage {
    pub pid: u32,
    /// [`GpuAdapter::id`].
    pub gpu_id: String,
    /// Busiest engine type: engines run side by side, so they are not added up.
    pub utilization_pct: f32,
    /// (engine type, %), busiest first.
    pub engines: Vec<(String, f32)>,
    pub dedicated: Option<u64>,
    pub shared: Option<u64>,
}

static GPU_DETAIL: AtomicBool = AtomicBool::new(false);

/// Asks the sampler for what only the separated GPUs and the activity view show: per-process
/// memory counters and NVIDIA sensors. Off by default, as opening NVML keeps a hybrid laptop's
/// discrete GPU powered.
pub fn set_gpu_detail(on: bool) {
    GPU_DETAIL.store(on, Ordering::Relaxed);
}

pub fn gpu_detail() -> bool {
    GPU_DETAIL.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub struct ThermalSample {
    /// (zone name, °C)
    pub zones: Vec<(String, f32)>,
    /// CPU temperature (PawnIO or HWiNFO shared memory on Windows, hwmon on Linux): (reading label, °C).
    pub cpu: Option<(String, f32)>,
    /// Where [`ThermalSample::cpu`] comes from: "PawnIO", "HWiNFO", "hwmon k10temp".
    pub cpu_source: Option<String>,
    /// The GPUs' temperatures ([`GpuAdapter::temps`]).
    pub gpu: Vec<GpuThermal>,
    /// Which sources were checked, e.g. "ACPI: no zones · HWiNFO: not running".
    pub sources: String,
}

/// One GPU temperature in the thermal sample.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuThermal {
    /// "<GPU name> · <reading> (<source>)", for a list of all readings.
    pub label: String,
    pub kind: GpuTempKind,
    pub c: f32,
    pub source: &'static str,
    /// The GPU's last reading, not one of this sample ([`GpuRead::HeldTemps`], [`GpuRead::Held`]):
    /// marked where it is shown (rule 44).
    pub held: bool,
}

/// The reading behind [`ThermalSample::max_c`]: what it is ("CPU", "GPU" or the zone's name),
/// °C and its source ("PawnIO", "WDDM", "ACPI zone" ...).
#[derive(Clone, Debug, PartialEq)]
pub struct Hottest {
    pub what: String,
    pub c: f32,
    pub source: String,
    /// A held GPU temperature ([`GpuThermal::held`]): marked where it is shown (rule 44).
    pub held: bool,
}

impl ThermalSample {
    /// The hottest of the CPU, board and GPU-core readings: the Thermals headline, its history,
    /// the popout tile, the recorder and the temperature alert. A GPU's hot spot and memory
    /// readings are left out: they run well above the core in normal use (a GDDR6X memory
    /// junction near 90-100 °C), so they would set off a limit meant for a part that is too hot.
    pub fn max_c(&self) -> Option<f32> {
        self.hottest().map(|h| h.c)
    }

    /// What [`ThermalSample::max_c`] is, named.
    pub fn hottest(&self) -> Option<Hottest> {
        self.hottest_of(true)
    }

    /// The hottest reading taken this sample, a held GPU temperature (its last reading, rule 44)
    /// left out: the temperature alert's input. A held reading is not new evidence: repeated, it
    /// would hold an alert up (or set one off) on an idle GPU that has been cooling since.
    pub fn hottest_now(&self) -> Option<Hottest> {
        self.hottest_of(false)
    }

    fn hottest_of(&self, with_held: bool) -> Option<Hottest> {
        let cpu = self.cpu.iter().map(|c| ("CPU".to_string(), c.1, self.cpu_source.clone().unwrap_or_else(|| SOURCES.sensor.to_string()), false));
        let gpu = self.gpu.iter().filter(|g| g.kind == GpuTempKind::Gpu && (with_held || !g.held)).map(|g| ("GPU".to_string(), g.c, g.source.to_string(), g.held));
        let zones = self.zones.iter().map(|z| (z.0.clone(), z.1, SOURCES.sensor.to_string(), false));
        // The first of equals: CPU, then GPU, then the zones.
        cpu.chain(gpu).chain(zones).fold(None::<Hottest>, |best, (what, c, source, held)| match best {
            Some(b) if b.c >= c => Some(b),
            _ => Some(Hottest { what, c, source, held }),
        })
    }

    /// The hottest reading of the CPU and the board (thermal zones, other hwmon chips), GPUs left
    /// out: what a CPU readout falls back to when there is no CPU temperature.
    pub fn board_max_c(&self) -> Option<f32> {
        self.zones.iter().map(|z| z.1).chain(self.cpu.as_ref().map(|c| c.1)).fold(None, |m, v| Some(m.map_or(v, |m: f32| m.max(v))))
    }
}

/// Windows' hint where no temperature source is available (see [`Sources::thermal_hint`]).
pub const WINDOWS_THERMAL_HINT: &str =
    "For CPU temperature, see PawnIO in Settings \u{2192} General, or HWiNFO's Shared Memory Support";

/// How the UI names a backend's sources and gaps; each backend exports one as `SOURCES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sources {
    /// Disk card subtitle.
    pub disk: &'static str,
    /// Network card subtitle.
    pub network: &'static str,
    /// GPU card subtitle.
    pub gpu: &'static str,
    /// GPU card note when no GPU reading exists.
    pub no_gpu: &'static str,
    /// Thermal card subtitle while the snapshot names no sources.
    pub thermal: &'static str,
    /// What to do when no temperature is available (no trailing period).
    pub thermal_hint: &'static str,
    /// Short name of the sensor behind the hottest reading (popout).
    pub sensor: &'static str,
    /// What `Snapshot::handle_count` counts: "Handles" or "Open files".
    pub handles: &'static str,
    /// What [`MemorySample::hard_faults`] counts; `None` where the backend has no such counter
    /// (the UI then shows no hard-fault graph).
    pub hard_faults: Option<faults::FaultSource>,
}

/// What this machine's metrics backend reports; [`crate::platform::Caps::get`] narrows its
/// constant `clocks` and `thermal` flags with it once at start-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Clock speeds (a base or a current clock).
    pub clocks: bool,
    /// A temperature source, or at least one worth a hint.
    pub thermal: bool,
}

/// Pure CPU clock conversions.
pub mod clock {
    /// MHz from a `% Processor Performance` reading (share of base clock; above 100 while boosting).
    pub fn perf_mhz(base_mhz: u32, pct: f64) -> Option<u32> {
        if base_mhz == 0 || !pct.is_finite() || pct <= 0.0 {
            return None;
        }
        Some((base_mhz as f64 * pct.min(1000.0) / 100.0).round() as u32)
    }

    /// The multiplier for `% Processor Performance`: registry base, else PDH Processor Frequency,
    /// else MhzLimit (when 0 < limit <= max), else MaxMhz. When registry and PDH disagree by
    /// more than 10 % the smaller wins.
    pub fn clock_base(reg_mhz: Option<u32>, pdh_freq: Option<u32>, limit: Option<u32>, max: Option<u32>) -> Option<u32> {
        let reg = reg_mhz.filter(|m| *m > 0);
        let pdh = pdh_freq.filter(|m| *m > 0);
        match (reg, pdh) {
            (Some(a), Some(b)) => {
                let (lo, hi) = (a.min(b), a.max(b));
                Some(if hi as f64 > lo as f64 * 1.1 { lo } else { a })
            }
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => limit.filter(|l| *l > 0 && max.is_none_or(|m| *l <= m)).or(max.filter(|m| *m > 0)),
        }
    }

    /// Live MHz = base * pct / 100 (pct clamped to 10x). None without a base or a positive pct.
    pub fn clock_mhz(base: Option<u32>, pct: Option<f64>) -> Option<u32> {
        perf_mhz(base?, pct?)
    }

    /// Meter ceiling: the boost clock when known (above base), otherwise base * 1.25.
    pub fn clock_ceiling(base: Option<u32>, boost: Option<u32>) -> Option<f32> {
        let b = base.filter(|b| *b > 0)?;
        Some(match boost {
            Some(x) if x > b => x as f32,
            _ => b as f32 * 1.25,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub seq: u64,
    pub cpu: CpuSample,
    pub memory: MemorySample,
    pub disk: DiskSample,
    pub network: NetworkSample,
    pub gpu: GpuSample,
    pub thermal: ThermalSample,
    /// Time since boot, and the system's process and thread counts; `None` without a reading (the
    /// placeholder before the first sample, a read that failed), never 0 (#243, rule 51).
    pub uptime: Option<Duration>,
    pub process_count: Option<usize>,
    pub thread_count: Option<usize>,
    /// Open handles (Windows) or open files; None when the OS has no system-wide count.
    pub handle_count: Option<usize>,
    pub errors: Vec<String>,
    /// When the sampler took this sample, in seconds since it started, on the clock the rates
    /// are timed by (`Instant`: on Linux and macOS it stops while the machine sleeps). A rate
    /// times a span of this clock is the amount moved; times a span of the history's sample
    /// times it is not, once a sleep lies between (#250). 0 outside the sampler.
    pub rate_secs: f64,
}

impl Snapshot {
    /// Whether this sample has any disk figure ([`DiskSample::known`]). The placeholder before
    /// the first sample has none, as it has no CPU share.
    pub fn disk_known(&self) -> bool {
        self.disk.known()
    }

    /// Whether this sample has a network rate ([`NetworkSample::known`]).
    pub fn net_known(&self) -> bool {
        self.network.known()
    }

    /// Rounds the rates the history keeps as `f32` (network and disk throughput) to that
    /// precision, so a figure printed from the snapshot is the number its graph draws and its
    /// hover readout prints (#242, rule 31 in [`crate::ui::graph_map`]). A rate on the edge between
    /// two printed figures could otherwise read "197 B/s" in a card and "198 B/s" under the
    /// pointer at the same sample. Seven significant digits stay.
    pub fn round_rates_as_stored(&mut self) {
        // No reading stays none (#243).
        let round = |v: &mut Option<f64>| *v = v.map(|v| v as f32 as f64);
        for v in [&mut self.network.rx_bps, &mut self.network.tx_bps, &mut self.disk.read_bps, &mut self.disk.write_bps] {
            round(v);
        }
        for d in &mut self.disk.drives {
            round(&mut d.read_bps);
            round(&mut d.write_bps);
        }
    }
}

/// Ring buffer of recent values for graphs.
#[derive(Clone, Debug)]
pub struct Series {
    pub values: VecDeque<f32>,
    pub capacity: usize,
    /// Total number of values ever pushed. The newest value has absolute index `pushed - 1`;
    /// graphs anchor their time grid to it so grid lines don't flicker as samples arrive.
    pub pushed: u64,
}

impl Series {
    pub fn new(capacity: usize) -> Self {
        Self { values: VecDeque::with_capacity(capacity), capacity: capacity.max(2), pushed: 0 }
    }
    pub fn push(&mut self, v: f32) {
        if self.values.len() == self.capacity {
            self.values.pop_front();
        }
        self.values.push_back(v);
        self.pushed += 1;
    }
    pub fn last(&self) -> f32 {
        self.values.back().copied().unwrap_or(0.0)
    }
    pub fn max(&self) -> f32 {
        self.values.iter().copied().fold(0.0, f32::max)
    }
    pub fn resize(&mut self, capacity: usize) {
        self.capacity = capacity.max(2);
        while self.values.len() > self.capacity {
            self.values.pop_front();
        }
    }
}

/// The history of one disk.
#[derive(Clone, Debug)]
pub struct DiskSeries {
    pub active: Series,
    pub read: Series,
    pub write: Series,
}

#[derive(Clone, Debug)]
pub struct History {
    pub cpu: Series,
    pub kernel: Series,
    pub per_core: Vec<Series>,
    pub per_core_kernel: Vec<Series>,
    pub memory: Series,
    pub disk: Series,
    pub disk_read: Series,
    pub disk_write: Series,
    /// Active time and rates of each disk, keyed by [`DiskDrive::id`].
    pub disk_drives: Vec<(String, DiskSeries)>,
    pub net_rx: Series,
    pub net_tx: Series,
    pub gpu: Series,
    /// Utilisation of each GPU, keyed by [`GpuAdapter::id`].
    pub gpu_adapters: Vec<(String, Series)>,
    pub thermal: Series,
    /// Average core clock in MHz, read live; NaN for a sample without one (rule 38), never the
    /// base clock and never 0.
    pub clock: Series,
    /// Fastest core clock in MHz; NaN where the sample has no per-core clocks.
    pub clock_max: Series,
    /// Used physical memory in bytes.
    pub memory_bytes: Series,
    /// CPU package power in watts (#216); a sample without a reading is NaN, a gap.
    pub cpu_power: Series,
    /// Hard faults per second ([`MemorySample::hard_faults`]); NaN for a sample without a rate.
    pub hard_faults: Series,
    /// When each sample was taken, oldest first (#201). Every series above is pushed once per
    /// sample, so the newest value of each lines up with the newest stamp, the one before with
    /// the stamp before, and so on; a series that started later is just shorter.
    pub times: VecDeque<Stamp>,
    /// The sampling interval of the newest sample taken while not paused, in seconds (0 before
    /// the first). Graphs count their px-per-update scale in it.
    pub step: f32,
    /// The interval in force at the newest sample (`None`: paused).
    last_interval: Option<Duration>,
    /// A GPU was listed or read in some sample of this session ([`History::gpu_shown`]).
    gpu_seen: bool,
}

/// When a sample of a [`History`] was taken: seconds on the sampler's monotonic clock, and
/// whether a gap (pause, sleep, a stalled sampler) lies between it and the sample before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub t: f64,
    pub gap: bool,
}

/// Slack on top of twice the interval before a pause between samples counts as a gap: a busy
/// machine can delay a sample by a few hundred ms without breaking the trace.
const GAP_MARGIN: f64 = 0.25;

/// Whether `dt` seconds between two samples is a gap rather than the sampling rate: more than
/// twice the slower of the intervals in force at the two samples (plus [`GAP_MARGIN`]). After a
/// change of interval the slower one is what the time between them may legitimately be; two
/// samples taken while paused (refreshes) always have a gap between them.
pub fn is_gap(dt: f64, before: Option<Duration>, now: Option<Duration>) -> bool {
    // `None` orders below any `Some`: the slower interval of those known.
    match before.max(now) {
        Some(iv) => dt > 2.0 * iv.as_secs_f64() + GAP_MARGIN,
        None => true,
    }
}

/// Where the samples of a [`History`] sit in time, for graphs (#201). Ages are counted back
/// from the newest sample, in seconds or in updates of [`History::step`] seconds (fractional),
/// the unit graph scales use. Evenly spaced samples have ages 0, 1, 2, ... updates.
#[derive(Clone, Copy, Debug)]
pub struct Clock<'a> {
    times: &'a VecDeque<Stamp>,
    step: f64,
    /// `1 / step`, so placing a point costs a multiplication.
    per_sec: f64,
}

impl<'a> Clock<'a> {
    /// A clock over `times` counting updates of `step` seconds; `None` without either.
    pub fn new(times: &'a VecDeque<Stamp>, step: f32) -> Option<Self> {
        (step > 0.0 && !times.is_empty()).then(|| Self { times, step: step as f64, per_sec: 1.0 / step as f64 })
    }

    /// Whether a series of `n` values pushed along with these stamps can be placed by them. A
    /// series filled some other way (a preview) can be longer and keeps the evenly spaced layout.
    pub fn covers(&self, n: usize) -> bool {
        n <= self.times.len()
    }

    /// Seconds per update.
    pub fn step(&self) -> f32 {
        self.step as f32
    }

    fn newest(&self) -> f64 {
        self.times.back().map_or(0.0, |s| s.t)
    }

    /// Seconds from the sample `age` samples back to the newest one (the oldest beyond).
    pub fn secs(&self, age: usize) -> f64 {
        let i = self.times.len().saturating_sub(1 + age);
        self.newest() - self.times.get(i).map_or(0.0, |s| s.t)
    }

    /// The same in updates.
    pub fn age(&self, age: usize) -> f32 {
        (self.secs(age) * self.per_sec) as f32
    }

    /// Newest first: each sample's age in updates, and whether a gap lies between it and the
    /// next older sample (where the trace breaks).
    pub fn ages(&self) -> impl Iterator<Item = (f32, bool)> + 'a {
        let (newest, per_sec) = (self.newest(), self.per_sec);
        self.times.iter().rev().map(move |s| (((newest - s.t) * per_sec) as f32, s.gap))
    }

    /// Index of the stamp at or before which a time `u` updates before the newest falls.
    fn split(&self, u: f32) -> usize {
        let target = self.newest() - u as f64 * self.step;
        self.times.partition_point(|s| s.t < target)
    }

    /// The sample (age in samples) of a series of `n` values nearest to `u` updates before the
    /// newest; `None` more than half an update beyond its oldest, as an evenly spaced graph has
    /// no sample there either.
    pub fn nearest(&self, u: f32, n: usize) -> Option<usize> {
        let n = n.min(self.times.len());
        if n == 0 || u >= self.age(n - 1) + 0.5 {
            return None;
        }
        let len = self.times.len();
        let first = len - n;
        let i = self.split(u).clamp(first, len - 1);
        let target = self.newest() - u as f64 * self.step;
        // The older neighbour wins a tie, as `round` sends x.5 to the older sample.
        let i = if i > first && target - self.times[i - 1].t <= self.times[i].t - target { i - 1 } else { i };
        Some(len - 1 - i)
    }

    /// Seconds a graph of `n` values `window` updates wide shows: from the oldest of its samples
    /// inside the window to the newest.
    pub fn span(&self, n: usize, window: f32) -> f64 {
        let n = n.min(self.times.len());
        if n == 0 {
            return 0.0;
        }
        let len = self.times.len();
        // A sample right on the edge counts, as with whole updates.
        let i = self.split(window + 1e-3).clamp(len - n, len - 1);
        self.newest() - self.times[i].t
    }
}

/// When the samples of rings the UI keeps itself were taken (per-process trends, top CPU
/// consumers; #208). Such rings are all extended on the same frame, once per sample of the
/// [`History`] while their page is drawn, so one ring of stamps serves all of them: the newest
/// value of each lines up with the newest stamp, and a ring that started later is just shorter,
/// as with the history's own series.
#[derive(Clone, Debug, Default)]
pub struct SampleStamps {
    times: VecDeque<Stamp>,
    capacity: usize,
    /// The snapshot generation of the newest stamp (0: none yet).
    seq: u64,
    /// The history's [`History::step`] at the newest stamp.
    step: f32,
}

impl SampleStamps {
    pub fn new(capacity: usize) -> Self {
        Self { times: VecDeque::with_capacity(capacity), capacity: capacity.max(2), seq: 0, step: 0.0 }
    }

    /// Takes the newest sample of `hist`, snapshot generation `seq`, as the next sample of the
    /// rings, keeping the newest `capacity` stamps as [`Series::resize`] and [`Series::push`] keep
    /// values; the caller then extends each ring by one value. False when `seq` was taken already.
    /// A sample that does not follow the one taken before (the page was not drawn, the window was
    /// hidden) comes after a gap when the history has one in between, or when the time since the
    /// one taken before is more than a late sample may be ([`is_gap`]). A frame that came too
    /// late for one sample (a busy machine at a fast rate) skips it without breaking the trace.
    pub fn take(&mut self, hist: &History, seq: u64, capacity: usize) -> bool {
        if seq == self.seq {
            return false;
        }
        self.resize(capacity);
        let follows = self.seq != 0 && seq == self.seq.wrapping_add(1);
        self.seq = seq;
        let Some(s) = hist.times.back() else {
            // No stamp to go by (a history filled without times): the rings keep the evenly
            // spaced layout until these stamps cover them again.
            self.times.clear();
            return true;
        };
        let gap = match self.times.back() {
            None => false,
            Some(b) if s.t <= b.t => true,
            Some(_) if follows => s.gap,
            Some(b) => {
                let iv = |step: f32| (step > 0.0).then(|| Duration::from_secs_f32(step));
                hist.times.iter().rev().take_while(|h| h.t > b.t).any(|h| h.gap) || is_gap(s.t - b.t, iv(self.step), iv(hist.step))
            }
        };
        if self.times.len() >= self.capacity {
            self.times.pop_front();
        }
        self.times.push_back(Stamp { t: s.t, gap: gap && !self.times.is_empty() });
        self.step = hist.step;
        true
    }

    fn resize(&mut self, capacity: usize) {
        self.capacity = capacity.max(2);
        while self.times.len() > self.capacity {
            self.times.pop_front();
        }
    }

    /// Where the samples sit in time; `None` before a sample taken at an interval.
    pub fn clock(&self) -> Option<Clock<'_>> {
        Clock::new(&self.times, self.step)
    }
}

impl History {
    pub fn new(capacity: usize) -> Self {
        let s = || Series::new(capacity);
        Self {
            cpu: s(),
            kernel: s(),
            per_core: Vec::new(),
            per_core_kernel: Vec::new(),
            memory: s(),
            disk: s(),
            disk_read: s(),
            disk_write: s(),
            disk_drives: Vec::new(),
            net_rx: s(),
            net_tx: s(),
            gpu: s(),
            gpu_adapters: Vec::new(),
            thermal: s(),
            clock: s(),
            clock_max: s(),
            memory_bytes: s(),
            cpu_power: s(),
            hard_faults: s(),
            times: VecDeque::with_capacity(capacity),
            step: 0.0,
            last_interval: None,
            gpu_seen: false,
        }
    }

    /// Whether the pages show a GPU (#243, rule 42): before the first sample, as the sources have
    /// not answered yet (so a GPU card never pops in a moment after the start), and from the
    /// first sample that lists or reads a GPU on, for the rest of the session (so a GPU that goes
    /// away for a while, a driver reset or an eGPU unplugged, or a sample without a reading never
    /// hides the panels). Only a machine whose first samples list no GPU shows none.
    pub fn gpu_shown(&self) -> bool {
        self.times.is_empty() || self.gpu_seen
    }

    pub fn capacity(&self) -> usize {
        self.cpu.capacity
    }

    /// Where the samples sit in time; `None` before the first sample taken at an interval.
    pub fn sample_clock(&self) -> Option<Clock<'_>> {
        Clock::new(&self.times, self.step)
    }

    /// Adds a sample one second after the previous one (tests and previews).
    pub fn push(&mut self, snap: &Snapshot) {
        let t = self.times.back().map_or(0.0, |s| s.t + 1.0);
        self.push_at(snap, t, Some(Duration::from_secs(1)));
    }

    /// Adds a sample taken at `t` seconds (a monotonic clock) while sampling every `interval`
    /// (`None`: paused, a refresh).
    pub fn push_at(&mut self, snap: &Snapshot, t: f64, interval: Option<Duration>) {
        let gap = self.times.back().is_some_and(|b| is_gap(t - b.t, self.last_interval, interval));
        self.push_values(snap);
        if self.times.len() >= self.capacity() {
            self.times.pop_front();
        }
        self.times.push_back(Stamp { t, gap });
        self.last_interval = interval;
        if let Some(iv) = interval {
            self.step = iv.as_secs_f32();
        }
    }

    fn push_values(&mut self, snap: &Snapshot) {
        let cap = self.capacity();
        // A sample without a CPU share is a gap (NaN), not 0 % (#243).
        self.cpu.push(snap.cpu.total().graph());
        self.kernel.push(snap.cpu.kernel().graph());
        if self.per_core.len() != snap.cpu.per_core_pct.len() {
            self.per_core = (0..snap.cpu.per_core_pct.len()).map(|_| Series::new(cap)).collect();
        }
        for (i, s) in self.per_core.iter_mut().enumerate() {
            s.push(snap.cpu.core(i).graph());
        }
        if self.per_core_kernel.len() != snap.cpu.per_core_kernel_pct.len() {
            self.per_core_kernel = (0..snap.cpu.per_core_kernel_pct.len()).map(|_| Series::new(cap)).collect();
        }
        for (i, s) in self.per_core_kernel.iter_mut().enumerate() {
            s.push(snap.cpu.core_kernel(i).graph());
        }
        self.memory.push(snap.memory.used().graph());
        // Disk and network without a reading are gaps (NaN), not 0 (#243, rule 39).
        self.disk.push(snap.disk.active().graph());
        self.disk_read.push(snap.disk.read().graph());
        self.disk_write.push(snap.disk.write().graph());
        // A disk that is unplugged keeps its history for when it returns; while it is gone it has
        // no reading, a gap.
        for d in &snap.disk.drives {
            if !self.disk_drives.iter().any(|(id, _)| *id == d.id) {
                self.disk_drives.push((d.id.clone(), DiskSeries { active: Series::new(cap), read: Series::new(cap), write: Series::new(cap) }));
            }
        }
        for (id, s) in &mut self.disk_drives {
            let d = snap.disk.drives.iter().find(|d| d.id == *id);
            s.active.push(d.map_or(f32::NAN, |d| d.active().graph()));
            s.read.push(d.map_or(f32::NAN, |d| d.read().graph()));
            s.write.push(d.map_or(f32::NAN, |d| d.write().graph()));
        }
        self.net_rx.push(snap.network.rx().graph());
        self.net_tx.push(snap.network.tx().graph());
        // No GPU reading is a gap (NaN), not 0 % (#243, rule 42).
        self.gpu.push(snap.gpu.utilization().graph());
        self.gpu_seen |= snap.gpu.present();
        // A GPU that vanishes (eGPU, driver reset) keeps its history for when it returns; while it
        // is gone or asleep it has no reading, a gap.
        for a in &snap.gpu.adapters {
            if !self.gpu_adapters.iter().any(|(id, _)| *id == a.id) {
                self.gpu_adapters.push((a.id.clone(), Series::new(cap)));
            }
        }
        for (id, s) in &mut self.gpu_adapters {
            s.push(snap.gpu.adapters.iter().find(|a| a.id == *id).map_or(f32::NAN, |a| a.utilization().graph()));
        }
        // No reading is a gap (NaN), not 0 °C: graphs leave it out and the readout says so.
        self.thermal.push(snap.thermal.max_c().unwrap_or(f32::NAN));
        // No live clock is a gap, never the base clock and never 0 (rule 38).
        self.clock.push(snap.cpu.clock().graph());
        self.clock_max.push(snap.cpu.fastest_core().graph());
        self.memory_bytes.push(snap.memory.in_use().graph());
        self.cpu_power.push(snap.cpu.power.as_ref().map_or(f32::NAN, |p| p.watts));
        // No rate (the first sample, a reset) is a gap, not 0 and not a jump.
        self.hard_faults.push(snap.memory.hard_faults.unwrap_or(f32::NAN));
    }

    /// Whether the CPU package power was read at least once in the history: the power card shows
    /// only then.
    pub fn has_cpu_power(&self) -> bool {
        self.cpu_power.values.iter().any(|w| w.is_finite())
    }

    pub fn resize(&mut self, capacity: usize) {
        for s in [
            &mut self.cpu,
            &mut self.kernel,
            &mut self.memory,
            &mut self.disk,
            &mut self.disk_read,
            &mut self.disk_write,
            &mut self.net_rx,
            &mut self.net_tx,
            &mut self.gpu,
            &mut self.thermal,
            &mut self.clock,
            &mut self.clock_max,
            &mut self.memory_bytes,
            &mut self.cpu_power,
            &mut self.hard_faults,
        ] {
            s.resize(capacity);
        }
        for s in self.per_core.iter_mut().chain(self.per_core_kernel.iter_mut()).chain(self.gpu_adapters.iter_mut().map(|(_, s)| s)) {
            s.resize(capacity);
        }
        for (_, d) in &mut self.disk_drives {
            for s in [&mut d.active, &mut d.read, &mut d.write] {
                s.resize(capacity);
            }
        }
        while self.times.len() > self.cpu.capacity {
            self.times.pop_front();
        }
    }

    /// The history of disk `id`.
    pub fn disk_drive(&self, id: &str) -> Option<&DiskSeries> {
        self.disk_drives.iter().find(|(i, _)| i == id).map(|(_, s)| s)
    }

    /// The utilisation history of GPU `id`.
    pub fn gpu_adapter(&self, id: &str) -> Option<&Series> {
        self.gpu_adapters.iter().find(|(i, _)| i == id).map(|(_, s)| s)
    }
}

/// History length in samples. Design choice: `graphHistoryMultiplier` (default 15)
/// times 64. With compressed graph time the live quarter of a graph holds 1x and the
/// older quarters 2x, 4x and 8x history, so 15x the live window is what a wide graph
/// can show; 64 samples per unit covers 1024 px of live area at 16 px per update.
pub fn history_capacity(multiplier: u32) -> usize {
    (multiplier.clamp(1, 240) as usize) * 64
}

/// State shared between the sampler thread and the UI. Readers clone the `Arc`s (cheap);
/// the sampler replaces them, so a frame never copies the history or the process list.
pub struct Shared {
    pub latest: Arc<Snapshot>,
    pub history: Arc<History>,
    pub processes: Arc<Vec<ProcessRow>>,
}

pub struct Sampler {
    pub shared: Arc<Mutex<Shared>>,
    interval_ms: Arc<AtomicU64>,
    refresh_now: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
}

/// Wakes the sampler thread before its next sample is due: a refresh, a new interval, the end
/// (#194). The thread sleeps until then instead of looking every 25 ms.
#[derive(Default)]
struct Wake {
    lock: Mutex<()>,
    cv: Condvar,
}

impl Wake {
    /// Call after changing what the sleeper checks: taking the lock first means a sleeper that
    /// checked before the change is already waiting, so the notification cannot be lost.
    fn notify(&self) {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cv.notify_all();
    }

    /// Sleeps up to `wait`, or until [`Wake::notify`]; returns at once when `ready()` already
    /// holds (checked under the lock).
    fn sleep(&self, wait: Duration, ready: impl Fn() -> bool) {
        let held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if ready() {
            return;
        }
        let _ = self.cv.wait_timeout(held, wait);
    }
}

/// The span the second sample at start-up is taken after the first, at most: the Fast mode's
/// interval, the shortest the rates (CPU share from tick counters, network and disk from byte
/// counters) are measured over anyway. Its stamps (0 and 0.25 s) are no gap at any interval.
const SECOND_SAMPLE_AFTER: Duration = Duration::from_millis(250);

/// What the sampler does next ([`next_sample`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// Take a sample now.
    Now,
    /// Sleep this long (or until woken), then look again.
    In(Duration),
    /// Paused: sleep until woken (a refresh, a new interval, the end).
    WhenWoken,
}

/// When the next sample is due (#253). `interval_ms`: the interval in force (0: paused);
/// `taken`: samples taken so far; `since_last`: the time since the last one (`None` before the
/// first); `refresh`: a refresh was asked for (the caller takes the request, so it is not left
/// over for the next look).
///
/// The first sample is taken at once, the second [`SECOND_SAMPLE_AFTER`] after it (or one
/// interval, when that is shorter): the CPU, disk and network rates need two samples, and this
/// shows them about a quarter of a second after start instead of a whole interval (5 s when
/// started hidden), over a span long enough to measure. Then one per interval.
fn next_sample(interval_ms: u64, taken: u64, since_last: Option<Duration>, refresh: bool) -> Next {
    let Some(since_last) = since_last.filter(|_| taken > 0 && !refresh) else {
        return Next::Now;
    };
    if interval_ms == 0 {
        return Next::WhenWoken;
    }
    let interval = Duration::from_millis(interval_ms);
    let step = if taken == 1 { interval.min(SECOND_SAMPLE_AFTER) } else { interval };
    match step.checked_sub(since_last) {
        Some(wait) if !wait.is_zero() => Next::In(wait),
        _ => Next::Now,
    }
}

/// [`next_sample`] with the refresh request taken from `refresh` in the same step, whether or
/// not the interval already makes a sample due. Testing "due" first and taking the request only
/// when not (a `||`) left the start-up request pending, and a second sample came about 12 ms
/// after the first, a rate over a span too short to measure (#253).
fn take_next(refresh: &AtomicBool, interval_ms: u64, taken: u64, since_last: Option<Duration>) -> Next {
    let refresh = refresh.swap(false, Ordering::Relaxed);
    next_sample(interval_ms, taken, since_last, refresh)
}

/// A sample's time on the history's clock: seconds since the sampler started at `epoch`, both
/// read from [`sample_time::now`], which counts suspended time (#250).
fn sample_secs(epoch: Duration, now: Duration) -> f64 {
    now.saturating_sub(epoch).as_secs_f64()
}

/// Where the sampler's samples come from: the system's [`Collector`] and the sample clock, or
/// fixed readings and times in a test of the whole chain (#242).
pub(crate) trait Source {
    /// The time on the sample clock ([`sample_time::now`]).
    fn now(&mut self) -> Duration;
    fn collect(&mut self) -> (Snapshot, Vec<ProcessRow>);
}

/// The system, read live.
struct Live(Collector);

impl Source for Live {
    fn now(&mut self) -> Duration {
        sample_time::now()
    }
    fn collect(&mut self) -> (Snapshot, Vec<ProcessRow>) {
        self.0.collect()
    }
}

impl Sampler {
    /// Starts the background sampler. `on_sample` runs on the sampler thread after each publication
    /// (repaint hook, alerts) with the sample and the process list that were published.
    pub fn start(interval: Option<Duration>, history_len: usize, on_sample: impl Fn(&Snapshot, &[ProcessRow]) + Send + 'static) -> Self {
        Self::start_with(interval, history_len, || Live(Collector::new()), on_sample)
    }

    /// [`Sampler::start`] reading from the source `make` builds on the sampler thread.
    pub(crate) fn start_with<S: Source>(interval: Option<Duration>, history_len: usize, make: impl FnOnce() -> S + Send + 'static, on_sample: impl Fn(&Snapshot, &[ProcessRow]) + Send + 'static) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            latest: Arc::new(Snapshot::default()),
            history: Arc::new(History::new(history_len)),
            processes: Arc::new(Vec::new()),
        }));
        let interval_ms = Arc::new(AtomicU64::new(interval.map(|d| d.as_millis() as u64).unwrap_or(0)));
        let refresh_now = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Wake::default());
        {
            let shared = shared.clone();
            let interval_ms = interval_ms.clone();
            let refresh_now = refresh_now.clone();
            let stop = stop.clone();
            let wake = wake.clone();
            std::thread::Builder::new()
                .name("tmop-sampler".into())
                .spawn(move || {
                    let mut source = make();
                    // The package readings the "Power (est.)" column learns the idle level from.
                    let mut power_split = crate::process::power::PowerSplit::default();
                    // None before the first sample. Not "now minus an hour": an Instant cannot go back
                    // before the boot on some platforms, and that would panic in the first hour.
                    let mut last: Option<Instant> = None;
                    // The history's clock (#201): seconds since the thread started, on a clock
                    // that counts suspended time (#250), so a sleep is a gap of its real length.
                    // When the next sample is due stays on `Instant`, the clock the wait runs on.
                    let epoch = source.now();
                    // The rates' clock, for `Snapshot::rate_secs`.
                    let rate_epoch = Instant::now();
                    // Samples taken so far: the second one comes sooner (`next_sample`).
                    let mut count = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        let ms = interval_ms.load(Ordering::Relaxed);
                        let wait = match take_next(&refresh_now, ms, count, last.map(|t: Instant| t.elapsed())) {
                            Next::Now => None,
                            Next::In(d) => Some(d),
                            Next::WhenWoken => Some(Duration::from_secs(3600)),
                        };
                        if let Some(wait) = wait {
                            // Until the next sample is due, or a refresh, a new interval or the end.
                            let ready = || stop.load(Ordering::Relaxed) || refresh_now.load(Ordering::Relaxed) || interval_ms.load(Ordering::Relaxed) != ms;
                            wake.sleep(wait, ready);
                            continue;
                        }
                        count += 1;
                        {
                            let taken = Instant::now();
                            last = Some(taken);
                            let at = sample_secs(epoch, source.now());
                            let (mut snap, mut procs) = cost::time(cost::Part::Collect, || source.collect());
                            snap.rate_secs = taken.duration_since(rate_epoch).as_secs_f64();
                            // Invariant: CPU% normalisers divide by it.
                            snap.cpu.logical_count = snap.cpu.logical_count.max(1);
                            // Printed figures are the numbers the graphs draw (#242).
                            snap.round_rates_as_stored();
                            // The "Power (est.)" column (#226): arithmetic on this sample's figures.
                            snap.cpu.power_idle_w = power_split.attribute(&mut procs, snap.cpu.power.as_ref().map(|p| p.watts), snap.cpu.total_pct.unwrap_or(f32::NAN));
                            let (snap, procs) = (Arc::new(snap), Arc::new(procs));
                            if let Ok(mut g) = shared.lock() {
                                // Copy-on-write: clones only if a frame still holds the old one.
                                let interval = (ms > 0).then(|| Duration::from_millis(ms));
                                Arc::make_mut(&mut g.history).push_at(&snap, at, interval);
                                g.latest = snap.clone();
                                g.processes = procs.clone();
                            }
                            on_sample(&snap, &procs);
                            cost::note_sampler_cpu();
                        }
                    }
                })
                .expect("spawn sampler");
        }
        Self { shared, interval_ms, refresh_now, stop, wake }
    }

    /// Called every frame; wakes the sampler only when the interval changes.
    pub fn set_interval(&self, interval: Option<Duration>) {
        let ms = interval.map(|d| d.as_millis() as u64).unwrap_or(0);
        if self.interval_ms.swap(ms, Ordering::Relaxed) != ms {
            self.wake.notify();
        }
    }

    pub fn refresh(&self) {
        self.refresh_now.store(true, Ordering::Relaxed);
        self.wake.notify();
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When the next sample is due (#253), without a clock: the first at once, the second
    /// `min(interval, 250 ms)` after it, then one per interval; paused, only when woken; a refresh
    /// at once.
    #[test]
    fn the_sampler_sleeps_until_the_next_sample_is_due() {
        let ms = Duration::from_millis;
        assert_eq!(next_sample(1000, 0, None, false), Next::Now, "the first sample");
        assert_eq!(next_sample(0, 0, None, false), Next::Now, "the first one also when started paused");
        // The second: 250 ms after the first at every interval of 250 ms or more.
        for iv in [250, 1000, 2000, 5000] {
            assert_eq!(next_sample(iv, 1, Some(ms(0)), false), Next::In(ms(250)), "{iv} ms");
            assert_eq!(next_sample(iv, 1, Some(ms(12)), false), Next::In(ms(238)), "{iv} ms");
            assert_eq!(next_sample(iv, 1, Some(ms(250)), false), Next::Now, "{iv} ms");
        }
        assert_eq!(next_sample(100, 1, Some(ms(0)), false), Next::In(ms(100)), "a shorter interval stays itself");
        // Then the interval.
        assert_eq!(next_sample(1000, 2, Some(ms(250)), false), Next::In(ms(750)));
        assert_eq!(next_sample(5000, 2, Some(ms(250)), false), Next::In(ms(4750)), "hidden: 5 s");
        assert_eq!(next_sample(500, 7, Some(ms(120)), false), Next::In(ms(380)));
        assert_eq!(next_sample(500, 7, Some(ms(900)), false), Next::Now, "overdue");
        // Paused: no second sample on its own, only when woken.
        assert_eq!(next_sample(0, 1, Some(ms(0)), false), Next::WhenWoken);
        assert_eq!(next_sample(0, 9, Some(ms(5000)), false), Next::WhenWoken);
        // A refresh: at once, paused or not.
        assert_eq!(next_sample(0, 9, Some(ms(5)), true), Next::Now);
        assert_eq!(next_sample(1000, 9, Some(ms(5)), true), Next::Now);
    }

    /// The refresh request the sampler starts with is taken by the first sample, not left over to
    /// cause a second one at once (#253: two samples ~12 ms apart, a rate over a span too short
    /// to measure). A request made later is taken by the next look.
    #[test]
    fn the_start_up_refresh_is_not_left_over() {
        let refresh = AtomicBool::new(true);
        let ms = Duration::from_millis;
        assert_eq!(take_next(&refresh, 1000, 0, None), Next::Now, "the first sample");
        assert!(!refresh.load(Ordering::Relaxed), "the request is taken with it");
        assert_eq!(take_next(&refresh, 1000, 1, Some(ms(12))), Next::In(ms(238)), "12 ms later: not yet");
        refresh.store(true, Ordering::Relaxed);
        assert_eq!(take_next(&refresh, 1000, 3, Some(ms(12))), Next::Now, "a refresh asked for later");
        assert!(!refresh.load(Ordering::Relaxed));
        assert_eq!(take_next(&refresh, 1000, 4, Some(ms(0))), Next::In(ms(1000)));
    }

    /// A paused sampler takes its first sample and then sleeps; a refresh and a new interval wake
    /// it at once instead of after its long wait (#194).
    #[test]
    fn a_sleeping_sampler_wakes_for_a_refresh_and_a_new_interval() {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let s = Sampler::start(None, 8, move |snap, _| {
            let _ = tx.lock().map(|t| t.send(snap.seq));
        });
        let wait = Duration::from_secs(20);
        assert_eq!(rx.recv_timeout(wait), Ok(1), "the first sample");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "paused: no more");
        s.refresh();
        assert_eq!(rx.recv_timeout(wait), Ok(2), "woken by a refresh");
        s.set_interval(Some(Duration::from_millis(50)));
        assert_eq!(rx.recv_timeout(wait), Ok(3), "woken by the new interval");
        assert_eq!(rx.recv_timeout(wait), Ok(4), "and sampling at it");
        drop(s);
    }

    /// Each sample carries when it was taken on the rates' clock (#250), the clock the sampler
    /// schedules by: it moves on with every sample, and samples due at a 50 ms interval are that
    /// far apart on it.
    #[test]
    fn samples_carry_their_time_on_the_rates_clock() {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let s = Sampler::start(Some(Duration::from_millis(50)), 8, move |snap, _| {
            let _ = tx.lock().map(|t| t.send(snap.rate_secs));
        });
        let ts: Vec<f64> = (0..5).map(|_| rx.recv_timeout(Duration::from_secs(20)).expect("a sample")).collect();
        drop(s);
        assert!(ts[0] >= 0.0);
        assert!(ts.windows(2).all(|w| w[1] > w[0]), "{ts:?}");
        assert!(ts[4] - ts[0] >= 3.0 * 0.05 - 1e-6, "{ts:?}");
    }

    /// Dropping the sampler ends its thread, also while it sleeps: the thread owns the callback,
    /// so the callback's channel disconnects once the thread is gone.
    #[test]
    fn dropping_the_sampler_ends_its_thread() {
        for interval in [Some(Duration::from_millis(50)), None, Some(Duration::from_secs(3600))] {
            let (tx, rx) = std::sync::mpsc::channel::<u64>();
            let tx = Mutex::new(tx);
            let s = Sampler::start(interval, 8, move |snap, _| {
                let _ = tx.lock().map(|t| t.send(snap.seq));
            });
            assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(1), "{interval:?}: the first sample");
            drop(s);
            let gone = (0..200).any(|_| matches!(rx.recv_timeout(Duration::from_millis(100)), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)));
            assert!(gone, "{interval:?}: the thread ended");
        }
    }

    /// Regression (#242, rule 31, found by `a_rate_prints_as_its_graph_draws_it`): the history
    /// keeps rates as `f32`, the snapshot had them as `f64`. A network rate of 197.4999959 B/s
    /// printed "197 B/s" in the Performance card while its graph held 197.5 and the hover
    /// readout at that sample printed "198 B/s". The sampler now publishes the rate as stored.
    #[test]
    fn a_rate_on_the_edge_prints_as_its_graph_draws_it() {
        use crate::process::format_rate;
        let mut snap = Snapshot::default();
        let edge = 197.49999586009085;
        snap.network.rx_bps = Some(edge);
        snap.disk.drives.push(DiskDrive { read_bps: Some(edge), ..Default::default() });
        assert_eq!((format_rate(edge), format_rate(edge as f32 as f64)), ("197 B/s".into(), "198 B/s".into()), "the case");
        snap.round_rates_as_stored();
        let mut h = History::new(4);
        h.push(&snap);
        assert_eq!(snap.network.rx().text(format_rate), format_rate(h.net_rx.last() as f64));
        assert_eq!(snap.network.rx_bps, Some(h.net_rx.last() as f64));
        assert_eq!(snap.disk.drives[0].read_bps, Some(h.disk_drives[0].1.read.last() as f64));
        // No reading stays none, and is a gap in the history (rule 39).
        assert_eq!((snap.network.tx_bps, snap.disk.read_bps), (None, None));
        assert!(h.net_tx.last().is_nan() && h.disk_read.last().is_nan() && h.disk.last().is_nan());
    }

    #[test]
    fn a_gap_is_more_than_the_slower_interval_allows() {
        let (half, one, five) = (Some(Duration::from_millis(500)), Some(Duration::from_secs(1)), Some(Duration::from_secs(5)));
        assert!(!is_gap(1.0, one, one));
        assert!(!is_gap(2.2, one, one), "a late sample");
        assert!(is_gap(2.3, one, one));
        assert!(!is_gap(5.0, five, one), "back from the notification area at 5 s");
        assert!(!is_gap(1.0, half, one), "into low-power mode");
        assert!(is_gap(30.0, one, None), "a refresh after a pause");
        assert!(is_gap(30.0, None, one), "resumed after a pause");
        assert!(!is_gap(0.8, None, one), "resumed at once");
        assert!(is_gap(0.1, None, None), "two refreshes while paused");
    }

    fn stamped(cap: usize, times: &[(f64, Option<Duration>)]) -> History {
        let mut h = History::new(cap);
        for (t, iv) in times {
            h.push_at(&Snapshot::default(), *t, *iv);
        }
        h
    }

    /// No reading is a gap, not 0 W; the card shows once a reading is in the history.
    #[test]
    fn cpu_power_history_keeps_gaps() {
        let mut h = History::new(4);
        h.push(&Snapshot::default());
        assert!(!h.has_cpu_power(), "no reading yet");
        let mut s = Snapshot::default();
        s.cpu.power = Some(cpu_power::CpuPower { watts: 42.5, packages: vec![(0, 42.5)], source: cpu_power::SOURCE_WINDOWS });
        h.push(&s);
        assert!(h.has_cpu_power());
        assert!(h.cpu_power.values[0].is_nan() && h.cpu_power.last() == 42.5);
        assert_eq!(h.cpu_power.values.len(), h.times.len(), "placed by the sample times");
        h.resize(1);
        assert_eq!(h.cpu_power.values.len(), 2, "resized with the others (at least 2)");
    }

    #[test]
    fn the_history_stamps_each_sample() {
        let (one, two) = (Some(Duration::from_secs(1)), Some(Duration::from_secs(2)));
        assert!(History::new(4).sample_clock().is_none(), "no clock before the first sample");
        let h = stamped(8, &[(0.0, one), (1.0, one), (3.0, two), (5.0, two), (20.0, None), (21.0, None)]);
        assert_eq!(h.times.iter().map(|s| s.gap).collect::<Vec<_>>(), vec![false, false, false, false, true, true]);
        assert_eq!(h.step, 2.0, "the last interval while sampling; paused keeps it");
        let c = h.sample_clock().expect("a clock");
        assert_eq!((0..6).map(|a| c.secs(a)).collect::<Vec<_>>(), vec![0.0, 1.0, 16.0, 18.0, 20.0, 21.0]);
        assert_eq!(c.age(3), 9.0, "in updates of 2 s");
        // Wraps with the series and shrinks with them.
        let mut h = stamped(4, &(0..10).map(|i| (i as f64, one)).collect::<Vec<_>>());
        assert_eq!((h.times.len(), h.times.front().map(|s| s.t)), (4, Some(6.0)));
        h.resize(2);
        assert_eq!((h.times.len(), h.cpu.values.len()), (2, 2));
        // Previews push without a time: one second apart.
        let mut h = History::new(4);
        h.push(&Snapshot::default());
        h.push(&Snapshot::default());
        assert_eq!(h.sample_clock().map(|c| c.secs(1)), Some(1.0));
    }

    #[test]
    fn the_clock_finds_samples_and_spans_by_time() {
        let (one, two) = (Some(Duration::from_secs(1)), Some(Duration::from_secs(2)));
        // 1 s samples, then 2 s ones: newest first, ages in updates of 2 s are 0, 1, 2, 3, 3.5, 4, 4.5.
        let h = stamped(16, &[(0.0, one), (1.0, one), (2.0, one), (3.0, one), (5.0, two), (7.0, two), (9.0, two)]);
        let c = h.sample_clock().expect("a clock");
        let n = h.cpu.values.len();
        assert_eq!([0.0, 0.4, 0.6, 2.2, 3.4, 3.8, 4.9].map(|u| c.nearest(u, n)), [0, 0, 1, 2, 4, 5, 6].map(Some));
        assert_eq!(c.nearest(-3.0, n), Some(0), "right of the newest sample");
        assert_eq!(c.nearest(5.0, n), None, "beyond the oldest");
        assert_eq!(c.nearest(1.4, 2), Some(1), "only the newest two belong to a short series");
        assert_eq!(c.nearest(1.5, 2), None);
        assert_eq!(c.span(n, 100.0), 9.0, "the whole history");
        assert_eq!(c.span(n, 2.0), 4.0, "two updates of 2 s");
        assert_eq!(c.span(n, 2.6), 4.0, "the newest three are inside");
        assert_eq!(c.span(n, 3.0), 6.0);
        assert_eq!(c.span(3, 100.0), 4.0, "a short series");
        // Evenly spaced: the same as counting samples.
        let h = stamped(64, &(0..40).map(|i| (100.0 + i as f64 * 0.5, Some(Duration::from_millis(500)))).collect::<Vec<_>>());
        let c = h.sample_clock().expect("a clock");
        for u in [0.0_f32, 0.49, 0.5, 0.51, 7.2, 38.6, 39.4] {
            assert_eq!(c.nearest(u, 40), Some((u.round() as usize).min(39)), "u {u}");
        }
        assert_eq!(c.nearest(39.5, 40), None);
        assert_eq!(c.span(40, 10.0), 5.0);
        assert_eq!(c.span(40, 10.5), 5.0);
    }

    /// Stamps kept beside the history for rings the UI extends itself (#208): a copy of the
    /// history's newest stamp per generation taken, a gap where generations were skipped or the
    /// history has one, the newest `capacity` kept.
    #[test]
    fn sample_stamps_follow_the_history() {
        let (one, two) = (Some(Duration::from_secs(1)), Some(Duration::from_secs(2)));
        let mut h = History::new(16);
        let mut s = SampleStamps::default();
        assert!(s.clock().is_none());
        assert!(!s.take(&h, 0, 4), "nothing before the first sample");
        let take = |h: &mut History, seq: u64, t: f64, iv: Option<Duration>, s: &mut SampleStamps| {
            h.push_at(&Snapshot::default(), t, iv);
            let first = s.take(h, seq, 4);
            assert!(!s.take(h, seq, 4), "a generation is taken once");
            first
        };
        assert!(take(&mut h, 1, 0.0, one, &mut s));
        assert!(take(&mut h, 2, 1.0, one, &mut s));
        // Generations 3 and 4 are not taken (another page was open): 3 s without values is a gap.
        h.push_at(&Snapshot::default(), 2.0, one);
        h.push_at(&Snapshot::default(), 3.0, one);
        assert!(take(&mut h, 5, 4.0, one, &mut s));
        assert!(take(&mut h, 6, 6.0, two, &mut s));
        assert_eq!(s.times.iter().map(|s| (s.t, s.gap)).collect::<Vec<_>>(), [(0.0, false), (1.0, false), (4.0, true), (6.0, false)]);
        let c = s.clock().expect("a clock");
        assert_eq!((c.step(), c.age(1), c.age(3)), (2.0, 1.0, 3.0));
        // One generation skipped (a frame too late) is no gap: 4 s at 2 s per sample is a late
        // sample, as in the history. One skipped with a gap in it (a pause) is one.
        h.push_at(&Snapshot::default(), 8.0, two);
        assert!(take(&mut h, 8, 10.0, two, &mut s));
        assert!(!s.times.back().unwrap().gap);
        h.push_at(&Snapshot::default(), 20.0, None);
        assert!(take(&mut h, 10, 21.0, two, &mut s));
        assert!(s.times.back().unwrap().gap, "the refresh at 20 s had a gap before it");
        // A pause in the history: its gap carries over. The ring keeps the newest four.
        assert!(take(&mut h, 11, 50.0, two, &mut s));
        assert_eq!(s.times.iter().map(|s| (s.t, s.gap)).collect::<Vec<_>>(), [(6.0, false), (10.0, false), (21.0, true), (50.0, true)]);
        // A smaller capacity drops the oldest at the next sample, as the rings' resize does.
        assert!(s.take(&h, 7, 2));
        assert_eq!(s.times.len(), 2);
    }

    #[test]
    fn series_ring() {
        let mut s = Series::new(3);
        for v in [1.0, 2.0, 3.0, 4.0] {
            s.push(v);
        }
        assert_eq!(s.values.iter().copied().collect::<Vec<_>>(), vec![2.0, 3.0, 4.0]);
        assert_eq!(s.max(), 4.0);
        s.resize(2);
        assert_eq!(s.last(), 4.0);
        assert_eq!(s.values.len(), 2);
    }

    #[test]
    fn fastest_core_history_runs_with_the_average_clock() {
        // Both clock traces are collected with every sample, whatever page is shown, so a page
        // switch cannot restart one of them.
        let mut h = History::new(8);
        let mut snap = Snapshot::default();
        for per_core in [vec![3000, 4200], vec![3100, 3900], vec![]] {
            snap.cpu.current_mhz = Some(3500);
            snap.cpu.per_core_mhz = per_core;
            h.push(&snap);
        }
        assert_eq!(h.clock.values.iter().copied().collect::<Vec<_>>(), vec![3500.0; 3]);
        // No per-core clocks: a gap, not 0 (#243).
        let fastest: Vec<f32> = h.clock_max.values.iter().copied().collect();
        assert_eq!((fastest[0], fastest[1]), (4200.0, 3900.0));
        assert!(fastest[2].is_nan(), "{fastest:?}");
        h.resize(2);
        assert_eq!((h.clock.capacity, h.clock_max.capacity), (2, 2));
    }

    /// Rule 38: a sample with only a base clock (Windows without the performance counters, an
    /// Intel Mac) has no current clock: no reading, a gap in the clock history; the base clock
    /// stays its own fact.
    #[test]
    fn a_base_clock_is_not_the_current_clock() {
        let mut snap = Snapshot::default();
        snap.cpu.base_mhz = Some(3400);
        assert_eq!(snap.cpu.clock().value(), None);
        assert_eq!(snap.cpu.clock().text(reading::ghz), reading::NONE_TEXT);
        snap.cpu.current_mhz = Some(0);
        assert_eq!(snap.cpu.clock().value(), None, "0 MHz is no clock");
        let mut h = History::new(4);
        h.push(&snap);
        assert!(h.clock.last().is_nan() && h.clock_max.last().is_nan());
        snap.cpu.current_mhz = Some(4812);
        assert_eq!(snap.cpu.clock().text(reading::ghz), "4.81 GHz");
        h.push(&snap);
        assert_eq!(h.clock.last(), 4812.0);
    }

    #[test]
    fn history_tracks_each_gpu_by_id() {
        let snap = |ids: &[(&str, Option<f32>)]| {
            let adapters = ids.iter().map(|(id, u)| GpuAdapter { id: id.to_string(), utilization_pct: *u, ..Default::default() }).collect();
            Snapshot { gpu: GpuSample { adapters, ..Default::default() }, ..Default::default() }
        };
        let mut h = History::new(8);
        h.push(&snap(&[("a", Some(10.0)), ("b", Some(20.0))]));
        h.push(&snap(&[("b", Some(30.0))]));
        // A GPU that is gone has no reading, a gap, never 0 (#243, rule 42); so has one asleep.
        assert!(h.gpu_adapter("a").unwrap().last().is_nan());
        assert_eq!(h.gpu_adapter("b").unwrap().last(), 30.0);
        assert!(h.gpu_adapter("c").is_none());
        h.push(&snap(&[("a", None), ("b", Some(0.0))]));
        assert!(h.gpu_adapter("a").unwrap().last().is_nan());
        assert_eq!(h.gpu_adapter("b").unwrap().last(), 0.0, "a measured 0 stays 0");
        assert!(h.gpu.last().is_nan(), "no grouped reading: a gap");
        h.resize(1);
        assert_eq!(h.gpu_adapter("b").unwrap().capacity, 2);
    }

    /// Whether the pages show a GPU (#243, rule 42): before the first sample, so its card does not
    /// pop in a moment after the start; from the first sample that lists or reads one on, for the
    /// session, so a GPU gone for a while or samples without a reading hide nothing; never on a
    /// machine whose samples list none.
    #[test]
    fn a_gpu_is_shown_from_the_start_and_for_the_session() {
        let listed = Snapshot { gpu: GpuSample { adapters: vec![GpuAdapter { id: "a".into(), ..Default::default() }], ..Default::default() }, ..Default::default() };
        let read = Snapshot { gpu: GpuSample { utilization_pct: Some(0.0), ..Default::default() }, ..Default::default() };
        let none = Snapshot::default();
        let mut h = History::new(2);
        assert!(h.gpu_shown(), "before the first sample");
        h.push(&none);
        h.push(&none);
        assert!(!h.gpu_shown(), "no GPU listed or read");
        h.push(&listed);
        for _ in 0..5 {
            h.push(&none);
        }
        assert!(h.gpu.values.iter().all(|v| v.is_nan()), "the history holds no reading any more");
        assert!(h.gpu_shown(), "still shown: a GPU was listed in this session");
        h.resize(1);
        assert!(h.gpu_shown());
        let mut h = History::new(2);
        h.push(&read);
        assert!(h.gpu_shown(), "read without a listed adapter");
    }

    #[test]
    fn history_tracks_each_disk_by_id() {
        let snap = |ids: &[(&str, f32, f64)]| {
            let drives = ids.iter().map(|(id, a, r)| DiskDrive { id: id.to_string(), active_pct: Some(*a), read_bps: Some(*r), write_bps: Some(r * 2.0), ..Default::default() }).collect();
            Snapshot { disk: DiskSample { drives, ..Default::default() }, ..Default::default() }
        };
        let mut h = History::new(8);
        h.push(&snap(&[("0", 10.0, 100.0), ("1", 20.0, 200.0)]));
        h.push(&snap(&[("1", 30.0, 300.0)]));
        let (gone, kept) = (h.disk_drive("0").unwrap(), h.disk_drive("1").unwrap());
        // A disk that is gone has no reading: a gap, never 0 (#243).
        assert!(gone.active.last().is_nan() && gone.read.last().is_nan() && gone.write.last().is_nan());
        assert_eq!((gone.active.values[0], gone.active.values.len()), (10.0, 2));
        assert_eq!((kept.active.last(), kept.read.last(), kept.write.last()), (30.0, 300.0, 600.0));
        assert!(h.disk_drive("2").is_none());
        h.resize(1);
        assert_eq!(h.disk_drive("1").unwrap().write.capacity, 2);
    }

    #[test]
    fn clock_base_prefers_registry_then_pdh() {
        use clock::clock_base;
        assert_eq!(clock_base(Some(3400), Some(3400), None, None), Some(3400));
        assert_eq!(clock_base(None, Some(3000), None, None), Some(3000));
        assert_eq!(clock_base(Some(3400), Some(2900), None, None), Some(2900));
        assert_eq!(clock_base(Some(2900), Some(3400), None, None), Some(2900));
        assert_eq!(clock_base(None, None, Some(3600), Some(5000)), Some(3600));
        assert_eq!(clock_base(None, None, Some(0), Some(5000)), Some(5000));
        assert_eq!(clock_base(None, None, None, None), None);
    }

    #[test]
    fn clock_mhz_from_pct() {
        use clock::clock_mhz;
        assert_eq!(clock_mhz(Some(3400), Some(141.2)), Some(4801));
        assert_eq!(clock_mhz(Some(3400), Some(0.0)), None);
        assert_eq!(clock_mhz(Some(3400), Some(f64::NAN)), None);
        assert_eq!(clock_mhz(Some(3400), None), None);
        assert_eq!(clock_mhz(None, Some(100.0)), None);
        assert_eq!(clock_mhz(Some(3400), Some(1e9)), Some(34000));
    }

    #[test]
    fn clock_ceiling_boost_or_125() {
        use clock::clock_ceiling;
        assert_eq!(clock_ceiling(Some(3400), Some(5000)), Some(5000.0));
        assert_eq!(clock_ceiling(Some(3400), None), Some(4250.0));
        assert_eq!(clock_ceiling(Some(3400), Some(3400)), Some(4250.0));
        assert_eq!(clock_ceiling(None, Some(5000)), None);
    }

    #[test]
    fn thermal_max_includes_hwinfo() {
        let t = ThermalSample { zones: vec![("TZ00".into(), 45.0)], cpu: Some(("CPU Package".into(), 70.0)), ..Default::default() };
        assert_eq!(t.max_c(), Some(70.0));
        assert_eq!(ThermalSample::default().max_c(), None);
    }

    #[test]
    fn only_the_gpu_core_counts_as_hottest_and_never_for_the_cpu() {
        let g = |kind, c, source| GpuThermal { label: String::new(), kind, c, source, held: false };
        let t = ThermalSample { zones: vec![("TZ00".into(), 45.0)], gpu: vec![g(GpuTempKind::Gpu, 80.0, "WDDM"), g(GpuTempKind::MemoryJunction, 96.0, "HWiNFO"), g(GpuTempKind::HotSpot, 92.0, "HWiNFO")], ..Default::default() };
        assert_eq!((t.max_c(), t.board_max_c()), (Some(80.0), Some(45.0)));
        assert_eq!(t.hottest(), Some(Hottest { what: "GPU".into(), c: 80.0, source: "WDDM".into(), held: false }));
        // Hot spot and memory alone: no hottest reading at all, rather than an alarming one.
        let t = ThermalSample { gpu: vec![g(GpuTempKind::Memory, 90.0, "hwmon amdgpu")], ..Default::default() };
        assert_eq!((t.max_c(), t.hottest()), (None, None));
        // The CPU names its source and wins a tie; a zone is named by itself.
        let t = ThermalSample { cpu: Some(("CPU Package".into(), 70.0)), cpu_source: Some("PawnIO".into()), gpu: vec![g(GpuTempKind::Gpu, 70.0, "NVML")], zones: vec![("TZ00".into(), 30.0)], ..Default::default() };
        assert_eq!(t.hottest(), Some(Hottest { what: "CPU".into(), c: 70.0, source: "PawnIO".into(), held: false }));
        let t = ThermalSample { zones: vec![("TZ00".into(), 30.0), ("TZ01".into(), 31.0)], ..Default::default() };
        assert_eq!(t.hottest().map(|h| (h.what, h.source)), Some(("TZ01".to_string(), SOURCES.sensor.to_string())));
    }

    /// Rule 51: the placeholder before the first sample has no reading of anything, so nothing
    /// shows "0 %", "0 B", 0 processes or an up time of 00:00:00.
    #[test]
    fn the_placeholder_carries_no_readings() {
        let s = Snapshot::default();
        assert_eq!(s.seq, 0);
        assert_eq!([s.cpu.total().value(), s.memory.used().value(), s.disk.active().value(), s.network.utilization().value(), s.gpu.utilization().value(), s.thermal.max_c()], [None; 6]);
        assert_eq!([s.memory.in_use().value(), s.memory.available_bytes().value(), s.memory.cached_bytes().value(), s.memory.total_bytes().value()], [None; 4]);
        assert_eq!((s.uptime, s.process_count, s.thread_count, s.handle_count), (None, None, None, None));
        assert_eq!((s.memory.used().text(reading::pct0), s.memory.in_use().text(|b| b.to_string())), (reading::NONE_TEXT.to_string(), reading::NONE_TEXT.to_string()));
        // Its history entry is a gap, not 0 (rule 26).
        let mut h = History::new(4);
        h.push(&s);
        assert!(h.memory.values.back().is_some_and(|v| v.is_nan()) && h.memory_bytes.values.back().is_some_and(|v| v.is_nan()));
        // A read memory: the figures follow the share and the totals.
        let m = MemorySample { total: 16 << 30, available: 4 << 30, cached: 2 << 30, used_pct: Some(75.0), ..Default::default() };
        assert_eq!((m.in_use().value(), m.available_bytes().value(), m.cached_bytes().value()), (Some(12 << 30), Some(4 << 30), Some(2 << 30)));
    }

    /// Rule 44: a held temperature stays marked through the thermal rows to the hottest reading,
    /// and only a GPU whose figures are all held makes the utilisation held, never a live one.
    #[test]
    fn a_held_reading_is_marked_only_on_what_is_held() {
        let temp = |c| vec![GpuTemp { kind: GpuTempKind::Gpu, c, source: "WDDM" }];
        let a = |id: &str, u: f32, c: f32, read| GpuAdapter { id: id.into(), name: id.into(), utilization_pct: Some(u), temps: temp(c), read, ..Default::default() };
        let rows = common::gpu_thermal(&[a("i", 20.0, 40.0, GpuRead::Now), a("d", 0.0, 50.0, GpuRead::HeldTemps)]);
        assert_eq!(rows.iter().map(|r| r.held).collect::<Vec<_>>(), [false, true]);
        let t = ThermalSample { gpu: rows, ..Default::default() };
        assert!(t.hottest().is_some_and(|h| h.c == 50.0 && h.held), "the hottest is the held one");
        let mut g = GpuSample { adapters: vec![a("i", 20.0, 40.0, GpuRead::Now), a("d", 0.0, 50.0, GpuRead::HeldTemps)], utilization_pct: Some(20.0), ..Default::default() };
        assert!(!g.utilization_held(), "a held temperature leaves the utilisation live");
        g.adapters[1].read = GpuRead::Held;
        assert!(!g.utilization_held(), "the figure shown is the live GPU's");
        g.adapters[1].utilization_pct = Some(30.0);
        g.utilization_pct = Some(30.0);
        assert!(g.utilization_held(), "the figure shown is the held GPU's");
        assert_eq!(g.not_read_now(), Some(GpuRead::Held));
        assert!(GpuRead::HeldTemps.temps_held() && GpuRead::Held.temps_held() && !GpuRead::Now.temps_held() && !GpuRead::Asleep.temps_held());
    }

    #[test]
    fn a_gpu_keeps_the_first_reading_of_each_kind() {
        let mut a = GpuAdapter::default();
        a.offer_temp(GpuTempKind::HotSpot, 75.0, "HWiNFO");
        a.offer_temp(GpuTempKind::Gpu, 61.0, "NVML");
        a.offer_temp(GpuTempKind::Gpu, 60.0, "WDDM");
        a.offer_temp(GpuTempKind::Memory, f32::NAN, "HWiNFO");
        assert_eq!(a.temperature_c, Some(61.0));
        assert_eq!(a.temps.iter().map(|t| (t.kind, t.source)).collect::<Vec<_>>(), [(GpuTempKind::Gpu, "NVML"), (GpuTempKind::HotSpot, "HWiNFO")]);
        assert_eq!(a.temp(GpuTempKind::HotSpot).map(|t| t.c), Some(75.0));
    }

    #[test]
    fn disk_and_network_are_known_when_the_sample_has_a_figure() {
        // The placeholder before the first sample has none, as it has no CPU share (#243).
        let mut s = Snapshot::default();
        assert!(!s.disk_known() && !s.net_known());
        s.disk.write_bps = Some(0.0);
        s.network.tx_bps = Some(0.0);
        assert!(s.disk_known() && s.net_known(), "a measured 0 is a figure");
        assert_eq!((s.disk.io().value(), s.network.total().value()), (None, None), "a sum needs both");
        s.network.link_bps = Some(0.0);
        assert_eq!(s.network.link().value(), None, "a link speed of 0 is none");
    }

    /// Every backend, stubs included: collects without panicking, keeps the logical-count
    /// invariant and names its sources.
    #[test]
    fn backend_contract() {
        let mut c = Collector::new();
        let (snap, _) = c.collect();
        assert!(snap.cpu.logical_count >= 1);
        assert_eq!(snap.seq, 1);
        let s = SOURCES;
        assert!([s.disk, s.network, s.gpu, s.no_gpu, s.thermal, s.thermal_hint, s.sensor, s.handles].iter().all(|t| !t.is_empty()));
        assert!(!s.thermal_hint.ends_with('.'));
        let _ = probe();
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn collector_smoke() {
        let mut c = Collector::new();
        let (first, _) = c.collect();
        // The first sample has nothing to take a share from: no reading, not 0 % (#243).
        assert_eq!(first.cpu.total_pct, None);
        assert!(first.cpu.per_core_pct.iter().all(Option::is_none), "{:?}", first.cpu.per_core_pct);
        // Nor a network rate (rule 39).
        assert_eq!((first.network.rx_bps, first.network.tx_bps, first.network.utilization_pct), (None, None, None));
        // Keep one core busy so the CPU reading cannot be a legitimate 0.
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(300) {
            std::hint::black_box(t.elapsed());
        }
        let (snap, procs) = c.collect();
        assert!(snap.memory.total > 0 && snap.memory.available > 0);
        assert!(snap.cpu.logical_count > 0);
        assert!(snap.cpu.total_pct.is_some_and(|c| c > 0.0 && c <= 100.0), "cpu {:?}", snap.cpu.total_pct);
        assert!(snap.uptime > Some(Duration::ZERO));
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            assert_eq!(snap.cpu.per_core_pct.len(), snap.cpu.logical_count);
        }
        // The second sample has two readings of the interfaces and the disks to take rates from.
        assert!(snap.net_known(), "{:?}", snap.errors);
        if cfg!(any(windows, target_os = "linux")) {
            assert!(snap.disk_known(), "{:?}", snap.errors);
        }
        // A current clock only from a live source (rule 38): on Windows the performance counter.
        if cfg!(windows) {
            assert!(snap.cpu.current_mhz.is_none() || snap.cpu.perf_pct.is_some(), "{:?}", snap.cpu.current_mhz);
        }
        if cfg!(target_os = "macos") {
            assert_eq!(snap.cpu.current_mhz, None, "macOS reports no live clock");
        }
        if cfg!(target_os = "linux") {
            assert!(snap.process_count > Some(0) && snap.thread_count >= snap.process_count);
            assert!(snap.errors.is_empty(), "{:?}", snap.errors);
        }
        assert!(procs.iter().any(|p| p.pid == std::process::id()), "own process not enumerated");
    }
}
