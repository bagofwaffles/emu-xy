//! What the panel shows while the device cannot start yet: the two steps to its first start,
//! and, folded, what else it can start with ([`crate::bootsrc::Desk::steps`]). At the window's
//! very first start there is no device yet, and they are any of the three's.

use eframe::egui::{self, pos2, vec2, Rect, RichText, Sense, Ui, UiBuilder};

use super::controls::{chevron, chevron_right, ring, tick, Look, Push};
use super::panel::Metric;
use super::settings::{button, path_line, row, start_rows, words, SettingsEvent, SettingsView};
use super::{rgb, semibold};
use crate::bootsrc::{Desk, Line, Source, SourceRow, Step};
use crate::ui::palette as pal;

/// The page's greatest width, points at UI scale 1.
const WIDTH: f32 = 760.0;
/// A step's number.
const NUMBER: f32 = 22.0;

/// The page's title: `first`, no device was chosen yet.
fn title(desk: &Desk, first: bool) -> String {
    if first {
        "Set up your first device".into()
    } else {
        format!("Set up the {}", desk.model().title())
    }
}

/// Draw it; `first`: no device was chosen yet.
pub fn show(ui: &mut Ui, v: &SettingsView, first: bool, out: &mut Vec<SettingsEvent>) {
    let m = Metric::of(ui);
    let s = m.s;
    egui::ScrollArea::vertical()
        .id_salt("set-up")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let r = ui.available_rect_before_wrap();
            let r = r.with_max_x(r.right().min(r.left() + WIDTH * s));
            let mut u = ui.new_child(UiBuilder::new().max_rect(r));
            let t = RichText::new(title(&v.desk, first)).font(semibold(m.px));
            u.label(t.color(rgb(pal::TEXT)));
            start_rows(&u);
            let [one, two] = v.desk.steps(&v.download, &v.import);
            if step(&mut u, 1, &one, !one.done) {
                out.push(SettingsEvent::ImportFirmware);
            }
            if step(&mut u, 2, &two, one.done) {
                out.push(if two.button.0 == "Start" {
                    SettingsEvent::Restart
                } else {
                    SettingsEvent::DownloadAndStart
                });
            }
            others(&mut u, v, out);
            let used = u.min_rect();
            ui.advance_cursor_after_rect(used);
        });
}

/// A step: its number (a tick when it is done), and its button, lit when it is the step to do
/// `now`.
fn step(ui: &mut Ui, n: u8, st: &Step, now: bool) -> bool {
    let m = Metric::of(ui);
    let number = |ui: &Ui, r: Rect| {
        let p = ui.painter();
        let (fill, text) = if now {
            (pal::SEL, pal::ON_SEL)
        } else {
            (pal::PRESS, pal::TEXT)
        };
        let r = Rect::from_center_size(r.center(), vec2(r.width(), r.width()));
        p.circle_filled(r.center(), r.width() / 2.0, rgb(fill));
        if st.done {
            tick(p, r.center(), m.s, rgb(pal::GREEN));
        } else {
            let g = p.layout_no_wrap(n.to_string(), semibold(m.px), rgb(text));
            p.galley(r.center() - g.size() / 2.0, g, rgb(text));
        }
    };
    let mut clicked = false;
    let side = NUMBER * m.s;
    row(
        ui,
        st.title,
        Some((vec2(side, side), &number)),
        |ui| words(ui, st.title, &st.line),
        |ui| {
            let (text, on) = st.button;
            let look = if now && on { Look::Main } else { Look::Plain };
            clicked = ui.add(Push::new(text).look(look).enabled(on)).clicked();
        },
    );
    clicked
}

