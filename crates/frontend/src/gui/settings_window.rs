//! The Settings window: a window of its own beside the main one, drawn only when something in it
//! changes, so that it takes nothing from the device's pictures. The main window gives it what it
//! shows and takes what was clicked ([`SettingsWindow::frame`]); its keys are its own, and never
//! the device's.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, Key, Rect, Vec2, ViewportBuilder, ViewportCommand, ViewportId};

use super::settings::{self, SettingsEvent, SettingsView, Shortcuts};

/// Its size as it opens and the least it gets, points at UI scale 1.
const SIZE: Vec2 = vec2(800.0, 570.0);
const LEAST: Vec2 = vec2(480.0, 320.0);
/// How often what it shows is looked at again.
const LOOK: Duration = Duration::from_millis(250);

/// The window's name for egui.
pub fn id() -> ViewportId {
    ViewportId::from_hash_of("settings")
}

/// What the two windows share.
#[derive(Default)]
struct Shared {
    view: Option<(SettingsView, Shortcuts)>,
    events: Vec<SettingsEvent>,
    closed: bool,
    /// A field or a button had the keyboard after the last pass.
    focused: bool,
}

/// The window, open or not.
#[derive(Default)]
pub struct SettingsWindow {
    open: bool,
    /// Where it opens, once the main window has said where it is.
    at: Option<Rect>,
    given: Option<Instant>,
    shared: Arc<Mutex<Shared>>,
}

impl SettingsWindow {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open it, or bring it to the front.
    pub fn open(&mut self, ctx: &egui::Context) {
        if self.open {
            ctx.send_viewport_cmd_to(id(), ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(id(), ViewportCommand::Focus);
        } else {
            *self = SettingsWindow {
                open: true,
                at: ctx.input(|i| i.viewport().outer_rect),
                ..SettingsWindow::default()
            };
        }
        ctx.request_repaint();
    }

    pub fn close(&mut self, ctx: &egui::Context) {
        self.open = false;
        ctx.request_repaint();
    }

    /// What it shows is another: it is given at the next frame.
    pub fn refresh(&mut self) {
        self.given = None;
    }

    /// Whether [`SettingsWindow::frame`] is to be given what it shows.
    pub fn wants_view(&self) -> bool {
        self.open && self.given.is_none_or(|t| t.elapsed() >= LOOK)
    }

    /// In every frame of the main window: keep it there while it is open, and take what was
    /// clicked in it. `scale`: the text size.
    pub fn frame(
        &mut self,
        ctx: &egui::Context,
        view: Option<(SettingsView, Shortcuts)>,
        scale: u32,
    ) -> Vec<SettingsEvent> {
        if !self.open {
            return Vec::new();
        }
        let Ok(mut s) = self.shared.lock() else {
            return Vec::new();
        };
        if std::mem::take(&mut s.closed) {
            self.open = false;
            s.view = None;
            return std::mem::take(&mut s.events);
        }
        if view.is_some() {
            s.view = view;
            self.given = Some(Instant::now());
            ctx.request_repaint_of(id());
        }
        let events = std::mem::take(&mut s.events);
        drop(s);
        ctx.request_repaint_after(LOOK);
        let k = scale.max(1) as f32;
        let monitor = ctx.input(|i| i.viewport().monitor_size);
        let size = match monitor {
            Some(m) if m.x > 100.0 && m.y > 100.0 => (SIZE * k).min(m - vec2(16.0, 96.0)),
            _ => SIZE * k,
        };
        let mut b = ViewportBuilder::default()
            .with_title("Settings")
            .with_inner_size(size)
            .with_min_inner_size(LEAST.min(size))
            .with_maximize_button(false)
            .with_minimize_button(false)
            .with_drag_and_drop(false);
        if let Some(r) = self.at {
            // over the main window, a little under its top
            let x = (r.center().x - size.x / 2.0).max(0.0);
            b = b.with_position([x, r.top() + 60.0]);
        }
        let shared = self.shared.clone();
        ctx.show_viewport_deferred(id(), b, move |ui, _| draw(ui, &shared));
        events
    }
}

fn draw(ui: &mut egui::Ui, shared: &Mutex<Shared>) {
    let ctx = ui.ctx().clone();
    super::follow(&ctx);
    let Ok(mut s) = shared.lock() else { return };
    let closes = ctx.input(|i| {
        let w = i.modifiers.command && i.key_pressed(Key::W);
        i.viewport().close_requested() || w
    });
    // Escape leaves a field or a list first
    let escape =
        ctx.input(|i| i.key_pressed(Key::Escape)) && !s.focused && !egui::Popup::is_any_open(&ctx);
    let mut out = Vec::new();
    if let Some((v, keys)) = &s.view {
        settings::show(ui, v, keys, &mut out);
    }
    s.focused = ctx.memory(|m| m.focused()).is_some();
    if closes || escape {
        s.closed = true;
    }
    if s.closed || !out.is_empty() {
        s.events.extend(out);
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}
