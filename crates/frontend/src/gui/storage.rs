//! The side panel's Storage tab (`docs/frontend.md` "Storage"): both volumes of the
//! emulated unit's internal storage as a file tree (name, size, date; folders open and close;
//! sorted by name, size or date), the selection, and the toolbar: Import File, Import Folder,
//! Export, Delete, and Reset to factory beside the storage line. Imports, deletions and the
//! reset change the storage, so each asks first; the first change stops the unit, and it stays
//! stopped, with a banner and its Refresh button, until the user has made all the changes and
//! refreshes it (a restart on the changed storage).
//!
//! The tree is the listing the emulator sends ([`crate::storage::StorageListing`]); this module
//! only shows it and turns clicks into [`StorageEvent`]s, which the window's loop does (the file
//! dialogs run there).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use eframe::egui::{self, RichText, Ui};
use images::card::{utc_text, Kind, Listing, Volume};

use super::rgb;
use crate::storage::{size_text, StorageCommand, StorageListing};
use crate::ui::palette as pal;

/// What the tab asks the window for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageEvent {
    /// The banner's Refresh button: restart the unit on the changed storage.
    Refresh,
    /// Import File, Import Folder: a file dialog, then [`StorageView::ask_add`].
    PickFiles,
    PickFolder,
    /// Export: a folder dialog, then this export with the chosen folder.
    PickDestination(Vec<(Volume, String)>),
    /// File > Reset storage to factory…: [`StorageView::ask_reset`].
    AskReset,
    /// A confirmed command.
    Run(StorageCommand),
}

/// A question the tab is asking (a modal dialog).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    Add {
        volume: Volume,
        dir: String,
        sources: Vec<PathBuf>,
    },
    Delete(Vec<(Volume, String)>),
    Reset,
}

/// How the entries are sorted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Date,
}

/// The tab's state: the listing, which folders are open, the selection (by path, so it
/// survives a new listing), the sort, and the open dialog.
#[derive(Clone, Debug, Default)]
pub struct StorageView {
    pub listing: Option<StorageListing>,
    pub open: BTreeSet<(Volume, String)>,
    pub selected: BTreeSet<(Volume, String)>,
    pub sort: Sort,
    pub descending: bool,
    pub confirm: Option<Confirm>,
}

/// The title a volume is shown under.
pub fn volume_title(v: Volume) -> &'static str {
    match v {
        Volume::Yaffs => "Internal (yaffs2)",
        Volume::Fat => "Samples (FAT)",
    }
}

/// `v:/path` as a message names it.
pub fn place(v: Volume, path: &str) -> String {
    format!("{}:/{path}", v.name())
}

impl StorageView {
    /// A new listing from the emulator: selections and open folders that are gone are dropped.
    pub fn set_listing(&mut self, l: StorageListing) {
        let exists = |(v, p): &(Volume, String)| {
            l.volumes
                .iter()
                .filter(|vl| vl.volume == *v)
                .filter_map(|vl| vl.listing.as_ref().ok())
                .any(|li| li.find(p).is_some())
        };
        self.selected.retain(exists);
        self.open.retain(exists);
        self.listing = Some(l);
    }

    fn listing_of(&self, v: Volume) -> Option<&Listing> {
        self.listing
            .as_ref()?
            .volumes
            .iter()
            .find(|vl| vl.volume == v)?
            .listing
            .as_ref()
            .ok()
    }

    fn kind_of(&self, v: Volume, path: &str) -> Option<Kind> {
        let l = self.listing_of(v)?;
        Some(l.nodes[l.find(path)?].kind)
    }

    /// Where added files go: the selected folder, or the folder of the selected file, or the
    /// FAT volume's root (the samples volume) when nothing is selected.
    pub fn target(&self) -> (Volume, String) {
        if let Some((v, p)) = self.selected.iter().next_back() {
            return match self.kind_of(*v, p) {
                Some(Kind::Dir) => (*v, p.clone()),
                _ => (*v, p.rsplit_once('/').map_or(String::new(), |x| x.0.into())),
            };
        }
        let fat_ok = self.listing_of(Volume::Fat).is_some();
        if fat_ok || self.listing.is_none() {
            (Volume::Fat, String::new())
        } else {
            (Volume::Yaffs, String::new())
        }
    }

