//! The file browser's questions, one at a time over the window: Enter answers with the first
//! button (not for the reset, which wants a click), Escape or a click beside it cancels.

use std::collections::BTreeSet;

use eframe::egui::{self, Align, Key, Layout, RichText, Ui};
use images::card::{self, Kind, Volume};

use super::actions::COMPUTER;
use super::plan::{inside, Choice, Clash, Plan, Verb};
use super::{
    count, date_text, folder_name, icons, page, place_name, unit_path, Entry, StorageView, PLACES,
};
use crate::gui::rgb;
use crate::storage::{size_text, StorageCommand};
use crate::ui::palette as pal;

#[derive(Clone, Debug)]
pub(super) enum Ask {
    /// The first change: that it stops the unit.
    Stop(StorageCommand),
    Delete(Vec<Entry>),
    Reset,
    /// A name that is taken.
    Clash {
        plan: Plan,
        clash: Clash,
        all: bool,
    },
    /// The folder to move to, and the folders open in the tree.
    Move {
        entries: Vec<Entry>,
        to: Entry,
        open: BTreeSet<Entry>,
    },
    Info(Entry),
}

impl Ask {
    /// The question where to move `entries`, `from` (the folder shown) chosen and in view.
    pub fn move_to(entries: Vec<Entry>, from: Entry) -> Ask {
        let mut open: BTreeSet<Entry> = PLACES.iter().map(|v| (*v, String::new())).collect();
        let mut dir = from.1.as_str();
        while !dir.is_empty() {
            open.insert((from.0, dir.to_string()));
            dir = card::split_path(dir).0;
        }
        Ask::Move {
            entries,
            to: from,
            open,
        }
    }
}

const STOPS: &str = "The device stops now, and stays stopped until you press Restart, so you can \
                     make as many changes as you like first. Anything the device has not saved \
                     yet is lost.";

/// `“kick.wav”`, or `3 items`.
fn what(entries: &[Entry]) -> String {
    match entries {
        [e] => folder_name(e),
        l => count(l.len(), "item", "items"),
    }
}

/// What was answered.
enum Answer {
    Cancel,
    Run(StorageCommand),
    Follow(Plan),
    Move(Vec<Entry>, Entry),
}

pub(super) fn show(ui: &Ui, v: &mut StorageView) {
    let Some(mut ask) = v.ask.take() else { return };
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    if v.asked_at == u64::MAX {
        // the Enter that led here is not an answer
        v.asked_at = frame;
        ctx.request_repaint();
    }
    let enter = v.asked_at < frame && ctx.input(|i| i.key_pressed(Key::Enter));
    let s = page::scale(ui);
    let mut r = egui::Modal::new(egui::Id::unique("storage-ask")).show(&ctx, |ui| {
        ui.set_width(380.0 * s);
        ui.spacing_mut().item_spacing.y = 6.0 * s;
        match &mut ask {
            Ask::Stop(c) => {
                ui.heading("The device will stop");
                text(ui, STOPS);
                buttons(ui, enter, "Continue", true).map(|ok| {
                    if ok {
                        Answer::Run(c.clone())
                    } else {
                        Answer::Cancel
                    }
                })
            }
            Ask::Delete(entries) => delete(ui, v, entries, enter),
            Ask::Reset => {
                ui.heading("Reset the storage to factory?");
                text(
                    ui,
                    "Both places go back to how the device came: every project, sample, preset and \
                     setting saved on it since, and every file added to it here, is gone from it. \
                     One copy of the storage as it is now stays beside the storage file, until a \
                     later change replaces it.",
                );
                grey(
                    ui,
                    &format!("To keep something, cancel and use Save to {COMPUTER} first."),
                );
                if !v.changed() {
                    grey(ui, "The device stops until you restart it.");
                }
                buttons(ui, false, "Reset to factory", true).map(|ok| {
                    if ok {
                        Answer::Run(StorageCommand::Reset)
                    } else {
                        Answer::Cancel
                    }
                })
            }
            Ask::Clash { plan, clash, all } => taken(ui, plan, clash, all, enter),
            Ask::Move { entries, to, open } => move_to(ui, v, entries, to, open, enter),
            Ask::Info(e) => {
                info(ui, v, e);
                let close = ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.button("Close").clicked()
                });
                (close.inner || enter).then_some(Answer::Cancel)
            }
        }
    });
    let answer = r
        .inner
        .take()
        .or_else(|| r.should_close().then_some(Answer::Cancel));
    match answer {
        None => v.ask = Some(ask),
        Some(Answer::Cancel) => {}
        Some(Answer::Run(c)) => v.run(c),
        Some(Answer::Follow(p)) => v.follow(p),
        Some(Answer::Move(entries, to)) => v.move_into(&entries, to),
    }
}

