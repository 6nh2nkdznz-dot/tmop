//! Inventory pages: System Info, App history, Startup apps, Users and
//! Services.

use super::drivers_page::{driver_like_page, InfoCache};
use super::hardware::{self, Hardware};
use super::kit::{self, category_color, empty_state, section_card, StatTile, STAT_GAP, STAT_TILE_H};
use super::pro_pages::{page_layout, toolbar};
use super::table::{self, cmp_str, Cell, Col, TableState};
use super::theme;
use super::widgets::{self, Button, Icon};
use super::{App, FrameData, Page};
use crate::metrics::reading::{Total, NONE_TEXT};
use crate::metrics::{History, SampleStamps, Series};
use crate::pro::drivers::control::{self, Action, Done, Offer};
use crate::pro::inventory::{keys, Sections, Service, StartupApp};
use crate::pro::Loader;
use crate::process::{format_bytes, format_cpu_time, format_rate, ProcessRow};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Rect, Sense};
use super::widgets::ScrollArea029 as _;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Gap between the blocks of a page (tiles, cards, table).
const BLOCK_GAP: f32 = 16.0;
/// Gap between the section cards of System Info.
const CARD_GAP: f32 = 14.0;
/// Narrowest System Info card; the page has as many columns as fit.
const CARD_MIN_W: f32 = 300.0;
/// Least width of the label column of a System Info card.
const KV_LABEL_W: f32 = 130.0;

pub struct InventoryState {
    pub sysinfo: Loader<Sections>,
    /// Local time (hour, minute, second) of the last successful System Info read.
    pub sysinfo_read_at: Option<(u16, u16, u16)>,
    pub services: Loader<Vec<crate::pro::inventory::Service>>,
    pub services_table: TableState,
    /// Only the services of this process (set by "Go to services" in the Processes menu).
    pub services_pid: Option<u32>,
    /// Description and company of the services looked at in the side panel.
    pub svc_info: InfoCache,
    /// A running Start / Stop / Restart, and the service and action it is for.
    pub svc_action: Loader<Done>,
    pub svc_acting: Option<(Service, Action)>,
    /// The service acted on last, until the list read after the action arrives.
    pub svc_verify: Option<(Service, Action, Done)>,
    /// What the list read after the last action says about the service (page subtitle).
    pub svc_note: Option<String>,
    /// A failed action: (dialog title, the system's message).
    pub svc_error: Option<(String, String)>,
    /// A Stop or Restart waiting for confirmation.
    pub svc_confirm: Option<ServiceConfirm>,
    pub startup: Loader<Vec<StartupApp>>,
    pub startup_table: TableState,
    /// A running Enable / Disable of a startup entry, and the entry as it was before.
    pub startup_switch: Loader<()>,
    pub startup_switching: Option<StartupApp>,
    /// The entry changed last, until the list read after the change arrives.
    pub startup_verify: Option<StartupApp>,
    /// What the list read after the last change says about the entry (page subtitle).
    pub startup_note: Option<String>,
    /// A failed change: (dialog title, the system's message).
    pub startup_error: Option<(String, String)>,
    pub users_table: TableState,
    pub history: AppHistory,
    pub history_table: TableState,
}

impl Default for InventoryState {
    fn default() -> Self {
        Self {
            sysinfo: Loader::default(),
            sysinfo_read_at: None,
            services: Loader::default(),
            services_table: TableState::default(),
            services_pid: None,
            svc_info: InfoCache::default(),
            svc_action: Loader::default(),
            svc_acting: None,
            svc_verify: None,
            svc_note: None,
            svc_error: None,
            svc_confirm: None,
            startup: Loader::default(),
            startup_table: TableState::default(),
            startup_switch: Loader::default(),
            startup_switching: None,
            startup_verify: None,
            startup_note: None,
            startup_error: None,
            // Busiest first, as in the design.
            users_table: TableState::sorted_by(3, true),
            history: AppHistory::default(),
            history_table: TableState::sorted_by(1, true),
        }
    }
}

/// Per-application resource use accumulated since TMOP started.
#[derive(Default)]
pub struct AppHistory {
    /// pid -> (creation time, CPU time at the last sample; `None` where it could not be read).
    seen: HashMap<u32, (i64, Option<u64>)>,
    pub apps: HashMap<String, HistoryEntry>,
    pub since: Option<Instant>,
    /// Recent CPU use (percent of the machine) summed per (account, session) for the Users page.
    /// It is not part of the app history: [`AppHistory::reset`] keeps it.
    pub user_cpu: HashMap<(String, u32), Series>,
    /// When the values of `user_cpu` were taken, for all of them (#242).
    pub user_times: SampleStamps,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryEntry {
    pub name: String,
    pub path: String,
    /// CPU time used while observed (100 ns units). Each figure is what the readings give: a
    /// lower bound when some process of the app could not be read (#243, rule 47).
    pub cpu_time: Total,
    pub io_bytes: Total,
    pub peak_memory: Total,
    pub launches: u32,
    pub running: u32,
    pub last_seen: Option<Instant>,
}

/// How an account is named in the process list.
fn user_label(r: &ProcessRow) -> String {
    r.user.clone().unwrap_or_else(|| NONE_TEXT.into())
}

/// The account without its domain.
fn short_account(user: &str) -> &str {
    user.rsplit('\\').next().unwrap_or(user)
}

impl AppHistory {
    /// Feeds one sample; `dt` is the time since the previous sample.
    pub fn update(&mut self, rows: &[ProcessRow], dt: f64) {
        self.since.get_or_insert_with(Instant::now);
        for e in self.apps.values_mut() {
            e.running = 0;
        }
        let mut next = HashMap::with_capacity(rows.len());
        for r in rows.iter().filter(|r| r.pid != 0 && r.pid != 4) {
            let e = self.apps.entry(r.name.to_lowercase()).or_insert_with(|| HistoryEntry { name: r.name.clone(), ..Default::default() });
            let known = self.seen.get(&r.pid).is_some_and(|(ct, _)| *ct == r.create_time);
            // A process seen for the first time may have no rate yet (the first sample after
            // start has none for any process): that is not a figure TMOP cannot read, so it adds
            // nothing rather than making the app's I/O a lower bound for good (rule 47).
            if known || r.io_bps.is_some() {
                e.io_bytes = e.io_bytes.sum(Total::of(r.io_bps.map(|b| b * dt)));
            }
            match self.seen.get(&r.pid) {
                Some((ct, prev)) if *ct == r.create_time => e.cpu_time = e.cpu_time.sum(Total::of(r.cpu_time.zip(*prev).map(|(now, before)| now.saturating_sub(before) as f64))),
                _ => {
                    e.launches += 1;
                    // Its time before it was seen is not counted; a process it cannot be read of
                    // makes the app's figure a lower bound from now on.
                    e.cpu_time = e.cpu_time.sum(Total::of(r.cpu_time.map(|_| 0.0)));
                }
            }
            if e.path.is_empty() {
                if let Some(p) = &r.path {
                    e.path = p.clone();
                }
            }
            e.peak_memory = e.peak_memory.max(Total::of_reading(r.memory()));
            e.running += 1;
            e.last_seen = Some(Instant::now());
            next.insert(r.pid, (r.create_time, r.cpu_time));
        }
        self.seen = next;
    }

    /// Pushes the CPU use of every (account, session) in `rows`, the process list of sample `seq`
    /// of `hist`, once per sample; the series cover about a minute at `interval` seconds per
    /// sample. The stamps beside them place each value at the time its sample was taken (#242):
    /// a stretch of samples this was not called for (a frame too late at a fast rate) or a pause
    /// is a gap in the trend, not a line.
    pub fn update_users(&mut self, rows: &[ProcessRow], interval: f64, hist: &History, seq: u64) {
        let cap = (60.0 / interval.max(0.05)).round().clamp(10.0, 600.0) as usize;
        if !self.user_times.take(hist, seq, cap) {
            return;
        }
        // The CPU of the processes with a reading; a gap where none of an account's has one.
        let mut sums: HashMap<(String, u32), Total> = HashMap::new();
        for r in rows.iter().filter(|r| r.pid != 0) {
            let e = sums.entry((user_label(r), r.session_id)).or_default();
            *e = e.sum(Total::of_reading(r.cpu()));
        }
        self.user_cpu.retain(|k, _| sums.contains_key(k));
        for (k, v) in sums {
            let s = self.user_cpu.entry(k).or_insert_with(|| Series::new(cap));
            if s.capacity != cap {
                s.resize(cap);
            }
            s.push(v.value().map_or(f32::NAN, |c| c as f32));
        }
    }

    /// Forgets the applications seen so far (the Reset button).
    pub fn reset(&mut self) {
        let (user_cpu, user_times) = (std::mem::take(&mut self.user_cpu), std::mem::take(&mut self.user_times));
        *self = Self { user_cpu, user_times, ..Self::default() };
    }

