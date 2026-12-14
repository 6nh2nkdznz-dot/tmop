//! Drivers page, and the shared body of the Drivers and Services pages.

mod service_info;

pub use service_info::InfoCache;

use super::kit::{self, empty_state, GAP};
use super::pro_pages::{page_layout, toolbar};
use super::table::{self, cmp_str, Cell, Col, TableState};
use super::theme::{self};
use super::widgets::{self, Button, ButtonSize, Icon};
use super::{App, FrameData};
use crate::platform::{Os, OS};
use crate::pro::drivers::{self, Kind, Service};
use crate::process::{format_bytes, format_rate};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Rect, Sense};
use std::path::{Path, PathBuf};

/// Gap between the stat tiles and what is below them.
const BLOCK_GAP: f32 = 16.0;
/// Page width from which the service panel sits right of the table.
const ASIDE_MIN_PAGE_W: f32 = 1100.0;
/// Height of the selected-driver bar.
const DRIVER_BAR_H: f32 = 62.0;

impl App {
    pub fn drivers_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        self.pro.drivers.poll();
        let source = drivers::source(Kind::Drivers);
        let subtitle = match self.pro.drivers.ok() {
            Some(l) => format!("{source} \u{b7} {} entries", l.len()),
            None => source.to_string(),
        };
        let body = self.page_title(ui, &pal, drivers::DRIVERS_TITLE, &subtitle);
        let mut refresh = false;
        let (tools, area) = page_layout(body, 360.0);
        toolbar(ui, tools, |ui| {
            refresh = widgets::button(ui, "Refresh", &pal, Some(Icon::Refresh)).clicked();
            widgets::search_box(ui, &mut self.pro.drivers_table.filter, "Filter by name, company or path", 240.0, &pal);
        });
        if refresh || (self.pro.drivers.get().is_none() && !self.pro.drivers.is_loading()) {
            self.pro.drivers.start(|| drivers::read(Kind::Drivers));
        }
        let list: &[Service] = self.pro.drivers.ok().map(|v| v.as_slice()).unwrap_or(&[]);
        let mut info = InfoCache::default();
        driver_like_page(ui, area, fd, list, &mut self.pro.drivers_table, self.pro.drivers.error(), true, &mut self.icons, &mut info, None, None);
    }
}

/// The stat tiles above the table. Windows counts start modes and svchost groups; Linux and
/// macOS count references (modules, kexts) and failed jobs (services).
fn tiles(pal: &theme::Palette, list: &[Service], drivers: bool) -> Vec<kit::StatTile> {
    let st = theme::status(pal);
    let count = |f: &dyn Fn(&Service) -> bool| list.iter().filter(|s| f(s)).count();
    let running = count(&|s| s.running);
    let auto = count(&|s| drivers::starts_at_boot(&s.start));
    let disabled = count(&|s| drivers::is_disabled(&s.start));
    let third = count(&|s| s.third_party);
    let n = list.len().max(1) as f32;
    let what = drivers::noun(if drivers { Kind::Drivers } else { Kind::Services });
    let purple = theme::darken_for(pal, theme::PURPLE);
    let indigo = theme::darken_for(pal, theme::INDIGO);
    let mut running_tile = kit::StatTile::new(if drivers && OS != Os::Windows { "Loaded" } else { "Running" }, running.to_string(), format!("of {} {what}", list.len())).bar(running as f32 / n, st.ok);
    if drivers {
        running_tile = running_tile.icon(super::hardware::Hardware::Cpu);
    }
    let mut tiles = vec![running_tile];
    match (OS, drivers) {
        (Os::Windows, _) => {
            tiles.push(kit::StatTile::new("Stopped", (list.len() - running).to_string(), format!("{disabled} disabled")).bar((list.len() - running) as f32 / n, st.warn));
            tiles.push(kit::StatTile::new("Start at boot", auto.to_string(), "Boot, system or automatic").bar(auto as f32 / n, indigo));
            if drivers {
                tiles.push(kit::StatTile::new("Third party", third.to_string(), "Not signed by Microsoft (company name)").bar(third as f32 / n, purple));
            } else {
                let shared = count(&|s| s.kind == "Shared process" && s.running);
                tiles.push(kit::StatTile::new("Shared hosts", shared.to_string(), "Running in svchost groups").bar(shared as f32 / n, purple));
            }
        }
        (_, true) => {
            let used = count(&|s| s.start == "In use");
            let unused = list.len() - used;
            tiles.push(kit::StatTile::new("In use", used.to_string(), "Referenced by the kernel or other modules").bar(used as f32 / n, indigo));
            tiles.push(kit::StatTile::new("Unused", unused.to_string(), "Loaded, reference count zero").bar(unused as f32 / n, st.warn));
            let why = if OS == Os::MacOs { "Bundle id outside com.apple" } else { "Out of tree or proprietary" };
            tiles.push(kit::StatTile::new("Third party", third.to_string(), why).bar(third as f32 / n, purple));
        }
        (_, false) => {
            tiles.push(kit::StatTile::new("Stopped", (list.len() - running).to_string(), format!("{disabled} disabled")).bar((list.len() - running) as f32 / n, st.warn));
            let why = if OS == Os::MacOs { "Run at load or kept alive" } else { "Enabled units" };
            tiles.push(kit::StatTile::new("Start at boot", auto.to_string(), why).bar(auto as f32 / n, indigo));
            let failed = count(&|s| s.state == "Failed");
            tiles.push(kit::StatTile::new("Failed", failed.to_string(), "Last run ended with an error").bar(failed as f32 / n, st.danger));
        }
    }
    tiles
}

