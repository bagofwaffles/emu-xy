//! The file browser's page, drawn: the bar of waiting changes, the places, the path and the
//! search, the toolbar, the list and the line under it.

use eframe::egui::{
    self, pos2, vec2, Align, Color32, Key, Layout, Rect, Response, RichText, Sense, Ui,
};
use images::card::{self, Kind, Volume};

use super::actions::{self, Action, Facts};
use super::icons::{self, Icon};
use super::{
    count, date_text, dialogs, folder_name, place_name, Entry, Sort, StorageEvent, StorageView,
    PLACES,
};
use crate::gui::rgb;
use crate::storage::size_text;
use crate::ui::palette as pal;

/// The interface's scale: the style's text against its size at 1x.
pub(super) fn scale(ui: &Ui) -> f32 {
    egui::TextStyle::Body.resolve(ui.style()).size / 11.5
}

/// Rows being dragged.
#[derive(Clone, Debug)]
struct Dragged(Vec<Entry>);

/// The tab.
pub fn show(ui: &mut Ui, v: &mut StorageView, out: &mut Vec<StorageEvent>) {
    let area = ui.max_rect();
    keyboard(ui, v, area);
    v.keys(ui.ctx());
    let s = scale(ui);
    bars(ui, v, s);
    if ui.available_width() < 560.0 * s {
        ui.horizontal(|ui| {
            let w = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            for vol in PLACES {
                place(ui, v, vol, w, s);
            }
        });
        ui.add_space(3.0 * s);
        browser(ui, v, s);
    } else {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(170.0 * s);
                for vol in PLACES {
                    place(ui, v, vol, 170.0 * s, s);
                    ui.add_space(3.0 * s);
                }
                stored(ui, v, s);
            });
            ui.add_space(4.0 * s);
            ui.vertical(|ui| browser(ui, v, s));
        });
    }
    ghost(ui);
    dialogs::show(ui, v);
    out.append(&mut v.outbox);
}

/// Whose the keyboard is: a press in the tab makes it the browser's, one elsewhere in the
/// window gives it back (one in a menu or a dialog changes nothing).
fn keyboard(ui: &Ui, v: &mut StorageView, area: Rect) {
    let pressed = ui.input(|i| {
        i.pointer
            .any_pressed()
            .then(|| i.pointer.interact_pos())
            .flatten()
    });
    if let Some(p) = pressed {
        if ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()) {
            v.focused = area.contains(p);
        }
    }
}

/// What waits for the restart, and why the last change failed.
fn bars(ui: &mut Ui, v: &mut StorageView, s: f32) {
    let saving = v.saving.is_some_and(|t| t.elapsed() < super::SAVING_MAX);
    if saving {
        // to see the end of it
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(200));
    }
    if v.changed() || saving {
        let what = if v.reset_waits() {
            "The storage was reset to factory.".to_string()
        } else {
            match v.changes {
                0 if saving => "Saving the change…".into(),
                0 => "Changes saved.".into(),
                n => format!("{} saved.", count(n as usize, "change", "changes")),
            }
        };
        let text = if v.changed() {
            format!("{what} The unit is stopped until you restart it.")
        } else {
            what
        };
        bar(ui, s, pal::AMBER, |ui| {
            if ui
                .add_enabled(v.changed(), egui::Button::new("Restart unit"))
                .on_hover_text(
                    "Start the unit on the changed storage, as after turning it off and on",
                )
                .clicked()
            {
                v.outbox.push(StorageEvent::Restart);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(text).color(rgb(pal::WHITE))).truncate());
            });
        });
    }
    if let Some(e) = v.error.clone() {
        bar(ui, s, pal::RED, |ui| {
            if ui.button("Dismiss").clicked() {
                v.error = None;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("Nothing was changed: {e}")).color(rgb(pal::WHITE)),
                    )
                    .truncate(),
                )
                .on_hover_text(e);
            });
        });
    }
}

/// A strip across the page with a coloured edge, filled from the right.
fn bar(ui: &mut Ui, s: f32, edge: u32, add: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 25.0 * s), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, rgb(pal::TITLE_BG));
    let mut e = rect;
    e.set_width(3.0 * s);
    ui.painter().rect_filled(e, 0.0, rgb(edge));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(10.0 * s, 2.0 * s)))
            .layout(Layout::right_to_left(Align::Center)),
        add,
    );
    ui.add_space(4.0 * s);
}

