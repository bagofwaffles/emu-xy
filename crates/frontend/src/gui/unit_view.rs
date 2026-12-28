//! The TX-6 in the window's column (`docs/frontend.md`, "The TX-6"): its drawing as the unit is
//! now (`tx6_face`), and the mouse on it. What the mouse and the held keys do comes back as
//! [`Input`]s, which the window sends as it sends every input.
//!
//! The drawing shows a control where the window has put it at once; what the unit says of its
//! controls is taken when the window has not moved one for a moment ([`UnitView::take`]).

use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, ColorImage, CursorIcon, Event, FontId, PointerButton, Pos2,
    Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui,
};
use tx6_face::geom::Area;
use tx6_face::{Face, Picture};

use super::rgb;
use crate::keymap::{Action, Bind, KeyMap, Mapper};
use crate::platform::Input;
use crate::tx6::{self, control_of, works, Control, Finish, Look, State, Works};

/// How far the mouse goes for all of a knob, in points.
const KNOB_WAY: f32 = 200.0;
/// How far for a step of the encoder.
const STEP_WAY: f32 = 9.0;
/// How far a trackpad scrolls for one.
const STEP_SCROLL: f32 = 14.0;
/// What the shift key leaves of a drag.
const FINE: f32 = 0.15;
/// How far the mouse goes before a press on the encoder is a turn.
const SLACK: f32 = 3.0;
/// How long it stays before the encoder is held down, in seconds.
const LONG: f64 = 0.25;
/// How long a new size must stay before the unit is drawn anew for it, in seconds.
const SETTLE: f64 = 0.12;
/// How long after the window's last input the unit's own word for its controls is taken.
const QUIET: Duration = Duration::from_millis(250);
/// A held key that moves a fader goes on after this long, all of the way in so many seconds.
const FADER_AFTER: f32 = 0.15;
const FADER_TIME: f32 = 1.2;
/// A held key that turns the encoder turns it again after this long, and then as often.
const TURN_AFTER: f32 = 0.3;
const TURN_EVERY: f32 = 0.06;

/// The buttons, the encoder's included.
const BUTTONS: usize = tx6::MAIN_PLUG as usize;
/// The device's body in the drawing (`crates/tx6-face/art`), without what is plugged into it: left,
/// top, width, height and the corners' radius.
const BODY: (f32, f32, f32, f32, f32) = (1150.4, 575.4, 1795.4, 2586.7, 92.0);

/// What the mouse has got hold of.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Grab {
    #[default]
    Nothing,
    /// A knob, by its control's index.
    Knob {
        index: u8,
        value: f32,
    },
    /// The value is where the pointer has the cap, which may be beyond its way.
    Fader {
        track: usize,
        value: f32,
    },
    Button,
    /// Not known yet whether it is a click, a long press or a turn.
    Encoder {
        from: Pos2,
        since: f64,
    },
    /// It turns, and is down meanwhile or not.
    Turning {
        rest: f32,
    },
}

/// The picture on the graphics card.
struct Drawn {
    texture: TextureHandle,
    width: u32,
    finish: Finish,
}

/// A key of the computer that goes on doing what it does while it is held.
struct Held {
    name: String,
    action: Action,
    since: Instant,
    /// How much of it is done.
    done: i32,
}

/// What was done on the drawing.
#[derive(Default)]
pub struct Done {
    pub inputs: Vec<Input>,
    /// With the key editor on: what was clicked.
    pub selected: Option<Bind>,
}

/// How the drawing is shown.
#[derive(Clone, Copy, Default)]
pub struct Shown<'a> {
    pub finish: Finish,
    /// The map whose keys stand on the controls, while the help or the key editor is on.
    pub keys: Option<&'a KeyMap>,
    /// The key editor is on: a click selects, and nothing reaches the unit.
    pub editing: bool,
    /// What the key editor has selected.
    pub selected: Option<Bind>,
}

