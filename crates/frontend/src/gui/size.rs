//! The window's size. The device's part of it (its background, [`Kept`]) has a size of its own,
//! and what is shown beside the device adds to the window: the panel under it (at the right of a
//! TX-6), the large display. So showing or hiding one of them makes the window larger or smaller
//! and leaves the device as it is. [`Sizer`] says what size the window is to have ([`Go`]) and how
//! the device and the panel share it ([`Share`]), and tells the user's own changes from those it
//! asked for: only the user's are kept, for both states alike.
//!
//! The screen has the last word. Where the window cannot get as large as it is to be, the panel
//! gives way first, down to its least height, and only then the device; and a window that would go
//! past the end of the screen is moved up, and back again when it gets smaller.
//!
//! All sizes here are in points.

use std::time::{Duration, Instant};

use eframe::egui::{vec2, Pos2, Rect, Vec2};

use super::window::{beside_w, fit_screen, BESIDE_W, CHROME_H, LEAST};
use crate::settings::Kept;
use crate::ui::{self, DisplayZoom, Geometry};
use crate::view::Orientation;

/// How long the window has to get the size asked for; then the one it has is taken as it is.
const ARRIVES: Duration = Duration::from_millis(700);
/// How long the user's size stands still before it is kept.
const STILL: Duration = Duration::from_millis(500);
/// Higher than any screen.
const ENDLESS: f32 = 8000.0;
/// What the system has at the top of a screen and at its end: the menu bar and the Dock, or the
/// taskbar.
const ABOVE: f32 = if cfg!(target_os = "macos") { 38.0 } else { 0.0 };
const BELOW: f32 = if cfg!(target_os = "macos") {
    80.0
} else {
    48.0
};

/// What is in the window, as far as its size goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shows {
    /// The device is taller than wide: its panel is beside it.
    pub beside: bool,
    pub panel: bool,
    /// The UI scale.
    pub ui: u32,
    pub zoom: DisplayZoom,
    pub orientation: Orientation,
    /// The height of the message under the device (none: 0).
    pub message: f32,
}

/// How the device and its panel share the window's room.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Share {
    /// The device's part at most: its height over a panel, its width beside one.
    pub stage: Vec2,
    /// What a panel under it keeps, whatever else asks for room.
    pub least: f32,
    /// How much of its height the message may take from the others; it stands over the device with
    /// the rest until the window has its size (`None`: all of it).
    pub message: Option<f32>,
}

impl Share {
    /// The device has all there is.
    pub const ALL: Share = Share {
        stage: Vec2::INFINITY,
        least: 0.0,
        message: None,
    };

    /// For a picture of a window `size` large that nobody has resized: the device as large as
    /// fits over the panel's least height, the panel all the rest.
    pub fn plain(shows: &Shows, d: f32, size: Vec2) -> Share {
        let s = shows.ui.max(1) as f32;
        let least = ui::PANEL_MIN_H as f32 * s;
        if !shows.panel {
            return Share::ALL;
        }
        if shows.beside {
            let x = size.x - beside_w(size.x, s);
            return Share {
                stage: vec2(x, f32::INFINITY),
                ..Share::ALL
            };
        }
        let room = size.y - CHROME_H * s;
        Share {
            stage: vec2(f32::INFINITY, column(shows, d, size.x, room - least)),
            least,
            message: None,
        }
    }
}

/// Where the window is, points from the first screen's corner.
#[derive(Clone, Copy, Debug, Default)]
pub struct Place {
    /// Its screen.
    pub screen: Option<Rect>,
    /// It, with its title bar.
    pub outer: Option<Rect>,
}

/// A size the window is to get, and where it goes first, if it has to move for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Go {
    pub size: Vec2,
    pub to: Option<Pos2>,
}

/// What the window looks like now.
#[derive(Clone, Copy, Debug)]
struct Now {
    size: Vec2,
    shows: Shows,
    d: f32,
    /// It fills the screen: its size is not the user's choice.
    big: bool,
    /// The device's height over the panel.
    stage: f32,
    /// What the panel keeps while the user makes the window lower and higher.
    least: f32,
    /// How much more background than usual the user gave the device.
    extra: f32,
}

