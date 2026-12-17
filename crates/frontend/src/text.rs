//! Anti-aliased text in Inter (Regular, v4.1, SIL Open Font License 1.1; the font file and its
//! licence are in `crates/frontend/fonts/`), rasterised by `fontdue`. Used for the face's key
//! labels, the panel and the help. Glyphs are cached per glyph and size; pen positions are
//! rounded to whole pixels, so a string draws the same wherever it is placed.
//!
//! Two looks:
//!
//! - [`draw`] and [`width`]: the font's default glyphs, blended in sRGB space ([`mix`]), as the
//!   face's labels have always been drawn.
//! - The panel's ([`draw_tabular`], [`draw_label`] and their widths): `fontdue` applies no
//!   OpenType feature, so the substitutions the panel wants are resolved once from Inter's own
//!   GSUB table with `ttf-parser` and the substituted glyphs rasterised by index: `tnum` (the
//!   font's tabular figures, every digit the same advance) for values, and [`PANEL`]'s choice of
//!   the font's disambiguation forms. The glyphs' coverage is blended in linear light
//!   ([`mix_linear`]), which keeps light text on the dark panel from thinning.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use fontdue::{Font, FontSettings, Metrics};
use ttf_parser::gsub::{SingleSubstitution, SubstitutionSubtable};
use ttf_parser::{GlyphId, Tag};

static INTER: &[u8] = include_bytes!("../fonts/Inter-Regular.ttf");

fn font() -> &'static Font {
    static FONT: OnceLock<Font> = OnceLock::new();
    // `load_substitutions` (fontdue's default) loads the GSUB's glyphs too, so the tabular
    // figures and alternates can be rasterised by index
    FONT.get_or_init(|| {
        Font::from_bytes(
            INTER,
            FontSettings {
                load_substitutions: true,
                ..FontSettings::default()
            },
        )
        .expect("Inter loads")
    })
}

pub(crate) type Glyph = Rc<(Metrics, Vec<u8>)>;

thread_local! {
    static GLYPHS: RefCell<HashMap<(u16, u32), Glyph>> = RefCell::new(HashMap::new());
}

/// The advance of `c` at `px`, unrounded (the drawing's text, `crate::svg`).
pub(crate) fn advance(c: char, px: f32) -> f32 {
    font().metrics(c, px).advance_width
}

/// Glyph `index` rasterised at `px` (cached).
fn glyph_indexed(index: u16, px: f32) -> Glyph {
    GLYPHS.with(|g| {
        g.borrow_mut()
            .entry((index, px.to_bits()))
            .or_insert_with(|| Rc::new(font().rasterize_indexed(index, px)))
            .clone()
    })
}

/// `c` rasterised at `px` (cached), the font's default glyph.
pub(crate) fn glyph(c: char, px: f32) -> Glyph {
    glyph_indexed(font().lookup_glyph_index(c), px)
}

/// The height of a capital letter at `px`, pixels (Inter's cap height is 0.727 em).
pub fn cap_height(px: f32) -> f32 {
    px * 0.727
}

// ---------------------------------------------------------------------------------------------
// OpenType features, resolved from the font's GSUB table.

/// Which of Inter's glyph features a look uses (each a GSUB feature of single substitutions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Features {
    /// `tnum`: tabular figures.
    pub tabular: bool,
    /// `zero`: the slashed zero (Inter has it for the tabular zero too).
    pub slashed_zero: bool,
    /// `ss04`: the disambiguation set without the slashed zero (a capital I with serifs, a
    /// lower-case l with a tail), so I, l and 1 differ.
    pub disambiguation: bool,
}

/// The font's default glyphs.
pub const PLAIN: Features = Features {
    tabular: false,
    slashed_zero: false,
    disambiguation: false,
};

/// The panel's values: the font's tabular figures and its disambiguated I and l (`ss04`); the
/// zero is the font's default (open, not slashed: in hex values full of zeros the slash made the
/// rows busier, and no value mixes a zero with a capital O).
pub const PANEL: Features = Features {
    tabular: true,
    slashed_zero: false,
    disambiguation: true,
};

