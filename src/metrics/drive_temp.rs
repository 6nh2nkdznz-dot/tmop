//! Each physical disk's own temperature (#225), where the drive reports one.
//!
//! | System | Source | Rights |
//! | --- | --- | --- |
//! | Windows | `IOCTL_STORAGE_QUERY_PROPERTY` with `StorageDeviceTemperatureProperty` on `\\.\PhysicalDriveN`, opened without read or write access | none (works for a standard user) |
//! | Linux | the drive's hwmon chip: `nvme` (NVMe) or `drivetemp` (SATA, module loaded), found from `/sys/block/<disk>/device` | none (world-readable) |
//! | macOS | none: no public interface without a SMART library | - |
//!
//! Asking a drive goes to the drive itself (NVMe: a Get Log Page; ATA: SCT or SMART), which can
//! take 100 ms and longer behind a slow bridge, so a worker thread asks and the sampler only takes
//! what it last read. It asks only while a page shows the readings ([`set_wanted`]), a disk
//! that does not spin every [`SOLID_PERIOD`], and a spinning disk (or one not known not to spin)
//! only in a sample in which it is busy with I/O anyway, at most every [`SPINNING_PERIOD`]: an idle
//! hard disk is never asked, so TMOP cannot wake it or keep it from spinning down (some drives
//! restart their spin-down timer when asked, see the kernel's drivetemp notes).
//!
//! The adapter's temperature (`StorageAdapterTemperatureProperty`) is not used: behind a USB
//! bridge or a RAID controller it would be the bridge's or the controller's, not the drive's.

use super::DiskDrive;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often a disk that does not spin (SSD, NVMe) is asked while the readings are shown.
pub const SOLID_PERIOD: Duration = Duration::from_secs(10);
/// How often a spinning disk is asked at most, and only while it is busy.
pub const SPINNING_PERIOD: Duration = Duration::from_secs(60);
/// How long a reading is shown without a newer one: a few periods, so one slow answer does not
/// make it blink, but a page left and opened again does not show an old figure.
const SOLID_KEEP: Duration = Duration::from_secs(35);
const SPINNING_KEEP: Duration = Duration::from_secs(5 * 60);

/// One drive's temperature, °C, with the limits the drive itself reports.
#[derive(Clone, Debug, PartialEq)]
pub struct DriveTemp {
    /// The drive's main reading (NVMe: the composite temperature).
    pub c: f32,
    /// The drive's other sensors, in its order (`--dump` only).
    pub sensors: Vec<f32>,
    /// The highest temperature the drive is made to run at for long (NVMe WCTEMP, hwmon `max`).
    pub warning_c: Option<f32>,
    /// The temperature at which the drive may stop working or be damaged (NVMe CCTEMP, hwmon `crit`).
    pub critical_c: Option<f32>,
    /// Where it came from: "IOCTL", "hwmon nvme", "hwmon drivetemp".
    pub source: &'static str,
}

/// How a reading stands against the drive's own limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Normal,
    /// At or above the drive's warning temperature.
    Warning,
    /// At or above its critical temperature.
    Critical,
}

impl DriveTemp {
    /// Measured against the drive's own limits only; none reported, never a warning.
    pub fn level(&self) -> Level {
        if self.critical_c.is_some_and(|l| self.c >= l) {
            Level::Critical
        } else if self.warning_c.is_some_and(|l| self.c >= l) {
            Level::Warning
        } else {
            Level::Normal
        }
    }
}

/// A temperature a drive can really have. Drives and bridges without a sensor fill in 0, -32768
/// (0x8000), -274 (below absolute zero), -128 or 128 (ATA's 0x80 "invalid"), or 0 K as an NVMe
/// composite: all fall outside. A running drive at exactly 0 °C is not a case worth a wrong figure.
pub fn plausible(c: f32) -> bool {
    c.is_finite() && c > -40.0 && c < 125.0 && c != 0.0
}

/// A limit the drive reports: NVMe leaves WCTEMP and CCTEMP 0 when it has none.
fn limit(c: f32) -> Option<f32> {
    (c.is_finite() && c > 0.0 && c < 200.0).then_some(c)
}