/// What a column holds, for its cells and its sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Display,
    State,
    Start,
    Kind,
    /// The company (drivers) or the PID (services).
    CompanyOrPid,
    Version,
    Path,
    /// System or user manager (Linux services only).
    Scope,
}

/// The table's columns, left to right: what each holds and its heading, which differ per OS
/// (start mode vs use, company vs author). Services have no version; Linux services say which
/// manager a unit belongs to, right after its name.
fn columns(drivers: bool) -> Vec<(Field, Col)> {
    use Field::*;
    let h: [&'static str; 8] = match (OS, drivers) {
        (Os::Linux, true) => ["Name", "Description", "Status", "Use", "Type", "Author", "Version", "File"],
        (Os::MacOs, true) => ["Bundle id", "Name", "Status", "Use", "Type", "Vendor", "Version", "Bundle"],
        (Os::Linux, false) => ["Unit", "Description", "Status", "Start", "Type", "PID", "", "Program"],
        (Os::MacOs, false) => ["Label", "Program", "Status", "Start", "Type", "PID", "", "Program path"],
        (_, true) => ["Name", "Description", "Status", "Start", "Type", "Company", "Version", "Image path"],
        (_, false) => ["Name", "Display name", "Status", "Start", "Type", "PID", "", "Image path"],
    };
    if drivers {
        return vec![
            (Name, Col::text(h[0], 170.0)),
            (Display, Col::text(h[1], 280.0)),
            (State, Col::text(h[2], 100.0).rigid()),
            (Start, Col::text(h[3], 90.0).rigid()),
            (Kind, Col::text(h[4], 100.0)),
            (CompanyOrPid, Col::text(h[5], 200.0)),
            (Version, Col::text(h[6], 150.0)),
            (Path, Col::text(h[7], 320.0)),
        ];
    }
    let mut cols = vec![(Name, Col::text(h[0], 190.0))];
    if OS == Os::Linux {
        cols.push((Scope, Col::text("Scope", 80.0).rigid()));
    }
    cols.extend([
        (Display, Col::text(h[1], 330.0)),
        (State, Col::text(h[2], 100.0).rigid()),
        (Start, Col::text(h[3], 100.0).rigid()),
        (Kind, Col::text(h[4], 120.0)),
        (CompanyOrPid, Col::num(h[5], 70.0)),
        (Path, Col::text(h[7], 360.0)),
    ]);
    cols
}