    /// CPU use over time of the accounts in `session` that `matches` (the accounts one Users row
    /// stands for), oldest first. Series of several accounts are added up, aligned at the newest.
    pub fn user_trend(&self, session: u32, matches: impl Fn(&str) -> bool) -> Vec<f32> {
        let series: Vec<&Series> = self.user_cpu.iter().filter(|((u, s), _)| *s == session && matches(u)).map(|(_, v)| v).collect();
        let len = series.iter().map(|s| s.values.len()).max().unwrap_or(0);
        let mut out = vec![f32::NAN; len];
        for s in series {
            let skip = len - s.values.len();
            for (i, v) in s.values.iter().enumerate() {
                if !v.is_nan() {
                    let o = &mut out[skip + i];
                    *o = if o.is_nan() { *v } else { *o + v };
                }
            }
        }
        out
    }
}

/// The table key of a startup entry.
fn startup_key(a: &StartupApp) -> String {
    format!("{}|{}", a.location, a.name)
}

/// The Enable / Disable action for the selected entry: its label and why it is greyed out.
fn switch_action(app: Option<&StartupApp>, privileged: bool, busy: bool) -> (&'static str, Option<&'static str>) {
    let Some(app) = app else { return ("Enable / Disable", Some("Select an entry first")) };
    let label = if app.enabled { "Disable" } else { "Enable" };
    let why = crate::pro::inventory::toggle::unavailable(app, privileged).or(busy.then_some("Reading the startup entries\u{2026}"));
    (label, why)
}

/// What the list read after a change says about the changed entry.
fn verify_note(before: &StartupApp, list: &[StartupApp]) -> String {
    let want = !before.enabled;
    let word = |on: bool| if on { "enabled" } else { "disabled" };
    // On Linux turning off an all-users entry makes it a user entry: found by name then.
    let now = list.iter().find(|a| a.switch == before.switch).or_else(|| list.iter().find(|a| a.name == before.name));
    match now {
        Some(a) if a.enabled == want => {
            let when = if crate::platform::OS == crate::platform::Os::MacOs { "from the next login" } else { "from the next sign-in" };
            format!("{} {}, {when}", before.name, word(want))
        }
        Some(a) => format!("{} still reads as {}", before.name, word(a.enabled)),
        None => format!("{} is no longer listed", before.name),
    }
}

/// Takes in a finished Enable / Disable (re-reading the list after a success, the error dialog
/// after a failure) and the list read after it.
fn poll_startup(inv: &mut InventoryState) {
    if inv.startup_switch.poll() {
        let before = inv.startup_switching.take();
        match (inv.startup_switch.error(), before) {
            (Some(e), Some(b)) => inv.startup_error = Some((format!("Could not {} **{}**", if b.enabled { "disable" } else { "enable" }, b.name), e.to_string())),
            (Some(e), None) => inv.startup_error = Some(("Could not switch the entry".into(), e.to_string())),
            (None, before) => {
                inv.startup_verify = before;
                inv.startup.start(crate::pro::inventory::startup_apps);
            }
        }
    }
    if inv.startup.poll() {
        if let (Some(before), Some(list)) = (inv.startup_verify.take(), inv.startup.ok()) {
            inv.startup_note = Some(verify_note(&before, list));
        }
    }
}

/// A Stop or Restart waiting for the user's answer, with the dependents the system reports.
pub struct ServiceConfirm {
    pub svc: Service,
    pub action: Action,
    pub dependents: Loader<Vec<String>>,
}

/// Starts `action` on `svc` in the background (the availability is checked again there).
fn start_service_action(inv: &mut InventoryState, svc: Service, action: Action) {
    inv.svc_note = None;
    inv.svc_acting = Some((svc.clone(), action));
    inv.svc_action.start(move || control::run(&svc, action));
}

/// Takes in a finished action (re-reading the list after a success, the error dialog after a
/// failure, the list left as it was) and the list read after it.
fn poll_services(inv: &mut InventoryState) {
    if inv.svc_action.poll() {
        let acting = inv.svc_acting.take();
        match (inv.svc_action.error(), acting) {
            (Some(e), Some((s, a))) => inv.svc_error = Some((format!("Could not {} **{}**", a.verb(), s.label()), e.to_string())),
            (Some(e), None) => inv.svc_error = Some(("The service action failed".into(), e.to_string())),
            (None, Some((s, a))) => {
                inv.svc_verify = Some((s, a, inv.svc_action.ok().cloned().unwrap_or_default()));
                inv.services.start(crate::pro::inventory::services);
            }
            (None, None) => {}
        }
    }
    if inv.services.poll() {
        if let (Some((before, action, done)), Some(list)) = (inv.svc_verify.take(), inv.services.ok()) {
            inv.svc_note = Some(control::after_note(&before, action, &done, list));
        }
    }
    if let Some(c) = inv.svc_confirm.as_mut() {
        c.dependents.poll();
    }
}

/// Title block subtitle: `parts` without the empty ones, joined by dots.
fn subtitle(parts: &[String]) -> String {
    parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" \u{b7} ")
}

/// Days since 1970-01-01 of a calendar date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "Thu 09:41": the weekday and time the machine booted, from the local time now (year, month,
/// day, hour, minute, second) and the up time.
fn boot_label(now: (u16, u16, u16, u16, u16, u16), uptime: Duration) -> String {
    let (y, mo, d, h, mi, s) = now;
    let secs = days_from_civil(y as i64, mo as i64, d as i64) * 86_400 + h as i64 * 3600 + mi as i64 * 60 + s as i64 - uptime.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // 1970-01-01 was a Thursday.
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    format!("{} {:02}:{:02}", DAYS[(days + 4).rem_euclid(7) as usize], rem / 3600, rem % 3600 / 60)
}