/// Decodes a `STORAGE_TEMPERATURE_DATA_DESCRIPTOR` as `IOCTL_STORAGE_QUERY_PROPERTY` returns it:
/// Version, Size (u32), CriticalTemperature, WarningTemperature (i16), InfoCount (u16), 10
/// reserved bytes, then InfoCount `STORAGE_TEMPERATURE_INFO` of 16 bytes: Index (u16),
/// Temperature, OverThreshold, UnderThreshold (i16), 3 flags, 5 reserved. The main reading is the
/// one with Index 0 (the composite, per Microsoft's documentation), else the first plausible one.
/// `None` when no sensor gives a plausible reading.
pub fn decode_descriptor(b: &[u8]) -> Option<DriveTemp> {
    const HEAD: usize = 24;
    const INFO: usize = 16;
    let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let i16_at = |o: usize| u16_at(o).map(|v| v as i16 as f32);
    let count = u16_at(12)? as usize;
    let size = b.get(4..8).map_or(b.len(), |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize).min(b.len());
    let sensors: Vec<(u16, f32, Option<f32>)> = (0..count)
        .map(|i| HEAD + i * INFO)
        .take_while(|o| o + INFO <= size)
        .filter_map(|o| Some((u16_at(o)?, i16_at(o + 2)?, i16_at(o + 4).and_then(limit))))
        .filter(|s| plausible(s.1))
        .collect();
    let main = sensors.iter().position(|s| s.0 == 0).unwrap_or(0);
    let (_, c, over) = *sensors.get(main)?;
    Some(DriveTemp {
        c,
        sensors: sensors.iter().enumerate().filter(|(i, _)| *i != main).map(|(_, s)| s.1).collect(),
        // The device's warning temperature, else the main sensor's over-threshold (which the
        // drive sets from it unless someone changed it).
        warning_c: i16_at(10).and_then(limit).or(over),
        critical_c: i16_at(8).and_then(limit),
        source: "IOCTL",
    })
}

static WANTED: AtomicBool = AtomicBool::new(false);

/// Asks the sampler for the drives' temperatures: on while the Disk or Thermals view shows them
/// (and for `--dump`). Off, the drives are not asked at all.
pub fn set_wanted(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// What a drive is asked through: the system's side of the readings. Called on the worker
/// thread only.
pub trait Reader: Send + 'static {
    /// Whether the disk spins (a hard disk); `None` when the system does not say. Must not need
    /// the drive to answer (asked once per disk).
    fn spins(&mut self, id: &str) -> Option<bool>;
    /// The drive's temperature, `None` when it reports none.
    fn read(&mut self, id: &str) -> Option<DriveTemp>;
}

/// Whether a disk is asked now: one that does not spin every [`SOLID_PERIOD`]; one that spins,
/// or may, only when `busy` (it did I/O in this sample, so it is spinning anyway) and at most every
/// [`SPINNING_PERIOD`]. A disk not yet asked whether it spins is treated as spinning.
pub fn due(since: Option<Duration>, spins: Option<bool>, busy: bool) -> bool {
    match spins {
        Some(false) => since.is_none_or(|s| s >= SOLID_PERIOD),
        _ => busy && since.is_none_or(|s| s >= SPINNING_PERIOD),
    }
}

/// Whether a reading `age` old is still shown.
fn fresh(age: Duration, spins: Option<bool>) -> bool {
    age <= if spins == Some(false) { SOLID_KEEP } else { SPINNING_KEEP }
}

#[derive(Default)]
struct Shared {
    /// id -> whether it spins, once the worker asked.
    spins: HashMap<String, Option<bool>>,
    /// id -> when read, and the reading.
    temps: HashMap<String, (Instant, Option<DriveTemp>)>,
}

/// The drives' temperatures, read on a worker thread and handed to the samples.
pub struct Poll {
    tx: Option<Sender<Vec<(String, bool)>>>,
    shared: Arc<Mutex<Shared>>,
    /// Set while the worker is asking; nothing more is sent meanwhile, so nothing queues up. A
    /// drive that hangs (a USB bridge) holds up the temperatures of all drives (they age out and
    /// are hidden), never the samples, the window or the exit: the worker is not joined.
    busy: Arc<AtomicBool>,
    asked: HashMap<String, Instant>,
    /// id -> the model of the drive under it when last seen, to tell a drive put in its place.
    seen: HashMap<String, String>,
}

