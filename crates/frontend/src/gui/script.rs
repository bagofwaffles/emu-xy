//! `--ui-script FILE`: the window driven by a script (`docs/frontend.md`, "Scripted runs"). The
//! input goes where the computer's own goes, to the emulator's windows only (the main one, or
//! the Settings window after `window settings`): the pointer, the keys and the
//! text as egui's raw events, the keys also as the window's own ([`RawKey`]), so what decides
//! whether a key is the unit's or a page's is exercised, not bypassed. Widgets are found by the
//! text they show, in the accessibility tree egui makes of each frame; the system's accessibility
//! service has no part in it. The computer's own mouse and keyboard do nothing in the window
//! while a script runs, and its clipboard is not touched.

use super::{dialog, settings_window};
use crate::hostkeys::{self, RawKey};
use eframe::egui::{self, accesskit, pos2, Event, Modifiers, PointerButton, Pos2, ViewportId};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a line waits for the text it names, unless it says.
const LOOK: Duration = Duration::from_secs(10);
/// How long the window may go undrawn (minimized, or wholly covered) before the script fails.
const HIDDEN: Duration = Duration::from_secs(60);
/// A pressed button or key is held this long.
const HOLD: Duration = Duration::from_millis(50);

/// Something in the window: by the text it shows (the first, second... of several), or a place
/// in points from the window's top left.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Text(String, Option<usize>),
    At(Pos2),
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Wait(Duration),
    /// Until the text is (or is not) there.
    WaitText(String, bool, Duration),
    /// The text is (or is not) there now.
    Expect(String, bool),
    /// The unit's keys pressed since the last such line.
    ExpectPresses(usize),
    /// The button and how many times.
    Click(Target, PointerButton, u8),
    Hover(Target),
    Drag(Target, Target),
    /// The wheel, in points (above 0: towards the top).
    Scroll(Target, f32),
    /// A key by its name in the key map files, with the modifiers held.
    Key(&'static str, Modifiers),
    Type(String),
    /// The next file dialog's answer (none: Cancel).
    Dialog(Vec<PathBuf>),
    Shot(String),
    /// The lines after this one are for this window.
    Window(ViewportId),
    /// The window made this large, points, as if by its edge.
    Resize(f32, f32),
    /// Print the window's place and every text in it (to write scripts by).
    List,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    number: usize,
    text: String,
    step: Step,
}

/// A line's words; a quoted one may hold spaces, `\"` and `\\`.
fn words(line: &str) -> Result<Vec<(String, bool)>, String> {
    let mut out = Vec::new();
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        let mut w = String::new();
        match c {
            c if c.is_whitespace() => continue,
            '"' => loop {
                match it.next().ok_or("a quote is not closed")? {
                    '"' => break,
                    '\\' => w.push(it.next().ok_or("a quote is not closed")?),
                    c => w.push(c),
                }
            },
            c => {
                w.push(c);
                while let Some(c) = it.next_if(|c| !c.is_whitespace()) {
                    w.push(c);
                }
                out.push((w, false));
                continue;
            }
        }
        out.push((w, true));
    }
    Ok(out)
}

fn seconds(w: &str) -> Result<Duration, String> {
    let s: f64 = w.parse().map_err(|_| format!("{w}: not seconds"))?;
    Duration::try_from_secs_f64(s).map_err(|e| format!("{w}: {e}"))
}

/// One target off the front of `w`.
fn target(w: &mut &[(String, bool)]) -> Result<Target, String> {
    let number = |s: &str| s.parse::<f32>().map_err(|_| format!("{s}: not a number"));
    match *w {
        [(t, true), (n, false), rest @ ..] if n.starts_with('#') => {
            *w = rest;
            match n[1..].parse() {
                Ok(n) if n > 0 => Ok(Target::Text(t.clone(), Some(n))),
                _ => Err(format!("{n}: which one, from #1")),
            }
        }
        [(t, true), rest @ ..] => {
            *w = rest;
            Ok(Target::Text(t.clone(), None))
        }
        [(x, false), (y, false), rest @ ..] => {
            *w = rest;
            Ok(Target::At(pos2(number(x)?, number(y)?)))
        }
        _ => Err("expected \"TEXT\", \"TEXT\" #N or X Y".into()),
    }
}

/// `Ctrl+Shift+A`: the key's name and the modifiers. `Cmd` is Command on macOS and Ctrl
/// elsewhere, as in the menus.
fn combo(s: &str, mac: bool) -> Result<(&'static str, Modifiers), String> {
    let mut m = Modifiers::NONE;
    let (mods, name) = s.rsplit_once('+').map_or((None, s), |(m, k)| (Some(m), k));
    for w in mods.into_iter().flat_map(|m| m.split('+')) {
        match w {
            "Shift" => m.shift = true,
            "Alt" => m.alt = true,
            "Cmd" if mac => (m.mac_cmd, m.command) = (true, true),
            "Cmd" => (m.ctrl, m.command) = (true, true),
            "Ctrl" => (m.ctrl, m.command) = (true, !mac),
            _ => return Err(format!("{w}: not Shift, Ctrl, Alt or Cmd")),
        }
    }
    let name = hostkeys::named(name)
        .ok_or_else(|| format!("{name}: no such key (the names are the key map's)"))?;
    Ok((name, m))
}