/// All sections as text: "Section", then "  key: value" per line, a blank line between sections.
fn report_text(sections: &Sections) -> String {
    sections
        .iter()
        .map(|(title, items)| {
            let mut s = format!("{title}\n");
            for (k, v) in items {
                s.push_str(&format!("  {k}: {v}\n"));
            }
            s
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Values that are versions, builds, names or sizes read better in the mono font.
fn is_mono(section: &str, key: &str) -> bool {
    if section == keys::GPUS {
        return true;
    }
    let k = key.to_lowercase();
    ["build", "kernel", "version", "identifier", "speed", "memory", "logical", "computer name", "root", "date", "bios"].iter().any(|w| k.contains(w))
}

/// Rows of stat tiles that `stat_grid` draws for `n` tiles in `width` (see [`kit::stat_grid`]).
fn tiles_height(width: f32, n: usize, min_w: f32) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let cols = (((width + STAT_GAP) / (min_w + STAT_GAP)).floor() as usize).clamp(1, n);
    let rows = n.div_ceil(cols);
    rows as f32 * STAT_TILE_H + (rows - 1) as f32 * STAT_GAP
}

/// Where each System Info card goes: `(column, top, height)` per section and the page height.
fn masonry(heights: &[f32], cols: usize) -> (Vec<(usize, f32)>, f32) {
    let mut col_y = vec![0.0_f32; cols];
    let mut at = Vec::with_capacity(heights.len());
    for (i, h) in heights.iter().enumerate() {
        let c = if i < cols { i } else { col_y.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).map(|x| x.0).unwrap_or(0) };
        at.push((c, col_y[c]));
        col_y[c] += h + CARD_GAP;
    }
    let total = col_y.iter().cloned().fold(0.0, f32::max);
    (at, if total > 0.0 { total - CARD_GAP } else { 0.0 })
}

impl App {
    pub fn system_info_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        let inv = &mut self.pro.inv;
        if inv.sysinfo.poll() && inv.sysinfo.ok().is_some() {
            let (_, _, _, h, m, s) = crate::platform::local_time();
            inv.sysinfo_read_at = Some((h, m, s));
        }
        let sections = inv.sysinfo.ok().cloned();
        let get = |sec: &str, k: &str| -> String {
            sections.as_ref().and_then(|s| s.iter().find(|x| x.0 == sec)).and_then(|x| x.1.iter().find(|r| r.0 == k)).map(|r| r.1.clone()).unwrap_or_default()
        };
        let computer = Some(get(keys::DEVICE, keys::COMPUTER)).filter(|c| !c.is_empty()).or_else(crate::platform::hostname).unwrap_or_default();
        let read = inv.sysinfo_read_at.map(|(h, m, s)| format!("read {h:02}:{m:02}:{s:02}")).unwrap_or_default();
        let body = self.page_title(ui, &pal, "System Info", &subtitle(&[computer.clone(), read, Page::SystemInfo.shortcut().into()]));
        let mut refresh = false;
        let mut copy = false;
        let (tools, area) = page_layout(body, 230.0);
        toolbar(ui, tools, |ui| {
            refresh = widgets::button(ui, "Refresh", &pal, Some(Icon::Refresh)).clicked();
            copy = Button::ghost("Copy report").show(ui, &pal).clicked();
        });
        let inv = &mut self.pro.inv;
        if refresh || (inv.sysinfo.get().is_none() && !inv.sysinfo.is_loading()) {
            inv.sysinfo.start(crate::pro::inventory::system_info);
        }
        let p = ui.painter().clone();
        let Some(sections) = sections.as_ref() else {
            empty_state(&p, area, &pal, inv.sysinfo.error().unwrap_or("Reading system information\u{2026}"));
            return;
        };
        if copy {
            ui.ctx().copy_text(report_text(sections));
        }
        let s = fd.snap;
        let st = theme::status(&pal);
        let edition = get(keys::OS, keys::EDITION);
        let version = get(keys::OS, keys::VERSION);
        // "Windows" over "11 Pro 24H2", "macOS" over "Sequoia 15.1", "Linux" over "Ubuntu 24.04.5 LTS".
        let os = crate::platform::os_name();
        let os_full = subtitle_free(&[edition.strip_prefix(&format!("{os} ")).unwrap_or(&edition).to_string(), version.clone()]);
        let build_word = if crate::platform::OS == crate::platform::Os::Linux { "kernel" } else { "build" };
        // The tile is as wide as the grid makes it; the OS name is cut by dropping parts, not letters.
        let tile_cols = (((area.width() + STAT_GAP) / (190.0 + STAT_GAP)).floor() as usize).clamp(1, 4);
        let tile_w = (area.width() - STAT_GAP * (tile_cols - 1) as f32) / tile_cols as f32;
        let options = os_value_options(os, &edition, &version);
        let (os_value, os_moved) = options
            .iter()
            .find(|(v, _)| widgets::text_width(&p, v, theme::light(24.0)) <= tile_w - 32.0)
            .or(options.last())
            .cloned()
            .unwrap_or_default();
        let installed = get(keys::CPU_MEM, keys::INSTALLED_MEM);
        let tiles = [
            StatTile::new(os, os_value, subtitle_free(&[os_moved, format!("{build_word} {}", get(keys::OS, keys::BUILD))])),
            // The placeholder before the first sample has no counts: "—", never "0 threads" (#243, rule 51).
            StatTile::new("Processor", if s.cpu.logical_count > 0 { format!("{} threads", s.cpu.logical_count) } else { NONE_TEXT.to_string() }, if s.cpu.name.is_empty() { get(keys::CPU_MEM, keys::PROCESSOR) } else { s.cpu.name.clone() }).bar(fd.smooth.cpu_share().bar() / 100.0, pal.accent),
            StatTile::new("Memory", s.memory.total_bytes().text(|b| format_bytes(b as f64)), if installed.is_empty() { String::new() } else { format!("{installed} installed") }).bar(fd.smooth.memory_share().bar() / 100.0, theme::darken_for(&pal, theme::INDIGO)),
            StatTile::new("Up time", s.uptime.map_or_else(|| NONE_TEXT.to_string(), super::fmt_hms), subtitle(&[computer, s.uptime.map(|u| format!("last boot {}", boot_label(crate::platform::local_time(), u))).unwrap_or_default()])),
        ];

        // Cards flow into as many columns as fit, each below the shortest so far.
        let w = area.width();
        let cols = (((w + CARD_GAP) / (CARD_MIN_W + CARD_GAP)).floor() as usize).clamp(1, 3);
        let card_w = (w - CARD_GAP * (cols - 1) as f32) / cols as f32;
        // Heading row + rows of 22 px; the Device card also has to clear its 96 x 64 drawing.
        let heights: Vec<f32> = sections.iter().map(|(title, items)| (40.0 + items.len() as f32 * 22.0 + 18.0).max(if *title == keys::DEVICE { 96.0 } else { 0.0 })).collect();
        let (at, cards_h) = masonry(&heights, cols);
        let total = tiles_height(w, tiles.len(), 190.0) + BLOCK_GAP + cards_h;
        ui.scope_builder(egui::UiBuilder::new().max_rect(area).id_salt("sysinfo-scroll"), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_029(ui, [false, true], |ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(w, total), Sense::hover());
                let p = ui.painter().clone();
                let used = kit::stat_grid(&p, rect, &pal, &tiles, 190.0);
                if !os_full.is_empty() {
                    ui.interact(Rect::from_min_size(rect.min, vec2(tile_w, STAT_TILE_H)), ui.scope_id().with("os-tile"), Sense::hover()).on_hover_text(os_full.clone());
                }
                let top = rect.top() + used + BLOCK_GAP;
                for (((title, items), (c, y)), h) in sections.iter().zip(&at).zip(&heights) {
                    let r = Rect::from_min_size(pos2(rect.left() + *c as f32 * (card_w + CARD_GAP), top + y), vec2(card_w, *h));
                    let content = section_card(&p, r, &pal, title, "");
                    let rows: Vec<(String, String, bool, Option<Color32>)> = items
                        .iter()
                        .map(|(k, v)| {
                            let good = v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("enabled");
                            (k.clone(), v.clone(), is_mono(title, k), good.then_some(st.ok))
                        })
                        .collect();
                    // The label column is as wide as the card's longest label needs ("Domain /
                    // workgroup"), within bounds: adapter names are labels too.
                    let label_w = kit::kv_label_width(&p, rows.iter().map(|row| row.0.as_str()), KV_LABEL_W, content.width() * 0.45);
                    if *title == keys::DEVICE {
                        hardware::draw(&p, Rect::from_min_size(pos2(r.right() - 22.0 - 96.0, r.top() + 14.0), vec2(96.0, 64.0)), Hardware::Mainboard, pal.text_rail());
                        // The first rows sit beside the drawing.
                        let near = rows.len().min(2);
                        let y = kit::kv_grid(&p, Rect::from_min_max(content.min, pos2(content.right() - 108.0, content.bottom())), &pal, &rows[..near], label_w, 22.0);
                        kit::kv_grid(&p, Rect::from_min_max(pos2(content.left(), y), content.max), &pal, &rows[near..], label_w, 22.0);
                    } else {
                        kit::kv_grid(&p, content, &pal, &rows, label_w, 22.0);
                    }
                }
            });
        });
    }

    pub fn app_history_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        let body = self.page_title(ui, &pal, "App history", &subtitle(&["resource use since TMOP started".into(), Page::AppHistory.shortcut().into()]));
        let mut reset = false;
        let (tools, area) = page_layout(body, 290.0);
        toolbar(ui, tools, |ui| {
            reset = Button::new("Reset").show(ui, &pal).clicked();
            widgets::search_box(ui, &mut self.pro.inv.history_table.filter, "Filter by name", 200.0, &pal);
        });
        if reset {
            self.pro.inv.history.reset();
        }
        let p = ui.painter().clone();
        let h = &self.pro.inv.history;
        let list: Vec<HistoryEntry> = h.apps.values().cloned().collect();
        let since = h.since.map(|s| s.elapsed()).unwrap_or_default();
        let total_cpu: Total = list.iter().map(|e| e.cpu_time).sum();
        let total_io: Total = list.iter().map(|e| e.io_bytes).sum();
        let time_text = |t: Total| t.text(|v| format_cpu_time(v as u64));
        let top = list.iter().filter(|e| e.cpu_time.value().is_some()).max_by(|a, b| a.cpu_time.key().total_cmp(&b.cpu_time.key()));
        let tiles = [
            StatTile::new("Observed", super::fmt_hms(since), "since TMOP started"),
            StatTile::new("CPU time", time_text(total_cpu), format!("{} applications", list.len())),
            StatTile::new("Busiest", top.map(|t| t.name.clone()).unwrap_or_default(), top.map(|t| format!("{} CPU", time_text(t.cpu_time))).unwrap_or_default())
                .bar(top.map(|t| t.cpu_time.bar() / total_cpu.bar().max(1.0)).unwrap_or(0.0), theme::status(&pal).danger),
            StatTile::new("I/O", total_io.text(format_bytes), "read + written by apps"),
        ];
        let used = kit::stat_grid(&p, area, &pal, &tiles, 190.0);

        // Share of CPU time: the five busiest apps and the rest.
        let share_h = 18.0 + 22.0 + 12.0 + 14.0 + 18.0 + 18.0;
        // A short window drops the card so the table keeps its rows.
        let (_, share_h) = kit::stacked_heights(area.bottom() - area.top() - used - BLOCK_GAP, BLOCK_GAP, share_h, kit::MIN_LIST_H, share_h);
        let share = Rect::from_min_size(pos2(area.left(), area.top() + used + BLOCK_GAP), vec2(area.width(), share_h));
        if share_h > 0.0 {
            let content = section_card(&p, share, &pal, "Share of CPU time", &format!("{} total", time_text(total_cpu)));
            let total_cpu = total_cpu.value().unwrap_or(0.0) as u64;
            let time = |e: &HistoryEntry| e.cpu_time.value().unwrap_or(0.0) as u64;
            let mut ranked: Vec<&HistoryEntry> = list.iter().filter(|e| time(e) > 0).collect();
            ranked.sort_by(|a, b| time(b).cmp(&time(a)).then_with(|| cmp_str(&a.name, &b.name)));
            let bar = Rect::from_min_size(content.min, vec2(content.width(), 12.0));
            if ranked.is_empty() {
                widgets::bar(&p, bar, 0.0, pal.accent);
            } else {
                let mut parts: Vec<(f32, Color32)> = ranked.iter().take(5).enumerate().map(|(i, e)| (time(e) as f32, category_color(i))).collect();
                let top5: u64 = ranked.iter().take(5).map(|e| time(e)).sum();
                parts.push((total_cpu.saturating_sub(top5) as f32, pal.raise(0.18)));
                widgets::share_bar(&p, bar, &parts, 2.0);
                let pct = |t: u64| t as f64 * 100.0 / total_cpu.max(1) as f64;
                let mut labels: Vec<(String, Color32)> = ranked.iter().take(5).enumerate().map(|(i, e)| (format!("{} {:.0}%", clip_name(&e.name), pct(time(e))), category_color(i))).collect();
                if total_cpu > top5 {
                    labels.push((format!("others {:.0}%", pct(total_cpu - top5)), pal.raise(0.18)));
                }
                let items: Vec<(&str, Color32)> = labels.iter().map(|(l, c)| (l.as_str(), *c)).collect();
                widgets::legend(&p.with_clip_rect(content.expand2(vec2(4.0, 0.0))), pos2(content.left(), bar.bottom() + 18.0), &items, theme::ui(12.0));
            }
        }

        let table_rect = Rect::from_min_max(pos2(area.left(), share.bottom() + if share_h > 0.0 { BLOCK_GAP } else { 0.0 }), area.max);
        let st = &self.pro.inv.history_table;
        let mut order: Vec<usize> = (0..list.len()).filter(|i| table::matches(&st.filter, &[&list[*i].name, &list[*i].path])).collect();
        st.sort(&list, &mut order, |a, b, col| match col {
            0 => cmp_str(&a.name, &b.name),
            // No reading after every figure, whichever the direction (rule 48).
            1 => a.cpu_time.table_order(b.cpu_time, st.desc),
            2 => a.io_bytes.table_order(b.io_bytes, st.desc),
            3 => a.peak_memory.table_order(b.peak_memory, st.desc),
            4 => a.launches.cmp(&b.launches),
            5 => a.running.cmp(&b.running),
            _ => cmp_str(&a.path, &b.path),
        });
        let cols = [Col::text("Name", 260.0), Col::num("CPU time", 110.0), Col::num("I/O", 110.0), Col::num("Peak memory", 120.0), Col::num("Launches", 90.0), Col::num("Running", 90.0), Col::text("Image path", 400.0)];
        let key = |i: usize| list[i].name.to_lowercase();
        let cell = |i: usize, col: usize| -> Cell {
            let e = &list[i];
            match col {
                0 => Cell::new(&e.name).icon(Some(e.path.as_str())),
                1 => Cell::new(time_text(e.cpu_time)),
                2 => Cell::new(e.io_bytes.text(format_bytes)),
                3 => Cell::new(e.peak_memory.text(format_bytes)),
                4 => Cell::new(e.launches.to_string()),
                5 if e.running == 0 => Cell::new("0").color(pal.text_faint),
                5 => Cell::new(e.running.to_string()),
                _ => Cell::new(&e.path).mono().color(pal.text_faint),
            }
        };
        if list.is_empty() {
            empty_state(&p, table_rect, &pal, "Collecting\u{2026}");
        } else {
            let icons = &mut self.icons;
            table::show(ui, table_rect, "history-table", &pal, &cols, &order, &mut self.pro.inv.history_table, &key, &cell, icons);
        }
    }

    pub fn startup_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        poll_startup(&mut self.pro.inv);
        let inv = &self.pro.inv;
        let switching = inv.startup_switch.is_loading();
        let busy = switching || inv.startup.is_loading();
        if busy {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        let count = inv.startup.ok().map(|l| format!("{} entries", l.len())).unwrap_or_default();
        let boot = fd.snap.uptime.map(|u| format!("last boot {}", boot_label(crate::platform::local_time(), u))).unwrap_or_default();
        let note = inv.startup_note.clone().unwrap_or_default();
        let privileged = crate::platform::is_elevated();
        let selected: Option<StartupApp> = inv.startup.ok().and_then(|l| l.iter().find(|a| Some(startup_key(a)) == inv.startup_table.selected).cloned());
        let body = self.page_title(ui, &pal, "Startup apps", &subtitle(&[count, boot, note, Page::StartupApps.shortcut().into()]));
        let mut refresh = false;
        let mut switch: Option<StartupApp> = None;
        let (tools, area) = page_layout(body, 450.0);
        toolbar(ui, tools, |ui| {
            // A Refresh during a change could answer for the list from before it.
            refresh = ui.add_enabled_ui(!switching, |ui| widgets::button(ui, "Refresh", &pal, Some(Icon::Refresh))).inner.clicked();
            let (label, why) = switch_action(selected.as_ref(), privileged, busy);
            let r = ui.add_enabled_ui(why.is_none(), |ui| Button::new(label).show(ui, &pal)).inner;
            let r = match why {
                Some(why) => r.on_disabled_hover_text(why),
                None => r,
            };
            if r.clicked() {
                switch = selected.clone();
            }
            widgets::search_box(ui, &mut self.pro.inv.startup_table.filter, "Filter by name or command", 220.0, &pal);
        });
        let inv = &mut self.pro.inv;
        if refresh || (inv.startup.get().is_none() && !inv.startup.is_loading()) {
            inv.startup.start(crate::pro::inventory::startup_apps);
        }
        let p = ui.painter().clone();
        let st = theme::status(&pal);
        let list: &[StartupApp] = inv.startup.ok().map(|v| v.as_slice()).unwrap_or(&[]);
        let enabled = list.iter().filter(|a| a.enabled).count();
        let [(pre_a, title_a, sub_a), (pre_b, title_b, sub_b)] = crate::pro::inventory::STARTUP_GROUPS;
        let count = |prefix: &str| list.iter().filter(|a| a.location.starts_with(prefix)).count();
        let n = list.len().max(1) as f32;
        let tiles = [
            StatTile::new("Enabled", enabled.to_string(), format!("of {} startup entries", list.len())).bar(enabled as f32 / n, st.ok),
            StatTile::new("Disabled", (list.len() - enabled).to_string(), crate::pro::inventory::STARTUP_DISABLED).bar((list.len() - enabled) as f32 / n, st.warn),
            StatTile::new(title_a, count(pre_a).to_string(), sub_a),
            StatTile::new(title_b, count(pre_b).to_string(), sub_b),
        ];
        let used = kit::stat_grid(&p, area, &pal, &tiles, 190.0);
        let table_rect = Rect::from_min_max(pos2(area.left(), area.top() + used + BLOCK_GAP), area.max);
        if list.is_empty() {
            empty_state(&p, table_rect, &pal, inv.startup.error().unwrap_or("Reading startup entries\u{2026}"));
            return;
        }
        let st_table = &inv.startup_table;
        let mut order: Vec<usize> = (0..list.len()).filter(|i| table::matches(&st_table.filter, &[&list[*i].name, &list[*i].command, &list[*i].publisher])).collect();
        st_table.sort(list, &mut order, |a, b, col| match col {
            0 => cmp_str(&a.name, &b.name),
            1 => cmp_str(&a.publisher, &b.publisher),
            2 => a.enabled.cmp(&b.enabled),
            3 => a.location.cmp(&b.location),
            _ => cmp_str(&a.command, &b.command),
        });
        let cols = [Col::text("Name", 240.0), Col::text("Publisher", 220.0), Col::text("Status", 110.0).rigid(), Col::text("Location", 220.0), Col::text("Command", 500.0)];
        let windir = std::env::var("windir").unwrap_or_default().to_lowercase();
        let key = |i: usize| startup_key(&list[i]);
        let cell = |i: usize, col: usize| -> Cell {
            let a = &list[i];
            match col {
                0 => {
                    let path = crate::pro::inventory::command_path(&a.command);
                    let cell = Cell::new(&a.name).icon(Some(path.as_str()));
                    if !windir.is_empty() && path.to_lowercase().starts_with(&windir) {
                        cell.badge("WINDOWS")
                    } else {
                        cell
                    }
                }
                1 => Cell::new(&a.publisher).dim(&pal),
                2 => {
                    let c = if a.enabled { st.ok } else { pal.text_faint };
                    Cell::new(if a.enabled { "Enabled" } else { "Disabled" }).dot(c).color(c)
                }
                3 => Cell::new(&a.location).dim(&pal),
                _ => Cell::new(&a.command).mono().color(pal.text_dim),
            }
        };
        // Only a click on the menu item (or the toolbar button) switches an entry: no key does.
        let chosen: std::cell::Cell<Option<usize>> = std::cell::Cell::new(None);
        let menu = |i: usize, ui: &mut egui::Ui| {
            let (label, why) = switch_action(Some(&list[i]), privileged, busy);
            if ui.add_enabled_ui(why.is_none(), |ui| kit::menu_item(ui, label, None, false)).inner {
                chosen.set(Some(i));
            }
            if let Some(why) = why {
                ui.label(egui::RichText::new(why).font(theme::ui(12.0)).color(pal.text_faint));
            }
        };
        let icons = &mut self.icons;
        table::show_with_menu(ui, table_rect, "startup-table", &pal, &cols, &order, &mut inv.startup_table, &key, &cell, icons, Some(&menu));
        if let Some(i) = chosen.get() {
            switch = Some(list[i].clone());
        }
        if let Some(app) = switch {
            // The availability is checked again where the change is made.
            let enable = !app.enabled;
            inv.startup_note = None;
            inv.startup_switching = Some(app.clone());
            inv.startup_switch.start(move || crate::pro::inventory::toggle::set_enabled(&app, enable));
        }
    }

    /// The dialog of a failed Enable / Disable with the system's message.
    pub(super) fn startup_error_dialog(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        let Some((title, message)) = &self.pro.inv.startup_error else { return };
        let st = theme::status(pal);
        let mut answer = None;
        kit::dialog(ctx, "startup-switch-error", |ui| {
            ui.spacing_mut().item_spacing.y = 18.0;
            kit::dialog_header(ui, pal, Some((Icon::Warning, st.danger)), title, message);
            answer = kit::dialog_buttons(ui, pal, &[kit::DialogButton::Primary("Close")]);
        });
        if answer.is_some() || super::processes::key_once(ctx, egui::Key::Escape) {
            self.pro.inv.startup_error = None;
        }
    }

    pub fn users_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        let st = theme::status(&pal);
        let full = self.settings.general.show_full_account_name;
        let list = user_rows(fd.rows, full);
        // Without sign-in sessions (Linux, macOS) every row is one account.
        let sessions = self.caps.proc.session;
        let rows_word = if sessions { "sessions" } else { "accounts" };
        // No process list yet (the placeholder before the first sample): no counts, never 0 (#243, rule 51).
        let read = fd.snap.seq > 0;
        let n = |v: usize| if read { v.to_string() } else { NONE_TEXT.to_string() };
        let listed = if read { format!("{} {rows_word}", list.len()) } else { super::processes::FIRST_LIST.to_string() };
        let body = self.page_title(ui, &pal, "Users", &subtitle(&[listed, Page::Users.shortcut().into()]));
        let mut refresh = false;
        let (tools, area) = page_layout(body, 110.0);
        toolbar(ui, tools, |ui| refresh = widgets::button(ui, "Refresh", &pal, Some(Icon::Refresh)).clicked());
        if refresh {
            self.sampler.refresh();
        }
        let p = ui.painter().clone();
        let interactive = list.iter().filter(|u| u.is_active()).count();
        let top = list.iter().filter(|u| u.cpu.value().is_some()).max_by(|a, b| a.cpu.key().total_cmp(&b.cpu.key()));
        let tiles = [
            StatTile::new("Accounts", n(list.len()), if sessions { "Distinct account / session pairs" } else { "Accounts with processes" }),
            StatTile::new("Signed in", n(interactive), if sessions { "Sessions with app windows" } else { "Accounts with app windows" }),
            StatTile::new("Busiest", top.map(|t| t.cpu.text(|c| format!("{c:.1}%"))).unwrap_or_default(), top.map(|t| short_account(&t.user).to_string()).unwrap_or_default()).bar(top.map(|t| t.cpu.bar() / 100.0).unwrap_or(0.0), st.danger),
            StatTile::new("Processes", n(fd.rows.len()), if read { format!("{} with windows", fd.rows.iter().filter(|r| r.has_window).count()) } else { String::new() }),
        ];
        let used = kit::stat_grid(&p, area, &pal, &tiles, 190.0);

        let stt = &self.pro.inv.users_table;
        let mut order: Vec<usize> = (0..list.len()).filter(|i| table::matches(&stt.filter, &[&list[*i].user])).collect();
        let trends: Vec<Vec<f32>> = list.iter().map(|u| self.pro.inv.history.user_trend(u.session, |raw| if full { raw == u.user } else { short_account(raw) == u.user })).collect();
        // Table column -> the column of the full layout (the Session column is left out without sessions).
        let logical = move |col: usize| if sessions || col == 0 { col } else { col + 1 };
        stt.sort(&list, &mut order, |a, b, col| match logical(col) {
            0 => cmp_str(&a.user, &b.user),
            1 => a.session.cmp(&b.session),
            2 => a.procs.cmp(&b.procs),
            3 | 6 => a.cpu.table_order(b.cpu, stt.desc),
            4 => a.mem.table_order(b.mem, stt.desc),
            5 => a.io.table_order(b.io, stt.desc),
            _ => a.is_active().cmp(&b.is_active()),
        });

        // The session card below the table: the selected row, else the first one.
        let key = |i: usize| format!("{}|{}", list[i].user, list[i].session);
        let shown = stt.selected.as_ref().and_then(|k| list.iter().position(|u| &key_of(u) == k)).or_else(|| order.first().copied());
        let apps = shown.map(|i| top_apps(fd.rows, full, &list[i].user, list[i].session)).unwrap_or_default();
        let card_cols = (((area.width() - 44.0 + 24.0) / (220.0 + 24.0)).floor() as usize).clamp(1, 3);
        let card_h = 18.0 + 22.0 + apps.len().max(1).div_ceil(card_cols) as f32 * 28.0 + 8.0;
        // The table keeps its rows: the card shrinks (showing fewer apps) or goes when they do not fit.
        let below_tiles = Rect::from_min_max(pos2(area.left(), area.top() + used + BLOCK_GAP), area.max);
        let (table_h, card_h) = if shown.is_some() { kit::stacked_heights(below_tiles.height(), BLOCK_GAP, card_h, kit::MIN_LIST_H, 70.0) } else { (below_tiles.height(), 0.0) };
        let table_rect = Rect::from_min_size(below_tiles.min, vec2(below_tiles.width(), table_h));

        // With full account names, a name that differs from its short form shows below it.
        let two_line = full && list.iter().any(|u| short_account(&u.user) != u.user);
        let all_cols = [Col::text("User", 280.0).two_line(two_line), Col::num("Session", 80.0), Col::num("Processes", 90.0), Col::num("CPU", 80.0), Col::num("Memory", 100.0), Col::num("Disk", 100.0), Col::spark("CPU \u{b7} 60s", 120.0), Col::text("Status", 180.0)];
        let cols: Vec<Col> = all_cols.into_iter().enumerate().filter(|(n, _)| sessions || *n != 1).map(|(_, c)| c).collect();
        let spark_color = pal.accent;
        // The trends were taken at these times, the newest value at the newest stamp (#242).
        let trend_times = std::sync::Arc::new(self.pro.inv.history.user_times.clone());
        let cell = |i: usize, col: usize| -> Cell {
            let u = &list[i];
            match logical(col) {
                0 => {
                    let name = short_account(&u.user);
                    let cell = Cell::new(name);
                    let cell = if crate::process::is_system_account(Some(name)) { cell.badge(crate::process::os_badge()) } else { cell };
                    if full && name != u.user {
                        cell.sub(&u.user)
                    } else {
                        cell
                    }
                }
                1 => Cell::new(u.session.to_string()).color(pal.text_dim),
                2 => Cell::new(u.procs.to_string()),
                3 => Cell::new(u.cpu.text(|c| format!("{c:.1}%"))),
                4 => Cell::new(u.mem.text(format_bytes)),
                5 => Cell::new(u.io.text(format_rate)),
                6 => Cell::new("").spark_timed(trends[i].clone(), spark_color, true, trend_times.clone()),
                _ if u.is_active() => Cell::new("Active \u{b7} console").dot(st.ok).color(st.ok),
                _ if u.session == 0 && self.caps.proc.session => Cell::new("Services \u{b7} no window").color(pal.text_dim),
                _ => Cell::new("Background \u{b7} no window").color(pal.text_dim),
            }
        };
        let icons = &mut self.icons;
        table::show(ui, table_rect, "users-table", &pal, &cols, &order, &mut self.pro.inv.users_table, &key, &cell, icons);

        if let Some(i) = shown.filter(|_| card_h > 0.0) {
            let u = &list[i];
            let card = Rect::from_min_max(pos2(area.left(), area.bottom() - card_h), area.max);
            let title = if sessions { format!("Session {} \u{b7} {} \u{b7} top apps", u.session, short_account(&u.user)) } else { format!("{} \u{b7} top apps", short_account(&u.user)) };
            let content = section_card(&p, card, &pal, &title, "");
            // A card squeezed by a short window shows the apps that fit.
            let p = p.with_clip_rect(card);
            let fits = |y: f32| y + 14.0 <= card.bottom() - 4.0;
            if apps.is_empty() {
                empty_state(&p, content, &pal, "No processes in this session.");
            } else {
                let col_w = (content.width() - 24.0 * (card_cols - 1) as f32) / card_cols as f32;
                for (n, a) in apps.iter().enumerate() {
                    let x = content.left() + (n % card_cols) as f32 * (col_w + 24.0);
                    let y = content.top() + (n / card_cols) as f32 * 28.0 + 9.0;
                    if !fits(y) {
                        break;
                    }
                    let right = format!("{} \u{b7} {}", a.cpu.text(|c| format!("{c:.1}%")), a.mem.text(format_bytes));
                    let right_w = widgets::text_width(&p, &right, theme::mono(12.0));
                    p.text(pos2(x + col_w, y), Align2::RIGHT_CENTER, &right, theme::mono(12.0), pal.text_table());
                    let name = widgets::text_fit(&p, pos2(x, y), Align2::LEFT_CENTER, &a.name, theme::ui(13.0), pal.text, (col_w - right_w - 28.0).max(40.0));
                    if a.count > 1 {
                        p.text(pos2(name.right() + 6.0, y), Align2::LEFT_CENTER, a.count.to_string(), theme::ui(13.0), pal.text_faint);
                    }
                }
            }
        }
    }

    pub fn services_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        poll_services(&mut self.pro.inv);
        let inv = &self.pro.inv;
        let acting = inv.svc_action.is_loading();
        // A list read that is under way could answer for the state from before the action.
        let busy = acting || inv.services.is_loading() || inv.svc_confirm.is_some();
        if acting || inv.services.is_loading() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        let count = inv.services.ok().map(|l| format!("{} services", l.len())).unwrap_or_default();
        let note = match &inv.svc_acting {
            Some((s, a)) => format!("{} {}\u{2026}", a.progress(), s.label()),
            None => inv.svc_note.clone().unwrap_or_default(),
        };
        let privileged = crate::platform::is_elevated();
        let selected: Option<Service> = inv.services.ok().and_then(|l| l.iter().find(|s| Some(&s.key()) == inv.services_table.selected.as_ref()).cloned());
        let body = self.page_title(ui, &pal, "Services", &subtitle(&[count, crate::pro::drivers::source(crate::pro::drivers::Kind::Services).into(), note, Page::Services.shortcut().into()]));
        let mut refresh = false;
        let mut chosen: Option<(Service, Action)> = None;
        // Refresh, Restart, Stop, Start (about 100 + 3 x 66) and the 200 px filter box, plus the PID chip.
        let (tools, area) = page_layout(body, 530.0 + if inv.services_pid.is_some() { 110.0 } else { 0.0 });
        toolbar(ui, tools, |ui| {
            refresh = ui.add_enabled_ui(!acting, |ui| widgets::button(ui, "Refresh", &pal, Some(Icon::Refresh))).inner.clicked();
            // Only a click on these buttons (or the menu items) acts on a service: no key does.
            for action in Action::ALL.into_iter().filter(|_| control::SUPPORTED) {
                let why = match control::toolbar_offer(selected.as_ref(), action, privileged, busy) {
                    Offer::Hidden => continue,
                    Offer::Greyed(why) => Some(why),
                    Offer::Offered => None,
                };
                let r = ui.add_enabled_ui(why.is_none(), |ui| Button::new(action.label()).show(ui, &pal)).inner;
                let r = match why {
                    Some(why) => r.on_disabled_hover_text(why),
                    None => r,
                };
                if r.clicked() {
                    chosen = selected.clone().map(|s| (s, action));
                }
            }
            widgets::search_box(ui, &mut self.pro.inv.services_table.filter, "Filter by name or path", 200.0, &pal);
            if let Some(pid) = self.pro.inv.services_pid {
                if widgets::button(ui, &format!("PID {pid}  \u{d7}"), &pal, None).on_hover_text("Showing the services of this process; click to show all").clicked() {
                    self.pro.inv.services_pid = None;
                }
            }
        });
        let inv = &mut self.pro.inv;
        if refresh || (!acting && inv.services.stale(Duration::from_secs(15))) {
            inv.services.start(crate::pro::inventory::services);
        }
        let list: &[Service] = inv.services.ok().map(|v| v.as_slice()).unwrap_or(&[]);
        let picked: std::cell::Cell<Option<(usize, Action)>> = std::cell::Cell::new(None);
        let menu = |i: usize, ui: &mut egui::Ui| {
            for action in Action::ALL {
                let why = match control::offer(&list[i], action, privileged) {
                    Offer::Hidden => continue,
                    Offer::Greyed(why) => Some(why),
                    Offer::Offered if busy => Some("Another service action is running"),
                    Offer::Offered => None,
                };
                if ui.add_enabled_ui(why.is_none(), |ui| kit::menu_item(ui, action.label(), None, false)).inner {
                    picked.set(Some((i, action)));
                }
                if let Some(why) = why {
                    ui.label(egui::RichText::new(why).font(theme::ui(12.0)).color(pal.text_faint));
                }
            }
        };
        let has_menu = control::SUPPORTED && list.iter().any(|s| s.control != control::Control::None);
        let open = driver_like_page(ui, area, fd, list, &mut inv.services_table, inv.services.error(), false, &mut self.icons, &mut inv.svc_info, inv.services_pid, has_menu.then_some(&menu as table::RowMenu<'_>));
        if let Some((i, action)) = picked.get() {
            chosen = Some((list[i].clone(), action));
        }
        if let Some((svc, action)) = chosen {
            if action.needs_confirm() {
                let mut dependents = Loader::default();
                let s = svc.clone();
                dependents.start(move || control::dependents(&s));
                inv.svc_confirm = Some(ServiceConfirm { svc, action, dependents });
            } else {
                start_service_action(inv, svc, action);
            }
        }
        if let Some(sel) = open {
            self.selected = Some(sel);
            self.page = Page::Processes;
        }
    }

    /// The Stop / Restart confirmation and the dialog of a failed action with the system's message.
    pub(super) fn service_dialogs(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        let st = theme::status(pal);
        let inv = &mut self.pro.inv;
        if let Some((title, message)) = &inv.svc_error {
            let mut answer = None;
            kit::dialog(ctx, "service-action-error", |ui| {
                ui.spacing_mut().item_spacing.y = 18.0;
                kit::dialog_header(ui, pal, Some((Icon::Warning, st.danger)), title, message);
                answer = kit::dialog_buttons(ui, pal, &[kit::DialogButton::Primary("Close")]);
            });
            if answer.is_some() || super::processes::key_once(ctx, egui::Key::Escape) {
                inv.svc_error = None;
            }
            return;
        }
        let Some(c) = &inv.svc_confirm else { return };
        let mut answer = None;
        kit::dialog(ctx, "service-confirm", |ui| {
            ui.spacing_mut().item_spacing.y = 18.0;
            let (deps, extra): (&[String], Option<String>) = match c.dependents.get() {
                None => (&[], Some("Looking for the services that depend on it\u{2026}".into())),
                Some(Ok(d)) => (d.as_slice(), None),
                Some(Err(e)) => (&[], Some(format!("The system did not say which services depend on it: {e}"))),
            };
            let (title, body, button) = control::confirm_text(c.action, &c.svc, deps, crate::platform::OS);
            kit::dialog_header(ui, pal, Some((Icon::Warning, st.warn)), &title, &body);
            if let Some(extra) = extra {
                ui.label(egui::RichText::new(extra).font(theme::ui(13.0)).color(pal.text_faint));
            }
            answer = match kit::dialog_buttons(ui, pal, &[kit::DialogButton::Ghost("Cancel"), kit::DialogButton::Danger(&button)]) {
                Some(0) => Some(false),
                // Only once the dependents are known, so the dialog said what stops.
                Some(_) if c.dependents.get().is_some() => Some(true),
                _ => None,
            };
        });
        if super::processes::key_once(ctx, egui::Key::Escape) {
            answer = Some(false);
        }
        match answer {
            Some(true) => {
                if let Some(c) = inv.svc_confirm.take() {
                    start_service_action(inv, c.svc, c.action);
                }
            }
            Some(false) => inv.svc_confirm = None,
            None => {}
        }
    }
}

