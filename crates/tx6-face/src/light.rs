//! What shines: the dots, the light at the power switch, and the display.

use crate::geom::{Affine, Area, Bounds, P};
use crate::path::{flatten, rect_path, Geom, Rings};
use crate::raster::{Cover, Op, Soft};
use crate::surface::{lay, Surface};

/// What the drivers are sent for the most light: 58 for the red and the green LEDs, 255 for the
/// blue ones.
const FULL: [f32; 3] = [58.0, 58.0, 255.0];

/// The colours of the LEDs as light: red, red and green together, green, blue.
const RED: [f32; 3] = [1.0, 0.028, 0.012];
const AMBER: [f32; 3] = [1.0, 0.33, 0.010];
const GREEN: [f32; 3] = [0.050, 0.85, 0.095];
const BLUE: [f32; 3] = [0.055, 0.17, 1.0];

/// A lit LED: its colour and how bright it looks, both up to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    pub color: [f32; 3],
    pub level: f32,
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// How an LED looks at these levels, `full` being the most of each; `None` when it is dark.
///
/// A driver's level is a share of time, so of light. The eye goes by about its square root: the
/// lowest level of 4 in 58 is not a fourteenth as bright as full but a quarter.
fn glow(levels: [u8; 3], full: [f32; 3]) -> Option<Glow> {
    let [r, g, b]: [f32; 3] = std::array::from_fn(|i| f32::from(levels[i]) / full[i]);
    if r + g + b <= 0.0 {
        return None;
    }
    // equal parts are amber, on both sides of it the colour goes over to red and to green
    let warm = r + g;
    let green = if warm > 0.0 { g / warm } else { 0.0 };
    let warm_color = if green < 0.5 {
        mix(RED, AMBER, green * 2.0)
    } else {
        mix(AMBER, GREEN, green * 2.0 - 1.0)
    };
    let light: [f32; 3] = std::array::from_fn(|i| warm_color[i] * warm + BLUE[i] * b);
    let most = light.iter().fold(0.0f32, |a, &b| a.max(b));
    Some(Glow {
        color: light.map(|v| crate::surface::from_light(v / most)),
        level: (warm + b).min(1.0).sqrt(),
    })
}

/// A dot of the meters: red and green as they are sent.
pub fn row_glow([r, g]: [u8; 2]) -> Option<Glow> {
    glow([r, g, 0], FULL)
}

/// The dot of a track button: red, green and blue as they are sent.
pub fn track_glow(levels: [u8; 3]) -> Option<Glow> {
    glow(levels, FULL)
}

/// The light at the power switch, each of its three up to 255.
pub fn side_glow(levels: [u8; 3]) -> Option<Glow> {
    glow(levels, [255.0; 3])
}

/// How far the shine of a dot goes, in its radii.
pub const SHINE: f32 = 5.0;

/// A lit dot of radius `r` pixels round `centre`, with its shine on what is round it, if any of
/// it is in `open`, where light can go. The dot itself is left out if it is not `seen`.
pub fn dot(centre: P, r: f32, g: Glow, open: Area, seen: bool) -> Option<Op> {
    let reach = r * SHINE;
    let area = Bounds {
        x0: centre.0 - reach,
        y0: centre.1 - reach,
        x1: centre.0 + reach,
        y1: centre.1 + reach,
    }
    .area()
    .meet(&open);
    if area.is_empty() {
        return None;
    }
    let mut s = Surface::<4>::new(area);
    let v = g.level;
    // the middle is so bright that the colour goes out of it
    let hot = mix(g.color, [1.0; 3], 0.62 * v);
    for y in area.y0..area.y1 {
        for (x, p) in (area.x0..area.x1).zip(s.row_mut(y, area.x0, area.x1)) {
            let (dx, dy) = (x as f32 + 0.5 - centre.0, y as f32 + 0.5 - centre.1);
            let d = dx.hypot(dy);
            let far = d / reach;
            if far < 1.0 {
                let soft = 1.0 - far * far;
                let near = (1.0 - d / (2.2 * r)).max(0.0);
                let k = v * (0.34 * soft * soft * soft * soft + 0.42 * near * near);
                lay(p, &[g.color[0], g.color[1], g.color[2], 1.0], k);
            }
            let disc = (r + 0.5 - d).clamp(0.0, 1.0);
            if seen && disc > 0.0 {
                let t = (d / r).min(1.0);
                let c = mix(hot, g.color, t * t);
                lay(p, &[c[0], c[1], c[2], 1.0], disc * (0.45 + 0.55 * v));
            }
        }
    }
    Some(Op::Stamp {
        area,
        soft: Soft::All(s),
    })
}