/// What the device can start with but the one chosen, under a line that opens and closes it.
fn others(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let m = Metric::of(ui);
    let s = m.s;
    let model = v.desk.model();
    let rows = v.desk.sources(&v.download);
    let rows: Vec<&SourceRow> = rows.iter().filter(|r| !r.chosen).collect();
    if rows.is_empty() {
        return;
    }
    ui.add_space(8.0 * s);
    let id = egui::Id::unique("set-up others");
    let open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let text = "Start with something else";
    let font = egui::FontId::proportional(m.px);
    let g = ui
        .painter()
        .layout_no_wrap(text.into(), font, rgb(pal::LINK));
    let size = vec2(16.0 * s + g.size().x, m.row + 8.0 * s);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, text));
    let at = pos2(r.left() + 5.0 * s, r.center().y);
    let point = if open { chevron } else { chevron_right };
    point(ui.painter(), at, s, rgb(pal::LINK));
    let to = pos2(r.left() + 16.0 * s, r.center().y - g.size().y / 2.0);
    ui.painter().galley(to, g, rgb(pal::LINK));
    ring(ui, &resp);
    if resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        ui.data_mut(|d| {
            d.insert_temp(id, !open);
            d.insert_temp(id.with("just"), !open);
        });
    }
    if !open {
        return;
    }
    start_rows(ui);
    let top = ui.cursor().top();
    for x in rows {
        let name = x.source.title();
        row(
            ui,
            name,
            None,
            |ui| {
                let line = match (x.source, &x.file) {
                    // its own download is the step's
                    (Source::WaffleBoot, _) if v.desk.waffle_boot().is_none() => {
                        Line::ok("An open-source bootloader. emu-xy downloads it from GitHub")
                    }
                    _ => x.line.clone(),
                };
                words(ui, name, &line);
                if let Some(p) = &x.file {
                    path_line(ui, p, v.home.as_deref());
                }
            },
            |ui| {
                let file = matches!(x.source, Source::BootloaderFile | Source::FlashDump);
                let use_it = match x.source {
                    Source::WaffleBoot => Some(true),
                    Source::Firmware => Some(x.enabled && x.ready),
                    _ => x.ready.then_some(true),
                };
                if let Some(on) = use_it {
                    if button(ui, "Use", &format!("Use {name}"), on) {
                        out.push(SettingsEvent::Pick(model, x.source));
                    }
                }
                if file
                    && button(
                        ui,
                        "Choose…",
                        &format!("Choose a {}…", name.to_lowercase()),
                        true,
                    )
                {
                    out.push(SettingsEvent::ChooseFile(model, x.source));
                }
            },
        );
    }
    // just opened: all of it in view, as far as the page is high enough
    let just = egui::Id::unique("set-up others").with("just");
    if ui.data_mut(|d| d.remove_temp::<bool>(just)) == Some(true) {
        let all = ui.min_rect().with_min_y(top);
        ui.scroll_to_rect(all, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::settings::tests::{check_places, harness, tmp, view};
    use crate::settings::{Prefs, Settings};
    use crate::setup::Setup;
    use egui_kittest::kittest::{NodeT, Queryable};
    use images::Model::OpXy;

    const LOW: f32 = 260.0;

    fn nothing(name: &str) -> SettingsView {
        let prefs = Prefs::new(Settings::default(), Vec::new(), None);
        let (mode, dir) = (crate::bootsrc::Mode::Setup, Some(tmp(name)));
        SettingsView::new(Desk::new(mode, dir, Setup::default(), prefs, None, None))
    }

    #[test]
    fn the_first_start_asks_for_a_firmware_folder_first() {
        let v = nothing("setup-none");
        assert!(v.desk.nothing_yet());
        let mut h = harness(v, 900.0, 300.0);
        h.state_mut().setup = Some(true);
        h.run();
        h.get_by_label("Set up your first device");
        let start = h.get_by_label("Download and start");
        assert!(start.accesskit_node().is_disabled(), "there is no firmware");
        h.get_by_label("Choose folder…").click();
        h.run();
        assert_eq!(h.state().events, [SettingsEvent::ImportFirmware]);
        // one that was chosen in the menu has its name on it
        h.state_mut().setup = Some(false);
        h.run();
        h.get_by_label("Set up the OP-XY");
    }

    #[test]
    fn with_a_firmware_there_is_only_the_start_left() {
        let mut v = view("setup-start", false, Vec::new());
        v.desk.refresh(None);
        let mut h = harness(v, 900.0, 300.0);
        h.state_mut().setup = Some(false);
        h.run();
        h.get_by_label("Replace…");
        h.get_by_label("Download and start").click();
        h.run();
        // with waffle-boot there, it is only to be started
        h.state_mut().v.desk.refresh(Some("0.9.59".into()));
        h.run();
        h.get_by_label("With waffle-boot 0.9.59");
        h.get_by_label("Start").click();
        h.run();
        assert_eq!(
            h.state().events,
            [SettingsEvent::DownloadAndStart, SettingsEvent::Restart]
        );
        assert!(!h.state().v.desk.first_run());
    }

    #[test]
    fn something_else_to_start_with_is_under_a_line_that_opens() {
        let mut h = harness(view("setup-else", false, Vec::new()), 900.0, LOW);
        h.state_mut().setup = Some(false);
        h.run();
        assert!(h.query_by_label("Use Firmware's own bootloader").is_none());
        h.get_by_label("Start with something else").click();
        h.run();
        // in a page too low for all of it, the last is in view all the same
        let last = h.get_by_label("Choose a flash dump from a device…").rect();
        assert!(last.bottom() <= 8.0 + LOW, "{last:?}");
        h.run();
        h.get_by_label("Choose a flash dump from a device…").click();
        h.run();
        h.get_by_label("Use Firmware's own bootloader").click();
        h.run();
        assert_eq!(
            h.state().events,
            [
                SettingsEvent::ChooseFile(OpXy, Source::FlashDump),
                SettingsEvent::Pick(OpXy, Source::Firmware),
            ]
        );
        h.get_by_label("With the firmware's own bootloader");
        // the one it had is now among the others
        h.get_by_label("Use waffle-boot");
    }

    #[test]
    fn it_fits_every_width() {
        for width in [300.0f32, 440.0, 840.0, 1600.0] {
            let v = view(&format!("setup-fit-{width}"), false, Vec::new());
            let mut h = harness(v, width, 900.0);
            h.state_mut().setup = Some(false);
            h.run();
            h.get_by_label("Start with something else").click();
            h.run();
            assert!(check_places(&h, width, "set-up") > 5);
        }
    }
}