/// The TX-6 in the column.
#[derive(Default)]
pub struct UnitView {
    face: Option<(Finish, Face)>,
    drawn: Option<Drawn>,
    /// The width asked for last, and since when.
    asked: (u32, f64),
    grab: Grab,
    /// Where the mouse was.
    at: Pos2,
    /// The part of a step that the wheel has gone.
    wheel: f32,
    mouse: Option<usize>,
    /// Held until they are clicked again.
    latched: [bool; BUTTONS],
    /// The one just latched, whose own press is still to come to [`UnitView::note`].
    latching: Option<usize>,
    held: Vec<Held>,
    /// How the unit looks.
    look: Look,
    /// The window's last input to it.
    touched: Option<Instant>,
}

/// What of a picture has changed, as egui takes it.
fn image(p: &Picture, area: Area) -> ColorImage {
    let pixels = p.copy(area).into_iter();
    ColorImage::new(
        [area.width(), area.height()],
        pixels
            .map(|[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a))
            .collect(),
    )
}

/// All of a picture, as egui takes it.
pub(super) fn whole(p: &Picture) -> ColorImage {
    image(p, p.area())
}

/// The drawing's own size, in its units.
pub fn natural() -> (f32, f32) {
    static SIZE: std::sync::OnceLock<(f32, f32)> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        let v = Face::new(Finish::Silver).view();
        (v.width(), v.height())
    })
}

impl UnitView {
    /// The unit as it says it is. How its controls stand is taken when the window has not moved
    /// one just now, and `mapper` goes on from there.
    pub fn take(&mut self, s: &State, mapper: &mut Mapper) {
        let mine = std::mem::replace(&mut self.look, s.look.clone());
        if self.grab != Grab::Nothing || self.touched.is_some_and(|t| t.elapsed() < QUIET) {
            self.look = Look {
                knob: mine.knob,
                fader: mine.fader,
                held: mine.held,
                encoder: mine.encoder,
                adapter: mine.adapter,
                power: mine.power,
                ..s.look.clone()
            };
            return;
        }
        for c in tx6::CONTROLS {
            if let Some(v) = s.place(c) {
                mapper.place(c, v.into());
            }
        }
    }

    /// An input that goes to the unit, from here, the keys or MIDI.
    pub fn note(&mut self, i: &Input) {
        if let Input::Key { index, down: true } = *i {
            let index = usize::from(index);
            if self.latching != Some(index) && self.mouse != Some(index) {
                if let Some(l) = self.latched.get_mut(index) {
                    *l = false;
                }
            }
            self.latching = None;
        }
        tx6::show(&mut self.look, i);
        self.touched = Some(Instant::now());
    }

    /// The key `name` of the computer went down and did `action`, or (`None`) up.
    pub fn key(&mut self, name: &str, action: Option<Action>) {
        self.held.retain(|h| h.name != name);
        if let Some(action @ (Action::Encoder { .. } | Action::Knob { .. })) = action {
            self.held.push(Held {
                name: name.into(),
                action,
                since: Instant::now(),
                done: 0,
            });
        }
    }

    /// Every held key and button is let go; the inputs that say so.
    pub fn let_go(&mut self) -> Vec<Input> {
        self.held.clear();
        let latched = std::mem::take(&mut self.latched);
        (0..BUTTONS)
            .filter(|&i| latched[i])
            .map(|i| button(i, false))
            .collect()
    }

    /// What the held keys have done by now.
    fn go_on(&mut self, now: Instant, mapper: &mut Mapper) -> Vec<Input> {
        let mut out = Vec::new();
        for h in &mut self.held {
            let t = now.saturating_duration_since(h.since).as_secs_f32();
            let (to, sign) = match h.action {
                Action::Encoder { delta, .. } => ((t - TURN_AFTER) / TURN_EVERY, delta.signum()),
                Action::Knob { step, .. } => {
                    ((t - FADER_AFTER) * 255.0 / FADER_TIME, step.signum() as i16)
                }
                _ => continue,
            };
            let n = (to.max(0.0) as i32 - h.done).max(0);
            if n == 0 {
                continue;
            }
            h.done += n;
            out.extend(match h.action {
                Action::Encoder { index, .. } => Some(Input::Ctl {
                    index,
                    value: (n as i16 * sign) as u16,
                }),
                Action::Knob { index, .. } => {
                    let is = i32::from(mapper.knob(index).unwrap_or(0));
                    mapper.set_control(index, is + n * i32::from(sign))
                }
                _ => None,
            });
        }
        out
    }

