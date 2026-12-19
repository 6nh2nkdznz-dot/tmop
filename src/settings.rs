//! Settings (`settings.json`): TMOP's own schema, grouped by section.
//!
//! * the file is a JSON object `{ "version": 1, "general": {..}, "window": {..},
//!   "appearance": {..}, "graphs": {..}, "popout": {..}, "docker": {..}, "alerts": {..},
//!   "tray": {..} }` with camelCase keys;
//! * an older `version` is upgraded step by step (1→2→…) by [`MIGRATIONS`];
//! * a file without `version` is TMOG's format (`schemaVersion` 12, also what TMOP 0.1 wrote) and
//!   is converted by [`migrate_v12`]; TMOG keys TMOP doesn't implement are dropped;
//! * unknown keys are dropped with a warning; values are type-checked ("expected a boolean", ...);
//! * a file that migrates is rewritten at once; the original is kept as `settings.v<old>.bak`
//!   (TMOG's format: `settings.v12.bak`);
//! * a file from a newer TMOP opens read-only with defaults and is never overwritten;
//! * writes go through a temporary file (`.tmp.`) and a corrupt file is set aside (`.corrupt.`).
//!
//! TMOP stores its file as `settings.json` in [`crate::platform::config_dir`] (Windows:
//! `%LOCALAPPDATA%\TMOP`); on Windows it can import TMOG's file from
//! `%LOCALAPPDATA%\TMOG\Task Manager\settings.json` (read-only).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The schema version this build reads and writes.
pub const VERSION: u32 = 1;

/// `MIGRATIONS[i]` upgrades a version `i + 1` file to version `i + 2`.
const MIGRATIONS: &[fn(&mut Map<String, Value>)] = &[];