    /// Ask to add `sources` (host files or folders) into [`StorageView::target`].
    pub fn ask_add(&mut self, sources: Vec<PathBuf>) {
        if sources.is_empty() {
            return;
        }
        let (volume, dir) = self.target();
        self.confirm = Some(Confirm::Add {
            volume,
            dir,
            sources,
        });
    }

    /// Ask to reset the storage to the factory card.
    pub fn ask_reset(&mut self) {
        self.confirm = Some(Confirm::Reset);
    }

    /// The selected entries, in volume then path order.
    pub fn selection(&self) -> Vec<(Volume, String)> {
        self.selected.iter().cloned().collect()
    }

    fn click(&mut self, key: (Volume, String), toggle: bool) {
        if toggle {
            if !self.selected.remove(&key) {
                self.selected.insert(key);
            }
        } else {
            self.selected.clear();
            self.selected.insert(key);
        }
    }
}

/// The width of the size and date columns, points at UI scale 1.
const SIZE_W: f32 = 64.0;
const DATE_W: f32 = 104.0;
/// The narrowest the name column gets before all three shrink together.
const NAME_MIN: f32 = 80.0;

/// The name, size and date column widths for a row of `avail` points that spends `lead` on
/// other widgets and has `gaps` item gaps: the three always fit in `avail` (the side panel grows
/// to whatever its content takes, so a row wider than the panel would widen it every frame).
fn columns(ui: &Ui, avail: f32, lead: f32, gaps: f32, s: f32) -> [f32; 3] {
    let room = (avail - lead - gaps * ui.spacing().item_spacing.x).max(0.0);
    // the date column as wide as a date and time in the body font, at least DATE_W
    let font = egui::TextStyle::Body.resolve(ui.style());
    let text = ui
        .painter()
        .layout_no_wrap("0000-00-00 00:00".into(), font, egui::Color32::WHITE)
        .size()
        .x;
    let (size, date, name_min) = (SIZE_W * s, (DATE_W * s).max(text + 8.0), NAME_MIN * s);
    if room >= size + date + name_min {
        [room - size - date, size, date]
    } else {
        let k = room / (size + date + name_min);
        [name_min * k, size * k, date * k]
    }
}

/// `add` in a cell `width` points wide, its contents from the left edge (`add_sized` centres).
fn left(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> egui::Response) -> egui::Response {
    let h = ui.text_style_height(&egui::TextStyle::Body);
    ui.allocate_ui_with_layout(
        egui::vec2(width, h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            add(ui)
        },
    )
    .inner
}

/// The banner while the storage is changed: the unit is stopped until Refresh.
fn banner(ui: &mut Ui, s: f32, out: &mut Vec<StorageEvent>) {
    egui::Frame::new()
        .fill(rgb(pal::AMBER).gamma_multiply(0.15))
        .stroke(egui::Stroke::new(1.0, rgb(pal::AMBER)))
        .corner_radius(2.0)
        .inner_margin(egui::Margin::same((8.0 * s) as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Storage changed: the unit is stopped").strong());
            ui.add(
                egui::Label::new(
                    "Make any other changes, then Refresh to start the unit on the new storage.",
                )
                .wrap(),
            );
            ui.add_space(4.0 * s);
            if ui
                .add(
                    egui::Button::new(RichText::new("Refresh").strong())
                        .min_size(egui::vec2(96.0 * s, 24.0 * s)),
                )
                .on_hover_text("Restart the unit on the changed storage")
                .clicked()
            {
                out.push(StorageEvent::Refresh);
            }
        });
}

/// A toolbar button `w` points wide.
fn tool(ui: &mut Ui, enabled: bool, label: &str, hint: &str, w: f32, h: f32) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(label)).min_size(egui::vec2(w, h)),
    )
    .on_hover_text(hint)
    .on_disabled_hover_text(hint)
    .clicked()
}