    fn face(&mut self, finish: Finish) -> &mut Face {
        if self.face.as_ref().is_none_or(|f| f.0 != finish) {
            self.face = Some((finish, Face::new(finish)));
        }
        &mut self.face.as_mut().expect("made above").1
    }

    /// Where the unit goes in `room`: as large as it fits, on whole pixels.
    fn fit(&mut self, room: Rect, density: f32, finish: Finish) -> Rect {
        let face = self.face(finish);
        let v = face.view();
        let k = (room.width() / v.width()).min(room.height() / v.height());
        let width = (v.width() * k * density).floor().max(1.0);
        let height = face.height(width as u32) as f32;
        let size = vec2(width, height) / density;
        let min = room.center() - size / 2.0;
        let whole = |v: f32| (v * density).round() / density;
        Rect::from_min_size(pos2(whole(min.x), whole(min.y)), size)
    }

    /// Where a control is, the unit being drawn in `rect`.
    fn place(&self, rect: Rect, c: Control) -> Option<Rect> {
        let face = &self.face.as_ref()?.1;
        let v = face.view();
        let k = rect.width() / v.width();
        let at = |x: f32, y: f32| rect.min + vec2(x - v.x0, y - v.y0) * k;
        let b = face.place(c)?;
        Some(Rect::from_min_max(at(b.x0, b.y0), at(b.x1, b.y1)))
    }

    /// A point of the window in the drawing's units.
    fn point(&self, rect: Rect, p: Pos2) -> (f32, f32) {
        let Some((_, face)) = &self.face else {
            return (0.0, 0.0);
        };
        let v = face.view();
        let k = v.width() / rect.width();
        (v.x0 + (p.x - rect.min.x) * k, v.y0 + (p.y - rect.min.y) * k)
    }

    fn hit(&self, rect: Rect, p: Pos2) -> Option<Control> {
        let (x, y) = self.point(rect, p);
        self.face.as_ref()?.1.hit(x, y)
    }

    /// Where a fader stands when its cap is at the pointer; beyond 0 to 255 past its ends.
    fn fader_way(&self, track: usize, rect: Rect, p: Pos2) -> f32 {
        let y = self.point(rect, p).1;
        self.face.as_ref().map_or(0.0, |f| f.1.fader_way(track, y))
    }

    /// Draws the unit in `room` and lets the mouse and the held keys work it. An input that
    /// comes back is not shown yet: the window gives each to [`UnitView::note`] as it sends it.
    pub fn show(&mut self, ui: &mut Ui, room: Rect, s: Shown, mapper: &mut Mapper) -> Done {
        let rect = self.fit(room, ui.ctx().pixels_per_point(), s.finish);
        let resp = ui.interact(rect, ui.scope_id().with("unit"), Sense::click_and_drag());
        let mut done = Done::default();
        if s.editing {
            if resp.clicked() {
                let over = resp.interact_pointer_pos().and_then(|p| self.hit(rect, p));
                done.selected = over.and_then(bind_of);
            }
        } else {
            self.work(ui, &resp, rect, mapper, &mut done.inputs);
        }
        done.inputs.extend(self.go_on(Instant::now(), mapper));
        if !self.held.is_empty() {
            ui.ctx().request_repaint();
        }
        // what was just done is in the picture already
        let mut look = self.look.clone();
        done.inputs.iter().for_each(|i| tx6::show(&mut look, i));
        self.draw(ui, rect, s.finish, &look);
        self.marks(ui, &resp, rect, s.selected);
        if let Some(map) = s.keys {
            self.labels(ui, rect, map);
        }
        done
    }