/// Shared body of the Drivers and Services pages: stat tiles, the table and, for drivers, the bar
/// of the selected driver or, for services, the panel that explains the selected service. Returns
/// the process to open when the panel's process link was clicked. `menu` is the rows' context menu.
#[allow(clippy::too_many_arguments)]
pub fn driver_like_page(
    ui: &mut egui::Ui,
    area: Rect,
    fd: &FrameData<'_>,
    list: &[Service],
    state: &mut TableState,
    error: Option<&str>,
    drivers: bool,
    icons: &mut super::icons::IconCache,
    info: &mut InfoCache,
    only_pid: Option<u32>,
    menu: Option<table::RowMenu<'_>>,
) -> Option<(u32, i64)> {
    let pal = &fd.pal;
    let st = theme::status(pal);
    let p = ui.painter().clone();
    let tiles_h = kit::stat_grid(&p, area, pal, &tiles(pal, list, drivers), 170.0);
    let rest = Rect::from_min_max(pos2(area.left(), area.top() + tiles_h + BLOCK_GAP), area.max);
    if list.is_empty() {
        empty_state(&p, rest, pal, error.unwrap_or(drivers::reading(if drivers { Kind::Drivers } else { Kind::Services })));
        return None;
    }

    // Table on the left (services: panel on the right or below; drivers: bar below).
    let (table_rect, side_rect) = if drivers {
        let bar = Rect::from_min_max(pos2(rest.left(), (rest.bottom() - DRIVER_BAR_H).max(rest.top())), rest.max);
        (Rect::from_min_max(rest.min, pos2(rest.right(), (bar.top() - GAP).max(rest.top()))), bar)
    } else if area.width() >= ASIDE_MIN_PAGE_W {
        let w = (rest.width() * 0.27).clamp(320.0, 440.0);
        (Rect::from_min_max(rest.min, pos2(rest.right() - w - 14.0, rest.bottom())), Rect::from_min_max(pos2(rest.right() - w, rest.top()), rest.max))
    } else {
        let want = (rest.height() * 0.45).clamp(170.0, 280.0);
        let (_, h) = kit::stacked_heights(rest.height(), 14.0, want, kit::MIN_LIST_H, 80.0);
        let gap = if h > 0.0 { 14.0 } else { 0.0 };
        (Rect::from_min_max(rest.min, pos2(rest.right(), rest.bottom() - h - gap)), Rect::from_min_max(pos2(rest.left(), rest.bottom() - h), rest.max))
    };

    // The filter also finds the word "user" or "system" of a Linux unit's scope.
    let mut order: Vec<usize> = (0..list.len()).filter(|i| only_pid.is_none_or(|p| list[*i].pid == p) && table::matches(&state.filter, &[&list[*i].name, &list[*i].display, &list[*i].company, &list[*i].path, list[*i].scope()])).collect();
    let columns = columns(drivers);
    let map = |col: usize| columns.get(col).map_or(Field::Path, |c| c.0);
    state.sort(list, &mut order, |a, b, col| match map(col) {
        Field::Name => cmp_str(&a.name, &b.name),
        Field::Display => cmp_str(&a.display, &b.display),
        Field::State => a.state.cmp(b.state),
        Field::Start => a.start.cmp(&b.start),
        Field::Kind => a.kind.cmp(&b.kind),
        Field::CompanyOrPid => {
            if drivers {
                cmp_str(&a.company, &b.company)
            } else {
                a.pid.cmp(&b.pid)
            }
        }
        Field::Version => a.version.cmp(&b.version),
        Field::Path => cmp_str(&a.path, &b.path),
        Field::Scope => a.scope().cmp(b.scope()).then_with(|| cmp_str(&a.name, &b.name)),
    });
    let cols: Vec<Col> = columns.iter().map(|c| c.1).collect();
    let purple = theme::darken_for(pal, theme::PURPLE);
    let cell = |i: usize, col: usize| -> Cell {
        let s = &list[i];
        match map(col) {
            Field::Name => Cell::new(&s.name).mono().color(pal.text),
            Field::Scope => Cell::new(s.scope()).color(if s.is_user_unit() { pal.text_table() } else { pal.text_dim }),
            Field::Display => Cell::new(if drivers && !s.description.is_empty() { &s.description } else { &s.display }).color(pal.text_table()),
            Field::State => {
                let c = match s.state {
                    "Paused" => st.yellow,
                    "Failed" => st.danger,
                    _ if s.running => st.ok,
                    _ => pal.text_faint,
                };
                Cell::new(s.state).dot(c).color(c)
            }
            Field::Start => Cell::new(&s.start).color(if drivers::is_disabled(&s.start) { st.danger } else { pal.text_dim }),
            Field::Kind => Cell::new(&s.kind).dim(pal),
            Field::CompanyOrPid => {
                if drivers {
                    Cell::new(&s.company).color(if s.third_party { purple } else { pal.text_dim })
                } else {
                    Cell::new(if s.pid != 0 { s.pid.to_string() } else { String::new() }).dim(pal)
                }
            }
            Field::Version => Cell::new(&s.version).mono().dim(pal),
            Field::Path => Cell::new(&s.path).mono().color(pal.text_faint),
        }
    };
    // A system and a user unit may share a name: rows are told apart by their key.
    let key = |i: usize| list[i].key();
    if let Some(i) = table::show_with_menu(ui, table_rect, if drivers { "drivers-table" } else { "services-table" }, pal, &cols, &order, state, &key, &cell, icons, menu) {
        let path = PathBuf::from(&list[i].path);
        if path.exists() {
            kit::reveal_or_report(ui.ctx(), &path);
        }
    }

    let selected = state.selected.as_ref().and_then(|k| list.iter().find(|s| &s.key() == k));
    if drivers {
        driver_bar(ui, side_rect, pal, selected);
        None
    } else if side_rect.height() < 1.0 {
        None
    } else {
        service_panel(ui, side_rect, fd, selected, info)
    }
}