/// One of the two places.
fn place(ui: &mut Ui, v: &mut StorageView, vol: Volume, w: f32, s: f32) {
    let (rect, r) = ui.allocate_exact_size(vec2(w, 38.0 * s), Sense::click());
    let name = place_name(vol);
    let on = v.place() == vol;
    let hold = drop_here(ui, v, &r, &(vol, String::new()));
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    if on || r.hovered() {
        let bg = if on { pal::TITLE_BG } else { pal::GROUP_BG };
        ui.painter().rect_filled(rect, 3.0, rgb(bg));
    }
    outline(ui, rect, hold);
    let (icon, col) = match vol {
        Volume::Fat => (Icon::YourFiles, pal::GRAPH_LINE),
        Volume::Yaffs => (Icon::SystemFiles, pal::GREY),
    };
    let c = pos2(rect.left() + 17.0 * s, rect.center().y);
    icons::paint(ui.painter(), icon, c, 16.0 * s, rgb(col));
    let free = match v.trees.get(&vol) {
        Some(Ok(t)) => format!("{} free", size_text(t.free)),
        Some(Err(_)) => "Can't be read yet".into(),
        None => String::new(),
    };
    let mut l = rect;
    l.min.x += 34.0 * s;
    l.min.y += 3.0 * s;
    l.set_height(17.0 * s);
    line(ui, l, name, rgb(pal::WHITE));
    text_in(
        ui,
        l.translate(vec2(0.0, 15.0 * s)),
        Layout::left_to_right(Align::Center),
        RichText::new(free).small().color(rgb(pal::GREY)),
    );
    if r.clicked() {
        v.go((vol, String::new()));
    }
    let r = r.on_hover_text(match vol {
        Volume::Fat => "Samples, projects and presets: what you make and add",
        Volume::Yaffs => "Used by the unit itself. Changes here can stop it from starting.",
    });
    r.context_menu(|ui| {
        let groups = match vol {
            Volume::Fat => actions::ON_YOUR_FILES,
            Volume::Yaffs => actions::ON_SYSTEM_FILES,
        };
        menu(ui, v, groups, Some(vol));
    });
}

/// Where the storage is kept on the computer.
fn stored(ui: &mut Ui, v: &StorageView, s: f32) {
    let Some((path, there)) = v.listing.as_ref().and_then(|l| l.stored.as_ref()) else {
        return;
    };
    let t = if *there || v.changed() {
        "Kept on this computer between runs"
    } else {
        "As it came: nothing changed yet"
    };
    ui.add_space(2.0 * s);
    ui.horizontal(|ui| {
        ui.add_space(6.0 * s);
        ui.add(egui::Label::new(RichText::new(t).small().color(rgb(pal::GREY))).wrap())
            .on_hover_text(path.display().to_string());
    });
}

/// The right side: path and search, toolbar, list, the line under it.
fn browser(ui: &mut Ui, v: &mut StorageView, s: f32) {
    path_and_search(ui, v, s);
    ui.add_space(3.0 * s);
    let rows = v.rows();
    toolbar(ui, v, rows.len());
    ui.add_space(3.0 * s);
    let foot = 20.0 * s;
    let h = (ui.available_height() - foot).max(60.0 * s);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, rgb(pal::GRAPH_BG));
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink(1.0)), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        list(ui, v, &rows, s);
    });
    let files_over = ui.input(|i| !i.raw.hovered_files.is_empty());
    if v.has_keys() || files_over {
        outline(ui, rect, true);
    }
    if files_over {
        over(ui, v, rect, s);
    }
    footer(ui, v, &rows, s);
}

/// Files are held over the window: where they would go.
fn over(ui: &Ui, v: &StorageView, rect: Rect, s: f32) {
    let t = match v.change_state() {
        Ok(()) => format!("Drop to add to {}", v.here_name()),
        Err(e) => e.to_string(),
    };
    let p = ui.painter();
    p.rect_filled(rect, 2.0, Color32::from_black_alpha(170));
    let font = egui::FontId::proportional(15.0 * s);
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        t,
        font,
        rgb(pal::WHITE),
    );
}

