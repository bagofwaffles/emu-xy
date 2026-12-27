//! The display: from the panel's GRAM to window pixels.
//!
//! Geometry. The ST7796 GRAM is 320 × 480 (`devices::display`); the board sends controller
//! columns 49–272 and rows 0–479, of which columns 49–270 are visible (222 × 480). The UI is
//! landscape: `// observed:` the bootloader's `ui_draw_glyph_byte` maps UI
//! (x 0..479, y) to framebuffer `fb[(479 − x) * 256 + y]`, and UI y is panel column 49 + y. So
//! UI (x, y) is controller address (column 49 + y, row 479 − x), and the GRAM cell follows from
//! the controller's `MADCTL` exactly as `devices::display::Panel` applies it (MY bit 7 mirrors
//! rows, MX bit 6 columns, MV bit 5 exchanges). With the firmware's `MADCTL 0x98` (MY set)
//! that is GRAM (column 49 + y, row x). The bootloader's mapping is assumed to hold for the OS
//! too; it is unverified against a real OS frame until the `board::os_io` adapter lands.
//!
//! Colour. Pixels are taken as RGB565 and expanded to 8 bits per channel. The firmware sets
//! `MADCTL` BGR (bit 3) and `INVON`; what those do to the glass depends on the panel wiring,
//! so neither is applied by default: [`ViewOpts::swap_rb`] and [`ViewOpts::invert`] are
//! toggles (assumed; the firmware's white fill of the visible window at init is the check).
//! A panel that is off (`DISPOFF`) or asleep shows black (ST7796S datasheet).

use devices::display::{Frame, FIRST_COL, GRAM_H, GRAM_W, VISIBLE_W};

/// UI width (landscape), pixels.
pub const UI_W: u32 = 480;
/// UI height (landscape), pixels: the visible panel columns.
pub const UI_H: u32 = VISIBLE_W;

/// How the GRAM is turned into a picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    /// The UI's landscape view, 480 × 222 (default).
    #[default]
    Landscape,
    /// The raw visible GRAM window, 222 × 480, for diagnosis.
    Panel,
}

/// View options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewOpts {
    /// Landscape or raw panel.
    pub orientation: Orientation,
    /// Swap red and blue (the `MADCTL` BGR question).
    pub swap_rb: bool,
    /// Invert every channel (the `INVON` question).
    pub invert: bool,
}

/// UI (x, y) to the controller's (column, row) address. `// observed:` see the module doc.
pub fn ui_to_controller(x: u32, y: u32) -> (u32, u32) {
    (FIRST_COL + y, GRAM_H - 1 - x)
}

/// Controller (column, row) to a GRAM index under `madctl`, as `devices::display::Panel`
/// addresses it; `None` outside the address space.
pub fn controller_to_gram(madctl: u8, col: u32, row: u32) -> Option<usize> {
    let mv = madctl & 0x20 != 0;
    let (cmax, rmax) = if mv {
        (GRAM_H - 1, GRAM_W - 1)
    } else {
        (GRAM_W - 1, GRAM_H - 1)
    };
    if col > cmax || row > rmax {
        return None;
    }
    let c = if madctl & 0x40 != 0 { cmax - col } else { col };
    let r = if madctl & 0x80 != 0 { rmax - row } else { row };
    let (x, y) = if mv { (r, c) } else { (c, r) };
    Some((y * GRAM_W + x) as usize)
}

/// UI (x, y) to a GRAM index under `madctl`.
pub fn ui_to_gram(madctl: u8, x: u32, y: u32) -> Option<usize> {
    let (c, r) = ui_to_controller(x, y);
    controller_to_gram(madctl, c, r)
}

/// RGB565 to 0RGB (`0x00RRGGBB`), each channel widened by bit replication.
pub fn rgb565_to_0rgb(p: u16, opts: &ViewOpts) -> u32 {
    let r5 = u32::from(p >> 11) & 31;
    let g6 = u32::from(p >> 5) & 63;
    let b5 = u32::from(p) & 31;
    let (mut r, g, mut b) = (
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    );
    if opts.swap_rb {
        std::mem::swap(&mut r, &mut b);
    }
    let v = (r << 16) | (g << 8) | b;
    if opts.invert {
        !v & 0x00ff_ffff
    } else {
        v
    }
}

/// The size of the picture for an orientation.
pub fn screen_size(o: Orientation) -> (u32, u32) {
    match o {
        Orientation::Landscape => (UI_W, UI_H),
        Orientation::Panel => (VISIBLE_W, GRAM_H),
    }
}