/// An account name with `…` when it is too long for a legend.
fn clip_name(name: &str) -> String {
    if name.chars().count() > 22 {
        format!("{}\u{2026}", name.chars().take(21).collect::<String>())
    } else {
        name.to_string()
    }
}

/// One row of the Users table: an account in one session.
#[derive(Default, Clone)]
struct UserRow {
    user: String,
    session: u32,
    procs: usize,
    /// Figures of the processes with a reading (rule 47).
    cpu: Total,
    mem: Total,
    io: Total,
    apps: usize,
}

impl UserRow {
    /// Signed in with app windows (in an interactive session, where the OS has sessions).
    fn is_active(&self) -> bool {
        (self.session > 0 || !crate::process::caps().session) && self.apps > 0
    }
}

fn key_of(u: &UserRow) -> String {
    format!("{}|{}", u.user, u.session)
}

/// The account of a process as the Users page names it.
fn shown_account(r: &ProcessRow, full: bool) -> String {
    let raw = user_label(r);
    if full {
        raw
    } else {
        short_account(&raw).to_string()
    }
}

/// Totals per (account, session).
fn user_rows(rows: &[ProcessRow], full: bool) -> Vec<UserRow> {
    let mut by: HashMap<(String, u32), UserRow> = HashMap::new();
    for r in rows.iter().filter(|r| r.pid != 0) {
        let user = shown_account(r, full);
        let e = by.entry((user.clone(), r.session_id)).or_insert_with(|| UserRow { user, session: r.session_id, ..Default::default() });
        e.procs += 1;
        e.cpu = e.cpu.sum(Total::of_reading(r.cpu()));
        e.mem = e.mem.sum(Total::of_reading(r.memory()));
        e.io = e.io.sum(Total::of_reading(r.disk()));
        e.apps += r.has_window as usize;
    }
    by.into_values().collect()
}