/// The panel's labels and lines of text: the font's default glyphs, digits tabular so that a
/// count in a line keeps its width.
pub const LABEL: Features = Features {
    tabular: true,
    slashed_zero: false,
    disambiguation: false,
};

/// The glyph a single-substitution lookup puts in place of `g`, if it covers it.
fn substitute(s: &SingleSubstitution, g: GlyphId) -> Option<GlyphId> {
    let i = s.coverage().get(g)?;
    match s {
        SingleSubstitution::Format1 { delta, .. } => {
            Some(GlyphId((i32::from(g.0) + i32::from(*delta)) as u16))
        }
        SingleSubstitution::Format2 { substitutes, .. } => substitutes.get(i),
    }
}

/// The characters a feature set can change: digits and the letters the disambiguation set
/// covers.
const FEATURE_CHARS: &str = "0123456789Il";

/// For each of [`FEATURE_CHARS`], its glyph after the GSUB features `tags` in that order (each
/// feature's single-substitution lookups in lookup-list order, every script's, as a shaper
/// applies them to a character without context). Other characters keep the font's glyph.
fn resolve(tags: &[&[u8; 4]]) -> HashMap<char, u16> {
    let face = ttf_parser::Face::parse(INTER, 0).expect("Inter parses");
    let mut out = HashMap::new();
    let Some(gsub) = face.tables().gsub else {
        return out;
    };
    let lookups = |tag: &[u8; 4]| -> Vec<u16> {
        let tag = Tag::from_bytes(tag);
        let mut v: Vec<u16> = gsub
            .features
            .into_iter()
            .filter(|f| f.tag == tag)
            .flat_map(|f| f.lookup_indices)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let order: Vec<Vec<u16>> = tags.iter().map(|t| lookups(t)).collect();
    for c in FEATURE_CHARS.chars() {
        let Some(mut g) = face.glyph_index(c) else {
            continue;
        };
        for lks in &order {
            for &l in lks {
                let Some(lookup) = gsub.lookups.get(l) else {
                    continue;
                };
                for st in lookup.subtables.into_iter::<SubstitutionSubtable>() {
                    if let SubstitutionSubtable::Single(s) = st {
                        if let Some(to) = substitute(&s, g) {
                            g = to;
                            break;
                        }
                    }
                }
            }
        }
        out.insert(c, g.0);
    }
    out
}

/// The glyph index of `c` in look `f` (resolved once per look).
fn index_of(c: char, f: Features) -> u16 {
    thread_local! {
        static MAPS: RefCell<HashMap<Features, Rc<HashMap<char, u16>>>> =
            RefCell::new(HashMap::new());
    }
    if f == PLAIN || !FEATURE_CHARS.contains(c) {
        return font().lookup_glyph_index(c);
    }
    let map = MAPS.with(|m| {
        m.borrow_mut()
            .entry(f)
            .or_insert_with(|| {
                let mut tags: Vec<&[u8; 4]> = Vec::new();
                if f.tabular {
                    tags.push(b"tnum");
                }
                if f.slashed_zero {
                    tags.push(b"zero");
                }
                if f.disambiguation {
                    tags.push(b"ss04");
                }
                Rc::new(resolve(&tags))
            })
            .clone()
    });
    map.get(&c)
        .copied()
        .unwrap_or_else(|| font().lookup_glyph_index(c))
}

/// The advance of `c` at `px` in look `f`, rounded (as drawn).
fn advance_in(c: char, px: f32, f: Features) -> f32 {
    font()
        .metrics_indexed(index_of(c, f), px)
        .advance_width
        .round()
}

/// The width of `t` at `px` (each advance rounded, as [`draw`] places them).
pub fn width(t: &str, px: f32) -> f32 {
    t.chars().map(|c| advance_in(c, px, PLAIN)).sum()
}

/// One digit's advance in [`draw_tabular`]: the font's tabular figure's, rounded.
pub fn digit_width(px: f32) -> f32 {
    advance_in('0', px, PANEL)
}

/// The width of `t` at `px` as [`draw_tabular`] places it.
pub fn width_tabular(t: &str, px: f32) -> f32 {
    t.chars().map(|c| advance_in(c, px, PANEL)).sum()
}

/// The width of `t` at `px` as [`draw_label`] places it.
pub fn width_label(t: &str, px: f32) -> f32 {
    width_in(t, px, LABEL)
}

/// The width of `t` at `px` in look `f`.
pub fn width_in(t: &str, px: f32, f: Features) -> f32 {
    t.chars().map(|c| advance_in(c, px, f)).sum()
}

/// How glyph coverage is blended over what is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    /// In sRGB space ([`mix`]).
    Srgb,
    /// In linear light ([`mix_linear`]).
    Linear,
}

