//! The window's egui side: its fonts and look ([`install_fonts`], [`style`]), the face and
//! the displays as textures ([`face_view`]), the panel drawn from the panel model
//! ([`panel`]: `crate::ui::Panel`'s sections and rows as egui widgets), and a software painter
//! of egui's output ([`soft`]) that renders the window to a PNG without a GPU (the `ui_shot`
//! example and the tests); [`window`], the chrome around them (menus, status bar, tabs).

pub mod dialog;
pub mod face_view;
pub mod menu;
#[cfg(target_os = "macos")]
pub mod native_menu;
pub mod panel;
pub mod script;
pub mod settings;
pub mod soft;
pub mod startup;
pub mod storage;
pub mod unit_panel;
pub mod unit_view;
pub mod update;
pub mod window;

use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle};
use std::sync::Arc;

/// Inter Regular (SIL Open Font License 1.1, `fonts/Inter-OFL.txt`), the window's text face.
pub const INTER: &[u8] = include_bytes!("../../fonts/Inter-Regular.ttf");

/// The family the panel's values are set in: Inter with its tabular figures and its
/// disambiguated capital I and lower-case l (`ss04`), so values do not move as they change.
pub const VALUES: &str = "values";

/// `font` (a TrueType/OpenType file) with the GSUB features whose tags are the first of a pair
/// in `renames` retagged as the second.
///
/// egui shapes text (harfrust) with the default features only, so a feature the panel needs
/// (`tnum`, `ss04`) is given the tag of a default one the font does not have (`rlig`, `rclt`,
/// which every shaper applies): the font's own substitutions, applied by default. Only the four
/// tag bytes of each matching feature record change; the font is otherwise the same file. A
/// font without a GSUB table, or one too short to hold what its header says, comes back as it
/// is.
pub fn retag_features(font: &[u8], renames: &[(&[u8; 4], &[u8; 4])]) -> Vec<u8> {
    let mut out = font.to_vec();
    let be16 = |b: &[u8], at: usize| -> Option<usize> {
        Some(usize::from(u16::from_be_bytes(
            b.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let be32 = |b: &[u8], at: usize| -> Option<usize> {
        Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    let gsub = (|| {
        let n = be16(font, 4)?;
        (0..n).find_map(|i| {
            let rec = 12 + 16 * i;
            (font.get(rec..rec + 4)? == b"GSUB").then(|| be32(font, rec + 8))?
        })
    })();
    let Some(gsub) = gsub else { return out };
    let Some(list) = be16(font, gsub + 6).map(|o| gsub + o) else {
        return out;
    };
    let Some(count) = be16(font, list) else {
        return out;
    };
    for i in 0..count {
        let at = list + 2 + 6 * i;
        let Some(tag) = out.get(at..at + 4) else {
            break;
        };
        if let Some((_, to)) = renames.iter().find(|(from, _)| tag == from.as_slice()) {
            out[at..at + 4].copy_from_slice(to.as_slice());
        }
    }
    out
}

/// Source Code Pro Regular (SIL Open Font License 1.1, `fonts/SourceCodePro-OFL.txt`), the
/// debugger's code and memory rows: shipped, so the window looks the same on every host (no
/// system font is read).
pub const MONO: &[u8] = include_bytes!("../../fonts/SourceCodePro-Regular.ttf");

/// The window's fonts, all bundled: Inter with tabular figures for text, Inter with tabular
/// figures and `ss04` for values ([`VALUES`]), and Source Code Pro for code (Inter after it for
/// what it lacks).
pub fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::empty();
    let text = retag_features(INTER, &[(b"tnum", b"rlig")]);
    let values = retag_features(INTER, &[(b"tnum", b"rlig"), (b"ss04", b"rclt")]);
    f.font_data
        .insert("inter".into(), Arc::new(FontData::from_owned(text)));
    f.font_data.insert(
        "inter-values".into(),
        Arc::new(FontData::from_owned(values)),
    );
    f.font_data
        .insert("mono".into(), Arc::new(FontData::from_static(MONO)));
    f.families
        .insert(FontFamily::Proportional, vec!["inter".into()]);
    f.families.insert(
        FontFamily::Monospace,
        vec!["mono".into(), "inter-values".into(), "inter".into()],
    );
    f.families.insert(
        FontFamily::Name(VALUES.into()),
        vec!["inter-values".into(), "inter".into()],
    );
    f
}

/// Install [`fonts`] in `ctx`.
pub fn install_fonts(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
}

/// The panel's values' font at `size` points.
pub fn values(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(VALUES.into()))
}

/// A `0x00RRGGBB` colour (the panel model's) as egui's.
pub fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// The corner radius of every widget, frame, window, menu and painted control, points.
pub const RADIUS: u8 = 2;

/// The window's look at UI scale `ui`: dark, dense; text 11.5 points, code 11 (times the scale).
pub fn style(ctx: &egui::Context, ui: u32) {
    let s = ui.max(1) as f32;
    // dark whatever the system's theme: the face is a dark device on a dark backdrop
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|st| {
        use FontFamily::{Monospace, Proportional};
        let mut v = egui::Visuals::dark();
        v.panel_fill = rgb(crate::ui::palette::PANEL_BG);
        v.window_fill = rgb(crate::ui::palette::PANEL_BG);
        v.extreme_bg_color = rgb(crate::ui::palette::GRAPH_BG);
        // square-ish: a small radius on every widget, frame, window and menu
        let r = egui::CornerRadius::same(RADIUS);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = r;
        }
        v.window_corner_radius = r;
        v.menu_corner_radius = r;
        st.visuals = v;
        st.text_styles = [
            (TextStyle::Heading, FontId::new(14.0 * s, Proportional)),
            (TextStyle::Body, FontId::new(11.5 * s, Proportional)),
            (TextStyle::Button, FontId::new(11.5 * s, Proportional)),
            (TextStyle::Small, FontId::new(10.0 * s, Proportional)),
            (TextStyle::Monospace, FontId::new(11.0 * s, Monospace)),
        ]
        .into();
        st.spacing.item_spacing = egui::vec2(6.0 * s, 1.0 * s);
        st.spacing.button_padding = egui::vec2(6.0 * s, 2.0 * s);
        st.spacing.interact_size.y = 18.0 * s;
        st.spacing.indent = 10.0 * s;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The width `t` lays out to in `font`.
    fn width(ctx: &egui::Context, t: &str, font: FontId) -> f32 {
        ctx.fonts_mut(|f| f.layout_no_wrap(t.into(), font, Color32::WHITE).size().x)
    }

    #[test]
    fn the_retagged_fonts_have_tabular_figures() {
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        ctx.run_ui(Default::default(), |_| {})
            .textures_delta
            .clear();
        // every digit as wide as every other in the text and the values fonts
        for font in [FontId::proportional(12.0), values(12.0)] {
            let w0 = width(&ctx, "0000000000", font.clone());
            for d in "123456789".chars() {
                let w = width(&ctx, &d.to_string().repeat(10), font.clone());
                assert!((w - w0).abs() < 0.01, "{d}: {w} against {w0} ({font:?})");
            }
        }
        // the untouched font's are not (Inter's default figures are proportional): the test
        // sees the difference the retagging makes
        let mut plain = FontDefinitions::empty();
        plain
            .font_data
            .insert("plain".into(), Arc::new(FontData::from_static(INTER)));
        plain
            .families
            .insert(FontFamily::Proportional, vec!["plain".into()]);
        let ctx2 = egui::Context::default();
        ctx2.set_fonts(plain);
        ctx2.run_ui(Default::default(), |_| {})
            .textures_delta
            .clear();
        let a = width(&ctx2, "1111111111", FontId::proportional(12.0));
        let b = width(&ctx2, "0000000000", FontId::proportional(12.0));
        assert!((a - b).abs() > 1.0, "{a} {b}");
        // only the tags changed
        let t = retag_features(INTER, &[(b"tnum", b"rlig")]);
        assert_eq!(t.len(), INTER.len());
        let differ = t.iter().zip(INTER).filter(|(a, b)| a != b).count();
        assert!((1..=8).contains(&differ), "{differ} bytes changed");
    }

    #[test]
    fn every_widget_frame_window_and_menu_has_small_corners() {
        let ctx = egui::Context::default();
        style(&ctx, 1);
        let r = egui::CornerRadius::same(RADIUS);
        const { assert!(RADIUS <= 2) };
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let st = ctx.style_of(theme);
            let v = &st.visuals;
            for w in [
                &v.widgets.noninteractive,
                &v.widgets.inactive,
                &v.widgets.hovered,
                &v.widgets.active,
                &v.widgets.open,
            ] {
                assert_eq!(w.corner_radius, r);
            }
            assert_eq!(v.window_corner_radius, r);
            assert_eq!(v.menu_corner_radius, r);
        }
    }

    #[test]
    fn the_code_font_is_the_bundled_monospaced_one() {
        let f = fonts();
        // the bundled file, nothing read from the system
        let mono = &f.font_data["mono"];
        assert_eq!(AsRef::<[u8]>::as_ref(&*mono.font), MONO);
        assert_eq!(f.families[&FontFamily::Monospace][0], "mono");
        assert_eq!(f.font_data.len(), 3, "Inter twice and the monospaced font");
        // a TrueType file that names itself Source Code Pro
        let face = ttf_parser::Face::parse(MONO, 0).unwrap();
        let name = face
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::FAMILY && n.is_unicode())
            .and_then(|n| n.to_string());
        assert_eq!(name.as_deref(), Some("Source Code Pro"));
        // and it is what the code rows are set in: every letter as wide as every other
        let ctx = egui::Context::default();
        ctx.set_fonts(f);
        ctx.run_ui(Default::default(), |_| {})
            .textures_delta
            .clear();
        let m = FontId::monospace(12.0);
        let w = width(&ctx, "iiiiiiiiii", m.clone());
        assert!((width(&ctx, "MMMMMMMMMM", m.clone()) - w).abs() < 0.01);
        assert!(
            (width(&ctx, "0x00ff_1234", m.clone()) - width(&ctx, "iiiiiiiiiii", m)).abs() < 0.01
        );
    }
}
