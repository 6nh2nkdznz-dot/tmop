//! Front-facing line icons on a 24-unit grid.
use super::hardware::Hardware;
use super::widgets::{draw_icon, Icon};
use eframe::egui;

/// The front-facing icon for a summary card's hardware drawing, or `None` for a kind the cards do not
/// use (those keep their own drawing). No wildcard: a new kind has to be placed here.
pub(super) fn for_hardware(h: Hardware) -> Option<Icon> {
    match h {
        Hardware::Cpu => Some(Icon::Cpu),
        Hardware::Memory => Some(Icon::Memory),
        Hardware::Disk | Hardware::Hdd => Some(Icon::Disk),
        Hardware::Gpu => Some(Icon::Gpu),
        Hardware::Network => Some(Icon::Network),
        Hardware::Battery | Hardware::Npu | Hardware::Mainboard | Hardware::CpuExploded => None,
    }
}

/// Corner radius in px of a `w` x `h` unit rectangle drawn at `k` px per unit: a fifth of its short side,
/// at most two units, so a small square stays a square.
fn corner_radius(w: f32, h: f32, k: f32) -> u8 {
    (w.min(h) * 0.2 * k).clamp(0.5, 2. * k).round() as u8
}

/// Draws `icon` front-facing into the square `r`; an icon without a front-facing form is drawn
/// isometric (see [`glyph`]).
pub(super) fn draw(p: &egui::Painter, r: egui::Rect, icon: Icon, c: egui::Color32) {
    glyph(p, r, icon, c);
}

