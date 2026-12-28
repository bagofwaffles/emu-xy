//! The window's menus as data: one tree ([`tree`]) of every window command with its
//! hotkey and its check, drawn as egui's menu bar in the window on Linux and Windows
//! (`crate::gui::window`) and built as the native menu bar on macOS (`crate::gui::native_menu`).
//! An item's [`Action`] becomes the same [`UiEvent`]s whichever menu it was chosen from
//! ([`events`]), so a menu item, a panel button and a hotkey all reach the window's one handler.

use std::path::PathBuf;

use super::dialog;
use super::panel::PanelEvent;
use super::storage::StorageEvent;
use super::window::{Switches, Tab, UiEvent};
use crate::runner::Status;
use crate::settings::AudioView;
use crate::ui::{DisplayZoom, Hotkey};
use crate::view::Orientation;

/// What a menu item does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// What its hotkey does (with Shift: as Ctrl+Shift+G).
    Hotkey(Hotkey, bool),
    /// Show this tab of the panel.
    Tab(Tab),
    /// A file dialog, then that.
    SaveSnapshotAs,
    LoadSnapshotFrom,
    ReplayFrom,
    /// The display's zoom: as many Ctrl+Z steps as it takes.
    Zoom(DisplayZoom),
    /// The Audio section's view.
    AudioView(AudioView),
    /// File > Add files to storage…: the Storage tab, then its file dialog.
    AddToStorage,
    /// File > Reset storage to factory…: the Storage tab, then its question.
    ResetStorage,
    Settings,
    CheckUpdates,
    About,
    DefaultSize,
}

/// One item: an id (stable; the native menu's), what it says, its hotkey as text
/// (`Ctrl+Shift+G`; empty: none), its check (`None`: not a check item), whether it applies now
/// (egui leaves it out, the native menu shows it disabled), and what it does.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: &'static str,
    pub label: String,
    pub keys: &'static str,
    pub checked: Option<bool>,
    pub shown: bool,
    pub action: Action,
}

/// An item or a separator.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item(Item),
    Separator,
}

/// A menu of the bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub title: &'static str,
    pub entries: Vec<Entry>,
}

impl Menu {
    /// The items, without the separators.
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Item(i) => Some(i),
            Entry::Separator => None,
        })
    }
}

/// What the menus show checked or as they are.
#[derive(Clone, Copy, Debug)]
pub struct State<'a> {
    pub status: &'a Status,
    pub tab: Tab,
    /// The panel shown.
    pub panel: bool,
    pub switches: Switches,
    pub audio_view: AudioView,
}

/// The id the native application menu's Quit has (Cmd+Q): what Ctrl+Q does.
pub const APP_QUIT: &str = "app.quit";
/// Two items that macOS has in the application's own menu, not in ours.
pub const SETTINGS: &str = "tools.settings";
pub const ABOUT: &str = "help.about";

fn item(
    id: &'static str,
    label: impl Into<String>,
    keys: &'static str,
    checked: Option<bool>,
    action: Action,
) -> Entry {
    Entry::Item(Item {
        id,
        label: label.into(),
        keys,
        checked,
        shown: true,
        action,
    })
}

fn only_if(e: Entry, shown: bool) -> Entry {
    match e {
        Entry::Item(i) => Entry::Item(Item { shown, ..i }),
        s => s,
    }
}

fn hk(h: Hotkey) -> Action {
    Action::Hotkey(h, false)
}

/// What the TX-6's machine does not do: it has no snapshots, no recordings, no storage or
/// debugger to look into, and one display, in its drawing.
const NOT_TX6: [&str; 21] = [
    "emu.reload",
    "file.save",
    "file.load",
    "file.save_as",
    "file.load_from",
    "file.record",
    "file.replay",
    "file.replay_from",
    "file.storage_add",
    "file.storage_reset",
    "tools.storage",
    "view.zoom0",
    "view.zoom1",
    "view.zoom15",
    "view.zoom2",
    "view.zoom_next",
    "view.raw",
    "view.swap",
    "view.invert",
    "tools.debugger",
    "tools.step",
];

/// The menu bar: Emulator, File, View, Tools, Help.
pub fn tree(s: &State) -> Vec<Menu> {
    let mut all = every(s);
    if !s.status.model.on_the_board() {
        for e in all.iter_mut().flat_map(|m| &mut m.entries) {
            match e {
                Entry::Item(i) if NOT_TX6.contains(&i.id) => i.shown = false,
                Entry::Item(i) if i.id == "tools.monitors" => {
                    i.label = Tab::Monitors.name(s.status.model).into();
                }
                Entry::Item(i) if i.id == "emu.bootloader" => {
                    i.label = "Restart in update mode".into();
                }
                _ => {}
            }
        }
    }
    all
}

