//! What is plugged into the TX-6, at the top of the panel's Connections tab: which output is
//! heard, what is at each input, the USB-C socket, the battery, and the drawing's finish.

use std::path::PathBuf;

use eframe::egui::{self, Align, Layout, Ui};

use super::controls::segmented;
use super::panel::{self, Metric};
use super::rgb;
use crate::platform::Input;
use crate::tx6::source::tone_hz;
use crate::tx6::{self, Finish, Listen, Plug, Socket, State};
use crate::ui::{capital, palette as pal};

/// What it shows.
pub struct UnitPanel<'a> {
    pub state: &'a State,
    /// The files last chosen for the inputs.
    pub files: &'a [Option<PathBuf>; 6],
    pub finish: Finish,
}

/// What was asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum UnitEvent {
    Input(Input),
    /// A sound file for this track's input, still to be chosen.
    PickFile(usize),
    Finish(Finish),
}

fn ctl(index: u8, value: usize) -> UnitEvent {
    UnitEvent::Input(Input::Ctl {
        index,
        value: value as u16,
    })
}

/// What is at an input, in a word or two.
fn plugged(track: usize, p: Plug, file: Option<&PathBuf>) -> String {
    match p {
        Plug::Tone => format!("Tone, {:.0} Hz", tone_hz(track)),
        Plug::File => file
            .and_then(|f| f.file_name())
            .map_or("A sound file".into(), |n| n.to_string_lossy().into_owned()),
        p => capital(p.name()),
    }
}

/// A line: its name at the left, the control at the right (drawn with the name's id, which
/// labels it).
fn line(ui: &mut Ui, name: &str, control: impl FnOnce(&mut Ui, egui::Id)) {
    let s = Metric::of(ui).s;
    let size = egui::vec2(ui.available_width(), (super::BUTTON_H + 8.0) * s);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_size(size);
        let id = ui.label(name).id;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| control(ui, id));
    });
}

/// One of a few: the number of the one that was clicked, unless it is the one it was.
fn choice(ui: &mut Ui, name: &str, names: &[String], now: usize) -> Option<usize> {
    let options: Vec<(usize, &str)> = names.iter().map(String::as_str).enumerate().collect();
    segmented(ui, name, &options, Some(&now), true).filter(|i| *i != now)
}

/// Draws it.
pub fn show(ui: &mut Ui, u: &UnitPanel, out: &mut Vec<UnitEvent>) {
    let s = u.state;
    let m = Metric::of(ui).s;
    panel::title(ui, "Connections");
    let names = Listen::ALL.map(|l| capital(l.name()));
    line(ui, "Listen to", |ui, _| {
        let c = choice(ui, "Listen to", &names, s.listen as usize);
        out.extend(c.map(|i| ctl(tx6::LISTEN, i)));
    });
    for track in 0..6 {
        line(ui, &format!("Input {}", track + 1), |ui, label| {
            let now = plugged(track, s.plugs[track], u.files[track].as_ref());
            egui::ComboBox::from_id_salt(("unit-input", track))
                .selected_text(now)
                .icon(super::controls::list_arrow)
                .width(190.0 * m)
                .truncate()
                .show_ui(ui, |ui| {
                    for p in [Plug::Nothing, Plug::Silence, Plug::Tone] {
                        let on = s.plugs[track] == p;
                        if ui.selectable_label(on, plugged(track, p, None)).clicked() {
                            out.push(ctl(tx6::SOURCE + track as u8, p as usize));
                        }
                    }
                    let on = s.plugs[track] == Plug::File;
                    if ui.selectable_label(on, "A sound file…").clicked() {
                        out.push(UnitEvent::PickFile(track));
                    }
                })
                .response
                .labelled_by(label);
        });
    }
    let names = Socket::ALL.map(|s| match s {
        Socket::Empty => "Nothing".to_string(),
        s => capital(s.name()),
    });
    line(ui, "USB-C", |ui, _| {
        let c = choice(ui, "USB-C", &names, s.socket as usize);
        out.extend(c.map(|i| ctl(tx6::SOCKET, i)));
    });
    line(ui, "Battery", |ui, label| {
        let mut v = s.battery;
        let (px, c) = (Metric::of(ui).px, rgb(pal::TEXT));
        super::controls::slot(ui, &format!("{v} %"), "100 %", px, c);
        ui.spacing_mut().slider_width = 150.0 * m;
        // the rest of its way, which is as white as the panel otherwise
        ui.visuals_mut().widgets.inactive.bg_fill = rgb(pal::TRACK);
        let r = ui
            .add(egui::Slider::new(&mut v, 0..=100).show_value(false))
            .labelled_by(label);
        if r.changed() {
            out.push(ctl(tx6::BATTERY, v.into()));
        }
    });
    let names = Finish::ALL.map(|f| capital(f.name()));
    line(ui, "Finish", |ui, _| {
        let now = usize::from(u.finish == Finish::Black);
        let c = choice(ui, "Finish", &names, now);
        out.extend(c.map(|i| UnitEvent::Finish(Finish::ALL[i])));
    });
    ui.add_space(18.0 * m);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    #[test]
    fn each_choice_asks_for_its_input() {
        let mut h = Harness::builder().build_ui_state(
            |ui, (fonts, out): &mut (bool, Vec<UnitEvent>)| {
                if !std::mem::replace(fonts, true) {
                    // they are there from the next frame on
                    return ui.ctx().set_fonts(crate::gui::fonts());
                }
                let u = UnitPanel {
                    state: &State::default(),
                    files: &Default::default(),
                    finish: Finish::Silver,
                };
                show(ui, &u, out);
            },
            (false, Vec::new()),
        );
        h.run();
        for l in [
            "Listen to: Cue",
            "USB-C: Computer",
            "Finish: Black",
            "Listen to: Main",
        ] {
            h.get_by_label(l).click();
            h.run();
        }
        let want = [
            ctl(tx6::LISTEN, 2),
            ctl(tx6::SOCKET, 2),
            UnitEvent::Finish(Finish::Black),
        ];
        assert_eq!(h.state().1, want, "what is chosen already asks for nothing");
    }

    #[test]
    fn an_input_says_what_is_there() {
        let f = PathBuf::from("/a/kick.wav");
        assert_eq!(plugged(1, Plug::Tone, None), "Tone, 440 Hz");
        assert_eq!(plugged(1, Plug::File, Some(&f)), "kick.wav");
        assert_eq!(plugged(1, Plug::Nothing, Some(&f)), "Nothing");
    }
}
