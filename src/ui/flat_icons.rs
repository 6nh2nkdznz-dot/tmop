//! Front-facing line icons on a 24-unit grid.
use super::widgets::{draw_icon, Icon};
use eframe::egui;
pub(super) fn draw(p: &egui::Painter, r: egui::Rect, icon: Icon, c: egui::Color32) {
    let k = r.width() / 24.;
    let pt = |x: f32, y: f32| r.min + egui::vec2(x * k, y * k);
    let s = egui::Stroke::new(1.65 * k, c);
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
        p.rect_stroke(
            egui::Rect::from_min_size(pt(x, y), egui::vec2(w * k, h * k)),
            2,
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
        _ => draw_icon(p, r, icon, c),
    }
}