/// Draw `t` at `px` with its baseline at `baseline`, starting at `x`, into a 0RGB buffer `w`
/// pixels wide, blending by coverage in sRGB space and clipping to the buffer. Returns the
/// pen's end. The face's labels.
pub fn draw(buf: &mut [u32], w: u32, x: f32, baseline: f32, px: f32, t: &str, color: u32) -> f32 {
    draw_with(buf, w, (x, baseline), px, t, color, (PLAIN, Blend::Srgb))
}

/// The panel's values: [`draw`] with the font's tabular figures and the panel's glyph choices
/// ([`PANEL`]), blended in linear light.
pub fn draw_tabular(
    buf: &mut [u32],
    w: u32,
    x: f32,
    baseline: f32,
    px: f32,
    t: &str,
    color: u32,
) -> f32 {
    draw_with(buf, w, (x, baseline), px, t, color, (PANEL, Blend::Linear))
}

/// The panel's labels and lines: [`draw`] with tabular digits ([`LABEL`]), blended in linear
/// light.
pub fn draw_label(
    buf: &mut [u32],
    w: u32,
    x: f32,
    baseline: f32,
    px: f32,
    t: &str,
    color: u32,
) -> f32 {
    draw_with(buf, w, (x, baseline), px, t, color, (LABEL, Blend::Linear))
}

/// [`draw`] in any look and blending (for comparing them).
pub fn draw_in(
    buf: &mut [u32],
    w: u32,
    (x, baseline): (f32, f32),
    px: f32,
    t: &str,
    color: u32,
    look: (Features, Blend),
) -> f32 {
    draw_with(buf, w, (x, baseline), px, t, color, look)
}

fn draw_with(
    buf: &mut [u32],
    w: u32,
    (x, baseline): (f32, f32),
    px: f32,
    t: &str,
    color: u32,
    (f, blend): (Features, Blend),
) -> f32 {
    let h = buf.len() as i64 / i64::from(w.max(1));
    let mut pen = x.round();
    let base = baseline.round() as i64;
    for c in t.chars() {
        let g = glyph_indexed(index_of(c, f), px);
        let (m, cov) = (&g.0, &g.1);
        let gx = pen as i64 + i64::from(m.xmin);
        let gy = base - m.height as i64 - i64::from(m.ymin);
        for row in 0..m.height {
            let y = gy + row as i64;
            if y < 0 || y >= h {
                continue;
            }
            for col in 0..m.width {
                let a = cov[row * m.width + col];
                let xx = gx + col as i64;
                if a == 0 || xx < 0 || xx >= i64::from(w) {
                    continue;
                }
                let p = &mut buf[(y * i64::from(w) + xx) as usize];
                *p = match blend {
                    Blend::Srgb => mix(*p, color, u32::from(a)),
                    Blend::Linear => mix_linear(*p, color, u32::from(a)),
                };
            }
        }
        pen += m.advance_width.round();
    }
    pen
}

// ---------------------------------------------------------------------------------------------
// Blending.