/// Render a frame at scale 1 into 0RGB pixels; returns (width, height, pixels).
pub fn render(frame: &Frame, opts: &ViewOpts) -> (u32, u32, Vec<u32>) {
    let (w, h) = screen_size(opts.orientation);
    let mut out = vec![0u32; (w * h) as usize];
    if frame.width != GRAM_W && frame.display_on {
        // another unit's small display, in the middle of the picture
        let (fw, fh) = (frame.width, frame.height);
        let px: Vec<u32> = frame
            .pixels
            .iter()
            .map(|&p| rgb565_to_0rgb(p, opts))
            .collect();
        let k = best_scale((w, h), (fw, fh));
        let (x, y) = (w.saturating_sub(fw * k) / 2, h.saturating_sub(fh * k) / 2);
        blit_scaled(&mut out, w, &px, fw, k, x, y);
    }
    if !frame.display_on || frame.sleeping || frame.width != GRAM_W || frame.height != GRAM_H {
        return (w, h, out);
    }
    for y in 0..h {
        for x in 0..w {
            let idx = match opts.orientation {
                Orientation::Landscape => ui_to_gram(frame.madctl, x, y),
                Orientation::Panel => Some(((y * GRAM_W) + FIRST_COL + x) as usize),
            };
            if let Some(&p) = idx.and_then(|i| frame.pixels.get(i)) {
                out[(y * w + x) as usize] = rgb565_to_0rgb(p, opts);
            }
        }
    }
    (w, h, out)
}

/// The largest integer scale (at least 1) at which `src` fits in `avail`.
pub fn best_scale(avail: (u32, u32), src: (u32, u32)) -> u32 {
    let sx = avail.0 / src.0.max(1);
    let sy = avail.1 / src.1.max(1);
    sx.min(sy).max(1)
}

/// An integer zoom of the display: each pixel drawn `n` × `n`, or each `n` × `n` block averaged
/// into one pixel. Either way the picture's pixels stay on the window's pixel grid (no
/// resampling across pixel edges).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    /// `n` × `n` window pixels per display pixel (n ≥ 1).
    Up(u32),
    /// One window pixel per `n` × `n` display pixels (n ≥ 2), their average.
    Down(u32),
}

impl Zoom {
    /// A length of `n` display pixels at this zoom (a partial last block counts).
    pub fn len(self, n: u32) -> u32 {
        match self {
            Zoom::Up(k) => n * k.max(1),
            Zoom::Down(k) => n.div_ceil(k.max(1)),
        }
    }

    /// The largest zoom at which `src` fits in `avail` (at least `Down(n)` for some n).
    pub fn fit(avail: (u32, u32), src: (u32, u32)) -> Zoom {
        let up = best_scale(avail, src);
        if src.0 * up <= avail.0 && src.1 * up <= avail.1 {
            return Zoom::Up(up);
        }
        let k = (2..)
            .find(|&k| src.0.div_ceil(k) <= avail.0 && src.1.div_ceil(k) <= avail.1)
            .unwrap_or(2);
        Zoom::Down(k)
    }
}

/// Copy `src` (`sw` wide) into `dst` (`dw` wide) at (`x0`, `y0`) at `zoom`, clipped to `dst`.
pub fn blit_zoom(dst: &mut [u32], dw: u32, src: &[u32], sw: u32, zoom: Zoom, x0: u32, y0: u32) {
    let k = match zoom {
        Zoom::Up(k) => return blit_scaled(dst, dw, src, sw, k, x0, y0),
        Zoom::Down(k) => k.max(1),
    };
    let dh = dst.len() as u32 / dw.max(1);
    let sh = src.len() as u32 / sw.max(1);
    for by in 0..sh.div_ceil(k) {
        let y = y0 + by;
        if y >= dh {
            return;
        }
        for bx in 0..sw.div_ceil(k) {
            let x = x0 + bx;
            if x >= dw {
                break;
            }
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for sy in by * k..((by + 1) * k).min(sh) {
                for sx in bx * k..((bx + 1) * k).min(sw) {
                    let p = src[(sy * sw + sx) as usize];
                    r += (p >> 16) & 0xff;
                    g += (p >> 8) & 0xff;
                    b += p & 0xff;
                    n += 1;
                }
            }
            let avg = |c: u32| (c + n / 2) / n;
            dst[(y * dw + x) as usize] = (avg(r) << 16) | (avg(g) << 8) | avg(b);
        }
    }
}