fn text(ui: &mut Ui, t: &str) {
    ui.add(egui::Label::new(t).wrap());
}

fn grey(ui: &mut Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(rgb(pal::DIM))).wrap());
}

/// Cancel and `ok`, at the right; whether `ok` was pressed (`enter` presses it too).
fn buttons(ui: &mut Ui, enter: bool, ok: &str, can: bool) -> Option<bool> {
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        let yes = ui
            .add_enabled(can, egui::Button::new(RichText::new(ok).strong()))
            .clicked();
        let no = ui.button("Cancel").clicked();
        if yes || (enter && can) {
            Some(true)
        } else {
            no.then_some(false)
        }
    })
    .inner
}

fn delete(ui: &mut Ui, v: &StorageView, entries: &[Entry], enter: bool) -> Option<Answer> {
    ui.heading(format!("Delete {}?", what(entries)));
    if entries.len() > 1 {
        let mut names: Vec<String> = entries
            .iter()
            .take(6)
            .map(|e| card::split_path(&e.1).1.to_string())
            .collect();
        if let more @ 1.. = entries.len() - names.len() {
            names.push(format!("and {more} more"));
        }
        text(ui, &names.join(", "));
    }
    // files inside the folders, which the names don't show
    let (mut folders, mut files, mut bytes) = (0, 0, 0);
    for (vol, p) in entries {
        if let Some(Ok(t)) = v.trees.get(vol) {
            if let Some(i) = t.find(p) {
                bytes += t.total[i].1;
                if t.nodes[i].kind == Kind::Dir {
                    folders += 1;
                    files += t.total[i].0;
                }
            }
        }
    }
    let mut l = String::new();
    if folders > 0 {
        l = format!(
            "With everything in {}: {}, {}. ",
            if folders == 1 {
                "the folder"
            } else {
                "the folders"
            },
            count(files, "file", "files"),
            size_text(bytes)
        );
    }
    text(ui, &(l + "This can't be undone."));
    if entries.iter().any(|e| e.0 == Volume::Yaffs) {
        ui.add(
            egui::Label::new(
                RichText::new(
                    "The device itself uses these files, and may not start without them.",
                )
                .color(rgb(pal::AMBER)),
            )
            .wrap(),
        );
    }
    if !v.changed() {
        grey(ui, STOPS);
    }
    buttons(ui, enter, "Delete", true).map(|ok| {
        if ok {
            Answer::Run(StorageCommand::Delete {
                items: entries.to_vec(),
            })
        } else {
            Answer::Cancel
        }
    })
}