/// `under` and `over` mixed by `a`/255 of `over`, per channel, in sRGB space.
pub fn mix(under: u32, over: u32, a: u32) -> u32 {
    let a = a.min(255);
    let ch = |s: u32| {
        let (u, o) = ((under >> s) & 0xff, (over >> s) & 0xff);
        ((o * a + u * (255 - a) + 127) / 255) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// Linear light is kept in 12 bits.
const LIN_MAX: u32 = 4095;

/// `x`^(1/n) for `x` in [0, 1] by Newton's method, with only IEEE arithmetic (so the tables
/// are the same on every platform, as the face's drawing is).
fn root(x: f64, n: i32) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = 1.0f64;
    for _ in 0..60 {
        let p = y.powi(n - 1);
        y -= (p * y - x) / (f64::from(n) * p);
    }
    y
}

/// The sRGB transfer, decoded (IEC 61966-2-1): `v` in [0, 1] to linear light.
fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        // ((v + 0.055) / 1.055) ^ 2.4, as x^2 times (x^(1/5))^2
        let x = (v + 0.055) / 1.055;
        let r = root(x, 5);
        x * x * r * r
    }
}

/// sRGB 8-bit to linear light (12 bits), and linear light (12 bits) back to the nearest sRGB
/// 8-bit value.
fn tables() -> &'static ([u16; 256], [u8; LIN_MAX as usize + 1]) {
    static T: OnceLock<([u16; 256], [u8; LIN_MAX as usize + 1])> = OnceLock::new();
    T.get_or_init(|| {
        let mut to = [0u16; 256];
        let mut lin = [0f64; 256];
        for (i, t) in to.iter_mut().enumerate() {
            lin[i] = srgb_to_linear(i as f64 / 255.0);
            *t = (lin[i] * f64::from(LIN_MAX)).round() as u16;
        }
        let mut from = [0u8; LIN_MAX as usize + 1];
        let mut s = 0usize;
        for (l, f) in from.iter_mut().enumerate() {
            let v = l as f64 / f64::from(LIN_MAX);
            // the sRGB value whose linear light is nearest (the table rises)
            while s < 255 && (lin[s + 1] - v).abs() <= (lin[s] - v).abs() {
                s += 1;
            }
            *f = s as u8;
        }
        (to, from)
    })
}