/// Draw the tab into `ui`; what it asks for goes to `out`.
pub fn show(ui: &mut Ui, v: &mut StorageView, out: &mut Vec<StorageEvent>) {
    let s = ui.text_style_height(&egui::TextStyle::Body) / 14.0;
    let changed = v.listing.as_ref().is_some_and(|l| l.changed);
    if changed {
        banner(ui, s, out);
        ui.add_space(6.0 * s);
    }
    // the toolbar: four buttons of one width, in one row when they fit, else two
    let any = !v.selected.is_empty();
    let gap = ui.spacing().item_spacing.x;
    let avail = ui.available_width();
    let font = egui::TextStyle::Button.resolve(ui.style());
    let widest = ui
        .painter()
        .layout_no_wrap("Import Folder".into(), font, egui::Color32::WHITE)
        .size()
        .x
        + 2.0 * ui.spacing().button_padding.x
        + 8.0 * s;
    let per_row = if 4.0 * widest + 3.0 * gap <= avail {
        4
    } else {
        2
    };
    let w = ((avail - (per_row as f32 - 1.0) * gap) / per_row as f32).floor();
    let h = 24.0 * s;
    let (tv, td) = v.target();
    let into = place(tv, &td);
    // None: Delete, which asks in the tab
    let buttons: [(&str, bool, String, Option<StorageEvent>); 4] = [
        (
            "Import File",
            true,
            format!("Copy files from the Mac into {into}"),
            Some(StorageEvent::PickFiles),
        ),
        (
            "Import Folder",
            true,
            format!("Copy a folder from the Mac into {into}"),
            Some(StorageEvent::PickFolder),
        ),
        (
            "Export",
            any,
            "Copy the selection to a folder on the Mac".into(),
            Some(StorageEvent::PickDestination(v.selection())),
        ),
        (
            "Delete",
            any,
            "Delete the selection from the storage".into(),
            None,
        ),
    ];
    for row in buttons.chunks(per_row) {
        ui.horizontal(|ui| {
            for (label, enabled, hint, ev) in row {
                if tool(ui, *enabled, label, hint, w, h) {
                    match ev {
                        Some(ev) => out.push(ev.clone()),
                        None => v.confirm = Some(Confirm::Delete(v.selection())),
                    }
                }
            }
        });
    }
    ui.add_space(2.0 * s);
    ui.label(
        RichText::new(format!(
            "Imports go to {into}. Drop files on the window to import them."
        ))
        .color(rgb(pal::GREY)),
    );
    // the storage line, with the reset at its right
    let stored = v.listing.as_ref().and_then(|l| l.stored.clone());
    if let Some((p, there)) = stored {
        ui.horizontal(|ui| {
            let reset_w = ui
                .painter()
                .layout_no_wrap(
                    "Reset to factory".into(),
                    egui::TextStyle::Small.resolve(ui.style()),
                    egui::Color32::WHITE,
                )
                .size()
                .x
                + 2.0 * ui.spacing().button_padding.x;
            let t = if changed {
                "Storage changed, not yet running".to_string()
            } else if there {
                format!("Storage kept in {}", p.display())
            } else {
                "Factory storage (nothing imported yet)".to_string()
            };
            let lw = (ui.available_width() - reset_w - gap).max(0.0);
            left(ui, lw, |ui| {
                ui.add(egui::Label::new(RichText::new(t).color(rgb(pal::GREY))).truncate())
                    .on_hover_text(p.display().to_string())
            });
            if ui
                .add_enabled(
                    there || changed,
                    egui::Button::new(RichText::new("Reset to factory").small()),
                )
                .on_hover_text("Delete everything imported and everything the OS saved")
                .clicked()
            {
                v.ask_reset();
            }
        });
    }
    ui.separator();
    // the column headings: a click sorts by that column, again reverses it
    ui.horizontal(|ui| {
        let [wn, ws, wd] = columns(ui, ui.available_width(), 0.0, 2.0, s);
        for (sort, name, width) in [
            (Sort::Name, "Name", wn),
            (Sort::Size, "Size", ws),
            (Sort::Date, "Modified (UTC)", wd),
        ] {
            let arrow = if v.sort == sort {
                if v.descending {
                    " ↓"
                } else {
                    " ↑"
                }
            } else {
                ""
            };
            let r = left(ui, width, |ui| {
                ui.add(
                    egui::Button::new(RichText::new(format!("{name}{arrow}")).strong())
                        .frame(false)
                        .truncate(),
                )
            });
            if r.clicked() {
                if v.sort == sort {
                    v.descending = !v.descending;
                } else {
                    (v.sort, v.descending) = (sort, false);
                }
            }
        }
    });
    let Some(listing) = v.listing.clone() else {
        ui.label(RichText::new("reading the storage…").color(rgb(pal::GREY)));
        confirm(ui, v, out);
        return;
    };
    let toggle = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
    egui::ScrollArea::vertical()
        .id_salt("storage-tree")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for vl in &listing.volumes {
                let head = match &vl.listing {
                    Ok(l) => format!(
                        "{}{}  {} used, {} free",
                        volume_title(vl.volume),
                        l.label
                            .as_ref()
                            .map_or(String::new(), |x| format!(" \u{201c}{x}\u{201d}")),
                        size_text(l.used),
                        size_text(l.free)
                    ),
                    Err(_) => volume_title(vl.volume).to_string(),
                };
                egui::CollapsingHeader::new(RichText::new(head).strong().color(rgb(pal::WHITE)))
                    .id_salt(("storage-volume", vl.volume))
                    .default_open(true)
                    .show_unindented(ui, |ui| match &vl.listing {
                        Err(e) => {
                            ui.label(RichText::new(e).color(rgb(pal::AMBER)));
                        }
                        Ok(l) => {
                            let kids = children(l);
                            if kids.get(&0).is_none_or(|k| k.is_empty()) {
                                ui.label(RichText::new("(empty)").color(rgb(pal::GREY)));
                            }
                            rows(ui, v, vl.volume, l, &kids, 0, 0, s, toggle);
                        }
                    });
            }
        });
    confirm(ui, v, out);
}

