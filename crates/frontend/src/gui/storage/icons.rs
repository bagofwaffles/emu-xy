//! The file browser's icons, painted (the window's text face has none).

use eframe::egui::{pos2, vec2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke};

/// What an icon stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Folder,
    Audio,
    File,
    Link,
    Up,
    /// The two places.
    YourFiles,
    SystemFiles,
}

/// Paints `icon` in the square around `c` with sides of `size` points.
pub fn paint(p: &Painter, icon: Icon, c: Pos2, size: f32, col: Color32) {
    // a 16-unit grid
    let k = size / 16.0;
    let at = |x: f32, y: f32| c + vec2((x - 8.0) * k, (y - 8.0) * k);
    let line = Stroke::new((1.2 * k).max(1.0), col);
    let r = CornerRadius::same(1);
    match icon {
        Icon::Folder => {
            p.rect_filled(Rect::from_min_max(at(1.5, 3.0), at(7.5, 6.0)), r, col);
            p.rect_filled(Rect::from_min_max(at(1.5, 4.5), at(14.5, 13.0)), r, col);
        }
        Icon::File | Icon::Link => {
            let pts = [
                (3.5, 1.5),
                (9.5, 1.5),
                (12.5, 4.5),
                (12.5, 14.5),
                (3.5, 14.5),
            ];
            p.add(Shape::closed_line(
                pts.map(|(x, y)| at(x, y)).to_vec(),
                line,
            ));
            if icon == Icon::Link {
                arrow(p, at(6.0, 8.5), at(10.5, 8.5), line);
            } else {
                p.add(Shape::line(
                    vec![at(9.5, 1.5), at(9.5, 4.5), at(12.5, 4.5)],
                    line,
                ));
            }
        }
        Icon::Audio | Icon::YourFiles => note(p, &at, k, line, col),
        Icon::Up => arrow(p, at(8.0, 13.0), at(8.0, 3.0), line),
        Icon::SystemFiles => {
            // a chip with its legs
            p.rect_stroke(
                Rect::from_min_max(at(4.0, 4.0), at(12.0, 12.0)),
                r,
                line,
                eframe::egui::StrokeKind::Middle,
            );
            for i in [6.0, 10.0] {
                for (a, b) in [
                    (at(i, 1.5), at(i, 4.0)),
                    (at(i, 12.0), at(i, 14.5)),
                    (at(1.5, i), at(4.0, i)),
                    (at(12.0, i), at(14.5, i)),
                ] {
                    p.line_segment([a, b], line);
                }
            }
        }
    }
}

fn note(p: &Painter, at: &dyn Fn(f32, f32) -> Pos2, k: f32, line: Stroke, col: Color32) {
    p.circle_filled(at(4.8, 12.2), 2.1 * k, col);
    p.circle_filled(at(11.8, 10.8), 2.1 * k, col);
    p.add(Shape::line(
        vec![at(6.5, 12.2), at(6.5, 3.8), at(13.5, 2.4), at(13.5, 10.8)],
        line,
    ));
}

fn arrow(p: &Painter, from: Pos2, to: Pos2, line: Stroke) {
    let d = (to - from).normalized() * (to - from).length() * 0.45;
    let side = vec2(-d.y, d.x);
    p.line_segment([from, to], line);
    for s in [side, -side] {
        p.line_segment([to, to - d + s], line);
    }
}

/// A disclosure triangle around `c`: down when `open`, else right.
pub fn triangle(p: &Painter, c: Pos2, k: f32, open: bool, col: Color32) {
    let pts = if open {
        vec![(-k, -k * 0.6), (k, -k * 0.6), (0.0, k * 0.8)]
    } else {
        vec![(-k * 0.6, -k), (k * 0.8, 0.0), (-k * 0.6, k)]
    };
    let pts = pts
        .into_iter()
        .map(|(x, y)| pos2(c.x + x, c.y + y))
        .collect();
    p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
}