fn path_and_search(ui: &mut Ui, v: &mut StorageView, s: f32) {
    let vol = v.place();
    ui.horizontal(|ui| {
        let search = (ui.available_width() * 0.4).min(190.0 * s);
        let w = ui.available_width() - search - ui.spacing().item_spacing.x;
        ui.allocate_ui_with_layout(
            vec2(w, 20.0 * s),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.x = 5.0 * s;
                // the parts that fit: the last ones, the rest behind the first
                let parts: Vec<&str> = v.dir.split('/').filter(|p| !p.is_empty()).collect();
                let mut crumbs = vec![(place_name(vol).to_string(), String::new())];
                for (i, p) in parts.iter().enumerate() {
                    crumbs.push((p.to_string(), parts[..=i].join("/")));
                }
                let width = |ui: &Ui, t: &str| {
                    let f = egui::TextStyle::Body.resolve(ui.style());
                    let g = ui.painter().layout_no_wrap(t.into(), f, Color32::WHITE);
                    g.size().x + 30.0 * s
                };
                let mut room = w - width(ui, &crumbs[0].0);
                let mut from = crumbs.len();
                while from > 1 && (room - width(ui, &crumbs[from - 1].0) > 0.0) {
                    from -= 1;
                    room -= width(ui, &crumbs[from].0);
                }
                let from = from.min(crumbs.len() - 1);
                let last = crumbs.len() - 1;
                for (i, (name, dir)) in crumbs.into_iter().enumerate() {
                    if i > 0 && i < from {
                        if i == 1 {
                            ui.label(RichText::new("› …").color(rgb(pal::GREY)));
                        }
                        continue;
                    }
                    if i > 0 {
                        ui.label(RichText::new("›").color(rgb(pal::GREY)));
                    }
                    let mut t = RichText::new(&name);
                    if i == last {
                        t = t.strong();
                    }
                    let r = ui.add(egui::Button::new(t).frame(false).truncate());
                    if drop_here(ui, v, &r, &(vol, dir.clone())) {
                        outline(ui, r.rect, true);
                    }
                    if r.clicked() {
                        v.go((vol, dir));
                    }
                }
            },
        );
        let r = ui.add_sized(
            [search, 20.0 * s],
            egui::TextEdit::singleline(&mut v.search)
                .id(egui::Id::unique("storage-search"))
                .hint_text(format!("Search {}", place_name(vol).to_lowercase()))
                .align(egui::Align2::LEFT_CENTER),
        );
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Search"));
        if std::mem::take(&mut v.find) {
            r.request_focus();
        }
        if r.changed() {
            v.selected.clear();
            (v.lead, v.anchor) = (None, None);
        }
        if !v.search.is_empty() {
            let c = Rect::from_center_size(
                pos2(r.rect.right() - 10.0 * s, r.rect.center().y),
                vec2(16.0, 16.0) * s,
            );
            let x = ui.put(c, egui::Button::new("×").frame(false));
            x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Clear search"));
            if x.clicked() {
                v.search.clear();
            }
        }
    });
}

fn toolbar(ui: &mut Ui, v: &mut StorageView, rows: usize) {
    let f = v.facts(None, rows);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        for (i, group) in actions::TOOLBAR.iter().enumerate() {
            if i > 0 {
                ui.add_space(6.0);
            }
            for &a in *group {
                if item(ui, a, &f, &v.here_name(), false).clicked() {
                    v.act(a, None, ui.ctx());
                }
            }
        }
        let more = ui.button("More");
        egui::Popup::menu(&more)
            .id(egui::Id::unique("storage-more"))
            .show(|ui| menu(ui, v, actions::MORE, None));
    });
}

/// A button (or a menu's item, with its shortcut) for `a`, greyed out when it can't be done, with
/// a hover text that says what it does or why it can't.
fn item(ui: &mut Ui, a: Action, f: &Facts, here: &str, in_menu: bool) -> Response {
    let can = a.can(f);
    let mut b = egui::Button::new(a.label()).wrap_mode(egui::TextWrapMode::Extend);
    if in_menu && !a.keys().is_empty() {
        b = b.shortcut_text(a.keys());
    }
    let r = ui.add_enabled(can.is_ok(), b);
    match can {
        Ok(()) if in_menu => r,
        Ok(()) => r.on_hover_text(a.hint(here)),
        Err(why) => r.on_disabled_hover_text(why),
    }
}

fn menu(ui: &mut Ui, v: &mut StorageView, groups: &[&[Action]], place: Option<Volume>) {
    ui.set_min_width(150.0 * scale(ui));
    let f = v.facts(place, v.rows().len());
    let here = v.here_name();
    for (i, group) in groups.iter().enumerate() {
        if i > 0 {
            ui.separator();
        }
        for &a in *group {
            if item(ui, a, &f, &here, true).clicked() {
                v.act(a, place, ui.ctx());
                ui.close();
            }
        }
    }
}

/// The left edges of the folder, size and date columns, from the right edge of a row.
struct Columns {
    folder: Option<f32>,
    size: f32,
    date: Option<f32>,
    /// The right edge.
    right: f32,
}