/// Copy `src` (`sw` wide) into `dst` (`dw` wide) at (`x0`, `y0`), each pixel `scale` × `scale`,
/// clipped to `dst`.
pub fn blit_scaled(dst: &mut [u32], dw: u32, src: &[u32], sw: u32, scale: u32, x0: u32, y0: u32) {
    let s = scale.max(1);
    let dh = dst.len() as u32 / dw.max(1);
    let sh = src.len() as u32 / sw.max(1);
    if x0 >= dw || sw == 0 {
        return;
    }
    // each source row widened once, then copied to its `s` rows (clipped at the right)
    let n = ((sw * s).min(dw - x0)) as usize;
    let mut line = vec![0u32; (sw * s) as usize];
    for sy in 0..sh {
        if y0 + sy * s >= dh {
            return;
        }
        let row = &src[(sy * sw) as usize..((sy + 1) * sw) as usize];
        for (chunk, &p) in line.chunks_exact_mut(s as usize).zip(row) {
            chunk.fill(p);
        }
        for dy in 0..s {
            let y = y0 + sy * s + dy;
            if y >= dh {
                return;
            }
            let at = (y * dw + x0) as usize;
            dst[at..at + n].copy_from_slice(&line[..n]);
        }
    }
}

/// Where a `src`-sized picture goes in a box of `avail` pixels: the largest whole zoom when it
/// fits at 1:1 or more (crisp pixels), else shrunk to fit keeping its aspect; centred. Returns
/// the offset in the box and the size drawn.
pub fn fit_in(avail: (u32, u32), src: (u32, u32)) -> (u32, u32, u32, u32) {
    let (aw, ah) = avail;
    let (sw, sh) = (src.0.max(1), src.1.max(1));
    let (w, h) = if sw <= aw && sh <= ah {
        let n = best_scale(avail, src);
        (sw * n, sh * n)
    } else {
        let f = (aw as f64 / sw as f64).min(ah as f64 / sh as f64);
        (
            ((sw as f64 * f).floor() as u32).max(1),
            ((sh as f64 * f).floor() as u32).max(1),
        )
    };
    ((aw.saturating_sub(w)) / 2, (ah.saturating_sub(h)) / 2, w, h)
}

