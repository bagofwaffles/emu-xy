//! The window's left column in egui: the device face (our own drawing, `crate::face`), the
//! display in its glass, and the display enlarged under it, each a texture uploaded only when
//! what it shows changes, placed by `crate::ui::layout` (in device pixels, the column's size in
//! points times the density).
//!
//! - The face is rasterised on the CPU as before (`face::draw`, at the layout's scale) when its
//!   look changes: the LEDs, a key held, a knob turned, the legend, the key editor's selection,
//!   the size. It is drawn one texel per device pixel.
//! - The glass is the landscape picture shrunk to the glass on the CPU (`view::blit_resized`,
//!   each pixel the area-weighted average of the display pixels it covers, as before), uploaded
//!   when a frame arrives or the size changes.
//! - The enlarged display is the picture itself (480 × 222, or 222 × 480 raw), uploaded when a
//!   frame arrives and scaled by the GPU: nearest (pixel replication) at a whole number of
//!   device pixels per display pixel, linear otherwise (1.5x on a 1x screen, a fit below 1x;
//!   the panel's Display row says `filtered` then, as before).

use eframe::egui::{self, Color32, ColorImage, CornerRadius, Pos2, Rect, TextureHandle};

use crate::face::{self, Canvas, FaceState};
use crate::ui::Layout;
use crate::view::{blit_resized, UI_H, UI_W};

/// Everything the face's picture depends on besides the layout.
#[derive(Clone, Debug, PartialEq)]
struct FaceKey {
    model: images::Model,
    k: f32,
    wh: (u32, u32),
    leds: Vec<u16>,
    blink_on: bool,
    pressed: Vec<bool>,
    volume: u16,
    legend: Option<Vec<String>>,
    selected: Option<usize>,
}

impl FaceKey {
    fn of(l: &Layout, f: &FaceState) -> FaceKey {
        FaceKey {
            model: f.model,
            k: l.k,
            wh: l.face_wh,
            leds: f.leds.to_vec(),
            blink_on: f.blink_on,
            pressed: f.pressed.to_vec(),
            volume: f.volume,
            legend: f.legend.map(<[String]>::to_vec),
            selected: f.selected,
        }
    }
}

/// `0x00RRGGBB` pixels as an egui image.
pub fn image(w: u32, h: u32, px: &[u32]) -> ColorImage {
    ColorImage::new(
        [w as usize, h as usize],
        px.iter()
            .map(|&p| Color32::from_rgb((p >> 16) as u8, (p >> 8) as u8, p as u8))
            .collect(),
    )
}

/// The face's picture without what is round the device ([`face::BACKDROP`]), so that the shadow
/// it throws shows there.
pub fn cut_out(w: u32, h: u32, px: &[u32]) -> ColorImage {
    let mut img = image(w, h, px);
    for (c, p) in img.pixels.iter_mut().zip(px) {
        if *p == face::BACKDROP {
            *c = Color32::TRANSPARENT;
        }
    }
    img
}

/// The shadow of a device whose body is `body`, its corners `radius` points round.
pub fn shadow(p: &egui::Painter, body: Rect, radius: f32) {
    let s = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(72),
    };
    p.add(s.as_shape(body, CornerRadius::same(radius as u8)));
}

/// The column's textures and what they were made from.
#[derive(Default)]
pub struct FaceView {
    face: Option<(FaceKey, TextureHandle)>,
    glass: Option<((u64, u32, u32), TextureHandle)>,
    display: Option<((u64, u32, u32, bool), TextureHandle)>,
    /// The face's last picture (for the window shot without a GPU: `soft`).
    pub face_px: Vec<u32>,
    /// Uploads made (the tests count them).
    pub uploads: u64,
}

/// What the column shows this frame.
pub struct Column<'a> {
    pub face: &'a FaceState<'a>,
    /// The landscape picture (`UI_W` × `UI_H`) for the glass.
    pub screen: &'a [u32],
    /// The enlarged display's picture: (width, height, pixels).
    pub enlarged: (u32, u32, &'a [u32]),
    /// The frame's sequence number: a new one is a new picture.
    pub seq: u64,
}

impl FaceView {
    pub fn new() -> FaceView {
        FaceView::default()
    }

    /// Upload what changed for layout `l`.
    pub fn update(&mut self, ctx: &egui::Context, l: &Layout, c: &Column) {
        let key = FaceKey::of(l, c.face);
        if self.face.as_ref().map(|f| &f.0) != Some(&key) {
            let (w, h) = l.face_wh;
            let mut px = vec![face::BACKDROP; (w as usize) * (h as usize)];
            if w > 0 && h > 0 {
                face::draw(&mut Canvas { buf: &mut px, w, h }, 0, 0, l.k, c.face);
            }
            let img = if px.is_empty() {
                image(1, 1, &[0])
            } else {
                cut_out(w, h, &px)
            };
            self.upload_face(ctx, key, img);
            self.face_px = px;
        }
        let (_, _, sw, sh) = l.screen;
        let gk = (c.seq, sw, sh);
        if self.glass.as_ref().map(|g| g.0) != Some(gk) && sw > 0 && sh > 0 {
            let mut px = vec![0u32; (sw * sh) as usize];
            blit_resized(&mut px, sw, c.screen, UI_W, UI_H, (0, 0), sw, sh);
            let img = image(sw, sh, &px);
            let opts = egui::TextureOptions::NEAREST;
            match &mut self.glass {
                Some((k, t)) => {
                    t.set(img, opts);
                    *k = gk;
                }
                None => self.glass = Some((gk, ctx.load_texture("glass", img, opts))),
            }
            self.uploads += 1;
        }
        let (ew, eh, epx) = c.enlarged;
        let smooth = !replicated(l, (ew, eh));
        let dk = (c.seq, ew, eh, smooth);
        // only when the layout has a place for it
        let shown = l.display.2 > 0 && l.display.3 > 0;
        if shown && self.display.as_ref().map(|d| d.0) != Some(dk) {
            let img = image(ew, eh, epx);
            let opts = if smooth {
                egui::TextureOptions::LINEAR
            } else {
                egui::TextureOptions::NEAREST
            };
            match &mut self.display {
                Some((k, t)) => {
                    t.set(img, opts);
                    *k = dk;
                }
                None => self.display = Some((dk, ctx.load_texture("display", img, opts))),
            }
            self.uploads += 1;
        }
    }