/// `under` and `over` mixed by `a`/255 of `over`, per channel, in linear light: each channel
/// decoded from sRGB, mixed, and encoded again (12-bit linear tables).
pub fn mix_linear(under: u32, over: u32, a: u32) -> u32 {
    let a = a.min(255);
    let (to, from) = tables();
    let ch = |s: u32| {
        let u = u32::from(to[((under >> s) & 0xff) as usize]);
        let o = u32::from(to[((over >> s) & 0xff) as usize]);
        u32::from(from[((o * a + u * (255 - a) + 127) / 255) as usize]) << s
    };
    ch(16) | ch(8) | ch(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_and_drawing() {
        assert_eq!(width("", 12.0), 0.0);
        let w1 = width("1", 12.0);
        assert!(w1 > 3.0 && w1 < 12.0, "{w1}");
        assert_eq!(width("11", 12.0), 2.0 * w1);
        assert!(width("shift", 24.0) > 1.8 * width("shift", 12.0));
        // A white "H" on black: its stems lit, inside the cap height above the baseline.
        let (w, h) = (20u32, 20u32);
        let mut buf = vec![0u32; (w * h) as usize];
        let end = draw(&mut buf, w, 2.0, 15.0, 12.0, "H", 0x00ff_ffff);
        assert_eq!(end, 2.0 + width("H", 12.0));
        let lit: Vec<(u32, u32)> = (0..w * h)
            .filter(|&i| buf[i as usize] & 0xff > 0xc0)
            .map(|i| (i % w, i / w))
            .collect();
        assert!(!lit.is_empty());
        assert!(
            lit.iter().all(|&(x, y)| x >= 2 && (6..15).contains(&y)),
            "{lit:?}"
        );
        let end = draw_tabular(&mut buf, w, 0.0, 15.0, 12.0, "T11", 0x00ff_ffff);
        assert_eq!(end, width_tabular("T11", 12.0));
        let end = draw_label(&mut buf, w, 0.0, 15.0, 12.0, "T11", 0x00ff_ffff);
        assert_eq!(end, width_label("T11", 12.0));
        // Clipped at the edges without a panic.
        draw(&mut buf, w, -5.0, 3.0, 30.0, "WWW", 0x00ff_0000);
        assert_eq!(mix(0, 0x00ff_ffff, 255), 0x00ff_ffff);
        assert_eq!(mix(0x0000_00ff, 0x00ff_0000, 0), 0x0000_00ff);
        assert_eq!(mix(0, 0x00ff_ffff, 128), 0x0080_8080);
    }

    /// The tabular figures are the font's own: `tnum` substitutes another glyph for every digit,
    /// all with the advance the font gives them (1328 units of 2048, Inter's `.tf` figures), at
    /// every size; the proportional digits differ from one another.
    #[test]
    fn tabular_figures_are_the_fonts() {
        let face = ttf_parser::Face::parse(INTER, 0).unwrap();
        let upem = f32::from(face.units_per_em());
        for px in [11.0f32, 13.0, 22.0, 33.0] {
            let want = (1328.0 / upem * px).round();
            let mut plain = Vec::new();
            for c in '0'..='9' {
                let i = index_of(c, PANEL);
                assert_ne!(i, font().lookup_glyph_index(c), "{c}: no tnum glyph");
                let adv = face.glyph_hor_advance(GlyphId(i)).unwrap();
                assert_eq!(adv, 1328, "{c}");
                assert_eq!(advance_in(c, px, PANEL), want, "{c} at {px}");
                assert_eq!(advance_in(c, px, LABEL), want, "{c} at {px}");
                plain.push(advance_in(c, px, PLAIN));
            }
            assert_eq!(digit_width(px), want);
            assert_eq!(width_tabular("6 152", px), width_tabular("8 888", px));
            assert_eq!(width_tabular("0x1fe0", px), width_tabular("0x8fe4", px));
            if px >= 13.0 {
                assert!(plain.iter().any(|&a| a != plain[0]), "{plain:?}");
            }
        }
        // The disambiguation set changes I and l in the values, not in the labels or the face's
        // text; the zero stays the font's (tabular) zero.
        assert_ne!(index_of('l', PANEL), index_of('l', PLAIN));
        assert_ne!(index_of('I', PANEL), index_of('I', PLAIN));
        assert_eq!(index_of('l', LABEL), index_of('l', PLAIN));
        assert_eq!(index_of('0', PANEL), index_of('0', LABEL));
        let slashed = Features {
            slashed_zero: true,
            ..PANEL
        };
        assert_ne!(index_of('0', slashed), index_of('0', PANEL));
        assert_eq!(index_of('x', PANEL), index_of('x', PLAIN));
    }

    #[test]
    fn linear_blending() {
        // the ends are exact, a channel stays a channel
        for (u, o) in [
            (0x0014_1517, 0x00e4_e4e2),
            (0, 0x00ff_ffff),
            (0x00ff_0000, 0x0000_00ff),
        ] {
            assert_eq!(mix_linear(u, o, 0), u);
            assert_eq!(mix_linear(u, o, 255), o);
        }
        // half coverage of white on black is half the light: sRGB 188, not 128
        assert_eq!(mix_linear(0, 0x00ff_ffff, 128), 0x00bc_bcbc);
        // every sRGB value survives the round trip, and the mix rises with coverage
        let (to, from) = tables();
        for v in 0..=255u8 {
            assert_eq!(from[to[v as usize] as usize], v, "{v}");
        }
        let mut last = 0;
        for a in 0..=255 {
            let m = mix_linear(0x0014_1517, 0x00e4_e4e2, a) & 0xff;
            assert!(m >= last, "{a}");
            last = m;
        }
    }
}