pub struct Sizer {
    kept: Kept,
    /// As they are in the settings.
    saved: Kept,
    now: Option<Now>,
    /// The size on its way, and until when it is waited for.
    asked: Option<(Vec2, Instant)>,
    /// When the user last changed something that is not saved yet.
    changed: Option<Instant>,
    /// Where the window was moved to for its size, and by how much.
    moved: Option<(Pos2, Vec2)>,
}

/// The geometry of the device's part of the window.
fn geometry(shows: &Shows, d: f32) -> Geometry {
    Geometry {
        orientation: shows.orientation,
        ui: shows.ui,
        density: d,
        zoom: shows.zoom,
        panel: false,
    }
}

/// The height the device takes of `h` points, `w` wide: as large as fits, with its usual
/// background round it.
fn column(shows: &Shows, d: f32, w: f32, h: f32) -> f32 {
    let g = geometry(shows, d);
    let d = g.d();
    let px = |v: f32| (v * d).round().max(1.0) as u32;
    ui::column_h(&g, (px(w), px(h)), 0) as f32 / d
}

/// The height the large display adds under a device `w` points wide.
fn display_h(shows: &Shows, d: f32, w: f32) -> f32 {
    if shows.beside || !shows.zoom.shown() {
        return 0.0;
    }
    let off = Shows {
        zoom: DisplayZoom::Off,
        ..*shows
    };
    let gap = (ui::DISPLAY_GAP * shows.ui.max(1)) as f32;
    column(shows, d, w, ENDLESS) - column(&off, d, w, ENDLESS) + gap
}

/// The size of the device's part where the user has not changed it.
fn usual(shows: &Shows, d: f32) -> Vec2 {
    let under = Shows {
        beside: false,
        zoom: DisplayZoom::Off,
        ..*shows
    };
    let w = (ui::default_face_w(1) + 2 * ui::STAGE_MARGIN) as f32;
    // not lower than a window gets without the panel
    let h = column(&under, d, w, ENDLESS).max(LEAST.y - CHROME_H);
    if shows.beside {
        // as high as the others are with their panel
        vec2(LEAST.x, h + ui::PANEL_H as f32)
    } else {
        vec2(w, h)
    }
}

/// The least a window comes with: the bars' text is as large as the rest.
fn least(shows: &Shows) -> Vec2 {
    vec2(LEAST.x * shows.ui.max(1) as f32, LEAST.y)
}

fn points(v: Vec2) -> (u32, u32) {
    (v.x.round().max(1.0) as u32, v.y.round().max(1.0) as u32)
}

impl Sizer {
    /// `saved`: the settings' sizes; `given`: the device's part as the command line has it for
    /// this run.
    pub fn new(saved: Kept, given: Option<(u32, u32)>) -> Sizer {
        Sizer {
            kept: Kept {
                device: given.or(saved.device),
                ..saved
            },
            saved,
            now: None,
            asked: None,
            changed: None,
            moved: None,
        }
    }

    /// The device's part of the window without the large display, and the panel's height (its
    /// width beside a TX-6).
    fn parts(&self, shows: &Shows, d: f32) -> (Vec2, f32) {
        let s = shows.ui.max(1) as f32;
        let kept = if shows.beside {
            self.kept.tx6
        } else {
            self.kept.device
        };
        let stage = kept.map_or_else(|| usual(shows, d), |(w, h)| vec2(w as f32, h as f32));
        let panel = if shows.beside {
            BESIDE_W
        } else {
            let h = self.kept.panel.unwrap_or(ui::PANEL_H);
            h.max(ui::PANEL_MIN_H) as f32
        };
        (stage, panel * s)
    }

    /// The size the window is to have, whatever the screen says.
    pub fn target(&self, shows: &Shows, d: f32) -> Vec2 {
        let (stage, panel) = self.parts(shows, d);
        let chrome = CHROME_H * shows.ui.max(1) as f32;
        let mut size = stage + vec2(0.0, chrome + display_h(shows, d, stage.x));
        match (shows.panel, shows.beside) {
            (true, true) => size.x += panel,
            (true, false) => size.y += panel,
            _ => size.y += self.message_adds(shows, d),
        }
        size.max(least(shows))
    }

