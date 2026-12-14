//! Skin-driven popout renderer: header with badge and controls, meter tile (rows / bars /
//! vertical / gauge / graph), per-core strip and the top-processes list, painted with the
//! skin's surfaces, ink, typography, metrics, shape and images.
//!
//! Skin typography sizes are points (1 pt = 4/3 px).

use super::icons::IconCache;
use super::summary::proc_icon;
use super::theme::{self, dim, lighten, mix, with_alpha, MetricColors, Palette};
use super::widgets::{self, draw_graph, draw_icon, ellipse_points, fill_vertical_gradient, polygon_points, rounded_rect_points, GraphLine, Icon, LedStyle};
use super::FrameData;
use crate::metrics::reading::{pct0, NONE_TEXT};
use crate::metrics::Series;
use crate::platform::transparency::Corners;
use crate::process::format_rate;
use crate::skin::{Channel, Color, Fill, FontDesign, FontSpec, FontWeight, Ink, MeterStyle, Quadrant, Skin, SkinSource, Surfaces};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, TextureHandle, TextureOptions, Vec2};
use eframe::egui::epaint::CornerRadiusF32;
use std::path::{Path, PathBuf};

const WIDTH: f32 = 320.0;
const PAD: f32 = 10.0;
/// Points to pixels at 96 DPI.
const PT: f32 = 4.0 / 3.0;
/// Header title used when a skin does not set `header.title`.
pub const DEFAULT_TITLE: &str = "TMOP Popout";

pub fn c32(c: Color, opacity: f32) -> Color32 {
    theme::rgba_unmultiplied(c.r, c.g, c.b, (c.a as f32 * opacity.clamp(0.0, 1.0)).round() as u8)
}

/// Default channel colours of the popout.
pub fn channel_default(q: Quadrant) -> Color32 {
    match q {
        Quadrant::Cpu | Quadrant::Disk => Color32::from_rgb(0x1F, 0xC4, 0x52),
        Quadrant::Memory => Color32::from_rgb(0xE1, 0x29, 0xFF),
        Quadrant::Gpu | Quadrant::Network => Color32::from_rgb(0x29, 0xB5, 0xFF),
        Quadrant::Thermal => Color32::from_rgb(0xFF, 0x9F, 0x0A),
        Quadrant::Power => Color32::from_rgb(0xFF, 0xD6, 0x0A),
    }
}

/// One reading prepared for display.
pub struct Reading {
    pub quadrant: Quadrant,
    pub fraction: Option<f32>,
    pub text: String,
    pub aux: String,
}

pub fn reading(q: Quadrant, fd: &FrameData<'_>, fahrenheit: bool) -> Reading {
    let s = fd.snap;
    let sm = fd.smooth;
    let pct = |v: f32| Some((v / 100.0).clamp(0.0, 1.0));
    match q {
        Quadrant::Cpu => Reading { quadrant: q, fraction: sm.cpu.and_then(pct), text: s.cpu.total().text(pct0), aux: super::speed_text(s.cpu.clock(), s.cpu.base_mhz).unwrap_or_default() },
        Quadrant::Memory => Reading {
            quadrant: q,
            // No memory reading (the placeholder, a failed read): "\u{2014}" and no line under it,
            // never "0%" and "0.0/0.0 GB" (#243, rules 50 and 51).
            fraction: sm.memory.and_then(pct),
            text: s.memory.used().text(pct0),
            aux: s.memory.in_use().value().map(|u| format!("{:.1}/{:.1} GB", u as f64 / 1073741824.0, s.memory.total as f64 / 1073741824.0)).unwrap_or_default(),
        },
        Quadrant::Gpu => Reading {
            quadrant: q,
            fraction: sm.gpu.and_then(pct),
            // Separated GPUs share the tile, so a skin's layout never changes: "85% / 12%". A GPU
            // without a reading (asleep, no counters) and a machine without a GPU are a dash, as
            // every tile without a reading is (#243, rules 42 and 50).
            text: if !fd.gpu_shown() {
                NONE_TEXT.into()
            } else if fd.gpus_separated {
                s.gpu.adapters.iter().map(|a| a.utilization().text(pct0)).collect::<Vec<_>>().join(" / ")
            } else {
                s.gpu.utilization().text(pct0)
            },
            aux: gpu_aux(s, fd.gpus_separated),
        },
        // No reading (the first sample, counters that could not be read) is a dash with no meter
        // and no rates under it (#243, rule 39). Separated disks share the tile like separated
        // GPUs: "12% / 3%".
        Quadrant::Disk => Reading {
            quadrant: q,
            fraction: sm.disk.and_then(pct),
            text: if fd.disks_separated { super::disk_drives::active_times(&s.disk.drives) } else { s.disk.active().text(pct0) },
            aux: if s.disk_known() { format!("R {}  W {}", s.disk.read().text(format_rate), s.disk.write().text(format_rate)) } else { String::new() },
        },
        Quadrant::Network => Reading {
            quadrant: q,
            fraction: sm.net.and_then(pct),
            text: s.network.total().text(format_rate),
            aux: if s.net_known() { format!("\u{2193}{} \u{2191}{}", s.network.rx().text(format_rate), s.network.tx().text(format_rate)) } else { String::new() },
        },
        Quadrant::Thermal => match s.thermal.hottest() {
            Some(h) => Reading {
                quadrant: q,
                fraction: Some((sm.thermal / 100.0).clamp(0.0, 1.0)),
                text: if fahrenheit { format!("{:.0}\u{b0}F", super::to_fahrenheit(h.c)) } else { format!("{:.0}\u{b0}C", h.c) },
                aux: thermal_caption(&h),
            },
            None => Reading { quadrant: q, fraction: None, text: NONE_TEXT.into(), aux: String::new() },
        },
        // No skin reading for power yet: a tile a skin places here shows the dash (rule 50).
        Quadrant::Power => Reading { quadrant: q, fraction: None, text: NONE_TEXT.into(), aux: String::new() },
    }
}

/// What the TEMP tile's reading is and where it comes from: "CPU · PawnIO", "GPU · WDDM"; a zone
/// by its source alone ("ACPI zone"), as zone names are long.
/// A held GPU temperature (its last reading) says so: "GPU · WDDM · held" (#243, rule 44).
fn thermal_caption(h: &crate::metrics::Hottest) -> String {
    let caption = if h.what == "CPU" || h.what == "GPU" { format!("{} \u{b7} {}", h.what, h.source) } else { h.source.clone() };
    if h.held {
        format!("{caption} \u{b7} held")
    } else {
        caption
    }
}

/// The GPU tile's second line: the memory in use where reported, never "0.0 GB"; unified memory
/// says so (rule 43). When the utilisation above is a GPU's last reading it says "held" instead;
/// separated GPUs name the one that is held ("GPU 2 held"), so a live figure is never marked
/// (#243, rule 44).
fn gpu_aux(s: &crate::metrics::Snapshot, separated: bool) -> String {
    if separated {
        if let Some(i) = s.gpu.adapters.iter().position(|a| a.read == crate::metrics::GpuRead::Held && a.utilization_pct.is_some()) {
            return format!("GPU {} held", i + 1);
        }
    } else if s.gpu.utilization_held() {
        return "held".into();
    }
    if s.gpu.unified() { s.gpu.shared_used.map(|u| format!("{:.1} GB unified", u as f64 / 1073741824.0)) } else { s.gpu.dedicated_used.map(|u| format!("{:.1} GB", u as f64 / 1073741824.0)) }.unwrap_or_default()
}

fn series_for<'a>(fd: &'a FrameData<'_>, q: Quadrant, scratch: &'a mut Series) -> (&'a Series, f32) {
    let h = fd.hist;
    match q {
        Quadrant::Cpu => (&h.cpu, 100.0),
        Quadrant::Memory => (&h.memory, 100.0),
        Quadrant::Gpu => (&h.gpu, 100.0),
        Quadrant::Disk => (&h.disk, 100.0),
        Quadrant::Thermal => (&h.thermal, 100.0),
        Quadrant::Network | Quadrant::Power => {
            *scratch = Series::new(h.net_rx.capacity);
            for (a, b) in h.net_rx.values.iter().zip(&h.net_tx.values) {
                scratch.push(a + b);
            }
            scratch.pushed = h.net_rx.pushed;
            let m = scratch.max().max(1024.0);
            (scratch, m)
        }
    }
}

/// Font for a skin typography slot; `default_pt` is in points.
fn font(spec: Option<&FontSpec>, default_pt: f32, default_weight: FontWeight) -> FontId {
    let size = spec.and_then(|f| f.size).unwrap_or(default_pt) * PT;
    let weight = spec.and_then(|f| f.weight).unwrap_or(default_weight);
    match spec.and_then(|f| f.design) {
        Some(FontDesign::Monospaced) => theme::mono(size),
        _ => match weight {
            FontWeight::Bold | FontWeight::Heavy | FontWeight::Black => theme::bold(size),
            FontWeight::Semibold | FontWeight::Medium => theme::semibold(size),
            _ => theme::ui(size),
        },
    }
}

/// The header title's font. Classic, drawn in the application's style, uses the display font
/// (`appearance.displayFont`); other skins keep their own typography.
fn title_font(skin: &Skin, spec: Option<&FontSpec>) -> FontId {
    let f = font(spec, 11.0, FontWeight::Bold);
    if is_classic(skin) {
        theme::display(f.size)
    } else {
        f
    }
}