/// The script in `text`; a dialog's relative paths are in `dir`.
fn parse(text: &str, dir: &Path) -> Result<VecDeque<Line>, String> {
    let mut out = VecDeque::new();
    for (i, raw) in text.lines().enumerate() {
        let text = raw.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let step = step(text, dir).map_err(|e| format!("line {}: {text}: {e}", i + 1))?;
        out.push_back(Line {
            number: i + 1,
            text: text.to_string(),
            step,
        });
    }
    Ok(out)
}

fn step(text: &str, dir: &Path) -> Result<Step, String> {
    let words = words(text)?;
    let Some(((verb, false), mut w)) = words.split_first() else {
        return Err("expected a command".into());
    };
    let quoted = |w: &mut &[(String, bool)]| match *w {
        [(t, true), rest @ ..] => {
            *w = rest;
            Ok(t.clone())
        }
        _ => Err("expected \"TEXT\"".to_string()),
    };
    let word = |w: &mut &[(String, bool)]| match *w {
        [(t, _), rest @ ..] => {
            *w = rest;
            Ok(t.clone())
        }
        [] => Err("something is missing".to_string()),
    };
    let w = &mut w;
    let click = |w: &mut &[(String, bool)], b, n| Ok::<_, String>(Step::Click(target(w)?, b, n));
    let step = match verb.as_str() {
        "wait" => Step::Wait(seconds(&word(w)?)?),
        "wait-text" | "wait-no-text" => {
            let t = quoted(w)?;
            let limit = if w.is_empty() {
                LOOK
            } else {
                seconds(&word(w)?)?
            };
            Step::WaitText(t, verb == "wait-text", limit)
        }
        "expect-text" => Step::Expect(quoted(w)?, true),
        "expect-no-text" => Step::Expect(quoted(w)?, false),
        "expect-presses" => {
            let n = word(w)?;
            Step::ExpectPresses(n.parse().map_err(|_| format!("{n}: not a number"))?)
        }
        "click" => click(w, PointerButton::Primary, 1)?,
        "double-click" => click(w, PointerButton::Primary, 2)?,
        "right-click" => click(w, PointerButton::Secondary, 1)?,
        "hover" => Step::Hover(target(w)?),
        "drag" => {
            let from = target(w)?;
            if word(w)? != "to" {
                return Err("expected: drag TARGET to TARGET".into());
            }
            Step::Drag(from, target(w)?)
        }
        "scroll" => {
            let at = target(w)?;
            let dy = word(w)?;
            Step::Scroll(at, dy.parse().map_err(|_| format!("{dy}: not a number"))?)
        }
        "key" => {
            let (k, m) = combo(&word(w)?, cfg!(target_os = "macos"))?;
            Step::Key(k, m)
        }
        "type" => Step::Type(quoted(w)?),
        "dialog" => {
            let paths = std::mem::take(w);
            match paths {
                [] => return Err("expected paths, or cancel".into()),
                [(c, false)] if c == "cancel" => Step::Dialog(Vec::new()),
                _ => Step::Dialog(paths.iter().map(|(p, _)| dir.join(p)).collect()),
            }
        }
        "shot" => {
            let n = word(w)?;
            if n.contains(['/', '\\', ':']) || n.starts_with('.') {
                return Err(format!("{n}: a name, not a path"));
            }
            Step::Shot(n)
        }
        "window" => match word(w)?.as_str() {
            "main" => Step::Window(ViewportId::ROOT),
            "settings" => Step::Window(settings_window::id()),
            n => return Err(format!("{n}: not main or settings")),
        },
        "resize" => {
            let mut side = || {
                let n = word(w)?;
                let n = n.parse().ok().filter(|n| (1.0..10_000.0).contains(n));
                n.ok_or("not a size in points".to_string())
            };
            Step::Resize(side()?, side()?)
        }
        "list" => Step::List,
        "quit" => Step::Quit,
        _ => return Err(format!("{verb}: no such command")),
    };
    match w {
        [] => Ok(step),
        [(x, _), ..] => Err(format!("{x}: one word too many")),
    }
}

/// egui's key for a key map's name (as egui-winit has it for the same key).
fn egui_key(name: &str) -> Option<egui::Key> {
    let name = match name {
        "Apostrophe" => "Quote",
        "LeftBracket" => "BracketLeft",
        "RightBracket" => "BracketRight",
        "LeftShift" => "ShiftLeft",
        "RightShift" => "ShiftRight",
        "LeftCtrl" => "ControlLeft",
        "RightCtrl" => "ControlRight",
        "LeftAlt" => "AltLeft",
        "RightAlt" => "AltRight",
        "LeftSuper" => "SuperLeft",
        "RightSuper" => "SuperRight",
        "NumPadDot" => "Period",
        "NumPadSlash" => "Slash",
        "NumPadAsterisk" => return None,
        "NumPadMinus" => "Minus",
        "NumPadPlus" => "Plus",
        n => n
            .strip_prefix("NumPad")
            .or(n.strip_prefix("Key"))
            .unwrap_or(n),
    };
    egui::Key::from_name(name)
}