    /// The height a message adds to the window. A panel under the device gives it its room;
    /// without one the background does, and the window only where the device would get smaller. (A
    /// TX-6, drawn at any size, gets a little smaller.)
    fn message_adds(&self, shows: &Shows, d: f32) -> f32 {
        if shows.message <= 0.0 || shows.beside || shows.panel {
            return 0.0;
        }
        let stage = self.parts(shows, d).0;
        let h = stage.y + display_h(shows, d, stage.x);
        let g = geometry(shows, d);
        let px = |v: f32| (v * g.d()).round().max(1.0) as u32;
        let w = stage.x.max(least(shows).x);
        let scale = |h: f32| ui::layout(&g, (px(w), px(h))).k;
        if scale(h - shows.message) < scale(h) {
            shows.message
        } else {
            0.0
        }
    }

    /// The window has what `shows` says in it from now on: the size it is to get for that, if it
    /// is another. Also the first call, before the window is on the screen.
    pub fn turn(&mut self, shows: &Shows, d: f32, at: &Place, size: Vec2) -> Option<Go> {
        let opens = self.now.is_none();
        let now = self.now.get_or_insert(Now {
            size,
            shows: *shows,
            d,
            big: false,
            stage: 0.0,
            least: 0.0,
            extra: 0.0,
        });
        if !opens && now.shows == *shows {
            return None;
        }
        now.shows = *shows;
        if now.big {
            self.settle();
            return None;
        }
        let go = self.go(at);
        if opens {
            // it is not moved back from where it opened
            self.moved = None;
        }
        go
    }

    /// Back to the size a window has that nobody changed.
    pub fn reset(&mut self, at: &Place) -> Option<Go> {
        self.kept = Kept::default();
        self.changed = Some(Instant::now());
        if self.now?.big {
            return None;
        }
        self.go(at)
    }

    fn go(&mut self, at: &Place) -> Option<Go> {
        let now = self.now?;
        let mut size = self.target(&now.shows, now.d);
        if let Some(s) = at.screen {
            size = fit_screen(size, s.size());
        }
        if near(size, now.size) {
            self.asked = None;
            self.settle();
            return None;
        }
        self.asked = Some((size, Instant::now() + ARRIVES));
        let to = self.place(at, now.size, size);
        Some(Go { size, to })
    }

    /// Where a window goes that gets `to` large from `from`, if it does not stay.
    fn place(&mut self, at: &Place, from: Vec2, to: Vec2) -> Option<Pos2> {
        let (screen, outer) = (at.screen?, at.outer?);
        let was = self
            .moved
            .take()
            .filter(|(p, _)| p.distance(outer.min) < 2.0);
        let had = was.map_or(Vec2::ZERO, |(_, by)| by);
        // where it was before it was moved, and its end there with the new size
        let home = outer.min + had;
        let end = home + outer.size() - from + to;
        let over = end - (screen.max - vec2(0.0, BELOW));
        let room = home - (screen.min + vec2(0.0, ABOVE));
        let by = over.min(room).max(Vec2::ZERO);
        let new = home - by;
        if by != Vec2::ZERO {
            self.moved = Some((new, by));
        }
        (new.distance(outer.min) >= 1.0).then_some(new)
    }

    /// The device's height for the window as it is, which is not the user's doing: as large as it
    /// is to be, the panel giving way for it down to its least.
    fn settle(&mut self) {
        let Some(n) = self.now else { return };
        let (stage, panel) = self.parts(&n.shows, n.d);
        let s = n.shows.ui.max(1) as f32;
        let room = n.size.y - CHROME_H * s;
        let min = ui::PANEL_MIN_H as f32 * s;
        let wants = stage.y + display_h(&n.shows, n.d, n.size.x);
        let least = (room - wants).clamp(min, panel.max(min));
        // in more room than asked for (a whole screen) it gets larger
        let fits = column(&n.shows, n.d, n.size.x, room - least);
        let off = Shows {
            zoom: DisplayZoom::Off,
            ..n.shows
        };
        let plain = column(&off, n.d, n.size.x, ENDLESS);
        if let Some(now) = &mut self.now {
            now.least = least;
            now.stage = wants.max(fits).min(room - least);
            now.extra = (stage.y - plain).max(0.0);
        }
    }

