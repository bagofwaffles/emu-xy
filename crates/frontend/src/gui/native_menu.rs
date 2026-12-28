//! The window's menus in the macOS menu bar, built with `muda` from the same tree the
//! window draws elsewhere ([`super::menu::tree`]): the application menu (About, Services, Hide,
//! Hide Others, Show All, Quit with Cmd+Q), the window's menus with their hotkeys as key
//! equivalents and their checks, and the Window menu (Minimize, Zoom, Full Screen, Close).
//!
//! A chosen item comes back by its id ([`NativeMenu::take`]); the window looks it up in the
//! tree of that frame and does what the in-window menu would ([`super::menu::events`]). Quit
//! (Cmd+Q) is the window's own Quit (Ctrl+Q: the emulator is stopped or detached first), not
//! the system's terminate. A key equivalent is taken by the menu before the window sees the key,
//! so Ctrl+S from the keyboard arrives as the menu's Save snapshot: the same handler.
//!
//! [`NativeMenu::sync`] brings the labels, the checks and what is enabled up to date with the
//! tree each frame (setting only what changed).

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver};

use eframe::egui;
use muda::accelerator::Accelerator;
use muda::{AboutMetadata, CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

use super::menu::{self, Entry, Item, ABOUT, APP_QUIT, SETTINGS};

enum Native {
    Plain(MenuItem),
    Check(CheckMenuItem),
}

/// The menu bar while the window is open.
pub struct NativeMenu {
    _bar: Menu,
    items: HashMap<&'static str, (Native, Item)>,
    rx: Receiver<String>,
}

/// `Ctrl+Shift+G` as a key equivalent (`None` for no hotkey or one muda cannot read).
pub fn accelerator(keys: &str) -> Option<Accelerator> {
    if keys.is_empty() {
        return None;
    }
    keys.parse().ok()
}

impl NativeMenu {
    /// Build the menu bar from `tree` and put it in the application; a choice wakes `ctx`.
    /// On the main thread, once the event loop runs (eframe's app creator).
    pub fn new(tree: &[menu::Menu], ctx: egui::Context) -> Result<NativeMenu, String> {
        let e = |r: muda::Result<()>| r.map_err(|e| format!("menu: {e}"));
        let bar = Menu::new();
        let app = Submenu::new("emu-xy", true);
        let about = AboutMetadata {
            name: Some("emu-xy".into()),
            version: Some(host::VERSION.into()),
            ..AboutMetadata::default()
        };
        let settings = MenuItem::with_id(SETTINGS, "Settings…", true, accelerator("Cmd+,"));
        let quit = MenuItem::with_id(APP_QUIT, "Quit emu-xy", true, accelerator("Cmd+Q"));
        e(app.append_items(&[
            &PredefinedMenuItem::about(Some("About emu-xy"), Some(about)),
            &PredefinedMenuItem::separator(),
            &settings,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::services(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &PredefinedMenuItem::separator(),
            &quit,
        ]))?;
        e(bar.append(&app))?;
        let mut items = HashMap::new();
        for m in tree {
            let sub = Submenu::new(m.title, true);
            for (n, entry) in m.entries.iter().enumerate() {
                // the application's menu has these, and the line before them goes too
                let ours = |e: Option<&Entry>| matches!(e, Some(Entry::Item(i)) if i.id == SETTINGS || i.id == ABOUT);
                let line = *entry == Entry::Separator;
                if ours(Some(entry)) || (line && ours(m.entries.get(n + 1))) {
                    continue;
                }
                match entry {
                    Entry::Separator => e(sub.append(&PredefinedMenuItem::separator()))?,
                    Entry::Item(i) => {
                        let acc = accelerator(i.keys);
                        let n = match i.checked {
                            Some(on) => {
                                let c = CheckMenuItem::with_id(i.id, &i.label, i.shown, on, acc);
                                e(sub.append(&c))?;
                                Native::Check(c)
                            }
                            None => {
                                let p = MenuItem::with_id(i.id, &i.label, i.shown, acc);
                                e(sub.append(&p))?;
                                Native::Plain(p)
                            }
                        };
                        items.insert(i.id, (n, i.clone()));
                    }
                }
            }
            if m.title == "Help" {
                sub.set_as_help_menu_for_nsapp();
            }
            e(bar.append(&sub))?;
        }
        let window = Submenu::new("Window", true);
        e(window.append_items(&[
            &PredefinedMenuItem::minimize(None),
            &PredefinedMenuItem::maximize(None),
            &PredefinedMenuItem::fullscreen(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::close_window(None),
            &PredefinedMenuItem::bring_all_to_front(None),
        ]))?;
        window.set_as_windows_menu_for_nsapp();
        // the Window menu before Help, as macOS apps have it
        let help_at = bar.items().len().saturating_sub(1);
        e(bar.insert(&window, help_at))?;
        bar.init_for_nsapp();
        let (tx, rx) = channel();
        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let _ = tx.send(ev.id().0.clone());
            ctx.request_repaint();
        }));
        Ok(NativeMenu {
            _bar: bar,
            items,
            rx,
        })
    }

    /// Labels, checks and what is enabled as `tree` has them.
    pub fn sync(&mut self, tree: &[menu::Menu]) {
        for i in tree.iter().flat_map(menu::Menu::items) {
            let Some((n, was)) = self.items.get_mut(i.id) else {
                continue;
            };
            if was == i {
                continue;
            }
            match n {
                Native::Plain(p) => {
                    if was.label != i.label {
                        p.set_text(&i.label);
                    }
                    if was.shown != i.shown {
                        p.set_enabled(i.shown);
                    }
                }
                Native::Check(c) => {
                    if was.label != i.label {
                        c.set_text(&i.label);
                    }
                    if was.shown != i.shown {
                        c.set_enabled(i.shown);
                    }
                    if let Some(on) = i.checked {
                        c.set_checked(on);
                    }
                }
            }
            *was = i.clone();
        }
    }

    /// The ids of the items chosen since the last call.
    pub fn take(&self) -> Vec<String> {
        self.rx.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Status;

    #[test]
    fn every_hotkey_in_the_menus_is_a_key_equivalent() {
        use muda::accelerator::{Code, Modifiers};
        let s = Status::default();
        let st = menu::State {
            status: &s,
            tab: super::super::window::Tab::Monitors,
            panel: true,
            switches: Default::default(),
            audio_view: Default::default(),
        };
        let t = menu::tree(&st);
        let mut n = 0;
        for i in t.iter().flat_map(menu::Menu::items) {
            if i.keys.is_empty() {
                continue;
            }
            let a = accelerator(i.keys).unwrap_or_else(|| panic!("{}: {}", i.id, i.keys));
            assert!(a.modifiers().contains(Modifiers::CONTROL), "{}", i.id);
            assert_eq!(
                a.modifiers().contains(Modifiers::SHIFT),
                i.keys.contains("Shift+"),
                "{}",
                i.id
            );
            n += 1;
        }
        assert!(n >= 20, "{n} hotkeys");
        assert_eq!(
            accelerator("Ctrl+Shift+Left"),
            Some(Accelerator::new(
                Some(Modifiers::CONTROL | Modifiers::SHIFT),
                Code::ArrowLeft
            ))
        );
        assert_eq!(
            accelerator("Cmd+Q").map(|a| a.modifiers()),
            Some(Modifiers::SUPER)
        );
        assert_eq!(accelerator(""), None);
    }
}