/// The punctuation of a US keyboard: the key's name, alone and with Shift.
const PUNCTUATION: [(&str, char, char); 11] = [
    ("Backquote", '`', '~'),
    ("Minus", '-', '_'),
    ("Equal", '=', '+'),
    ("LeftBracket", '[', '{'),
    ("RightBracket", ']', '}'),
    ("Backslash", '\\', '|'),
    ("Semicolon", ';', ':'),
    ("Apostrophe", '\'', '"'),
    ("Comma", ',', '<'),
    ("Period", '.', '>'),
    ("Slash", '/', '?'),
];
const SHIFTED_DIGITS: &str = ")!@#$%^&*(";

/// The key that types `c` on a US keyboard, and whether with Shift; `None` for a character it
/// has no key for (an accented letter: only the text comes then).
fn key_of(c: char) -> Option<(&'static str, bool)> {
    if c == ' ' {
        return Some(("Space", false));
    }
    if c.is_ascii_alphabetic() {
        let k = hostkeys::named(&c.to_ascii_uppercase().to_string())?;
        return Some((k, c.is_ascii_uppercase()));
    }
    if let Some(d) = c.to_digit(10) {
        return Some((hostkeys::named(&format!("Key{d}"))?, false));
    }
    if let Some(d) = SHIFTED_DIGITS.find(c) {
        return Some((hostkeys::named(&format!("Key{d}"))?, true));
    }
    let (k, alone, _) = PUNCTUATION.iter().find(|(_, a, s)| *a == c || *s == c)?;
    Some((k, *alone != c))
}

/// The text a key types with only Shift or nothing held.
fn text_of(name: &str, shift: bool) -> Option<char> {
    let pad = name.strip_prefix("NumPad").filter(|n| n.len() == 1);
    if let Some(d) = pad {
        return d.chars().next();
    }
    (' '..='~').find(|c| key_of(*c) == Some((name, shift)))
}

/// What happens at one moment, and how long before the next.
#[derive(Clone, Debug, Default, PartialEq)]
struct Beat {
    events: Vec<Event>,
    keys: Vec<RawKey>,
    then: Duration,
}

/// A key's press or release, as both ways of the window see it.
fn key_beat(name: &'static str, down: bool, m: Modifiers) -> Beat {
    let event = egui_key(name).map(|key| Event::Key {
        key,
        physical_key: Some(key),
        pressed: down,
        repeat: false,
        modifiers: m,
    });
    Beat {
        events: event.into_iter().collect(),
        keys: vec![RawKey {
            name,
            down,
            repeat: false,
            ctrl: m.ctrl,
            shift: m.shift,
        }],
        then: if down { HOLD } else { Duration::ZERO },
    }
}

/// `name` pressed and let go with `m` held, the modifiers' own keys around it; `clip` is what a
/// paste would paste.
fn press(name: &'static str, m: Modifiers, clip: Option<&str>) -> Vec<Beat> {
    let held: Vec<&'static str> = [
        (m.shift, "LeftShift"),
        (m.ctrl, "LeftCtrl"),
        (m.alt, "LeftAlt"),
        (m.mac_cmd, "LeftSuper"),
    ]
    .into_iter()
    .filter_map(|(on, k)| on.then_some(k))
    .collect();
    let mut out = Vec::new();
    for k in &held {
        out.push(key_beat(k, true, Modifiers::NONE));
    }
    let changed = |m| Beat {
        events: vec![Event::ModifiersChanged(m)],
        ..Beat::default()
    };
    if !held.is_empty() {
        out.push(changed(m));
    }
    let mut down = key_beat(name, true, m);
    // egui-winit makes the clipboard's three of these, in place of the key
    if m.command_only() && matches!(name, "C" | "X" | "V") {
        down.events = match name {
            "C" => vec![Event::Copy],
            "X" => vec![Event::Cut],
            _ => clip.map(|t| Event::Paste(t.into())).into_iter().collect(),
        };
    } else if !(m.ctrl || m.command || m.mac_cmd) {
        let text = text_of(name, m.shift).map(|c| Event::Text(c.into()));
        down.events.extend(text);
    }
    out.push(down);
    out.push(key_beat(name, false, m));
    if !held.is_empty() {
        out.push(changed(Modifiers::NONE));
    }
    for k in held.iter().rev() {
        out.push(key_beat(k, false, Modifiers::NONE));
    }
    out
}

fn moved(at: Pos2) -> Beat {
    Beat {
        events: vec![Event::PointerMoved(at)],
        ..Beat::default()
    }
}

fn button(at: Pos2, button: PointerButton, pressed: bool) -> Beat {
    Beat {
        events: vec![Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        }],
        then: HOLD,
        ..Beat::default()
    }
}

fn dragged(from: Pos2, to: Pos2) -> Vec<Beat> {
    let left = PointerButton::Primary;
    let mut out = vec![moved(from), button(from, left, true)];
    out.extend((1..=10).map(|i| moved(from + (to - from) * (i as f32 / 10.0))));
    // a moment over the place, as a hand has it
    out.extend([moved(to), moved(to)]);
    out.push(button(to, left, false));
    out
}