    /// The user made the window `size` large.
    fn user(&mut self, size: Vec2) {
        let Some(mut n) = self.now else { return };
        let (shows, d) = (n.shows, n.d);
        let s = shows.ui.max(1) as f32;
        let (before, room) = (n.size.y - CHROME_H * s, size.y - CHROME_H * s);
        let min = ui::PANEL_MIN_H as f32 * s;
        n.size = size;
        if shows.beside {
            let w = if shows.panel {
                beside_w(size.x, s)
            } else {
                0.0
            };
            self.kept.tx6 = self.unusual(vec2(size.x - w, room), &shows, d);
        } else {
            let display = display_h(&shows, d, size.x);
            let mut stage = room - self.message_adds(&shows, d);
            if shows.panel {
                // lower: first the spare background goes, then the panel gives way; higher: the
                // device takes it first
                let under = before - n.stage;
                if room < before {
                    let left = room - under;
                    let spare = (left - column(&shows, d, size.x, left)).clamp(0.0, n.extra);
                    n.stage -= n.extra - spare;
                    n.extra = spare;
                }
                n.least = (room - n.stage).clamp(min, n.least.max(min));
                let most = room - n.least;
                stage = (column(&shows, d, size.x, most) + n.extra).min(most);
                n.stage = stage;
                let h = ((room - stage) / s).round() as u32;
                self.kept.panel = (h != ui::PANEL_H).then_some(h);
            }
            // a width that is only the text size's is not the user's
            let mut w = size.x;
            if w < least(&shows).x + 1.0 {
                w = w.min(self.parts(&shows, d).0.x);
            }
            self.kept.device = self.unusual(vec2(w, stage - display), &shows, d);
        }
        self.now = Some(n);
        self.changed = Some(Instant::now());
    }

    /// A size of the device's part to keep: none for the usual one.
    fn unusual(&self, stage: Vec2, shows: &Shows, d: f32) -> Option<(u32, u32)> {
        (!near(stage, usual(shows, d))).then(|| points(stage))
    }

    /// A frame's start: the window is `size` large at density `d`, and fills the screen or not.
    /// How its room is shared; and the size to ask for when it filled the screen until now.
    pub fn see(&mut self, size: Vec2, big: bool, d: f32, at: &Place) -> (Share, Option<Go>) {
        let Some(n) = self.now else {
            return (Share::ALL, None);
        };
        // a minimized window has no size
        if size.x < 50.0 || size.y < 50.0 {
            return (self.share(), None);
        }
        let mut go = None;
        let resized = !near(size, n.size);
        if let Some(now) = &mut self.now {
            (now.size, now.big, now.d) = (if resized { size } else { n.size }, big, d);
        }
        if big != n.big {
            self.asked = None;
            if big && self.changed.take().is_some() {
                // what came on the way to the whole screen was not the user's choice
                self.kept = self.saved;
            }
            self.settle();
            if !big {
                go = self.go(at);
            }
        } else if let Some((want, until)) = self.asked {
            if near(size, want) || Instant::now() >= until {
                self.asked = None;
                self.settle();
            }
        } else if big || d != n.d {
            self.settle();
        } else if resized {
            self.now = Some(n);
            self.user(size);
        }
        (self.share(), go)
    }

    fn share(&self) -> Share {
        let Some(n) = self.now else {
            return Share::ALL;
        };
        let s = n.shows.ui.max(1) as f32;
        if self.asked.is_some() {
            // the device is where it will be; the panel has what there is already
            let (stage, _) = self.parts(&n.shows, n.d);
            let h = stage.y + display_h(&n.shows, n.d, stage.x);
            return Share {
                stage: if n.shows.beside {
                    vec2(stage.x, f32::INFINITY)
                } else {
                    vec2(f32::INFINITY, h)
                },
                least: 0.0,
                message: Some(0.0),
            };
        }
        let all = Share {
            message: Some(n.shows.message),
            ..Share::ALL
        };
        match (n.shows.panel, n.shows.beside) {
            (false, _) => all,
            (true, true) => Share {
                stage: vec2(n.size.x - beside_w(n.size.x, s), f32::INFINITY),
                ..all
            },
            (true, false) => Share {
                stage: vec2(f32::INFINITY, n.stage),
                least: ui::PANEL_MIN_H as f32 * s,
                message: None,
            },
        }
    }