/// Draw `src` (`sw` × `sh`) into `dst` (`dw` wide) at (`x0`, `y0`) at `w` × `h`: whole pixels
/// repeated when `w` is a multiple of `sw` (and `h` of `sh`), else each window pixel the
/// area-weighted average of the display pixels it covers. Clipped to `dst`.
#[allow(clippy::too_many_arguments)]
pub fn blit_resized(
    dst: &mut [u32],
    dw: u32,
    src: &[u32],
    sw: u32,
    sh: u32,
    (x0, y0): (u32, u32),
    w: u32,
    h: u32,
) {
    if sw == 0 || sh == 0 || w == 0 || h == 0 || src.len() < (sw * sh) as usize {
        return;
    }
    if w.is_multiple_of(sw) && h.is_multiple_of(sh) && w / sw == h / sh {
        return blit_scaled(dst, dw, src, sw, w / sw, x0, y0);
    }
    let dh = dst.len() as u32 / dw.max(1);
    // the source span of each destination column and row, as (first, weights)
    let spans = |n: u32, s: u32| -> Vec<(usize, Vec<f32>)> {
        let f = s as f64 / n as f64;
        (0..n)
            .map(|i| {
                let (a, b) = (i as f64 * f, (i + 1) as f64 * f);
                let first = a.floor() as usize;
                let last = (b.ceil() as usize).min(s as usize);
                let ws = (first..last)
                    .map(|k| {
                        let lo = a.max(k as f64);
                        let hi = b.min(k as f64 + 1.0);
                        ((hi - lo).max(0.0) / f) as f32
                    })
                    .collect();
                (first, ws)
            })
            .collect()
    };
    let (cols, rows) = (spans(w, sw), spans(h, sh));
    // horizontal pass
    let mut tmp = vec![[0f32; 3]; (w * sh) as usize];
    for y in 0..sh as usize {
        let row = &src[y * sw as usize..(y + 1) * sw as usize];
        for (x, (first, ws)) in cols.iter().enumerate() {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let p = row[first + k];
                acc[0] += ((p >> 16) & 0xff) as f32 * wt;
                acc[1] += ((p >> 8) & 0xff) as f32 * wt;
                acc[2] += (p & 0xff) as f32 * wt;
            }
            tmp[y * w as usize + x] = acc;
        }
    }
    for (y, (first, ws)) in rows.iter().enumerate() {
        let yy = y0 + y as u32;
        if yy >= dh {
            break;
        }
        for x in 0..w as usize {
            let xx = x0 + x as u32;
            if xx >= dw {
                break;
            }
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let t = tmp[(first + k) * w as usize + x];
                acc[0] += t[0] * wt;
                acc[1] += t[1] * wt;
                acc[2] += t[2] * wt;
            }
            let c = |v: f32| (v.round().clamp(0.0, 255.0)) as u32;
            dst[(yy * dw + xx) as usize] = (c(acc[0]) << 16) | (c(acc[1]) << 8) | c(acc[2]);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_small_display_stands_in_the_middle() {
        let f = Frame {
            width: 48,
            height: 64,
            pixels: (0..48 * 64)
                .map(|i| if i == 0 { 0xffff } else { 0 })
                .collect(),
            madctl: 0,
            display_on: true,
            sleeping: false,
            inverted: false,
            te_pulses: 0,
        };
        let (w, h, px) = render(&f, &ViewOpts::default());
        assert_eq!((w, h), (UI_W, UI_H));
        // three times as large: 144 x 192
        let lit: Vec<usize> = (0..px.len()).filter(|&i| px[i] != 0).collect();
        let first = 15 * UI_W as usize + 168;
        assert_eq!(lit.len(), 9);
        assert_eq!(lit[0], first);
        let off = Frame {
            display_on: false,
            ..f
        };
        assert!(render(&off, &ViewOpts::default()).2.iter().all(|&p| p == 0));
    }

    use super::*;

    #[test]
    fn resized_fits_and_averages() {
        // 1:1 or whole zooms when they fit, shrunk to the box otherwise
        assert_eq!(fit_in((496, 300), (480, 222)), (8, 39, 480, 222));
        assert_eq!(fit_in((1000, 500), (480, 222)), (20, 28, 960, 444));
        assert_eq!(fit_in((190, 86), (480, 222)), (2, 0, 185, 86));
        // a flat colour stays flat when shrunk; a 2 x 1 average of black and white is grey
        let src = vec![0x0010_2030u32; 480 * 222];
        let mut dst = vec![0u32; 200 * 100];
        blit_resized(&mut dst, 200, &src, 480, 222, (1, 1), 185, 86);
        assert_eq!(dst[201], 0x0010_2030);
        assert_eq!(dst[86 * 200 + 185], 0x0010_2030);
        assert_eq!(dst[87 * 200 + 186], 0);
        let mut one = vec![0u32; 1];
        blit_resized(&mut one, 1, &[0, 0x00ff_ffff], 2, 1, (0, 0), 1, 1);
        assert_eq!(one[0], 0x0080_8080);
    }

    #[test]
    fn ui_corners_map_to_the_controller_window() {
        // The UI's four corners land on the visible controller window's corners.
        assert_eq!(ui_to_controller(0, 0), (49, 479));
        assert_eq!(ui_to_controller(479, 0), (49, 0));
        assert_eq!(ui_to_controller(0, 221), (270, 479));
        assert_eq!(ui_to_controller(479, 221), (270, 0));
    }

    #[test]
    fn madctl_0x98_mirrors_rows_only() {
        // MY set: GRAM row = 479 - controller row = UI x; column unchanged = 49 + UI y.
        assert_eq!(ui_to_gram(0x98, 0, 0), Some(49));
        assert_eq!(ui_to_gram(0x98, 479, 0), Some((479 * 320 + 49) as usize));
        assert_eq!(ui_to_gram(0x98, 0, 221), Some(270));
        assert_eq!(ui_to_gram(0x98, 479, 221), Some((479 * 320 + 270) as usize));
        // MADCTL 0: no mirror, GRAM row = 479 - x.
        assert_eq!(ui_to_gram(0, 0, 0), Some((479 * 320 + 49) as usize));
        // MX: columns mirrored about 319.
        assert_eq!(controller_to_gram(0x40, 49, 0), Some(270));
        // MV exchanges: controller (col 479, row 0) is GRAM x 0, y 479.
        assert_eq!(controller_to_gram(0x20, 479, 0), Some((479 * 320) as usize));
        assert_eq!(controller_to_gram(0x00, 320, 0), None);
    }

    #[test]
    fn rgb565_expansion_and_toggles() {
        let o = ViewOpts::default();
        assert_eq!(rgb565_to_0rgb(0xffff, &o), 0x00ff_ffff);
        assert_eq!(rgb565_to_0rgb(0xf800, &o), 0x00ff_0000);
        assert_eq!(rgb565_to_0rgb(0x07e0, &o), 0x0000_ff00);
        assert_eq!(rgb565_to_0rgb(0x001f, &o), 0x0000_00ff);
        assert_eq!(rgb565_to_0rgb(0x8410, &o), 0x0084_8284);
        let s = ViewOpts { swap_rb: true, ..o };
        assert_eq!(rgb565_to_0rgb(0xf800, &s), 0x0000_00ff);
        let i = ViewOpts { invert: true, ..o };
        assert_eq!(rgb565_to_0rgb(0xffff, &i), 0);
    }

    fn frame_with(madctl: u8, f: impl Fn(u32, u32) -> u16) -> Frame {
        let mut pixels = vec![0u16; (GRAM_W * GRAM_H) as usize];
        for y in 0..UI_H {
            for x in 0..UI_W {
                pixels[ui_to_gram(madctl, x, y).unwrap()] = f(x, y);
            }
        }
        Frame {
            width: GRAM_W,
            height: GRAM_H,
            pixels,
            madctl,
            display_on: true,
            sleeping: false,
            inverted: false,
            te_pulses: 0,
        }
    }

    #[test]
    fn render_round_trips_ui_coordinates() {
        // A pattern written in UI coordinates comes back where it was, whatever the MADCTL.
        for m in [0x98u8, 0x00, 0x40, 0xc0] {
            let fr = frame_with(m, |x, y| if x == 3 && y == 200 { 0xffff } else { 0 });
            let (w, h, px) = render(&fr, &ViewOpts::default());
            assert_eq!((w, h), (480, 222));
            let lit: Vec<usize> = (0..px.len()).filter(|&i| px[i] != 0).collect();
            assert_eq!(lit, vec![200 * 480 + 3], "madctl {m:#x}");
        }
    }

    #[test]
    fn display_off_is_black_and_panel_view_is_portrait() {
        let mut fr = frame_with(0x98, |_, _| 0xffff);
        let (w, h, px) = render(
            &fr,
            &ViewOpts {
                orientation: Orientation::Panel,
                ..ViewOpts::default()
            },
        );
        assert_eq!((w, h), (222, 480));
        assert!(px.iter().all(|&p| p == 0x00ff_ffff));
        fr.display_on = false;
        let (_, _, px) = render(&fr, &ViewOpts::default());
        assert!(px.iter().all(|&p| p == 0));
    }

    #[test]
    fn scaling() {
        assert_eq!(best_scale((1920, 1080), (480, 222)), 4);
        assert_eq!(best_scale((1000, 300), (480, 222)), 1);
        assert_eq!(best_scale((100, 100), (480, 222)), 1);
        let src = [1u32, 2, 3, 4]; // 2 x 2
        let mut dst = vec![0u32; 5 * 5];
        blit_scaled(&mut dst, 5, &src, 2, 2, 1, 1);
        assert_eq!(&dst[5..10], &[0, 1, 1, 2, 2]);
        assert_eq!(&dst[10..15], &[0, 1, 1, 2, 2]);
        assert_eq!(&dst[15..20], &[0, 3, 3, 4, 4]);
        assert_eq!(&dst[20..25], &[0, 3, 3, 4, 4]);
        assert_eq!(dst[0..5], [0; 5]);
        // Clipping at the right and bottom edges.
        let mut small = vec![0u32; 3 * 3];
        blit_scaled(&mut small, 3, &src, 2, 2, 0, 0);
        assert_eq!(small, vec![1, 1, 2, 1, 1, 2, 3, 3, 4]);
    }

    #[test]
    fn zoom_fits_and_averages() {
        // The display in the face's glass (see `face::glass`): 1/4, 1/2, 1/2, 1, 2.
        let d = (480, 222);
        assert_eq!(Zoom::fit((122, 58), d), Zoom::Down(4));
        assert_eq!(Zoom::fit((244, 116), d), Zoom::Down(2));
        assert_eq!(Zoom::fit((366, 174), d), Zoom::Down(2));
        assert_eq!(Zoom::fit((488, 232), d), Zoom::Up(1));
        assert_eq!(Zoom::fit((976, 464), d), Zoom::Up(2));
        assert_eq!(Zoom::Down(4).len(222), 56);
        assert_eq!(Zoom::Up(3).len(222), 666);
        // 3 x 2 at 1/2: one full block, one partial column.
        let src = [
            0x0000_0010u32,
            0x0000_0030,
            0x00ff_0000,
            0x0000_0010,
            0x0000_0030,
            0,
        ];
        let mut dst = vec![7u32; 3];
        blit_zoom(&mut dst, 3, &src, 3, Zoom::Down(2), 1, 0);
        assert_eq!(dst, vec![7, 0x0000_0020, 0x0080_0000]);
        // Up is `blit_scaled`.
        let mut up = vec![0u32; 4];
        blit_zoom(&mut up, 2, &[5], 1, Zoom::Up(2), 0, 0);
        assert_eq!(up, vec![5; 4]);
    }
}