/// Whether what `h` does applies to the unit in `s`: its menu item is shown, or it has none.
pub fn applies(h: Hotkey, s: &State) -> bool {
    let all = tree(s);
    let mut of = all
        .iter()
        .flat_map(Menu::items)
        .filter(|i| i.action == hk(h))
        .peekable();
    of.peek().is_none() || of.any(|i| i.shown)
}

fn every(s: &State) -> Vec<Menu> {
    use Entry::Separator;
    let st = s.status;
    let sw = s.switches;
    let emulator = vec![
        item(
            "emu.pause",
            if st.paused { "Resume" } else { "Pause" },
            "Ctrl+Space",
            None,
            hk(Hotkey::TogglePause),
        ),
        item(
            "emu.pacing",
            "Real-time pacing",
            "Ctrl+T",
            Some(st.throttled),
            hk(Hotkey::ToggleThrottle),
        ),
        Separator,
        item(
            "emu.restart",
            "Restart",
            "Ctrl+Shift+R",
            None,
            hk(Hotkey::Restart),
        ),
        item(
            "emu.bootloader",
            "Restart into bootloader",
            "Ctrl+Shift+U",
            None,
            hk(Hotkey::RestartBootloader),
        ),
        item(
            "emu.reload",
            "Reload images and boot",
            "Ctrl+Shift+B",
            None,
            hk(Hotkey::Reload),
        ),
        only_if(
            item(
                "emu.rewind",
                "Back one second",
                "Ctrl+Shift+Left",
                None,
                hk(Hotkey::Rewind),
            ),
            st.rewind.is_some(),
        ),
        Separator,
        item(
            "emu.quit",
            if sw.attached {
                "Detach and close"
            } else {
                "Quit"
            },
            "Ctrl+Q",
            None,
            hk(Hotkey::Quit),
        ),
        only_if(
            item(
                "emu.stop",
                "Stop the emulator and quit",
                "Ctrl+Shift+Q",
                None,
                hk(Hotkey::QuitEmulator),
            ),
            sw.attached,
        ),
    ];
    let file = vec![
        item(
            "file.save",
            "Save snapshot",
            "Ctrl+S",
            None,
            hk(Hotkey::SaveSnapshot),
        ),
        item(
            "file.load",
            "Load snapshot",
            "Ctrl+L",
            None,
            hk(Hotkey::LoadSnapshot),
        ),
        item(
            "file.save_as",
            "Save snapshot as…",
            "",
            None,
            Action::SaveSnapshotAs,
        ),
        item(
            "file.load_from",
            "Load snapshot from…",
            "",
            None,
            Action::LoadSnapshotFrom,
        ),
        Separator,
        item(
            "file.record",
            if st.recording {
                "Stop recording inputs"
            } else {
                "Record inputs"
            },
            "Ctrl+R",
            Some(st.recording),
            hk(Hotkey::ToggleRecord),
        ),
        item(
            "file.replay",
            "Replay the recording",
            "Ctrl+P",
            None,
            hk(Hotkey::Replay),
        ),
        item(
            "file.replay_from",
            "Replay a recording from…",
            "",
            None,
            Action::ReplayFrom,
        ),
        Separator,
        item(
            "file.shot",
            "Screenshot of the display",
            "Ctrl+G",
            None,
            hk(Hotkey::Screenshot),
        ),
        item(
            "file.shot_window",
            "Screenshot of the window",
            "Ctrl+Shift+G",
            None,
            Action::Hotkey(Hotkey::Screenshot, true),
        ),
        item(
            "file.video",
            if st.video.is_some() {
                "Stop the video"
            } else {
                "Record video"
            },
            "Ctrl+V",
            Some(st.video.is_some()),
            hk(Hotkey::ToggleVideo),
        ),
        Separator,
        item(
            "file.storage_add",
            "Add files to storage…",
            "",
            None,
            Action::AddToStorage,
        ),
        item(
            "file.storage_reset",
            "Reset storage to factory…",
            "",
            None,
            Action::ResetStorage,
        ),
    ];
    let mut view = vec![
        item(
            "view.panel",
            "Panel",
            "Ctrl+D",
            Some(s.panel),
            hk(Hotkey::TogglePanel),
        ),
        item(
            "view.size",
            "Default window size",
            "",
            None,
            Action::DefaultSize,
        ),
        Separator,
    ];
    for (id, z, name) in [
        ("view.zoom0", DisplayZoom::Off, "No large display"),
        ("view.zoom1", DisplayZoom::X1, "Large display 1x"),
        ("view.zoom15", DisplayZoom::X1_5, "Large display 1.5x"),
        ("view.zoom2", DisplayZoom::X2, "Large display 2x"),
    ] {
        view.push(item(id, name, "", Some(sw.zoom == z), Action::Zoom(z)));
    }
    view.extend([
        item(
            "view.zoom_next",
            "Next large display",
            "Ctrl+Z",
            None,
            hk(Hotkey::CycleZoom),
        ),
        Separator,
        item(
            "view.raw",
            "Raw panel (portrait)",
            "Ctrl+O",
            Some(sw.orientation == Orientation::Panel),
            hk(Hotkey::CycleOrientation),
        ),
        item(
            "view.swap",
            "Swap red and blue",
            "Ctrl+B",
            Some(sw.swap_rb),
            hk(Hotkey::SwapRb),
        ),
        item(
            "view.invert",
            "Invert",
            "Ctrl+I",
            Some(sw.invert),
            hk(Hotkey::Invert),
        ),
        Separator,
        item(
            "view.spectrum",
            "Audio spectrum (not the waveform)",
            "",
            Some(s.audio_view == AudioView::Spectrum),
            Action::AudioView(s.audio_view.other()),
        ),
    ]);
    let tools = vec![
        item(
            "tools.monitors",
            "Monitors",
            "",
            Some(s.tab == Tab::Monitors && s.panel),
            Action::Tab(Tab::Monitors),
        ),
        item(
            "tools.storage",
            "Storage",
            "",
            Some(s.tab == Tab::Storage && s.panel),
            Action::Tab(Tab::Storage),
        ),
        item(
            "tools.debugger",
            "Debugger",
            "Ctrl+E",
            Some(s.tab == Tab::Debugger && s.panel),
            hk(Hotkey::Debugger),
        ),
        item(
            "tools.keys",
            "Key editor",
            "Ctrl+K",
            Some(s.tab == Tab::Keys && s.panel),
            hk(Hotkey::ToggleKeyEditor),
        ),
        Separator,
        item(
            "tools.step",
            "Step one instruction",
            "Ctrl+N",
            None,
            hk(Hotkey::Step),
        ),
        Separator,
        item(SETTINGS, "Settings", "", None, Action::Settings),
    ];
    let help = vec![
        item(
            "help.keys",
            "Keys and shortcuts",
            "Ctrl+H",
            Some(sw.help),
            hk(Hotkey::ToggleHelp),
        ),
        item(
            "help.updates",
            "Check for updates",
            "",
            None,
            Action::CheckUpdates,
        ),
        Separator,
        item(ABOUT, "About emu-xy", "", None, Action::About),
    ];
    vec![
        Menu {
            title: "Emulator",
            entries: emulator,
        },
        Menu {
            title: "File",
            entries: file,
        },
        Menu {
            title: "View",
            entries: view,
        },
        Menu {
            title: "Tools",
            entries: tools,
        },
        Menu {
            title: "Help",
            entries: help,
        },
    ]
}