/// One application of a session in the session card.
#[derive(Clone, Debug, PartialEq)]
struct SessionApp {
    name: String,
    count: usize,
    cpu: Total,
    mem: Total,
}

/// The six busiest applications (processes grouped by image name) of one account's session.
fn top_apps(rows: &[ProcessRow], full: bool, user: &str, session: u32) -> Vec<SessionApp> {
    let mut groups: HashMap<String, SessionApp> = HashMap::new();
    for r in rows.iter().filter(|r| r.pid != 0 && r.session_id == session && shown_account(r, full) == user) {
        let e = groups.entry(r.name.to_lowercase()).or_insert_with(|| SessionApp { name: r.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| r.name.clone()), count: 0, cpu: Total::default(), mem: Total::default() });
        e.count += 1;
        e.cpu = e.cpu.sum(Total::of_reading(r.cpu()));
        e.mem = e.mem.sum(Total::of_reading(r.memory()));
    }
    let mut apps: Vec<SessionApp> = groups.into_values().collect();
    apps.sort_by(|a, b| b.cpu.key().total_cmp(&a.cpu.key()).then(b.mem.key().total_cmp(&a.mem.key())).then_with(|| cmp_str(&a.name, &b.name)));
    apps.truncate(6);
    apps
}

/// Parts joined by a space, without the empty ones.
fn subtitle_free(parts: &[String]) -> String {
    parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" ")
}

