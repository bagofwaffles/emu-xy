//! The file browser driven as a user drives it: clicks, menus and keys on the drawn page.

use super::*;
use crate::storage::VolumeListing;
use eframe::egui::{vec2, Key, Modifiers};
use egui_kittest::{
    kittest::{NodeT, Queryable},
    Harness,
};
use Volume::{Fat, Yaffs};

/// 2026-12-12 14:30.
const NOW: i64 = 1_797_085_800;

fn node(parent: u32, name: &str, kind: Kind, size: u64, mtime: i64) -> Node {
    Node {
        parent,
        name: name.into(),
        kind,
        size,
        mtime,
    }
}

/// A listing with these entries (`a/b/` a folder, `a/b` a file; parents first).
fn listed(entries: &[&str]) -> Listing {
    let mut l = Listing {
        free: 8 << 30,
        used: 40 << 20,
        ..Listing::default()
    };
    let mut at: BTreeMap<String, u32> = BTreeMap::new();
    for (i, e) in entries.iter().enumerate() {
        let (path, kind) = match e.strip_suffix('/') {
            Some(p) => (p, Kind::Dir),
            None => (*e, Kind::File),
        };
        let (dir, name) = card::split_path(path);
        let parent = if dir.is_empty() { 0 } else { at[dir] };
        let size = if kind == Kind::File {
            70_000 + i as u64
        } else {
            0
        };
        // the first of each listing with a clock that was never set
        let t = if i == 0 { 0 } else { NOW - 3600 * i as i64 };
        l.nodes.push(node(parent, name, kind, size, t));
        at.insert(path.to_string(), i as u32 + 1);
    }
    l
}

const YOURS: &[&str] = &[
    "projects/",
    "projects/first.song",
    "samples/",
    "samples/kit/",
    "samples/kit/kick.wav",
    "samples/kit/snare.wav",
    "samples/loop.wav",
    "samples/new/",
    "readme.txt",
];

fn listing_of(yours: &[&str], changed: bool) -> StorageListing {
    StorageListing {
        stored: Some(("/u/storage/board-1.emmc".into(), changed)),
        changed,
        volumes: vec![
            VolumeListing {
                volume: Yaffs,
                listing: Ok(listed(&["lost+found/", "content/", "content/op1.json"])),
            },
            VolumeListing {
                volume: Fat,
                listing: Ok(listed(yours)),
            },
        ],
    }
}

struct State {
    v: StorageView,
    events: Vec<StorageEvent>,
    /// The width the page used.
    used: f32,
}

type Page = Harness<'static, State>;

fn sized(l: Option<StorageListing>, w: f32, h: f32) -> Page {
    let mut v = StorageView {
        now: Some(NOW),
        ..StorageView::default()
    };
    if let Some(l) = l {
        v.set_listing(l);
    }
    let mut h = Harness::builder()
        .with_size(vec2(w, h))
        // a double click's two are within its time
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(|ctx| {
            ctx.set_fonts(crate::gui::fonts());
            crate::gui::style(ctx, 1);
        })
        .build_ui_state(
            |ui, s: &mut State| {
                show(ui, &mut s.v, &mut s.events);
                s.used = ui.min_rect().width();
            },
            State {
                v,
                events: Vec::new(),
                used: 0.0,
            },
        );
    h.run_steps(3);
    h
}

fn page() -> Page {
    sized(Some(listing_of(YOURS, false)), 1000.0, 400.0)
}

/// As [`page`], a change already waiting for the restart (so nothing asks whether to stop).
fn changed_page() -> Page {
    sized(Some(listing_of(YOURS, true)), 1000.0, 400.0)
}

impl StorageView {
    fn picked(&self) -> Vec<&str> {
        self.selected.iter().map(String::as_str).collect()
    }
}

/// The row of this name, or else the first other thing of it.
fn at<'a>(h: &'a Page, label: &'a str) -> egui_kittest::Node<'a> {
    let row = |n: &egui_kittest::Node| n.accesskit_node().role() == egui::Role::ListItem;
    let mut l: Vec<_> = h.query_all_by_label(label).collect();
    assert!(!l.is_empty(), "nothing called {label}");
    let i = l.iter().position(row).unwrap_or(0);
    l.swap_remove(i)
}

fn click(h: &mut Page, label: &str) {
    at(h, label).click();
    h.run_steps(3);
}

fn click_with(h: &mut Page, label: &str, m: Modifiers) {
    at(h, label).click_modifiers(m);
    h.run_steps(3);
}