impl Columns {
    fn of(rect: Rect, searching: bool, s: f32) -> Columns {
        let w = rect.width() / s;
        let date = (w > 330.0).then_some(rect.right() - 112.0 * s);
        let size = date.unwrap_or(rect.right()) - 80.0 * s;
        let folder = (searching && w > 300.0).then(|| rect.left() + (size - rect.left()) * 0.5);
        Columns {
            folder,
            size,
            date,
            right: rect.right(),
        }
    }
}

fn list(ui: &mut Ui, v: &mut StorageView, rows: &[usize], s: f32) {
    let searching = !v.search.trim().is_empty();
    let whole = ui.max_rect();
    // the empty part of the page: under the rows, which are drawn (and so clicked) over it
    let bg = ui.interact(whole, egui::Id::unique("storage-empty"), Sense::click());
    bg.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Files"));
    if bg.clicked() {
        v.selected.clear();
    }
    bg.context_menu(|ui| menu(ui, v, actions::ON_EMPTY, None));
    // the scroll bar's room is left free, so the columns stay put
    // and a row is no wider than an eye follows from its name to its size
    let mut head = whole;
    let most = if searching { 960.0 } else { 700.0 };
    head.set_width((whole.width() - 10.0 * s).min(most * s));
    let cols = Columns::of(head, searching, s);
    if v.tree().is_some() && (!rows.is_empty() || !v.dir.is_empty() || v.naming.is_some()) {
        headings(ui, v, head, &cols, s);
    }
    let back = !searching && !v.dir.is_empty();
    let making = v.naming.as_ref().is_some_and(|n| n.path.is_none());
    let first = usize::from(back) + usize::from(making);
    let h = 20.0 * s;
    let index = |v: &StorageView, p: &str| {
        let t = v.tree()?;
        rows.iter().position(|&i| t.paths[i] == p)
    };
    // where the name being typed is: drawn even when it is scrolled out of view, to keep the
    // keyboard
    let naming = v.naming.as_ref().and_then(|n| match &n.path {
        None => Some(usize::from(back)),
        Some(p) => index(v, p).map(|i| i + first),
    });
    let reveal = if std::mem::take(&mut v.reveal) {
        v.lead
            .as_deref()
            .and_then(|p| index(v, p))
            .map(|i| i + first)
    } else {
        None
    };
    egui::ScrollArea::vertical()
        .id_salt(("storage-list", v.place(), &v.dir))
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, view| {
            let total = first + rows.len();
            ui.set_height(total as f32 * h);
            let top = ui.max_rect().top();
            let left = ui.max_rect().left();
            let at = |i: usize| {
                Rect::from_min_size(pos2(left, top + i as f32 * h), vec2(whole.width(), h))
            };
            if let Some(i) = reveal {
                ui.scroll_to_rect(at(i), None);
            }
            let from = (view.min.y / h).floor().max(0.0) as usize;
            let to = ((view.max.y / h).ceil().max(0.0) as usize).min(total);
            let seen = (from..to).chain(naming.filter(|n| !(from..to).contains(n)));
            for i in seen {
                let mut rect = at(i);
                let back_to = rect;
                rect.max.x = head.max.x;
                if back && i == 0 {
                    back_row(ui, v, back_to, s);
                } else if i < first {
                    row_back(ui, back_to, true, false, false);
                    icon(ui, rect, Icon::Folder, pal::AMBER, s);
                    name_field(ui, v, rect, &cols, s);
                } else {
                    row(ui, v, rows, i - first, back_to, &cols, s);
                }
            }
        });
    if rows.is_empty() && !making {
        let mut r = whole;
        r.min.y += 24.0 * s + first as f32 * h;
        nothing(ui, v, r, searching, s);
    }
}