/// What a window's last frame showed, from egui's output.
#[derive(Default)]
struct Drawn {
    tree: Option<accesskit::TreeUpdate>,
    frames: u64,
}

#[derive(Default)]
struct Seen {
    windows: HashMap<ViewportId, Drawn>,
    /// What the window copied: a script's paste pastes it.
    copied: Option<String>,
}

/// egui's plugin that takes each frame's tree, and the window's copies before they reach the
/// computer's clipboard.
struct Watch {
    seen: Arc<Mutex<Seen>>,
    /// The window being drawn.
    window: ViewportId,
}

impl egui::Plugin for Watch {
    fn debug_name(&self) -> &'static str {
        "ui-script"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        self.window = ui.ctx().viewport_id();
    }

    fn output_hook(&mut self, _ctx: &egui::Context, out: &mut egui::FullOutput) {
        let Ok(mut s) = self.seen.lock() else { return };
        let w = s.windows.entry(self.window).or_default();
        if let Some(t) = out.platform_output.accesskit_update.take() {
            w.tree = Some(t);
        }
        w.frames += 1;
        out.platform_output.commands.retain(|c| match c {
            egui::OutputCommand::CopyText(t) => {
                s.copied = Some(t.clone());
                false
            }
            _ => true,
        });
    }
}

/// A widget with a text.
#[derive(Clone, Debug, PartialEq)]
struct Found {
    text: String,
    rect: egui::Rect,
    clickable: bool,
    disabled: bool,
}

