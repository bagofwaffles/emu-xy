//! The window's egui side: its fonts and look ([`install_fonts`], [`style`]), the face and
//! the displays as textures ([`face_view`]), the panel drawn from the panel model
//! ([`panel`]: `crate::ui::Panel`'s sections and rows as egui widgets), and a software painter
//! of egui's output ([`soft`]) that renders the window to a PNG without a GPU (the `ui_shot`
//! example and the tests); [`window`], what is around them, of the parts in [`toolbar`],
//! [`strips`] and [`controls`].

pub mod controls;
pub mod dialog;
pub mod face_view;
pub mod keys;
pub mod menu;
#[cfg(target_os = "macos")]
pub mod native_menu;
pub mod panel;
pub mod script;
pub mod settings;
pub mod settings_window;
pub mod setup;
pub mod size;
pub mod soft;
pub mod startup;
pub mod storage;
pub mod strips;
pub mod thumbs;
pub mod toolbar;
pub mod unit_panel;
pub mod unit_view;
pub mod update;
pub mod window;

use crate::theme::{palette as pal, Theme};
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle};
use std::sync::Arc;

/// Inter Regular (SIL Open Font License 1.1, `fonts/Inter-OFL.txt`), the window's text face.
pub const INTER: &[u8] = include_bytes!("../../fonts/Inter-Regular.ttf");

/// Inter SemiBold, of the same release (4.1) under the same licence: [`SEMIBOLD`].
pub const INTER_SEMIBOLD: &[u8] = include_bytes!("../../fonts/Inter-SemiBold.ttf");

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

