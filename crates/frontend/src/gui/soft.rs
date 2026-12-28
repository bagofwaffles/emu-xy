//! A software painter for egui's output: the triangles egui tessellates, rasterised on the CPU
//! into `0x00RRGGBB` pixels, so the window can be rendered to a PNG with no window and no GPU
//! (the `ui_shot` example, the tests). It does what the glow renderer does with egui's meshes:
//! textures in sRGB with premultiplied alpha, vertex colours multiplied in, blended
//! premultiplied over the picture in gamma space, clipped to each mesh's rectangle. The
//! sampling is bilinear for a texture asking for linear magnification, nearest otherwise, at
//! texel centres; it is a check of layout and colour, not a pixel-exact copy of a GPU's output.

use std::collections::HashMap;

use eframe::egui::{
    self, epaint::Primitive, ClippedPrimitive, Color32, FullOutput, TextureFilter, TextureId,
};

/// A texture as egui gave it.
struct Tex {
    w: usize,
    h: usize,
    px: Vec<Color32>,
    linear: bool,
}

/// The textures egui has set, kept across frames as a renderer keeps them.
#[derive(Default)]
pub struct Painter {
    tex: HashMap<TextureId, Tex>,
}

impl Painter {
    pub fn new() -> Painter {
        Painter::default()
    }