    /// Something is still to come of it: when the next frame is due.
    pub fn waits(&self) -> Option<Duration> {
        self.asked
            .map(|_| Duration::from_millis(30))
            .or(self.changed.map(|_| STILL))
    }

    /// What the user changed, once it stands still (`end`: now, for the window closes).
    pub fn to_save(&mut self, end: bool) -> Option<Kept> {
        let at = self.changed?;
        if !(end || at.elapsed() >= STILL) || self.now.is_some_and(|n| n.big) {
            return None;
        }
        self.changed = None;
        self.saved = self.kept;
        Some(self.kept)
    }
}

fn near(a: Vec2, b: Vec2) -> bool {
    (a.x - b.x).abs() < 1.0 && (a.y - b.y).abs() < 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIDDEN: Shows = Shows {
        beside: false,
        panel: false,
        ui: 1,
        zoom: DisplayZoom::Off,
        orientation: Orientation::Landscape,
        message: 0.0,
    };
    const SHOWN: Shows = Shows {
        panel: true,
        ..HIDDEN
    };
    const PANEL: f32 = ui::PANEL_H as f32;

    /// A window on a screen, which gets the sizes it is asked to have.
    struct Window {
        s: Sizer,
        size: Vec2,
        at: Place,
        d: f32,
        shows: Shows,
        big: bool,
        /// The device's part, as last drawn.
        stage: Vec2,
    }

    impl Window {
        fn open(kept: Kept, shows: Shows, d: f32, screen: Vec2) -> Window {
            let s = Sizer::new(kept, None);
            let size = s.target(&shows, 1.0);
            let min = Pos2::new(40.0, 60.0);
            let mut w = Window {
                s,
                size,
                at: Place {
                    screen: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                    outer: Some(Rect::from_min_size(min, size + vec2(0.0, 28.0))),
                },
                d,
                shows,
                big: false,
                stage: Vec2::ZERO,
            };
            w.show(shows);
            w
        }

        fn sized(&mut self, size: Vec2) {
            self.size = size;
            let outer = self.at.outer.expect("a place");
            let r = Rect::from_min_size(outer.min, size + vec2(0.0, 28.0));
            self.at.outer = Some(r);
        }

        fn goes(&mut self, go: Option<Go>) {
            if let Some(go) = go {
                if let Some(p) = go.to {
                    let outer = self.at.outer.expect("a place");
                    self.at.outer = Some(Rect::from_min_size(p, outer.size()));
                }
                self.sized(go.size);
            }
        }

        fn show(&mut self, shows: Shows) {
            self.shows = shows;
            let go = self.s.turn(&shows, self.d, &self.at, self.size);
            self.goes(go);
            self.frame();
        }

        fn frame(&mut self) {
            let (mut share, go) = self.s.see(self.size, self.big, self.d, &self.at);
            if go.is_some() {
                self.goes(go);
                share = self.s.see(self.size, self.big, self.d, &self.at).0;
            }
            let room = self.size.y - CHROME_H * self.shows.ui as f32;
            self.stage = vec2(
                share.stage.x.min(self.size.x),
                share.stage.y.min(room - share.least),
            );
        }

        fn drag(&mut self, size: Vec2) {
            self.sized(size);
            self.frame();
        }

        fn panel(&self) -> f32 {
            self.size.y - CHROME_H * self.shows.ui as f32 - self.stage.y
        }
    }

    const SCREEN: Vec2 = vec2(2560.0, 1440.0);

    /// What the user asked for: the window gets lower and higher by the panel, and the device
    /// stays as it is, at any size and density.
    #[test]
    fn the_panel_adds_to_the_window_and_the_device_stays() {
        for d in [1.0, 1.5, 2.0] {
            for size in [None, Some((1252, 700)), Some((900, 420)), Some((1700, 500))] {
                let kept = Kept {
                    device: size,
                    ..Kept::default()
                };
                let mut w = Window::open(kept, HIDDEN, d, SCREEN);
                let (size, stage) = (w.size, w.stage);
                for _ in 0..3 {
                    w.show(SHOWN);
                    assert_eq!(w.stage, stage, "{d} {kept:?}");
                    if size.y > LEAST.y {
                        assert_eq!(w.size, size + vec2(0.0, PANEL), "{d} {kept:?}");
                        assert_eq!(w.panel(), PANEL);
                    }
                    w.show(HIDDEN);
                    assert_eq!((w.size, w.stage), (size, stage), "{d} {kept:?}");
                }
                assert_eq!(w.s.to_save(true), None, "none of it is the user's");
            }
        }
    }

    /// The user's size holds in both states, whichever it was made in, and in the next run.
    #[test]
    fn the_users_size_is_kept_for_both_states() {
        let mut w = Window::open(Kept::default(), SHOWN, 2.0, SCREEN);
        let usual = w.size;
        // higher: the panel's, for the device is as large as the width lets it be
        w.drag(usual + vec2(0.0, 100.0));
        assert_eq!(w.panel(), PANEL + 100.0);
        let device = w.stage;
        w.show(HIDDEN);
        assert_eq!((w.size.y, w.stage), (usual.y - PANEL, device));
        w.show(SHOWN);
        assert_eq!(
            (w.size, w.panel()),
            (usual + vec2(0.0, 100.0), PANEL + 100.0)
        );
        // larger while it is hidden: the device's
        w.show(HIDDEN);
        w.drag(vec2(1500.0, 760.0));
        w.show(SHOWN);
        assert_eq!(w.size, vec2(1500.0, 760.0 + PANEL + 100.0));
        // the next run
        let kept = w.s.to_save(true).expect("changed");
        assert_eq!(kept.panel, Some(ui::PANEL_H + 100));
        assert_eq!(w.s.to_save(true), None, "once");
        for (shows, h) in [(SHOWN, 760.0 + PANEL + 100.0), (HIDDEN, 760.0)] {
            let next = Window::open(kept, shows, 2.0, SCREEN);
            assert_eq!(next.size, vec2(1500.0, h));
        }
        // and back to how it comes
        let go = w.s.reset(&w.at);
        w.goes(go);
        w.frame();
        assert_eq!((w.size, w.panel()), (usual, PANEL));
        assert_eq!(w.s.to_save(true), Some(Kept::default()));
    }

    /// A lower window takes from the panel until it has its least, then from the device; made
    /// higher again it gives back in the other order.
    #[test]
    fn the_panel_gives_way_before_the_device() {
        let mut w = Window::open(Kept::default(), SHOWN, 2.0, SCREEN);
        let (size, stage) = (w.size, w.stage);
        let least = ui::PANEL_MIN_H as f32;
        for (less, panel) in [(50.0, PANEL - 50.0), (118.0, least), (130.0, least)] {
            w.drag(size - vec2(0.0, less));
            assert_eq!(w.panel(), panel, "{less}");
            let device = stage.y - (less - (PANEL - panel));
            assert_eq!(w.stage.y, device, "{less}");
        }
        w.drag(size - vec2(0.0, 50.0));
        assert_eq!((w.stage, w.panel()), (stage, PANEL - 50.0));
        w.drag(size);
        assert_eq!((w.stage, w.panel()), (stage, PANEL));
        // the user let go where it began: nothing to keep
        assert_eq!(w.s.to_save(true), Some(Kept::default()));
    }

    /// Background the device does not need goes before the panel does.
    #[test]
    fn spare_background_goes_first() {
        let mut w = Window::open(Kept::default(), HIDDEN, 2.0, SCREEN);
        let stage = w.stage;
        w.drag(w.size + vec2(0.0, 150.0));
        w.show(SHOWN);
        let size = w.size;
        for (less, spare, panel) in [(60.0, 90.0, PANEL), (150.0, 0.0, PANEL)] {
            w.drag(size - vec2(0.0, less));
            assert_eq!((w.stage.y - stage.y, w.panel()), (spare, panel), "{less}");
        }
        w.drag(size - vec2(0.0, 200.0));
        assert_eq!((w.stage, w.panel()), (stage, PANEL - 50.0));
    }

    /// On a screen too low for both the device stays and the panel is lower, which is not kept;
    /// a window low on the screen is moved up for the panel and back down after it.
    #[test]
    fn the_screen_has_the_last_word() {
        let mut w = Window::open(Kept::default(), HIDDEN, 2.0, vec2(1440.0, 900.0));
        let (size, stage) = (w.size, w.stage);
        w.show(SHOWN);
        assert_eq!((w.size.y, w.stage), (900.0 - 96.0, stage));
        assert!(w.panel() < PANEL && w.panel() >= ui::PANEL_MIN_H as f32);
        w.show(HIDDEN);
        assert_eq!((w.size, w.s.to_save(true)), (size, None));

        let mut w = Window::open(Kept::default(), HIDDEN, 2.0, SCREEN);
        let low = Rect::from_min_size(Pos2::new(300.0, 700.0), w.size + vec2(0.0, 28.0));
        w.at.outer = Some(low);
        w.show(SHOWN);
        let up = w.at.outer.expect("a place");
        assert_eq!((up.left(), up.bottom()), (300.0, SCREEN.y - BELOW));
        w.show(HIDDEN);
        assert_eq!(w.at.outer, Some(low));
        // not where the user has put it since
        w.show(SHOWN);
        w.at.outer = w.at.outer.map(|r| r.translate(vec2(0.0, -90.0)));
        let put = w.at.outer.expect("a place").min;
        w.show(HIDDEN);
        assert_eq!(w.at.outer.map(|r| r.min), Some(put));
    }

    /// A window that fills the screen keeps its size, and what it has is not the user's choice;
    /// afterwards it has the size for what it shows then.
    #[test]
    fn a_window_that_fills_the_screen_is_left_alone() {
        let mut w = Window::open(Kept::default(), SHOWN, 2.0, SCREEN);
        let size = w.size;
        // a size on the way there, before the system says what it is
        w.drag(vec2(1700.0, 1200.0));
        w.big = true;
        w.drag(SCREEN);
        assert!(w.panel() >= PANEL);
        w.show(HIDDEN);
        assert_eq!(w.size, SCREEN);
        w.big = false;
        w.drag(size);
        assert_eq!(w.size, size - vec2(0.0, PANEL));
        assert_eq!(w.s.to_save(true), None);
    }

    /// The panel of a TX-6 makes its window wider, and its size is its own.
    #[test]
    fn a_tx_6_has_its_panel_beside_it() {
        let (open, alone) = (
            Shows {
                beside: true,
                ..SHOWN
            },
            Shows {
                beside: true,
                ..HIDDEN
            },
        );
        let mut w = Window::open(Kept::default(), alone, 2.0, SCREEN);
        let (size, stage) = (w.size, w.stage);
        w.show(open);
        assert_eq!((w.size, w.stage.x), (size + vec2(BESIDE_W, 0.0), stage.x));
        w.drag(w.size + vec2(60.0, 40.0));
        w.show(alone);
        assert_eq!(w.size, size + vec2(60.0, 40.0));
        let kept = w.s.to_save(true).expect("changed");
        assert_eq!((kept.device, kept.panel), (None, None));
        // another device has its own
        let other = Window::open(Kept::default(), SHOWN, 2.0, SCREEN).size;
        w.show(SHOWN);
        assert_eq!(w.size, other);
        w.show(open);
        assert_eq!(w.size, size + vec2(60.0 + BESIDE_W, 40.0));
    }

    /// The large display makes the window higher too, and is no part of the size kept.
    #[test]
    fn the_large_display_adds_to_the_window() {
        let mut w = Window::open(Kept::default(), SHOWN, 2.0, SCREEN);
        let size = w.size;
        for zoom in [DisplayZoom::X1, DisplayZoom::X2, DisplayZoom::Off] {
            w.show(Shows { zoom, ..SHOWN });
            let g = geometry(&w.shows, w.d);
            let px = |v: f32| (v * w.d).round() as u32;
            let l = ui::layout(&g, (px(w.stage.x.min(w.size.x)), px(w.stage.y)));
            assert_eq!(l.k, ui::k_one(), "{zoom:?}: the device as it was");
            let want = (zoom.halves() as f32 / 2.0 * crate::view::UI_W as f32 * w.d) as u32;
            assert_eq!(l.display.2, want, "{zoom:?}");
            assert_eq!(w.panel(), PANEL, "{zoom:?}");
        }
        assert_eq!((w.size, w.s.to_save(true)), (size, None));
        // resized with it: what is kept does without
        let zoom = Shows {
            zoom: DisplayZoom::X1,
            ..SHOWN
        };
        w.show(zoom);
        w.drag(w.size + vec2(0.0, 30.0));
        w.show(SHOWN);
        assert_eq!(w.size, size + vec2(0.0, 30.0));
    }

    /// Larger text makes the bars and the panel larger, not the device, and the window as wide as
    /// the bars need, which is not kept.
    #[test]
    fn larger_text_does_not_change_the_device() {
        let mut w = Window::open(Kept::default(), SHOWN, 2.0, SCREEN);
        let (size, stage) = (w.size, w.stage);
        w.show(Shows { ui: 2, ..SHOWN });
        assert_eq!(w.size, vec2(1680.0, stage.y + 2.0 * (CHROME_H + PANEL)));
        assert_eq!((w.stage.y, w.panel()), (stage.y, 2.0 * PANEL));
        w.drag(w.size + vec2(0.0, 40.0));
        w.show(SHOWN);
        assert_eq!(w.size, size + vec2(0.0, 20.0));
    }

    /// A message has its room from the panel or the background; the window gets higher for it only
    /// where the device would get smaller.
    #[test]
    fn a_message_does_not_make_the_device_smaller() {
        let says = |shows| Shows {
            message: 44.0,
            ..shows
        };
        let mut w = Window::open(Kept::default(), HIDDEN, 2.0, SCREEN);
        let size = w.size;
        w.show(says(HIDDEN));
        assert_eq!(w.size, size, "the background has room for it");
        w.show(says(SHOWN));
        assert_eq!(w.size, size + vec2(0.0, PANEL));
        w.show(HIDDEN);
        // no background to spare
        w.drag(size - vec2(0.0, 30.0));
        w.show(says(HIDDEN));
        assert_eq!(w.size, size + vec2(0.0, 14.0));
        w.drag(w.size + vec2(0.0, 2.0));
        w.show(HIDDEN);
        assert_eq!(w.size, size - vec2(0.0, 28.0));
        // until the window has its size the message is over the device
        let go = w.s.turn(&says(HIDDEN), 2.0, &w.at, w.size);
        assert!(go.is_some());
        let share = w.s.see(w.size, false, 2.0, &w.at).0;
        assert_eq!(share.message, Some(0.0));
    }

    /// While the window is on its way to a size the device is already where it will be; a size
    /// that never comes is not waited for forever.
    #[test]
    fn the_device_does_not_jump_on_the_way() {
        let mut s = Sizer::new(Kept::default(), None);
        let at = Place::default();
        let size = s.target(&HIDDEN, 2.0);
        assert_eq!(s.turn(&HIDDEN, 2.0, &at, size), None);
        let (all, _) = s.see(size, false, 2.0, &at);
        assert_eq!((all.stage, all.message), (Vec2::INFINITY, Some(0.0)));
        let go = s.turn(&SHOWN, 2.0, &at, size).expect("higher");
        let (share, _) = s.see(size, false, 2.0, &at);
        assert_eq!((share.stage.y, share.least), (size.y - CHROME_H, 0.0));
        assert!(s.waits().is_some());
        // the system does not do it
        s.asked = s.asked.map(|(v, _)| (v, Instant::now()));
        let (share, _) = s.see(size, false, 2.0, &at);
        assert!(share.least > 0.0 && s.waits().is_none());
        assert_eq!(go.size, size + vec2(0.0, PANEL));
        assert_eq!(s.to_save(true), None);
    }
}