/// Draws `icon` front-facing and returns true, or, for an icon that has no front-facing form (the small
/// controls), draws the isometric one and returns false. Every icon is named, so a new one is a compile
/// error here until it is placed; the tests require a front-facing form for the navigation icons, the gear,
/// the popout and the summary cards.
fn glyph(p: &egui::Painter, r: egui::Rect, icon: Icon, c: egui::Color32) -> bool {
    let k = r.width() / 24.;
    let pt = |x: f32, y: f32| r.min + egui::vec2(x * k, y * k);
    // Modest on the large summary-card icons: scaled up to a box of 48 px it would be heavier than the text.
    let s = egui::Stroke::new((1.65 * k).min(2.2), c);
    let line = |v: &[(i32, i32)]| {
        p.add(egui::Shape::line(
            v.iter().map(|&(x, y)| pt(x as f32, y as f32)).collect(),
            s,
        ));
    };
    let ring = |x: f32, y: f32, d: f32| {
        p.circle_stroke(pt(x, y), d * k, s);
    };
    let rect = |x: f32, y: f32, w: f32, h: f32| {
        // Corner radius follows the size of the rectangle, so a small square stays a square.
        let radius = corner_radius(w, h, k);
        p.rect_stroke(
            egui::Rect::from_min_size(pt(x, y), egui::vec2(w * k, h * k)),
            radius,
            s,
            egui::StrokeKind::Middle,
        );
    };
    let arc = |a: f32, b: f32, d: f32| {
        p.add(egui::Shape::line(
            (0..=36)
                .map(|i| {
                    let t = a + (b - a) * i as f32 / 36.;
                    pt(12. + d * t.cos(), 12. + d * t.sin())
                })
                .collect(),
            s,
        ));
    };
    match icon {
        Icon::Home => line(&[
            (3, 10),
            (12, 3),
            (21, 10),
            (21, 20),
            (15, 20),
            (15, 14),
            (9, 14),
            (9, 20),
            (3, 20),
            (3, 10),
        ]),
        Icon::Chart => {
            rect(2., 3., 20., 18.);
            line(&[(4, 13), (7, 13), (10, 8), (14, 16), (17, 11), (20, 11)]);
        }
        Icon::List => {
            for y in [5, 12, 19] {
                line(&[(8, y), (21, y)]);
                p.circle_filled(pt(3.5, y as f32), 1.45 * k, c);
            }
        }
        Icon::Container => {
            line(&[
                (3, 7),
                (12, 2),
                (21, 7),
                (21, 17),
                (12, 22),
                (3, 17),
                (3, 7),
                (12, 12),
                (21, 7),
            ]);
            line(&[(12, 12), (12, 22)]);
        }
        Icon::Info => {
            ring(12., 12., 9.5);
            line(&[(12, 11), (12, 17)]);
            p.circle_filled(pt(12., 7.), 1.15 * k, c);
        }
        Icon::History => {
            arc(-2.8, 2.65, 9.);
            line(&[(3, 3), (3, 9), (9, 9)]);
            line(&[(12, 6), (12, 12), (16, 15)]);
        }
        Icon::Power => {
            arc(-1.05, 4.19, 9.);
            line(&[(12, 2), (12, 12)]);
        }
        Icon::User => {
            ring(12., 7., 4.);
            line(&[
                (4, 21),
                (4, 18),
                (6, 15),
                (9, 14),
                (15, 14),
                (18, 15),
                (20, 18),
                (20, 21),
                (4, 21),
            ]);
        }
        Icon::Wrench => line(&[
            (10, 10),
            (10, 6),
            (13, 3),
            (17, 3),
            (14, 7),
            (17, 10),
            (21, 7),
            (21, 11),
            (18, 14),
            (14, 14),
            (6, 22),
            (2, 18),
            (10, 10),
        ]),
        Icon::Bolt => line(&[
            (14, 2),
            (4, 14),
            (11, 14),
            (10, 22),
            (20, 10),
            (13, 10),
            (14, 2),
        ]),
        Icon::Record => {
            ring(12., 12., 9.5);
            p.circle_filled(pt(12., 12.), 4.4 * k, c);
        }
        Icon::Globe => {
            ring(12., 12., 9.5);
            line(&[(3, 12), (21, 12)]);
            line(&[
                (12, 3),
                (9, 6),
                (8, 12),
                (9, 18),
                (12, 21),
                (15, 18),
                (16, 12),
                (15, 6),
                (12, 3),
            ]);
        }
        Icon::Apps => {
            for x in [3., 14.] {
                for y in [3., 14.] {
                    rect(x, y, 7., 7.);
                }
            }
        }
        Icon::Driver | Icon::Cpu => {
            rect(5., 5., 14., 14.);
            rect(9., 9., 6., 6.);
            for a in [8, 12, 16] {
                for (b, d) in [(2, 5), (19, 22)] {
                    line(&[(a, b), (a, d)]);
                    line(&[(b, a), (d, a)]);
                }
            }
        }
        Icon::Disk => {
            rect(3., 13., 18., 7.);
            line(&[(3, 15), (6, 4), (18, 4), (21, 15)]);
            line(&[(15, 17), (18, 17)]);
        }
        Icon::Gauge => {
            arc(2.45, 6.98, 9.5);
            line(&[(12, 12), (17, 7)]);
            ring(12., 12., 1.5);
            line(&[(5, 19), (19, 19)]);
        }
        Icon::Gear => {
            ring(12., 12., 3.5);
            p.add(egui::Shape::closed_line(
                (0..32)
                    .map(|i| {
                        let t = (i as f32 - 0.5) * std::f32::consts::TAU / 32.;
                        let d = if i % 4 < 2 { 10. } else { 7.8 };
                        pt(12. + d * t.cos(), 12. + d * t.sin())
                    })
                    .collect(),
                s,
            ));
        }
        Icon::Popout => {
            rect(2., 4., 20., 16.);
            rect(11., 11., 8., 6.);
        }
        Icon::Memory => {
            rect(2., 5., 20., 13.);
            for x in [5, 10, 15] {
                rect(x as f32, 8., 3., 6.);
            }
            for x in [5, 8, 11, 15, 18] {
                line(&[(x, 18), (x, 20)]);
            }
        }
        Icon::Gpu => {
            rect(2., 5., 20., 13.);
            ring(9., 11.5, 4.);
            ring(9., 11.5, 1.);
            for y in [9, 12, 15] {
                line(&[(16, y), (19, y)]);
            }
            line(&[(6, 18), (6, 20), (15, 20), (15, 18)]);
        }
        Icon::Network => {
            rect(8., 2., 8., 6.);
            rect(2., 15., 8., 6.);
            rect(14., 15., 8., 6.);
            line(&[(12, 8), (12, 11)]);
            line(&[(6, 15), (6, 11), (18, 11), (18, 15)]);
        }
        Icon::Thermal => {
            ring(10., 17., 4.);
            line(&[(8, 13), (8, 5), (9, 3), (11, 3), (12, 5), (12, 13)]);
            line(&[(10, 10), (10, 17)]);
            for y in [5, 9, 13] {
                line(&[(16, y), (19, y)]);
            }
        }
        Icon::Refresh
        | Icon::Pulse
        | Icon::Close
        | Icon::Chevron
        | Icon::ChevronDown
        | Icon::ChevronRight
        | Icon::Play
        | Icon::Pause
        | Icon::Stop
        | Icon::Folder
        | Icon::Warning
        | Icon::Alert
        | Icon::Octagon
        | Icon::Shield
        | Icon::Search
        | Icon::Pin
        | Icon::Moon
        | Icon::Sun
        | Icon::Dots
        | Icon::Copy
        | Icon::Check
        | Icon::ArrowRight
        | Icon::Link => {
            draw_icon(p, r, icon, c);
            return false;
        }
    }
    true
}