    fn draw(&mut self, ui: &Ui, rect: Rect, finish: Finish, look: &Look) {
        let (ctx, now) = (ui.ctx(), ui.input(|i| i.time));
        let width = (rect.width() * ctx.pixels_per_point()).round().max(1.0) as u32;
        if self.asked.0 != width {
            self.asked = (width, now);
        }
        // while the window changes its size the old picture is stretched
        let old = self
            .drawn
            .as_ref()
            .filter(|d| d.width != width && d.finish == finish)
            .map(|d| d.width)
            .filter(|_| now - self.asked.1 < SETTLE);
        if old.is_some() {
            ctx.request_repaint_after_secs(SETTLE as f32);
        }
        let width = old.unwrap_or(width);
        self.face(finish).render(width, look);
        let changed = self.face(finish).changed().to_vec();
        let mut drawn = self.drawn.take();
        // the same again: nothing is drawn, the picture is there
        let picture = self.face(finish).render(width, look);
        let options = TextureOptions::LINEAR;
        match &mut drawn {
            Some(d) if d.width == width && d.finish == finish => {
                for a in changed {
                    let at = [a.x0 as usize, a.y0 as usize];
                    d.texture.set_partial(at, image(picture, a), options);
                }
            }
            d => {
                let all = image(picture, picture.area());
                *d = Some(Drawn {
                    texture: ctx.load_texture("unit", all, options),
                    width,
                    finish,
                });
            }
        }
        if let Some(d) = &drawn {
            let v = self.face(finish).view();
            let k = rect.width() / v.width();
            let min = rect.min + vec2(BODY.0 - v.x0, BODY.1 - v.y0) * k;
            let body = Rect::from_min_size(min, vec2(BODY.2, BODY.3) * k);
            super::face_view::shadow(ui.painter(), body, BODY.4 * k);
            let whole = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            ui.painter()
                .image(d.texture.id(), rect, whole, Color32::WHITE);
        }
        self.drawn = drawn;
    }

    /// A ring round what is latched or selected, and the place of an adapter that is not there.
    fn marks(&self, ui: &Ui, resp: &Response, rect: Rect, selected: Option<Bind>) {
        let p = ui.painter();
        let latched = (0..BUTTONS)
            .filter(|&i| self.latched[i])
            .map(|i| (control_of(Works::Key(i as u8)), 0x00e2_412b));
        let chosen = selected.map(|b| (control_of_bind(b), 0x00ff_d060));
        for (c, colour) in latched.chain(chosen) {
            let Some(r) = c.and_then(|c| self.place(rect, c)) else {
                continue;
            };
            let stroke = Stroke::new(2.0, rgb(colour));
            if (r.width() - r.height()).abs() < 1.0 {
                p.circle_stroke(r.center(), r.width() / 2.0 + 1.0, stroke);
            } else {
                p.rect_stroke(r, 5.0, stroke, StrokeKind::Outside);
            }
        }
        let over = resp.hover_pos().and_then(|p| self.hit(rect, p));
        if over == Some(Control::Main) && !self.look.adapter {
            if let Some(r) = self.place(rect, Control::Main) {
                // below the unit's edge
                let r = r.with_min_y(r.top() + 0.12 * r.height()).shrink(4.0);
                let c = Color32::WHITE;
                p.rect_stroke(r, 4.0, Stroke::new(1.0, c), StrokeKind::Inside);
                let font = FontId::proportional(12.0);
                p.text(r.center(), Align2::CENTER_CENTER, "main", font, c);
            }
        }
    }

    /// The computer's keys on what they work.
    fn labels(&self, ui: &Ui, rect: Rect, map: &KeyMap) {
        let size = (rect.width() / 45.0).clamp(9.0, 14.0);
        for (c, off, words) in labels(map) {
            let Some(r) = self.place(rect, c) else {
                continue;
            };
            let at = r.center() + vec2(off.0 * r.width(), off.1 * r.height()) / 2.0;
            let g = ui.painter().layout_no_wrap(
                words,
                FontId::proportional(size),
                Color32::from_gray(0xf0),
            );
            let least = size * 1.7;
            let tag = Rect::from_center_size(at, vec2((g.size().x + size).max(least), least));
            // the tags of what is at the edge stay in the picture
            let tag = tag.translate(vec2((rect.left() - tag.left()).max(0.0), 0.0));
            ui.painter()
                .rect_filled(tag, size * 0.4, Color32::from_rgb(0x2a, 0x2c, 0x30));
            let to = tag.center() - g.size() / 2.0;
            ui.painter().galley(to, g, Color32::from_gray(0xf0));
        }
    }