// ---------------------------------------------------------------------------------------------
// The display.

pub const COLUMNS: usize = 48;
pub const ROWS: usize = 64;

/// The colour of a lit pixel, and of its light in the glass round it.
const LIT: [f32; 3] = [0.925, 0.965, 0.995];
const HAZE: [f32; 3] = [0.24, 0.34, 0.80];

/// Of a pixel's width: the dark line between two, and how round its corners are.
const GAP: f32 = 0.085;
const ROUND: f32 = 0.13;

/// Which part of which picture elements the display's pixels cover, at one size.
pub struct Grid {
    area: Area,
    /// A pixel's part of the display: its place in `area` and how much of that is covered.
    parts: Vec<(u32, f32)>,
    /// Where each pixel's parts end, row by row.
    ends: Vec<u32>,
    /// How wide a pixel is.
    pitch: f32,
    /// How much of each place in `area` the glass leaves open.
    open: Vec<f32>,
}

impl Grid {
    /// For the display's pixels in `place`, which `m` maps to pixels of the picture. They show
    /// through `glass`, an outline in the picture; all of them without one.
    pub fn new(place: Bounds, glass: &Rings, m: &Affine) -> Grid {
        // a little more round it, for the haze
        let pitch = place.width() / COLUMNS as f32 * m.scale_of() as f32;
        let haze = (3.0 * pitch).ceil() as i32;
        let area = place.mapped(m).area().grow(haze, haze);
        let (w, h) = (place.width() / COLUMNS as f32, place.height() / ROWS as f32);
        let mut grid = Grid {
            area,
            parts: Vec::new(),
            ends: Vec::with_capacity(COLUMNS * ROWS),
            pitch,
            open: Vec::new(),
        };
        let mut cover = Cover::default();
        let everywhere = if glass.bounds.is_none() { 1.0 } else { 0.0 };
        grid.open = vec![everywhere; area.width() * area.height()];
        if glass.bounds.is_some() {
            cover.fill(glass, area);
            cover.rows(|y, x, c| {
                let at = (y - area.y0) as usize * area.width() + (x - area.x0) as usize;
                grid.open[at..at + c.len()].copy_from_slice(c);
            });
        }
        for row in 0..ROWS {
            for column in 0..COLUMNS {
                let shape = Geom::Path(rect_path(
                    place.x0 + (column as f32 + GAP / 2.0) * w,
                    place.y0 + (row as f32 + GAP / 2.0) * h,
                    w * (1.0 - GAP),
                    h * (1.0 - GAP),
                    w * ROUND,
                    h * ROUND,
                ));
                let mut rings = Rings::default();
                for (points, _) in flatten(&shape, 0.05 / m.scale_of() as f32) {
                    rings.add(points, m);
                }
                if let Some(b) = rings.bounds {
                    cover.fill(&rings, b.area());
                    cover.rows(|y, x, c| {
                        let at = (y - area.y0) as usize * area.width() + (x - area.x0) as usize;
                        let parts = c.iter().enumerate().filter(|(_, &c)| c > 0.0);
                        grid.parts.extend(parts.map(|(i, &c)| ((at + i) as u32, c)));
                    });
                }
                grid.ends.push(grid.parts.len() as u32);
            }
        }
        grid
    }

