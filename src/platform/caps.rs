//! What this build can do on this machine: a constant per OS plus a few runtime probes, built
//! once at start-up ([`Caps::get`], copied into `App::caps`). The UI asks it instead of `cfg!`,
//! so a page or control that does not apply is hidden (not shown failing), and tests can pass
//! a made-up set.
//!
//! On Windows every flag is true and the UI is the one TMOP always had.

use super::{Os, OS};
use std::sync::OnceLock;

/// Per-process features of the Processes page (columns, menu items).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcCaps {
    /// Efficiency mode (EcoQoS; SCHED_IDLE on Linux, background priority on macOS).
    pub efficiency: bool,
    /// The Realtime priority class.
    pub realtime: bool,
    /// Suspend and resume.
    pub suspend: bool,
    /// The "Not responding" status (hung windows).
    pub not_responding: bool,
    /// A Handles column (open file descriptors off Windows).
    pub handles: bool,
    /// A Session column.
    pub session: bool,
    /// An Architecture column.
    pub arch: bool,
    /// A GPU column: per-process GPU use for every process (Windows).
    pub gpu: bool,
    /// Per-process GPU use in a process's details: Windows, and Linux for the DRM clients TMOP can
    /// read (too few for a column). Not on macOS, which has no per-process source (#243).
    pub gpu_details: bool,
    /// Which process owns a top-level window (the Apps grouping).
    pub window_owner: bool,
    /// A Network column (sent and received per process; see [`crate::process::netio`]).
    pub network: bool,
    /// "Set affinity" (which logical processors a process may run on): Windows (one processor
    /// group only, see [`Caps::with_groups`]) and Linux; macOS has no supported API.
    pub affinity: bool,
    /// "Properties": the shell's file Properties dialog of the executable (Windows only).
    pub properties: bool,
    /// "Create dump file": a full memory dump through `MiniDumpWriteDump` (Windows only).
    pub dump: bool,
    /// "Send signal": one chosen signal to a process (Linux and macOS).
    pub signals: bool,
}

/// What this build can do; see the module docs. Fields are plain flags so a test can build any
/// combination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// The system inventory backends: System Info, Startup apps, Services, Drivers, Installed
    /// Apps, Connections and Power & Freq.
    pub inventory: bool,
    /// Opening TMOP in place of Windows Task Manager (Settings section, banner, menu item).
    pub taskmgr_replace: bool,
    /// Keeping TMOP in the notification area, with a global shortcut and a start-up entry
    /// (Settings section; see [`crate::tray`]).
    pub tray: bool,
    /// TMOP's own Docker engine (WSL): the Engine tab, its wizard and its settings.
    pub engine: bool,
    /// The Windows Disk Cleanup handlers in Clean up.
    pub volcache: bool,
    /// The MFT fast scan of Disk Space.
    pub mft: bool,
    /// "Restart as administrator" and the not-elevated banner of Disk Space.
    pub elevate_relaunch: bool,
    /// The screensaver feature (`--features screensaver`) is built for this OS.
    pub screensaver: bool,
    /// Temperatures.
    pub thermal: bool,
    /// The opt-in CPU temperature through the PawnIO driver (its Settings switch).
    pub pawnio: bool,
    /// A live current clock, and with it the clock meters, tiles and graphs (none on macOS, nor on
    /// Linux without cpufreq). A base clock shows in CPU details without it.
    pub clocks: bool,
    /// GPU engines (3D, copy, video ...) beside the total.
    pub gpu_engines: bool,
    /// Committed memory and its limit.
    pub commit_mem: bool,
    pub proc: ProcCaps,
    /// Deleted items can go to a Recycle Bin / Trash (`pro::trash`: the shell, the FreeDesktop
    /// Trash, NSFileManager). Whether a volume has one is asked per item, and an item without
    /// one is never deleted permanently instead.
    pub trash: bool,
    /// Disk Space may delete: the protected-paths classifier, the Trash and the clean up
    /// categories of this OS are in place. Analysis is available either way.
    pub delete_safe: bool,
    /// Window levels (always on top, popout on the desktop) and the header pin. Not on Wayland.
    pub window_levels: bool,
    /// "Run new task" on the Processes page (`crate::launch`).
    pub run_task: bool,
    /// "Run as administrator" in that dialog (the `runas` verb of the shell).
    pub run_task_admin: bool,
}