/// The item with `id` in `tree`.
pub fn find<'a>(tree: &'a [Menu], id: &str) -> Option<&'a Item> {
    tree.iter().flat_map(Menu::items).find(|i| i.id == id)
}

/// What choosing `a` asks the window for, the zoom set being `zoom` (a file dialog runs here).
pub fn events(a: Action, zoom: DisplayZoom) -> Vec<UiEvent> {
    let one = |e| vec![e];
    match a {
        Action::Hotkey(h, shift) => one(UiEvent::Hotkey(h, shift)),
        Action::Tab(t) => one(UiEvent::Tab(t)),
        Action::Zoom(z) => {
            // Ctrl+Z cycles: as many steps as it takes to get there
            let mut out = Vec::new();
            let mut at = zoom;
            while at != z {
                out.push(UiEvent::Hotkey(Hotkey::CycleZoom, false));
                at = at.next();
            }
            out
        }
        Action::AudioView(v) => one(UiEvent::Panel(PanelEvent::AudioView(v))),
        Action::AddToStorage => vec![
            UiEvent::Tab(Tab::Storage),
            UiEvent::Storage(StorageEvent::PickFiles),
        ],
        Action::ResetStorage => vec![
            UiEvent::Tab(Tab::Storage),
            UiEvent::Storage(StorageEvent::AskReset),
        ],
        Action::Settings => one(UiEvent::OpenSettings),
        Action::CheckUpdates => one(UiEvent::CheckUpdates),
        Action::About => one(UiEvent::About(true)),
        Action::DefaultSize => one(UiEvent::DefaultSize),
        Action::SaveSnapshotAs => pick(
            dialog::save_file(
                rfd::FileDialog::new()
                    .add_filter("snapshot", &["snap"])
                    .set_file_name("emu-xy.snap"),
            ),
            UiEvent::SaveSnapshotAs,
        ),
        Action::LoadSnapshotFrom => pick(
            dialog::pick_file(rfd::FileDialog::new().add_filter("snapshot", &["snap"])),
            UiEvent::LoadSnapshotFrom,
        ),
        Action::ReplayFrom => pick(
            dialog::pick_file(rfd::FileDialog::new().add_filter("input script", &["rec", "txt"])),
            UiEvent::ReplayFrom,
        ),
    }
}