fn headings(ui: &mut Ui, v: &mut StorageView, rect: Rect, cols: &Columns, s: f32) {
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), 19.0 * s), Sense::hover());
    ui.painter().rect_filled(strip, 0.0, rgb(pal::HEAD));
    let cell = |l: f32, r: f32| Rect::from_min_max(pos2(l, strip.top()), pos2(r, strip.bottom()));
    let name_to = cols.folder.unwrap_or(cols.size);
    let end = cols.date.unwrap_or(rect.right());
    let mut heads = vec![
        (
            Sort::Name,
            "Name",
            cell(rect.left() + 26.0 * s, name_to),
            false,
        ),
        (Sort::Size, "Size", cell(cols.size, end - 8.0 * s), true),
    ];
    if let Some(d) = cols.date {
        heads.push((
            Sort::Date,
            "Modified (UTC)",
            cell(d, rect.right() - 8.0 * s),
            true,
        ));
    }
    for (sort, name, cell, right) in heads {
        let r = ui.interact(cell, ui.scope_id().with(("sort", name)), Sense::click());
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Sort by {name}"))
        });
        let on = v.sort == sort;
        let col = rgb(if on || r.hovered() {
            pal::WHITE
        } else {
            pal::GREY
        });
        let g = ui.painter().layout_no_wrap(
            name.into(),
            egui::TextStyle::Small.resolve(ui.style()),
            col,
        );
        let mark = if on { 11.0 * s } else { 0.0 };
        let x = if right {
            cell.right() - g.size().x - mark
        } else {
            cell.left()
        };
        let end = x + g.size().x + 7.0 * s;
        ui.painter()
            .galley(pos2(x, cell.center().y - g.size().y / 2.0), g, col);
        if on {
            // up for smallest first
            let c = pos2(end, cell.center().y);
            let k = if v.descending { 1.0 } else { -1.0 } * 3.0 * s;
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    c + vec2(-3.0 * s, -k * 0.6),
                    c + vec2(3.0 * s, -k * 0.6),
                    c + vec2(0.0, k * 0.8),
                ],
                col,
                egui::Stroke::NONE,
            ));
        }
        if r.clicked() {
            (v.sort, v.descending) = (sort, on && !v.descending);
        }
    }
    if let Some(f) = cols.folder {
        let font = egui::TextStyle::Small.resolve(ui.style());
        ui.painter().text(
            pos2(f, strip.center().y),
            egui::Align2::LEFT_CENTER,
            "Folder",
            font,
            rgb(pal::GREY),
        );
    }
}

/// The first row in a folder: the way back up.
fn back_row(ui: &mut Ui, v: &mut StorageView, rect: Rect, s: f32) {
    let up = (v.place(), card::split_path(&v.dir).0.to_string());
    let name = match card::split_path(&up.1).1 {
        "" => place_name(up.0),
        n => n,
    };
    let t = format!("Back to {name}");
    let r = ui.interact(rect, ui.scope_id().with("storage-back"), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t.clone()));
    row_back(ui, rect, false, r.hovered(), false);
    outline(ui, rect, drop_here(ui, v, &r, &up));
    icon(ui, rect, Icon::Up, pal::GREY, s);
    let mut l = rect;
    l.min.x += 26.0 * s;
    line(ui, l, &t, rgb(pal::GREY));
    if r.clicked() {
        v.up();
    }
}