/// Loaded skin images (textures live in the egui context).
#[derive(Default)]
pub struct Textures {
    loaded_for: Option<String>,
    logo: Option<(TextureHandle, Vec2)>,
    window: Option<(TextureHandle, Vec2)>,
    header: Option<(TextureHandle, Vec2)>,
}

fn load_png(ctx: &egui::Context, path: &Path, name: &str) -> Option<(TextureHandle, Vec2)> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf[..w * h * 4].to_vec(),
        png::ColorType::Rgb => buf[..w * h * 3].chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::Grayscale => buf[..w * h].iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf[..w * h * 2].chunks(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Indexed => return None,
    };
    let image = theme::color_image_unmultiplied([w, h], &rgba);
    Some((ctx.load_texture(name, image, TextureOptions::NEAREST), vec2(w as f32, h as f32)))
}

fn skin_file(skin: &Skin, file: &str) -> Option<PathBuf> {
    let dir = match &skin.source {
        SkinSource::Directory(d) => d.clone(),
        SkinSource::File(f) => f.parent()?.to_path_buf(),
        SkinSource::BuiltIn => return None,
    };
    let p = dir.join(file);
    if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    p.is_file().then_some(p)
}

struct ImageSpec {
    file: String,
    mode: String,
    opacity: f32,
}

fn image_spec(v: Option<&serde_json::Value>) -> Option<ImageSpec> {
    let v = v?;
    let file = v.get("file")?.as_str()?.to_string();
    let mode = v.get("mode").or(v.get("fit")).and_then(|m| m.as_str()).unwrap_or("fill").to_string();
    let opacity = v.get("opacity").and_then(|o| o.as_f64()).unwrap_or(1.0) as f32;
    Some(ImageSpec { file, mode, opacity })
}

impl Textures {
    fn ensure(&mut self, ctx: &egui::Context, skin: &Skin) {
        if self.loaded_for.as_deref() == Some(&skin.id) {
            return;
        }
        self.loaded_for = Some(skin.id.clone());
        self.logo = skin.logo_path().filter(|p| p.is_file()).and_then(|p| load_png(ctx, &p, "popout-logo"));
        let surf = skin.surfaces.clone().unwrap_or_default();
        self.window = image_spec(surf.window_image.as_ref()).and_then(|s| skin_file(skin, &s.file)).and_then(|p| load_png(ctx, &p, "popout-window-image"));
        self.header = image_spec(surf.header_image.as_ref()).and_then(|s| skin_file(skin, &s.file)).and_then(|p| load_png(ctx, &p, "popout-header-image"));
    }
}

fn draw_image(painter: &egui::Painter, tex: &(TextureHandle, Vec2), rect: Rect, mode: &str, opacity: f32) {
    let (handle, size) = tex;
    let tint = Color32::from_white_alpha((opacity.clamp(0.0, 1.0) * 255.0) as u8);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let p = painter.with_clip_rect(rect);
    match mode {
        "stretch" => {
            p.image(handle.id(), rect, uv, tint);
        }
        "tile" => {
            let mut y = rect.top();
            while y < rect.bottom() {
                let mut x = rect.left();
                while x < rect.right() {
                    p.image(handle.id(), Rect::from_min_size(pos2(x, y), *size), uv, tint);
                    x += size.x.max(1.0);
                }
                y += size.y.max(1.0);
            }
        }
        "fit" => {
            let s = (rect.width() / size.x).min(rect.height() / size.y);
            p.image(handle.id(), Rect::from_center_size(rect.center(), *size * s), uv, tint);
        }
        _ => {
            let s = (rect.width() / size.x).max(rect.height() / size.y);
            p.image(handle.id(), Rect::from_center_size(rect.center(), *size * s), uv, tint);
        }
    }
}

/// Resolved paint for a skin with defaults from the app's own popout colours.
struct Paint {
    opacity: f32,
    window: (Color32, Color32),
    window_stroke: Option<Color32>,
    header: (Color32, Color32),
    header_rule: Option<Color32>,
    tile: (Color32, Color32),
    tile_stroke: Option<Color32>,
    tile_gloss: Option<(Color32, Color32)>,
    badge_stroke: Color32,
    title: Color32,
    primary: Color32,
    secondary: Color32,
    /// Hints and labels (Classic: the palette's faint text, set as the skin's `grip` ink).
    faint: Color32,
    control: Color32,
    badge: Color32,
    rule: Color32,
    glow: Option<Color32>,
}

fn fill_pair(f: Option<&Fill>, op: f32) -> Option<(Color32, Color32)> {
    let f = f?;
    Some((c32(f.top()?, op), c32(f.bottom()?, op)))
}

fn paint(skin: &Skin, op: f32) -> Paint {
    let s = skin.surfaces.clone().unwrap_or_default();
    let ink = skin.ink.clone().unwrap_or_default();
    let win = with_alpha(Color32::from_rgb(0x1E, 0x1E, 0x1E), op);
    let tile = with_alpha(Color32::from_rgb(0x1F, 0x1F, 0x1F), op);
    let ic = |c: Option<Color>, d: Color32| c.map(|c| c32(c, op)).unwrap_or(with_alpha(d, op));
    let stroke = |f: Option<&Fill>| f.and_then(|f| f.top()).map(|c| c32(c, op));
    Paint {
        opacity: op,
        window: fill_pair(s.window.as_ref(), op).unwrap_or((win, win)),
        window_stroke: stroke(s.window_stroke.as_ref()).or(Some(with_alpha(Color32::from_rgb(0x4A, 0x4A, 0x4C), op))),
        header: fill_pair(s.header.as_ref(), op).unwrap_or((win, win)),
        header_rule: stroke(s.header_rule.as_ref()),
        tile: fill_pair(s.tile.as_ref(), op).unwrap_or((tile, tile)),
        tile_stroke: stroke(s.tile_stroke.as_ref()).or(Some(with_alpha(Color32::from_rgb(0x3C, 0x3C, 0x3E), op))),
        tile_gloss: fill_pair(s.tile_gloss.as_ref(), op),
        badge_stroke: stroke(s.badge_stroke.as_ref()).unwrap_or(with_alpha(Color32::from_rgb(0x5B, 0x5B, 0x60), op)),
        title: ic(ink.title, Color32::from_rgb(0xEB, 0xEB, 0xF0)),
        primary: ic(ink.primary, Color32::from_rgb(0xEB, 0xEB, 0xF0)),
        secondary: ic(ink.secondary, Color32::from_rgb(0xA0, 0xA0, 0xA8)),
        faint: ic(ink.grip.or(ink.secondary), Color32::from_rgb(0xA0, 0xA0, 0xA8)),
        control: ic(ink.control, Color32::from_rgb(0xD0, 0xD0, 0xD6)),
        badge: ic(ink.badge, Color32::from_rgb(0x30, 0xE1, 0x67)),
        rule: ic(ink.rule, Color32::from_rgb(0x43, 0x43, 0x43)),
        glow: ink.glow.map(|c| c32(c, op)),
    }
}

/// (accent, lit, unlit) for a quadrant: the skin's channel, else the user's metric colour, else
/// [`channel_default`].
fn accent(skin: &Skin, q: Quadrant, op: f32, metrics: &MetricColors) -> (Color32, Color32, Color32) {
    let ch = skin.channel(q);
    let fallback = metrics.custom(q.key()).unwrap_or_else(|| channel_default(q));
    let accent = ch.accent.map(|c| c32(c, op)).unwrap_or(with_alpha(fallback, op));
    let lit = ch.lit.map(|c| c32(c, op)).unwrap_or(accent);
    let unlit = ch.unlit.map(|c| c32(c, op)).unwrap_or(dim(lit, 0.21));
    (accent, lit, unlit)
}

/// Top-process heat band for a row at `t` (0..1 of the busiest): the tile tinted towards the
/// badge colour, so row text keeps the contrast it has on the tile.
fn proc_band(p: &Paint, t: f32) -> Color32 {
    let [r, g, b, _] = theme::srgba_unmultiplied(p.tile.1);
    mix(Color32::from_rgb(r, g, b), p.badge, 0.10 + 0.14 * t)
}

/// Positional palette: lit segments shade towards the skin's `alert` accent near the top.
fn positional(skin: &Skin, lit: Color32, op: f32) -> [Color32; 3] {
    let alert = skin.meters.as_ref().and_then(|m| m.channels.get("alert")).and_then(|c| c.accent).map(|c| c32(c, op)).unwrap_or(Color32::from_rgb(0xE8, 0x5A, 0x50));
    [lit, mix(lit, alert, 0.35), alert]
}

/// Layout of the popout for a skin.
pub struct Layout {
    pub columns: usize,
    pub tile: Vec2,
    pub header_h: f32,
    pub header_gap: f32,
    pub pad: f32,
    pub gap: f32,
    pub meters_h: f32,
    pub cores_h: f32,
    pub procs_rows: usize,
    pub row_h: f32,
    pub size: Vec2,
    pub content: Rect,
}