/// The window's fonts, all bundled: Inter with tabular figures for text, its semibold likewise,
/// Inter with tabular figures and `ss04` for values ([`VALUES`]), and Source Code Pro for code
/// (Inter after it for what it lacks).
pub fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::empty();
    let text = retag_features(INTER, &[(b"tnum", b"rlig")]);
    let semibold = retag_features(INTER_SEMIBOLD, &[(b"tnum", b"rlig")]);
    let values = retag_features(INTER, &[(b"tnum", b"rlig"), (b"ss04", b"rclt")]);
    f.font_data
        .insert("inter".into(), Arc::new(FontData::from_owned(text)));
    f.font_data.insert(
        "inter-semibold".into(),
        Arc::new(FontData::from_owned(semibold)),
    );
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
    f.families.insert(
        FontFamily::Name(SEMIBOLD.into()),
        vec!["inter-semibold".into(), "inter".into()],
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

/// The window's semibold: titles, the tab shown, the device's name.
pub const SEMIBOLD: &str = "semibold";

/// The semibold at `size` points.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// A colour of the window (`crate::theme::palette`, in the theme in use), or a plain
/// `0x00RRGGBB` one, as egui's.
pub fn rgb(c: u32) -> Color32 {
    let c = crate::theme::shade(c);
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// The window's text, points at UI scale 1, and its small text and code.
pub const TEXT: f32 = 13.0;
pub const SMALL: f32 = 12.0;
/// The corner radius of buttons, fields and lists' selections, points.
pub const RADIUS: u8 = 6;
/// The same of menus and windows, and of graphs and bars.
pub const MENU_RADIUS: u8 = 8;
pub const GRAPH_RADIUS: u8 = 3;
/// A button's height, points at UI scale 1.
pub const BUTTON_H: f32 = 28.0;

/// The theme the window has from now on.
pub fn set_theme(ctx: &egui::Context, t: Theme) {
    ctx.set_theme(match t {
        Theme::System => egui::ThemePreference::System,
        Theme::Light => egui::ThemePreference::Light,
        Theme::Dark => egui::ThemePreference::Dark,
    });
    follow(ctx);
}

/// This thread's colours ([`rgb`]) are those of the theme `ctx` has now, which the computer may
/// have changed: at the start of each frame.
pub fn follow(ctx: &egui::Context) {
    crate::theme::set_light(ctx.theme() == egui::Theme::Light);
}

/// The window's look at UI scale `ui`, in both themes: text [`TEXT`] points (times the scale),
/// code and small text [`SMALL`].
pub fn style(ctx: &egui::Context, ui: u32) {
    let s = ui.max(1) as f32;
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        crate::theme::set_light(theme == egui::Theme::Light);
        let v = visuals(theme);
        ctx.style_mut_of(theme, |st| {
            use FontFamily::{Monospace, Proportional};
            st.visuals = v;
            st.text_styles = [
                (TextStyle::Heading, semibold(TEXT * s)),
                (TextStyle::Body, FontId::new(TEXT * s, Proportional)),
                (TextStyle::Button, FontId::new(TEXT * s, Proportional)),
                (TextStyle::Small, FontId::new(SMALL * s, Proportional)),
                (TextStyle::Monospace, FontId::new(SMALL * s, Monospace)),
            ]
            .into();
            st.spacing.item_spacing = egui::vec2(8.0 * s, 2.0 * s);
            st.spacing.button_padding = egui::vec2(10.0 * s, 4.0 * s);
            st.spacing.interact_size.y = BUTTON_H * s;
            st.spacing.indent = 10.0 * s;
            st.spacing.menu_margin = egui::Margin::same(5);
            st.spacing.window_margin = egui::Margin::same(14);
            st.spacing.combo_width = 120.0 * s;
            st.spacing.scroll.floating = true;
        });
    }
    follow(ctx);
}

/// The colours, lines and corners of egui's own widgets in `theme` (this thread's colours are
/// that theme's).
fn visuals(theme: egui::Theme) -> egui::Visuals {
    use egui::{CornerRadius, Stroke};
    let light = theme == egui::Theme::Light;
    let mut v = theme.default_visuals();
    v.panel_fill = rgb(pal::PANEL_BG);
    v.window_fill = rgb(pal::PANEL_BG);
    v.window_stroke = Stroke::new(1.0, rgb(pal::EDGE));
    v.faint_bg_color = rgb(pal::BAR);
    v.extreme_bg_color = rgb(pal::TRACK);
    v.text_edit_bg_color = Some(rgb(pal::FIELD));
    v.code_bg_color = rgb(pal::TRACK);
    v.hyperlink_color = rgb(pal::LINK);
    v.warn_fg_color = rgb(pal::AMBER);
    v.error_fg_color = rgb(pal::RED);
    v.weak_text_color = Some(rgb(pal::DIM));
    v.selection.bg_fill = rgb(pal::SEL);
    v.selection.stroke = Stroke::new(1.0, rgb(pal::ON_SEL));
    v.text_cursor.stroke.color = rgb(pal::LINK);
    v.slider_trailing_fill = true;
    let shade = egui::Color32::from_black_alpha(if light { 60 } else { 120 });
    v.window_shadow = egui::Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color: shade,
    };
    v.popup_shadow = v.window_shadow;
    v.window_corner_radius = CornerRadius::same(MENU_RADIUS);
    v.menu_corner_radius = CornerRadius::same(MENU_RADIUS);
    let text = Stroke::new(1.0, rgb(pal::TEXT));
    let edge = Stroke::new(1.0, rgb(pal::EDGE));
    let w = &mut v.widgets;
    for (w, fill, line) in [
        (
            &mut w.noninteractive,
            pal::PANEL_BG,
            Stroke::new(1.0, rgb(pal::LINE)),
        ),
        (&mut w.inactive, pal::FIELD, edge),
        (&mut w.hovered, pal::PRESS, edge),
        (&mut w.active, pal::LINE, edge),
        (&mut w.open, pal::PRESS, edge),
    ] {
        w.bg_fill = rgb(fill);
        w.weak_bg_fill = rgb(fill);
        w.bg_stroke = line;
        w.fg_stroke = text;
        w.corner_radius = CornerRadius::same(RADIUS);
        w.expansion = 0.0;
    }
    v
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
        for font in [FontId::proportional(12.0), values(12.0), semibold(12.0)] {
            let w0 = width(&ctx, "0000000000", font.clone());
            for d in "123456789".chars() {
                let w = width(&ctx, &d.to_string().repeat(10), font.clone());
                assert!((w - w0).abs() < 0.01, "{d}: {w} against {w0} ({font:?})");
            }
        }
        // the semibold is another weight, not the regular again
        let t = "Processor";
        assert!(width(&ctx, t, semibold(12.0)) > width(&ctx, t, FontId::proportional(12.0)));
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
    fn each_theme_has_its_own_colours_and_the_same_corners() {
        let ctx = egui::Context::default();
        style(&ctx, 1);
        for (theme, light) in [(egui::Theme::Dark, false), (egui::Theme::Light, true)] {
            let st = ctx.style_of(theme);
            let v = &st.visuals;
            crate::theme::set_light(light);
            assert_eq!(v.panel_fill, rgb(pal::PANEL_BG));
            assert_eq!(v.selection.bg_fill, rgb(pal::SEL));
            for w in [
                &v.widgets.noninteractive,
                &v.widgets.inactive,
                &v.widgets.hovered,
                &v.widgets.active,
                &v.widgets.open,
            ] {
                assert_eq!(w.corner_radius, egui::CornerRadius::same(RADIUS));
                assert_eq!(w.fg_stroke.color, rgb(pal::TEXT));
            }
            assert_eq!(st.text_styles[&TextStyle::Body].size, TEXT);
        }
    }

    #[test]
    fn the_colours_follow_the_theme_and_the_computers() {
        let ctx = egui::Context::default();
        style(&ctx, 1);
        for (t, light) in [(Theme::Light, true), (Theme::Dark, false)] {
            set_theme(&ctx, t);
            assert_eq!(crate::theme::is_light(), light, "{t:?}");
        }
        set_theme(&ctx, Theme::System);
        for (system, light) in [(egui::Theme::Light, true), (egui::Theme::Dark, false)] {
            let input = egui::RawInput {
                system_theme: Some(system),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| follow(ui.ctx()))
                .textures_delta
                .clear();
            assert_eq!(crate::theme::is_light(), light, "{system:?}");
        }
    }

    #[test]
    fn the_code_font_is_the_bundled_monospaced_one() {
        let f = fonts();
        // the bundled file, nothing read from the system
        let mono = &f.font_data["mono"];
        assert_eq!(AsRef::<[u8]>::as_ref(&*mono.font), MONO);
        assert_eq!(f.families[&FontFamily::Monospace][0], "mono");
        let n = f.font_data.len();
        assert_eq!(n, 4, "Inter twice, its semibold and the monospaced font");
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