/// Bar under the Drivers table: the selected driver's file, its maker and two actions.
fn driver_bar(ui: &mut egui::Ui, rect: Rect, pal: &theme::Palette, driver: Option<&Service>) {
    let p = ui.painter().clone();
    widgets::card(&p, rect, pal);
    let Some(s) = driver else {
        let one = match OS {
            Os::Linux => "module",
            Os::MacOs => "extension",
            _ => "driver",
        };
        p.text(pos2(rect.left() + 18.0, rect.center().y), Align2::LEFT_CENTER, format!("Select a {one} to see its file."), theme::ui(13.0), pal.text_faint);
        return;
    };
    let file = Path::new(&s.path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| s.name.clone());
    let mut facts: Vec<String> = Vec::new();
    if !s.company.is_empty() {
        facts.push(s.company.clone());
    }
    if !s.version.is_empty() {
        facts.push(s.version.clone());
    }
    // Off Windows the column holds the use ("In use"), not a start mode.
    facts.push(if OS == Os::Windows { format!("{} start", s.start) } else { s.start.clone() });
    let buttons_w = 330.0;
    let name = widgets::text_fit(&p, pos2(rect.left() + 18.0, rect.center().y), Align2::LEFT_CENTER, &file, theme::mono_medium(13.0), pal.text, (rect.width() - buttons_w - 60.0).max(80.0) * 0.5);
    widgets::text_fit(&p, pos2(name.right() + 16.0, rect.center().y), Align2::LEFT_CENTER, &facts.join(" \u{b7} "), theme::ui(13.0), pal.text_dim, (rect.right() - buttons_w - name.right() - 32.0).max(40.0));
    let exists = !s.path.is_empty() && Path::new(&s.path).exists();
    let r = Rect::from_min_max(pos2(rect.right() - 18.0 - buttons_w, rect.center().y - 17.0), pos2(rect.right() - 18.0, rect.center().y + 17.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(r).layout(Layout::right_to_left(Align::Center)), |ui| {
        if Button::ghost("Copy path").size(ButtonSize::Medium).show(ui, pal).clicked() {
            ui.ctx().copy_text(s.path.clone());
        }
        let open = ui.add_enabled_ui(exists, |ui| Button::new("Open file location").size(ButtonSize::Medium).show(ui, pal).clicked()).inner;
        if open {
            kit::reveal_or_report(ui.ctx(), Path::new(&s.path));
        }
    });
}

/// Draws a dim `label` and a wrapped `value` (at most `max_rows` lines); returns the row height.
#[allow(clippy::too_many_arguments)]
fn detail_row(p: &egui::Painter, pal: &theme::Palette, pos: egui::Pos2, width: f32, label: &str, value: &str, mono: bool, color: Option<Color32>, max_rows: usize) -> f32 {
    const LABEL_W: f32 = 96.0;
    widgets::text_fit(p, pos2(pos.x, pos.y + 9.0), Align2::LEFT_CENTER, label, theme::ui(13.0), pal.text_dim, LABEL_W - 8.0);
    let (font, default) = if mono { (theme::mono(12.0), pal.text_table()) } else { (theme::ui(13.0), pal.text) };
    let color = color.unwrap_or(default);
    let mut job = egui::text::LayoutJob::single_section(value.to_string(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping { max_width: (width - LABEL_W).max(40.0), max_rows, break_anywhere: true, overflow_character: Some('\u{2026}') };
    let galley = p.layout_job(job);
    let h = galley.size().y.max(18.0);
    p.galley(pos2(pos.x + LABEL_W, pos.y), galley, color);
    h + 8.0
}

/// The panel next to the Services table: what the selected service does and where it runs.
fn service_panel(ui: &mut egui::Ui, rect: Rect, fd: &FrameData<'_>, svc: Option<&Service>, info: &mut InfoCache) -> Option<(u32, i64)> {
    let pal = &fd.pal;
    let st = theme::status(pal);
    let p = ui.painter().clone();
    let content = kit::section_card(&p, rect, pal, "What does this service do?", "");
    let Some(s) = svc else {
        empty_state(&p, content, pal, "Select a service in the list.");
        return None;
    };
    let facts = info.get(&s.name, &s.path).clone();
    let mut goto = None;

    // Heading: the display name in Light 20 and the service name in mono, beside it when both
    // fit on one line and below it otherwise (the display name is what the user knows it by, so
    // it is not the one to be cut short).
    let title = if s.display.is_empty() { &s.name } else { &s.display };
    let name_w = if title.eq_ignore_ascii_case(&s.name) { 0.0 } else { widgets::text_width(&p, &s.name, theme::mono(13.0)) + 10.0 };
    let below = name_w > 0.0 && widgets::text_width(&p, title, theme::light(20.0)) + name_w > content.width();
    let title_w = if below { content.width() } else { (content.width() - name_w).max(60.0) };
    let mut head = widgets::text_fit(&p, content.left_top(), Align2::LEFT_TOP, title, theme::light(20.0), pal.text, title_w);
    if below {
        head = head.union(widgets::text_fit(&p, pos2(content.left(), head.bottom() + 2.0), Align2::LEFT_TOP, &s.name, theme::mono(13.0), pal.text_faint, content.width()));
    } else if name_w > 0.0 {
        widgets::text_fit(&p, pos2(head.right() + 10.0, head.bottom() - 4.0), Align2::LEFT_BOTTOM, &s.name, theme::mono(13.0), pal.text_faint, (content.right() - head.right() - 10.0).max(20.0));
    }

    // Buttons are pinned to the bottom, the details sit above them.
    let btn_h = ButtonSize::Toolbar.height();
    let actions = Rect::from_min_max(pos2(content.left(), content.bottom() - btn_h), content.max);
    let process_row = fd.rows.iter().find(|r| s.pid != 0 && r.pid == s.pid);
    // Process, resources and company are one line each, the image path may take three.
    let details = 1 + usize::from(process_row.is_some()) + usize::from(!facts.company.is_empty());
    let details_h = details as f32 * 26.0 + if s.path.is_empty() { 0.0 } else { 56.0 };
    let para_top = head.bottom() + 12.0;
    let para_h = (actions.top() - 14.0 - details_h - para_top).max(0.0);
    // Off Windows the list itself carries what is known (unit file and documentation).
    let described = facts.description.as_deref().or_else(|| Some(s.description.as_str()).filter(|d| !d.is_empty()));
    let text = described.unwrap_or("No description provided by the service.");
    let color = if described.is_some() { pal.text_table() } else { pal.text_faint };
    let line_h = 19.5;
    let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat { font_id: theme::ui(13.0), color, line_height: Some(line_h), ..Default::default() });
    job.wrap = egui::text::TextWrapping { max_width: content.width(), max_rows: ((para_h / line_h).floor() as usize).max(1), break_anywhere: false, overflow_character: Some('\u{2026}') };
    let galley = p.layout_job(job);
    let para_bottom = para_top + galley.size().y;
    p.galley(pos2(content.left(), para_top), galley, color);

    // Details: process (a link to the Processes page), its resources, the maker and the image.
    let mut y = para_bottom + 14.0;
    let x = content.left();
    let w = content.width();
    {
        let label_y = y + 9.0;
        widgets::text_fit(&p, pos2(x, label_y), Align2::LEFT_CENTER, "Process", theme::ui(13.0), pal.text_dim, 88.0);
        match (s.pid, process_row) {
            (0, _) => {
                p.text(pos2(x + 96.0, label_y), Align2::LEFT_CENTER, "Not running", theme::ui(13.0), pal.text_faint);
            }
            (pid, None) => {
                p.text(pos2(x + 96.0, label_y), Align2::LEFT_CENTER, format!("PID {pid}"), theme::mono(12.0), pal.text_table());
            }
            (_, Some(r)) => {
                let link = format!("{} ({})", r.name, r.pid);
                let hit = Rect::from_min_size(pos2(x + 96.0, y), vec2(widgets::text_width(&p, &link, theme::mono(12.0)).min(w - 96.0), 18.0));
                let resp = ui.interact(hit, ui.scope_id().with(("service-process", r.pid)), Sense::click());
                let c = if resp.hovered() { theme::lighten(st.info, 0.25) } else { st.info };
                widgets::text_fit(&p, pos2(hit.left(), label_y), Align2::LEFT_CENTER, &link, theme::mono(12.0), c, w - 96.0);
                if resp.hovered() {
                    p.line_segment([pos2(hit.left(), hit.bottom() - 1.0), pos2(hit.right(), hit.bottom() - 1.0)], egui::Stroke::new(1.0_f32, c));
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    goto = Some((r.pid, r.create_time));
                }
            }
        }
        y += 26.0;
    }
    if let Some(r) = process_row {
        // A figure TMOP could not read is a dash after its name, never 0 (#243, rule 46).
        let none = crate::metrics::reading::NONE_TEXT;
        let res = format!(
            "{} \u{b7} {} \u{b7} {}",
            r.cpu().value().map_or_else(|| format!("CPU {none}"), |c| format!("{c:.1}% CPU")),
            r.memory().value().map_or_else(|| format!("memory {none}"), |m| format_bytes(m as f64)),
            r.disk().value().map_or_else(|| format!("disk {none}"), format_rate)
        );
        y += detail_row(&p, pal, pos2(x, y), w, "Resources", &res, true, None, 1);
    }
    if !facts.company.is_empty() {
        let c = drivers::third_party_company(&facts.company).then(|| theme::darken_for(pal, theme::PURPLE));
        y += detail_row(&p, pal, pos2(x, y), w, "Company", &facts.company, false, c, 1);
    }
    if !s.path.is_empty() {
        detail_row(&p, pal, pos2(x, y), w, "Image path", &s.path, true, None, 3);
    }

    // Actions.
    let exists = !s.path.is_empty() && Path::new(&s.path).exists();
    super::kit::row_ui(ui, actions, |ui| {
        let open = ui.add_enabled_ui(exists, |ui| Button::new("Open file location").show(ui, pal).clicked()).inner;
        if open {
            kit::reveal_or_report(ui.ctx(), Path::new(&s.path));
        }
        if Button::ghost("Copy name").show(ui, pal).clicked() {
            ui.ctx().copy_text(s.name.clone());
        }
    });
    goto
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{History, Snapshot};
    use crate::process::ProcessRow;

    fn service(name: &str, state: &'static str, start: &str, kind: &str, pid: u32, company: &str) -> Service {
        Service {
            name: name.into(),
            display: format!("{name} display"),
            state,
            running: state == "Running",
            start: start.into(),
            kind: kind.into(),
            pid,
            path: r"C:\Windows\System32\svchost.exe".into(),
            company: company.into(),
            version: "10.0.1".into(),
            description: "A driver".into(),
            third_party: drivers::third_party_company(company),
            control: drivers::control::Control::Scm { accepted: drivers::control::ACCEPT_STOP },
        }
    }

    /// Both pages lay out at a wide and a narrow size, with and without a selection.
    #[test]
    fn pages_draw_at_both_widths() {
        let ctx = egui::Context::default();
        let pal = theme::DARK;
        pal.apply(&ctx);
        theme::install_fonts(&ctx, None);
        let mut icons = super::super::icons::IconCache::new(&ctx);
        let list = vec![
            service("Dnscache", "Running", "Automatic", "Shared process", 2112, ""),
            service("Spooler", "Paused", "Automatic", "Own process", 900, "Vendor"),
            service("BITS", "Stopped", "Disabled", "Shared process", 0, "Microsoft Corporation"),
        ];
        let (snap, hist, smooth) = (Snapshot::default(), History::new(8), super::super::Smooth::default());
        let rows = vec![ProcessRow { pid: 2112, name: "svchost.exe".into(), create_time: 7, cpu_pct: Some(0.1), ..Default::default() }];
        let fd = FrameData { snap: &snap, hist: &hist, rows: &rows, smooth: &smooth, pal, metric_colors: Default::default(), bloom: 0.0, phase: 0.0, glide: false, time: 0.0, show_self: false, lasting: Default::default(), gpus_separated: false, disks_separated: false };
        let mut info = InfoCache::default();
        for (width, drivers, selected) in [(1500.0, false, None), (1500.0, false, Some("Dnscache")), (900.0, false, Some("Spooler")), (1500.0, true, None), (900.0, true, Some("Spooler"))] {
            let mut state = TableState { selected: selected.map(String::from), ..Default::default() };
            for _ in 0..2 {
                ctx.run_ui(egui::RawInput::default(), |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(width, 700.0));
                        assert_eq!(driver_like_page(ui, area, &fd, &list, &mut state, None, drivers, &mut icons, &mut info, None, None), None);
                        assert_eq!(driver_like_page(ui, area, &fd, &list, &mut state, None, drivers, &mut icons, &mut info, Some(2112), None), None);
                        assert_eq!(driver_like_page(ui, area, &fd, &[], &mut state, Some("no access"), drivers, &mut icons, &mut info, None, None), None);
                    });
                }).drop_without_applying_deltas();
            }
        }
    }

    /// The tiles count what the backend of this OS marks: Windows start modes and Microsoft
    /// company names, Linux enabled units and failed ones, references of modules and kexts.
    #[test]
    fn tiles_count_per_os() {
        let pal = theme::DARK;
        let values = |list: &[Service], drivers: bool| tiles(&pal, list, drivers).iter().map(|t| t.value.clone()).collect::<Vec<_>>();
        let win = vec![
            service("Dnscache", "Running", "Automatic", "Shared process", 2112, ""),
            service("Spooler", "Paused", "Boot", "Own process", 900, "Vendor"),
            service("BITS", "Stopped", "Disabled", "Shared process", 0, "Microsoft Corporation"),
        ];
        let unix = vec![
            service("cron", "Running", "Enabled", "Simple", 207, ""),
            service("broken", "Failed", "Masked", "One-shot", 0, ""),
            Service { third_party: true, ..service("nvidia", "Running", "In use", "Proprietary", 0, "") },
            service("snd", "Running", "Unused", "In tree", 0, ""),
        ];
        if OS == Os::Windows {
            assert_eq!(values(&win, false), ["1", "2", "2", "1"]);
            assert_eq!(values(&win, true), ["1", "2", "2", "1"]);
        } else {
            assert_eq!(values(&unix, false), ["3", "1", "1", "1"]);
            assert_eq!(values(&unix, true), ["3", "1", "3", "1"]);
        }
        assert_eq!(columns(true).len(), 8);
    }

    /// Only Linux services get the Scope column (right after the name); no table has a column
    /// twice, and the services have no version.
    #[test]
    fn columns_per_os() {
        let fields = |drivers| columns(drivers).iter().map(|c| c.0).collect::<Vec<_>>();
        let scoped = fields(false).contains(&Field::Scope);
        assert_eq!(scoped, OS == Os::Linux);
        if scoped {
            assert_eq!(fields(false)[..2], [Field::Name, Field::Scope]);
            assert_eq!(columns(false)[1].1.title, "Scope");
        }
        assert!(!fields(true).contains(&Field::Scope) && !fields(false).contains(&Field::Version));
        for drivers in [true, false] {
            let titles: Vec<&str> = columns(drivers).iter().map(|c| c.1.title).collect();
            assert!(titles.iter().all(|t| !t.is_empty()), "{titles:?}");
            assert_eq!(titles.iter().collect::<std::collections::HashSet<_>>().len(), titles.len(), "{titles:?}");
        }
    }

    /// The columns as they were before the Scope column came: on Windows and macOS every table,
    /// and the Linux drivers table, are unchanged (titles, widths, alignment, rigidity, order);
    /// Linux services have Scope after the unit name and are otherwise unchanged.
    #[test]
    fn columns_are_unchanged_apart_from_scope() {
        let shape = |drivers| columns(drivers).iter().map(|(_, c)| (c.title, c.width, c.numeric, c.rigid)).collect::<Vec<_>>();
        let (name, display, path) = match OS {
            Os::Linux => ("Unit", "Description", "Program"),
            Os::MacOs => ("Label", "Program", "Program path"),
            _ => ("Name", "Display name", "Image path"),
        };
        let mut services = vec![(name, 190.0, false, false), (display, 330.0, false, false), ("Status", 100.0, false, true), ("Start", 100.0, false, true), ("Type", 120.0, false, false), ("PID", 70.0, true, true), (path, 360.0, false, false)];
        if OS == Os::Linux {
            services.insert(1, ("Scope", 80.0, false, true));
        }
        assert_eq!(shape(false), services);
        let d = match OS {
            Os::Linux => ["Name", "Description", "Status", "Use", "Type", "Author", "Version", "File"],
            Os::MacOs => ["Bundle id", "Name", "Status", "Use", "Type", "Vendor", "Version", "Bundle"],
            _ => ["Name", "Description", "Status", "Start", "Type", "Company", "Version", "Image path"],
        };
        let widths = [170.0, 280.0, 100.0, 90.0, 100.0, 200.0, 150.0, 320.0];
        let drivers: Vec<_> = d.iter().zip(widths).enumerate().map(|(i, (t, w))| (*t, w, false, i == 2 || i == 3)).collect();
        assert_eq!(shape(true), drivers);
    }

    /// A system and a user unit of the same name: the page draws both and the panel follows the
    /// selected one by its key.
    #[test]
    fn same_name_in_both_scopes() {
        use drivers::control::Control;
        let ctx = egui::Context::default();
        let pal = theme::DARK;
        let mut icons = super::super::icons::IconCache::new(&ctx);
        let unit = |user: bool, pid| Service { name: "dbus".into(), display: "D-Bus".into(), state: "Running", running: true, pid, control: Control::Systemd { unit: "dbus.service".into(), user, can_start: true, can_stop: true }, ..Default::default() };
        let list = vec![unit(false, 10), unit(true, 20)];
        let (snap, hist, smooth) = (Snapshot::default(), History::new(8), super::super::Smooth::default());
        let fd = FrameData { snap: &snap, hist: &hist, rows: &[], smooth: &smooth, pal, metric_colors: Default::default(), bloom: 0.0, phase: 0.0, glide: false, time: 0.0, show_self: false, lasting: Default::default(), gpus_separated: false, disks_separated: false };
        let mut info = InfoCache::default();
        let mut state = TableState { selected: Some(list[1].key()), filter: "user".into(), ..Default::default() };
        ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |ui| {
                driver_like_page(ui, Rect::from_min_size(pos2(10.0, 10.0), vec2(1500.0, 700.0)), &fd, &list, &mut state, None, false, &mut icons, &mut info, None, None);
            });
        })
        .drop_without_applying_deltas();
        assert_eq!(state.selected.as_deref(), Some("user/dbus"));
        assert_eq!(list.iter().filter(|s| Some(s.key()) == state.selected).count(), 1);
    }
}