fn window_kind(skin: &Skin) -> (String, u32, f32) {
    let sh = skin.shape.as_ref();
    let kind = sh.and_then(|s| s.get("kind")).and_then(|k| k.as_str()).unwrap_or("rectangle").to_ascii_lowercase();
    let sides = sh.and_then(|s| s.get("sides")).and_then(|v| v.as_u64()).unwrap_or(6) as u32;
    let rot = sh.and_then(|s| s.get("rotation")).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    (kind, sides, rot)
}

/// Classic, the built-in skin drawn in the application's own look (see [`draw_classic`]).
fn is_classic(skin: &Skin) -> bool {
    skin.source == SkinSource::BuiltIn && skin.id == "classic"
}

/// Classic's window: 340 px wide; the header, a grid of tiles, the per-core strip, the health
/// line and the process list stack without gaps.
const CLASSIC_W: f32 = 340.0;
const CLASSIC_HEADER_H: f32 = 45.0;
const CLASSIC_CORES_H: f32 = 21.0;
const CLASSIC_HEALTH_H: f32 = 33.0;
const CLASSIC_HEADING_H: f32 = 26.0;
const CLASSIC_ROW_H: f32 = 22.0;

fn classic_layout(skin: &Skin) -> Layout {
    let n = skin.resolved_quadrants().len().max(1);
    let columns = skin.meters.as_ref().and_then(|m| m.columns).map(|c| c as usize).unwrap_or(3).clamp(1, n);
    let graph_h = skin.meters.as_ref().and_then(|m| m.graph.as_ref()).and_then(|g| g.height).unwrap_or(20.0);
    let tile = vec2((CLASSIC_W - (columns - 1) as f32) / columns as f32, graph_h + 30.0);
    let rows = n.div_ceil(columns);
    // A hairline between the rows and one under the last.
    let meters_h = rows as f32 * (tile.y + 1.0);
    let cores_h = if skin.resolved_quadrants().contains(&Quadrant::Cpu) { CLASSIC_CORES_H } else { 0.0 };
    let procs_rows = 9;
    let h = (CLASSIC_HEADER_H + meters_h + cores_h + CLASSIC_HEALTH_H + CLASSIC_HEADING_H + procs_rows as f32 * CLASSIC_ROW_H + 8.0).round();
    let size = vec2(CLASSIC_W, h);
    Layout { columns, tile, header_h: CLASSIC_HEADER_H, header_gap: 0.0, pad: 0.0, gap: 0.0, meters_h, cores_h, procs_rows, row_h: CLASSIC_ROW_H, size, content: Rect::from_min_size(Pos2::ZERO, size) }
}

pub fn layout(skin: &Skin) -> Layout {
    if is_classic(skin) {
        return classic_layout(skin);
    }
    let m = skin.metrics.clone().unwrap_or_default();
    let typo = skin.typography.clone().unwrap_or_default();
    let style = skin.meter_style();
    let n = skin.resolved_quadrants().len().max(1);
    let pad = m.padding.unwrap_or(PAD);
    let columns = skin
        .meters
        .as_ref()
        .and_then(|m| m.columns)
        .map(|c| c as usize)
        .unwrap_or(match style {
            MeterStyle::Vertical => n.min(4),
            MeterStyle::Gauge => 2,
            MeterStyle::Graph | MeterStyle::Bars => 1,
            MeterStyle::Rows => 2,
        })
        .clamp(1, n);
    let label_px = typo.label.as_ref().and_then(|f| f.size).unwrap_or(10.0) * PT;
    let graph_h = skin.meters.as_ref().and_then(|m| m.graph.as_ref()).and_then(|g| g.height).unwrap_or(44.0);
    let inner_w = WIDTH - pad * 2.0 - 12.0;
    let tile = match style {
        MeterStyle::Rows => vec2(inner_w / columns as f32, (label_px + 3.0).max(16.0)),
        MeterStyle::Bars => vec2(inner_w / columns as f32, label_px + 18.0),
        MeterStyle::Vertical => vec2(inner_w / columns as f32, 118.0),
        MeterStyle::Gauge => vec2(inner_w / columns as f32, 96.0),
        MeterStyle::Graph => vec2(inner_w / columns as f32, graph_h + label_px + 10.0),
    };
    let rows = n.div_ceil(columns);
    let meters_h = rows as f32 * tile.y + 14.0;
    let cores_h = if skin.resolved_quadrants().contains(&Quadrant::Cpu) { 14.0 } else { 0.0 };
    let row_px = typo.row.as_ref().and_then(|f| f.size).unwrap_or(10.0) * PT;
    let row_h = (row_px + 7.0).max(20.0);
    let procs_rows = 9;
    let heading_px = typo.heading.as_ref().and_then(|f| f.size).unwrap_or(11.0) * PT;
    let procs_h = heading_px + 16.0 + procs_rows as f32 * row_h + 10.0;
    let gap = m.section_spacing.unwrap_or(8.0);
    let header_h = 26.0 + m.header_bottom_padding.unwrap_or(7.0);
    let header_gap = m.header_gap.unwrap_or(6.0);
    let mut h = header_h + header_gap + meters_h + gap + procs_h + pad;
    if cores_h > 0.0 {
        h += cores_h + gap;
    }
    let h = h.round();
    let (kind, _, _) = window_kind(skin);
    let size = match kind.as_str() {
        "circle" | "ellipse" | "oval" => vec2(WIDTH * 1.35, h * 1.35),
        "polygon" | "capsule" | "pill" => vec2(WIDTH * 1.15, h * 1.15),
        _ => vec2(WIDTH, h),
    };
    let content = match kind.as_str() {
        "circle" | "ellipse" | "oval" | "polygon" | "capsule" | "pill" => Rect::from_center_size(pos2(size.x / 2.0, size.y / 2.0), vec2(WIDTH, h)),
        _ => Rect::from_min_size(Pos2::ZERO, size),
    };
    Layout { columns, tile, header_h, header_gap, pad, gap, meters_h, cores_h, procs_rows, row_h, size, content }
}

pub fn desired_size(skin: &Skin) -> Vec2 {
    layout(skin).size
}

/// What the user did in the popout chrome.
#[derive(Default)]
pub struct PopoutEvents {
    pub close: bool,
    pub drag: bool,
    pub menu: bool,
    /// The chevron, for anchoring the skin menu.
    pub chevron: Option<egui::Response>,
}

/// The radius of the window's corners: the skin's (`fallback` without one), none where the
/// corners cannot be transparent ([`Corners::Square`], #166).
fn window_radius(corners: Corners, skin_radius: Option<f32>, fallback: f32) -> f32 {
    match corners {
        Corners::Rounded => skin_radius.unwrap_or(fallback),
        Corners::Square => 0.0,
    }
}

