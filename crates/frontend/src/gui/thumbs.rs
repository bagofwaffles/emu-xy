//! Small pictures of the three devices, for the device menu and the set-up pages: each drawn once
//! per size from the same drawing as the device in the window.

use eframe::egui::{self, vec2, Color32, ColorImage, Rect, TextureHandle, TextureOptions, Ui};
use images::Model;

use crate::face::{self, Canvas, FaceState};
use crate::platform::LEDS;
use crate::tx6::Finish;

/// How wide a device is for its height.
pub fn shape(model: Model) -> f32 {
    if model.on_the_board() {
        face::VIEW_W / face::VIEW_H
    } else {
        let (w, h) = super::unit_view::natural();
        w / h
    }
}

/// The largest place in `room` that has the device's shape, in its middle.
pub fn fit(room: Rect, model: Model) -> Rect {
    let shape = shape(model);
    let w = room.width().min(room.height() * shape);
    Rect::from_center_size(room.center(), vec2(w, w / shape))
}

/// Draw the device as large as fits `room`; `fade`: 1 as it is, less for one that is not there.
pub fn paint(ui: &Ui, room: Rect, model: Model, finish: Finish, fade: f32) {
    let r = fit(room, model);
    let width = (r.width() * ui.ctx().pixels_per_point()).round().max(1.0) as u32;
    let id = egui::Id::unique(("small picture", model.title(), finish as u8, width));
    let have = ui.data(|d| d.get_temp::<TextureHandle>(id));
    let t = have.unwrap_or_else(|| {
        let img = picture(model, finish, width);
        let t = ui
            .ctx()
            .load_texture("small picture", img, TextureOptions::LINEAR);
        ui.data_mut(|d| d.insert_temp(id, t.clone()));
        t
    });
    let uv = Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    ui.painter()
        .image(t.id(), r, uv, Color32::WHITE.gamma_multiply(fade));
}

/// The device `width` pixels wide, off.
fn picture(model: Model, finish: Finish, width: u32) -> ColorImage {
    if !model.on_the_board() {
        let mut face = tx6_face::Face::new(finish);
        return super::unit_view::whole(face.render(width, &Default::default()));
    }
    let k = width as f32 / face::VIEW_W;
    let (w, h) = face::size_at(k);
    let mut px = vec![face::BACKDROP; (w * h) as usize];
    let mut canvas = Canvas { buf: &mut px, w, h };
    let state = FaceState {
        model,
        leds: &[0; LEDS],
        blink_on: false,
        pressed: &[false; LEDS],
        volume: crate::keymap::DEFAULT_VOLUME,
        legend: None,
        selected: None,
    };
    face::draw_once(&mut canvas, 0, 0, k, &state);
    super::face_view::cut_out(w, h, &px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_device_has_a_picture_with_nothing_round_it() {
        for m in [Model::OpXy, Model::Op1Field, Model::Tx6] {
            let p = picture(m, Finish::default(), 120);
            assert_eq!(p.size[0], 120, "{m:?}");
            assert_eq!(p.pixels[0].a(), 0, "{m:?}: its corner is clear");
            let solid = p.pixels.iter().filter(|c| c.a() == 255).count();
            assert!(solid * 2 > p.pixels.len(), "{m:?}: {solid}");
        }
    }

    #[test]
    fn a_picture_keeps_its_shape_in_any_room() {
        let room = Rect::from_min_size(egui::pos2(5.0, 5.0), vec2(78.0, 44.0));
        let wide = fit(room, Model::OpXy);
        assert!((wide.width() - 78.0).abs() < 0.01 && wide.height() < 44.0);
        let tall = fit(room, Model::Tx6);
        assert!((tall.height() - 44.0).abs() < 0.01 && tall.width() < 78.0);
        assert_eq!(tall.center(), room.center());
    }
}