/// `s` without a trailing parenthesised part: "26.04.1 LTS (Resolute Raccoon)" -> "26.04.1 LTS".
fn without_codename(s: &str) -> &str {
    match s.trim_end().strip_suffix(')').and_then(|t| t.rfind(" (").map(|i| &t[..i])) {
        Some(head) if !head.trim().is_empty() => head.trim_end(),
        _ => s.trim(),
    }
}

/// The OS tile's value, widest first, each with what it left out of the tile's second line:
/// "Ubuntu 26.04.1 LTS (Resolute Raccoon)", then without the codename, then the name alone
/// (the version moves to the sub line). The page takes the first that fits; the full text is the
/// tile's tooltip and the details table.
fn os_value_options(os: &str, edition: &str, version: &str) -> Vec<(String, String)> {
    let name = edition.strip_prefix(&format!("{os} ")).unwrap_or(edition).trim();
    let join = |parts: &[&str]| parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" ");
    let short_version = without_codename(version);
    let mut out = vec![(join(&[name, version.trim()]), String::new()), (join(&[name, short_version]), String::new()), (join(&[without_codename(name)]), short_version.to_string())];
    out.dedup_by(|b, a| a.0 == b.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pro::inventory::toggle::Switch;

    #[test]
    fn os_values_drop_the_codename_then_the_version() {
        let o = os_value_options("Linux", "Ubuntu", "26.04.1 LTS (Resolute Raccoon)");
        assert_eq!(o[0].0, "Ubuntu 26.04.1 LTS (Resolute Raccoon)");
        assert_eq!(o[1].0, "Ubuntu 26.04.1 LTS");
        assert_eq!(o[2], ("Ubuntu".to_string(), "26.04.1 LTS".to_string()));
        let w = os_value_options("Windows", "Windows Server 2025 Datacenter", "24H2");
        assert_eq!(w, [("Server 2025 Datacenter 24H2".to_string(), String::new()), ("Server 2025 Datacenter".to_string(), "24H2".to_string())]);
        // Nothing to drop, nothing known.
        assert_eq!(os_value_options("macOS", "Sequoia", "15.1").len(), 2);
        assert_eq!(os_value_options("Linux", "", "")[0].0, "");
        assert_eq!(without_codename("(only)"), "(only)");
        assert_eq!(without_codename("a (b) (c)"), "a (b)");
    }

    fn entry(name: &str, enabled: bool, switch: Switch) -> StartupApp {
        StartupApp { name: name.into(), enabled, switch, location: "L".into(), ..Default::default() }
    }

    #[test]
    fn switch_actions() {
        let hkcu = Switch::Approved { machine: false, sub: "Run", name: "A".into() };
        assert_eq!(switch_action(None, true, false), ("Enable / Disable", Some("Select an entry first")));
        assert_eq!(switch_action(Some(&entry("A", true, hkcu.clone())), false, false), ("Disable", None));
        assert_eq!(switch_action(Some(&entry("A", false, hkcu.clone())), false, false), ("Enable", None));
        assert!(switch_action(Some(&entry("A", false, hkcu)), false, true).1.is_some(), "not while busy");
        let hklm = Switch::Approved { machine: true, sub: "Run32", name: "A".into() };
        assert_eq!(switch_action(Some(&entry("A", true, hklm)), false, false).1, Some("Needs administrator"));
    }

    #[test]
    fn verify_notes_say_what_the_list_read_after_the_change_shows() {
        let before = entry("A", true, Switch::Approved { machine: false, sub: "Run", name: "A".into() });
        let off = StartupApp { enabled: false, ..before.clone() };
        assert!(verify_note(&before, std::slice::from_ref(&off)).starts_with("A disabled, from the next"));
        assert_eq!(verify_note(&before, std::slice::from_ref(&before)), "A still reads as enabled");
        assert_eq!(verify_note(&before, &[]), "A is no longer listed");
        // An all-users autostart entry turned off shows up as the user's copy.
        let sys = entry("B", true, Switch::Desktop { path: "/etc/xdg/autostart/b.desktop".into(), user: false });
        let copy = entry("B", false, Switch::Desktop { path: "/home/u/.config/autostart/b.desktop".into(), user: true });
        assert!(verify_note(&sys, &[copy]).starts_with("B disabled"));
    }

    fn row(pid: u32, name: &str, ct: i64, cpu_time: u64) -> ProcessRow {
        ProcessRow { pid, name: name.into(), create_time: ct, cpu_time: Some(cpu_time), io_bps: Some(100.0), private_working_set: Some(10), ..Default::default() }
    }

    #[test]
    fn history_accumulates_deltas_and_launches() {
        let mut h = AppHistory::default();
        h.update(&[row(10, "a.exe", 1, 1000)], 1.0);
        h.update(&[row(10, "a.exe", 1, 1500), row(11, "A.exe", 2, 50)], 1.0);
        h.update(&[row(11, "A.exe", 2, 80)], 1.0);
        let e = &h.apps["a.exe"];
        assert_eq!(e.launches, 2);
        assert_eq!((e.cpu_time.value(), e.cpu_time.complete()), (Some(530.0), true));
        assert_eq!(e.running, 1);
        assert!((e.io_bytes.value().unwrap() - 400.0).abs() < 1e-6);
        // The peak memory is the largest reading seen, exact: never "≥" because several processes
        // or samples had memory (the GPU's lower bound of rule 47 is not a peak's).
        assert_eq!((e.peak_memory.value(), e.peak_memory.partial(), e.peak_memory.text(|b| format!("{b} B"))), (Some(10.0), false, "10 B".to_string()));
        // A process of another account TMOP cannot read: the app's figures are lower bounds.
        h.update(&[row(11, "A.exe", 2, 90), ProcessRow { pid: 12, name: "a.exe".into(), create_time: 3, ..Default::default() }], 1.0);
        let e = &h.apps["a.exe"];
        assert_eq!((e.cpu_time.value(), e.cpu_time.partial(), e.peak_memory.partial()), (Some(540.0), true, true));
    }

    /// The first sample after start has no rates for any process (rule 46): that is not a figure
    /// TMOP cannot read, so the I/O of the apps running at start is not a lower bound ("≥") for
    /// good. A process whose I/O stays unreadable after it was first seen makes it one.
    #[test]
    fn the_first_sample_does_not_make_every_app_a_lower_bound() {
        let mut h = AppHistory::default();
        let first = |pid, ct| ProcessRow { io_bps: None, ..row(pid, "a.exe", ct, 1000) };
        h.update(&[first(10, 1), ProcessRow { name: "b.exe".into(), ..first(20, 2) }], 1.0);
        h.update(&[row(10, "a.exe", 1, 1500), row(20, "b.exe", 2, 1500)], 1.0);
        for app in ["a.exe", "b.exe"] {
            let e = &h.apps[app];
            assert_eq!((e.io_bytes.value(), e.io_bytes.complete()), (Some(100.0), true), "{app}");
            assert!(!e.io_bytes.text(|v| format!("{v}")).starts_with('\u{2265}'));
        }
        // Another account's process, unreadable on every sample: a lower bound from its second.
        let blind = ProcessRow { pid: 30, name: "a.exe".into(), create_time: 3, ..Default::default() };
        h.update(&[row(10, "a.exe", 1, 1600), blind.clone()], 1.0);
        assert!(h.apps["a.exe"].io_bytes.complete(), "first seen: no rate yet");
        h.update(&[row(10, "a.exe", 1, 1700), blind], 1.0);
        assert!(h.apps["a.exe"].io_bytes.partial());
    }

    fn user_row(pid: u32, name: &str, user: &str, session: u32, cpu: f32, mem: u64) -> ProcessRow {
        ProcessRow { pid, name: name.into(), user: Some(user.into()), session_id: session, cpu_pct: Some(cpu), private_working_set: Some(mem), ..Default::default() }
    }

    /// Feeds `rows` as sample `seq` of `hist`, taken at `t` seconds every second.
    fn user_sample(h: &mut AppHistory, hist: &mut History, seq: u64, t: f64, rows: &[ProcessRow]) {
        hist.push_at(&crate::metrics::Snapshot::default(), t, Some(Duration::from_secs(1)));
        h.update_users(rows, 1.0, hist, seq);
    }

    /// The Users page's trend adds up the CPU use of an account per session and survives a reset.
    #[test]
    fn user_trends_follow_sessions() {
        let (mut h, mut hist) = (AppHistory::default(), History::new(64));
        user_sample(&mut h, &mut hist, 1, 0.0, &[user_row(10, "a.exe", r"PC\alex", 1, 2.0, 1), user_row(11, "b.exe", r"PC\alex", 1, 3.0, 1), user_row(12, "s.exe", r"NT AUTHORITY\SYSTEM", 0, 1.0, 1)]);
        user_sample(&mut h, &mut hist, 2, 1.0, &[user_row(10, "a.exe", r"PC\alex", 1, 4.0, 1), user_row(12, "s.exe", r"NT AUTHORITY\SYSTEM", 0, 1.0, 1)]);
        assert_eq!(h.user_trend(1, |u| short_account(u) == "alex"), vec![5.0, 4.0]);
        assert_eq!(h.user_trend(0, |u| u == r"NT AUTHORITY\SYSTEM"), vec![1.0, 1.0]);
        assert!(h.user_trend(1, |u| u == "alex").is_empty(), "full names must match exactly");
        // A sample is taken once, however many frames see it.
        h.update_users(&[user_row(12, "s.exe", r"NT AUTHORITY\SYSTEM", 0, 9.0, 1)], 1.0, &hist, 2);
        assert_eq!(h.user_trend(0, |u| u == r"NT AUTHORITY\SYSTEM"), vec![1.0, 1.0]);
        h.reset();
        assert!(h.apps.is_empty() && h.since.is_none());
        assert_eq!(h.user_cpu.len(), 2, "resetting the app history keeps the user trends");
        assert!(h.user_times.clock().is_some(), "and their times");
        // A session that is gone loses its series.
        user_sample(&mut h, &mut hist, 3, 2.0, &[user_row(12, "s.exe", r"NT AUTHORITY\SYSTEM", 0, 1.0, 1)]);
        assert_eq!(h.user_cpu.len(), 1);
    }

    /// The trend is placed by the time of each sample (#242): samples the page's frames missed
    /// (a busy machine, a hidden window) leave a gap instead of being drawn one step apart, and a
    /// change of interval keeps the real spacing.
    #[test]
    fn user_trends_sit_at_their_sample_times() {
        use crate::ui::graph_map::{self, Placement, TimeAxis};
        let (mut h, mut hist) = (AppHistory::default(), History::new(64));
        let rows = |cpu: f32| [user_row(10, "a.exe", r"PC\alex", 1, cpu, 1)];
        // Samples 1-4 one second apart; 5-9 are taken by the sampler, not by the page; 10-11 again.
        for seq in 1..=11u64 {
            let t = seq as f64;
            if (5..=9).contains(&seq) {
                hist.push_at(&crate::metrics::Snapshot::default(), t, Some(Duration::from_secs(1)));
            } else {
                user_sample(&mut h, &mut hist, seq, t, &rows(seq as f32));
            }
        }
        let trend = h.user_trend(1, |u| short_account(u) == "alex");
        assert_eq!(trend, vec![1.0, 2.0, 3.0, 4.0, 10.0, 11.0]);
        let clock = h.user_times.clock().expect("a clock");
        let values: std::collections::VecDeque<f32> = trend.into();
        // The cell fits the time span (10 s) across its 84 px.
        let px = graph_map::fit_px(84.0, values.len(), Some(clock));
        assert_eq!(px, 8.4);
        let runs = graph_map::raw_runs_of(&values, &Placement { clock: Some(clock), axis: TimeAxis::new(84.0, 84.0, px, 1), offset: 0.0 }, -1.0, |v| v);
        let xs: Vec<Vec<f32>> = runs.iter().map(|r| r.iter().map(|p| (p.x * 10.0).round() / 10.0).collect()).collect();
        assert_eq!(xs, vec![vec![84.0, 75.6], vec![25.2, 16.8, 8.4, 0.0]], "a gap where the page missed samples 5-9");
        // Before #242 the six values sat one step apart across the cell, joined by one line.
        assert_eq!(graph_map::fit_px(84.0, values.len(), None), 84.0 / 5.0);
    }

    #[test]
    fn session_card_lists_the_busiest_apps() {
        let mut rows = vec![user_row(1, "chrome.exe", r"PC\alex", 1, 5.0, 100), user_row(2, "chrome.exe", r"PC\alex", 1, 6.0, 100), user_row(3, "idle.exe", r"PC\alex", 1, 0.0, 500), user_row(4, "x.exe", r"PC\bob", 1, 50.0, 1)];
        rows[0].description = Some("Google Chrome".into());
        let apps = top_apps(&rows, false, "alex", 1);
        let t = |v: f64| Total::of(Some(v));
        assert_eq!(apps, vec![SessionApp { name: "Google Chrome".into(), count: 2, cpu: t(11.0), mem: t(200.0) }, SessionApp { name: "idle.exe".into(), count: 1, cpu: t(0.0), mem: t(500.0) }]);
        assert!(top_apps(&rows, true, "alex", 1).is_empty(), "full names are matched as they are");
        let all = user_rows(&rows, false);
        assert_eq!(all.len(), 2);
        assert_eq!(all.iter().find(|u| u.user == "bob").map(|u| u.procs), Some(1));
        let many: Vec<ProcessRow> = (0..9).map(|i| user_row(i + 1, &format!("p{i}.exe"), "a", 1, i as f32, 1)).collect();
        assert_eq!(top_apps(&many, false, "a", 1).len(), 6);
    }

    #[test]
    fn boot_time_is_a_weekday_and_clock() {
        // 2024-01-01 was a Monday.
        assert_eq!(boot_label((2024, 1, 1, 10, 0, 0), Duration::from_secs(11 * 3600)), "Sun 23:00");
        assert_eq!(boot_label((2024, 3, 1, 9, 41, 59), Duration::from_secs(0)), "Fri 09:41");
        assert_eq!(boot_label((1970, 1, 1, 0, 0, 0), Duration::from_secs(0)), "Thu 00:00");
        assert_eq!(days_from_civil(2024, 1, 1), 19_723);
    }

    #[test]
    fn report_and_layout_helpers() {
        let sections: Sections = vec![("Device", vec![("Computer name".into(), "PC".into())]), ("Hardware", vec![("Model".into(), "X".into()), ("BIOS".into(), "1".into())])];
        assert_eq!(report_text(&sections), "Device\n  Computer name: PC\n\nHardware\n  Model: X\n  BIOS: 1\n");
        assert!(is_mono("Operating system", "OS build") && !is_mono("Hardware", "Manufacturer"));
        assert!(is_mono("Display adapters", "NVIDIA GeForce"));
        let (at, total) = masonry(&[100.0, 50.0, 60.0, 30.0], 2);
        assert_eq!(at, vec![(0, 0.0), (1, 0.0), (1, 64.0), (0, 114.0)]);
        assert_eq!(total, 144.0);
        assert_eq!(masonry(&[], 3).1, 0.0);
        assert_eq!(tiles_height(1000.0, 4, 190.0), STAT_TILE_H);
        assert_eq!(tiles_height(300.0, 4, 190.0), 4.0 * STAT_TILE_H + 3.0 * STAT_GAP);
        assert_eq!(subtitle(&["a".into(), String::new(), "b".into()]), "a \u{b7} b");
        assert!(crate::process::is_system_account(Some(if cfg!(windows) { "system" } else { "root" })) && !crate::process::is_system_account(Some("alex")));
    }
}