/// Maps whose keys are data (column ids, metric ids), not settings, so they are not checked.
const FREE_MAPS: &[&str] = &["window.processTableColumnWidths", "window.tableColumnOrder", "graphs.metricColors", "docker.contexts"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub version: u32,
    pub general: General,
    pub window: Window,
    pub appearance: Appearance,
    pub graphs: Graphs,
    pub popout: Popout,
    pub docker: Docker,
    pub alerts: Alerts,
    pub tray: Tray,
    /// Set when the file is from a newer TMOP, or is an old one that couldn't be backed up:
    /// [`Settings::save`] refuses to overwrite it.
    #[serde(skip)]
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct General {
    /// An [`UpdateSpeed`] token.
    pub update_speed: String,
    /// A page id (`summary`, `processes`, ...).
    pub default_page: String,
    /// `celsius` or `fahrenheit`.
    pub temperature_unit: String,
    pub show_self_in_reports: bool,
    pub per_core_cpu_statistics: bool,
    pub confirm_efficiency_mode: bool,
    pub disk_space_suppress_stop_confirm: bool,
    pub show_full_account_name: bool,
    /// Processes page: new processes flash green and exited ones linger in red. Optional (on).
    pub highlight_processes: bool,
    /// How long that highlight lasts, in seconds (1, 2 or 5). Optional (2).
    pub highlight_seconds: u32,
    /// Windows: read the CPU temperature through the PawnIO driver (opt-in; needs PawnIO
    /// installed and TMOP running as administrator).
    pub pawnio_cpu_temperature: bool,
    /// Low-power mode (#194, see [`crate::lowpower`]): plainer graphs, slower sampling. Overrides
    /// the settings it touches at use and changes none of them.
    pub low_power: bool,
    /// Low-power mode also comes on by itself while the computer runs on its battery.
    pub low_power_on_battery: bool,
    /// Empty means the default recordings folder.
    pub recording_folder: String,
    /// Empty means the temporary folder.
    pub benchmark_folder: String,
    /// Ask GitHub for a newer TMOP release on start, at most once a day (opt-in; see [`crate::update`]).
    pub check_for_updates: bool,
    /// When the last check succeeded, in seconds since 1970 (0: never).
    pub update_last_check: u64,
    /// GitHub repository (`owner/name`) to take updates from; empty means the one this build was
    /// released from (see [`crate::update::repo`]).
    pub update_repo: String,
    /// A release tag the user chose to skip (`v0.8.0`); the start-up check doesn't offer it again.
    pub update_skipped: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Window {
    pub always_on_top: bool,
    pub uptime_visible: bool,
    /// "Group by app" on the Processes page (the key's name predates the tree view).
    pub process_tree: bool,
    /// The Processes page shows the parent/child tree ("Tree view"); while on, it takes the place
    /// of the flat list and of "Group by app". Optional: older files load without it (off).
    pub process_tree_view: bool,
    pub process_table_hidden_columns: Vec<String>,
    pub process_table_column_widths: BTreeMap<String, u32>,
    /// Column ids of the Processes table in the order the user put them; empty means the
    /// default order. Ids this build does not know are ignored, and columns missing from the
    /// list take their default place (see [`crate::ui::table::column_order`]).
    pub process_table_column_order: Vec<String>,
    /// The same for the other tables, keyed by table id (`apps-table`, `docker-containers`, ...);
    /// there the column ids are the column titles.
    pub table_column_order: BTreeMap<String, Vec<String>>,
    pub performance_cpus_expanded: bool,
    /// Show each GPU on its own instead of the grouped view.
    pub gpus_separated: bool,
    /// The main window was maximized when it was last shown; it opens maximized again.
    pub maximized: bool,
    /// Show each physical disk on its own instead of the grouped view.
    pub disks_separated: bool,
    /// Where the main window was last shown neither maximized, minimized nor full screen; it
    /// opens there again (#203). `None` lets the system place it.
    pub position: Option<WindowPos>,
    /// The main window's inner size in points at that time (`[width, height]`).
    pub size: Option<[f32; 2]>,
}

/// Where a window was last shown (#203): the top left of its frame in physical pixels, as the
/// window system reports it (on Windows `GetWindowRect`, which includes the invisible resize
/// border), and the pixels per point it had there. Saved and restored in the same frame of
/// reference, so a restart puts the window back on the same pixel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowPos {
    pub x: i32,
    pub y: i32,
    pub scale: f32,
}

impl Default for WindowPos {
    fn default() -> Self {
        Self { x: 0, y: 0, scale: 1.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Appearance {
    /// `system` (built-in Dark or Light, following Windows) or a palette id (`dark`, `nord`,
    /// a custom `.tmoptheme` id; see [`crate::palette`]).
    pub theme: String,
    /// Front-facing line icons on the sidebar and the summary cards instead of the isometric ones.
    /// Optional: older files load without it (off).
    pub flat_icons: bool,
    pub language: String,
    pub display_font: String,
    /// `#RRGGBB` accent colour that replaces the palette's own; empty keeps the palette's.
    pub accent: String,
    pub bloom: bool,
    pub bloom_level: u32,
    pub high_frequency_visuals: bool,
    pub frame_rate: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Graphs {
    pub color_keyed: bool,
    pub smooth_curves: bool,
    pub dashed_summary: bool,
    pub compressed_time: bool,
    pub history_multiplier: u32,
    pub pixels_per_update: u32,
    /// Metric id (`cpu`, `disk`, `memory`, `network`, `gpu`, `thermal`, `clock`, `power`,
    /// `kernel`) → `#RRGGBB` override; a missing id keeps its built-in colour. Applies only
    /// with `colorKeyed` (see [`crate::ui::theme::MetricColors`]).
    pub metric_colors: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Popout {
    /// A skin id from the catalog.
    pub skin: String,
    pub opacity: f64,
    pub opaque_on_hover: bool,
    /// `off`, `desktop`, `normal` or `topMost`.
    pub mode: String,
    /// The mode to reopen with after `off`.
    pub last_mode: String,
    /// Where the popout was last shown; it opens there again (#203). `None` lets the system
    /// place it.
    pub position: Option<WindowPos>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Docker {
    /// Hides the Docker page in the navigation.
    pub hide_page: bool,
    /// Lists the Docker page even when no Docker is found, to set up TMOP's own engine.
    pub show_page: bool,
    /// Docker context in use; empty means the context selected in the Docker CLI.
    pub active_context: String,
    /// Per-context Docker options, keyed by context name.
    pub contexts: BTreeMap<String, DockerContextSettings>,
    /// Hosts added in TMOP; shown in the host picker next to the Docker CLI contexts.
    pub hosts: Vec<DockerHost>,
    /// Data folder of TMOP's own Docker engine; empty means `engine` in the data dir
    /// (`%LOCALAPPDATA%\TMOP\engine` on Windows).
    pub engine_data_dir: String,
    /// Looks for a newer engine release when the Docker page starts.
    pub engine_update_check: bool,
}

impl Default for Docker {
    fn default() -> Self {
        Self {
            hide_page: false,
            show_page: false,
            active_context: String::new(),
            contexts: BTreeMap::new(),
            hosts: Vec::new(),
            engine_data_dir: String::new(),
            engine_update_check: true,
        }
    }
}

/// Keeping TMOP in the notification area (Windows; see [`crate::tray`]). Added after 0.11.1 without a
/// migration: older files load with everything off, and 0.11 drops the section as unknown (and
/// leaves it out when it saves).
/// "Start with Windows" is not here: the Run entry in the registry is its only record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tray {
    /// Closing or minimizing the main window hides it in the notification area.
    pub keep_running: bool,
    /// Register [`Tray::shortcut`] (only with `keep_running`).
    pub shortcut_enabled: bool,
    /// The combination that brings TMOP to the front, as `Ctrl+Alt+T`
    /// (see [`crate::tray::Shortcut`]); empty until one is chosen.
    pub shortcut: String,
}

/// Per-context Docker options.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DockerContextSettings {
    /// Blocks start, stop, remove and other changes for this context.
    pub read_only: bool,
    /// Shows desktop notifications for container events.
    pub notifications: bool,
}

impl Default for DockerContextSettings {
    /// Read-only off, notifications on.
    fn default() -> Self {
        Self { read_only: false, notifications: true }
    }
}

/// A Docker host added in TMOP. `host` is a Docker host string (`ssh://user@server`, `tcp://server:2375`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DockerHost {
    pub name: String,
    pub host: String,
    pub description: String,
}

/// Desktop notifications when CPU usage, memory usage or the temperature stays above a limit
/// (see [`crate::alerts`]). All off by default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Alerts {
    pub cpu_enabled: bool,
    /// Percent.
    pub cpu_above: u32,
    /// How long the value must stay above the limit.
    pub cpu_seconds: u32,
    pub memory_enabled: bool,
    pub memory_above: u32,
    pub memory_seconds: u32,
    pub temperature_enabled: bool,
    /// Always °C; the Settings page converts to the temperature unit.
    pub temperature_above_c: f64,
    pub temperature_seconds: u32,
}

impl Default for Alerts {
    fn default() -> Self {
        Self {
            cpu_enabled: false,
            cpu_above: 90,
            cpu_seconds: 60,
            memory_enabled: false,
            memory_above: 90,
            memory_seconds: 30,
            temperature_enabled: false,
            temperature_above_c: 90.0,
            temperature_seconds: 30,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            general: General::default(),
            window: Window::default(),
            appearance: Appearance::default(),
            graphs: Graphs::default(),
            popout: Popout::default(),
            docker: Docker::default(),
            alerts: Alerts::default(),
            tray: Tray::default(),
            read_only: false,
        }
    }
}

impl Default for General {
    fn default() -> Self {
        Self {
            update_speed: "medium".into(),
            default_page: "summary".into(),
            temperature_unit: "celsius".into(),
            show_self_in_reports: false,
            per_core_cpu_statistics: false,
            confirm_efficiency_mode: true,
            disk_space_suppress_stop_confirm: false,
            show_full_account_name: false,
            highlight_processes: true,
            highlight_seconds: 2,
            pawnio_cpu_temperature: false,
            low_power: false,
            low_power_on_battery: false,
            recording_folder: String::new(),
            benchmark_folder: String::new(),
            check_for_updates: false,
            update_last_check: 0,
            update_repo: String::new(),
            update_skipped: String::new(),
        }
    }
}

impl Default for Window {
    fn default() -> Self {
        Self {
            always_on_top: false,
            uptime_visible: true,
            process_tree: true,
            process_tree_view: false,
            process_table_hidden_columns: Vec::new(),
            process_table_column_widths: BTreeMap::new(),
            process_table_column_order: Vec::new(),
            table_column_order: BTreeMap::new(),
            performance_cpus_expanded: true,
            gpus_separated: false,
            maximized: false,
            disks_separated: false,
            position: None,
            size: None,
        }
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            flat_icons: false,
            language: "en".into(),
            display_font: "Michroma".into(),
            accent: String::new(),
            bloom: true,
            bloom_level: 7,
            high_frequency_visuals: true,
            frame_rate: 60,
        }
    }
}

impl Default for Graphs {
    fn default() -> Self {
        Self {
            color_keyed: true,
            smooth_curves: true,
            dashed_summary: false,
            compressed_time: true,
            history_multiplier: 15,
            pixels_per_update: 16,
            metric_colors: BTreeMap::new(),
        }
    }
}

impl Default for Popout {
    fn default() -> Self {
        Self { skin: "classic".into(), opacity: 1.0, opaque_on_hover: true, mode: "off".into(), last_mode: "topMost".into(), position: None }
    }
}

/// Sampling cadence: "Fast — 4/sec", "High — 2/sec",
/// "Normal — 1/sec", "Slow — 0.5/sec", "Paused".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateSpeed {
    Fast,
    High,
    Normal,
    Slow,
    Paused,
}

impl UpdateSpeed {
    pub const ALL: [UpdateSpeed; 5] = [Self::Fast, Self::High, Self::Normal, Self::Slow, Self::Paused];

    /// Token mapping: `high` = Fast, `medium` = High, `normal` = Normal, `slow` = Slow,
    /// `paused` = Paused. `fast` and `low` are accepted as aliases.
    pub fn from_token(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "high" | "fast" | "veryhigh" | "realtime" => Self::Fast,
            "medium" => Self::High,
            "slow" => Self::Slow,
            "paused" | "pause" => Self::Paused,
            _ => Self::Normal, // "normal", "low", unknown
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::Fast => "high",
            Self::High => "medium",
            Self::Normal => "normal",
            Self::Slow => "slow",
            Self::Paused => "paused",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast \u{2014} 4/sec",
            Self::High => "High \u{2014} 2/sec",
            Self::Normal => "Normal \u{2014} 1/sec",
            Self::Slow => "Slow \u{2014} 0.5/sec",
            Self::Paused => "Paused",
        }
    }

    pub fn interval(self) -> Option<Duration> {
        match self {
            Self::Fast => Some(Duration::from_millis(250)),
            Self::High => Some(Duration::from_millis(500)),
            Self::Normal => Some(Duration::from_millis(1000)),
            Self::Slow => Some(Duration::from_millis(2000)),
            Self::Paused => None,
        }
    }
}