impl Poll {
    pub fn new(mut reader: impl Reader) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let busy = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel::<Vec<(String, bool)>>();
        let (s, b) = (shared.clone(), busy.clone());
        let spawned = std::thread::Builder::new().name("tmop-drive-temp".into()).spawn(move || {
            // Ends when the Poll is dropped.
            while let Ok(asks) = rx.recv() {
                for (id, busy_now) in asks {
                    let known = s.lock().ok().and_then(|g| g.spins.get(&id).copied());
                    let spins = known.unwrap_or_else(|| {
                        let v = reader.spins(&id);
                        if let Ok(mut g) = s.lock() {
                            g.spins.insert(id.clone(), v);
                        }
                        v
                    });
                    // Asked before it was known to spin: a spinning disk is read only while busy.
                    if spins != Some(false) && !busy_now {
                        continue;
                    }
                    let t = reader.read(&id);
                    if let Ok(mut g) = s.lock() {
                        g.temps.insert(id, (Instant::now(), t));
                    }
                }
                b.store(false, Ordering::Release);
            }
        });
        Self { tx: spawned.ok().map(|_| tx), shared, busy, asked: HashMap::new(), seen: HashMap::new() }
    }

    /// Asks the worker for the drives due (while [`wanted`]) and sets each drive's last fresh
    /// reading. Never waits for a drive.
    pub fn fill(&mut self, drives: &mut [DiskDrive]) {
        let now = Instant::now();
        let Ok(mut g) = self.shared.lock() else { return };
        // A disk that is gone, or another drive under its number (hot-plug: Windows gives a new
        // disk the lowest free number, Linux the next free sdX): what was learnt of the old one,
        // whether it spins above all, is not the new one's.
        let changed: Vec<String> = self.seen.keys().filter(|id| !drives.iter().any(|d| &d.id == *id)).cloned().chain(drives.iter().filter(|d| self.seen.get(&d.id) != Some(&d.model)).map(|d| d.id.clone())).collect();
        for id in changed {
            g.spins.remove(&id);
            g.temps.remove(&id);
            self.asked.remove(&id);
            self.seen.remove(&id);
        }
        for d in drives.iter() {
            self.seen.entry(d.id.clone()).or_insert_with(|| d.model.clone());
        }
        let g = g;
        let spins = |id: &str| g.spins.get(id).copied().flatten();
        if wanted() && !self.busy.load(Ordering::Acquire) {
            // (id, busy, whether the worker reads it unless it turns out to spin).
            let asks: Vec<(String, bool, bool)> = drives
                .iter()
                .filter_map(|d| {
                    // Without a rate (the first sample, no counters) it is not known to be busy: a spinning
                    // disk is then left alone.
                    let busy = d.read_bps.unwrap_or(0.0) + d.write_bps.unwrap_or(0.0) > 0.0;
                    let known = g.spins.get(&d.id).copied();
                    // Not yet asked whether it spins: the worker asks that first, which does not
                    // need the drive, and reads it only if it does not spin or is busy.
                    let spins = if known.is_none() { Some(false) } else { known.flatten() };
                    due(self.asked.get(&d.id).map(|t| now.duration_since(*t)), spins, busy).then(|| (d.id.clone(), busy, known.is_some() || busy))
                })
                .collect();
            if let Some(tx) = self.tx.as_ref().filter(|_| !asks.is_empty()) {
                self.busy.store(true, Ordering::Release);
                if tx.send(asks.iter().map(|a| (a.0.clone(), a.1)).collect()).is_ok() {
                    // An idle disk only asked whether it spins was not read: it is not timed, so a
                    // hard disk can be read as soon as it is busy.
                    for (id, _, _) in asks.into_iter().filter(|a| a.2) {
                        self.asked.insert(id, now);
                    }
                } else {
                    self.busy.store(false, Ordering::Release);
                }
            }
        }
        for d in drives.iter_mut() {
            d.temperature = g.temps.get(&d.id).filter(|(at, _)| fresh(now.duration_since(*at), spins(&d.id))).and_then(|(_, t)| t.clone());
        }
    }
}

/// The hwmon chips that belong to a drive: their readings are the drive's, not the board's.
pub fn drive_chip(name: &str) -> bool {
    matches!(name, "nvme" | "drivetemp")
}

