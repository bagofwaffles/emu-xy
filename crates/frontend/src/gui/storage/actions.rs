//! What can be done in the file browser: one table of actions with their labels, their hover
//! texts and when each is possible, from which the toolbar, the right-click menus and the
//! shortcuts are all made, so they cannot say different things.

/// Something the file browser does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Open,
    AddFiles,
    AddFolder,
    NewFolder,
    Rename,
    Duplicate,
    MoveTo,
    Save,
    Delete,
    Copy,
    Paste,
    CopyPath,
    Info,
    SelectAll,
    Reset,
}

use Action::*;

/// A group of actions; the groups of a menu have a line between them.
type Groups = &'static [&'static [Action]];

/// The toolbar, and its More menu.
pub const TOOLBAR: Groups = &[
    &[AddFiles, AddFolder, NewFolder],
    &[Rename, Duplicate, MoveTo, Save, Delete],
];
pub const MORE: Groups = &[&[Copy, Paste, SelectAll], &[CopyPath, Info], &[Reset]];
/// The right-click menus: on a file or folder, on the empty part of the page, on a place.
pub const ON_ENTRY: Groups = &[
    &[Open],
    &[Save],
    &[Rename, Duplicate, MoveTo],
    &[Copy, CopyPath, Info],
    &[Delete],
];
pub const ON_EMPTY: Groups = &[&[AddFiles, AddFolder, NewFolder], &[Paste, SelectAll]];
pub const ON_YOUR_FILES: Groups = &[&[Open, Info]];
pub const ON_SYSTEM_FILES: Groups = &[&[Open, Info], &[Reset]];

/// The computer as a label names it.
pub const COMPUTER: &str = if cfg!(target_os = "macos") {
    "Mac"
} else {
    "computer"
};

/// Why something cannot be done now, in words for a hover text.
pub type Why = &'static str;

/// What the actions depend on.
#[derive(Clone, Debug)]
pub struct Facts {
    /// Whether the storage can be changed at all now.
    pub change: Result<(), Why>,
    /// Whether the place shown could be read.
    pub readable: bool,
    /// How many entries are selected, and whether it is one folder.
    pub selected: usize,
    pub one_folder: bool,
    /// The selection holds a link, or a folder the file system keeps for itself.
    pub link: bool,
    pub fixed: bool,
    /// The rows shown.
    pub rows: usize,
    /// Something was copied to paste.
    pub copied: bool,
    /// There is something a reset would undo.
    pub changed_since_factory: bool,
    /// The actions are a place's, not the selection's.
    pub place: bool,
}