/// Every text in the tree, from the top left.
fn texts(tree: &accesskit::TreeUpdate) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for (_, n) in &tree.nodes {
        let Some(b) = n.bounds() else { continue };
        let p = |x: f64, y: f64| pos2(x as f32, y as f32);
        let value = n.value().filter(|v| n.label() != Some(v));
        for text in [n.label(), value].into_iter().flatten() {
            if !text.is_empty() {
                out.push(Found {
                    text: text.to_string(),
                    rect: egui::Rect::from_min_max(p(b.x0, b.y0), p(b.x1, b.y1)),
                    clickable: n.supports_action(accesskit::Action::Click),
                    disabled: n.is_disabled(),
                });
            }
        }
    }
    let at = |f: &Found| (f.rect.top(), f.rect.left());
    out.sort_by(|a, b| {
        at(a)
            .partial_cmp(&at(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// The one widget a target means: with exactly this text, else with it and the "…" of a button
/// that asks something first, else with it in its text; of several, the one that can be clicked, unless the target says which.
fn pick<'a>(all: &'a [Found], text: &str, nth: Option<usize>) -> Result<&'a Found, String> {
    let of = |f: &dyn Fn(&Found) -> bool| all.iter().filter(|x| f(x)).collect::<Vec<_>>();
    let mut c = of(&|f| f.text == text);
    if c.is_empty() {
        c = of(&|f| f.text.strip_suffix('…') == Some(text));
    }
    if c.is_empty() {
        c = of(&|f| f.text.contains(text));
    }
    if let Some(n) = nth {
        return c
            .get(n - 1)
            .copied()
            .ok_or(format!("there are {}", c.len()));
    }
    if c.len() > 1 && c.iter().any(|f| f.clickable) {
        c.retain(|f| f.clickable);
    }
    match c[..] {
        [] => Err("not in the window".into()),
        [f] => Ok(f),
        _ => {
            let l: Vec<String> = c
                .iter()
                .map(|f| format!("{:?} at {:.0?}", f.text, f.rect.center()))
                .collect();
            Err(format!("which one (add #N)? {}", l.join(", ")))
        }
    }
}

/// How a line stands.
enum Now {
    Done(Vec<Beat>),
    /// Not yet, and why; after the time given that is the failure.
    Later(String, Duration),
    Failed(String),
}

/// How the run ended: `None` while it goes on, or when the window was closed before its end.
pub type Outcome = Arc<Mutex<Option<Result<(), String>>>>;

/// A script being run ([`Script::feed`] each frame).
pub struct Script {
    name: String,
    lines: VecDeque<Line>,
    outcome: Outcome,
    seen: Arc<Mutex<Seen>>,
    /// The window the script works in, and its size in points.
    window: ViewportId,
    size: egui::Rect,
    watching: bool,
    /// The file dialogs are the script's ([`Script::load`]).
    dialogs: bool,
    /// The frame the last events went to, and those events (given again if it was not drawn).
    fed: u64,
    unseen: Vec<Event>,
    drawn_at: Instant,
    beats: VecDeque<Beat>,
    next_at: Instant,
    /// Frames drawn since the last beat: what it did shows in the second.
    settled: u32,
    /// When the line at the front was first looked at.
    since: Option<Instant>,
    /// Where the target was the frame before: it is clicked once it stays.
    last: Option<Pos2>,
    presses: usize,
    shot: Shot,
}

#[derive(Debug, PartialEq)]
enum Shot {
    No,
    Wanted(String),
    Taking,
    Taken(Result<(), String>),
}

impl Script {
    /// The script in the file at `path`. From here on no file dialog opens.
    pub fn load(path: &Path) -> Result<Script, String> {
        let name = path.display().to_string();
        let err = |e: String| format!("--ui-script {name}: {e}");
        let text = std::fs::read_to_string(path).map_err(|e| err(e.to_string()))?;
        let dir = path.parent().unwrap_or(Path::new(""));
        let lines = parse(&text, dir).map_err(err)?;
        dialog::scripted();
        Ok(Script {
            dialogs: true,
            ..Script::new(name, lines)
        })
    }

    fn new(name: String, lines: VecDeque<Line>) -> Script {
        let now = Instant::now();
        Script {
            name,
            lines,
            outcome: Outcome::default(),
            seen: Arc::default(),
            window: ViewportId::ROOT,
            size: egui::Rect::NOTHING,
            watching: false,
            dialogs: false,
            fed: u64::MAX,
            unseen: Vec::new(),
            drawn_at: now,
            beats: VecDeque::new(),
            next_at: now,
            settled: 0,
            since: None,
            last: None,
            presses: 0,
            shot: Shot::No,
        }
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome.clone()
    }

    /// The unit was sent a key's press.
    pub fn note_press(&mut self) {
        self.presses += 1;
    }

    /// Whether a window shot is to be taken now ([`Script::take_shot`] names it).
    pub fn wants_shot(&self) -> bool {
        matches!(self.shot, Shot::Wanted(_))
    }

    /// The name of a window shot to take now, and of which window.
    pub fn take_shot(&mut self) -> Option<(String, ViewportId)> {
        match std::mem::replace(&mut self.shot, Shot::Taking) {
            Shot::Wanted(n) => Some((n, self.window)),
            other => {
                self.shot = other;
                None
            }
        }
    }

    /// The shot is saved, or why not.
    pub fn shot_done(&mut self, r: Result<(), String>) {
        if self.shot == Shot::Taking {
            self.shot = Shot::Taken(r);
        }
    }

    fn end(&mut self, ctx: &egui::Context, r: Result<(), String>) {
        if let Ok(mut o) = self.outcome.lock() {
            o.get_or_insert(r);
        }
        self.lines.clear();
        self.beats.clear();
        ctx.send_viewport_cmd_to(ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    fn ended(&self) -> bool {
        self.outcome.lock().is_ok_and(|o| o.is_some())
    }

    /// Go to the window the line at the front names, if it does and all before it is done.
    fn go(&mut self) {
        let Some(Step::Window(id)) = self.lines.front().map(|l| l.step.clone()) else {
            return;
        };
        if self.beats.is_empty() && Instant::now() >= self.next_at {
            if let Some(l) = self.lines.pop_front() {
                eprintln!("ui-script: {}: {}", l.number, l.text);
            }
            self.window = id;
            (self.fed, self.settled) = (u64::MAX, 0);
            self.unseen.clear();
            self.drawn_at = Instant::now();
        }
    }

    /// A window's next input: `raw`'s events become the script's; what is returned are the
    /// keys for the window's own queue. Closes the window at the script's end.
    pub fn feed(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) -> Vec<RawKey> {
        if !self.watching {
            self.watching = true;
            ctx.enable_accesskit();
            ctx.add_plugin(Watch {
                seen: self.seen.clone(),
                window: ViewportId::ROOT,
            });
        }
        raw.events.clear();
        raw.hovered_files.clear();
        raw.dropped_files.clear();
        raw.focused = true;
        if self.ended() {
            return Vec::new();
        }
        self.go();
        let soon = Duration::from_millis(16);
        ctx.request_repaint_after_for(soon, self.window);
        if raw.viewport_id != self.window {
            // it may have closed, and the script with it
            ctx.request_repaint_after_for(10 * soon, raw.viewport_id);
            if self.drawn_at.elapsed() > HIDDEN {
                self.fail(ctx, "that window is not open".into());
            }
            return Vec::new();
        }
        self.size = raw.screen_rect.unwrap_or(self.size);
        let frames = self.seen.lock().map_or(0, |s| {
            let w = s.windows.get(&self.window);
            w.map_or(0, |w| w.frames)
        });
        if frames == self.fed {
            // the window is not drawn now: eframe keeps the input for when it is
            raw.events.clone_from(&self.unseen);
            if self.drawn_at.elapsed() > HIDDEN {
                self.fail(
                    ctx,
                    "the window is not drawn (minimized, or covered)".into(),
                );
            }
            return Vec::new();
        }
        self.fed = frames;
        self.drawn_at = Instant::now();
        let beat = self.beat(ctx).unwrap_or_default();
        self.unseen.clone_from(&beat.events);
        raw.events = beat.events;
        beat.keys
    }

    fn fail(&mut self, ctx: &egui::Context, why: String) {
        let at = self.lines.front();
        let at = at.map_or(String::new(), |l| {
            format!("line {}: {}: ", l.number, l.text)
        });
        self.end(ctx, Err(format!("--ui-script {}: {at}{why}", self.name)));
    }

    /// What to do in this frame: the next beat of the line under way, else the next line's.
    fn beat(&mut self, ctx: &egui::Context) -> Option<Beat> {
        if self.dialogs && dialog::unanswered() {
            self.fail(
                ctx,
                "a file dialog opened with no `dialog` line before it".into(),
            );
            return None;
        }
        if Instant::now() < self.next_at {
            return None;
        }
        if self.beats.is_empty() {
            self.settled += 1;
            if self.settled < 3 {
                return None;
            }
            let Some(line) = self.lines.front().cloned() else {
                self.end(ctx, Ok(()));
                return None;
            };
            let since = *self.since.get_or_insert_with(|| {
                eprintln!("ui-script: {}: {}", line.number, line.text);
                Instant::now()
            });
            match self.look(&line.step, since) {
                Now::Done(_) if matches!(line.step, Step::Quit) => self.end(ctx, Ok(())),
                Now::Done(beats) => {
                    match line.step {
                        Step::Resize(w, h) => {
                            let size = egui::ViewportCommand::InnerSize(egui::vec2(w, h));
                            ctx.send_viewport_cmd_to(self.window, size);
                        }
                        Step::List => {
                            let (size, outer) =
                                ctx.input(|i| (i.content_rect().size(), i.viewport().outer_rect));
                            eprintln!("ui-script:   window {size:?}, {outer:?}");
                        }
                        _ => {}
                    }
                    self.lines.pop_front();
                    (self.since, self.last) = (None, None);
                    self.beats = beats.into();
                }
                Now::Later(why, limit) if since.elapsed() >= limit => self.fail(ctx, why),
                Now::Later(..) => {}
                Now::Failed(why) => self.fail(ctx, why),
            }
        }
        let b = self.beats.pop_front()?;
        self.settled = 0;
        self.next_at = Instant::now() + b.then;
        Some(b)
    }

    /// Whether the line can be done now, and with which input.
    fn look(&mut self, step: &Step, since: Instant) -> Now {
        let all = {
            let s = self.seen.lock().ok();
            let w = s.as_ref().and_then(|s| s.windows.get(&self.window));
            let tree = w.and_then(|w| w.tree.as_ref());
            tree.map(texts).unwrap_or_default()
        };
        let there = |t: &str| all.iter().any(|f| f.text.contains(t));
        let is = |there| if there { "it is there" } else { "not there" };
        match step {
            Step::Wait(d) if since.elapsed() < *d => {
                Now::Later(String::new(), Duration::from_secs(u64::MAX))
            }
            Step::Wait(_) => Now::Done(Vec::new()),
            Step::WaitText(t, want, limit) if there(t) != *want => {
                Now::Later(is(!want).into(), *limit)
            }
            Step::Expect(t, want) if there(t) != *want => Now::Failed(is(!want).into()),
            Step::WaitText(..) | Step::Expect(..) => Now::Done(Vec::new()),
            Step::ExpectPresses(n) => match std::mem::take(&mut self.presses) {
                got if got == *n => Now::Done(Vec::new()),
                got => Now::Failed(format!("the unit got {got}")),
            },
            Step::Click(t, b, n) => self.at(&all, [t], |[p]| {
                let mut out = vec![moved(p), button(p, *b, true)];
                for _ in 1..*n {
                    // within a double click's time however slow the frames are
                    let mut again = button(p, *b, false);
                    again.events.extend(button(p, *b, true).events);
                    again.then = Duration::ZERO;
                    out.last_mut().expect("the press").then = Duration::ZERO;
                    out.push(again);
                }
                out.push(button(p, *b, false));
                out
            }),
            Step::Hover(t) => self.at(&all, [t], |[p]| vec![moved(p)]),
            Step::Drag(a, b) => self.at(&all, [a, b], |[a, b]| dragged(a, b)),
            Step::Scroll(t, dy) => {
                let dy = *dy;
                self.at(&all, [t], |[p]| {
                    let wheel = Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, dy),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    };
                    let turn = Beat {
                        events: vec![wheel],
                        // egui spreads a turn over a few frames
                        then: Duration::from_millis(300),
                        ..Beat::default()
                    };
                    vec![moved(p), turn]
                })
            }
            Step::Key(k, m) => {
                let clip = self.seen.lock().ok().and_then(|s| s.copied.clone());
                Now::Done(press(k, *m, clip.as_deref()))
            }
            Step::Type(t) => Now::Done(
                t.chars()
                    .flat_map(|c| match key_of(c) {
                        Some((k, true)) => press(k, Modifiers::SHIFT, None),
                        Some((k, false)) => press(k, Modifiers::NONE, None),
                        None => vec![Beat {
                            events: vec![Event::Text(c.into())],
                            ..Beat::default()
                        }],
                    })
                    .collect(),
            ),
            Step::Dialog(p) => {
                dialog::answer(p.clone());
                Now::Done(Vec::new())
            }
            Step::Shot(name) => match std::mem::replace(&mut self.shot, Shot::No) {
                Shot::Taken(Ok(())) => Now::Done(Vec::new()),
                Shot::Taken(Err(e)) => Now::Failed(e),
                was => {
                    self.shot = match was {
                        Shot::No => Shot::Wanted(name.clone()),
                        was => was,
                    };
                    Now::Later("the window's picture did not come".into(), LOOK)
                }
            },
            Step::List => {
                for f in &all {
                    let c = f.rect.center();
                    let off = if f.disabled { " (greyed)" } else { "" };
                    eprintln!("ui-script:   {:4.0} {:4.0} {:?}{off}", c.x, c.y, f.text);
                }
                Now::Done(Vec::new())
            }
            // done elsewhere ([`Script::beat`], [`Script::go`])
            Step::Quit | Step::Window(_) | Step::Resize(..) => Now::Done(Vec::new()),
        }
    }

    /// `then` with where the targets are, once each is there, can be used, is inside the window
    /// and has stayed where it is for a frame.
    fn at<const N: usize>(
        &mut self,
        all: &[Found],
        targets: [&Target; N],
        then: impl FnOnce([Pos2; N]) -> Vec<Beat>,
    ) -> Now {
        let mut to = [Pos2::ZERO; N];
        let window = self.size;
        for (p, t) in to.iter_mut().zip(targets) {
            *p = match t {
                Target::At(p) => *p,
                Target::Text(t, nth) => match pick(all, t, *nth) {
                    Ok(f) if f.disabled => return Now::Later(format!("{t:?} is greyed"), LOOK),
                    Ok(f) => f.rect.center(),
                    Err(e) => return Now::Later(e, LOOK),
                },
            };
            if !window.contains(*p) {
                return Now::Later(format!("{p:.0?} is outside the window {window:.0?}"), LOOK);
            }
        }
        if self.last.replace(to[0]) != Some(to[0]) {
            return Now::Later("it keeps moving".into(), LOOK);
        }
        Now::Done(then(to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::storage::keys::{passes, takes};
    use crate::keymap::KeyMap;
    use crate::ui::{route_key, KeyRoute};

    fn steps(text: &str) -> Result<Vec<Step>, String> {
        parse(text, Path::new("/scripts")).map(|l| l.into_iter().map(|l| l.step).collect())
    }

    #[test]
    fn the_lines_are_read() {
        let text = |t: &str| Target::Text(t.into(), None);
        let left = PointerButton::Primary;
        let script = r##"
            # a comment, and an empty line

            wait 0.5
            wait-text "Your files" 3
            wait-no-text "x"
            expect-text "a \"b\" \\"
            expect-presses 2
            click "Delete" #2
            right-click 10 20.5
            double-click "Kits"
            drag "a.wav" to "Kits"
            scroll "Files" -120
            key F2
            type "Kick 1"
            dialog a.wav "/tmp/b c.wav"
            dialog cancel
            shot one
            window settings
            window main
            quit
        "##;
        assert_eq!(
            steps(script).unwrap(),
            vec![
                Step::Wait(Duration::from_millis(500)),
                Step::WaitText("Your files".into(), true, Duration::from_secs(3)),
                Step::WaitText("x".into(), false, LOOK),
                Step::Expect("a \"b\" \\".into(), true),
                Step::ExpectPresses(2),
                Step::Click(Target::Text("Delete".into(), Some(2)), left, 1),
                Step::Click(Target::At(pos2(10.0, 20.5)), PointerButton::Secondary, 1),
                Step::Click(text("Kits"), left, 2),
                Step::Drag(text("a.wav"), text("Kits")),
                Step::Scroll(text("Files"), -120.0),
                Step::Key("F2", Modifiers::NONE),
                Step::Type("Kick 1".into()),
                Step::Dialog(vec!["/scripts/a.wav".into(), "/tmp/b c.wav".into()]),
                Step::Dialog(Vec::new()),
                Step::Shot("one".into()),
                Step::Window(settings_window::id()),
                Step::Window(ViewportId::ROOT),
                Step::Quit,
            ]
        );
    }

    #[test]
    fn a_bad_line_is_named() {
        for (bad, why) in [
            ("jump", "no such command"),
            ("click", "expected"),
            ("click \"a", "not closed"),
            ("click \"a\" #0", "from #1"),
            ("click a b", "not a number"),
            ("click \"a\" twice", "one word too many"),
            ("drag \"a\" \"b\"", "drag TARGET to TARGET"),
            ("wait soon", "not seconds"),
            ("wait -1", "-1"),
            ("key Hyper+A", "not Shift"),
            ("key Banana", "no such key"),
            ("dialog", "cancel"),
            ("shot ../x", "not a path"),
            ("window help", "not main or settings"),
        ] {
            let e = steps(&format!("wait 1\n{bad}")).unwrap_err();
            assert!(e.starts_with("line 2: ") && e.contains(why), "{bad}: {e}");
        }
    }

    /// Every key of the default map can be pressed, and is a key of egui's too (but the
    /// keypad's asterisk, which egui has none for).
    #[test]
    fn the_keys_have_both_names() {
        for name in KeyMap::default_map(images::Model::OpXy).host.keys() {
            let k = hostkeys::named(name).unwrap_or_else(|| panic!("{name}"));
            assert!(egui_key(k).is_some() || k == "NumPadAsterisk", "{name}");
        }
        for c in ' '..='~' {
            let (k, shift) = key_of(c).unwrap_or_else(|| panic!("{c:?} has no key"));
            assert_eq!(text_of(k, shift), Some(c));
        }
        assert_eq!(key_of('é'), None);
        let mac = combo("Cmd+Shift+A", true).unwrap().1;
        assert!(mac.command && mac.mac_cmd && mac.shift && !mac.ctrl);
        let other = combo("Cmd+A", false).unwrap().1;
        assert!(other.command && other.ctrl && !other.mac_cmd);
        assert!(!combo("Ctrl+A", true).unwrap().1.command);
    }

    /// A window with a list, a name field and a button; what reaches it is what the window's
    /// two ways let through.
    #[derive(Default)]
    struct Window {
        name: String,
        clicks: usize,
        /// The name field takes the keyboard, as the file browser does.
        field_has_keys: bool,
        unit: Vec<(&'static str, bool)>,
    }

    impl Window {
        fn run(&mut self, text: &str) -> Result<(), String> {
            let ctx = egui::Context::default();
            let lines = parse(text, Path::new("")).unwrap();
            let mut s = Script::new("test".into(), lines);
            let t0 = Instant::now();
            while s.outcome().lock().unwrap().is_none() {
                assert!(t0.elapsed() < Duration::from_secs(20), "it does not end");
                let mut raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, [400.0, 300.0].into())),
                    time: Some(t0.elapsed().as_secs_f64()),
                    // the computer's own input, which is not to come through
                    events: vec![Event::Text("REAL".into()), Event::PointerGone],
                    ..Default::default()
                };
                let has = self.field_has_keys;
                for k in s.feed(&ctx, &mut raw) {
                    let its = takes(has, k.name, k.ctrl, k.shift, true);
                    let route = route_key(k.name, k.ctrl, k.shift, false, false);
                    if !its && route == KeyRoute::Device {
                        self.unit.push((k.name, k.down));
                        if k.down {
                            s.note_press();
                        }
                    }
                }
                raw.events.retain(|e| {
                    let key = matches!(e, Event::Key { .. } | Event::Text(_) | Event::Paste(_));
                    !key || (has && passes(e, true))
                });
                let mut out = ctx.run_ui(raw, |ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.name));
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Name")
                    });
                    self.field_has_keys = r.has_focus();
                    if ui.button("Press").clicked() {
                        self.clicks += 1;
                    }
                    ui.add_enabled(false, egui::Button::new("Greyed"));
                    ui.label("Press here");
                    if ui.button("Copy it").clicked() {
                        ui.ctx().copy_text("pasted".into());
                    }
                });
                // Nothing is drawn here; a debug build of egui panics on textures left unapplied.
                out.textures_delta.clear();
                std::thread::sleep(Duration::from_millis(1));
            }
            let o = s.outcome().lock().unwrap().take();
            o.unwrap()
        }
    }

    #[test]
    fn keys_are_the_units_until_a_field_has_them_and_after() {
        let mut w = Window::default();
        w.run(
            r#"
            key F2
            expect-presses 1
            click "Name"
            type "Kit b-1"
            expect-text "Kit b-1"
            expect-presses 0
            click "Press"
            type "z"
            expect-presses 1
            click "Name"
            key End
            click "Copy it"
            click "Name"
            key End
            key Cmd+V
            "#,
        )
        .unwrap();
        assert_eq!(w.name, "Kit b-1pasted");
        assert_eq!(w.clicks, 1);
        assert_eq!(w.unit[..2], [("F2", true), ("F2", false)]);
        assert_eq!(w.unit[2..4], [("Z", true), ("Z", false)]);
    }

    #[test]
    fn a_line_that_cannot_be_done_ends_the_run() {
        for (text, why) in [
            (
                "expect-text \"Nothing\"",
                "line 1: expect-text \"Nothing\": not there",
            ),
            ("wait 0\nexpect-no-text \"Press\"", "line 2: "),
            ("wait-text \"Nothing\" 0.05", "not there"),
            ("wait-no-text \"Press\" 0.05", "it is there"),
            ("expect-presses 1", "the unit got 0"),
        ] {
            let e = Window::default().run(text).unwrap_err();
            assert!(e.contains(why), "{text}: {e}");
        }
    }

    #[test]
    fn a_target_is_one_widget() {
        let f = |text: &str, clickable| Found {
            text: text.into(),
            rect: egui::Rect::ZERO,
            clickable,
            disabled: false,
        };
        let all = [
            f("Delete…", true),
            f("Delete it all", true),
            f("Settings", false),
            f("Settings", true),
            f("a.wav", true),
            f("a.wav", true),
            f("ba.wav", true),
        ];
        assert_eq!(pick(&all, "Delete", None), Ok(&all[0]));
        assert_eq!(pick(&all, "it all", None), Ok(&all[1]), "part of it");
        assert_eq!(pick(&all, "Settings", None), Ok(&all[3]), "the button");
        assert_eq!(pick(&all, "Settings", Some(1)), Ok(&all[2]));
        assert!(pick(&all, "a.wav", None).unwrap_err().contains("which one"));
        assert_eq!(pick(&all, "a.wav", Some(2)), Ok(&all[5]));
        assert!(pick(&all, "a.wav", Some(3)).is_err());
        assert!(pick(&all, "nothing", None).is_err());
    }
}