/// Runs `paint` in one headless frame (no window) and returns the box around everything it drew, as
/// tessellated, and the label-like extras the caller returned.
#[cfg(test)]
pub(super) fn painted_bounds<T>(paint: impl FnOnce(&egui::Painter) -> T) -> (Option<egui::Rect>, T) {
    let ctx = egui::Context::default();
    super::theme::DARK.apply(&ctx);
    super::theme::install_fonts(&ctx, None);
    let mut paint = Some(paint);
    let mut extra = None;
    let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
        let p = root.painter().clone();
        extra = paint.take().map(|f| f(&p));
    });
    let mut bounds: Option<egui::Rect> = None;
    out.textures_delta.clear();
    for prim in ctx.tessellate(std::mem::take(&mut out.shapes), 1.0) {
        if let egui::epaint::Primitive::Mesh(m) = prim.primitive {
            for v in &m.vertices {
                let r = egui::Rect::from_min_max(v.pos, v.pos);
                bounds = Some(bounds.map_or(r, |b| b.union(r)));
            }
        }
    }
    (bounds, extra.expect("the frame ran"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Page;
    use egui::{pos2, vec2, Rect};

    const BOX: f32 = 20.;
    /// The tessellator feathers every edge by about half a pixel.
    const FEATHER: f32 = 1.;

    /// Every icon the program shows front-facing has one: the page icons of the sidebar, the gear, the
    /// popout and the hardware of every summary card. A missing one would silently come out isometric.
    #[test]
    fn every_shown_icon_has_a_front_facing_form() {
        let mut wanted: Vec<(String, Icon)> = Page::NAV.iter().map(|p| (format!("page {}", p.id()), p.icon())).collect();
        wanted.push(("settings page".into(), Page::Settings.icon()));
        wanted.push(("gear".into(), Icon::Gear));
        wanted.push(("popout".into(), Icon::Popout));
        for h in [Hardware::Cpu, Hardware::Memory, Hardware::Disk, Hardware::Hdd, Hardware::Gpu, Hardware::Network] {
            let icon = for_hardware(h).unwrap_or_else(|| panic!("summary card kind {h:?} has no front-facing icon"));
            wanted.push((format!("summary card {h:?}"), icon));
        }
        let ctx = egui::Context::default();
        let p = egui::Painter::new(ctx, egui::LayerId::background(), Rect::EVERYTHING);
        for (what, icon) in wanted {
            assert!(glyph(&p, Rect::from_min_size(pos2(0., 0.), vec2(BOX, BOX)), icon, egui::Color32::WHITE), "{what} ({icon:?}) falls back to the isometric drawing");
        }
    }

    /// Whatever a front-facing icon draws stays inside the box it was given, at the sidebar size and at the
    /// size of a summary card.
    #[test]
    fn front_facing_icons_stay_inside_their_box() {
        let all = [
            Icon::Home, Icon::Chart, Icon::List, Icon::Container, Icon::Info, Icon::History, Icon::Power, Icon::User, Icon::Wrench, Icon::Bolt, Icon::Record, Icon::Globe,
            Icon::Apps, Icon::Driver, Icon::Disk, Icon::Gauge, Icon::Gear, Icon::Popout, Icon::Cpu, Icon::Memory, Icon::Gpu, Icon::Network, Icon::Thermal,
        ];
        for side in [16., 20., 22., 48.] {
            let r = Rect::from_min_size(pos2(40., 40.), vec2(side, side));
            for icon in all {
                let (b, _) = painted_bounds(|p| draw(p, r, icon, egui::Color32::WHITE));
                let b = b.unwrap_or_else(|| panic!("{icon:?} drew nothing"));
                assert!(r.expand(FEATHER).contains_rect(b), "{icon:?} at {side} px leaves its box: {b:?} not in {r:?}");
            }
        }
    }

    /// A rectangle's corner radius follows its size, and the stroke of a big icon stays modest.
    #[test]
    fn small_squares_stay_squares_and_big_icons_stay_light() {
        let small = Rect::from_min_size(pos2(0., 0.), vec2(BOX, BOX));
        let (b, _) = painted_bounds(|p| draw(p, small, Icon::Apps, egui::Color32::WHITE));
        assert!(b.is_some());
        // A 7-unit square at 20 px (the squares of "Apps") is 5.8 px wide: its radius is at most a fifth of
        // the side (plus the rounding to whole pixels), not a fixed 2 px, which would make it a circle.
        let side = 7. * BOX / 24.;
        let radius = f32::from(corner_radius(7., 7., BOX / 24.));
        assert!(radius <= side * 0.2 + 0.5, "radius {radius} px on a {side} px square");
        assert!(f32::from(corner_radius(20., 13., 2.)) > radius, "a big rectangle keeps a rounder corner");
        // 2.2 px is the stroke cap; 48 px would give 3.3 px.
        let big = Rect::from_min_size(pos2(0., 0.), vec2(48., 48.));
        let (b, _) = painted_bounds(|p| draw(p, big, Icon::Popout, egui::Color32::WHITE));
        let b = b.unwrap();
        // The popout's outer rectangle spans x 2..22 of 24 units: the stroke reaches half its width outside.
        assert!(b.width() <= 20. * 2. + 2.2 + FEATHER + 0.01, "{b:?}");
    }
}
