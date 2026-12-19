//! Window chrome: the header bar, the navigation rail, the status bar and the page title block.

use super::theme::{self, Palette};
use super::widgets::{self, draw_icon, Icon};
use super::{fmt_clock, fmt_hms, kit, App, Page, HEADER_H, RAIL_W, STATUS_H, TOP_BAR_H};
use crate::metrics::reading::{pct0, NONE_TEXT};
use crate::metrics::Snapshot;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Id, Key, Rect, Response, Sense, Stroke};
use std::time::{Duration, Instant};

/// The hover of a header readout that is a GPU's last reading (#243, rule 44).
const HELD_READOUT: &str = "The GPU is idle and read only now and then: this is its last reading.";

/// Window width below which the header drops the live readouts.
const READOUTS_MIN_W: f32 = 1100.0;
const RAIL_ITEM: (f32, f32) = (60.0, 46.0);
const RAIL_GAP: f32 = 2.0;
const RAIL_MIN_STEP: f32 = 38.0;
/// Height of the arrow strips at the ends of a rail list that scrolls.
const RAIL_ARROW_H: f32 = 16.0;

/// Whether a rail entry spanning `top..bottom` lies whole inside the list area `view_top..view_bottom`.
fn rail_entry_visible(top: f32, bottom: f32, view_top: f32, view_bottom: f32) -> bool {
    top >= view_top - 0.5 && bottom <= view_bottom + 0.5
}

/// "HOST · user": [`crate::platform::hostname`] and the user from the environment (Windows:
/// `USERNAME`; elsewhere `USER`); empty parts are skipped.
pub(super) fn machine_line() -> String {
    let user = ["USERNAME", "USER"].iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()));
    join_machine(crate::platform::hostname(), user)
}

fn join_machine(host: Option<String>, user: Option<String>) -> String {
    [host, user].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ")
}