    /// The display showing `pixels` at `contrast`, of 255.
    pub fn draw(&self, pixels: &[[u8; COLUMNS]; ROWS], contrast: u8, out: &mut Vec<Op>) {
        let mut mask = Surface::<1>::new(self.area);
        let mut from = 0;
        let mut any = false;
        for (&lit, &end) in pixels.iter().flatten().zip(&self.ends) {
            if lit != 0 {
                any = true;
                for &(at, c) in &self.parts[from..end as usize] {
                    mask.px[at as usize][0] += c;
                }
            }
            from = end as usize;
        }
        if !any {
            return;
        }
        let v = brightness(contrast);
        mask.px.iter_mut().for_each(|p| p[0] = p[0].min(1.0) * v);
        let mut haze = mask.clone();
        haze.blur(0.9 * self.pitch, 0.9 * self.pitch);
        haze.px.iter_mut().for_each(|p| p[0] *= 0.20);
        for s in [&mut haze, &mut mask] {
            let open = s.px.iter_mut().zip(&self.open);
            open.for_each(|(p, open)| p[0] *= open);
        }
        for (color, s) in [(HAZE, haze), (LIT, mask)] {
            out.push(Op::Stamp {
                area: self.area,
                soft: Soft::One(color, s),
            });
        }
    }
}

/// How bright a lit pixel looks at a contrast. The firmware uses 23, 72 and 136, and the
/// brightest of them is bright; the lowest contrast is dim but not dark.
fn brightness(contrast: u8) -> f32 {
    const BEND: f32 = 0.12;
    let v = (f32::from(contrast) + 6.0) / 261.0;
    v / (v + BEND) * (1.0 + BEND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leds_have_the_colour_and_the_brightness_for_the_eye() {
        assert_eq!(row_glow([0, 0]), None);
        assert_eq!(track_glow([0, 0, 0]), None);
        let at = |l| row_glow(l).unwrap();
        let (red, green, amber) = (at([58, 0]), at([0, 58]), at([30, 30]));
        assert!(red.color[0] > 0.99 && red.color[1] < 0.25 && red.color[2] < 0.15);
        assert!(green.color[1] > 0.99 && green.color[0] < 0.35);
        assert!(amber.color[0] > 0.99 && (0.55..0.66).contains(&amber.color[1]));
        assert!((red.level - 1.0).abs() < 1e-6 && amber.level == 1.0);
        // the meter's highest row has more red in it than the one below
        let orange = at([47, 17]);
        assert!(orange.color[1] < amber.color[1] && orange.color[1] > red.color[1]);
        // the lowest level, 4 of 58, is a quarter as bright, not a fourteenth
        assert!((at([0, 4]).level - 0.2626).abs() < 1e-3);
        let blue = track_glow([0, 0, 32]).unwrap();
        assert!(blue.color[2] > 0.99 && (blue.level - 0.354).abs() < 1e-3);
        // all three together are near white
        assert!(track_glow([58, 58, 255])
            .unwrap()
            .color
            .iter()
            .all(|&v| v > 0.6));
    }

    #[test]
    fn the_contrast_goes_from_dim_to_full_without_a_step_back() {
        let v: Vec<f32> = (0..=255).map(brightness).collect();
        assert!(v.windows(2).all(|w| w[1] > w[0]));
        assert!((v[255] - 1.0).abs() < 1e-6 && (0.1..0.3).contains(&v[0]));
        assert!(v[136] > 0.88 && v[72] < 0.85 && v[23] < 0.6);
    }

    #[test]
    fn every_pixel_of_the_display_covers_its_own_place() {
        let place = Bounds {
            x0: 10.0,
            y0: 20.0,
            x1: 10.0 + 48.0 * 6.0,
            y1: 20.0 + 64.0 * 6.0,
        };
        let m = Affine::scale(0.61, 0.61);
        let grid = Grid::new(place, &Rings::default(), &m);
        assert_eq!(grid.ends.len(), COLUMNS * ROWS);
        let one = 0.61f32 * 6.0 * (1.0 - GAP);
        let want = one * one - (4.0 - std::f32::consts::PI) * (0.61f32 * 6.0 * ROUND).powi(2);
        let mut from = 0;
        for &end in &grid.ends {
            let sum: f32 = grid.parts[from..end as usize].iter().map(|p| p.1).sum();
            assert!((sum - want).abs() < 0.05, "{sum} not {want}");
            from = end as usize;
        }
    }
}