impl Caps {
    pub const WINDOWS: Caps = Caps {
        inventory: true,
        taskmgr_replace: true,
        tray: true,
        engine: true,
        volcache: true,
        mft: true,
        elevate_relaunch: true,
        screensaver: true,
        thermal: true,
        // The modules refuse every other architecture.
        pawnio: cfg!(target_arch = "x86_64"),
        clocks: true,
        gpu_engines: true,
        commit_mem: true,
        proc: ProcCaps { efficiency: true, realtime: true, suspend: true, not_responding: true, handles: true, session: true, arch: true, gpu: true, gpu_details: true, window_owner: true, network: true, affinity: true, properties: true, dump: true, signals: false },
        trash: true,
        delete_safe: true,
        window_levels: true,
        run_task: true,
        run_task_admin: true,
    };

    pub const LINUX: Caps = Caps {
        inventory: true,
        taskmgr_replace: false,
        tray: false,
        engine: false,
        volcache: false,
        mft: false,
        elevate_relaunch: false,
        screensaver: false,
        thermal: true,
        pawnio: false,
        clocks: true,
        gpu_engines: true,
        commit_mem: true,
        proc: ProcCaps { efficiency: true, realtime: false, suspend: true, not_responding: false, handles: true, session: false, arch: true, gpu: false, gpu_details: true, window_owner: true, network: false, affinity: true, properties: false, dump: false, signals: true },
        trash: true,
        delete_safe: true,
        window_levels: true,
        run_task: true,
        run_task_admin: false,
    };

    pub const MACOS: Caps = Caps {
        inventory: true,
        taskmgr_replace: false,
        tray: false,
        engine: false,
        volcache: false,
        mft: false,
        elevate_relaunch: false,
        screensaver: false,
        thermal: false,
        pawnio: false,
        // No Mac reports a live clock: Apple Silicon none, an Intel Mac only its nominal (base)
        // clock, which CPU details show as "Base speed" (#243, rule 38).
        clocks: false,
        gpu_engines: false,
        commit_mem: false,
        proc: ProcCaps { efficiency: true, realtime: false, suspend: true, not_responding: false, handles: true, session: false, arch: true, gpu: false, gpu_details: false, window_owner: true, network: false, affinity: false, properties: false, dump: false, signals: true },
        trash: true,
        delete_safe: true,
        window_levels: true,
        run_task: true,
        run_task_admin: false,
    };

    /// Targets without a backend: monitoring only.
    pub const OTHER: Caps = Caps {
        inventory: false,
        taskmgr_replace: false,
        tray: false,
        engine: false,
        volcache: false,
        mft: false,
        elevate_relaunch: false,
        screensaver: false,
        thermal: false,
        pawnio: false,
        clocks: false,
        gpu_engines: false,
        commit_mem: false,
        proc: ProcCaps { efficiency: false, realtime: false, suspend: false, not_responding: false, handles: false, session: false, arch: false, gpu: false, gpu_details: false, window_owner: false, network: false, affinity: false, properties: false, dump: false, signals: false },
        trash: false,
        delete_safe: false,
        window_levels: false,
        run_task: false,
        run_task_admin: false,
    };

    /// The constant part for `os`.
    pub const fn for_os(os: Os) -> Caps {
        match os {
            Os::Windows => Self::WINDOWS,
            Os::Linux => Self::LINUX,
            Os::MacOs => Self::MACOS,
            Os::Other => Self::OTHER,
        }
    }

    /// The constant part narrowed by what this session offers. `wayland`: no window levels and
    /// no window owners (X11 `_NET_CLIENT_LIST` only).
    pub const fn probed(os: Os, wayland: bool) -> Caps {
        let mut c = Self::for_os(os);
        if wayland {
            c.window_levels = false;
            c.proc.window_owner = false;
        }
        c
    }

    /// Narrowed by what the metrics backend finds: no clock meters without clocks, no Thermals
    /// without a temperature source.
    pub const fn with_metrics(mut self, probe: crate::metrics::Probe) -> Caps {
        self.clocks &= probe.clocks;
        self.thermal &= probe.thermal;
        self
    }

    /// Narrowed by the processor groups of the machine: an affinity mask covers one group of up
    /// to 64 processors, so with more than one group the action is hidden rather than wrong.
    pub const fn with_groups(mut self, groups: usize) -> Caps {
        self.proc.affinity &= crate::process::affinity::supported_with_groups(groups);
        self
    }

