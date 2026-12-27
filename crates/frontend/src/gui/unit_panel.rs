//! What is plugged into the TX-6, at the top of the side panel's Monitors tab: which output is
//! heard, what is at each input, the USB-C socket, the battery, and the drawing's finish.

use std::path::PathBuf;

use eframe::egui::{self, RichText, Ui};

use super::rgb;
use crate::platform::Input;
use crate::tx6::source::tone_hz;
use crate::tx6::{self, Finish, Listen, Plug, Socket, State};
use crate::ui::palette as pal;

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
        Plug::Tone => format!("tone, {:.0} Hz", tone_hz(track)),
        Plug::File => file
            .and_then(|f| f.file_name())
            .map_or("a sound file".into(), |n| n.to_string_lossy().into_owned()),
        p => p.name().into(),
    }
}

/// One of a few: the number of the one that was clicked.
fn choice(ui: &mut Ui, names: &[&str], now: usize) -> Option<usize> {
    let mut chosen = None;
    ui.horizontal(|ui| {
        for (i, n) in names.iter().enumerate() {
            if ui.selectable_label(i == now, *n).clicked() && i != now {
                chosen = Some(i);
            }
        }
    });
    chosen
}

/// Draws it.
pub fn show(ui: &mut Ui, u: &UnitPanel, out: &mut Vec<UnitEvent>) {
    let s = u.state;
    let name = |ui: &mut Ui, t: &str| ui.label(RichText::new(t).color(rgb(pal::GREY))).id;
    ui.label(RichText::new("Connections").strong());
    egui::Grid::new("unit-connections")
        .num_columns(2)
        .spacing([14.0, 6.0])
        .show(ui, |ui| {
            name(ui, "listen to");
            let c = choice(ui, &Listen::ALL.map(Listen::name), s.listen as usize);
            out.extend(c.map(|i| ctl(tx6::LISTEN, i)));
            ui.end_row();
            for track in 0..6 {
                let label = name(ui, &format!("input {}", track + 1));
                let now = plugged(track, s.plugs[track], u.files[track].as_ref());
                egui::ComboBox::from_id_salt(("unit-input", track))
                    .selected_text(now)
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for p in [Plug::Nothing, Plug::Silence, Plug::Tone] {
                            let on = s.plugs[track] == p;
                            if ui.selectable_label(on, plugged(track, p, None)).clicked() {
                                out.push(ctl(tx6::SOURCE + track as u8, p as usize));
                            }
                        }
                        let on = s.plugs[track] == Plug::File;
                        if ui.selectable_label(on, "a sound file…").clicked() {
                            out.push(UnitEvent::PickFile(track));
                        }
                    })
                    .response
                    .labelled_by(label);
                ui.end_row();
            }
            name(ui, "USB-C");
            let c = choice(ui, &Socket::ALL.map(Socket::name), s.socket as usize);
            out.extend(c.map(|i| ctl(tx6::SOCKET, i)));
            ui.end_row();
            let label = name(ui, "battery");
            let mut v = s.battery;
            let r = ui
                .add(egui::Slider::new(&mut v, 0..=100).suffix(" %"))
                .labelled_by(label);
            if r.changed() {
                out.push(ctl(tx6::BATTERY, v.into()));
            }
            ui.end_row();
            name(ui, "finish");
            let now = usize::from(u.finish == Finish::Black);
            let c = choice(ui, &Finish::ALL.map(Finish::name), now);
            out.extend(c.map(|i| UnitEvent::Finish(Finish::ALL[i])));
            ui.end_row();
        });
    ui.separator();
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
        for l in ["cue", "computer", "black", "main"] {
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
        assert_eq!(plugged(1, Plug::Tone, None), "tone, 440 Hz");
        assert_eq!(plugged(1, Plug::File, Some(&f)), "kick.wav");
        assert_eq!(plugged(1, Plug::Nothing, Some(&f)), "nothing");
    }
}