fn taken(
    ui: &mut Ui,
    plan: &mut Plan,
    clash: &Clash,
    all: &mut bool,
    enter: bool,
) -> Option<Answer> {
    ui.heading(format!("\u{201c}{}\u{201d} is already there", clash.name));
    let kind = |folder| if folder { "folder" } else { "file" };
    let merge = clash.folder && clash.onto_folder;
    let here = folder_name(&plan.to);
    text(
        ui,
        &if merge {
            format!(
                "{here} has a folder of this name. Merge puts the files into it, in the place of \
                 any of the same names."
            )
        } else if clash.can_replace() {
            format!(
                "{here} has a file of this name. Replace deletes that one; Keep both gives the \
                 new one another name."
            )
        } else {
            format!(
                "{here} has a {} of this name, which a {} can't replace.",
                kind(clash.onto_folder),
                kind(clash.folder)
            )
        },
    );
    if clash.more > 0 {
        ui.checkbox(
            all,
            format!(
                "Do the same for {} more",
                count(clash.more, "name", "names")
            ),
        );
    }
    let mut chosen = None;
    let mut cancel = false;
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        let replace = if merge { "Merge" } else { "Replace" };
        // Enter does the one that loses nothing
        if ui.button(RichText::new("Keep both").strong()).clicked() || enter {
            chosen = Some(Choice::KeepBoth);
        }
        if ui
            .add_enabled(clash.can_replace(), egui::Button::new(replace))
            .clicked()
        {
            chosen = Some(Choice::Replace);
        }
        if ui.button("Skip").clicked() {
            chosen = Some(Choice::Skip);
        }
        let stop = match plan.verb {
            Verb::Add => "Add nothing",
            Verb::Move => "Move nothing",
            Verb::Copy => "Copy nothing",
        };
        cancel = ui.button("Cancel").on_hover_text(stop).clicked();
    });
    if let Some(c) = chosen {
        plan.choose(clash, c, *all);
        return Some(Answer::Follow(plan.clone()));
    }
    cancel.then_some(Answer::Cancel)
}

fn move_to(
    ui: &mut Ui,
    v: &StorageView,
    entries: &[Entry],
    to: &mut Entry,
    open: &mut BTreeSet<Entry>,
    enter: bool,
) -> Option<Answer> {
    let s = page::scale(ui);
    ui.heading(format!("Move {} to", what(entries)));
    egui::Frame::new()
        .fill(rgb(pal::GRAPH_BG))
        .inner_margin(4.0 * s)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("storage-move")
                .max_height(230.0 * s)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for vol in PLACES {
                        folder_row(ui, v, entries, to, open, (vol, String::new()), 0);
                    }
                });
        });
    // where it is already is no move
    let stays = entries
        .iter()
        .all(|e| e.0 == to.0 && card::split_path(&e.1).0 == to.1);
    let ok = format!("Move to {}", folder_name(to));
    buttons(ui, enter, &ok, !stays).map(|ok| {
        if ok {
            Answer::Move(entries.to_vec(), to.clone())
        } else {
            Answer::Cancel
        }
    })
}

/// A folder of the tree, and those in it when it is open.
fn folder_row(
    ui: &mut Ui,
    v: &StorageView,
    entries: &[Entry],
    to: &mut Entry,
    open: &mut BTreeSet<Entry>,
    e: Entry,
    depth: usize,
) {
    let Some(Ok(t)) = v.trees.get(&e.0) else {
        return;
    };
    let s = page::scale(ui);
    let mut folders: Vec<usize> = t
        .folder(&e.1)
        .iter()
        .copied()
        .filter(|&i| t.nodes[i].kind == Kind::Dir)
        .collect();
    folders.sort_by(|&a, &b| t.lower[a].cmp(&t.lower[b]));
    // not into itself
    let can = !entries
        .iter()
        .any(|x| x.0 == e.0 && inside(e.0, &x.1, &e.1));
    let name = match card::split_path(&e.1).1 {
        "" => place_name(e.0),
        n => n,
    };
    let is_open = open.contains(&e);
    ui.push_id(("storage-move", unit_path(&e)), |ui| {
        let (rect, r) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 20.0 * s),
            if can {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );
        let label = format!("Move to {name}");
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can, label.clone()));
        let chosen = *to == e;
        page::row_back(ui, rect, chosen, r.hovered() && can);
        let x = rect.left() + (6.0 + 14.0 * depth as f32) * s;
        let mid = rect.center().y;
        let col = rgb(if can { pal::TEXT } else { pal::DIM });
        if !folders.is_empty() && can {
            let at = egui::pos2(x + 4.0 * s, mid);
            let area = egui::Rect::from_center_size(at, egui::vec2(16.0, 18.0) * s);
            let tri = ui.interact(area, ui.scope_id().with("open"), egui::Sense::click());
            let words = format!("{} {name}", if is_open { "Close" } else { "Open" });
            tri.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, words.clone()));
            icons::triangle(ui.painter(), at, 3.5 * s, is_open, rgb(pal::DIM));
            if tri.clicked() && !open.remove(&e) {
                open.insert(e.clone());
            }
        }
        let icon = match (e.1.is_empty(), e.0) {
            (true, Volume::Fat) => icons::Icon::YourFiles,
            (true, Volume::Yaffs) => icons::Icon::SystemFiles,
            _ => icons::Icon::Folder,
        };
        let at = egui::pos2(x + 20.0 * s, mid);
        icons::paint(ui.painter(), icon, at, 13.0 * s, rgb(pal::DIM));
        page::line(
            ui,
            egui::Rect::from_min_max(egui::pos2(x + 32.0 * s, rect.top()), rect.max),
            name,
            col,
        );
        if r.clicked() {
            *to = e.clone();
        }
        if r.double_clicked() && !open.remove(&e) {
            open.insert(e.clone());
        }
    });
    if is_open && can {
        for i in folders {
            let e = (e.0, t.paths[i].clone());
            folder_row(ui, v, entries, to, open, e, depth + 1);
        }
    }
}