fn row(
    ui: &mut Ui,
    v: &mut StorageView,
    rows: &[usize],
    at: usize,
    whole: Rect,
    cols: &Columns,
    s: f32,
) {
    // the columns' part of it
    let mut rect = whole;
    rect.max.x = cols.right;
    let Some(t) = v.tree() else { return };
    let i = rows[at];
    let (n, path) = (&t.nodes[i], t.paths[i].clone());
    let (name, kind) = (n.name.clone(), n.kind);
    let size = match kind {
        Kind::Dir => match t.kids[i + 1].len() {
            0 => "Empty".into(),
            k => count(k, "item", "items"),
        },
        Kind::File => size_text(n.size),
        Kind::Link => "Link".into(),
    };
    let date = date_text(n.mtime, v.now());
    let folder = match card::split_path(&path).0 {
        "" => place_name(v.place()).to_string(),
        d => d.replace('/', " › "),
    };
    let sel = v.selected.contains(&path);
    let r = ui.interact(
        whole,
        egui::Id::unique(("storage-row", v.place(), &path)),
        Sense::click_and_drag(),
    );
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListItem, true, sel, &name));
    row_back(ui, whole, sel, r.hovered(), at % 2 == 1);
    let (ic, col) = match kind {
        Kind::Dir => (Icon::Folder, pal::AMBER),
        Kind::Link => (Icon::Link, pal::GREY),
        Kind::File if is_audio(&name) => (Icon::Audio, pal::GRAPH_LINE),
        Kind::File => (Icon::File, pal::GREY),
    };
    icon(ui, rect, ic, col, s);
    let entry = (v.place(), path.clone());
    if kind == Kind::Dir {
        outline(ui, whole, drop_here(ui, v, &r, &entry));
    }
    if v.naming
        .as_ref()
        .is_some_and(|n| n.path.as_ref() == Some(&path))
    {
        name_field(ui, v, rect, cols, s);
        return;
    }
    let right = cols.folder.unwrap_or(cols.size) - 6.0 * s;
    let l = Rect::from_min_max(
        pos2(rect.left() + 26.0 * s, rect.top()),
        pos2(right, rect.bottom()),
    );
    let cut = line(ui, l, &name, rgb(pal::WHITE));
    let grey = rgb(if sel { pal::WHITE } else { pal::GREY });
    if let Some(f) = cols.folder {
        let to_right = Layout::left_to_right(Align::Center);
        figure(ui, rect, (f, cols.size - 6.0 * s), to_right, &folder, grey);
    }
    let end = cols.date.unwrap_or(rect.right()) - 8.0 * s;
    let to_left = Layout::right_to_left(Align::Center);
    figure(ui, rect, (cols.size, end), to_left, &size, grey);
    if let Some(d) = cols.date {
        figure(ui, rect, (d, rect.right() - 8.0 * s), to_left, &date, grey);
    }
    // what the mouse does
    if r.drag_started_by(egui::PointerButton::Primary) {
        if !sel {
            v.select(path.clone());
        }
        egui::DragAndDrop::set_payload(ui.ctx(), Dragged(v.selection()));
    }
    let mut twice = false;
    if r.clicked() {
        let m = ui.input(|i| i.modifiers);
        let paths: Vec<String> = match v.tree() {
            Some(t) => rows.iter().map(|&i| t.paths[i].clone()).collect(),
            None => return,
        };
        v.click(&path, m, &paths);
        // the first of the two may have been on what was here before ("Back to ..."); on a slow
        // frame both come at once
        let ups = ui.input(|i| {
            let up = |e: &&egui::Event| {
                matches!(
                    e,
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        ..
                    }
                )
            };
            i.events.iter().filter(up).count()
        });
        twice = v.clicked.replace(path.clone()).as_ref() == Some(&path) || ups > 1;
    }
    // egui calls it a triple click when a click elsewhere came just before the two
    if (r.double_clicked() || r.triple_clicked())
        && twice
        && kind == Kind::Dir
        && !ui.input(|i| i.modifiers.any())
    {
        v.go(entry);
        return;
    }
    if r.secondary_clicked() && !v.selected.contains(&path) {
        v.select(path);
    }
    let r = if cut { r.on_hover_text(name) } else { r };
    r.context_menu(|ui| menu(ui, v, actions::ON_ENTRY, None));
}

/// A row's text between two edges of it.
fn figure(ui: &mut Ui, row: Rect, x: (f32, f32), layout: Layout, t: &str, col: Color32) {
    let r = Rect::from_min_max(pos2(x.0, row.top()), pos2(x.1, row.bottom()));
    text_in(ui, r, layout, RichText::new(t).color(col));
}

/// A label at a place of its own, which moves nothing that is laid out after it.
fn text_in(ui: &mut Ui, r: Rect, layout: Layout, t: RichText) {
    ui.new_child(egui::UiBuilder::new().max_rect(r).layout(layout))
        .add(egui::Label::new(t).selectable(false).truncate());
}

/// The field a name is typed in, and why it can't be used beside it.
fn name_field(ui: &mut Ui, v: &mut StorageView, rect: Rect, cols: &Columns, s: f32) {
    let error = v.name_error();
    let Some(n) = v.naming.as_mut() else { return };
    let x = rect.left() + 24.0 * s;
    let room = rect.right() - x;
    let w = if error.is_some() {
        room * 0.45
    } else {
        (cols.size - x).min(room)
    }
    .min(320.0 * s);
    let field = Rect::from_min_size(pos2(x, rect.top() + 1.0), vec2(w, rect.height() - 2.0));
    let id = egui::Id::unique("storage-name");
    let mut edit = egui::TextEdit::singleline(&mut n.text)
        .id(id)
        .align(egui::Align2::LEFT_CENTER)
        .margin(egui::Margin::symmetric(2, 0));
    if error.is_some() {
        edit = edit.text_color(rgb(pal::RED));
    }
    let r = ui.put(field, edit);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Name"));
    if n.start {
        n.start = false;
        r.request_focus();
        // the name without its ending, to type over
        let chars = n.text.chars().count();
        let stem = match (&n.path, n.text.rfind('.')) {
            (Some(_), Some(dot)) if dot > 0 => n.text[..dot].chars().count(),
            _ => chars,
        };
        let mut st = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(stem),
        )));
        st.store(ui.ctx(), id);
        ui.scroll_to_rect(rect, None);
    } else if ui.input(|i| i.key_pressed(Key::Escape)) {
        v.naming = None;
        return;
    } else if r.lost_focus() || !r.has_focus() {
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        match (&error, enter) {
            (None, _) => v.name_given(),
            // it stays to be corrected; a click elsewhere gives it up
            (Some(_), true) => r.request_focus(),
            (Some(_), false) => v.naming = None,
        }
        return;
    }
    if let Some(e) = error {
        let l = Rect::from_min_max(pos2(field.right() + 8.0 * s, rect.top()), rect.max);
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(l)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.add(
                    egui::Label::new(RichText::new(&e).color(rgb(pal::AMBER)))
                        .selectable(false)
                        .truncate(),
                )
                .on_hover_text(&e)
            },
        );
    }
}