    // ---- the mouse ----

    fn work(
        &mut self,
        ui: &Ui,
        resp: &Response,
        rect: Rect,
        mapper: &mut Mapper,
        out: &mut Vec<Input>,
    ) {
        let (pressed, second, down, fine, now) = ui.input(|i| {
            (
                i.pointer.button_pressed(PointerButton::Primary),
                i.pointer.button_pressed(PointerButton::Secondary),
                i.pointer.button_down(PointerButton::Primary),
                i.modifiers.shift,
                i.time,
            )
        });
        let on = resp.is_pointer_button_down_on() || resp.clicked();
        let Some(pos) = resp.interact_pointer_pos().or(resp.hover_pos()) else {
            if !down {
                self.release(out);
            }
            return;
        };
        let over = self.hit(rect, pos);
        if second && resp.contains_pointer() {
            let i = match over {
                Some(Control::Button(i)) => Some(i),
                Some(Control::Encoder) => Some(usize::from(tx6::ENCODER)),
                _ => None,
            };
            if let Some(i) = i {
                self.latched[i] = !self.latched[i];
                self.latching = Some(i).filter(|i| self.latched[*i]);
                out.push(button(i, self.latched[i]));
            }
        }
        if pressed && on {
            self.at = pos;
            if let Some(c) = over {
                self.press(c, rect, pos, now, mapper, out);
            }
        }
        self.drag(rect, pos, fine, now, mapper, out);
        self.at = pos;
        if !down {
            self.release(out);
        }
        if resp.double_clicked() {
            if let Some(Works::Moves(i)) = over.filter(|c| is_knob(*c)).map(works) {
                out.extend(mapper.set_control(i, 128));
            }
        }
        if let Grab::Encoder { .. } = self.grab {
            ui.ctx().request_repaint_after_secs(LONG as f32 / 2.0);
        }
        self.scroll(ui, resp, rect, pos, out);
        let icon = match over {
            Some(Control::Knob { .. } | Control::Fader(_)) => CursorIcon::ResizeVertical,
            Some(_) => CursorIcon::PointingHand,
            None => return,
        };
        ui.ctx().set_cursor_icon(icon);
    }

    fn press(
        &mut self,
        c: Control,
        rect: Rect,
        pos: Pos2,
        now: f64,
        mapper: &mut Mapper,
        out: &mut Vec<Input>,
    ) {
        let stands = |m: &Mapper, i: u8| f32::from(m.knob(i).unwrap_or(0));
        self.grab = match (c, works(c)) {
            (Control::Fader(track), Works::Moves(index)) => {
                let to = self.fader_way(track, rect, pos);
                let is = stands(mapper, index);
                // the cap is taken where it was hit; beside it, it comes to the pointer
                let value = if (to - is).abs() < 16.0 { is } else { to };
                out.extend(put(mapper, index, value));
                Grab::Fader { track, value }
            }
            (_, Works::Moves(index)) => Grab::Knob {
                index,
                value: stands(mapper, index),
            },
            (_, Works::Turns) => Grab::Encoder {
                from: pos,
                since: now,
            },
            (_, Works::Key(k)) => {
                let i = usize::from(k);
                if let Some(l) = self.latched.get_mut(i) {
                    *l = false;
                    self.mouse = Some(i);
                }
                out.push(button(i, true));
                Grab::Button
            }
        };
    }