    /// This build on this machine, probed once.
    pub fn get() -> Caps {
        static CAPS: OnceLock<Caps> = OnceLock::new();
        *CAPS.get_or_init(|| Self::probed(OS, super::is_wayland()).with_metrics(crate::metrics::probe()).with_groups(crate::process::affinity::processor_groups()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_has_everything() {
        let w = Caps::WINDOWS;
        let p = w.proc;
        let procs = [p.efficiency, p.realtime, p.suspend, p.not_responding, p.handles, p.session, p.arch, p.gpu, p.window_owner, p.affinity];
        let all = [w.inventory, w.taskmgr_replace, w.tray, w.engine, w.volcache, w.mft, w.elevate_relaunch, w.screensaver, w.thermal, w.clocks, w.gpu_engines, w.commit_mem, w.trash, w.delete_safe, w.window_levels, w.run_task, w.run_task_admin];
        assert!(all.iter().chain(&procs).all(|b| *b));
        assert_eq!(Caps::probed(Os::Windows, false), Caps::WINDOWS);
    }

    #[test]
    fn windows_only_features_are_off_elsewhere_and_delete_needs_a_classifier() {
        for c in [Caps::LINUX, Caps::MACOS, Caps::OTHER] {
            assert!(!(c.taskmgr_replace || c.tray || c.engine || c.volcache || c.mft || c.elevate_relaunch || c.run_task_admin || c.screensaver || c.pawnio || c.proc.network));
            // Only Windows has sign-in sessions: elsewhere no Session column or detail row shows 0 (#243).
            assert!(!c.proc.session);
        }
        // Disk Space deletes where the protected-paths classifier, the Trash and the clean up
        // categories exist (Windows, Linux, macOS); never on a target without them.
        assert_eq!([Caps::WINDOWS.delete_safe, Caps::LINUX.delete_safe, Caps::MACOS.delete_safe, Caps::OTHER.delete_safe], [true, true, true, false]);
        assert_eq!([Caps::LINUX.inventory, Caps::MACOS.inventory, Caps::OTHER.inventory], [true, true, false]);
        assert_eq!([Caps::LINUX.trash, Caps::MACOS.trash, Caps::OTHER.trash], [true, true, false]);
    }

    #[test]
    fn wayland_drops_window_levels_and_owners() {
        let c = Caps::probed(Os::Linux, true);
        assert!(!c.window_levels && !c.proc.window_owner);
        assert_eq!(Caps { window_levels: true, proc: ProcCaps { window_owner: true, ..c.proc }, ..c }, Caps::LINUX);
        assert_eq!(Caps::probed(Os::Linux, false), Caps::LINUX);
    }

    #[test]
    fn metrics_probe_only_narrows() {
        use crate::metrics::Probe;
        let none = Probe { clocks: false, thermal: false };
        let all = Probe { clocks: true, thermal: true };
        let c = Caps::WINDOWS.with_metrics(none);
        assert!(!c.clocks && !c.thermal);
        assert_eq!(Caps { clocks: true, thermal: true, ..c }, Caps::WINDOWS);
        assert_eq!(Caps::WINDOWS.with_metrics(all), Caps::WINDOWS);
        assert!(!Caps::MACOS.with_metrics(all).thermal);
        assert!(Caps::LINUX.with_metrics(Probe { clocks: true, thermal: false }).clocks);
    }

    #[test]
    fn affinity_is_for_windows_and_linux_on_one_processor_group() {
        assert_eq!([Caps::WINDOWS.proc.affinity, Caps::LINUX.proc.affinity, Caps::MACOS.proc.affinity, Caps::OTHER.proc.affinity], [true, true, false, false]);
        assert!(Caps::WINDOWS.with_groups(1).proc.affinity);
        let many = Caps::WINDOWS.with_groups(2);
        assert!(!many.proc.affinity);
        assert_eq!(Caps { proc: ProcCaps { affinity: true, ..many.proc }, ..many }, Caps::WINDOWS);
    }

    #[test]
    fn properties_and_dump_are_windows_only() {
        assert_eq!([Caps::WINDOWS.proc.properties, Caps::LINUX.proc.properties, Caps::MACOS.proc.properties, Caps::OTHER.proc.properties], [true, false, false, false]);
        assert_eq!([Caps::WINDOWS.proc.dump, Caps::LINUX.proc.dump, Caps::MACOS.proc.dump, Caps::OTHER.proc.dump], [true, false, false, false]);
    }

    #[test]
    fn signals_are_for_linux_and_macos() {
        assert_eq!([Caps::WINDOWS.proc.signals, Caps::LINUX.proc.signals, Caps::MACOS.proc.signals, Caps::OTHER.proc.signals], [false, true, true, false]);
    }

    #[test]
    fn get_matches_this_target() {
        let c = Caps::get();
        assert_eq!(c.engine, cfg!(windows));
        assert_eq!(c.delete_safe, cfg!(any(windows, target_os = "linux", target_os = "macos")));
        if cfg!(windows) {
            assert_eq!(c, Caps::WINDOWS);
        }
        assert_eq!(c, Caps::get());
    }
}