fn info(ui: &mut Ui, v: &StorageView, e: &Entry) {
    let Some(Ok(t)) = v.trees.get(&e.0) else {
        ui.heading(place_name(e.0));
        text(ui, "It can't be read now.");
        return;
    };
    let now = v.now();
    let mut rows: Vec<(&str, String)> = Vec::new();
    if let Some(i) = t.find(&e.1) {
        let n = &t.nodes[i];
        ui.heading(&n.name);
        let bytes = |b: u64| {
            if b < 1024 {
                count(b as usize, "byte", "bytes")
            } else {
                format!("{} ({b} bytes)", size_text(b))
            }
        };
        match n.kind {
            Kind::Dir => {
                rows.push(("Kind", "Folder".into()));
                rows.push((
                    "Contents",
                    format!(
                        "{}; {} in all",
                        count(t.kids[i + 1].len(), "item", "items"),
                        count(t.total[i].0, "file", "files")
                    ),
                ));
                rows.push(("Size", bytes(t.total[i].1)));
            }
            Kind::File => {
                rows.push(("Kind", page::kind_name(&n.name).into()));
                rows.push(("Size", bytes(n.size)));
            }
            Kind::Link => rows.push(("Kind", "Link".into())),
        }
        rows.push(("In", page::where_text(e.0, card::split_path(&e.1).0)));
        let when = match date_text(n.mtime, now) {
            d if d == "–" => "Not known".into(),
            _ => format!("{} UTC", card::utc_text(n.mtime)),
        };
        rows.push(("Modified", when));
        rows.push(("Path on the device", unit_path(e)));
    } else {
        ui.heading(place_name(e.0));
        text(
            ui,
            match e.0 {
                Volume::Fat => "Samples, projects and presets: what you make and add.",
                Volume::Yaffs => {
                    "The device's own sounds, settings and logs. Changes here can stop it from \
                     starting."
                }
            },
        );
        rows.push(("Free", size_text(t.free)));
        rows.push(("Used", size_text(t.used)));
        let files = t.nodes.iter().filter(|n| n.kind != Kind::Dir).count();
        rows.push((
            "Contents",
            format!(
                "{} in {}",
                count(files, "file", "files"),
                count(t.nodes.len() - files, "folder", "folders")
            ),
        ));
        rows.push(("Path on the device", unit_path(e)));
    }
    egui::Grid::new("storage-info")
        .num_columns(2)
        .spacing(egui::vec2(12.0, 4.0))
        .show(ui, |ui| {
            for (k, t) in rows {
                ui.label(RichText::new(k).color(rgb(pal::DIM)));
                ui.add(egui::Label::new(t).wrap());
                ui.end_row();
            }
        });
}