#[derive(Debug)]
pub enum LoadOutcome {
    Loaded,
    Missing,
    /// Converted from TMOG's format (`schemaVersion` 12).
    MigratedV12,
    /// Upgraded from an older TMOP `version`.
    Upgraded(u32),
    /// `version` is newer than this build: defaults, read-only, the file is left alone.
    Newer(u64),
    /// Migrated, but the original couldn't be backed up: read-only, the file is left alone.
    BackupFailed(String),
    /// Unreadable/invalid JSON, no version or wrong value types; file set aside as `.corrupt.`.
    Corrupt(String),
}

/// The result of reading settings.
#[derive(Debug)]
pub struct Load {
    pub settings: Settings,
    pub outcome: LoadOutcome,
    /// Unknown keys that were dropped, as dotted paths (`graphs.foo`).
    pub unknown_keys: Vec<String>,
}

impl Load {
    fn defaults(outcome: LoadOutcome) -> Self {
        Self { settings: Settings::default(), outcome, unknown_keys: Vec::new() }
    }

    /// One line for the status bar: `<what> (<outcome>)`, plus any dropped keys.
    pub fn describe(&self, what: &str) -> String {
        let mut s = format!("{what} ({:?})", self.outcome);
        if !self.unknown_keys.is_empty() {
            s += &format!("; ignored unknown keys: {}", self.unknown_keys.join(", "));
        }
        s
    }
}

impl Settings {
    pub fn update_speed(&self) -> UpdateSpeed {
        UpdateSpeed::from_token(&self.general.update_speed)
    }

    pub fn fahrenheit(&self) -> bool {
        self.general.temperature_unit.eq_ignore_ascii_case("fahrenheit")
    }

    /// Parses settings JSON of any known version, migrating it to [`VERSION`].
    pub fn from_json(text: &str) -> Result<Load, String> {
        // Editors on Windows (Notepad, PowerShell 5) like to start a UTF-8 file with a BOM.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let Value::Object(mut obj) = v else { return Err("settings root must be an object".into()) };
        let outcome = match obj.get("version").map(Value::as_u64) {
            Some(Some(ver)) if ver == VERSION as u64 => LoadOutcome::Loaded,
            Some(Some(ver)) if ver >= 1 && ver < VERSION as u64 => {
                for step in &MIGRATIONS[ver as usize - 1..] {
                    step(&mut obj);
                }
                LoadOutcome::Upgraded(ver as u32)
            }
            Some(Some(ver)) if ver > VERSION as u64 => {
                let settings = Settings { read_only: true, ..Default::default() };
                return Ok(Load { settings, outcome: LoadOutcome::Newer(ver), unknown_keys: Vec::new() });
            }
            Some(Some(ver)) => return Err(format!("unsupported settings version {ver}")),
            Some(None) => return Err("version must be an unsigned integer".into()),
            None if obj.contains_key("schemaVersion") => {
                obj = migrate_v12(&obj);
                LoadOutcome::MigratedV12
            }
            None => return Err("settings file has no version".into()),
        };
        obj.insert("version".into(), VERSION.into());
        let mut unknown_keys = Vec::new();
        let Value::Object(shape) = serde_json::to_value(Settings::default()).expect("settings serialize") else { unreachable!() };
        strip_unknown(&mut obj, &shape, "", &mut unknown_keys);
        let mut settings: Settings = serde_json::from_value(Value::Object(obj)).map_err(|e| e.to_string())?;
        settings.popout.opacity = settings.popout.opacity.clamp(0.1, 1.0);
        Ok(Load { settings, outcome, unknown_keys })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("settings serialize")
    }

    /// Loads from `path`, never failing: falls back to defaults.
    pub fn load(path: &Path) -> Load {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return Load::defaults(LoadOutcome::Missing),
        };
        match Self::from_json(&text) {
            Ok(mut load) => {
                let old = match load.outcome {
                    LoadOutcome::MigratedV12 => Some(12),
                    LoadOutcome::Upgraded(v) => Some(v),
                    _ => None,
                };
                // Keep the original, then write the migrated file so it migrates only once.
                // Without a backup the original must never be overwritten, so go read-only.
                if let Some(v) = old {
                    match backup(path, v, &text) {
                        Ok(()) => {
                            let _ = load.settings.save(path);
                        }
                        Err(e) => {
                            load.settings.read_only = true;
                            load.outcome = LoadOutcome::BackupFailed(e.to_string());
                        }
                    }
                }
                load
            }
            Err(e) => {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let mut bad = path.as_os_str().to_owned();
                bad.push(format!(".corrupt.{stamp}"));
                let _ = std::fs::rename(path, PathBuf::from(bad));
                Load::defaults(LoadOutcome::Corrupt(e))
            }
        }
    }

    /// Atomic save: write `<path>.tmp.<pid>` then rename over the target.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if self.read_only {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "settings are read-only; the file is not overwritten"));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".tmp.{}", std::process::id()));
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, self.to_json())?;
        std::fs::rename(&tmp, path)
    }
}

/// How many `.bak` names [`backup`] tries before giving up.
const BACKUP_SLOTS: u32 = 10;