    fn drag(
        &mut self,
        rect: Rect,
        pos: Pos2,
        fine: bool,
        now: f64,
        mapper: &mut Mapper,
        out: &mut Vec<Input>,
    ) {
        let k = if fine { FINE } else { 1.0 };
        let gone = pos - self.at;
        match self.grab {
            Grab::Nothing | Grab::Button => {}
            Grab::Knob { index, value } => {
                let value = (value - gone.y * 255.0 / KNOB_WAY * k).clamp(0.0, 255.0);
                out.extend(put(mapper, index, value));
                self.grab = Grab::Knob { index, value };
            }
            Grab::Fader { track, value } => {
                let way = |p: Pos2| self.fader_way(track, rect, p);
                let value = value + (way(pos) - way(self.at)) * k;
                if gone.y != 0.0 {
                    out.extend(put(mapper, tx6::FADER + track as u8, value));
                }
                self.grab = Grab::Fader { track, value };
            }
            Grab::Encoder { from, since } => {
                if from.distance(pos) > SLACK {
                    self.grab = Grab::Turning { rest: 0.0 };
                } else if now - since >= LONG {
                    self.encoder_down(out);
                    self.grab = Grab::Turning { rest: 0.0 };
                }
            }
            Grab::Turning { rest } => {
                let counts = rest + (gone.x - gone.y) * tx6::STEP_COUNTS as f32 / STEP_WAY * k;
                out.extend(turn(counts));
                self.grab = Grab::Turning {
                    rest: counts.fract(),
                };
            }
        }
    }

    fn encoder_down(&mut self, out: &mut Vec<Input>) {
        let i = usize::from(tx6::ENCODER);
        self.latched[i] = false;
        self.mouse = Some(i);
        out.push(button(i, true));
    }

    fn release(&mut self, out: &mut Vec<Input>) {
        if let Grab::Encoder { .. } = std::mem::take(&mut self.grab) {
            // a click: the platform makes it as long as a finger's
            self.encoder_down(out);
        }
        out.extend(self.mouse.take().map(|i| button(i, false)));
    }

    /// The wheel over the encoder, its ring and all.
    fn scroll(&mut self, ui: &Ui, resp: &Response, rect: Rect, pos: Pos2, out: &mut Vec<Input>) {
        let Some(r) = self.place(rect, Control::Encoder) else {
            return;
        };
        if !resp.contains_pointer() || r.center().distance(pos) > r.width() * 0.75 {
            return;
        }
        let steps: f32 = ui.input(|i| {
            let of = |e: &Event| match e {
                Event::MouseWheel { unit, delta, .. } => {
                    let d = delta.x + delta.y;
                    match unit {
                        egui::MouseWheelUnit::Point => d / STEP_SCROLL,
                        egui::MouseWheelUnit::Line => d,
                        egui::MouseWheelUnit::Page => 4.0 * d,
                    }
                }
                _ => 0.0,
            };
            i.events.iter().map(of).sum()
        });
        let counts = self.wheel + steps * tx6::STEP_COUNTS as f32;
        self.wheel = counts.fract();
        out.extend(turn(counts));
    }
}

fn button(i: usize, down: bool) -> Input {
    Input::Key {
        index: i as u8,
        down,
    }
}

/// The whole counts of `counts`, if there are any.
fn turn(counts: f32) -> Option<Input> {
    let n = counts.trunc() as i16;
    (n != 0).then_some(Input::Ctl {
        index: tx6::TURN_FINE,
        value: n as u16,
    })
}

/// A control put at `value`, unless it stands there.
fn put(mapper: &mut Mapper, index: u8, value: f32) -> Option<Input> {
    let value = value.round().clamp(0.0, 255.0) as i32;
    (mapper.knob(index).map(i32::from) != Some(value))
        .then(|| mapper.set_control(index, value))
        .flatten()
}

fn is_knob(c: Control) -> bool {
    matches!(c, Control::Knob { .. })
}

/// What the key editor binds when a control is clicked: a knob has no keys.
fn bind_of(c: Control) -> Option<Bind> {
    match works(c) {
        Works::Key(k) => Some(Bind::Key(k)),
        Works::Turns => Some(Bind::Key(tx6::ENCODER)),
        Works::Moves(i) if tx6::FADERS.contains(&i) => Some(Bind::Fader {
            track: i - tx6::FADER,
            up: true,
        }),
        Works::Moves(_) => None,
    }
}