/// Each entry's children (by parent: 0 the root, else index + 1).
fn children(l: &Listing) -> BTreeMap<u32, Vec<usize>> {
    let mut m: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, n) in l.nodes.iter().enumerate() {
        m.entry(n.parent).or_default().push(i);
    }
    m
}

#[allow(clippy::too_many_arguments)]
fn rows(
    ui: &mut Ui,
    v: &mut StorageView,
    vol: Volume,
    l: &Listing,
    kids: &BTreeMap<u32, Vec<usize>>,
    parent: u32,
    depth: usize,
    s: f32,
    toggle: bool,
) {
    let Some(list) = kids.get(&parent) else {
        return;
    };
    let mut list = list.clone();
    // folders first, then by the chosen column
    list.sort_by(|&a, &b| {
        let (na, nb) = (&l.nodes[a], &l.nodes[b]);
        let fa = na.kind != Kind::Dir;
        let fb = nb.kind != Kind::Dir;
        let by = match v.sort {
            Sort::Name => na.name.to_lowercase().cmp(&nb.name.to_lowercase()),
            Sort::Size => na.size.cmp(&nb.size),
            Sort::Date => na.mtime.cmp(&nb.mtime),
        };
        let by = if v.descending { by.reverse() } else { by };
        fa.cmp(&fb).then(by).then(na.name.cmp(&nb.name))
    });
    for i in list {
        let n = &l.nodes[i];
        let path = l.path(i);
        let key = (vol, path.clone());
        let is_dir = n.kind == Kind::Dir;
        let open = v.open.contains(&key);
        let sel = v.selected.contains(&key);
        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 14.0 * s);
            let [wn, ws, wd] = columns(ui, ui.available_width(), 14.0 * s, 3.0, s);
            let h = ui.text_style_height(&egui::TextStyle::Body);
            let (rect, r) = ui.allocate_exact_size(egui::vec2(14.0 * s, h), egui::Sense::click());
            if is_dir {
                let what = format!("{} {}", if open { "close" } else { "open" }, n.name);
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, what.clone()));
                // the disclosure triangle, painted (the text face has no triangles)
                let c = rect.center();
                let k = 3.5 * s;
                let pts = if open {
                    vec![
                        c + egui::vec2(-k, -k * 0.6),
                        c + egui::vec2(k, -k * 0.6),
                        c + egui::vec2(0.0, k * 0.8),
                    ]
                } else {
                    vec![
                        c + egui::vec2(-k * 0.6, -k),
                        c + egui::vec2(k * 0.8, 0.0),
                        c + egui::vec2(-k * 0.6, k),
                    ]
                };
                let col = if r.hovered() { pal::WHITE } else { pal::GREY };
                ui.painter().add(egui::Shape::convex_polygon(
                    pts,
                    rgb(col),
                    egui::Stroke::NONE,
                ));
            }
            if is_dir && r.clicked() {
                if open {
                    v.open.remove(&key);
                } else {
                    v.open.insert(key.clone());
                }
            }
            let label = match n.kind {
                Kind::Dir => format!("{}/", n.name),
                Kind::Link => format!("{} →", n.name),
                Kind::File => n.name.clone(),
            };
            let name = left(ui, wn, |ui| {
                ui.add(egui::Button::selectable(sel, label).truncate())
            })
            .on_hover_text(place(vol, &path));
            if name.clicked() {
                v.click(key.clone(), toggle);
            }
            if is_dir && name.double_clicked() {
                if open {
                    v.open.remove(&key);
                } else {
                    v.open.insert(key.clone());
                }
            }
            let size = if n.kind == Kind::File {
                size_text(n.size)
            } else {
                String::new()
            };
            ui.add_sized(
                [ws, ui.text_style_height(&egui::TextStyle::Body)],
                egui::Label::new(RichText::new(size).color(rgb(pal::GREY))).truncate(),
            );
            ui.add_sized(
                [wd, ui.text_style_height(&egui::TextStyle::Body)],
                egui::Label::new(RichText::new(utc_text(n.mtime)).color(rgb(pal::GREY))).truncate(),
            );
        });
        if is_dir && open {
            rows(ui, v, vol, l, kids, i as u32 + 1, depth + 1, s, toggle);
        }
    }
}