fn open(h: &mut Page, label: &str) {
    let at = at(h, label).rect().center();
    // long enough after any other click to be a double click of its own
    h.run_steps(40);
    for _ in 0..2 {
        for pressed in [true, false] {
            h.event(egui::Event::PointerMoved(at));
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
    }
    h.run_steps(3);
}

fn menu_on(h: &mut Page, label: &str) {
    at(h, label).click_secondary();
    h.run_steps(3);
}

fn press(h: &mut Page, k: Key) {
    h.key_press(k);
    h.run_steps(3);
}

/// Types `t` over what the name field has selected.
fn type_text(h: &mut Page, t: &str) {
    h.event(egui::Event::Text(t.into()));
    h.run_steps(3);
}

fn has(h: &Page, part: &str) -> bool {
    h.query_all_by_label_contains(part).next().is_some()
}

/// The edits asked for since the last look.
fn edits(h: &mut Page) -> Vec<Edit> {
    std::mem::take(&mut h.state_mut().events)
        .into_iter()
        .flat_map(|e| match e {
            StorageEvent::Run(StorageCommand::Edit(l)) => l,
            e => panic!("not an edit: {e:?}"),
        })
        .collect()
}

/// The emulator did it: the listing with these entries.
fn done(h: &mut Page, yours: &[&str]) {
    h.state_mut().v.set_listing(listing_of(yours, true));
    h.run_steps(3);
}

#[test]
fn the_users_own_place_comes_first_and_folders_open() {
    let mut h = page();
    assert_eq!(h.state().v.here(), (Fat, String::new()));
    let y = |l: &str| h.get_all_by_label(l).map(|n| n.rect().top() as i32).max();
    assert!(y("Your files") < y("System files"));
    assert!(has(&h, "8.59 GB free"));
    // the top: folders first, by name, with what is in them and when
    for l in [
        "projects",
        "samples",
        "readme.txt",
        "1 item",
        "3 items",
        "–",
    ] {
        assert!(h.query_all_by_label(l).next().is_some(), "{l}");
    }
    assert!(has(&h, "Today 12:30"));
    assert!(!has(&h, "loop.wav") && !has(&h, "Back to"));
    assert!(has(&h, "They go into Your files."));
    // two clicks on the way back up are one too many for it: they open nothing there
    open(&mut h, "samples");
    open(&mut h, "Back to Your files");
    assert_eq!(h.state().v.here().1, "");
    // both of a double click in one slow frame
    let at_samples = at(&h, "samples").rect().center();
    h.run_steps(40);
    let button = |pressed| egui::Event::PointerButton {
        pos: at_samples,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let both = [true, false, true, false].map(button);
    h.input_mut().events.extend(both);
    h.run_steps(3);
    assert_eq!(h.state().v.here().1, "samples");
    click(&mut h, "Back to Your files");
    // straight after another click, as when going down two folders in one go
    open(&mut h, "samples");
    let kit = at(&h, "kit").rect().center();
    for pressed in [true, false, true, false] {
        h.event(egui::Event::PointerButton {
            pos: kit,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(3);
    assert_eq!(h.state().v.here().1, "samples/kit");
    click(&mut h, "Back to samples");
    click(&mut h, "Back to Your files");
    // one click selects, two open
    click(&mut h, "samples");
    assert_eq!(h.state().v.picked(), ["samples"]);
    assert_eq!(h.state().v.here().1, "");
    open(&mut h, "samples");
    assert_eq!(h.state().v.here(), (Fat, "samples".into()));
    assert!(
        has(&h, "They go into \u{201c}samples\u{201d}."),
        "where adding goes"
    );
    assert!(has(&h, "Empty") && has(&h, "loop.wav"));
    open(&mut h, "kit");
    assert_eq!(h.state().v.here().1, "samples/kit");
    // the way back: the row, which selects the folder it came from
    click(&mut h, "Back to samples");
    assert_eq!(h.state().v.here().1, "samples");
    assert_eq!(h.state().v.picked(), ["samples/kit"]);
    // and the path's parts
    open(&mut h, "kit");
    click(&mut h, "samples");
    assert_eq!(h.state().v.here().1, "samples");
    // the other place, which says what it is
    click(&mut h, "System files");
    assert_eq!(h.state().v.here(), (Yaffs, String::new()));
    assert!(has(&h, "Changes here can stop it from starting"));
}

/// Adding goes to the folder shown, whatever is selected in it.
#[test]
fn adding_goes_to_the_folder_shown() {
    let mut h = changed_page();
    open(&mut h, "samples");
    click(&mut h, "kit");
    click(&mut h, "Add files…");
    assert_eq!(h.state_mut().events.pop(), Some(StorageEvent::PickFiles));
    h.state_mut().v.ask_add(vec!["/tmp/a.wav".into()]);
    h.run_steps(2);
    assert_eq!(
        edits(&mut h),
        [Edit::Add {
            source: "/tmp/a.wav".into(),
            to: (Fat, "samples/a.wav".into()),
            over: false
        }]
    );
    // from the menu before the storage was read: kept, and added to the top once it is
    let mut h = sized(None, 1000.0, 400.0);
    h.state_mut().v.ask_add(vec!["/tmp/a.wav".into()]);
    h.run_steps(2);
    assert!(h.state().events.is_empty());
    done(&mut h, YOURS);
    assert_eq!(plan::target(&edits(&mut h)[0]).1, "a.wav");
}

#[test]
fn selecting_with_the_mouse_and_the_keys() {
    let mut h = page();
    open(&mut h, "samples");
    click(&mut h, "kit");
    click_with(&mut h, "loop.wav", Modifiers::SHIFT);
    assert_eq!(h.state().v.picked().len(), 3);
    assert!(has(&h, "3 items selected, "));
    click_with(&mut h, "new", Modifiers::COMMAND);
    assert_eq!(h.state().v.picked(), ["samples/kit", "samples/loop.wav"]);
    // the keys: to the first, on by one, extending, all of it
    press(&mut h, Key::Home);
    assert_eq!(h.state().v.picked(), ["samples/kit"]);
    press(&mut h, Key::ArrowDown);
    assert_eq!(h.state().v.picked(), ["samples/new"]);
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().v.picked().len(), 2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run_steps(2);
    assert_eq!(h.state().v.picked().len(), 3);
    // Enter opens one folder
    press(&mut h, Key::Home);
    press(&mut h, Key::Enter);
    assert_eq!(h.state().v.here().1, "samples/kit");
    h.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().v.here().1, "samples");
    // a click on the empty part selects nothing
    let r = h.get_by_label("Files").rect();
    let at = r.center_bottom() - vec2(0.0, 8.0);
    h.hover_at(at);
    h.drag_at(at);
    h.drop_at(at);
    h.run_steps(3);
    assert!(h.state().v.picked().is_empty());
}

/// The browser has the keyboard after a click in it, and gives it back.
#[test]
fn the_keyboard_is_taken_by_a_click_and_given_back() {
    let mut h = page();
    assert!(!h.state().v.has_keys(), "the unit's at first");
    press(&mut h, Key::ArrowDown);
    assert!(h.state().v.picked().is_empty());
    click(&mut h, "samples");
    assert!(h.state().v.has_keys());
    assert!(has(&h, "Typing goes here, not to the unit"));
    // Escape: first the selection, then the keyboard
    press(&mut h, Key::Escape);
    assert!(h.state().v.has_keys() && h.state().v.picked().is_empty());
    press(&mut h, Key::Escape);
    assert!(!h.state().v.has_keys());
    // a name being typed has it, and another tab ends that
    click(&mut h, "New folder");
    assert!(h.state().v.has_keys());
    h.state_mut().v.leave();
    assert!(!h.state().v.has_keys());
    // and a restart
    click(&mut h, "samples");
    h.state_mut().v.restarted();
    assert!(!h.state().v.has_keys());
}

/// A press outside the tab (the face, another tab) gives the keyboard back.
#[test]
fn a_click_elsewhere_gives_the_keyboard_back() {
    let mut v = StorageView::default();
    v.set_listing(listing_of(YOURS, false));
    let mut h = Harness::builder()
        .with_size(vec2(900.0, 500.0))
        .with_context_setup(|ctx| {
            ctx.set_fonts(crate::gui::fonts());
            crate::gui::style(ctx, 1);
        })
        .build_ui_state(
            |ui, v: &mut StorageView| {
                let _ = ui.button("Outside");
                ui.allocate_ui(vec2(900.0, 400.0), |ui| show(ui, v, &mut Vec::new()));
            },
            v,
        );
    h.run_steps(2);
    h.get_by_label("samples").click();
    h.run_steps(2);
    assert!(h.state().has_keys());
    h.get_by_label("Outside").click();
    h.run_steps(2);
    assert!(!h.state().has_keys());
}

#[test]
fn a_right_click_selects_and_offers_what_the_toolbar_does() {
    let mut h = page();
    click(&mut h, "samples");
    menu_on(&mut h, "readme.txt");
    assert_eq!(h.state().v.picked(), ["readme.txt"], "it is selected first");
    for l in ["Open", "Copy path", "Get info"] {
        assert!(has(&h, l), "{l}");
    }
    // the toolbar's and the menu's
    let n: Vec<_> = h
        .query_all_by_label_contains("Rename")
        .map(|n| format!("{:?}", n.accesskit_node().label()))
        .collect();
    assert_eq!(n.len(), 2, "{n:?}");
    assert_eq!(h.query_all_by_label_contains("Delete").count(), 2);
    press(&mut h, Key::Escape);
    assert!(!has(&h, "Copy path"));
    // on one of several selected: they stay selected
    click(&mut h, "samples");
    click_with(&mut h, "projects", Modifiers::COMMAND);
    menu_on(&mut h, "samples");
    assert_eq!(h.state().v.picked().len(), 2);
    press(&mut h, Key::Escape);
    // on the empty part
    let r = h.get_by_label("Files").rect();
    let at = r.center_bottom() - vec2(0.0, 8.0);
    for pressed in [true, false] {
        h.event(egui::Event::PointerMoved(at));
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(3);
    assert!(has(&h, "Select all") && has(&h, "Paste"));
    assert_eq!(h.query_all_by_label("New folder").count(), 2);
    press(&mut h, Key::Escape);
    // on a place
    menu_on(&mut h, "System files");
    assert!(has(&h, "Reset to factory…") && has(&h, "Get info"));
}

/// The first change says once that the unit stops; the later ones just happen.
#[test]
fn the_stop_is_explained_once_for_a_batch() {
    let mut h = page();
    click(&mut h, "readme.txt");
    click(&mut h, "Duplicate");
    assert!(has(&h, "The unit will stop"));
    assert!(h.state().events.is_empty(), "nothing yet");
    press(&mut h, Key::Escape);
    assert!(!has(&h, "The unit will stop") && h.state().events.is_empty());
    click(&mut h, "Duplicate");
    click(&mut h, "Continue");
    let copy = Edit::Copy {
        from: (Fat, "readme.txt".into()),
        to: (Fat, "readme 2.txt".into()),
        over: false,
    };
    assert_eq!(edits(&mut h), [copy]);
    // while it is saved nothing else can be changed
    assert!(has(&h, "Saving the change…"));
    click(&mut h, "Duplicate");
    assert!(h.state().events.is_empty());
    let mut now = YOURS.to_vec();
    now.push("readme 2.txt");
    done(&mut h, &now);
    assert!(has(
        &h,
        "1 change saved. The unit is stopped until you restart it."
    ));
    assert_eq!(
        h.state().v.picked(),
        ["readme 2.txt"],
        "the new one is shown"
    );
    // the next one does not ask
    click(&mut h, "Duplicate");
    assert_eq!(edits(&mut h).len(), 1);
    now.push("readme 3.txt");
    done(&mut h, &now);
    assert!(has(&h, "2 changes saved."));
    click(&mut h, "Restart unit");
    assert_eq!(h.state().events, [StorageEvent::Restart]);
    // running again: the next batch asks again
    h.state_mut().v.restarted();
    h.state_mut().events.clear();
    h.state_mut().v.set_listing(listing_of(&now, false));
    h.run_steps(2);
    assert!(!has(&h, "Restart unit"));
    click(&mut h, "readme.txt");
    click(&mut h, "Duplicate");
    assert!(has(&h, "The unit will stop"));
}

#[test]
fn deleting_always_asks_and_says_what() {
    let mut h = changed_page();
    click(&mut h, "samples");
    press(&mut h, Key::Delete);
    assert!(has(&h, "Delete \u{201c}samples\u{201d}?"));
    assert!(has(&h, "3 files"), "what is in the folder");
    press(&mut h, Key::Escape);
    assert!(h.state().events.is_empty());
    assert_eq!(h.state().v.picked(), ["samples"], "only the question went");
    click_with(&mut h, "readme.txt", Modifiers::COMMAND);
    press(&mut h, Key::Backspace);
    assert!(has(&h, "Delete 2 items?") && has(&h, "readme.txt, samples"));
    press(&mut h, Key::Enter);
    let gone = [(Fat, "readme.txt".to_string()), (Fat, "samples".into())];
    assert_eq!(
        h.state().events,
        [StorageEvent::Run(StorageCommand::Delete {
            items: gone.to_vec()
        })]
    );
}

#[test]
fn a_reset_is_in_more_and_wants_a_click() {
    let mut h = changed_page();
    assert!(!has(&h, "Reset to factory"));
    click(&mut h, "More");
    h.get_by_label_contains("Reset to factory").click();
    h.run_steps(3);
    assert!(has(&h, "every project, sample, preset"));
    press(&mut h, Key::Enter);
    assert!(h.state().events.is_empty(), "not by a key");
    click(&mut h, "Reset to factory");
    assert_eq!(h.state().events, [StorageEvent::Run(StorageCommand::Reset)]);
    // then there is nothing to browse until the restart
    let mut l = listing_of(YOURS, true);
    for v in &mut l.volumes {
        v.listing = Err("reset to factory".into());
    }
    h.state_mut().v.set_listing(l);
    h.run_steps(2);
    assert!(has(&h, "The storage was reset to factory."));
    assert!(has(&h, "Restart the unit to see what is on it."));
}

#[test]
fn renaming_in_the_list() {
    let mut h = changed_page();
    click(&mut h, "readme.txt");
    press(&mut h, Key::F2);
    // the name is selected without its ending
    type_text(&mut h, "notes");
    press(&mut h, Key::Enter);
    let to = |name: &str| Edit::Move {
        from: (Fat, "readme.txt".into()),
        to: (Fat, name.into()),
        over: false,
    };
    assert_eq!(edits(&mut h), [to("notes.txt")]);
    assert!(h.state().v.naming.is_none());
    // letters typed after it are the list's again, and Delete the list's too
    let renamed: Vec<&str> = YOURS
        .iter()
        .map(|n| if *n == "readme.txt" { "notes.txt" } else { n })
        .collect();
    done(&mut h, &renamed);
    assert_eq!(h.state().v.picked(), ["notes.txt"]);

    // a name that is taken or can't be is refused beside the field
    let mut h = changed_page();
    for (name, why) in [("SAMPLES", "is already here"), ("a:b", ":"), ("", "name")] {
        click(&mut h, "projects");
        click(&mut h, "Rename");
        if name.is_empty() {
            press(&mut h, Key::Backspace);
        } else {
            type_text(&mut h, name);
        }
        press(&mut h, Key::Enter);
        assert!(h.state().v.naming.is_some(), "{name}: still being typed");
        let e = h.state().v.name_error().unwrap_or_default();
        assert!(e.contains(why), "{name}: {e}");
        assert!(has(&h, &e), "{name}: shown");
        press(&mut h, Key::Escape);
        assert!(h.state().v.naming.is_none());
        assert!(h.state().events.is_empty(), "{name}");
    }
    // only its capitals: allowed; the same name: nothing to do
    click(&mut h, "projects");
    press(&mut h, Key::F2);
    type_text(&mut h, "Projects");
    press(&mut h, Key::Enter);
    assert_eq!(plan::target(&edits(&mut h)[0]).1, "Projects");
    let mut h = changed_page();
    click(&mut h, "projects");
    press(&mut h, Key::F2);
    press(&mut h, Key::Enter);
    assert!(h.state().events.is_empty());
    // a click elsewhere takes the name as typed
    press(&mut h, Key::F2);
    type_text(&mut h, "sets");
    click(&mut h, "readme.txt");
    assert_eq!(plan::target(&edits(&mut h)[0]).1, "sets");
}

#[test]
fn a_new_folder_is_named_first() {
    let mut h = changed_page();
    open(&mut h, "samples");
    click(&mut h, "New folder");
    assert!(h.state().events.is_empty());
    type_text(&mut h, "drums");
    press(&mut h, Key::Enter);
    assert_eq!(
        edits(&mut h),
        [Edit::NewFolder((Fat, "samples/drums".into()))]
    );
    // given up: nothing is made
    let mut h = changed_page();
    click(&mut h, "New folder");
    press(&mut h, Key::Escape);
    assert!(h.state().events.is_empty() && h.state().v.naming.is_none());
}

#[test]
fn a_taken_name_asks() {
    let mut h = changed_page();
    let add = |h: &mut Page| {
        h.state_mut()
            .v
            .ask_add(vec!["/x/README.TXT".into(), "/x/new.wav".into()]);
        h.run_steps(3);
        assert!(has(h, "\u{201c}README.TXT\u{201d} is already there"));
    };
    add(&mut h);
    click(&mut h, "Skip");
    let e = edits(&mut h);
    assert_eq!((e.len(), plan::target(&e[0]).1.as_str()), (1, "new.wav"));
    done(&mut h, &[YOURS, &["new.wav"]].concat());
    // both are there now: one answer for all
    add(&mut h);
    click(&mut h, "Do the same for 1 name more");
    click(&mut h, "Replace");
    let e = edits(&mut h);
    assert!(e.iter().all(|e| matches!(e, Edit::Add { over: true, .. })));
    assert_eq!(e.len(), 2);
    done(&mut h, YOURS);
    add(&mut h);
    // Enter keeps both
    press(&mut h, Key::Enter);
    assert_eq!(plan::target(&edits(&mut h)[0]).1, "README 2.TXT");
    done(&mut h, &[YOURS, &["x"]].concat());
    add(&mut h);
    click(&mut h, "Cancel");
    assert!(h.state().events.is_empty());
}

#[test]
fn moving_by_the_dialog() {
    let mut h = changed_page();
    click(&mut h, "readme.txt");
    click(&mut h, "Move to…");
    assert!(has(&h, "Move \u{201c}readme.txt\u{201d} to"));
    click(&mut h, "Open samples");
    click(&mut h, "Move to kit");
    click(&mut h, "Move to \u{201c}kit\u{201d}");
    let e = edits(&mut h);
    assert_eq!(
        e,
        [Edit::Move {
            from: (Fat, "readme.txt".into()),
            to: (Fat, "samples/kit/readme.txt".into()),
            over: false
        }]
    );
}

fn drag(h: &mut Page, from: &str, to: &str) {
    let (a, b) = (at(h, from).rect().center(), at(h, to).rect().center());
    h.hover_at(a);
    h.step();
    h.drag_at(a);
    h.step();
    h.hover_at(a + vec2(12.0, 0.0));
    h.step();
    h.hover_at(b);
    h.run_steps(2);
}

#[test]
fn dragging_rows_onto_a_folder_the_path_or_a_place() {
    let mut h = changed_page();
    let up = |h: &mut Page| {
        let at = h.input().events.len();
        assert_eq!(at, 0);
        let p = h.ctx.pointer_latest_pos().unwrap();
        h.drop_at(p);
        h.run_steps(3);
    };
    drag(&mut h, "readme.txt", "samples");
    assert!(h.state().events.is_empty(), "not before it is let go");
    up(&mut h);
    let e = edits(&mut h);
    assert_eq!(plan::target(&e[0]).1, "samples/readme.txt");
    done(&mut h, YOURS);
    // up by the path, and to the other place
    open(&mut h, "samples");
    h.state_mut().v.saving = None;
    drag(&mut h, "loop.wav", "Back to Your files");
    up(&mut h);
    assert_eq!(plan::target(&edits(&mut h)[0]).1, "loop.wav");
    h.state_mut().v.saving = None;
    drag(&mut h, "loop.wav", "System files");
    up(&mut h);
    assert_eq!(plan::target(&edits(&mut h)[0]), &(Yaffs, "loop.wav".into()));
    // a folder onto itself is nothing
    h.state_mut().v.saving = None;
    drag(&mut h, "kit", "loop.wav");
    up(&mut h);
    assert!(h.state().events.is_empty());
}

#[test]
fn copying_and_pasting_here() {
    let mut h = changed_page();
    click(&mut h, "readme.txt");
    h.event(egui::Event::Copy);
    h.run_steps(2);
    open(&mut h, "samples");
    // something else copied since is not pasted
    h.event(egui::Event::Paste("hello".into()));
    h.run_steps(2);
    assert!(h.state().events.is_empty());
    h.event(egui::Event::Paste("/fat32/readme.txt".into()));
    h.run_steps(2);
    assert_eq!(
        edits(&mut h),
        [Edit::Copy {
            from: (Fat, "readme.txt".into()),
            to: (Fat, "samples/readme.txt".into()),
            over: false
        }]
    );
}

#[test]
fn searching_the_place() {
    let mut h = page();
    click(&mut h, "Search");
    type_text(&mut h, "K");
    for l in ["kit", "kick.wav", "samples › kit", "2 found in Your files"] {
        assert!(has(&h, l), "{l}");
    }
    assert!(!has(&h, "readme.txt"));
    type_text(&mut h, "zz");
    assert!(has(
        &h,
        "Nothing in Your files is called \u{201c}Kzz\u{201d}"
    ));
    click(&mut h, "Clear search");
    assert!(has(&h, "readme.txt"));
    // a folder found opens as any other
    click(&mut h, "Search");
    type_text(&mut h, "kit");
    open(&mut h, "kit");
    assert_eq!(h.state().v.here().1, "samples/kit");
    assert!(h.state().v.search.is_empty());
}

#[test]
fn sorting_by_the_headings() {
    let mut h = page();
    open(&mut h, "samples");
    open(&mut h, "kit");
    let names = |h: &Page| {
        let t = h.state().v.tree().unwrap();
        let r = h.state().v.rows();
        r.iter()
            .map(|&i| t.nodes[i].name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&h), ["kick.wav", "snare.wav"]);
    click(&mut h, "Sort by Name");
    assert_eq!(names(&h), ["snare.wav", "kick.wav"]);
    click(&mut h, "Sort by Size");
    assert_eq!(names(&h), ["kick.wav", "snare.wav"]);
    click(&mut h, "Sort by Modified (UTC)");
    assert_eq!(names(&h), ["snare.wav", "kick.wav"], "the older first");
}

/// Every state with nothing to list says what to do next.
#[test]
fn nothing_to_list_says_what_to_do() {
    let mut h = page();
    open(&mut h, "samples");
    open(&mut h, "new");
    assert!(has(&h, "This folder is empty") && has(&h, "Press Add files"));
    let mut h = sized(None, 1000.0, 400.0);
    assert!(has(&h, "Reading the storage"));
    h.state_mut().v.hear("storage: unsupported: no card");
    h.run_steps(2);
    assert!(has(&h, "no storage to show") && has(&h, "Settings tab"));
    for (e, title, then) in [
        (
            "not formatted yet (x)",
            "not ready yet",
            "Let it finish starting",
        ),
        ("bad sector", "can't be read", "Restart the unit"),
    ] {
        let mut l = listing_of(YOURS, false);
        l.volumes[1].listing = Err(e.into());
        let mut h = sized(Some(l), 1000.0, 400.0);
        assert!(has(&h, title) && has(&h, then), "{e}");
        click(&mut h, "Look again");
        assert_eq!(h.state().events, [StorageEvent::Look]);
        assert!(!h.state().v.listed());
    }
}

#[test]
fn a_failure_is_shown_and_ends_the_wait() {
    let mut h = changed_page();
    click(&mut h, "readme.txt");
    click(&mut h, "Duplicate");
    h.state_mut().events.clear();
    h.state_mut().v.hear("storage: failed: not enough space");
    h.run_steps(2);
    assert!(has(&h, "Nothing was changed: not enough space"));
    assert!(h.state().v.change_state().is_ok());
    click(&mut h, "Dismiss");
    assert!(!has(&h, "Nothing was changed"));
}

/// What a new listing does to where the user is.
#[test]
fn a_new_listing_keeps_the_place_and_drops_what_is_gone() {
    let mut h = page();
    open(&mut h, "samples");
    open(&mut h, "kit");
    click(&mut h, "kick.wav");
    let without = |gone: &str| -> Vec<&str> {
        let l = YOURS.iter().copied();
        l.filter(|n| !n.starts_with(gone)).collect()
    };
    h.state_mut()
        .v
        .set_listing(listing_of(&without("samples/kit/kick"), false));
    assert_eq!(h.state().v.here().1, "samples/kit");
    assert!(h.state().v.picked().is_empty());
    h.state_mut()
        .v
        .set_listing(listing_of(&without("samples/"), false));
    assert_eq!(h.state().v.here().1, "", "the nearest folder still there");
}

/// The tab stays inside the width it is given: the side panel is resizable and grows to its
/// content, so a row a few points wider than the panel widened it on every frame until the
/// window's display was pushed aside (seen in the window on the first click of the tab).
#[test]
fn the_tab_fits_the_width_it_is_given() {
    let long = "a-very-long-sample-name-that-will-not-fit-the-column-of-a-narrow-window.wav";
    for width in [320.0f32, 420.0, 560.0, 700.0, 1200.0] {
        let mut h = sized(
            Some(listing_of(&[YOURS, &[long]].concat(), true)),
            width,
            400.0,
        );
        let room = width - 16.0;
        assert!(h.state().used <= room + 0.5, "{} of {room}", h.state().used);
        click(&mut h, long);
        press(&mut h, Key::F2);
        type_text(&mut h, "a:b");
        assert!(h.state().used <= room + 0.5, "naming at {width}");
        // the two places side by side or one under the other, not one on the other
        let place = |l| h.get_all_by_label(l).next().unwrap().rect().shrink(0.5);
        assert!(!place("Your files").intersects(place("System files")));
        // every button of the toolbar is inside it, whole
        for l in ["Add files…", "New folder", "Rename", "Delete…", "More"] {
            let r = h.get_by_label(l).rect();
            assert!(
                r.right() <= width && r.left() >= 0.0,
                "{l} at {width}: {r:?}"
            );
        }
    }
}

#[test]
fn dates_and_paths_in_words() {
    assert_eq!(date_text(NOW - 60, NOW), "Today 14:29");
    assert_eq!(date_text(NOW - 86_400, NOW), "Yesterday 14:30");
    assert_eq!(date_text(NOW - 40 * 86_400, NOW), "2 Nov 2026");
    for t in [0, 86_399, 315_532_800] {
        assert_eq!(date_text(t, NOW), "–", "{t}");
    }
    assert_eq!(
        unit_path(&(Fat, "samples/a.wav".into())),
        "/fat32/samples/a.wav"
    );
    assert_eq!(unit_path(&(Yaffs, "content".into())), "/yaffs2/content");
}

/// Pictures of the page's states, for looking at: `EMU_XY_SHOTS=DIR cargo test -p frontend
/// pictures` (nothing without it).
#[test]
fn pictures_of_the_states() {
    let Some(dir) = std::env::var_os("EMU_XY_SHOTS").map(PathBuf::from) else {
        return;
    };
    let many: Vec<String> = (1..40)
        .map(|i| format!("samples/kit/take-{i:02}.wav"))
        .collect();
    let mut all = YOURS.to_vec();
    all.extend(many.iter().map(String::as_str));
    // only these, when named: `EMU_XY_SHOTS_ONLY=list,rename`
    let only = std::env::var("EMU_XY_SHOTS_ONLY").ok();
    let shot = |name: &str, size: (f32, f32), changed: bool, steps: &dyn Fn(&mut Page)| {
        if only
            .as_ref()
            .is_some_and(|o| !o.split(',').any(|x| x == name))
        {
            return;
        }
        let mut h = sized(Some(listing_of(&all, changed)), size.0, size.1);
        steps(&mut h);
        // at two pixels a point, so with a new atlas, which the painter needs whole
        let ctx = h.ctx.clone();
        let st = h.state_mut();
        let mut p = crate::gui::soft::Painter::new();
        let (w, ht, px) = crate::gui::soft::render(&ctx, &mut p, size, 2.0, |ui| {
            egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                show(ui, &mut st.v, &mut st.events);
            });
        });
        let png = crate::png::encode_deflated(w, ht, &px);
        std::fs::write(dir.join(format!("{name}.png")), png).unwrap();
    };
    let wide = (1184.0, 390.0);
    shot("list", wide, false, &|h| open(h, "samples"));
    shot("selection", wide, false, &|h| {
        open(h, "samples");
        open(h, "kit");
        click(h, "kick.wav");
        click_with(h, "take-03.wav", Modifiers::SHIFT);
    });
    shot("context-menu", wide, false, &|h| menu_on(h, "samples"));
    shot("empty-menu", wide, false, &|h| {
        open(h, "samples");
        open(h, "new");
        menu_on(h, "Files");
    });
    shot("more-menu", wide, true, &|h| click(h, "More"));
    shot("rename", wide, true, &|h| {
        click(h, "readme.txt");
        press(h, Key::F2);
    });
    shot("rename-refused", wide, true, &|h| {
        click(h, "projects");
        press(h, Key::F2);
        type_text(h, "Samples");
    });
    shot("new-folder", wide, true, &|h| {
        open(h, "samples");
        click(h, "New folder");
    });
    shot("collision", wide, true, &|h| {
        h.state_mut()
            .v
            .ask_add(vec!["/x/readme.txt".into(), "/x/samples".into()]);
        h.run_steps(3);
    });
    shot("first-change", wide, false, &|h| {
        click(h, "readme.txt");
        click(h, "Duplicate");
    });
    shot("delete", wide, false, &|h| {
        click(h, "samples");
        press(h, Key::Delete);
    });
    shot("move", wide, true, &|h| {
        click(h, "readme.txt");
        click(h, "Move to…");
        click(h, "Open samples");
        click(h, "Move to kit");
    });
    shot("drag", wide, true, &|h| drag(h, "readme.txt", "samples"));
    shot("info", wide, false, &|h| {
        menu_on(h, "samples");
        click(h, "Get info");
    });
    shot("reset", wide, true, &|h| {
        h.state_mut().v.ask_reset();
        h.run_steps(3);
    });
    shot("pending", wide, true, &|h| {
        h.state_mut().v.changes = 2;
        h.run_steps(2);
    });
    shot("failure", wide, true, &|h| {
        h.state_mut()
            .v
            .hear("storage: failed: take.wav: not enough space: 9 GB needed, 8.59 GB free");
        h.run_steps(2);
    });
    shot("empty", wide, false, &|h| {
        open(h, "samples");
        open(h, "new");
    });
    shot("search", wide, false, &|h| {
        click(h, "Search");
        type_text(h, "ki");
    });
    shot("system", wide, false, &|h| click(h, "System files"));
    let narrow = (430.0, 390.0);
    shot("narrow", narrow, true, &|h| open(h, "samples"));
    shot("narrow-search", narrow, false, &|h| {
        click(h, "Search");
        type_text(h, "ki");
    });
}