/// Linux: a disk's hwmon chip and its readings, under `root` (`/` outside tests).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod hwmon {
    use super::{drive_chip, limit, plausible, DriveTemp};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn read(p: &Path) -> Option<String> {
        fs::read_to_string(p).ok().map(|s| s.trim().to_string())
    }

    /// The hwmon directories directly in `dev` (`hwmonN`, an NVMe controller) or in its `hwmon`
    /// class folder (`hwmon/hwmonN`, a SCSI device with drivetemp).
    fn hwmon_dirs(dev: &Path) -> Vec<PathBuf> {
        let list = |d: &Path| -> Vec<PathBuf> { fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().strip_prefix("hwmon").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))).collect() };
        let mut v = list(dev);
        v.extend(list(&dev.join("hwmon")));
        v.sort();
        v
    }

    /// The drive hwmon chip of block device `disk` ("nvme0n1", "sda"): one named `nvme` or
    /// `drivetemp` under the disk's device, under the NVMe controllers of its subsystem (native
    /// NVMe multipath, where the disk's device is `nvme-subsysN`), or under their PCI function (the
    /// NVMe hwmon's parent before Linux 5.12).
    pub fn chip_of(root: &Path, disk: &str) -> Option<PathBuf> {
        let dev = fs::canonicalize(root.join("sys/block").join(disk).join("device")).ok()?;
        let mut devs = vec![dev.clone()];
        // A subsystem lists its controllers as links named nvmeN.
        for e in fs::read_dir(&dev).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.strip_prefix("nvme").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())) {
                devs.extend(fs::canonicalize(e.path()).ok());
            }
        }
        let parents: Vec<PathBuf> = devs.iter().filter_map(|d| fs::canonicalize(d.join("device")).ok()).collect();
        devs.extend(parents);
        devs.iter().flat_map(|d| hwmon_dirs(d)).find(|h| read(&h.join("name")).is_some_and(|n| drive_chip(&n)))
    }

    /// Whether block device `disk` spins (`queue/rotational`).
    pub fn spins(root: &Path, disk: &str) -> Option<bool> {
        read(&root.join("sys/block").join(disk).join("queue/rotational")).and_then(|r| match r.as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        })
    }

    fn millideg(p: &Path) -> Option<f32> {
        read(p)?.parse::<f64>().ok().map(|m| (m / 1000.0) as f32)
    }

    /// The readings of drive chip `h`: `temp1` is the main one (NVMe "Composite"), the drive's
    /// limits its `temp1_max` and `temp1_crit`.
    pub fn read_chip(h: &Path) -> Option<DriveTemp> {
        let name = read(&h.join("name"))?;
        let mut inputs: Vec<u32> = fs::read_dir(h).ok()?.flatten().filter_map(|e| e.file_name().to_string_lossy().strip_prefix("temp")?.strip_suffix("_input")?.parse().ok()).collect();
        inputs.sort_unstable();
        let mut temps = inputs.iter().filter_map(|n| Some((*n, millideg(&h.join(format!("temp{n}_input")))?))).filter(|t| plausible(t.1));
        let (main, c) = temps.next()?;
        let source = if name == "nvme" { "hwmon nvme" } else { "hwmon drivetemp" };
        Some(DriveTemp {
            c,
            sensors: temps.map(|t| t.1).collect(),
            warning_c: millideg(&h.join(format!("temp{main}_max"))).and_then(limit),
            critical_c: millideg(&h.join(format!("temp{main}_crit"))).and_then(limit),
            source,
        })
    }

    /// The Linux [`super::Reader`]: finds each disk's chip once and reads it.
    pub struct SysfsReader {
        pub root: PathBuf,
        chips: std::collections::HashMap<String, Option<PathBuf>>,
    }

    impl SysfsReader {
        pub fn new(root: impl Into<PathBuf>) -> Self {
            Self { root: root.into(), chips: Default::default() }
        }
    }

    impl super::Reader for SysfsReader {
        fn spins(&mut self, id: &str) -> Option<bool> {
            spins(&self.root, id)
        }

        fn read(&mut self, id: &str) -> Option<DriveTemp> {
            let root = self.root.clone();
            let chip = self.chips.entry(id.to_string()).or_insert_with(|| chip_of(&root, id));
            let t = chip.as_deref().and_then(read_chip);
            if t.is_none() {
                // A module loaded since, or a chip renumbered: look again next time.
                self.chips.remove(id);
            }
            t
        }
    }
}

/// Windows: `IOCTL_STORAGE_QUERY_PROPERTY` on `\\.\PhysicalDriveN` (N is the drive's id).
#[cfg(windows)]
pub mod win {
    use super::{decode_descriptor, DriveTemp};
    use windows::Win32::System::Ioctl::{PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, StorageDeviceTemperatureProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY};
    use windows::Win32::System::IO::DeviceIoControl;