/// The open question, as a modal dialog.
fn confirm(ui: &mut Ui, v: &mut StorageView, out: &mut Vec<StorageEvent>) {
    let Some(c) = v.confirm.clone() else {
        return;
    };
    let (title, body, ok, cmd) = match &c {
        Confirm::Add {
            volume,
            dir,
            sources,
        } => {
            let names: Vec<String> = sources
                .iter()
                .take(6)
                .map(|p| {
                    p.file_name()
                        .map_or(p.display().to_string(), |n| n.to_string_lossy().into())
                })
                .collect();
            let more = sources.len().saturating_sub(names.len());
            let mut what = names.join(", ");
            if more > 0 {
                what += &format!(" and {more} more");
            }
            (
                "Import into the storage",
                format!(
                    "Import {what} into {}?\n\nFiles of the same name are replaced. Changing \
                     the storage stops the emulated unit; when you are done, Refresh starts it \
                     on the changed storage, as after turning it off and on. Anything the OS \
                     has not written out yet is lost.",
                    place(*volume, dir)
                ),
                "Import",
                StorageCommand::Add {
                    volume: *volume,
                    dir: dir.clone(),
                    sources: sources.clone(),
                },
            )
        }
        Confirm::Delete(items) => {
            let names: Vec<String> = items.iter().take(6).map(|(v, p)| place(*v, p)).collect();
            let more = items.len().saturating_sub(names.len());
            let mut what = names.join(", ");
            if more > 0 {
                what += &format!(" and {more} more");
            }
            (
                "Delete from the storage",
                format!(
                    "Delete {what} (folders with everything in them)?\n\nChanging the storage \
                     stops the emulated unit until you Refresh it."
                ),
                "Delete",
                StorageCommand::Delete {
                    items: items.clone(),
                },
            )
        }
        Confirm::Reset => (
            "Reset storage to factory",
            "Delete everything imported into the storage and everything the OS saved? The \
             emulated unit stops; Refresh starts it on the factory storage."
                .to_string(),
            "Reset",
            StorageCommand::Reset,
        ),
    };
    let mut done = None;
    egui::Modal::new(egui::Id::unique("storage-confirm")).show(ui.ctx(), |ui| {
        ui.set_max_width(420.0);
        ui.heading(title);
        ui.add(egui::Label::new(body).wrap());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(ok).clicked() {
                done = Some(true);
            }
            if ui.button("Cancel").clicked() {
                done = Some(false);
            }
        });
    });
    match done {
        Some(true) => {
            v.confirm = None;
            out.push(StorageEvent::Run(cmd));
        }
        Some(false) => v.confirm = None,
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::VolumeListing;
    use egui_kittest::{kittest::Queryable, Harness};
    use images::card::Node;

    fn node(parent: u32, name: &str, kind: Kind, size: u64) -> Node {
        Node {
            parent,
            name: name.into(),
            kind,
            size,
            mtime: 1_796_120_430,
        }
    }

    fn listing() -> StorageListing {
        StorageListing {
            stored: Some(("/u/storage/board-1.emmc".into(), false)),
            changed: false,
            volumes: vec![
                VolumeListing {
                    volume: Volume::Yaffs,
                    listing: Ok(Listing {
                        nodes: vec![
                            node(0, "content", Kind::Dir, 0),
                            node(1, "op1.json", Kind::File, 1234),
                            node(1, "presets", Kind::Dir, 0),
                            node(3, "deep.preset", Kind::File, 99),
                        ],
                        used: 1 << 20,
                        free: 2 << 30,
                        label: None,
                    }),
                },
                VolumeListing {
                    volume: Volume::Fat,
                    listing: Ok(Listing {
                        nodes: vec![
                            node(0, "kit", Kind::Dir, 0),
                            node(1, "kick.wav", Kind::File, 70_000),
                        ],
                        used: 32768,
                        free: 8 << 30,
                        label: Some("XY".into()),
                    }),
                },
            ],
        }
    }

    struct State {
        v: StorageView,
        events: Vec<StorageEvent>,
    }

    fn harness() -> Harness<'static, State> {
        let mut v = StorageView::default();
        v.set_listing(listing());
        Harness::builder()
            .with_size(egui::vec2(520.0, 600.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui_state(
                |ui, s: &mut State| show(ui, &mut s.v, &mut s.events),
                State {
                    v,
                    events: Vec::new(),
                },
            )
    }

    /// The tab stays inside the width it is given: the side panel is resizable and grows to
    /// its content, so rows a few points wider than the panel widened it on every frame until
    /// the window's display was pushed aside (seen in the window on the first click of the tab).
    #[test]
    fn the_tab_fits_the_width_it_is_given() {
        for width in [320.0f32, 420.0, 700.0] {
            let mut v = StorageView::default();
            let mut l = listing();
            // a real storage file's path: long, with no spaces in most of it
            l.stored = Some((
                "/Volumes/Disk/Library/Application Support/emu-xy/storage/board-0123456789abcdef.emmc"
                    .into(),
                true,
            ));
            if let Ok(f) = &mut l.volumes[1].listing {
                f.nodes.push(node(
                    1,
                    "a-very-long-sample-name-that-will-not-fit-the-column.wav",
                    Kind::File,
                    5,
                ));
            }
            v.set_listing(l);
            v.open.insert((Volume::Yaffs, "content".into()));
            v.open.insert((Volume::Yaffs, "content/presets".into()));
            v.open.insert((Volume::Fat, "kit".into()));
            let used = std::cell::Cell::new(0.0f32);
            let mut h = Harness::builder()
                .with_size(egui::vec2(width + 200.0, 600.0))
                .with_context_setup(|ctx| {
                    ctx.set_fonts(crate::gui::fonts());
                    crate::gui::style(ctx, 1);
                })
                .build_ui_state(
                    |ui, v: &mut StorageView| {
                        ui.allocate_ui(egui::vec2(width, 600.0), |ui| {
                            ui.set_max_width(width);
                            let mut out = Vec::new();
                            show(ui, v, &mut out);
                            used.set(ui.min_rect().width());
                        });
                    },
                    v,
                );
            h.run();
            assert!(
                used.get() <= width + 0.5,
                "the tab used {} points of {width}",
                used.get()
            );
        }
    }

    #[test]
    fn the_storage_tab_shows_both_volumes_as_a_tree() {
        let mut h = harness();
        h.run();
        assert!(h.query_by_label_contains("Internal (yaffs2)").is_some());
        assert!(h
            .query_by_label_contains("Samples (FAT) \u{201c}XY\u{201d}")
            .is_some());
        assert!(h.query_by_label("content/").is_some());
        assert!(h.query_by_label("kit/").is_some());
        // folders start closed
        assert!(h.query_by_label("op1.json").is_none());
        assert!(h.query_by_label("kick.wav").is_none());
        // its triangle opens one: its files with their sizes and dates
        h.get_by_label("open kit").click();
        h.run();
        assert!(
            h.query_by_label("kick.wav").is_some(),
            "{:?}",
            h.state().v.open
        );
        assert!(h.query_by_label("70 KB").is_some());
        assert!(h.query_all_by_label("2026-12-01 10:20").next().is_some());
        // a click selects; deeper levels open in turn
        h.get_by_label("content/").click();
        h.run();
        assert_eq!(
            h.state().v.target(),
            (Volume::Yaffs, "content".to_string()),
            "adds go to the selected folder"
        );
        h.get_by_label("open content").click();
        h.run();
        assert!(h.query_by_label("close content").is_some());
        assert!(h.query_by_label("op1.json").is_some());
        assert!(h.query_by_label("presets/").is_some());
        assert!(h.query_by_label("deep.preset").is_none());
        h.get_by_label("op1.json").click();
        h.run();
        assert_eq!(h.state().v.target(), (Volume::Yaffs, "content".to_string()));
        h.get_by_label("Export").click();
        h.run();
        assert_eq!(
            h.state().events,
            vec![StorageEvent::PickDestination(vec![(
                Volume::Yaffs,
                "content/op1.json".into()
            )])]
        );
    }

    #[test]
    fn an_import_asks_first_and_says_it_stops_the_unit() {
        let mut h = harness();
        h.run();
        assert_eq!(h.state().v.target(), (Volume::Fat, String::new()));
        h.state_mut().v.ask_add(vec!["/tmp/a.wav".into()]);
        h.run();
        assert!(h
            .query_by_label_contains("Changing the storage stops the emulated unit")
            .is_some());
        h.get_by_label("Import").click();
        h.run();
        assert_eq!(
            h.state().events,
            vec![StorageEvent::Run(StorageCommand::Add {
                volume: Volume::Fat,
                dir: String::new(),
                sources: vec!["/tmp/a.wav".into()],
            })]
        );
        assert!(h.state().v.confirm.is_none());
        // a reset asked and cancelled does nothing (offered once there is a storage file)
        h.state_mut().v.listing.as_mut().unwrap().stored =
            Some(("/u/storage/board-1.emmc".into(), true));
        h.get_by_label("Reset to factory").click();
        h.run();
        h.get_by_label("Cancel").click();
        h.run();
        assert_eq!(h.state().events.len(), 1);
        // a listing without the selected entry drops it
        h.state_mut()
            .v
            .selected
            .insert((Volume::Fat, "gone".into()));
        h.state_mut().v.set_listing(listing());
        assert!(h.state().v.selected.is_empty());
    }

    /// The toolbar's buttons, and after a change the banner whose Refresh restarts the unit.
    #[test]
    fn a_change_shows_the_banner_until_refreshed() {
        let mut h = harness();
        h.run();
        for b in ["Import File", "Import Folder", "Export", "Delete"] {
            assert!(h.query_by_label(b).is_some(), "{b}");
        }
        assert!(
            h.query_by_label("Refresh").is_none(),
            "no banner before a change"
        );
        h.get_by_label("Import File").click();
        h.run();
        assert_eq!(h.state().events, vec![StorageEvent::PickFiles]);
        let mut l = listing();
        l.changed = true;
        h.state_mut().v.set_listing(l);
        h.run();
        assert!(h
            .query_by_label_contains("Storage changed: the unit is stopped")
            .is_some());
        h.get_by_label("Refresh").click();
        h.run();
        assert_eq!(h.state().events.last(), Some(&StorageEvent::Refresh));
    }
}