/// Draws the whole popout into `rect`. With [`Corners::Square`] every pixel of `rect` is
/// painted, whatever the skin's shape.
#[allow(clippy::too_many_arguments)]
pub fn draw(ui: &mut egui::Ui, rect: Rect, skin: &Skin, fd: &FrameData<'_>, opacity: f32, fahrenheit: bool, corners: Corners, tex: &mut Textures, icons: &mut IconCache) -> PopoutEvents {
    tex.ensure(ui.ctx(), skin);
    if is_classic(skin) {
        return draw_classic(ui, rect, skin, fd, opacity, fahrenheit, corners);
    }
    let mut ev = PopoutEvents::default();
    let painter = ui.painter_at(rect);
    let p = paint(skin, opacity);
    let m = skin.metrics.clone().unwrap_or_default();
    let typo = skin.typography.clone().unwrap_or_default();
    let l = layout(skin);
    let radius = window_radius(corners, m.corner_radius, 8.0);
    let border = m.border_width.unwrap_or(1.0);
    let pad = l.pad;
    let bloom = fd.bloom;
    let surf = skin.surfaces.clone().unwrap_or_default();

    // Window shape.
    let (kind, sides, rot) = window_kind(skin);
    let win_pts = match kind.as_str() {
        "circle" => ellipse_points(Rect::from_center_size(rect.center(), Vec2::splat(rect.width().min(rect.height()))), 96),
        "ellipse" | "oval" => ellipse_points(rect, 96),
        "capsule" | "pill" => rounded_rect_points(rect, CornerRadiusF32::same(rect.height().min(rect.width()) / 2.0)),
        "polygon" => polygon_points(rect, sides as usize, rot),
        _ => rounded_rect_points(rect, CornerRadiusF32::same(radius)),
    };
    if corners == Corners::Square && kind != "rectangle" {
        // Circles, ellipses, polygons and capsules sit on the window colour instead of black.
        fill_vertical_gradient(&painter, &rounded_rect_points(rect, CornerRadiusF32::ZERO), p.window.0, p.window.1);
    }
    fill_vertical_gradient(&painter, &win_pts, p.window.0, p.window.1);
    if let (Some(img), Some(spec)) = (&tex.window, image_spec(surf.window_image.as_ref())) {
        draw_image(&painter, img, rect, &spec.mode, spec.opacity * opacity);
    }
    let content = Rect::from_min_size(rect.min + l.content.min.to_vec2(), l.content.size());
    // Header band.
    let header = Rect::from_min_size(content.min, vec2(content.width(), l.header_h));
    let rounded_rect = matches!(kind.as_str(), "rectangle");
    if p.header != p.window || tex.header.is_some() {
        let hr = if rounded_rect { header.shrink2(vec2(border, 0.0)).with_min_y(header.top() + border) } else { header.shrink(4.0) };
        let r = if rounded_rect { CornerRadiusF32 { nw: (radius - border).max(0.0), ne: (radius - border).max(0.0), sw: 0.0, se: 0.0 } } else { CornerRadiusF32::same(6.0) };
        fill_vertical_gradient(&painter, &rounded_rect_points(hr, r), p.header.0, p.header.1);
    }
    if let (Some(img), Some(spec)) = (&tex.header, image_spec(surf.header_image.as_ref())) {
        draw_image(&painter, img, header, &spec.mode, spec.opacity * opacity);
    }
    if let Some(rule) = p.header_rule {
        painter.line_segment([pos2(header.left() + border, header.bottom() - 0.5), pos2(header.right() - border, header.bottom() - 0.5)], Stroke::new(1.0_f32, rule));
    }
    // Badge (logo box) + title.
    let mut x = header.left() + pad;
    let hc = header.center().y - (m.header_bottom_padding.unwrap_or(7.0) - 7.0) / 2.0;
    match &tex.logo {
        Some(img) => {
            let lw = skin.header.as_ref().and_then(|h| h.logo.as_ref()).and_then(|l| l.width).unwrap_or(16.0);
            let lh = skin.header.as_ref().and_then(|h| h.logo.as_ref()).and_then(|l| l.height).unwrap_or(16.0);
            painter.image(img.0.id(), Rect::from_min_size(pos2(x, hc - lh / 2.0), vec2(lw, lh)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha((opacity * 255.0) as u8));
            x += lw + 6.0;
        }
        None => {
            let badge = Rect::from_min_size(pos2(x, hc - 11.5), vec2(23.0, 23.0));
            let br = m.badge_corner_radius.unwrap_or(3.0);
            painter.rect_stroke(badge, br, Stroke::new(1.0_f32, p.badge_stroke), egui::StrokeKind::Outside);
            draw_icon(&painter, badge.shrink2(vec2(3.5, 6.0)), Icon::Pulse, p.title);
            x = badge.right() + 10.0;
        }
    }
    let hide_title = skin.header.as_ref().and_then(|h| h.hide_title).unwrap_or(false);
    if !hide_title {
        let title = skin.header.as_ref().and_then(|h| h.title.clone()).unwrap_or_else(|| DEFAULT_TITLE.to_string());
        let tf = title_font(skin, typo.title.as_ref());
        let tracking = typo.title_tracking.unwrap_or(0.0);
        if tracking > 0.05 {
            let em = tracking * PT / tf.size;
            widgets::tracked_text(&painter, pos2(x, hc), Align2::LEFT_CENTER, &title, tf, p.title, em);
        } else {
            painter.text(pos2(x, hc), Align2::LEFT_CENTER, title, tf, p.title);
        }
    }
    // Controls: chevron (skin menu) and close.
    let close = Rect::from_center_size(pos2(header.right() - pad - 8.0, hc), Vec2::splat(20.0));
    let chev = Rect::from_center_size(close.center() - vec2(26.0, 0.0), Vec2::splat(20.0));
    let close_resp = ui.interact(close, ui.scope_id().with("popout-close"), Sense::click());
    let chev_resp = ui.interact(chev, ui.scope_id().with("popout-chevron"), Sense::click());
    let ctl = |hovered: bool| if hovered { p.title } else { p.control };
    painter.line_segment([close.left_top() + vec2(4.0, 4.0), close.right_bottom() - vec2(4.0, 4.0)], Stroke::new(1.6_f32, ctl(close_resp.hovered())));
    painter.line_segment([close.right_top() + vec2(-4.0, 4.0), close.left_bottom() + vec2(4.0, -4.0)], Stroke::new(1.6_f32, ctl(close_resp.hovered())));
    painter.add(Shape::line(vec![chev.left_center() + vec2(3.0, -3.5), chev.center() + vec2(0.0, 3.5), chev.right_center() + vec2(-3.0, -3.5)], Stroke::new(1.4_f32, ctl(chev_resp.hovered()))));
    ev.close = close_resp.clicked();
    ev.menu = chev_resp.clicked();
    ev.chevron = Some(chev_resp);
    let drag_rect = Rect::from_min_max(header.min, pos2(chev.left() - 2.0, header.bottom()));
    let drag = ui.interact(drag_rect, ui.scope_id().with("popout-drag"), egui::Sense::click_and_drag());
    ev.drag = drag.drag_started();

    // Tiles.
    let tile_r = m.tile_corner_radius.unwrap_or(6.0);
    let tile_sw = m.tile_stroke_width.unwrap_or(1.0);
    let tile_bg = |r: Rect| {
        fill_vertical_gradient(&painter, &rounded_rect_points(r, CornerRadiusF32::same(tile_r)), p.tile.0, p.tile.1);
        if let Some((g0, g1)) = p.tile_gloss {
            let gloss = Rect::from_min_size(r.min, vec2(r.width(), r.height() * 0.5));
            fill_vertical_gradient(&painter, &rounded_rect_points(gloss, CornerRadiusF32 { nw: tile_r, ne: tile_r, sw: 0.0, se: 0.0 }), g0, g1);
        }
        if let Some(ts) = p.tile_stroke {
            painter.rect_stroke(r, tile_r, Stroke::new(tile_sw, ts), egui::StrokeKind::Outside);
        }
    };
    let mut y = header.bottom() + l.header_gap;
    let tile_x0 = content.left() + pad;
    let tile_w = content.width() - pad * 2.0;
    // Meter tile.
    let meters = Rect::from_min_size(pos2(tile_x0, y), vec2(tile_w, l.meters_h));
    tile_bg(meters);
    let readings: Vec<Reading> = skin.resolved_quadrants().into_iter().map(|q| reading(q, fd, fahrenheit)).collect();
    let style = skin.meter_style();
    let mut scratch = Series::new(2);
    let positional_on = skin.meters.as_ref().and_then(|m| m.positional_palette).unwrap_or(false);
    let label_f = font(typo.label.as_ref(), 10.0, FontWeight::Semibold);
    let value_f = font(typo.value.as_ref(), 10.0, FontWeight::Semibold);
    let aux_f = font(typo.aux_line.as_ref(), 8.0, FontWeight::Regular);
    let show_aux = skin.meters.as_ref().and_then(|m| m.auxiliary).unwrap_or(false);
    // Rows: one label column width for every row so the bars line up.
    let label_w = readings.iter().map(|r| widgets::text_width(&painter, r.quadrant.label(), label_f.clone())).fold(0.0, f32::max) + 12.0;
    for (i, r) in readings.iter().enumerate() {
        let col = i % l.columns;
        let row = i / l.columns;
        let cell = Rect::from_min_size(pos2(meters.left() + 8.0 + col as f32 * l.tile.x, meters.top() + 7.0 + row as f32 * l.tile.y), l.tile);
        let (acc, lit, unlit) = accent(skin, r.quadrant, opacity, &fd.metric_colors);
        let mut led = LedStyle::new(lit, bloom);
        led.rim = true;
        led.rounding = 1.5;
        led.gap = 2.5;
        if positional_on {
            led.positional = Some(positional(skin, lit, opacity));
        }
        match style {
            MeterStyle::Rows => {
                painter.text(pos2(cell.left() + 2.0, cell.center().y), Align2::LEFT_CENTER, r.quadrant.label(), label_f.clone(), acc);
                let bar = Rect::from_min_max(pos2(cell.left() + label_w, cell.center().y - 3.5), pos2(cell.right() - 10.0, cell.center().y + 3.5));
                led_bar(&painter, bar, 9, r.fraction.unwrap_or(0.0), &led, unlit);
            }
            MeterStyle::Bars => {
                painter.text(cell.left_top(), Align2::LEFT_TOP, r.quadrant.label(), label_f.clone(), p.secondary);
                painter.text(pos2(cell.right() - 8.0, cell.top()), Align2::RIGHT_TOP, &r.text, value_f.clone(), p.primary);
                if show_aux && !r.aux.is_empty() {
                    painter.text(pos2(cell.left() + label_w, cell.top() + 1.0), Align2::LEFT_TOP, &r.aux, aux_f.clone(), p.secondary);
                }
                let top = cell.top() + label_f.size + 3.0;
                let bar = Rect::from_min_max(pos2(cell.left(), top), pos2(cell.right() - 8.0, top + 10.0));
                led_bar(&painter, bar, 24, r.fraction.unwrap_or(0.0), &led, unlit);
            }
            MeterStyle::Vertical => draw_vertical(skin, &painter, cell, r, lit, unlit, &p, &label_f, &led),
            MeterStyle::Graph => {
                painter.text(cell.left_top(), Align2::LEFT_TOP, r.quadrant.label(), label_f.clone(), p.secondary);
                painter.text(pos2(cell.right() - 8.0, cell.top() - 1.0), Align2::RIGHT_TOP, &r.text, value_f.clone(), acc);
                let gr = Rect::from_min_max(pos2(cell.left(), cell.top() + label_f.size + 4.0), pos2(cell.right() - 8.0, cell.bottom() - 4.0));
                let shows_grid = skin.meters.as_ref().and_then(|m| m.graph.as_ref()).and_then(|g| g.shows_grid).unwrap_or(true);
                let (series, max) = series_for(fd, r.quadrant, &mut scratch);
                let max = widgets::eased(painter.ctx(), ("popout-scale", r.quadrant.label()), max);
                let mut g = widgets::Graph::new(vec![GraphLine { series, color: acc, range: (0.0, max) }]);
                g.px_per_update = 3.0;
                g.phase = fd.phase;
                g.glide = fd.glide;
                g.regions = 1;
                g.bloom = bloom;
                g.grid = shows_grid.then(|| with_alpha(p.rule, 0.9));
                g.border = Some(with_alpha(p.rule, 0.9));
                g.fill = 0.18;
                g.line_width = 1.5;
                g.markers = false;
                g.clock = fd.hist.sample_clock();
                draw_graph(&painter, gr, &g);
            }
            MeterStyle::Gauge => draw_gauge(skin, &painter, cell, r, acc, unlit, &p, &label_f, &value_f, bloom),
        }
    }
    y += l.meters_h + l.gap;
    // Per-core strip.
    if l.cores_h > 0.0 {
        let strip = Rect::from_min_size(pos2(tile_x0, y), vec2(tile_w, l.cores_h));
        tile_bg(strip);
        let cores = &fd.smooth.per_core;
        if !cores.is_empty() {
            let (acc, lit, unlit) = accent(skin, Quadrant::Cpu, opacity, &fd.metric_colors);
            let n = cores.len();
            let w = 4.5;
            let pitch = 6.0;
            let x0 = strip.center().x - (n as f32 * pitch - (pitch - w)) / 2.0;
            for i in 0..cores.len() {
                let r = Rect::from_min_size(pos2(x0 + i as f32 * pitch, strip.center().y - w / 2.0), vec2(w, w));
                // A core without a share is unlit (#243).
                let t = (fd.smooth.core_share(i).bar() / 100.0).clamp(0.0, 1.0);
                let c = if t > 0.03 { mix(dim(lit, 0.45), lit, (t * 3.0).min(1.0)) } else { mix(unlit, Color32::BLACK, 0.5) };
                painter.rect_filled(r, 0.5, c);
                if t > 0.4 && bloom > 0.0 {
                    painter.rect_filled(r.expand(1.5), 1.5, with_alpha(acc, 0.18 * bloom));
                }
            }
        }
        y += l.cores_h + l.gap;
    }
    // Top processes.
    let procs = Rect::from_min_max(pos2(tile_x0, y), pos2(tile_x0 + tile_w, content.bottom() - pad));
    tile_bg(procs);
    let heading_f = font(typo.heading.as_ref(), 11.0, FontWeight::Bold);
    let row_f = font(typo.row.as_ref(), 10.0, FontWeight::Regular);
    let rowv_f = font(typo.row_value.as_ref(), 10.0, FontWeight::Bold);
    let hy = procs.top() + 6.0 + heading_f.size * 0.6;
    painter.text(pos2(procs.left() + 8.0, hy), Align2::LEFT_CENTER, format!("TOP {} PROCESSES", l.procs_rows), heading_f.clone(), p.badge);
    painter.text(pos2(procs.right() - 8.0, hy), Align2::RIGHT_CENTER, "CPU", heading_f.clone(), p.secondary);
    let rule_y = (procs.top() + heading_f.size + 14.0).round() + 0.5;
    painter.line_segment([pos2(procs.left() + 8.0, rule_y), pos2(procs.right() - 8.0, rule_y)], Stroke::new(1.0_f32, p.rule));
    let rows = by_cpu(fd.rows, fd.show_self);
    let top = rows.first().map(|r| r.1).unwrap_or(0.0).max(0.5);
    for (i, &(r, cpu)) in rows.iter().take(l.procs_rows).enumerate() {
        let rr = Rect::from_min_size(pos2(procs.left() + 6.0, rule_y + 5.0 + i as f32 * l.row_h), vec2(procs.width() - 12.0, l.row_h - 2.0));
        if cpu > 0.0 {
            painter.rect_filled(rr, 2.0, with_alpha(proc_band(&p, (cpu / top).min(1.0)), opacity));
        }
        let ic = Rect::from_center_size(pos2(rr.left() + 11.0, rr.center().y), vec2(16.0, 16.0));
        match icons.for_process(r.pid, r.path.as_deref()) {
            Some(t) => {
                painter.image(t, ic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha((opacity * 255.0) as u8));
            }
            None => proc_icon(&painter, ic.shrink(2.0), r.has_window),
        }
        widgets::text_fit(&painter, pos2(rr.left() + 24.0, rr.center().y), Align2::LEFT_CENTER, &r.name, row_f.clone(), p.primary, rr.width() - 80.0);
        painter.text(pos2(rr.right() - 3.0, rr.center().y), Align2::RIGHT_CENTER, format!("{cpu:.1}%"), rowv_f.clone(), if cpu > 0.0 { p.badge } else { p.secondary });
    }
    // Window outline (and optional glow).
    if let Some(g) = p.glow {
        if bloom > 0.0 {
            let mut pts = win_pts.clone();
            pts.push(win_pts[0]);
            painter.add(Shape::line(pts, Stroke::new(6.0_f32, with_alpha(g, 0.18 * bloom))));
        }
    }
    if let Some(ws) = p.window_stroke {
        let mut pts = win_pts.clone();
        pts.push(win_pts[0]);
        painter.add(Shape::line(pts, Stroke::new(border, ws)));
    }
    let _ = p.opacity;
    ev
}

/// Classic: header with the orbit mark, a grid of history tiles, the per-core strip, the health
/// line and the busiest processes, all in the application's palette (see [`classic_skin`]).
fn draw_classic(ui: &mut egui::Ui, rect: Rect, skin: &Skin, fd: &FrameData<'_>, opacity: f32, fahrenheit: bool, corners: Corners) -> PopoutEvents {
    let mut ev = PopoutEvents::default();
    let painter = ui.painter_at(rect);
    let p = paint(skin, opacity);
    let typo = skin.typography.clone().unwrap_or_default();
    let l = layout(skin);
    let radius = window_radius(corners, skin.metrics.as_ref().and_then(|m| m.corner_radius), 10.0);
    let pal = &fd.pal;
    let st = theme::status(pal);
    let fade = |c: Color32| with_alpha(c, opacity);
    let accent_ui = fade(pal.accent);
    let hair = p.header_rule.unwrap_or(p.rule);
    let grid_line = p.tile_stroke.unwrap_or(hair);
    let hline = |y: f32| painter.line_segment([pos2(rect.left() + 1.0, y), pos2(rect.right() - 1.0, y)], Stroke::new(1.0_f32, hair));
    painter.rect_filled(rect, radius, p.window.0);

    // Header: mark, title, opacity, chevron and close.
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), l.header_h - 1.0));
    let hc = header.center().y;
    widgets::logo(&painter, pos2(header.left() + 20.0, hc), 16.0, accent_ui);
    let hide_title = skin.header.as_ref().and_then(|h| h.hide_title).unwrap_or(false);
    let mut x = header.left() + 36.0;
    if !hide_title {
        let title = skin.header.as_ref().and_then(|h| h.title.clone()).unwrap_or_else(|| "TMOP".to_string());
        let r = widgets::tracked_text(&painter, pos2(x, hc), Align2::LEFT_CENTER, &title, title_font(skin, typo.title.as_ref()), p.title, 0.14);
        x = r.right() + 8.0;
    }
    painter.text(pos2(x, hc), Align2::LEFT_CENTER, format!("popout \u{b7} {:.0}%", opacity * 100.0), theme::mono(10.0), p.faint);
    hline(header.bottom() + 0.5);
    let close = Rect::from_center_size(pos2(header.right() - 22.0, hc), Vec2::splat(28.0));
    let chev = Rect::from_center_size(close.center() - vec2(36.0, 0.0), Vec2::splat(28.0));
    let close_resp = ui.interact(close, ui.scope_id().with("popout-close"), Sense::click());
    let chev_resp = ui.interact(chev, ui.scope_id().with("popout-chevron"), Sense::click());
    for (r, resp) in [(close, &close_resp), (chev, &chev_resp)] {
        if resp.hovered() {
            painter.rect_filled(r, 4.0, fade(pal.raise(0.08)));
        }
    }
    let ctl = |hovered: bool| Stroke::new(1.8_f32, if hovered { p.title } else { p.faint });
    let c = close.center();
    painter.line_segment([c + vec2(-4.0, -4.0), c + vec2(4.0, 4.0)], ctl(close_resp.hovered()));
    painter.line_segment([c + vec2(4.0, -4.0), c + vec2(-4.0, 4.0)], ctl(close_resp.hovered()));
    let c = chev.center();
    painter.add(Shape::line(vec![c + vec2(-4.5, -2.5), c + vec2(0.0, 2.5), c + vec2(4.5, -2.5)], ctl(chev_resp.hovered())));
    ev.close = close_resp.clicked();
    ev.menu = chev_resp.clicked();
    ev.chevron = Some(chev_resp);
    let drag = ui.interact(Rect::from_min_max(header.min, pos2(chev.left() - 2.0, header.bottom())), ui.scope_id().with("popout-drag"), Sense::click_and_drag());
    ev.drag = drag.drag_started();

    // Tiles: label and value over a 20 px history, a hairline between them.
    let mut y = header.bottom() + 1.0;
    let cols = l.columns;
    let grid = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), l.meters_h));
    painter.rect_filled(grid, 0.0, grid_line);
    let label_f = font(typo.label.as_ref(), 6.75, FontWeight::Regular);
    let value_f = font(typo.value.as_ref(), 8.25, FontWeight::Regular);
    let graph_h = l.tile.y - 30.0;
    let mut scratch = Series::new(2);
    for (i, q) in skin.resolved_quadrants().into_iter().enumerate() {
        let (c, r) = (i % cols, i / cols);
        let cell = Rect::from_min_size(pos2(rect.left() + c as f32 * (l.tile.x + 1.0), y + r as f32 * (l.tile.y + 1.0)), l.tile);
        painter.rect_filled(cell, 0.0, p.tile.0);
        let rd = reading(q, fd, fahrenheit);
        let (acc, _, _) = accent(skin, q, opacity, &fd.metric_colors);
        widgets::tracked_text(&painter, pos2(cell.left() + 10.0, cell.top() + 9.0), Align2::LEFT_TOP, q.label(), label_f.clone(), p.faint, 0.14);
        painter.text(pos2(cell.right() - 10.0, cell.top() + 7.0), Align2::RIGHT_TOP, &rd.text, value_f.clone(), p.primary);
        let (series, max) = series_for(fd, q, &mut scratch);
        let fill = if matches!(q, Quadrant::Cpu | Quadrant::Memory) { 0.2 } else { 0.0 };
        let graph = Rect::from_min_size(pos2(cell.left() + 10.0, cell.top() + 24.0), vec2(cell.width() - 20.0, graph_h));
        widgets::sparkline_timed(&painter, graph, &[(series, acc, (0.0, max))], fill, false, fd.hist.sample_clock());
    }
    y += l.meters_h;
    hline(y - 0.5);

    // Per-core strip.
    if l.cores_h > 0.0 {
        let strip = Rect::from_min_size(pos2(rect.left() + 1.0, y), vec2(rect.width() - 2.0, l.cores_h - 1.0));
        painter.rect_filled(strip, 0.0, p.tile.0);
        let cores = &fd.smooth.per_core;
        let (acc, lit, unlit) = accent(skin, Quadrant::Cpu, opacity, &fd.metric_colors);
        let (w, pitch) = (4.5, 6.0);
        let x0 = strip.center().x - (cores.len() as f32 * pitch - (pitch - w)) / 2.0;
        for i in 0..cores.len() {
            let r = Rect::from_min_size(pos2(x0 + i as f32 * pitch, strip.center().y - w / 2.0), vec2(w, w));
            // A core without a share is unlit (#243).
            let t = (fd.smooth.core_share(i).bar() / 100.0).clamp(0.0, 1.0);
            let c = if t > 0.03 { mix(dim(lit, 0.45), lit, (t * 3.0).min(1.0)) } else { mix(unlit, Color32::BLACK, 0.5) };
            painter.rect_filled(r, 0.5, c);
            if t > 0.4 && fd.bloom > 0.0 {
                painter.rect_filled(r.expand(1.5), 1.5, with_alpha(acc, 0.18 * fd.bloom));
            }
        }
        y += l.cores_h;
        hline(y - 0.5);
    }

    // Health line: a ring in the verdict's colour and the busiest app.
    let verdict = super::health::health(fd.snap, fd.rows, None, fd.lasting);
    let (word, level_color) = match verdict.level {
        // Taking the first readings, or nothing could be read: no word for the health (rule 50).
        super::health::Level::Good if verdict.emphasis.is_empty() => (NONE_TEXT, p.secondary),
        super::health::Level::Good => ("good", st.ok),
        super::health::Level::Elevated => ("elevated", st.warn),
        super::health::Level::Critical => ("critical", st.danger),
    };
    let level_color = fade(level_color);
    let cy = y + (CLASSIC_HEALTH_H - 1.0) / 2.0;
    widgets::ring(&painter, pos2(rect.left() + 22.0, cy), 8.2, 2.2, 1.0, level_color, fade(pal.raise(0.10)));
    let health_f = theme::ui(12.0);
    let mut tx = rect.left() + 38.0;
    for (text, color, f) in [("Health ", p.secondary, health_f.clone()), (word, level_color, theme::semibold(12.0))] {
        tx = painter.text(pos2(tx, cy), Align2::LEFT_CENTER, text, f, color).right();
    }
    if let Some(busiest) = &verdict.busiest {
        widgets::text_fit(&painter, pos2(tx, cy), Align2::LEFT_CENTER, &format!(" \u{b7} {busiest} busiest"), health_f, p.secondary, (rect.right() - 12.0 - tx).max(20.0));
    }
    y += CLASSIC_HEALTH_H;
    hline(y - 0.5);

    // Top processes by CPU.
    let heading_f = font(typo.heading.as_ref(), 6.75, FontWeight::Regular);
    let hy = y + 14.0;
    widgets::tracked_text(&painter, pos2(rect.left() + 12.0, hy), Align2::LEFT_CENTER, &format!("TOP {} PROCESSES", l.procs_rows), heading_f.clone(), p.faint, 0.14);
    let tri = pos2(rect.right() - 16.0, hy + 0.5);
    painter.add(Shape::convex_polygon(vec![tri + vec2(-3.0, -2.0), tri + vec2(3.0, -2.0), tri + vec2(0.0, 2.5)], accent_ui, Stroke::NONE));
    widgets::tracked_text(&painter, pos2(tri.x - 7.0, hy), Align2::RIGHT_CENTER, "CPU", heading_f, accent_ui, 0.1);
    y += CLASSIC_HEADING_H;
    let me = std::process::id();
    let rows = by_cpu(fd.rows, fd.show_self);

    let row_f = font(typo.row.as_ref(), 8.25, FontWeight::Regular);
    let rowv_f = font(typo.row_value.as_ref(), 8.25, FontWeight::Regular);
    for (i, &(r, cpu)) in rows.iter().take(l.procs_rows).enumerate() {
        let rr = Rect::from_min_size(pos2(rect.left() + 6.0, y + i as f32 * l.row_h), vec2(rect.width() - 12.0, l.row_h));
        if i == 0 && cpu > 0.0 {
            painter.rect_filled(rr, 4.0, with_alpha(accent_ui, 0.1 * opacity));
        }
        let own = r.pid == me;
        widgets::text_fit(&painter, pos2(rr.left() + 6.0, rr.center().y), Align2::LEFT_CENTER, &r.name, row_f.clone(), if own { p.faint } else { p.primary }, rr.width() - 70.0);
        painter.text(pos2(rr.right() - 6.0, rr.center().y), Align2::RIGHT_CENTER, format!("{cpu:.1}%"), rowv_f.clone(), if own { p.faint } else { p.primary });
    }
    if let Some(ws) = p.window_stroke {
        painter.rect_stroke(rect, radius, Stroke::new(skin.metrics.as_ref().and_then(|m| m.border_width).unwrap_or(1.0), ws), egui::StrokeKind::Outside);
    }
    ev
}