    /// Asks property `id` of disk `disk` into `buf`; the bytes returned. The device is opened
    /// without read or write access, which a standard user may do and these queries need.
    fn query(disk: &str, id: STORAGE_PROPERTY_ID, buf: &mut [u64]) -> Option<usize> {
        let n: u32 = disk.parse().ok()?;
        let h = super::super::imp::open_device(&format!(r"\\.\PhysicalDrive{n}"))?;
        let q = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, ..Default::default() };
        let mut ret = 0u32;
        // SAFETY: the input is the query struct, the output buffer is writable for the size given.
        let ok = unsafe { DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q as *const _ as *const std::ffi::c_void), std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32, Some(buf.as_mut_ptr().cast()), std::mem::size_of_val(buf) as u32, Some(&mut ret), None) }.is_ok();
        super::super::imp::close_device(h);
        ok.then_some((ret as usize).min(std::mem::size_of_val(buf)))
    }

    /// `IncursSeekPenalty` of a `DEVICE_SEEK_PENALTY_DESCRIPTOR` as returned (`None` when it is
    /// not in the bytes). Read as a byte: the driver's BOOLEAN may be any non-zero value for
    /// TRUE, which as a Rust `bool` would be undefined behaviour.
    pub(super) fn seek_penalty(b: &[u8]) -> Option<bool> {
        b.get(std::mem::offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty)).map(|v| *v != 0)
    }

    pub struct IoctlReader;

    impl super::Reader for IoctlReader {
        /// The seek penalty Windows' disk driver reports: a hard disk has one.
        fn spins(&mut self, id: &str) -> Option<bool> {
            let mut buf = [0u64; 4];
            let len = query(id, StorageDeviceSeekPenaltyProperty, &mut buf)?;
            // SAFETY: `len` bytes of the buffer were written; u64 backing is readable as bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) };
            seek_penalty(bytes)
        }

        fn read(&mut self, id: &str) -> Option<DriveTemp> {
            // Room for 30 sensors.
            let mut buf = [0u64; 64];
            let len = query(id, StorageDeviceTemperatureProperty, &mut buf)?;
            // SAFETY: `len` bytes of the buffer were written; u64 backing is readable as bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) };
            decode_descriptor(bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A descriptor as Windows returns it: (critical, warning) and (index, temperature, over).
    fn descriptor(critical: i16, warning: i16, sensors: &[(u16, i16, i16)]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(40u32.to_le_bytes());
        b.extend(((24 + 16 * sensors.len()) as u32).to_le_bytes());
        b.extend(critical.to_le_bytes());
        b.extend(warning.to_le_bytes());
        b.extend((sensors.len() as u16).to_le_bytes());
        b.extend([0u8; 10]);
        for (index, t, over) in sensors {
            b.extend(index.to_le_bytes());
            b.extend(t.to_le_bytes());
            b.extend(over.to_le_bytes());
            b.extend((-32768i16).to_le_bytes());
            b.extend([1, 1, 1, 0, 0, 0, 0, 0]);
        }
        b
    }

    #[test]
    fn decodes_the_descriptor_of_an_nvme_drive() {
        // As a Lexar NM790 answered on Windows 11, not elevated: composite 46, two sensors,
        // warning 90, critical 95; the sensors' unset over-thresholds are -274.
        let b = descriptor(95, 90, &[(0, 46, 90), (1, 46, -274), (2, 25, -274)]);
        assert_eq!(b.len(), 72);
        let t = decode_descriptor(&b).unwrap();
        assert_eq!(t, DriveTemp { c: 46.0, sensors: vec![46.0, 25.0], warning_c: Some(90.0), critical_c: Some(95.0), source: "IOCTL" });
        assert_eq!(t.level(), Level::Normal);
    }

    #[test]
    fn not_reported_values_are_left_out() {
        // No sensor with a reading: none at all, not 0.
        assert_eq!(decode_descriptor(&descriptor(0, 0, &[(0, -32768, 0)])), None);
        assert_eq!(decode_descriptor(&descriptor(0, 0, &[(0, 0, 0)])), None);
        assert_eq!(decode_descriptor(&descriptor(0, 0, &[(0, 0x80, 0), (1, -128, 0)])), None);
        assert_eq!(decode_descriptor(&descriptor(0, 0, &[(0, -274, 0)])), None);
        assert_eq!(decode_descriptor(&descriptor(70, 60, &[])), None);
        // The composite missing: the first sensor that reads is the main one.
        let t = decode_descriptor(&descriptor(0, 0, &[(0, -32768, 0), (1, 38, 0), (2, 41, 0)])).unwrap();
        assert_eq!((t.c, t.sensors.clone(), t.warning_c, t.critical_c), (38.0, vec![41.0], None, None));
        // Without a warning temperature, the composite's over-threshold stands in.
        assert_eq!(decode_descriptor(&descriptor(0, 0, &[(0, 50, 70)])).unwrap().warning_c, Some(70.0));
        // A cold drive reads below zero.
        assert_eq!(decode_descriptor(&descriptor(0, 0, &[(0, -5, 0)])).unwrap().c, -5.0);
        // Truncated: a sensor that does not fit in the bytes returned is not read.
        let b = descriptor(0, 0, &[(0, 40, 0), (1, 42, 0)]);
        assert_eq!(decode_descriptor(&b[..24 + 16]).unwrap().sensors, Vec::<f32>::new());
        assert_eq!(decode_descriptor(&b[..10]), None);
    }

    /// The offsets [`decode_descriptor`] reads are those of the SDK's structs (as the windows
    /// crate lays them out, on every Windows target), and the seek penalty is read as a byte.
    #[cfg(windows)]
    #[test]
    fn the_layout_is_windows_own() {
        use std::mem::{offset_of, size_of};
        use windows::Win32::System::Ioctl::{STORAGE_PROPERTY_QUERY, STORAGE_TEMPERATURE_DATA_DESCRIPTOR as D, STORAGE_TEMPERATURE_INFO as I};
        assert_eq!((offset_of!(D, Size), offset_of!(D, CriticalTemperature), offset_of!(D, WarningTemperature), offset_of!(D, InfoCount), offset_of!(D, TemperatureInfo)), (4, 8, 10, 12, 24));
        assert_eq!((size_of::<I>(), offset_of!(I, Index), offset_of!(I, Temperature), offset_of!(I, OverThreshold)), (16, 0, 2, 4));
        assert_eq!(size_of::<STORAGE_PROPERTY_QUERY>(), 12);
        // Version, Size, then the BOOLEAN: any non-zero byte is TRUE; too short, no answer.
        assert_eq!(win::seek_penalty(&[12, 0, 0, 0, 12, 0, 0, 0, 2, 0, 0, 0]), Some(true));
        assert_eq!(win::seek_penalty(&[12, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0]), Some(false));
        assert_eq!(win::seek_penalty(&[12, 0, 0, 0, 12, 0, 0, 0]), None);
    }

    /// Runs on the Windows CI runners and here: asks the first disk as the app does, without
    /// administrator rights. A virtual disk may report no temperature; a reading must be plausible.
    /// Disk 0 is the system disk, busy with this very test run, so it is read whether it spins.
    #[cfg(windows)]
    #[test]
    fn the_first_disk_answers_without_rights() {
        let mut r = win::IoctlReader;
        let spins = r.spins("0");
        let t = r.read("0");
        eprintln!("PhysicalDrive0: spins {spins:?}, {t:?}");
        assert!(t.as_ref().is_none_or(|t| plausible(t.c)), "{t:?}");
        assert_eq!(r.read("not a number"), None);
    }

    #[test]
    fn levels_follow_the_drives_own_limits() {
        let t = |c: f32, w: Option<f32>, cr: Option<f32>| DriveTemp { c, sensors: vec![], warning_c: w, critical_c: cr, source: "x" }.level();
        assert_eq!(t(69.0, Some(70.0), Some(80.0)), Level::Normal);
        assert_eq!(t(70.0, Some(70.0), Some(80.0)), Level::Warning);
        assert_eq!(t(85.0, Some(70.0), Some(80.0)), Level::Critical);
        // No limits reported: TMOP invents none.
        assert_eq!(t(99.0, None, None), Level::Normal);
    }

    #[test]
    fn a_spinning_disk_is_asked_only_while_busy() {
        let s = |secs: u64| Some(Duration::from_secs(secs));
        // An SSD: every period, busy or not.
        assert!(due(None, Some(false), false));
        assert!(!due(s(5), Some(false), true));
        assert!(due(s(10), Some(false), false));
        // A hard disk, or one that does not say: never while idle, at most once a minute.
        for spins in [Some(true), None] {
            assert!(!due(None, spins, false));
            assert!(!due(s(3600), spins, false));
            assert!(due(None, spins, true));
            assert!(!due(s(30), spins, true));
            assert!(due(s(60), spins, true));
        }
        // Readings age out: an SSD's soon, a hard disk's after minutes.
        assert!(fresh(Duration::from_secs(30), Some(false)) && !fresh(Duration::from_secs(40), Some(false)));
        assert!(fresh(Duration::from_secs(240), Some(true)) && !fresh(Duration::from_secs(400), None));
    }

    #[test]
    fn plausible_readings() {
        for c in [-5.0, 1.0, 46.0, 85.0] {
            assert!(plausible(c), "{c}");
        }
        for c in [0.0, -32768.0, -274.0, -128.0, 128.0, -273.0, f32::NAN] {
            assert!(!plausible(c), "{c}");
        }
    }

    /// A reader that answers from a table and counts what it was asked.
    struct Fake {
        spins: Option<bool>,
        reads: Arc<Mutex<Vec<String>>>,
    }

    impl Reader for Fake {
        fn spins(&mut self, _: &str) -> Option<bool> {
            self.spins
        }
        fn read(&mut self, id: &str) -> Option<DriveTemp> {
            self.reads.lock().unwrap().push(id.to_string());
            (id == "0").then(|| DriveTemp { c: 41.0, sensors: vec![], warning_c: None, critical_c: None, source: "fake" })
        }
    }

    fn drive(id: &str, busy: bool) -> DiskDrive {
        DiskDrive { id: id.into(), read_bps: Some(if busy { 1.0 } else { 0.0 }), ..Default::default() }
    }

    /// Fills until the worker has answered (or a second passed).
    fn settle(p: &mut Poll, drives: &mut [DiskDrive]) {
        for _ in 0..100 {
            p.fill(drives);
            if !p.busy.load(Ordering::Acquire) {
                p.fill(drives);
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn readings_reach_the_drives_and_missing_ones_stay_hidden() {
        set_wanted(true);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let mut p = Poll::new(Fake { spins: Some(false), reads: reads.clone() });
        let mut drives = vec![drive("0", false), drive("1", false)];
        settle(&mut p, &mut drives);
        settle(&mut p, &mut drives);
        assert_eq!(drives[0].temperature.as_ref().map(|t| t.c), Some(41.0));
        assert_eq!(drives[1].temperature, None);
        // An idle hard disk is never read, a busy one is.
        let reads = Arc::new(Mutex::new(Vec::new()));
        let mut p = Poll::new(Fake { spins: Some(true), reads: reads.clone() });
        let mut idle = vec![drive("0", false)];
        settle(&mut p, &mut idle);
        settle(&mut p, &mut idle);
        assert!(reads.lock().unwrap().is_empty());
        assert_eq!(idle[0].temperature, None);
        let mut busy = vec![drive("0", true)];
        settle(&mut p, &mut busy);
        settle(&mut p, &mut busy);
        assert_eq!(*reads.lock().unwrap(), ["0"]);
        assert_eq!(busy[0].temperature.as_ref().map(|t| t.c), Some(41.0));
    }

    /// A reader whose disk under every number spins or not as the test says.
    struct Swap {
        spins: Arc<Mutex<Option<bool>>>,
        reads: Arc<Mutex<Vec<String>>>,
    }

    impl Reader for Swap {
        fn spins(&mut self, _: &str) -> Option<bool> {
            *self.spins.lock().unwrap()
        }
        fn read(&mut self, id: &str) -> Option<DriveTemp> {
            self.reads.lock().unwrap().push(id.to_string());
            Some(DriveTemp { c: 40.0, sensors: vec![], warning_c: None, critical_c: None, source: "fake" })
        }
    }

    /// Hot-plug: an SSD unplugged and a hard disk given its number (or put under it between two
    /// samples) is asked again whether it spins, so the idle hard disk is not read as the SSD was,
    /// and the SSD's reading is not shown for it.
    #[test]
    fn a_drive_put_in_anothers_place_is_not_taken_for_it() {
        set_wanted(true);
        for gap in [true, false] {
            let spins = Arc::new(Mutex::new(Some(false)));
            let reads = Arc::new(Mutex::new(Vec::new()));
            let mut p = Poll::new(Swap { spins: spins.clone(), reads: reads.clone() });
            let disk = |model: &str| DiskDrive { id: "1".into(), model: model.into(), ..Default::default() };
            let mut ssd = vec![disk("Some SSD")];
            settle(&mut p, &mut ssd);
            settle(&mut p, &mut ssd);
            assert!(!reads.lock().unwrap().is_empty() && ssd[0].temperature.is_some());
            if gap {
                settle(&mut p, &mut []);
            }
            *spins.lock().unwrap() = Some(true);
            reads.lock().unwrap().clear();
            let mut hdd = vec![disk("Some HDD")];
            settle(&mut p, &mut hdd);
            settle(&mut p, &mut hdd);
            assert!(reads.lock().unwrap().is_empty(), "gap {gap}: the idle hard disk was read");
            assert_eq!(hdd[0].temperature, None, "gap {gap}: the SSD's reading is shown for the hard disk");
        }
    }

    #[test]
    fn drive_chips_are_not_board_sensors() {
        assert!(drive_chip("nvme") && drive_chip("drivetemp"));
        assert!(!drive_chip("k10temp") && !drive_chip("acpitz") && !drive_chip("amdgpu"));
    }

    /// A sysfs tree without links: a SATA disk whose device folder holds drivetemp's chip in its
    /// `hwmon` class folder, and a disk without a chip.
    #[test]
    fn hwmon_of_a_sata_disk() {
        let root = std::env::temp_dir().join(format!("tmop-drivetemp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |p: &std::path::Path, files: &[(&str, &str)]| {
            std::fs::create_dir_all(p).unwrap();
            for (f, v) in files {
                std::fs::write(p.join(f), v).unwrap();
            }
        };
        let sda = root.join("sys/block/sda");
        write(&sda.join("queue"), &[("rotational", "1\n")]);
        write(&sda.join("device/hwmon/hwmon4"), &[("name", "drivetemp\n"), ("temp1_input", "33000\n"), ("temp1_max", "60000\n"), ("temp1_crit", "70000\n"), ("temp1_lowest", "20000\n")]);
        write(&root.join("sys/block/sdb/device/hwmon/hwmon5"), &[("name", "acpitz\n"), ("temp1_input", "40000\n")]);
        write(&root.join("sys/block/sdb/queue"), &[("rotational", "0\n")]);
        let mut r = hwmon::SysfsReader::new(&root);
        assert_eq!(r.spins("sda"), Some(true));
        assert_eq!(r.spins("sdb"), Some(false));
        assert_eq!(r.spins("sdc"), None);
        assert_eq!(r.read("sda"), Some(DriveTemp { c: 33.0, sensors: vec![], warning_c: Some(60.0), critical_c: Some(70.0), source: "hwmon drivetemp" }));
        // Another chip under the disk is not the drive's.
        assert_eq!(r.read("sdb"), None);
        assert_eq!(r.read("missing"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// NVMe as the kernel lays it out: the disk's device is its controller (or, with native
    /// multipath, its subsystem, which links the controllers), the chip sits right in the
    /// controller's folder, and sensors past the composite are extra.
    #[cfg(unix)]
    #[test]
    fn hwmon_of_nvme_disks() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("tmop-nvmetemp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |p: &std::path::Path, files: &[(&str, &str)]| {
            std::fs::create_dir_all(p).unwrap();
            for (f, v) in files {
                std::fs::write(p.join(f), v).unwrap();
            }
        };
        let pci = root.join("sys/devices/pci0000:00/0000:00:01.1/0000:01:00.0");
        let ctrl0 = pci.join("nvme/nvme0");
        write(&ctrl0.join("hwmon2"), &[("name", "nvme\n"), ("temp1_input", "41850\n"), ("temp1_label", "Composite\n"), ("temp1_max", "84850\n"), ("temp1_crit", "87850\n"), ("temp2_input", "52850\n"), ("temp3_input", "-273150\n")]);
        // An old kernel: the chip under the PCI function, the controller links it as `device`.
        let pci1 = root.join("sys/devices/pci0000:00/0000:00:02.1/0000:02:00.0");
        let ctrl1 = pci1.join("nvme/nvme1");
        std::fs::create_dir_all(&ctrl1).unwrap();
        symlink(&pci1, ctrl1.join("device")).unwrap();
        write(&pci1.join("hwmon/hwmon3"), &[("name", "nvme\n"), ("temp1_input", "38000\n"), ("temp1_max", "65261850\n")]);
        // Multipath: the disk's device is the subsystem, which links its controller.
        let subsys = root.join("sys/devices/virtual/nvme-subsystem/nvme-subsys2");
        std::fs::create_dir_all(&subsys).unwrap();
        let pci2 = root.join("sys/devices/pci0000:00/0000:00:03.1/0000:03:00.0");
        let ctrl2 = pci2.join("nvme/nvme2");
        write(&ctrl2.join("hwmon7"), &[("name", "nvme\n"), ("temp1_input", "50000\n")]);
        symlink(&ctrl2, subsys.join("nvme2")).unwrap();
        for (disk, dev) in [("nvme0n1", &ctrl0), ("nvme0n2", &ctrl0), ("nvme1n1", &ctrl1), ("nvme2n1", &subsys)] {
            let b = root.join("sys/block").join(disk);
            write(&b.join("queue"), &[("rotational", "0\n")]);
            symlink(dev, b.join("device")).unwrap();
        }
        let mut r = hwmon::SysfsReader::new(&root);
        let c0 = DriveTemp { c: 41.85, sensors: vec![52.85], warning_c: Some(84.85), critical_c: Some(87.85), source: "hwmon nvme" };
        assert_eq!(r.read("nvme0n1"), Some(c0.clone()));
        // Two namespaces of one controller share its temperature.
        assert_eq!(r.read("nvme0n2"), Some(c0));
        // 65535 K is "no threshold".
        assert_eq!(r.read("nvme1n1"), Some(DriveTemp { c: 38.0, sensors: vec![], warning_c: None, critical_c: None, source: "hwmon nvme" }));
        assert_eq!(r.read("nvme2n1").map(|t| t.c), Some(50.0));
        let _ = std::fs::remove_dir_all(&root);
    }
}