const NOTHING: Why = "Select a file or folder first";
const UNREADABLE: Why = "This place can't be read yet";
const FIXED: Why = "The unit's file system needs this folder";
const LINK: Why = "This is a link, not a file";

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Open => "Open",
            AddFiles => "Add files…",
            AddFolder => "Add folder…",
            NewFolder => "New folder",
            Rename => "Rename",
            Duplicate => "Duplicate",
            MoveTo => "Move to…",
            Save if cfg!(target_os = "macos") => "Save to Mac…",
            Save => "Save to computer…",
            Delete => "Delete…",
            Copy => "Copy",
            Paste => "Paste",
            CopyPath => "Copy path",
            Info => "Get info",
            SelectAll => "Select all",
            Reset => "Reset to factory…",
        }
    }

    /// The shortcut as a menu shows it.
    pub fn keys(self) -> &'static str {
        let mac = cfg!(target_os = "macos");
        match self {
            Open => "Enter",
            Rename => "F2",
            Delete => "Delete",
            Copy if mac => "Cmd+C",
            Copy => "Ctrl+C",
            Paste if mac => "Cmd+V",
            Paste => "Ctrl+V",
            SelectAll if mac => "Cmd+A",
            SelectAll => "Ctrl+A",
            _ => "",
        }
    }

    /// The hover text while it can be done; `here` names the folder shown.
    pub fn hint(self, here: &str) -> String {
        match self {
            Open => "Open it".into(),
            AddFiles => format!("Copy files from the {COMPUTER} into {here}"),
            AddFolder => format!("Copy a folder from the {COMPUTER} into {here}"),
            NewFolder => format!("Make a folder in {here}"),
            Rename => "Give it another name".into(),
            Duplicate => "Make a copy beside it".into(),
            MoveTo => "Move the selection to another folder".into(),
            Save => format!("Copy the selection to a folder on the {COMPUTER}"),
            Delete => "Delete the selection from the unit".into(),
            Copy => "Copy the selection, to paste it in another folder here".into(),
            Paste => format!("Put what was copied into {here}"),
            CopyPath => "Copy where it is on the unit, as text".into(),
            Info => "Size, date and where it is".into(),
            SelectAll => "Select everything shown".into(),
            Reset => "Delete everything you and the unit have saved".into(),
        }
    }

    /// Whether it can be done now, or why not.
    pub fn can(self, f: &Facts) -> Result<(), Why> {
        let some = if f.selected == 0 {
            Err(NOTHING)
        } else {
            Ok(())
        };
        let one = match f.selected {
            0 => Err(NOTHING),
            1 => Ok(()),
            _ => Err("Select just one"),
        };
        let page = f
            .change
            .and(if f.readable { Ok(()) } else { Err(UNREADABLE) });
        let not = |is: bool, why: Why| if is { Err(why) } else { Ok(()) };
        match self {
            Open | Info if f.place => Ok(()),
            Open => some.and(not(!f.one_folder, "Only a folder can be opened")),
            AddFiles | AddFolder | NewFolder => page,
            Rename => one.and(page).and(not(f.fixed, FIXED)),
            MoveTo | Delete => some.and(page).and(not(f.fixed, FIXED)),
            Duplicate => some.and(page).and(not(f.link, LINK)),
            Save | Copy => some.and(not(f.link, LINK)),
            Paste => page.and(not(!f.copied, "Copy files here first, then paste them")),
            CopyPath => some,
            Info => one,
            SelectAll => not(f.rows == 0, "There is nothing here to select"),
            Reset => f.change.and(not(
                !f.changed_since_factory,
                "Nothing has been saved yet: this is the factory storage",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: [Action; 15] = [
        Open, AddFiles, AddFolder, NewFolder, Rename, Duplicate, MoveTo, Save, Delete, Copy, Paste,
        CopyPath, Info, SelectAll, Reset,
    ];

    fn facts() -> Facts {
        Facts {
            change: Ok(()),
            readable: true,
            selected: 0,
            one_folder: false,
            link: false,
            fixed: false,
            rows: 5,
            copied: false,
            changed_since_factory: false,
            place: false,
        }
    }

    fn possible(f: &Facts) -> Vec<Action> {
        EVERY.into_iter().filter(|a| a.can(f).is_ok()).collect()
    }

    /// What can be done in each state, written out.
    #[test]
    fn what_can_be_done_in_each_state() {
        let f = facts();
        assert_eq!(possible(&f), [AddFiles, AddFolder, NewFolder, SelectAll]);
        for a in [
            Rename, Duplicate, MoveTo, Save, Delete, Copy, CopyPath, Info,
        ] {
            assert_eq!(a.can(&f), Err(NOTHING), "{a:?}");
        }
        // one file
        let file = Facts {
            selected: 1,
            ..facts()
        };
        assert_eq!(
            possible(&file),
            [
                AddFiles, AddFolder, NewFolder, Rename, Duplicate, MoveTo, Save, Delete, Copy,
                CopyPath, Info, SelectAll
            ]
        );
        // one folder opens too
        let folder = Facts {
            one_folder: true,
            ..file.clone()
        };
        assert!(Open.can(&folder).is_ok());
        assert_eq!(possible(&folder).len(), possible(&file).len() + 1);
        // several: not what needs one
        let several = Facts {
            selected: 3,
            ..facts()
        };
        for a in [Open, Rename, Info] {
            assert!(a.can(&several).is_err(), "{a:?}");
        }
        for a in [Duplicate, MoveTo, Save, Delete, Copy, CopyPath] {
            assert!(a.can(&several).is_ok(), "{a:?}");
        }
        // copied, changed
        let more = Facts {
            copied: true,
            changed_since_factory: true,
            ..facts()
        };
        assert!(Paste.can(&more).is_ok() && Reset.can(&more).is_ok());
        // a storage that cannot be changed now: only looking and copying out
        let fixed = Facts {
            change: Err("because"),
            selected: 1,
            one_folder: true,
            ..more.clone()
        };
        assert_eq!(
            possible(&fixed),
            [Open, Save, Copy, CopyPath, Info, SelectAll]
        );
        assert_eq!(AddFiles.can(&fixed), Err("because"));
        // a place that cannot be read; a reset still can be asked for
        let unread = Facts {
            readable: false,
            rows: 0,
            ..more
        };
        assert_eq!(possible(&unread), [Reset]);
        // the file system's own folder, and a link
        let own = Facts {
            fixed: true,
            ..folder
        };
        for a in [Rename, MoveTo, Delete] {
            assert_eq!(a.can(&own), Err(FIXED), "{a:?}");
        }
        let link = Facts { link: true, ..file };
        for a in [Duplicate, Save, Copy] {
            assert_eq!(a.can(&link), Err(LINK), "{a:?}");
        }
        assert!(Delete.can(&link).is_ok() && Rename.can(&link).is_ok());
        // a place opens and tells whatever is selected
        let place = Facts {
            place: true,
            ..facts()
        };
        assert!(Open.can(&place).is_ok() && Info.can(&place).is_ok());
    }

    /// Everything a menu offers is on the toolbar or in its More menu (but for Open, which is a
    /// double click), no action twice in one menu, and every one has its words.
    #[test]
    fn the_menus_and_the_toolbar_offer_the_same() {
        let flat = |g: Groups| g.iter().flat_map(|x| x.iter().copied()).collect::<Vec<_>>();
        let bar: Vec<Action> = [flat(TOOLBAR), flat(MORE)].concat();
        assert_eq!(bar.len(), EVERY.len() - 1, "all but Open");
        for m in [
            TOOLBAR,
            MORE,
            ON_ENTRY,
            ON_EMPTY,
            ON_YOUR_FILES,
            ON_SYSTEM_FILES,
        ] {
            let m = flat(m);
            for (i, a) in m.iter().enumerate() {
                assert!(!m[..i].contains(a), "{a:?} twice");
                assert!(bar.contains(a) || *a == Open, "{a:?}");
            }
        }
        for a in EVERY {
            assert!(!a.label().is_empty() && !a.hint("x").is_empty());
        }
    }
}
