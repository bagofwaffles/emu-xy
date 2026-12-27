//! Finished pictures.

use std::sync::Mutex;

use crate::document::Document;
use crate::geom::{Affine, Area};
use crate::raster::{draw, share, Cover, Op};
use crate::scene::Scene;
use crate::surface::{to_bytes, Surface};

/// A picture: red, green, blue, each already times its alpha, and alpha, 255 the most.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

impl Picture {
    pub fn area(&self) -> Area {
        Area::new(0, 0, self.width as i32, self.height as i32)
    }

    pub fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.pixels[(y * self.width + x) as usize]
    }

    /// The pixels of `area`, row by row.
    pub fn copy(&self, area: Area) -> Vec<[u8; 4]> {
        let mut out = Vec::with_capacity(area.width() * area.height());
        for y in area.y0..area.y1 {
            let at = y as usize * self.width as usize;
            out.extend_from_slice(&self.pixels[at + area.x0 as usize..at + area.x1 as usize]);
        }
        out
    }

    /// Put `pixels` at `area`.
    pub fn put(&mut self, area: Area, pixels: &[[u8; 4]]) {
        for (y, row) in (area.y0..area.y1).zip(pixels.chunks_exact(area.width())) {
            let at = y as usize * self.width as usize;
            self.pixels[at + area.x0 as usize..at + area.x1 as usize].copy_from_slice(row);
        }
    }

    /// The picture on a ground of one colour (0xRRGGBB), nothing transparent.
    pub fn on(&self, rgb: u32) -> Picture {
        let ground = [rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255];
        let mut p = self.clone();
        for p in &mut p.pixels {
            let left = 255 - u32::from(p[3]);
            for i in 0..3 {
                p[i] = (u32::from(p[i]) + (ground[i] * left + 127) / 255).min(255) as u8;
            }
            p[3] = 255;
        }
        p
    }
}

/// The size of a drawing `width` pixels wide, and the map from its units to those pixels.
pub fn size(doc: &Document, width: u32) -> (u32, u32, Affine) {
    let v = &doc.view;
    let k = f64::from(width) / f64::from(v.width());
    let height = (f64::from(v.height()) * k).round().max(1.0) as u32;
    let m = Affine::scale(k, k).then(Affine::translate(-f64::from(v.x0), -f64::from(v.y0)));
    (width, height, m)
}

/// How many rows a thread takes at a time.
const STRIP: usize = 48;

/// Draw `ops` on nothing.
pub fn paint(ops: &[Op], width: u32, height: u32) -> Picture {
    share(ops.len(), |i| ops[i].prepare());
    let mut p = Picture {
        width,
        height,
        pixels: vec![[0; 4]; width as usize * height as usize],
    };
    if width == 0 {
        return p;
    }
    let strips: Vec<Mutex<&mut [[u8; 4]]>> = p
        .pixels
        .chunks_mut(width as usize * STRIP)
        .map(Mutex::new)
        .collect();
    share(strips.len(), |i| {
        let y = (i * STRIP) as i32;
        let Ok(mut to) = strips[i].lock() else { return };
        let rows = (to.len() / width as usize) as i32;
        let mut s = Surface::<4>::new(Area::new(0, y, width as i32, y + rows));
        draw(ops, &mut s, &mut Cover::default());
        for (r, to) in to.chunks_exact_mut(width as usize).enumerate() {
            let y = y + r as i32;
            to_bytes(s.row(y, 0, width as i32), 0, y, to);
        }
    });
    p
}

/// The whole drawing as it is written, `width` pixels wide.
pub fn draw_document(doc: &Document, width: u32) -> Picture {
    let (w, h, m) = size(doc, width);
    let mut ops = Vec::new();
    let view = Area::new(0, 0, w as i32, h as i32);
    Scene::new(doc).add(&doc.root, &m, view, &mut ops);
    paint(&ops, w, h)
}