fn control_of_bind(b: Bind) -> Option<Control> {
    match b {
        Bind::Key(k) => control_of(Works::Key(k)),
        Bind::Encoder { .. } => Some(Control::Encoder),
        Bind::Fader { track, .. } => Some(Control::Fader(track.into())),
        Bind::Volume { .. } => None,
    }
}

/// What is written on the unit when the keys are shown: on which control, how far from its
/// middle in halves of its size, across and down, and the key.
fn labels(map: &KeyMap) -> Vec<(Control, (f32, f32), String)> {
    let mut all = Vec::new();
    for b in Bind::all(images::Model::Tx6) {
        let off = match b {
            Bind::Fader { up, .. } => (0.0, if up { -0.72 } else { 0.45 }),
            Bind::Encoder { up, .. } => (if up { 0.95 } else { -0.95 }, 1.35),
            _ => (0.0, 0.0),
        };
        let mut names = map.bound(b);
        // the arrows that point the way the encoder goes, before up and down
        names.sort_by_key(|n| !["Left", "Right"].contains(&n.as_str()));
        let first = names.first().map(|n| crate::keymap::host_label(n));
        if let (Some(c), Some(words)) = (control_of_bind(b), first) {
            all.push((c, off, words));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::KeyMap;
    use egui_kittest::Harness;
    use images::Model;

    struct Test {
        view: UnitView,
        mapper: Mapper,
        sent: Vec<Input>,
        editing: bool,
        selected: Option<Bind>,
        fonts: bool,
    }

    fn harness() -> Harness<'static, Test> {
        let t = Test {
            view: UnitView::default(),
            mapper: Mapper::new(KeyMap::default_map(Model::Tx6)),
            sent: Vec::new(),
            editing: false,
            selected: None,
            fonts: false,
        };
        let mut h = Harness::builder()
            .with_size(vec2(300.0, 460.0))
            .build_ui_state(
                |ui, t: &mut Test| {
                    if !std::mem::replace(&mut t.fonts, true) {
                        // they are there from the next frame on
                        return ui.ctx().set_fonts(crate::gui::fonts());
                    }
                    let room = ui.max_rect();
                    let keys = t.mapper.map.clone();
                    let s = Shown {
                        keys: t.editing.then_some(&keys),
                        editing: t.editing,
                        ..Shown::default()
                    };
                    let d = t.view.show(ui, room, s, &mut t.mapper);
                    for i in d.inputs {
                        t.view.note(&i);
                        t.sent.push(i);
                    }
                    t.selected = t.selected.or(d.selected);
                },
                t,
            );
        h.run_ok();
        h
    }

    fn at(h: &mut Harness<'static, Test>, c: Control) -> Pos2 {
        let room = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 460.0));
        let v = &mut h.state_mut().view;
        // the harness's own margin moves the unit a little: its middle is the window's
        let rect = v.fit(room, 1.0, Finish::Silver);
        v.place(rect, c).expect("a control").center()
    }

    fn drag(h: &mut Harness<'static, Test>, from: Pos2, to: Pos2) {
        h.drag_at(from);
        h.step();
        h.hover_at(to);
        h.step();
        h.drop_at(to);
        h.step();
    }

    #[test]
    fn the_mouse_works_every_kind_of_control() {
        let mut h = harness();
        let p = at(&mut h, Control::Button(3));
        drag(&mut h, p, p);
        assert_eq!(h.state().sent, [button(3, true), button(3, false)]);

        h.state_mut().sent.clear();
        let index = tx6::knob(1, 2);
        let p = at(&mut h, Control::Knob { row: 1, track: 2 });
        drag(&mut h, p, p - vec2(0.0, 40.0));
        assert_eq!(h.state().sent, [Input::Ctl { index, value: 179 }]);
        assert_eq!(h.state().view.look.knob[1][2], 179, "shown at once");

        h.state_mut().sent.clear();
        let p = at(&mut h, Control::Fader(0));
        drag(&mut h, p, p);
        let v = h.state().view.look.fader[0];
        assert!((90..=165).contains(&v), "the cap comes to the pointer: {v}");

        h.state_mut().sent.clear();
        let p = at(&mut h, Control::Encoder);
        drag(&mut h, p, p + vec2(18.0, 0.0));
        assert!(h.state().sent.iter().all(|i| matches!(
            i,
            Input::Ctl {
                index: tx6::TURN_FINE,
                ..
            }
        )));

        h.state_mut().sent.clear();
        drag(&mut h, p, p);
        let e = usize::from(tx6::ENCODER);
        assert_eq!(h.state().sent, [button(e, true), button(e, false)]);
    }

    #[test]
    fn a_right_click_holds_a_button_until_the_next_or_its_key() {
        let mut h = harness();
        let p = at(&mut h, Control::Button(8));
        let right = |h: &mut Harness<'static, Test>| {
            for pressed in [true, false] {
                h.hover_at(p);
                h.event(Event::PointerButton {
                    pos: p,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Default::default(),
                });
                h.step();
            }
        };
        right(&mut h);
        assert_eq!(h.state().sent, [button(8, true)]);
        assert!(h.state().view.latched[8] && h.state().view.look.held[8]);
        right(&mut h);
        assert_eq!(h.state().sent[1..], [button(8, false)]);
        assert!(!h.state().view.latched[8]);
        // the computer's key takes it over
        right(&mut h);
        h.state_mut().view.note(&button(8, true));
        assert!(!h.state().view.latched[8]);
    }

    #[test]
    fn in_the_key_editor_a_click_selects() {
        let mut h = harness();
        h.state_mut().editing = true;
        let p = at(&mut h, Control::Fader(4));
        drag(&mut h, p, p);
        assert!(h.state().sent.is_empty());
        let want = Bind::Fader { track: 4, up: true };
        assert_eq!(h.state().selected, Some(want));
    }

    #[test]
    fn the_units_own_word_counts_when_nothing_was_moved_just_now() {
        let mut v = UnitView::default();
        let mut m = Mapper::new(KeyMap::default_map(Model::Tx6));
        let mut s = State::default();
        s.look.fader[2] = 90;
        s.look.display_on = true;
        v.take(&s, &mut m);
        assert_eq!((v.look.fader[2], m.knob(tx6::FADER + 2)), (90, Some(90)));
        v.note(&Input::Ctl {
            index: tx6::FADER + 2,
            value: 200,
        });
        s.look.side = [1, 2, 3];
        v.take(&s, &mut m);
        assert_eq!((v.look.fader[2], v.look.side), (200, [1, 2, 3]));
    }

    #[test]
    fn a_held_key_goes_on_and_stops() {
        let mut v = UnitView::default();
        let mut m = Mapper::new(KeyMap::default_map(Model::Tx6));
        let up = Bind::Fader { track: 1, up: true }.action();
        v.key("W", Some(up));
        let t0 = v.held[0].since;
        let later = |ms| t0 + Duration::from_millis(ms);
        assert!(v.go_on(later(100), &mut m).is_empty(), "a tap is one step");
        v.go_on(later(750), &mut m);
        assert_eq!(m.knob(tx6::FADER + 1), Some(127), "half of the way");
        v.go_on(later(3000), &mut m);
        assert_eq!(m.knob(tx6::FADER + 1), Some(255));
        v.key("W", None);
        v.key(
            "Left",
            Some(Action::Encoder {
                index: 1,
                delta: -1,
            }),
        );
        let t0 = v.held[0].since;
        let turned = v.go_on(t0 + Duration::from_millis(430), &mut m);
        let want = Input::Ctl {
            index: tx6::TURN,
            value: -2i16 as u16,
        };
        assert_eq!(turned, [want]);
    }

    #[test]
    fn every_button_and_fader_shows_its_key() {
        let l = labels(&KeyMap::default_map(Model::Tx6));
        for c in (0..6)
            .map(Control::Button)
            .chain([Control::Main, Control::Power])
        {
            assert!(l.iter().any(|x| x.0 == c), "{c:?}");
        }
        assert_eq!(l.iter().filter(|x| x.0 == Control::Fader(5)).count(), 2);
    }
}