/// Nothing to list: why, and what to do about it.
fn nothing(ui: &mut Ui, v: &mut StorageView, rect: Rect, searching: bool, s: f32) {
    let place = place_name(v.place());
    let mut look = false;
    let (title, then) = if v.none {
        (
            "This unit has no storage to show".to_string(),
            "Choose the unit's flash image in the Settings tab, then restart the unit.".to_string(),
        )
    } else if v.listing.is_none() {
        ("Reading the storage…".into(), String::new())
    } else if v.reset_waits() {
        (
            "The storage was reset to factory".into(),
            "Restart the unit to see what is on it.".into(),
        )
    } else {
        match v.trees.get(&v.place()) {
            None => (
                format!("{place} is not on this unit"),
                "The storage image has no such part. Another image can be chosen in the \
                 Settings tab."
                    .into(),
            ),
            Some(Err(e)) if e.starts_with("not formatted") => {
                look = true;
                (
                    format!("{place} is not ready yet"),
                    "The unit sets it up the first time it starts. Let it finish starting, then \
                     look again."
                        .into(),
                )
            }
            Some(Err(e)) => {
                look = true;
                (
                    format!("{place} can't be read"),
                    format!(
                        "{e}. Restart the unit; if that doesn't help, More > Reset to factory \
                         makes the storage new."
                    ),
                )
            }
            Some(Ok(_)) if searching => (
                format!(
                    "Nothing in {place} is called \u{201c}{}\u{201d}",
                    v.search.trim()
                ),
                "Clear the search to see the folder again.".into(),
            ),
            Some(Ok(_)) => (
                if v.dir.is_empty() {
                    format!("{place} is empty")
                } else {
                    "This folder is empty".into()
                },
                "Press Add files, or drop files here from the computer.".into(),
            ),
        }
    };
    let c = Rect::from_min_max(rect.min + vec2(20.0 * s, 14.0 * s), rect.max);
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(c)
            .layout(Layout::top_down(Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.y = 4.0 * s;
            ui.add(egui::Label::new(RichText::new(title).size(13.0 * s)).selectable(false));
            if !then.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(then).color(rgb(pal::GREY)))
                        .selectable(false)
                        .wrap(),
                );
            }
            if look && ui.button("Look again").clicked() {
                v.listing = None;
                v.trees.clear();
                v.outbox.push(StorageEvent::Look);
            }
        },
    );
}

/// The line under the list: where adding goes, or the selection; and whose the keyboard is.
fn footer(ui: &mut Ui, v: &StorageView, rows: &[usize], s: f32) {
    let Some(t) = v.tree() else { return };
    let narrow = ui.available_width() < 560.0 * s;
    let told = v
        .told
        .as_ref()
        .filter(|t| t.1.elapsed() < std::time::Duration::from_secs(8));
    let text = if let Some((t, _)) = told {
        let mut c = t.chars();
        c.next().map_or(String::new(), |f| {
            f.to_uppercase().collect::<String>() + c.as_str()
        })
    } else if !v.search.trim().is_empty() && v.selected.is_empty() {
        format!("{} found in {}", rows.len(), place_name(v.place()))
    } else if v.selected.len() > 1 {
        let bytes = v
            .selected
            .iter()
            .filter_map(|p| t.find(p))
            .map(|i| t.total[i].1);
        format!(
            "{} selected, {}",
            count(v.selected.len(), "item", "items"),
            size_text(bytes.sum())
        )
    } else if narrow {
        format!("Added files go into {}.", v.here_name())
    } else {
        format!(
            "Add files, or drop them here. They go into {}.",
            v.here_name()
        )
    };
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if v.has_keys() {
            let t = if narrow {
                "Typing goes here"
            } else {
                "Typing goes here, not to the unit"
            };
            ui.label(RichText::new(t).color(rgb(pal::GRAPH_LINE)))
                .on_hover_text(
                    "The computer's keys work this list. Press Escape, or click outside it, and \
                     they play the unit again.",
                );
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if v.place() == Volume::Yaffs && told.is_none() {
                let t = "Used by the unit itself. Changes here can stop it from starting.";
                ui.add(egui::Label::new(RichText::new(t).color(rgb(pal::AMBER))).truncate());
            } else {
                ui.add(egui::Label::new(RichText::new(text).color(rgb(pal::GREY))).truncate());
            }
        });
    });
    ui.add_space(1.0 * s);
}