/// Segmented LED bar with explicit unlit colour (skins give `unlit` directly), a soft
/// glow under the lit run and a lighter top edge on lit segments.
fn led_bar(painter: &egui::Painter, bar: Rect, n: usize, frac: f32, style: &LedStyle, unlit: Color32) {
    let seg_w = (bar.width() - style.gap * (n as f32 - 1.0)) / n as f32;
    let lit_n = ((frac.clamp(0.0, 1.0) * n as f32).round() as usize).min(n);
    if lit_n > 0 && style.bloom > 0.0 {
        let right = bar.left() + lit_n as f32 * (seg_w + style.gap) - style.gap;
        let span = Rect::from_min_max(bar.min, pos2(right, bar.bottom()));
        let c = style.color_at(0.0);
        painter.rect_filled(span.expand(5.0 * style.bloom), 5.0, with_alpha(c, 0.06 * style.bloom));
        painter.rect_filled(span.expand(2.5 * style.bloom), 3.0, with_alpha(c, 0.12 * style.bloom));
    }
    for i in 0..n {
        let x0 = bar.left() + i as f32 * (seg_w + style.gap);
        let r = Rect::from_min_max(pos2(x0, bar.top()), pos2(x0 + seg_w, bar.bottom()));
        if i < lit_n {
            let c = style.color_at((i as f32 + 0.5) / n as f32);
            painter.rect_filled(r, style.rounding, c);
            if style.rim && r.height() >= 4.0 {
                painter.line_segment([pos2(r.left() + 1.0, r.top() + 0.5), pos2(r.right() - 1.0, r.top() + 0.5)], Stroke::new(1.0_f32, lighten(c, 0.45)));
            }
        } else {
            painter.rect_filled(r, style.rounding, unlit);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_vertical(skin: &Skin, painter: &egui::Painter, cell: Rect, r: &Reading, lit: Color32, unlit: Color32, p: &Paint, label_f: &FontId, led: &LedStyle) {
    let meters = skin.meters.clone().unwrap_or_default();
    let op = p.opacity;
    let ground = meters.ground.map(|c| c32(c, op)).unwrap_or(with_alpha(Color32::BLACK, op));
    let inset = meters.inset.clone().unwrap_or_default();
    let inner = cell.shrink2(vec2(4.0, 0.0));
    painter.text(pos2(inner.center().x, inner.top()), Align2::CENTER_TOP, r.quadrant.label(), label_f.clone(), p.primary);
    let well = Rect::from_min_max(pos2(inner.left(), inner.top() + label_f.size + 4.0), pos2(inner.right(), inner.bottom() - label_f.size - 6.0));
    painter.rect_filled(well, 0.0, ground);
    if meters.flat != Some(true) {
        painter.rect_stroke(well, 0.0, Stroke::new(1.0_f32, with_alpha(Color32::WHITE, 0.15 * op)), egui::StrokeKind::Outside);
    } else {
        // Etched: dark top-left, light bottom-right (the classic sunken box).
        painter.line_segment([well.left_bottom(), well.left_top()], Stroke::new(1.0_f32, p.rule));
        painter.line_segment([well.left_top(), well.right_top()], Stroke::new(1.0_f32, p.rule));
        painter.line_segment([well.right_top(), well.right_bottom()], Stroke::new(1.0_f32, with_alpha(Color32::WHITE, op)));
        painter.line_segment([well.right_bottom(), well.left_bottom()], Stroke::new(1.0_f32, with_alpha(Color32::WHITE, op)));
    }
    let leds = Rect::from_min_max(well.min + vec2(inset.leading.unwrap_or(8.0), inset.top.unwrap_or(6.0)), well.max - vec2(inset.trailing.unwrap_or(8.0), inset.bottom.unwrap_or(3.0)));
    let split = meters.split.unwrap_or(2).clamp(1, 8) as usize;
    let segs = meters.segments.unwrap_or(10).clamp(2, 64) as usize;
    let frac = r.fraction.unwrap_or(0.0);
    let col_w = leds.width() / split as f32;
    let lit_n = ((frac * segs as f32).round() as usize).min(segs);
    let seg_h = (leds.height() - 2.0 * (segs as f32 - 1.0)) / segs as f32;
    for c in 0..split {
        let col = Rect::from_min_max(pos2(leds.left() + c as f32 * col_w + 1.0, leds.top()), pos2(leds.left() + (c + 1) as f32 * col_w - 1.0, leds.bottom()));
        for s in 0..segs {
            let y1 = col.bottom() - s as f32 * (seg_h + 2.0);
            let rr = Rect::from_min_max(pos2(col.left(), y1 - seg_h), pos2(col.right(), y1));
            let t = (s as f32 + 0.5) / segs as f32;
            let color = if s < lit_n { led.positional.map(|_| led.color_at(t)).unwrap_or(lit) } else { unlit };
            painter.rect_filled(rr, 0.0, color);
        }
    }
    painter.text(pos2(well.center().x, inner.bottom()), Align2::CENTER_BOTTOM, &r.text, label_f.clone(), p.primary);
}

#[allow(clippy::too_many_arguments)]
fn draw_gauge(skin: &Skin, painter: &egui::Painter, cell: Rect, r: &Reading, acc: Color32, unlit: Color32, p: &Paint, label_f: &FontId, value_f: &FontId, bloom: f32) {
    let g = skin.meters.as_ref().and_then(|m| m.gauge.as_ref());
    let num = |k: &str, d: f32| g.and_then(|g| g.get(k)).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d);
    let col = |k: &str, d: Color32| g.and_then(|g| g.get(k)).and_then(|v| v.as_str()).and_then(Color::parse).map(|c| c32(c, p.opacity)).unwrap_or(d);
    let inner = cell.shrink(4.0);
    let center = inner.center() + vec2(0.0, 6.0);
    let radius = num("radius", inner.width().min(inner.height()) * 0.42);
    let start = num("startAngle", 135.0);
    let sweep = num("sweepAngle", 270.0);
    let arc = |from: f32, to: f32, rad: f32| -> Vec<Pos2> {
        (0..=40)
            .map(|i| {
                let a = (start + sweep * (from + (to - from) * i as f32 / 40.0)).to_radians();
                center + vec2(a.cos(), a.sin()) * rad
            })
            .collect()
    };
    painter.circle_filled(center, radius + num("bezelWidth", 4.0), col("bezel", with_alpha(p.rule, 0.8)));
    painter.circle_filled(center, radius + 1.0, col("face", with_alpha(Color32::from_rgb(0x14, 0x14, 0x16), p.opacity)));
    painter.add(Shape::line(arc(0.0, 1.0, radius - 4.0), Stroke::new(num("trackWidth", 5.0), col("track", unlit))));
    let frac = r.fraction.unwrap_or(0.0);
    if frac > 0.0 {
        if bloom > 0.0 {
            painter.add(Shape::line(arc(0.0, frac, radius - 4.0), Stroke::new(num("arcWidth", 5.0) + 6.0 * bloom, with_alpha(acc, 0.18 * bloom))));
        }
        painter.add(Shape::line(arc(0.0, frac, radius - 4.0), Stroke::new(num("arcWidth", 5.0), col("arc", acc))));
    }
    let majors = num("majorTicks", 5.0).max(2.0) as usize;
    for i in 0..majors {
        let a = (start + sweep * i as f32 / (majors - 1) as f32).to_radians();
        let d = vec2(a.cos(), a.sin());
        painter.line_segment([center + d * (radius - 10.0), center + d * (radius - 7.0)], Stroke::new(1.0_f32, col("majorTick", p.secondary)));
    }
    // No reading: no needle, which at the start of the scale would read as 0 (#243, rule 50).
    if let Some(a) = needle_angle(r, start, sweep) {
        painter.line_segment([center, center + vec2(a.cos(), a.sin()) * (radius - 9.0)], Stroke::new(2.0_f32, col("needle", p.primary)));
    }
    painter.circle_filled(center, 3.0, col("cap", p.primary));
    painter.text(inner.center_top(), Align2::CENTER_TOP, r.quadrant.label(), label_f.clone(), p.secondary);
    painter.text(inner.center_bottom(), Align2::CENTER_BOTTOM, &r.text, value_f.clone(), col("text", p.primary));
}

/// The gauge needle's angle (radians) for a reading; none without a reading.
fn needle_angle(r: &Reading, start: f32, sweep: f32) -> Option<f32> {
    r.fraction.map(|f| (start + sweep * f).to_radians())
}

fn skin_color(c: Color32) -> Color {
    let [r, g, b, a] = theme::srgba_unmultiplied(c);
    Color::rgba(r, g, b, a)
}

/// Meter accent for Classic: the app's metric colour, shifted for text contrast on `pal` (in
/// steps, until it reads at 4.5:1 on the tiles).
fn classic_accent(pal: &Palette, metrics: &MetricColors, q: Quadrant) -> Color32 {
    let c = metrics.get(q.key());
    let shift = |t: f32| if pal.dark { lighten(c, t) } else { dim(theme::darken_for(pal, c), 1.0 - t) };
    (0..=7).map(|i| shift(i as f32 * 0.1)).find(|a| theme::contrast(*a, pal.panel) >= theme::MIN_CONTRAST).unwrap_or_else(|| shift(0.7))
}

/// Classic drawn in the application's own colours (`pal`, `metrics`).
pub fn classic_skin(pal: &Palette, metrics: &MetricColors) -> Skin {
    let mut skin = Skin::classic();
    let solid = |c: Color32| Some(Fill::Solid(skin_color(c)));
    let window = mix(pal.body, pal.card, 0.3);
    skin.surfaces = Some(Surfaces {
        window: solid(window),
        window_stroke: solid(pal.raise(0.10)),
        header: solid(window),
        header_rule: solid(pal.raise(0.08)),
        tile: solid(pal.panel),
        tile_stroke: solid(pal.raise(0.06)),
        badge_stroke: solid(pal.card_stroke),
        ..Default::default()
    });
    skin.ink = Some(Ink {
        title: Some(skin_color(pal.text)),
        primary: Some(skin_color(pal.text)),
        secondary: Some(skin_color(pal.text_dim)),
        control: Some(skin_color(pal.text_dim)),
        grip: Some(skin_color(pal.text_faint)),
        badge: Some(skin_color(if pal.dark { pal.ok } else { dim(pal.ok, 0.7) })),
        rule: Some(skin_color(pal.grid)),
        ..Default::default()
    });
    if let Some(m) = skin.meters.as_mut() {
        for q in Quadrant::ALL {
            let accent = skin_color(classic_accent(pal, metrics, q));
            let unlit = skin_color(pal.grid);
            m.channels.insert(q.key().into(), Channel { accent: Some(accent), lit: None, unlit: Some(unlit) });
        }
    }
    skin
}

/// The processes the "Top processes" lists may name, busiest first, with their CPU share: only
/// those with a reading (#243, rule 46), and TMOP itself only when `show_self`. The idle process
/// (PID 0) is never one.
fn by_cpu(rows: &[crate::process::ProcessRow], show_self: bool) -> Vec<(&crate::process::ProcessRow, f32)> {
    let me = std::process::id();
    let mut v: Vec<_> = rows.iter().filter(|r| r.pid != 0 && (show_self || r.pid != me)).filter_map(|r| Some((r, r.cpu().value()?))).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skin::contrast;

    #[test]
    fn top_lists_name_only_processes_with_a_reading() {
        let row = |pid, cpu| crate::process::ProcessRow { pid, cpu_pct: cpu, ..Default::default() };
        let rows = [row(0, Some(90.0)), row(11, None), row(12, Some(0.0)), row(13, Some(4.0))];
        assert_eq!(by_cpu(&rows, false).iter().map(|r| (r.0.pid, r.1)).collect::<Vec<_>>(), [(13, 4.0), (12, 0.0)]);
    }

    #[test]
    fn the_temp_tile_names_its_sensor_and_source() {
        let h = |what: &str, source: &str| crate::metrics::Hottest { what: what.into(), c: 60.0, source: source.into(), held: false };
        assert_eq!(thermal_caption(&h("GPU", "WDDM")), "GPU \u{b7} WDDM");
        assert_eq!(thermal_caption(&h("CPU", "PawnIO")), "CPU \u{b7} PawnIO");
        assert_eq!(thermal_caption(&h("\\_TZ.TZ00", "ACPI zone")), "ACPI zone");
        let held = crate::metrics::Hottest { held: true, ..h("GPU", "WDDM") };
        assert_eq!(thermal_caption(&held), "GPU \u{b7} WDDM \u{b7} held", "a held temperature says so (rule 44)");
    }

    /// A gauge tile without a reading has no needle (it would point at 0); one at 0 % has.
    #[test]
    fn a_gauge_without_a_reading_has_no_needle() {
        let r = |fraction| Reading { quadrant: Quadrant::Gpu, fraction, text: String::new(), aux: String::new() };
        assert_eq!(needle_angle(&r(None), 135.0, 270.0), None);
        assert_eq!(needle_angle(&r(Some(0.0)), 135.0, 270.0), Some(135f32.to_radians()));
    }

    /// Only a held utilisation is marked: a GPU whose temperature alone is held, or a live GPU
    /// beside a held one, is not (rule 44).
    #[test]
    fn the_gpu_tile_marks_only_a_held_utilisation() {
        use crate::metrics::{GpuAdapter, GpuRead, Snapshot};
        let a = |id: &str, u: f32, read| GpuAdapter { id: id.into(), utilization_pct: Some(u), dedicated_used: Some(1 << 30), read, ..Default::default() };
        let mut s = Snapshot::default();
        s.gpu.dedicated_used = Some(2 << 30);
        for (adapters, grouped, separated) in [
            (vec![a("i", 5.0, GpuRead::Now), a("d", 0.0, GpuRead::Held)], "2.0 GB", "GPU 2 held"),
            (vec![a("i", 0.0, GpuRead::Now), a("d", 3.0, GpuRead::Held)], "held", "GPU 2 held"),
            (vec![a("i", 3.0, GpuRead::Now), a("d", 3.0, GpuRead::Held)], "2.0 GB", "GPU 2 held"),
            (vec![a("d", 3.0, GpuRead::HeldTemps)], "2.0 GB", "2.0 GB"),
        ] {
            s.gpu.utilization_pct = adapters.iter().filter_map(|a| a.utilization_pct).reduce(f32::max);
            s.gpu.adapters = adapters;
            assert_eq!((gpu_aux(&s, false), gpu_aux(&s, true)), (grouped.to_string(), separated.to_string()));
        }
    }

    #[test]
    fn square_corners_have_no_radius() {
        assert_eq!(window_radius(Corners::Rounded, Some(12.0), 8.0), 12.0);
        assert_eq!(window_radius(Corners::Rounded, None, 10.0), 10.0);
        assert_eq!(window_radius(Corners::Square, Some(12.0), 8.0), 0.0);
        assert_eq!(window_radius(Corners::Square, None, 10.0), 0.0);
    }

    /// Process rows stay readable on their heat band in every built-in skin, Classic included.
    #[test]
    fn process_rows_are_readable() {
        let mut skins: Vec<Skin> = crate::skin::built_in().into_iter().filter(|s| s.id != "classic").collect();
        skins.extend(crate::palette::built_in().iter().map(|p| classic_skin(&p.palette, &MetricColors::default())));
        for s in &skins {
            let p = paint(s, 1.0);
            for t in [0.0, 0.5, 1.0] {
                let band = skin_color(proc_band(&p, t));
                for (what, fg, min) in [("name", p.primary, 4.5), ("value", p.badge, 3.0)] {
                    let r = contrast(skin_color(fg), band);
                    assert!(r >= min, "{}: {what} on band t={t} is {r:.2}:1", s.id);
                }
            }
        }
    }

    /// A metric colour override reaches Classic's accent for that metric only, and skins that
    /// leave a channel unset fall back to it.
    #[test]
    fn metric_overrides_reach_popout_accents() {
        let mut g = crate::settings::Graphs::default();
        g.metric_colors.insert("cpu".into(), "#2040FF".into());
        let m = MetricColors::from_settings(&g);
        let pal = theme::DARK;
        let (base, custom) = (classic_skin(&pal, &MetricColors::default()), classic_skin(&pal, &m));
        assert_ne!(base.channel(Quadrant::Cpu).accent, custom.channel(Quadrant::Cpu).accent);
        assert_eq!(base.channel(Quadrant::Disk).accent, custom.channel(Quadrant::Disk).accent);
        let bare = Skin { meters: None, ..Skin::classic() };
        assert_eq!(accent(&bare, Quadrant::Cpu, 1.0, &m).0, Color32::from_rgb(0x20, 0x40, 0xFF));
        assert_eq!(accent(&bare, Quadrant::Disk, 1.0, &m).0, channel_default(Quadrant::Disk));
    }

    /// Classic's title is in the display font; other skins, and a user skin that reuses the
    /// id `classic`, keep their own typography.
    #[test]
    fn only_classic_uses_the_display_font() {
        let classic = classic_skin(&theme::DARK, &MetricColors::default());
        assert_eq!(title_font(&classic, None), theme::display(11.0 * PT));
        let mut user = classic.clone();
        user.source = SkinSource::File(PathBuf::from("classic.tmogskin"));
        assert_eq!(title_font(&user, None), theme::bold(11.0 * PT));
        for s in crate::skin::built_in().into_iter().filter(|s| s.id != "classic") {
            let typo = s.typography.clone().unwrap_or_default();
            assert_eq!(title_font(&s, typo.title.as_ref()), font(typo.title.as_ref(), 11.0, FontWeight::Bold), "{}", s.id);
        }
    }

    /// Classic draws its header, tiles, health line and list inside the window size it asks for.
    #[test]
    fn classic_fits_its_window() {
        let pal = theme::DARK;
        let skin = classic_skin(&pal, &MetricColors::default());
        let size = desired_size(&skin);
        assert_eq!(size.x, CLASSIC_W);
        assert!((400.0..460.0).contains(&size.y), "{size:?}");
        let ctx = egui::Context::default();
        pal.apply(&ctx);
        theme::install_fonts(&ctx, None);
        let (snap, mut hist, smooth) = (crate::metrics::Snapshot::default(), crate::metrics::History::new(60), crate::ui::Smooth::default());
        for i in 0..30 {
            hist.cpu.push(i as f32);
            hist.memory.push(50.0);
            hist.net_rx.push(10.0);
            hist.net_tx.push(5.0);
        }
        let rows = vec![crate::process::ProcessRow { pid: 4, name: "chrome.exe".into(), cpu_pct: Some(18.4), ..Default::default() }, crate::process::ProcessRow { pid: 8, name: "unread".into(), ..Default::default() }];
        let mut icons = IconCache::new(&ctx);
        for corners in [Corners::Rounded, Corners::Square] {
            ctx.run_ui(egui::RawInput::default(), |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let fd = FrameData { snap: &snap, hist: &hist, rows: &rows, smooth: &smooth, pal, metric_colors: MetricColors::default(), bloom: 0.0, phase: 0.0, glide: false, time: 0.0, show_self: false, lasting: Default::default(), gpus_separated: false, disks_separated: false };
                    let ev = draw(ui, Rect::from_min_size(pos2(0.0, 0.0), size), &skin, &fd, 0.85, false, corners, &mut Textures::default(), &mut icons);
                    assert!(!ev.close && !ev.menu);
                });
            }).drop_without_applying_deltas();
        }
    }

    #[test]
    fn classic_follows_the_app_palette_and_is_readable() {
        for pal in crate::palette::built_in().into_iter().map(|p| p.palette) {
            let s = classic_skin(&pal, &MetricColors::default());
            let tile = s.surfaces.as_ref().unwrap().tile.as_ref().unwrap().top().unwrap();
            assert_eq!(tile, skin_color(pal.panel));
            let ink = s.ink.as_ref().unwrap();
            for fg in [ink.primary, ink.secondary, ink.title] {
                let r = contrast(fg.unwrap(), tile);
                assert!(r >= 4.5, "dark={} ink {} is {r:.2}:1", pal.dark, fg.unwrap());
            }
            for q in s.resolved_quadrants() {
                let a = s.channel(q).accent.unwrap();
                let r = contrast(a, tile);
                assert!(r >= 4.5, "dark={} {} accent {a} is {r:.2}:1", pal.dark, q.key());
            }
        }
    }
}
