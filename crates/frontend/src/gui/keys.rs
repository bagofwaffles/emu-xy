//! The Keys tab: what the next computer key is set for, the buttons, and the whole key map in
//! columns, one below the other (`crate::keyedit` has the editor itself).

use eframe::egui::{self, pos2, vec2, Align, CornerRadius, FontId, Layout, Rect, Sense, Ui};

use super::controls::{ring, Push};
use super::panel::{Metric, PanelEvent};
use super::{rgb, semibold, values, RADIUS};
use crate::keyedit::KeysView;
use crate::ui::{palette as pal, PanelButton};

/// A column's least width and the room between two, points at UI scale 1.
const COLUMN: f32 = 210.0;
const APART: f32 = 40.0;

/// Draw it.
pub fn show(ui: &mut Ui, v: &KeysView, out: &mut Vec<PanelEvent>) {
    let m = Metric::of(ui);
    let s = m.s;
    top(ui, v, out);
    ui.add_space(8.0 * s);
    let area = egui::ScrollArea::vertical()
        .id_salt("keys")
        .auto_shrink([false, false]);
    area.show(ui, |ui| {
        let w = ui.available_width();
        let gap = APART * s;
        let n = (((w + gap) / (COLUMN * s + gap)).floor() as usize).max(1);
        let cw = (w - gap * (n - 1) as f32) / n as f32;
        let rows = v.entries.len().div_ceil(n);
        let h = m.row + 6.0 * s;
        let (all, _) = ui.allocate_exact_size(vec2(w, rows as f32 * h), Sense::hover());
        for (i, e) in v.entries.iter().enumerate() {
            let at = vec2((i / rows) as f32 * (cw + gap), (i % rows) as f32 * h);
            // the row's mark goes a little over its ends
            let r = Rect::from_min_size(all.min + at, vec2(cw, h));
            let resp = ui.interact(r, ui.scope_id().with(("bind", i)), Sense::click());
            resp.widget_info(|| {
                let t = format!("{}: {}", e.name, e.keys);
                egui::WidgetInfo::selected(egui::Role::Button, true, e.selected, t)
            });
            let p = ui.painter();
            if resp.hovered() || e.selected {
                let wide = r.expand2(vec2(6.0 * s, 0.0));
                p.rect_filled(wide, CornerRadius::same(RADIUS - 1), rgb(pal::PRESS));
            }
            let (name, keys) = if e.selected {
                (pal::LINK, pal::LINK)
            } else {
                (pal::DIM, pal::TEXT)
            };
            let g = p.layout_no_wrap(e.keys.clone(), values(m.px), rgb(keys));
            let y = r.center().y - g.size().y / 2.0;
            p.galley(pos2(r.right() - g.size().x, y), g, rgb(keys));
            let g = p.layout_no_wrap(e.name.clone(), FontId::proportional(m.px), rgb(name));
            p.galley(pos2(r.left(), y), g, rgb(name));
            ring(ui, &resp);
            if resp.clicked() {
                out.push(PanelEvent::Bind(i));
            }
        }
        ui.add_space(8.0 * s);
        for t in &v.below {
            ui.label(egui::RichText::new(t).color(rgb(pal::DIM)));
        }
    });
}

/// What is selected, and the two buttons at the right where there is room for them.
fn top(ui: &mut Ui, v: &KeysView, out: &mut Vec<PanelEvent>) {
    let m = Metric::of(ui);
    let clear = Push::new("Clear key").enabled(v.selected.is_some());
    let reset = Push::new("Reset to defaults");
    let mut job = egui::text::LayoutJob::default();
    let c = rgb(pal::TEXT);
    let plain = egui::TextFormat::simple(FontId::proportional(m.px), c);
    match &v.selected {
        Some(name) => {
            job.append(name, 0.0, egui::TextFormat::simple(semibold(m.px), c));
            let t = " is selected. Press a computer key for it, or click another key on the \
                     device.";
            job.append(t, 0.0, plain);
        }
        None => job.append(
            "Click a key on the device or in the list, then press the computer key for it.",
            0.0,
            plain,
        ),
    }
    if !v.note.is_empty() {
        let dim = egui::TextFormat::simple(FontId::proportional(m.px), rgb(pal::DIM));
        job.append(&format!("  {}", v.note), 0.0, dim);
    }
    let gap = 8.0 * m.s;
    let buttons = clear.width(ui) + gap + reset.width(ui);
    let beside = ui.available_width() > buttons + 300.0 * m.s;
    let mut both = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.x = gap;
        if ui.add(reset).clicked() {
            out.push(PanelEvent::Button(PanelButton::ResetKeys));
        }
        if ui.add(clear).clicked() {
            out.push(PanelEvent::Button(PanelButton::ClearKey));
        }
    };
    if beside {
        ui.horizontal(|ui| {
            let w = ui.available_width() - buttons - 20.0 * m.s;
            ui.scope(|ui| {
                ui.set_width(w);
                ui.add(egui::Label::new(job).wrap());
            });
            ui.with_layout(Layout::right_to_left(Align::Center), &mut both);
        });
    } else {
        ui.add(egui::Label::new(job).wrap());
        ui.add_space(6.0 * m.s);
        ui.horizontal(|ui| {
            let r = Rect::from_min_size(ui.cursor().min, vec2(buttons, super::BUTTON_H * m.s));
            let mut u = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(r)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            both(&mut u);
            ui.advance_cursor_after_rect(r);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyedit::KeyEditor;
    use crate::keymap::{Bind, KeyMap};
    use egui_kittest::{kittest::Queryable, Harness};
    use images::Model;

    #[test]
    fn a_click_on_an_entry_selects_it_and_the_buttons_ask() {
        for (model, w) in [
            (Model::OpXy, 1200.0),
            (Model::Op1Field, 700.0),
            (Model::Tx6, 400.0),
        ] {
            let mut e = KeyEditor {
                model,
                ..KeyEditor::default()
            };
            e.set_on(true);
            let map = KeyMap::default_map(model);
            let all = Bind::all(model);
            e.select(all[1]);
            let view = e.view(&map, "~/keymap.txt");
            assert_eq!(view.entries.len(), all.len());
            let mut h = Harness::builder()
                .with_size(vec2(w, 600.0))
                .with_context_setup(|ctx| {
                    ctx.set_fonts(crate::gui::fonts());
                    crate::gui::style(ctx, 1);
                })
                .build_ui_state(
                    |ui, (v, out): &mut (KeysView, Vec<PanelEvent>)| show(ui, v, out),
                    (view, Vec::new()),
                );
            h.run();
            let last = h.state().0.entries.last().cloned().expect("entries");
            for l in [
                format!("{}: {}", last.name, last.keys),
                "Clear key".into(),
                "Reset to defaults".into(),
            ] {
                let n = h.get_by_label(&l);
                n.scroll_to_me();
                h.run();
                h.get_by_label(&l).click();
                h.run();
            }
            assert_eq!(
                h.state().1,
                [
                    PanelEvent::Bind(all.len() - 1),
                    PanelEvent::Button(PanelButton::ClearKey),
                    PanelEvent::Button(PanelButton::ResetKeys),
                ],
                "{model:?}"
            );
        }
    }
}