/// Whether rows are held over `r` that could be moved into `to`; and moves them there when they
/// are let go.
fn drop_here(ui: &Ui, v: &mut StorageView, r: &Response, to: &Entry) -> bool {
    let Some(d) = r.dnd_hover_payload::<Dragged>() else {
        return false;
    };
    let can = v.change_state().is_ok()
        && d.0.iter().all(|e| {
            !(e.0 == to.0
                && (card::split_path(&e.1).0 == to.1 || super::plan::inside(e.0, &e.1, &to.1)))
        });
    if can && r.dnd_release_payload::<Dragged>().is_some() {
        v.move_into(&d.0, to.clone());
        return false;
    }
    if !can {
        ui.ctx().set_cursor_icon(egui::CursorIcon::NoDrop);
    }
    can
}

/// What is being dragged, beside the pointer.
fn ghost(ui: &Ui) {
    let ctx = ui.ctx();
    let Some(d) = egui::DragAndDrop::payload::<Dragged>(ctx) else {
        return;
    };
    let Some(p) = ctx.pointer_interact_pos() else {
        return;
    };
    let t = match &d.0[..] {
        [e] => folder_name(e),
        l => count(l.len(), "item", "items"),
    };
    let p = p + vec2(12.0, 8.0);
    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("storage-drag"));
    let paint = ctx.layer_painter(layer);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let g = paint.layout_no_wrap(format!("Move {t}"), font, rgb(pal::WHITE));
    let back = Rect::from_min_size(p, g.size()).expand2(vec2(6.0, 3.0));
    paint.rect_filled(back, 2.0, rgb(pal::TITLE_BG));
    paint.galley(p, g, rgb(pal::WHITE));
}

fn outline(ui: &Ui, rect: Rect, on: bool) {
    if on {
        ui.painter().rect_stroke(
            rect,
            2.0,
            egui::Stroke::new(1.0, rgb(pal::GRAPH_LINE)),
            egui::StrokeKind::Inside,
        );
    }
}

/// A row's background: selected, under the pointer, or every other one.
pub(super) fn row_back(ui: &Ui, rect: Rect, selected: bool, hovered: bool, odd: bool) {
    let c = if selected {
        ui.visuals().selection.bg_fill
    } else if hovered {
        rgb(pal::TITLE_BG)
    } else if odd {
        rgb(pal::GROUP_BG)
    } else {
        return;
    };
    ui.painter().rect_filled(rect, 0.0, c);
}

fn icon(ui: &Ui, row: Rect, icon: Icon, col: u32, s: f32) {
    let c = pos2(row.left() + 14.0 * s, row.center().y);
    icons::paint(ui.painter(), icon, c, 13.0 * s, rgb(col));
}

/// `t` on one line in `rect`, cut short when it is longer; whether it was.
pub(super) fn line(ui: &Ui, rect: Rect, t: &str, col: Color32) -> bool {
    let g = egui::WidgetText::from(RichText::new(t).color(col)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        rect.width().max(0.0),
        egui::TextStyle::Body,
    );
    let cut = g.elided;
    let y = rect.center().y - g.size().y / 2.0;
    ui.painter().galley(pos2(rect.left(), y), g, col);
    cut
}

/// The folder `dir` of `v` in words: `Your files › Samples`.
pub(super) fn where_text(v: Volume, dir: &str) -> String {
    let mut t = place_name(v).to_string();
    for p in dir.split('/').filter(|p| !p.is_empty()) {
        t += " › ";
        t += p;
    }
    t
}

fn ending(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(String::new(), |x| x.1.to_lowercase())
}

fn is_audio(name: &str) -> bool {
    ["wav", "aif", "aiff", "mp3", "flac", "ogg", "m4a", "raw"].contains(&ending(name).as_str())
}

/// What a file is, by its name.
pub(super) fn kind_name(name: &str) -> &'static str {
    match ending(name).as_str() {
        _ if is_audio(name) => "Audio file",
        "json" | "txt" | "log" => "Text file",
        "preset" => "Preset",
        _ => "File",
    }
}