    /// Apply `out`'s texture changes and paint its shapes into a picture `size` device pixels
    /// (the screen's points times `out.pixels_per_point`), cleared to `bg` first.
    pub fn paint(
        &mut self,
        ctx: &egui::Context,
        mut out: FullOutput,
        size: (u32, u32),
        bg: u32,
    ) -> Vec<u32> {
        let delta = std::mem::take(&mut out.textures_delta);
        for (id, ds) in &delta.set {
            for d in ds {
                let egui::ImageData::Color(img) = &d.image;
                let linear = d.options.magnification == TextureFilter::Linear;
                match d.pos {
                    None => {
                        self.tex.insert(
                            *id,
                            Tex {
                                w: img.size[0],
                                h: img.size[1],
                                px: img.pixels.clone(),
                                linear,
                            },
                        );
                    }
                    Some([x0, y0]) => {
                        if let Some(t) = self.tex.get_mut(id) {
                            for y in 0..img.size[1] {
                                for x in 0..img.size[0] {
                                    if x0 + x < t.w && y0 + y < t.h {
                                        t.px[(y0 + y) * t.w + x0 + x] =
                                            img.pixels[y * img.size[0] + x];
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let ppp = out.pixels_per_point;
        let prims = ctx.tessellate(std::mem::take(&mut out.shapes), ppp);
        let mut buf = vec![unpack(bg); (size.0 as usize) * (size.1 as usize)];
        for p in &prims {
            self.mesh(&mut buf, size, ppp, p);
        }
        let mut delta = delta;
        for id in &delta.free {
            self.tex.remove(id);
        }
        delta.clear();
        buf.into_iter().map(pack).collect()
    }

    fn mesh(&self, buf: &mut [[f32; 4]], size: (u32, u32), ppp: f32, p: &ClippedPrimitive) {
        let Primitive::Mesh(m) = &p.primitive else {
            return;
        };
        let Some(t) = self.tex.get(&m.texture_id) else {
            return;
        };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let clip = p.clip_rect;
        let cx0 = (clip.min.x * ppp).max(0.0).round() as i32;
        let cy0 = (clip.min.y * ppp).max(0.0).round() as i32;
        let cx1 = (clip.max.x * ppp).min(w).round() as i32;
        let cy1 = (clip.max.y * ppp).min(h).round() as i32;
        for tri in m.indices.as_chunks::<3>().0 {
            let v = [
                &m.vertices[tri[0] as usize],
                &m.vertices[tri[1] as usize],
                &m.vertices[tri[2] as usize],
            ];
            let pt = v.map(|v| (v.pos.x * ppp, v.pos.y * ppp));
            let area = edge(pt[0], pt[1], pt[2]);
            if area.abs() < 1e-9 {
                continue;
            }
            let minx = pt.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor() as i32;
            let maxx = pt.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil() as i32;
            let miny = pt.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor() as i32;
            let maxy = pt.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as i32;
            let col = v.map(|v| unpack_c(v.color));
            for y in miny.max(cy0)..maxy.min(cy1) {
                for x in minx.max(cx0)..maxx.min(cx1) {
                    let q = (x as f32 + 0.5, y as f32 + 0.5);
                    let b0 = edge(pt[1], pt[2], q) / area;
                    let b1 = edge(pt[2], pt[0], q) / area;
                    let b2 = 1.0 - b0 - b1;
                    // inside, with a tie on a shared edge going to one side only
                    if b0 < 0.0 || b1 < 0.0 || b2 < -1e-6 {
                        continue;
                    }
                    let u = b0 * v[0].uv.x + b1 * v[1].uv.x + b2 * v[2].uv.x;
                    let vv = b0 * v[0].uv.y + b1 * v[1].uv.y + b2 * v[2].uv.y;
                    let s = sample(t, u, vv);
                    let mut c = [0.0f32; 4];
                    for (i, ci) in c.iter_mut().enumerate() {
                        let vc = b0 * col[0][i] + b1 * col[1][i] + b2 * col[2][i];
                        *ci = vc * s[i];
                    }
                    let d = &mut buf[y as usize * size.0 as usize + x as usize];
                    for i in 0..3 {
                        d[i] = c[i] + d[i] * (1.0 - c[3]);
                    }
                    d[3] = c[3] + d[3] * (1.0 - c[3]);
                }
            }
        }
    }
}

fn edge(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

fn unpack_c(c: Color32) -> [f32; 4] {
    let [r, g, b, a] = c.to_array();
    [r, g, b, a].map(|x| f32::from(x) / 255.0)
}

fn unpack(c: u32) -> [f32; 4] {
    [
        ((c >> 16) & 0xff) as f32 / 255.0,
        ((c >> 8) & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
        1.0,
    ]
}

fn pack(c: [f32; 4]) -> u32 {
    let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u32;
    (q(c[0]) << 16) | (q(c[1]) << 8) | q(c[2])
}

/// The texel at (`u`, `v`): nearest, or bilinear between the four around it.
fn sample(t: &Tex, u: f32, v: f32) -> [f32; 4] {
    let at = |x: i64, y: i64| {
        let x = x.clamp(0, t.w as i64 - 1) as usize;
        let y = y.clamp(0, t.h as i64 - 1) as usize;
        unpack_c(t.px[y * t.w + x])
    };
    let fx = u * t.w as f32 - 0.5;
    let fy = v * t.h as f32 - 0.5;
    if !t.linear {
        return at(fx.round() as i64, fy.round() as i64);
    }
    let (x0, y0) = (fx.floor(), fy.floor());
    let (ax, ay) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let (a, b, c, d) = (
        at(x0, y0),
        at(x0 + 1, y0),
        at(x0, y0 + 1),
        at(x0 + 1, y0 + 1),
    );
    let mut out = [0.0; 4];
    for i in 0..4 {
        let top = a[i] + (b[i] - a[i]) * ax;
        let bot = c[i] + (d[i] - c[i]) * ax;
        out[i] = top + (bot - top) * ay;
    }
    out
}

/// One frame of `ui` (a whole window `size` points at `ppp` device pixels per point) painted
/// with `painter`: egui is run twice, as a window's first frames are, so that sizes measured in
/// the first pass are laid out in the second.
pub fn render(
    ctx: &egui::Context,
    painter: &mut Painter,
    size: (f32, f32),
    ppp: f32,
    events: Vec<egui::Event>,
    mut ui: impl FnMut(&mut egui::Ui),
) -> (u32, u32, Vec<u32>) {
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size.0, size.1),
        )),
        viewports: std::iter::once((
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(ppp),
                ..Default::default()
            },
        ))
        .collect(),
        // as a GPU's (egui's default is 2048, less than the face at 1:1 on a 2x screen)
        max_texture_side: Some(16384),
        ..Default::default()
    };
    let (w, h) = ((size.0 * ppp).round() as u32, (size.1 * ppp).round() as u32);
    // each event in a frame of its own, as a hand is that slow
    for e in events {
        let mut i = input();
        i.events.push(e);
        let out = ctx.run_ui(i, &mut ui);
        let _ = painter.paint(ctx, out, (w, h), 0);
    }
    let first = ctx.run_ui(input(), &mut ui);
    let _ = painter.paint(ctx, first, (w, h), 0);
    let out = ctx.run_ui(input(), &mut ui);
    let px = painter.paint(ctx, out, (w, h), crate::face::BACKDROP);
    (w, h, px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filled_rect_and_text_land_where_egui_puts_them() {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        let mut p = Painter::new();
        let mut text_rect = egui::Rect::NOTHING;
        let (w, h, px) = render(&ctx, &mut p, (200.0, 100.0), 2.0, Vec::new(), |ui| {
            ui.painter().rect_filled(
                egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(20.0, 10.0)),
                0.0,
                Color32::from_rgb(255, 0, 0),
            );
            text_rect = ui.painter().text(
                egui::pos2(50.0, 50.0),
                egui::Align2::LEFT_TOP,
                "HELLO",
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
        });
        assert_eq!((w, h), (400, 200));
        let at = |x: f32, y: f32| px[(y * 2.0) as usize * 400 + (x * 2.0) as usize];
        assert_eq!(at(20.0, 15.0), 0x00ff_0000);
        assert_eq!(at(5.0, 5.0), crate::face::BACKDROP);
        // some of the text's pixels are lit, inside its rect only
        let lit = |r: egui::Rect| {
            let mut n = 0;
            for y in (r.top() * 2.0) as usize..(r.bottom() * 2.0) as usize {
                for x in (r.left() * 2.0) as usize..(r.right() * 2.0) as usize {
                    if px[y * 400 + x] & 0xff > 0x80 {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(lit(text_rect) > 50, "{}", lit(text_rect));
        assert_eq!(
            lit(egui::Rect::from_min_size(
                egui::pos2(150.0, 0.0),
                egui::vec2(50.0, 40.0)
            )),
            0
        );
    }
}
