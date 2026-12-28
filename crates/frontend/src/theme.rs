//! The window's colours. A colour in the window's code is a role ([`palette`]: the panel's text,
//! a line between rows), not a value; the theme in use says what it looks like ([`shade`]). The
//! panel's model (`crate::ui::Row`) can so be built without knowing the theme.
//!
//! The theme in use is this thread's ([`set_light`]): egui draws on one thread, and
//! `crate::gui::follow` sets it at the start of each frame.

use std::cell::Cell;

/// Which look the window has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// The computer's.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    /// As the settings file names it.
    pub fn name(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
}

/// The byte over a role's number: no `0x00RRGGBB` value has it.
const ROLE: u32 = 0x0100_0000;

macro_rules! roles {
    ($($(#[$doc:meta])* $name:ident $light:literal $dark:literal)*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        enum Nr { $($name),* }

        /// Each role's colour, light and dark.
        const SHADES: &[(u32, u32)] = &[$(($light, $dark)),*];

        /// The window's colours by what they are for (`0x01` over the role's number).
        /// `crate::gui::rgb` and [`shade`] take these and plain `0x00RRGGBB` values alike.
        pub mod palette {
            $($(#[$doc])* pub const $name: u32 = super::ROLE | super::Nr::$name as u32;)*
        }
    };
}

roles! {
    /// Behind the device, the same in both themes: the dark units and the silver one stand out
    /// from it alike.
    STAGE 0x72757a 0x72757a
    /// The toolbar, the tabs' strip, the foot, a window's list of pages.
    BAR 0xf3f4f5 0x2c2e32
    PANEL_BG 0xfcfcfd 0x232528
    /// What is typed or chosen in, and a button.
    FIELD 0xffffff 0x1b1c1f
    /// A line between two parts.
    LINE 0xd9dbde 0x3d4045
    /// The outline of a field, a button, a menu.
    EDGE 0xb9bdc3 0x60656c
    TEXT 0x1d1f22 0xececed
    /// Text that explains, and the names of values.
    DIM 0x5c6168 0xa7acb2
    /// Under the mouse, or picked out without being selected.
    PRESS 0xe5e7ea 0x3c3f44
    /// The groove of tabs, a slider, a progress bar.
    TRACK 0xe2e4e7 0x1b1c1f
    /// What is selected, and the one button to press.
    SEL 0x0a5fb8 0x2a70bd
    ON_SEL 0xffffff 0xffffff
    LINK 0x0a5fb8 0x83b8ee
    GRAPH_BG 0xeaf0f6 0x1b1c1f
    GRAPH_LINE 0x0a5fb8 0x6fb0ef
    /// The second line of a graph.
    GRAPH_LINE_2 0xb3701a 0xe5b04c
    GREEN 0x1f7a3d 0x6cc98a
    AMBER 0x8a5a00 0xe5b04c
    /// Text about something wrong.
    RED 0xc4281c 0xf08a7f
    /// A button that stops something, with [`ON_SEL`] on it; a level that clips.
    RED_FILL 0xc4281c 0xcf3a2d
    /// Behind a message about something wrong.
    RED_BG 0xfbe9e7 0x452723
}

thread_local! {
    static LIGHT: Cell<bool> = const { Cell::new(false) };
}

/// This thread draws in the light theme, or the dark one.
pub fn set_light(on: bool) {
    LIGHT.set(on);
}

/// Whether this thread draws in the light theme.
pub fn is_light() -> bool {
    LIGHT.get()
}

/// A colour of the window as `0x00RRGGBB`: a role's ([`palette`]) in the theme in use, and any
/// other value itself.
pub fn shade(c: u32) -> u32 {
    shade_in(c, is_light())
}

/// [`shade`] in the light theme or the dark one.
pub fn shade_in(c: u32, light: bool) -> u32 {
    if c & 0xff00_0000 != ROLE {
        return c;
    }
    let (l, d) = SHADES[(c & 0xff) as usize];
    if light {
        l
    } else {
        d
    }
}

#[cfg(test)]
mod tests {
    use super::palette::*;
    use super::*;

    /// The contrast of two colours as WCAG 2 has it, 1 to 21.
    fn contrast(a: u32, b: u32) -> f64 {
        let lum = |c: u32| {
            let ch = |n: u32| {
                let v = f64::from((c >> n) & 0xff) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
        };
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_can_be_read_on_what_it_stands_on_in_both_themes() {
        for light in [true, false] {
            for (text, grounds) in [
                (TEXT, &[BAR, PANEL_BG, FIELD, PRESS, TRACK, RED_BG][..]),
                (DIM, &[BAR, PANEL_BG, FIELD]),
                (LINK, &[BAR, PANEL_BG, FIELD]),
                (AMBER, &[BAR, PANEL_BG]),
                (GREEN, &[BAR, PANEL_BG]),
                (RED, &[BAR, PANEL_BG, RED_BG]),
                (ON_SEL, &[SEL, RED_FILL]),
            ] {
                for ground in grounds {
                    let c = contrast(shade_in(text, light), shade_in(*ground, light));
                    assert!(c >= 4.5, "{text:x} on {ground:x}, light {light}: {c:.2}");
                }
            }
        }
    }

    #[test]
    fn a_role_follows_the_theme_and_a_plain_colour_does_not() {
        for on in [true, false] {
            set_light(on);
            assert_eq!(shade(TEXT), shade_in(TEXT, on));
            assert_eq!(shade(0x0012_3456), 0x0012_3456);
        }
        assert_ne!(shade_in(TEXT, true), shade_in(TEXT, false));
        assert_eq!(shade_in(STAGE, true), shade_in(STAGE, false));
    }
}