fn pick(p: Option<PathBuf>, e: fn(PathBuf) -> UiEvent) -> Vec<UiEvent> {
    p.map(e).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(status: &Status) -> State<'_> {
        State {
            status,
            tab: Tab::Monitors,
            panel: true,
            switches: Switches::default(),
            audio_view: AudioView::Waveform,
        }
    }

    #[test]
    fn the_tree_has_every_command_once_with_its_hotkey() {
        let s = Status::default();
        let t = tree(&state(&s));
        let titles: Vec<_> = t.iter().map(|m| m.title).collect();
        assert_eq!(titles, ["Emulator", "File", "View", "Tools", "Help"]);
        let items: Vec<&Item> = t.iter().flat_map(Menu::items).collect();
        // ids and hotkeys are unique (the native menu's key equivalents)
        let mut ids: Vec<_> = items.iter().map(|i| i.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), items.len());
        let mut keys: Vec<_> = items
            .iter()
            .map(|i| i.keys)
            .filter(|k| !k.is_empty())
            .collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "a hotkey on two items");
        // every hotkey the menus name is the one `ui::hotkey_with` gives for it
        for i in &items {
            if let (Some(rest), Action::Hotkey(h, shift)) = (i.keys.strip_prefix("Ctrl+"), i.action)
            {
                let (sh, key) = match rest.strip_prefix("Shift+") {
                    Some(k) => (true, k),
                    None => (false, rest),
                };
                assert!(sh || !shift, "{}", i.id);
                assert_eq!(
                    crate::ui::hotkey_with(key, sh),
                    Some(h),
                    "{}: {}",
                    i.id,
                    i.keys
                );
            }
        }
        // the checks follow the state
        let find = |t: &[Menu], id: &str| find(t, id).cloned().unwrap();
        assert_eq!(find(&t, "view.panel").checked, Some(true));
        assert_eq!(
            find(&t, "view.zoom0").checked,
            Some(true),
            "the default: off"
        );
        assert_eq!(find(&t, "view.spectrum").checked, Some(false));
        assert!(!find(&t, "emu.rewind").shown, "no rewind ring");
        assert!(!find(&t, "emu.stop").shown, "not attached");
        let mut st = state(&s);
        st.audio_view = AudioView::Spectrum;
        st.switches.attached = true;
        st.panel = false;
        let t2 = tree(&st);
        assert_eq!(find(&t2, "view.spectrum").checked, Some(true));
        assert_eq!(
            find(&t2, "view.spectrum").action,
            Action::AudioView(AudioView::Waveform)
        );
        assert_eq!(find(&t2, "view.panel").checked, Some(false));
        assert_eq!(find(&t, "tools.storage").action, Action::Tab(Tab::Storage));
        assert_eq!(
            events(Action::AddToStorage, DisplayZoom::X2),
            vec![
                UiEvent::Tab(Tab::Storage),
                UiEvent::Storage(StorageEvent::PickFiles)
            ]
        );
        assert_eq!(find(&t2, "emu.quit").label, "Detach and close");
        assert!(find(&t2, "emu.stop").shown);
    }

    #[test]
    fn a_zoom_item_steps_the_cycle_to_its_zoom() {
        assert_eq!(
            events(Action::Zoom(DisplayZoom::X1), DisplayZoom::X1_5),
            vec![UiEvent::Hotkey(Hotkey::CycleZoom, false); 3]
        );
        assert_eq!(
            events(Action::Zoom(DisplayZoom::Off), DisplayZoom::X2),
            vec![UiEvent::Hotkey(Hotkey::CycleZoom, false)]
        );
        assert!(events(Action::Zoom(DisplayZoom::X2), DisplayZoom::X2).is_empty());
        assert_eq!(
            events(Action::AudioView(AudioView::Spectrum), DisplayZoom::X2),
            vec![UiEvent::Panel(PanelEvent::AudioView(AudioView::Spectrum))]
        );
    }
}