/// A 40 x 40 icon button of the header: faint icon, bright on hover, `selection` fill when `on`.
fn icon_button(ui: &mut egui::Ui, rect: Rect, id: &str, icon: Icon, pal: &Palette, on: bool, tip: &str) -> Response {
    let resp = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    let p = ui.painter();
    if on {
        p.rect_filled(rect, 6.0, pal.selection);
    } else if resp.hovered() {
        p.rect_filled(rect, 6.0, pal.raise(0.06));
    }
    let color = if on { pal.accent } else if resp.hovered() { pal.text } else { pal.text_faint };
    draw_icon(p, Rect::from_center_size(rect.center(), vec2(18.0, 18.0)), icon, color);
    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Where a rail entry's icon goes: a square box centred above the label. Squeezed entries (a short
/// window) get a smaller one so the label still fits below it. The front-facing icons fill their whole box
/// (the isometric ones leave a margin of their own), so under 40 px they get a smaller box still, set a
/// little higher, or the label's ascenders touch them (#280).
fn rail_glyph(rect: Rect, flat: bool) -> Rect {
    let (glyph, top) = if flat && rect.height() < 40.0 {
        (17.0, 2.5)
    } else {
        (if rect.height() >= 44.0 { 22.0 } else { 20.0 }, 3.5)
    };
    Rect::from_center_size(pos2(rect.center().x, rect.top() + top + glyph / 2.0), vec2(glyph, glyph))
}

/// Paints a rail entry's icon and label; returns the label's rectangle.
fn rail_art(flat: bool, p: &egui::Painter, rect: Rect, icon: Icon, label: &str, active: bool, color: Color32) -> Rect {
    let paint = if flat { super::flat_icons::draw } else { draw_icon };
    paint(p, rail_glyph(rect, flat), icon, color);
    let font = if active { theme::semibold(10.0) } else { theme::ui(10.0) };
    widgets::tracked_text(p, pos2(rect.center().x, rect.bottom() - 4.0), Align2::CENTER_BOTTOM, label, font, color, 0.04)
}

impl App {
    /// The 64 px header bar: logo and machine name, global search, live readouts, and the pin,
    /// theme and overflow buttons. `gpu_shown`: [`super::FrameData::gpu_shown`].
    pub(super) fn header_bar(&mut self, root: &mut egui::Ui, pal: &Palette, snap: &Snapshot, gpu_shown: bool) {
        let ctx = root.ctx().clone();
        let focus = std::mem::take(&mut self.focus_search);
        let frame = egui::Frame::new();
        egui::Panel::top("header").exact_size(TOP_BAR_H).resizable(false).frame(frame).show_separator_line(false).show(root, |ui| {
            let full = ui.max_rect();
            if self.own_title_bar {
                super::titlebar::drag_area(ui, full);
            }
            let p = ui.painter().clone();
            let cy = full.top() + 16.0 + 20.0;
            // Left: mark, wordmark, machine.
            let mut left = full.left() + 28.0;
            widgets::logo(&p, pos2(left + 14.0, cy), 28.0, pal.accent);
            left += 28.0 + 12.0;
            left = widgets::tracked_text(&p, pos2(left, cy), Align2::LEFT_CENTER, "TMOP", theme::semibold(15.0), pal.text, 0.18).right() + 12.0;
            let machine_w = if self.machine.is_empty() { 0.0 } else { widgets::text_width(&p, &self.machine, theme::ui(12.0)) };
            // Right: buttons, then the readouts.
            let mut right = full.right() - 28.0;
            if self.own_title_bar {
                right = super::titlebar::window_buttons(ui, full.right() - 12.0, cy, pal) - 10.0;
            }
            let button = |x: f32| Rect::from_min_size(pos2(x, cy - 20.0), vec2(40.0, 40.0));
            let dots_rect = button(right - 40.0);
            let theme_rect = button(right - 84.0);
            // No pin where the window manager ignores window levels (Wayland).
            let pin_rect = self.caps.window_levels.then(|| button(right - 128.0));
            right -= if pin_rect.is_some() { 128.0 } else { 84.0 } + 14.0;
            let mut readouts: Vec<(&str, String, bool)> = vec![("CPU", self.smooth.cpu_share().text(pct0), false), ("RAM", self.smooth.memory_share().text(pct0), false)];
            // A disk without a reading this sample (the first one, a failed read) keeps its place
            // with a dash (#243), so the header does not jump.
            if snap.disk_known() || !snap.disk.drives.is_empty() {
                readouts.push(("DISK", self.smooth.disk_share().text(pct0), false));
            }
            // The same for a GPU without a reading (asleep, no counters this sample); none where
            // there is no GPU at all (#243, rule 42, `FrameData::gpu_shown`).
            if gpu_shown {
                // A held utilisation (the GPU's last reading) is drawn faint, with a hover saying so
                // (#243, rule 44).
                readouts.push(("GPU", self.smooth.gpu_share().text(pct0), snap.gpu.utilization_held()));
            }
            let show_readouts = full.width() >= READOUTS_MIN_W;
            if show_readouts {
                let mut x = right;
                for (label, value, held) in readouts.iter().rev() {
                    let vw = widgets::text_width(&p, value, theme::mono_medium(12.0));
                    x -= vw;
                    let r = p.text(pos2(x, cy), Align2::LEFT_CENTER, value, theme::mono_medium(12.0), if *held { pal.text_faint } else { pal.text });
                    if *held {
                        ui.interact(r, ui.scope_id().with(("readout-held", *label)), Sense::hover()).on_hover_text(HELD_READOUT);
                    }
                    let lw = widgets::text_width(&p, label, theme::mono(12.0)) + 6.0;
                    x -= lw;
                    p.text(pos2(x, cy), Align2::LEFT_CENTER, label, theme::mono(12.0), pal.text_faint);
                    x -= 14.0;
                }
                right = x;
            }
            // The machine line yields first when space gets short, then the search narrows.
            let mut avail = right - 20.0 - (left + machine_w + 20.0);
            let show_machine = machine_w > 0.0 && avail >= 260.0;
            if show_machine {
                p.text(pos2(left, cy), Align2::LEFT_CENTER, &self.machine, theme::ui(12.0), pal.text_faint);
                left += machine_w + 20.0;
            } else {
                left += 8.0;
                avail = right - 20.0 - left;
            }
            let w = avail.clamp(0.0, 520.0);
            if w >= 140.0 {
                let search = Rect::from_min_size(pos2(left + (avail - w) / 2.0, cy - 20.0), vec2(w, 40.0));
                p.rect_filled(search, 6.0, pal.control);
                p.rect_stroke(search, 6.0, Stroke::new(1.0_f32, pal.control_stroke), egui::StrokeKind::Outside);
                draw_icon(&p, Rect::from_center_size(pos2(search.left() + 22.0, cy), vec2(16.0, 16.0)), Icon::Search, pal.text_faint);
                let id = Id::unique("global-search");
                // The key that matters next: Ctrl+K to get here, Esc to drop the search typed.
                let key = if ui.memory(|m| m.has_focus(id)) && !self.filter.is_empty() { "Esc" } else { "Ctrl K" };
                let hint_w = if w >= 300.0 { widgets::key_hint(&p, pos2(search.right() - 14.0 - widgets::text_width(&p, key, theme::mono(11.0)) - 12.0, cy), key, pal).width() + 14.0 } else { 0.0 };
                let edit = Rect::from_min_max(pos2(search.left() + 38.0, cy - 12.0), pos2(search.right() - 12.0 - hint_w, cy + 12.0));
                let resp = ui.put(
                    edit,
                    widgets::text_edit(
                        egui::TextEdit::singleline(&mut self.filter)
                            .id(id)
                            .hint_text(egui::RichText::new(self.display_font.nav.words().search).color(pal.text_faint))
                            .font(theme::ui(14.0))
                            .align(egui::Align2::LEFT_CENTER)
                            .desired_width(edit.width() + 8.0),
                        false,
                    ),
                );
                if focus {
                    resp.request_focus();
                }
                widgets::clear_on_escape(ui, &resp, &mut self.filter);
                if resp.changed() && self.page != Page::Processes {
                    self.page = Page::Processes;
                }
            }
            // Pin: always on top.
            let on_top = self.settings.window.always_on_top;
            if let Some(pin_rect) = pin_rect {
                if icon_button(ui, pin_rect, "hdr-pin", Icon::Pin, pal, on_top, if on_top { "Always on top: on" } else { "Always on top" }).clicked() {
                    self.settings.window.always_on_top = !on_top;
                    self.settings_dirty = true;
                }
            }
            // Theme: the other polarity.
            let (icon, polarity) = if pal.dark { (Icon::Moon, "light") } else { (Icon::Sun, "dark") };
            // The button always lands on the built-in theme of the other polarity.
            let tip = match self.settings.appearance.theme.as_str() {
                "dark" | "light" => format!("Switch to {polarity} theme"),
                _ => format!("Switch to the built-in {polarity} theme (your palette stays available in Settings)"),
            };
            if icon_button(ui, theme_rect, "hdr-theme", icon, pal, false, &tip).clicked() {
                self.settings.appearance.theme = if pal.dark { "light" } else { "dark" }.into();
                self.settings_dirty = true;
                self.palette_ui.note_theme_change(&self.palettes);
            }
            // Overflow menu.
            let dots = icon_button(ui, dots_rect, "hdr-dots", Icon::Dots, pal, false, "More");
            let menu_id = ui.scope_id().with("hdr-menu");
            if dots.clicked() {
                egui::Popup::toggle_id(ui.ctx(), menu_id);
            }
            let mut close = false;
            kit::popup_below_widget(ui, menu_id, &dots, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                ui.set_min_width(240.0);
                if kit::menu_item(ui, "Refresh now", Some("F5"), false) {
                    self.sampler.refresh();
                    close = true;
                }
                close |= self.replace_menu_item(ui);
                if crate::pro::inuse::AVAILABLE && kit::menu_item(ui, "Find what's using a file\u{2026}", None, false) {
                    self.open_file_in_use();
                    close = true;
                }
                let label = if self.popout_open { "Popout: On" } else { "Popout: Off" };
                if kit::menu_item(ui, label, None, false) {
                    let open = !self.popout_open;
                    self.set_popout(open);
                    close = true;
                }
                ui.separator();
                ui.add_space(2.0);
                // A top-down, unjustified layout: the popup's own would spread the words of these lines.
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    let line = |ui: &mut egui::Ui, text: egui::RichText| ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
                    line(ui, egui::RichText::new(format!("{} ({})", crate::APP_NAME, crate::APP_LONG_NAME)).font(theme::semibold(13.0)).color(pal.text));
                    line(ui, egui::RichText::new(format!("A skinnable system monitor for {}.", crate::platform::os_name())).font(theme::ui(12.0)).color(pal.text_dim));
                    line(ui, egui::RichText::new("No network access, no licensing, no telemetry.").font(theme::ui(12.0)).color(pal.text_dim));
                });
                ui.separator();
                if kit::menu_item(ui, "Exit", None, false) {
                    self.quit(&ctx);
                }
            });
            if close {
                egui::Popup::close_id(ui.ctx(), menu_id);
            }
        });
    }

    /// One rail entry (60 x 46): icon above a tracked 10 px label. Returns the response.
    #[allow(clippy::too_many_arguments)]
    fn rail_item(flat: bool, ui: &mut egui::Ui, p: &egui::Painter, rect: Rect, hit: Rect, id: &str, icon: Icon, label: &str, active: bool, pal: &Palette) -> Response {
        let resp = ui.interact(hit, ui.scope_id().with(id), Sense::click());
        if active {
            p.rect_filled(rect, 8.0, pal.selection);
            p.rect_filled(Rect::from_min_max(pos2(rect.left(), rect.top() + 5.0), pos2(rect.left() + 2.0, rect.bottom() - 5.0)), 1.0, pal.accent);
        } else if resp.hovered() {
            p.rect_filled(rect, 8.0, pal.hover);
        }
        let color = if active {
            pal.accent
        } else if resp.hovered() {
            pal.text_dim
        } else {
            pal.text_rail()
        };
        rail_art(flat, p, rect, icon, label, active, color);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    /// The 84 px navigation rail: every page, then Settings and the popout toggle at the bottom.
    pub(super) fn rail(&mut self, root: &mut egui::Ui, pal: &Palette) {
        egui::Panel::left("rail").exact_size(RAIL_W).resizable(false).frame(egui::Frame::new()).show_separator_line(false).show(root, |ui| {
            let full = ui.max_rect();
            let p = ui.painter().clone();
            p.line_segment([pos2(full.right() - 0.5, full.top()), pos2(full.right() - 0.5, full.bottom())], Stroke::new(1.0_f32, pal.sidebar_rule));
            let x = full.left() + (RAIL_W - RAIL_ITEM.0) / 2.0 - 0.5;
            let pages = self.visible_pages();
            // Every entry gets the same pitch: the full size when the window is tall enough, squeezed down to
            // RAIL_MIN_STEP when it isn't; below that the page list scrolls.
            let fit = (full.height() - 12.0 - 16.0 - 8.0) / (pages.len() + 2) as f32;
            let step = fit.clamp(RAIL_MIN_STEP, RAIL_ITEM.1 + RAIL_GAP);
            let item_h = step - RAIL_GAP;
            let bottom_top = full.bottom() - 16.0 - 2.0 * step + RAIL_GAP;
            let strip = Rect::from_min_max(pos2(full.left(), full.top() + 12.0), pos2(full.right(), (bottom_top - 8.0).max(full.top() + 12.0)));
            let nav_h = pages.len() as f32 * step;
            // A list that does not fit scrolls, with an arrow strip at each end that says so.
            let scrolls = nav_h > strip.height();
            let nav_rect = if scrolls { strip.shrink2(vec2(0.0, RAIL_ARROW_H)) } else { strip };
            let scroll_id = ui.scope_id().with("nav-scroll");
            let max_scroll = (nav_h - nav_rect.height()).max(0.0);
            let mut scroll = ui.data(|d| d.get_temp::<f32>(scroll_id)).unwrap_or(0.0);
            if max_scroll > 0.0 && ui.rect_contains_pointer(strip) {
                scroll -= ui.input(|i| i.smooth_scroll_delta.y);
            }
            if scrolls {
                for (up, arrow) in [(true, Rect::from_min_size(strip.min, vec2(strip.width(), RAIL_ARROW_H))), (false, Rect::from_min_max(pos2(strip.left(), strip.bottom() - RAIL_ARROW_H), strip.max))] {
                    let more = if up { scroll > 0.5 } else { scroll < max_scroll - 0.5 };
                    let resp = ui.interact(arrow, ui.scope_id().with(if up { "nav-up" } else { "nav-down" }), Sense::click());
                    if more && resp.clicked() {
                        scroll += if up { -2.0 } else { 2.0 } * step;
                    }
                    let (c, d) = (pos2(arrow.center().x, arrow.center().y), if up { -1.0 } else { 1.0 });
                    let color = if !more { pal.text_faint.gamma_multiply(0.35) } else if resp.hovered() { pal.accent } else { pal.text_rail() };
                    let s = Stroke::new(1.6_f32, color);
                    p.line_segment([pos2(c.x - 6.0, c.y - 2.0 * d), pos2(c.x, c.y + 2.0 * d)], s);
                    p.line_segment([pos2(c.x, c.y + 2.0 * d), pos2(c.x + 6.0, c.y - 2.0 * d)], s);
                    if more {
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    }
                }
            }
            // A page picked elsewhere (shortcut, link) is scrolled into view.
            let seen_id = ui.scope_id().with("nav-seen");
            if ui.data(|d| d.get_temp::<Page>(seen_id)) != Some(self.page) {
                ui.data_mut(|d| d.insert_temp(seen_id, self.page));
                if let Some(i) = pages.iter().position(|&q| q == self.page) {
                    let (top, bottom) = (i as f32 * step, i as f32 * step + item_h);
                    scroll = scroll.min(top).max(bottom - nav_rect.height());
                }
            }
            scroll = scroll.clamp(0.0, max_scroll);
            ui.data_mut(|d| d.insert_temp(scroll_id, scroll));
            let clip = p.with_clip_rect(nav_rect);
            let mut y = nav_rect.top() - scroll;
            for page in pages {
                let rect = Rect::from_min_size(pos2(x, y), vec2(RAIL_ITEM.0, item_h));
                y += step;
                // Only whole entries are drawn: a half one would show an icon without its label.
                if !rail_entry_visible(rect.top(), rect.bottom(), nav_rect.top(), nav_rect.bottom()) {
                    continue;
                }
                let resp = Self::rail_item(self.settings.appearance.flat_icons, ui, &clip, rect, rect, page.id(), page.icon(), self.display_font.nav.page(page).0, self.page == page, pal);
                let title = self.display_font.nav.page(page).1;
                let tip = if page.shortcut().is_empty() { title.to_string() } else { format!("{}  {}", title, page.shortcut()) };
                if resp.on_hover_text(tip).clicked() {
                    self.page = page;
                }
            }
            let settings = Rect::from_min_size(pos2(x, bottom_top), vec2(RAIL_ITEM.0, item_h));
            let resp = Self::rail_item(self.settings.appearance.flat_icons, ui, &p, settings, settings, "nav-settings", Icon::Gear, self.display_font.nav.page(Page::Settings).0, self.page == Page::Settings, pal);
            if resp.on_hover_text(format!("{}  {}", self.display_font.nav.page(Page::Settings).0, Page::Settings.shortcut())).clicked() {
                self.page = Page::Settings;
            }
            let popout = Rect::from_min_size(pos2(x, bottom_top + step), vec2(RAIL_ITEM.0, item_h));
            let resp = Self::rail_item(self.settings.appearance.flat_icons, ui, &p, popout, popout, "nav-popout", Icon::Popout, self.display_font.nav.words().popout, self.popout_open, pal);
            if resp.on_hover_text(self.display_font.nav.words().popout_tip[usize::from(self.popout_open)]).clicked() {
                let open = !self.popout_open;
                self.set_popout(open);
            }
        });
    }

    pub(super) fn status_bar(&mut self, root: &mut egui::Ui, pal: &Palette, snap: &Snapshot) {
        // Transient messages fade out after a while; the provider line stays.
        if self.status != self.status_seen.0 {
            self.status_seen = (self.status.clone(), Instant::now());
        }
        // A screenshot run shows no address.
        if self.shot.is_none() && self.ip.1.map(|t| t.elapsed() > Duration::from_secs(30)).unwrap_or(true) {
            self.ip = (crate::pro::connections::primary_ipv4().map(|a| a.to_string()), Some(Instant::now()));
        }
        let st = theme::status(pal);
        egui::Panel::bottom("status").exact_size(STATUS_H).resizable(false).frame(egui::Frame::new()).show_separator_line(false).show(root, |ui| {
            let r = ui.max_rect();
            let p = ui.painter();
            p.line_segment([pos2(r.left(), r.top() + 0.5), pos2(r.right(), r.top() + 0.5)], Stroke::new(1.0_f32, pal.sidebar_rule));
            let healthy = snap.errors.is_empty();
            let dot = if healthy { st.ok } else { st.warn };
            let mut x = r.left() + 16.0;
            p.circle_filled(pos2(x, r.center().y), 3.0, dot);
            x += 10.0;
            // Low-power mode says so (#194): what it reduces, and whether the battery turned it on.
            if let Some(why) = self.low_power() {
                let chip = widgets::chip(p, pos2(x, r.center().y), "Low power", pal.accent, None);
                let tip = crate::lowpower::tooltip(why, self.settings.update_speed().interval(), self.recorder.is_recording());
                let resp = ui.interact(chip, ui.scope_id().with("status-low-power"), Sense::click()).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    self.page = Page::Settings;
                    self.pending_section = super::settings_page::section_index("General", &self.caps);
                }
                x = chip.right() + 10.0;
            }
            let p = ui.painter();
            let mut parts: Vec<(String, Color32)> = vec![
                (if healthy { "Native providers healthy".to_string() } else { snap.errors[0].clone() }, pal.text_faint),
                (format!("{} processes", snap.process_count.map_or_else(|| NONE_TEXT.to_string(), |n| n.to_string())), pal.text_faint),
            ];
            if let Some(ip) = &self.ip.0 {
                parts.push((format!("IP {ip}"), pal.accent));
            }
            parts.push((format!("Generation {}", snap.seq), pal.text_faint));
            if self.settings.window.uptime_visible {
                parts.push((format!("Up {}", snap.uptime.map_or_else(|| NONE_TEXT.to_string(), fmt_hms)), pal.text_faint));
            }
            if !self.status_seen.0.is_empty() && self.status_seen.1.elapsed() < Duration::from_secs(10) {
                parts.push((self.status_seen.0.clone(), pal.text));
            }
            let right_reserved = 300.0;
            let clip = p.with_clip_rect(Rect::from_min_max(r.min, pos2(r.right() - right_reserved, r.bottom())));
            for (i, (s, c)) in parts.iter().enumerate() {
                if i > 0 {
                    clip.text(pos2(x, r.center().y), Align2::LEFT_CENTER, "\u{b7}", theme::mono(11.0), pal.text_faint);
                    x += 12.0;
                }
                let rr = clip.text(pos2(x, r.center().y), Align2::LEFT_CENTER, s, theme::mono(11.0), *c);
                x += rr.width() + 10.0;
            }
            // Recorder transport and clock.
            let rec = self.recorder.is_recording();
            let clock = match self.recorder.elapsed() {
                Some(d) => fmt_clock(d),
                None => "00:00:00.00".to_string(),
            };
            let h = 15.0;
            let cw = widgets::seven_segment_width(&clock, h);
            let lcd = Rect::from_min_size(pos2(r.right() - 14.0 - cw - 14.0, r.center().y - 11.0), vec2(cw + 14.0, 22.0));
            let lcd_pal = pal.lcd();
            p.rect_filled(lcd, 3.0, lcd_pal.bg);
            p.rect_stroke(lcd, 3.0, Stroke::new(1.0_f32, lcd_pal.rim), egui::StrokeKind::Outside);
            let lit = if rec { Color32::from_rgb(0xFF, 0x6A, 0x6A) } else { lcd_pal.lit };
            widgets::seven_segment(p, pos2(lcd.left() + 7.0, lcd.top() + 3.5), &clock, h, lit, lcd_pal.unlit, if rec { self.bloom() } else { 0.0 });
            let lap = pos2(lcd.left() - 18.0, r.center().y);
            p.circle_filled(lap, 3.5, pal.control_stroke);
            let stop = Rect::from_center_size(pos2(lap.x - 34.0, r.center().y), vec2(24.0, 20.0));
            let stop_resp = ui.interact(stop, ui.scope_id().with("status-stop"), Sense::click());
            let p = ui.painter();
            p.rect_filled(stop, 3.0, if stop_resp.hovered() && rec { pal.hover } else { pal.control });
            p.rect_filled(Rect::from_center_size(stop.center(), vec2(9.0, 9.0)), 1.0, if rec { pal.text } else { pal.control_stroke });
            p.line_segment([pos2(stop.right() + 9.5, r.top() + 6.0), pos2(stop.right() + 9.5, r.bottom() - 6.0)], Stroke::new(1.0_f32, pal.panel_stroke));
            let ball = pos2(stop.left() - 26.0, r.center().y);
            let rec_resp = ui.interact(Rect::from_center_size(ball, vec2(22.0, 22.0)), ui.scope_id().with("status-rec"), Sense::click());
            let p = ui.painter();
            let base = if rec { Color32::from_rgb(0xE0, 0x20, 0x20) } else { Color32::from_rgb(0x6A, 0x18, 0x18) };
            if rec && self.bloom() > 0.0 {
                p.circle_filled(ball, 13.0, theme::with_alpha(base, 0.22 * self.bloom()));
            }
            p.circle_filled(ball, 8.0, theme::dim(base, 0.75));
            p.circle_filled(ball + vec2(-1.0, -1.0), 6.5, base);
            p.circle_filled(ball + vec2(-2.5, -2.5), 2.5, theme::with_alpha(Color32::WHITE, if rec { 0.45 } else { 0.18 }));
            if rec_resp.hovered() {
                p.circle_stroke(ball, 9.5, Stroke::new(1.0_f32, pal.text_dim));
            }
            p.line_segment([pos2(ball.x - 17.5, r.top() + 6.0), pos2(ball.x - 17.5, r.bottom() - 6.0)], Stroke::new(1.0_f32, pal.panel_stroke));
            p.line_segment([pos2(ball.x + 17.5, r.top() + 6.0), pos2(ball.x + 17.5, r.bottom() - 6.0)], Stroke::new(1.0_f32, pal.panel_stroke));
            if rec_resp.clicked() && !rec {
                if let Err(e) = self.recorder.start(None) {
                    self.status = format!("Recording: {e}");
                }
            }
            if stop_resp.clicked() && rec {
                if let Some(path) = self.recorder.stop() {
                    self.status = format!("Recording saved to {}", path.display());
                }
            }
            rec_resp.on_hover_text(if rec { "Recording" } else { "Start recording to the recordings folder" });
            stop_resp.on_hover_text("Stop recording");
        });
    }

    /// Page title block: the title in Light 30 and, below it, a mono 12 `subtitle` (live facts such
    /// as "312 services . Ctrl+8"). Returns the rect left for the page body.
    pub fn page_title(&self, ui: &mut egui::Ui, pal: &Palette, title: &str, subtitle: &str) -> Rect {
        let full = ui.max_rect();
        let p = ui.painter();
        let x = full.left() + 12.0;
        if subtitle.is_empty() {
            p.text(pos2(x, full.top() + HEADER_H / 2.0), Align2::LEFT_CENTER, title, theme::light(30.0), pal.text);
        } else {
            p.text(pos2(x, full.top() + 1.0), Align2::LEFT_TOP, title, theme::light(30.0), pal.text);
            // Too long for the row: the trailing parts go, not the end of a word.
            super::elide::text_fit_parts(p, pos2(x + 1.0, full.top() + 44.0), Align2::LEFT_TOP, subtitle, theme::mono(12.0), pal.text_faint, (full.width() - 400.0).max(200.0));
        }
        Rect::from_min_max(pos2(full.left(), full.top() + HEADER_H), full.max)
    }

    /// Ctrl+K focuses the header search on the next frame.
    pub(super) fn search_shortcut(ctx: &egui::Context) -> bool {
        ctx.input(|i| super::ctrl_pressed(i, Key::K))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::flat_icons::painted_bounds;

    /// The squeezed sidebar entry (a short window: `RAIL_MIN_STEP` less the gap) with the front-facing icons
    /// on: the lowest point of every icon is above the top of the label under it, for every page and the
    /// gear and the popout. (#280: they used to touch it.)
    #[test]
    fn flat_icon_clears_the_label_in_a_short_window() {
        assert_eq!(RAIL_MIN_STEP - RAIL_GAP, 36.0);
        for height in [36.0, 39.9, 40.0, 43.9, 44.0, 46.0] {
        let entry = Rect::from_min_size(pos2(12., 40.), vec2(RAIL_ITEM.0, height));
        let mut items: Vec<(Icon, &str)> = Page::NAV.iter().map(|p| (p.icon(), p.rail_label())).collect();
        items.extend([(Icon::Gear, "Settings"), (Icon::Popout, "Popout")]);
        for (icon, label) in items {
            for active in [false, true] {
                let (_, label_rect) = painted_bounds(|p| rail_art(true, p, entry, icon, label, active, Color32::WHITE));
                let glyph = rail_glyph(entry, true);
                let (b, _) = painted_bounds(|p| super::super::flat_icons::draw(p, glyph, icon, Color32::WHITE));
                let b = b.unwrap();
                assert!(glyph.contains_rect(b.shrink(1.0)), "{label}: icon leaves its box {b:?} / {glyph:?}");
                // Half a pixel of the tessellator's feathering is not ink.
                assert!(b.bottom() - 0.5 <= label_rect.top(), "{label} at {height} px: the icon reaches y {} but the label starts at y {}", b.bottom(), label_rect.top());
            }
        }
        }
    }

    #[test]
    fn rail_shows_whole_entries_only() {
        assert!(rail_entry_visible(100.0, 136.0, 100.0, 400.0));
        assert!(rail_entry_visible(364.0, 400.0, 100.0, 400.0));
        // Cut by the bottom or the top edge: left out, so no icon shows without its label.
        assert!(!rail_entry_visible(380.0, 416.0, 100.0, 400.0));
        assert!(!rail_entry_visible(90.0, 126.0, 100.0, 400.0));
    }

    #[test]
    fn machine_line_skips_empty_parts() {
        assert_eq!(join_machine(Some("PC-1".into()), Some("alex".into())), "PC-1 \u{b7} alex");
        assert_eq!(join_machine(Some("PC-1".into()), None), "PC-1");
        assert_eq!(join_machine(None, Some("alex".into())), "alex");
        assert_eq!(join_machine(None, None), "");
    }
}