    fn upload_face(&mut self, ctx: &egui::Context, key: FaceKey, img: ColorImage) {
        let opts = egui::TextureOptions::NEAREST;
        match &mut self.face {
            Some((k, t)) => {
                t.set(img, opts);
                *k = key;
            }
            None => self.face = Some((key, ctx.load_texture("face", img, opts))),
        }
        self.uploads += 1;
    }

    /// Paint the column with its top left at `origin` (points), `l` in device pixels at
    /// `d` device pixels per point.
    pub fn paint(&self, p: &egui::Painter, origin: Pos2, l: &Layout, d: f32) {
        let at = |x: u32, y: u32, w: u32, h: u32| {
            Rect::from_min_size(
                origin + egui::vec2(x as f32 / d, y as f32 / d),
                egui::vec2(w as f32 / d, h as f32 / d),
            )
        };
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        if let Some((_, t)) = &self.face {
            let r = at(l.face_at.0, l.face_at.1, l.face_wh.0, l.face_wh.1);
            let k = r.width() / face::VIEW_W;
            let ((x0, y0, x1, y1), radius) = face::BODY;
            let body = Rect::from_min_max(
                r.min + egui::vec2(x0, y0) * k,
                r.min + egui::vec2(x1, y1) * k,
            );
            shadow(p, body, radius * k);
            p.image(t.id(), r, uv, Color32::WHITE);
        }
        if let Some((_, t)) = &self.glass {
            let (x, y, w, h) = l.screen;
            p.image(t.id(), at(x, y, w, h), uv, Color32::WHITE);
        }
        let (dx, dy, dw, dh) = l.display;
        if dw > 0 && dh > 0 {
            // the dark glass, 2 points a side
            let b = (2.0 * l.ui).round() as u32;
            p.rect_filled(
                at(
                    dx.saturating_sub(b),
                    dy.saturating_sub(b),
                    dw + 2 * b,
                    dh + 2 * b,
                ),
                CornerRadius::ZERO,
                Color32::from_rgb(5, 5, 6),
            );
            if let Some((_, t)) = &self.display {
                p.image(t.id(), at(dx, dy, dw, dh), uv, Color32::WHITE);
            }
        }
    }
}

/// Whether the enlarged display of source size `src` is a whole number of device pixels per
/// display pixel in `l` (drawn by replication; otherwise filtered).
pub fn replicated(l: &Layout, src: (u32, u32)) -> bool {
    let (_, _, w, h) = l.display;
    let n = w / src.0.max(1);
    n >= 1 && w == src.0 * n && h == src.1 * n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::LEDS;
    use crate::ui::{layout, Geometry};
    use crate::view::Orientation;

    #[test]
    fn the_column_uploads_only_what_changed() {
        let ctx = egui::Context::default();
        let g = Geometry {
            panel: false,
            ..Geometry::new(Orientation::Landscape)
        };
        let l = layout(&g, (1000, 720));
        let l2 = layout(
            &Geometry {
                zoom: crate::ui::DisplayZoom::X2,
                ..g
            },
            (1000, 1000),
        );
        let screen = vec![0x0011_2233u32; (UI_W * UI_H) as usize];
        let mut leds = [0u16; LEDS];
        let pressed = [false; LEDS];
        let mut v = FaceView::new();
        let frame = |v: &mut FaceView, l: &Layout, leds: &[u16; LEDS], seq: u64| {
            let fs = FaceState {
                model: images::Model::OpXy,
                leds,
                blink_on: true,
                pressed: &pressed,
                volume: 0,
                legend: None,
                selected: None,
            };
            v.update(
                &ctx,
                l,
                &Column {
                    face: &fs,
                    screen: &screen,
                    enlarged: (UI_W, UI_H, &screen),
                    seq,
                },
            );
        };
        frame(&mut v, &l, &leds, 1);
        assert_eq!(v.uploads, 2, "the face, the glass; no display under it");
        frame(&mut v, &l, &leds, 1);
        assert_eq!(v.uploads, 2, "nothing changed");
        frame(&mut v, &l, &leds, 2);
        assert_eq!(v.uploads, 3, "a new frame: the glass");
        leds[0x0e] = 0x00ff;
        frame(&mut v, &l, &leds, 2);
        assert_eq!(v.uploads, 4, "an LED: the face");
        // the display under the face: uploaded as it comes there, and with each frame
        v.uploads = 0;
        frame(&mut v, &l2, &leds, 2);
        assert!(v.display.as_ref().is_some_and(|d| d.0 .0 == 2));
        v.uploads = 0;
        frame(&mut v, &l2, &leds, 3);
        assert_eq!(v.uploads, 2, "a new frame: the glass and the display");
        // the face's picture has the drawing in it (not only the backdrop)
        assert!(v.face_px.iter().any(|&p| p != crate::face::BACKDROP));
        // 1.5x on a 1x screen is filtered; 2x replicated
        assert!(!replicated(&l, (UI_W, UI_H)));
        assert!(replicated(&l2, (UI_W, UI_H)));
    }
}