/// Writes `text` to `settings.v<v>.bak` next to `path`, never replacing an existing backup:
/// if that name is taken it uses `settings.v<v>.1.bak`, `.2.bak`, ...
fn backup(path: &Path, v: u32, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    for n in 0..BACKUP_SLOTS {
        let ext = if n == 0 { format!("v{v}.bak") } else { format!("v{v}.{n}.bak") };
        let bak = path.with_extension(ext);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&bak) {
            Ok(mut f) => {
                return f.write_all(text.as_bytes()).inspect_err(|_| {
                    let _ = std::fs::remove_file(&bak);
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{BACKUP_SLOTS} v{v} backups already exist")))
}

/// TMOG `schemaVersion` 12 key → TMOP `section.key`. TMOP 0.1 wrote the same format and kept
/// its own extra keys (`popoutMode`, `recordingFolder`, ...) at the top level. Other keys are dropped.
const V12_KEYS: &[(&str, &str)] = &[
    ("updateSpeed", "general.updateSpeed"),
    ("defaultPage", "general.defaultPage"),
    ("temperatureUnit", "general.temperatureUnit"),
    ("showSelfInReports", "general.showSelfInReports"),
    ("perCoreCpuStatistics", "general.perCoreCpuStatistics"),
    ("confirmEfficiencyMode", "general.confirmEfficiencyMode"),
    ("diskSpaceSuppressStopConfirm", "general.diskSpaceSuppressStopConfirm"),
    ("showFullAccountName", "general.showFullAccountName"),
    ("recordingFolder", "general.recordingFolder"),
    ("benchmarkFolder", "general.benchmarkFolder"),
    ("alwaysOnTop", "window.alwaysOnTop"),
    ("uptimeVisible", "window.uptimeVisible"),
    ("processTreeEnabled", "window.processTree"),
    ("processTableHiddenColumns", "window.processTableHiddenColumns"),
    ("processTableColumnWidths", "window.processTableColumnWidths"),
    ("performanceCpusExpanded", "window.performanceCpusExpanded"),
    ("theme", "appearance.theme"),
    ("applicationFont", "appearance.displayFont"),
    ("visualBloom", "appearance.bloom"),
    ("visualBloomLevel", "appearance.bloomLevel"),
    ("highFrequencyVisuals", "appearance.highFrequencyVisuals"),
    ("visualFrameRate", "appearance.frameRate"),
    ("colorKeyedGraphs", "graphs.colorKeyed"),
    ("smoothGraphCurves", "graphs.smoothCurves"),
    ("dashedSummaryGraphLines", "graphs.dashedSummary"),
    ("compressedGraphTime", "graphs.compressedTime"),
    ("graphHistoryMultiplier", "graphs.historyMultiplier"),
    ("graphPixelsPerUpdate", "graphs.pixelsPerUpdate"),
    ("popoutSkin", "popout.skin"),
    ("popoutOpacity", "popout.opacity"),
    ("popoutOpaqueOnHover", "popout.opaqueOnHover"),
    ("popoutMode", "popout.mode"),
    ("popoutLastMode", "popout.lastMode"),
    // Written by TMOP builds with Docker support before the grouped schema.
    ("dockerHidePage", "docker.hidePage"),
    ("dockerActiveContext", "docker.activeContext"),
    ("dockerContexts", "docker.contexts"),
    ("dockerHosts", "docker.hosts"),
    ("engineDataDir", "docker.engineDataDir"),
    ("engineUpdateCheck", "docker.engineUpdateCheck"),
];

/// Converts a TMOG-format object to a version 1 object.
fn migrate_v12(old: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("version".into(), 1.into());
    for (from, to) in V12_KEYS {
        if let Some(v) = old.get(*from) {
            let (section, key) = to.split_once('.').expect("section.key");
            let sec = out.entry(section).or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(sec) = sec {
                sec.insert(key.into(), v.clone());
            }
        }
    }
    out
}

/// Removes the keys of `obj` that `shape` (the serialized defaults) doesn't have, recording
/// their dotted paths in `unknown`. Values of the wrong type are left for serde to reject.
fn strip_unknown(obj: &mut Map<String, Value>, shape: &Map<String, Value>, prefix: &str, unknown: &mut Vec<String>) {
    obj.retain(|k, v| {
        let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match (shape.get(k), v) {
            (None, _) => {
                unknown.push(path);
                false
            }
            (Some(Value::Object(sub)), Value::Object(m)) if !FREE_MAPS.contains(&path.as_str()) => {
                strip_unknown(m, sub, &path, unknown);
                true
            }
            _ => true,
        }
    });
}

/// One-time move of the pre-rename data folder (`%LOCALAPPDATA%\tmog-rs`: settings, skins,
/// recordings) to `%LOCALAPPDATA%\TMOP`. Does nothing when the new folder already exists, and
/// nothing off Windows, where the old folder never existed.
pub fn migrate_legacy_dir() {
    let Some(old) = crate::platform::legacy_data_dir() else { return };
    let new = crate::platform::data_dir();
    if old.is_dir() && !new.exists() {
        let _ = std::fs::rename(&old, &new);
    }
}

/// `settings.json` in [`crate::platform::config_dir`] (Windows: `%LOCALAPPDATA%\TMOP\settings.json`).
pub fn default_path() -> PathBuf {
    crate::platform::config_dir().join("settings.json")
}

/// TMOG's settings file, used only for one-way import; `None` off Windows, where TMOG never ran.
pub fn tmog_path() -> Option<PathBuf> {
    crate::platform::tmog_dir().map(|d| d.join("Task Manager").join("settings.json"))
}

/// Reads TMOG's settings file and converts it (never modifies it).
pub fn import_tmog() -> Result<Load, String> {
    let path = tmog_path().ok_or("TMOG settings exist only on Windows")?;
    std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| Settings::from_json(&t))
}

/// The settings after "Import TMOG settings" replaced `current` with `imported`. What TMOG has
/// no say over is kept: a read-only file stays protected, and the `tray` section stays, since
/// the tray icon, the shortcut and the Run entry of this TMOP stay in place too.
pub fn after_import(current: &Settings, imported: Settings) -> Settings {
    Settings { read_only: current.read_only, tray: current.tray.clone(), ..imported }
}

/// Loads TMOP's settings; on first run imports TMOG's file if present.
pub fn load_or_import() -> (Settings, String) {
    let own = default_path();
    let (load, line) = if own.exists() {
        let load = Settings::load(&own);
        let line = load.describe(&format!("settings: {}", own.display()));
        (load, line)
    } else if let Some(tmog) = tmog_path().filter(|p| p.exists()) {
        let load = import_tmog().unwrap_or_else(|e| Load::defaults(LoadOutcome::Corrupt(e)));
        let _ = load.settings.save(&own);
        let line = load.describe(&format!("settings imported from {}", tmog.display()));
        (load, line)
    } else {
        return (Settings::default(), "settings: defaults".into());
    };
    if !load.unknown_keys.is_empty() {
        eprintln!("{line}");
    }
    (load.settings, line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TMOG `schemaVersion` 12 file as TMOG and TMOP 0.1 wrote it.
    const SAMPLE: &str = r#"{"schemaVersion":12,"theme":"system","temperatureUnit":"celsius","applicationFont":"Michroma","applicationLanguage":"","visualBloom":true,"visualBloomLevel":7,"colorKeyedGraphs":true,"dashedSummaryGraphLines":false,"smoothGraphCurves":true,"highFrequencyVisuals":true,"visualFrameRate":60,"showSelfInReports":false,"perCoreCpuStatistics":false,"defaultPage":"summary","updateSpeed":"medium","graphPixelsPerUpdate":16,"compressedGraphTime":true,"graphHistoryMultiplier":15,"alwaysOnTop":false,"hideWhenMinimized":false,"showFullAccountName":false,"showAllAccountHistory":false,"confirmEfficiencyMode":true,"diskSpaceSuppressStopConfirm":false,"uptimeVisible":true,"popoutOpacity":1,"popoutOpaqueOnHover":true,"checkForUpdatesOnStart":true,"autoUpdateOnStart":false,"showSettingsAsDialog":false,"processTableHiddenColumns":[],"processTableColumnWidths":{},"diskLights.colors":"disk-71ca69de6ab42773=red","diskLights.durationMs":"35","diskLights.initialized":"true","diskLights.monitored":"disk-71ca69de6ab42773","diskLights.order":"disk-71ca69de6ab42773","mainWindowPlacement":"0,0,1920,1080,52,52,1372,881,1","popoutBoundsBySkin":"","popoutSkin":"com.tmog.console"}"#;

    fn parse(text: &str) -> Load {
        Settings::from_json(text).unwrap()
    }

    #[test]
    fn a_leading_bom_is_ignored() {
        let text = r#"{"version":1,"window":{"alwaysOnTop":true}}"#;
        let plain = parse(text);
        let bom = parse(&format!("\u{feff}{text}"));
        assert_eq!(plain.settings, bom.settings);
        assert!(bom.settings.window.always_on_top);
    }

    #[test]
    fn migrates_v12_sample() {
        let load = parse(SAMPLE);
        assert!(matches!(load.outcome, LoadOutcome::MigratedV12));
        assert!(load.unknown_keys.is_empty(), "dropped TMOG keys are not warnings: {:?}", load.unknown_keys);
        let s = load.settings;
        assert_eq!(s.version, VERSION);
        assert_eq!(s.update_speed(), UpdateSpeed::High);
        assert_eq!(s.popout.skin, "com.tmog.console");
        assert_eq!(s.popout.opacity, 1.0);
        assert_eq!(s.appearance.display_font, "Michroma");
        assert!(s.graphs.color_keyed && s.graphs.smooth_curves && !s.graphs.dashed_summary);
        // TMOG's checkForUpdatesOnStart (on by default there) doesn't turn on TMOP's opt-in check.
        assert!(!s.general.check_for_updates);
        // Unimplemented TMOG keys are gone from the written file.
        let out: Map<String, Value> = serde_json::from_str(&s.to_json()).unwrap();
        let keys: Vec<&str> = out.keys().map(String::as_str).collect();
        assert_eq!(keys, ["version", "general", "window", "appearance", "graphs", "popout", "docker", "alerts", "tray"]);
        assert!(!s.to_json().contains("diskLights"));
    }

    #[test]
    fn migrates_v12_values_and_tmop_extras() {
        let v12 = r#"{"schemaVersion":12,"theme":"light","applicationFont":"Consolas","colorKeyedGraphs":false,"smoothGraphCurves":false,"dashedSummaryGraphLines":true,"popoutSkin":"neon","popoutOpacity":0.5,"popoutMode":"desktop","popoutLastMode":"normal","recordingFolder":"D:\\rec","benchmarkFolder":"D:\\bench","processTreeEnabled":false,"performanceCpusExpanded":false,"processTableColumnWidths":{"cpu":80},"alwaysOnTop":true}"#;
        let s = parse(v12).settings;
        assert_eq!((s.appearance.theme.as_str(), s.appearance.display_font.as_str()), ("light", "Consolas"));
        assert!(!s.graphs.color_keyed && !s.graphs.smooth_curves && s.graphs.dashed_summary);
        assert_eq!((s.popout.skin.as_str(), s.popout.opacity), ("neon", 0.5));
        assert_eq!((s.popout.mode.as_str(), s.popout.last_mode.as_str()), ("desktop", "normal"));
        assert_eq!((s.general.recording_folder.as_str(), s.general.benchmark_folder.as_str()), ("D:\\rec", "D:\\bench"));
        assert!(!s.window.process_tree && !s.window.performance_cpus_expanded && s.window.always_on_top);
        assert_eq!(s.window.process_table_column_widths.get("cpu"), Some(&80));
        // A TMOG file with another schemaVersion is converted the same way, never reset.
        let s = parse(r#"{"schemaVersion":11,"theme":"dark"}"#).settings;
        assert_eq!(s.appearance.theme, "dark");
    }

    /// `appearance.accent` is new: files without it load with the palette's own accent, and a
    /// colour round-trips.
    #[test]
    fn accent_is_optional() {
        let load = parse(r#"{"version":1,"appearance":{"theme":"dark"}}"#);
        assert_eq!((load.settings.appearance.theme.as_str(), load.settings.appearance.accent.as_str()), ("dark", ""));
        let mut s = Settings::default();
        s.appearance.accent = "#8B9CFF".into();
        assert_eq!(parse(&s.to_json()).settings.appearance.accent, "#8B9CFF");
    }

    /// The column orders are new: version 1 files without them load unchanged in the default
    /// order (no migration), and table ids are data, not unknown keys.
    #[test]
    fn column_orders_are_optional() {
        let old = r#"{"version":1,"window":{"processTree":false,"processTableHiddenColumns":["handles"],"processTableColumnWidths":{"cpu":80}}}"#;
        let load = parse(old);
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
        let w = &load.settings.window;
        assert!(w.process_table_column_order.is_empty() && w.table_column_order.is_empty());
        assert_eq!((w.process_tree, w.process_table_hidden_columns.as_slice()), (false, ["handles".to_string()].as_slice()));
        assert!(parse(SAMPLE).settings.window.process_table_column_order.is_empty(), "TMOG files keep the default order");
        let load = parse(r#"{"version":1,"window":{"processTableColumnOrder":["name","memory","cpu"],"tableColumnOrder":{"apps-table":["Name","Size"],"docker-volumes":[]}}}"#);
        assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
        let w = &load.settings.window;
        assert_eq!(w.process_table_column_order, ["name", "memory", "cpu"]);
        assert_eq!(w.table_column_order["apps-table"], ["Name", "Size"]);
        assert!(Settings::from_json(r#"{"version":1,"window":{"tableColumnOrder":{"apps-table":"Name"}}}"#).is_err());
    }

    /// `window.maximized` is new: files without it load as not maximized, and it round-trips.
    #[test]
    fn maximized_is_optional() {
        let load = parse(r#"{"version":1,"window":{"alwaysOnTop":true}}"#);
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.unknown_keys.is_empty());
        assert!(load.settings.window.always_on_top && !load.settings.window.maximized);
        let mut s = Settings::default();
        s.window.maximized = true;
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["window"]["maximized"], true);
        assert!(parse(&s.to_json()).settings.window.maximized);
        assert!(Settings::from_json(r#"{"version":1,"window":{"maximized":"yes"}}"#).is_err());
        // TMOG's format has no such key (its `mainWindowPlacement` is dropped).
        assert!(!parse(SAMPLE).settings.window.maximized);
    }

    /// The windows' places (#203) are new: files without them let the system place the windows,
    /// and they round-trip without warnings.
    #[test]
    fn window_places_round_trip() {
        let old = parse(r#"{"version":1,"window":{"maximized":true},"popout":{"skin":"classic"}}"#).settings;
        assert_eq!((old.window.position, old.window.size, old.popout.position), (None, None, None));
        assert_eq!(parse(SAMPLE).settings.window.position, None, "TMOG's placement is not taken over");
        let mut s = Settings::default();
        s.window.position = Some(WindowPos { x: -7, y: 52, scale: 1.25 });
        s.window.size = Some([1320.0, 860.4]);
        s.popout.position = Some(WindowPos { x: 1500, y: 120, scale: 1.0 });
        let load = parse(&s.to_json());
        assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
        assert_eq!(load.settings, s);
        // A hand-edited place missing a key still loads.
        let partial = parse(r#"{"version":1,"window":{"position":{"x":10,"y":20}}}"#).settings;
        assert_eq!(partial.window.position, Some(WindowPos { x: 10, y: 20, scale: 1.0 }));
    }

    #[test]
    fn v1_round_trips() {
        let mut s = Settings::default();
        s.general.update_speed = "high".into();
        s.window.process_table_hidden_columns = vec!["handles".into()];
        s.window.process_table_column_widths.insert("name".into(), 240);
        s.window.process_table_column_order = vec!["name".into(), "memory".into(), "cpu".into()];
        s.window.table_column_order.insert("conn-table".into(), vec!["Process".into(), "State".into()]);
        s.appearance.theme = "dark".into();
        s.graphs.metric_colors.insert("cpu".into(), "#4fb4ff".into());
        s.popout.mode = "topMost".into();
        let load = parse(&s.to_json());
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.unknown_keys.is_empty());
        assert_eq!(load.settings, s);
    }

    #[test]
    fn unknown_keys_are_dropped_with_a_warning() {
        let load = parse(r#"{"version":1,"foo":1,"graphs":{"colorKeyed":false,"bar":true},"window":{"processTableColumnWidths":{"cpu":80}},"schemaVersion":12}"#);
        assert_eq!(load.unknown_keys, ["foo", "graphs.bar", "schemaVersion"]);
        assert!(!load.settings.graphs.color_keyed);
        // Free maps keep their keys.
        assert_eq!(load.settings.window.process_table_column_widths.get("cpu"), Some(&80));
        assert!(load.describe("settings").ends_with("ignored unknown keys: foo, graphs.bar, schemaVersion"));
        assert!(!load.settings.to_json().contains("foo"));
    }

    #[test]
    fn metric_colors_serialise_under_graphs() {
        let mut s = Settings::default();
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["graphs"]["metricColors"], serde_json::json!({}), "no overrides by default");
        s.graphs.metric_colors.insert("disk".into(), "#112233".into());
        s.graphs.metric_colors.insert("kernel".into(), "#AABBCC".into());
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["graphs"]["metricColors"], serde_json::json!({"disk": "#112233", "kernel": "#AABBCC"}));
        let load = parse(r##"{"version":1,"graphs":{"metricColors":{"cpu":"#010203","power":"#fff"}}}"##);
        assert!(load.unknown_keys.is_empty());
        assert_eq!(load.settings.graphs.metric_colors.get("cpu").map(String::as_str), Some("#010203"));
        assert_eq!(load.settings.graphs.metric_colors.get("power").map(String::as_str), Some("#fff"));
        assert!(Settings::from_json(r#"{"version":1,"graphs":{"metricColors":{"cpu":7}}}"#).is_err());
    }

    #[test]
    fn type_errors_are_rejected() {
        assert!(Settings::from_json(r#"{"version":1,"window":{"alwaysOnTop":"yes"}}"#).is_err());
        assert!(Settings::from_json(r#"{"version":1,"graphs":true}"#).is_err());
        assert!(Settings::from_json(r#"{"version":"1"}"#).is_err());
        assert!(Settings::from_json(r#"{"schemaVersion":12,"alwaysOnTop":"yes"}"#).is_err());
        assert!(Settings::from_json("{}").is_err());
        assert!(Settings::from_json("[]").is_err());
    }

    /// A key added without a migration: a file written before it loads with the default, and the
    /// key is known once written.
    #[test]
    fn disks_separated_is_off_until_set() {
        let old = parse(r#"{"version":1,"window":{"gpusSeparated":true}}"#);
        assert!(old.settings.window.gpus_separated && !old.settings.window.disks_separated);
        let set = parse(r#"{"version":1,"window":{"disksSeparated":true}}"#);
        assert!(set.settings.window.disks_separated && !set.settings.window.gpus_separated);
        assert!(set.unknown_keys.is_empty(), "{:?}", set.unknown_keys);
        assert!(parse(&set.settings.to_json()).settings.window.disks_separated);
    }

    /// `appearance.flatIcons` is new (no migration): an older file loads with the isometric icons, the
    /// key is known once written and it survives a save and load.
    #[test]
    fn navigation_language_round_trip() {
        let old = parse(r#"{"version":1,"appearance":{"theme":"dark"}}"#);
        assert_eq!(old.settings.appearance.language, "en");
        let set = parse(r#"{"version":1,"appearance":{"language":"zh-CN","flatIcons":true}}"#);
        assert!(set.unknown_keys.is_empty());
        let back = parse(&set.settings.to_json());
        assert_eq!(back.settings.appearance.language, "zh-CN");
        assert!(back.settings.appearance.flat_icons && back.unknown_keys.is_empty());
    }

    #[test]
    fn flat_icons_is_off_until_set() {
        let old = parse(r#"{"version":1,"appearance":{"theme":"dark"}}"#);
        assert!(!old.settings.appearance.flat_icons);
        assert!(old.unknown_keys.is_empty(), "{:?}", old.unknown_keys);
        assert!(!parse(r#"{"version":1}"#).settings.appearance.flat_icons);
        let set = parse(r#"{"version":1,"appearance":{"flatIcons":true}}"#);
        assert!(set.settings.appearance.flat_icons);
        assert!(set.unknown_keys.is_empty(), "{:?}", set.unknown_keys);
        let back = parse(&set.settings.to_json());
        assert!(back.settings.appearance.flat_icons && back.unknown_keys.is_empty(), "{:?}", back.unknown_keys);
        assert_eq!(back.settings, set.settings);
    }

    /// `window.processTreeView` is new (no migration): older files load with the tree view off and
    /// "Group by app" as saved, and the key round-trips.
    #[test]
    fn process_tree_view_is_optional() {
        let old = parse(r#"{"version":1,"window":{"processTree":false}}"#);
        assert!(matches!(old.outcome, LoadOutcome::Loaded));
        assert!(old.unknown_keys.is_empty(), "{:?}", old.unknown_keys);
        assert!(!old.settings.window.process_tree_view && !old.settings.window.process_tree);
        assert!(!parse(SAMPLE).settings.window.process_tree_view, "TMOG files have no tree view");
        let set = parse(r#"{"version":1,"window":{"processTreeView":true}}"#);
        assert!(set.unknown_keys.is_empty(), "{:?}", set.unknown_keys);
        assert!(set.settings.window.process_tree_view && set.settings.window.process_tree);
        let mut s = Settings::default();
        s.window.process_tree_view = true;
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["window"]["processTreeView"], true);
        assert_eq!(parse(&s.to_json()).settings, s);
        assert!(Settings::from_json(r#"{"version":1,"window":{"processTreeView":"yes"}}"#).is_err());
    }

    /// `general.highlightProcesses` and `general.highlightSeconds` are new (no migration): an older
    /// file loads unchanged with the highlight on for 2 s, and both keys round-trip.
    #[test]
    fn process_highlight_is_optional() {
        let old = r#"{"version":1,"general":{"updateSpeed":"slow","showSelfInReports":true},"window":{"processTree":false}}"#;
        let load = parse(old);
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
        let g = &load.settings.general;
        assert!(g.highlight_processes && g.highlight_seconds == 2);
        assert!(g.show_self_in_reports && g.update_speed == "slow" && !load.settings.window.process_tree, "the old keys are kept");
        let expected = Settings { general: General { update_speed: "slow".into(), show_self_in_reports: true, ..General::default() }, window: Window { process_tree: false, ..Window::default() }, ..Settings::default() };
        assert_eq!(load.settings, expected, "nothing else changes");
        let s = parse(SAMPLE).settings;
        assert!(s.general.highlight_processes && s.general.highlight_seconds == 2, "TMOG files take the defaults");
        let mut s = Settings::default();
        s.general.highlight_processes = false;
        s.general.highlight_seconds = 5;
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!((out["general"]["highlightProcesses"].clone(), out["general"]["highlightSeconds"].clone()), (Value::Bool(false), Value::from(5)));
        let back = parse(&s.to_json());
        assert!(back.unknown_keys.is_empty());
        assert_eq!(back.settings, s);
        assert!(Settings::from_json(r#"{"version":1,"general":{"highlightSeconds":"2"}}"#).is_err());
        assert!(Settings::from_json(r#"{"version":1,"general":{"highlightProcesses":1}}"#).is_err());
    }

    /// The `tray` section is new: files without it (0.11 and TMOG's) load with tray mode off and
    /// no shortcut, its keys are known once written, and they round-trip.
    /// An import of TMOG's settings replaces everything TMOG knows, but keeps tray mode (whose
    /// icon, shortcut and Run entry stay in place) and the read-only protection.
    #[test]
    fn import_keeps_tray_and_read_only() {
        let tray = Tray { keep_running: true, shortcut_enabled: true, shortcut: "Ctrl+Alt+T".into() };
        let current = Settings { tray: tray.clone(), read_only: true, ..Default::default() };
        let imported = parse(SAMPLE).settings;
        assert_eq!(imported.tray, Tray::default());
        let after = after_import(&current, imported.clone());
        assert_eq!(after.tray, tray);
        assert!(after.read_only);
        assert_eq!(Settings { tray: Tray::default(), read_only: false, ..after }, imported);
    }

    /// The low-power keys (#194) are new in `general`: older files load with both off, the keys
    /// are known once written, and they round-trip.
    #[test]
    fn low_power_is_off_until_set() {
        for old in [r#"{"version":1,"general":{"updateSpeed":"fast"}}"#, SAMPLE] {
            let load = parse(old);
            assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
            assert!(!load.settings.general.low_power && !load.settings.general.low_power_on_battery);
        }
        let load = parse(r#"{"version":1,"general":{"lowPower":true}}"#);
        assert!(matches!(load.outcome, LoadOutcome::Loaded) && load.unknown_keys.is_empty());
        assert!(load.settings.general.low_power && !load.settings.general.low_power_on_battery);
        let s = Settings { general: General { low_power: true, low_power_on_battery: true, ..General::default() }, ..Default::default() };
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!((&out["general"]["lowPower"], &out["general"]["lowPowerOnBattery"]), (&Value::Bool(true), &Value::Bool(true)));
        let load = parse(&s.to_json());
        assert!(load.unknown_keys.is_empty());
        assert_eq!(load.settings, s);
        assert!(Settings::from_json(r#"{"version":1,"general":{"lowPower":"yes"}}"#).is_err());
    }

    #[test]
    fn tray_is_off_until_set() {
        for old in [r#"{"version":1,"window":{"alwaysOnTop":true}}"#, SAMPLE] {
            let load = parse(old);
            assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
            assert_eq!(load.settings.tray, Tray::default());
            assert!(!load.settings.tray.keep_running && !load.settings.tray.shortcut_enabled && load.settings.tray.shortcut.is_empty());
        }
        let load = parse(r#"{"version":1,"tray":{"keepRunning":true}}"#);
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.settings.tray.keep_running && !load.settings.tray.shortcut_enabled);
        let s = Settings { tray: Tray { keep_running: true, shortcut_enabled: true, shortcut: "Ctrl+Alt+T".into() }, ..Default::default() };
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["tray"], serde_json::json!({"keepRunning": true, "shortcutEnabled": true, "shortcut": "Ctrl+Alt+T"}));
        let load = parse(&s.to_json());
        assert!(load.unknown_keys.is_empty());
        assert_eq!(load.settings, s);
        assert!(Settings::from_json(r#"{"version":1,"tray":{"keepRunning":"yes"}}"#).is_err());
        // An unknown key inside the section is dropped like any other.
        assert_eq!(parse(r#"{"version":1,"tray":{"startHidden":true}}"#).unknown_keys, ["tray.startHidden"]);
    }

    #[test]
    fn missing_keys_take_defaults() {
        let s = parse(r#"{"version":1,"appearance":{"theme":"dark"}}"#).settings;
        assert_eq!(s.appearance.theme, "dark");
        assert_eq!(s.appearance.display_font, "Michroma");
        assert_eq!(s.graphs.history_multiplier, 15);
        assert_eq!(s.popout, Popout::default());
    }

    #[test]
    fn save_and_load_file() {
        let dir = std::env::temp_dir().join(format!("tmop-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.general.update_speed = "high".into();
        s.window.process_table_hidden_columns = vec!["handles".into()];
        s.save(&path).unwrap();
        let load = Settings::load(&path);
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert_eq!(load.settings, s);
        std::fs::write(&path, "{ not json").unwrap();
        let load = Settings::load(&path);
        assert!(matches!(load.outcome, LoadOutcome::Corrupt(_)));
        assert_eq!(load.settings, Settings::default());
        assert!(!path.exists(), "corrupt file should have been set aside");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v12_file_migrates_once_and_keeps_a_backup() {
        let dir = std::env::temp_dir().join(format!("tmop-settings-v12-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, SAMPLE).unwrap();
        let first = Settings::load(&path);
        assert!(matches!(first.outcome, LoadOutcome::MigratedV12));
        assert_eq!(std::fs::read_to_string(dir.join("settings.v12.bak")).unwrap(), SAMPLE);
        // The file on disk is version 1 now, so the next load doesn't migrate again.
        let second = Settings::load(&path);
        assert!(matches!(second.outcome, LoadOutcome::Loaded));
        assert_eq!(second.settings, first.settings);
        // A later v12 file (TMOP 0.1 run again) never replaces the first backup.
        let later = r#"{"schemaVersion":12,"theme":"dark"}"#;
        std::fs::write(&path, later).unwrap();
        assert!(matches!(Settings::load(&path).outcome, LoadOutcome::MigratedV12));
        assert_eq!(std::fs::read_to_string(dir.join("settings.v12.bak")).unwrap(), SAMPLE);
        assert_eq!(std::fs::read_to_string(dir.join("settings.v12.1.bak")).unwrap(), later);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_without_a_backup_is_read_only() {
        let dir = std::env::temp_dir().join(format!("tmop-settings-nobak-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, SAMPLE).unwrap();
        for n in 0..BACKUP_SLOTS {
            let ext = if n == 0 { "v12.bak".to_string() } else { format!("v12.{n}.bak") };
            std::fs::write(path.with_extension(ext), "taken").unwrap();
        }
        let load = Settings::load(&path);
        assert!(matches!(load.outcome, LoadOutcome::BackupFailed(_)));
        assert!(load.settings.read_only);
        assert_eq!(load.settings.popout.skin, "com.tmog.console", "migrated values are still used");
        assert!(load.settings.save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SAMPLE, "an original without a backup must not be touched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_version_is_read_only_and_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("tmop-settings-newer-{}", std::process::id()));
        let path = dir.join("settings.json");
        let newer = r#"{"version":99,"appearance":{"theme":"dark"},"futureSection":{}}"#;
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, newer).unwrap();
        let load = Settings::load(&path);
        assert!(matches!(load.outcome, LoadOutcome::Newer(99)));
        assert!(load.settings.read_only);
        assert_eq!(load.settings.appearance, Appearance::default());
        let mut s = load.settings;
        s.window.always_on_top = true;
        assert!(s.save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer, "a newer file must not be touched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installed_tmog_settings_parse_when_present() {
        let Some(Ok(text)) = tmog_path().map(std::fs::read_to_string) else { return };
        let load = Settings::from_json(&text).expect("TMOG settings should parse");
        assert!(matches!(load.outcome, LoadOutcome::MigratedV12));
    }

    #[test]
    fn alerts_are_off_by_default_and_an_old_file_loads_unchanged() {
        let d = Alerts::default();
        assert!(!d.cpu_enabled && !d.memory_enabled && !d.temperature_enabled);
        assert_eq!((d.cpu_above, d.cpu_seconds, d.memory_above, d.memory_seconds), (90, 60, 90, 30));
        assert_eq!((d.temperature_above_c, d.temperature_seconds), (90.0, 30));
        // A file written before Alerts existed: no "alerts" section, and the rest is untouched.
        let load = parse(r#"{"version":1,"general":{"updateSpeed":"high"},"graphs":{"colorKeyed":false}}"#);
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.unknown_keys.is_empty());
        assert_eq!(load.settings.version, VERSION);
        assert_eq!(load.settings.alerts, d);
        assert_eq!(load.settings.update_speed(), UpdateSpeed::from_token("high"));
        assert!(!load.settings.graphs.color_keyed);
    }

    #[test]
    fn alerts_roundtrip_and_partial_sections_keep_other_defaults() {
        let s = Settings { alerts: Alerts { cpu_enabled: true, cpu_above: 80, cpu_seconds: 120, memory_enabled: true, memory_above: 70, memory_seconds: 10, temperature_enabled: true, temperature_above_c: 75.5, temperature_seconds: 45 }, ..Default::default() };
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["alerts"]["cpuEnabled"], true);
        assert_eq!(out["alerts"]["temperatureAboveC"], 75.5);
        let load = parse(&s.to_json());
        assert!(load.unknown_keys.is_empty());
        assert_eq!(load.settings, s);
        let p = parse(r#"{"version":1,"alerts":{"memoryEnabled":true}}"#).settings;
        assert!(p.alerts.memory_enabled && !p.alerts.cpu_enabled);
        assert_eq!((p.alerts.memory_above, p.alerts.memory_seconds, p.alerts.cpu_seconds), (90, 30, 60));
    }

    #[test]
    fn docker_settings_roundtrip() {
        let mut s = Settings::default();
        s.docker.hide_page = true;
        s.docker.show_page = true;
        s.docker.active_context = "work".into();
        s.docker.hosts.push(DockerHost {
            name: "tmop-test-host".into(),
            host: "ssh://nobody@example.invalid".into(),
            description: String::new(),
        });
        s.docker.contexts.insert("work".into(), DockerContextSettings { read_only: true, notifications: false });
        s.docker.contexts.insert("desktop-linux".into(), DockerContextSettings::default());
        s.docker.engine_data_dir = r"D:\tmop-engine".into();
        s.docker.engine_update_check = false;
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["docker"]["contexts"]["work"]["readOnly"], true);
        assert_eq!(out["docker"]["engineDataDir"], r"D:\tmop-engine");
        let load = parse(&s.to_json());
        assert!(matches!(load.outcome, LoadOutcome::Loaded));
        assert!(load.unknown_keys.is_empty(), "context names are data: {:?}", load.unknown_keys);
        assert_eq!(load.settings, s);
    }

    #[test]
    fn docker_settings_default_when_absent() {
        let s = parse(SAMPLE).settings;
        assert_eq!(s.docker, Docker::default());
        assert!(s.docker.engine_update_check, "update check is on by default");
        let s = parse(r#"{"version":1,"docker":{"contexts":{"x":{"readOnly":true}}}}"#).settings;
        assert!(s.docker.contexts["x"].read_only);
        assert!(s.docker.contexts["x"].notifications, "missing notifications defaults to true");
    }

    #[test]
    fn migrates_v12_docker_keys() {
        let v12 = r#"{"schemaVersion":12,"dockerHidePage":true,"dockerActiveContext":"work","dockerContexts":{"work":{"readOnly":true,"notifications":false}},"dockerHosts":[{"name":"nas","host":"ssh://me@nas","description":""}],"engineDataDir":"D:\\e","engineUpdateCheck":false}"#;
        let load = parse(v12);
        assert!(load.unknown_keys.is_empty(), "{:?}", load.unknown_keys);
        let d = load.settings.docker;
        assert!(d.hide_page && !d.engine_update_check);
        assert_eq!((d.active_context.as_str(), d.engine_data_dir.as_str()), ("work", "D:\\e"));
        assert_eq!(d.contexts["work"], DockerContextSettings { read_only: true, notifications: false });
        assert_eq!(d.hosts[0].host, "ssh://me@nas");
    }

    #[test]
    fn update_speed_tokens() {
        for s in UpdateSpeed::ALL {
            assert_eq!(UpdateSpeed::from_token(s.token()), s);
        }
        assert_eq!(UpdateSpeed::Paused.interval(), None);
        assert_eq!(UpdateSpeed::from_token("medium").interval(), Some(Duration::from_millis(500)));
        assert_eq!(UpdateSpeed::from_token("medium").label(), "High \u{2014} 2/sec");
        assert_eq!(UpdateSpeed::from_token("high"), UpdateSpeed::Fast);
    }
}
