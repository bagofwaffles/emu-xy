//! The window's settings: `settings.txt` beside the key editor's `keymap.txt`
//! (`crate::keymap::user_map_path`: `$EMU_XY_CONFIG_DIR`, else the per-user configuration
//! directory), `name = value` lines, `#` comments, text in quotes. [`FILE_KEYS`] lists the
//! names; the Settings window (`crate::gui::settings`), the menus and the hotkeys all change them
//! through one [`Prefs`]. A missing file or line leaves a setting at its default; a name it does
//! not know or a value it cannot read does too, and says so ([`Settings::parse`]). (The older
//! `display_zoom` line, from when the display under the face was always shown, is ignored, so
//! the face's own display, now drawn 1:1, is what a window first shows.)
//!
//! A command-line option wins for its run and is not written to the file ([`Prefs::given`]).

use std::path::{Path, PathBuf};

use tx6_face::Finish;

use crate::theme::Theme;
use crate::ui::DisplayZoom;
use crate::view::Orientation;

/// What the Audio section shows under the level bars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioView {
    /// The oscilloscope trace.
    #[default]
    Waveform,
    /// The spectrum analyser's bands (`crate::spectrum`).
    Spectrum,
}

impl AudioView {
    /// The other one (a click on the view, View > Spectrum).
    pub fn other(self) -> AudioView {
        match self {
            AudioView::Waveform => AudioView::Spectrum,
            AudioView::Spectrum => AudioView::Waveform,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            AudioView::Waveform => "waveform",
            AudioView::Spectrum => "spectrum",
        }
    }
}

/// Which MIDI inputs play the unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MidiIn {
    /// Every input there is.
    #[default]
    All,
    /// None (`--no-midi`: no port is opened, in or out).
    Off,
    /// The inputs whose name contains this (`--midi-in`).
    Named(String),
}

/// The Settings window's categories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Category {
    #[default]
    Setup,
    Display,
    Audio,
    Keys,
    Folders,
    Advanced,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::Setup,
        Category::Display,
        Category::Audio,
        Category::Keys,
        Category::Folders,
        Category::Advanced,
    ];

    /// As the page names it.
    pub fn title(self) -> &'static str {
        match self {
            Category::Setup => "Devices",
            Category::Display => "Display",
            Category::Audio => "Audio and MIDI",
            Category::Keys => "Keys",
            Category::Folders => "Folders",
            Category::Advanced => "Advanced",
        }
    }

    /// As the file does.
    pub fn name(self) -> &'static str {
        match self {
            Category::Setup => "setup",
            Category::Display => "display",
            Category::Audio => "audio",
            Category::Keys => "keys",
            Category::Folders => "folders",
            Category::Advanced => "advanced",
        }
    }
}

/// The sizes the user gave the window's parts, points; `None`: as they come
/// (`crate::gui::size`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// The OP-XY or the OP-1 Field on its background: the window's width, and its height without
    /// the bars, the panel and the large display.
    pub device: Option<(u32, u32)>,
    /// The panel's height under it, at text size 1.
    pub panel: Option<u32>,
    /// The TX-6 on its background, without the panel beside it.
    pub tx6: Option<(u32, u32)>,
}

/// The settings, with their defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    pub audio_view: AudioView,
    /// The display under the face; `None`: not set (the default, off).
    pub display_zoom: Option<DisplayZoom>,
    pub orientation: Orientation,
    pub swap_rb: bool,
    pub invert: bool,
    /// The panel's scale, 1 to [`MAX_TEXT_SIZE`] (`--ui-scale`).
    pub text_size: u32,
    /// The audio device opened.
    pub sound: bool,
    /// The audio cushion, ms (`--audio-lead-ms`).
    pub audio_delay_ms: u64,
    pub midi_in: MidiIn,
    /// The unit's USB MIDI as a port of this computer (`--usb-midi`).
    pub usb_midi: bool,
    /// Where screenshots and videos go; `None`: `crate::capture`'s folders.
    pub screenshots_dir: Option<PathBuf>,
    pub videos_dir: Option<PathBuf>,
    /// Paced to real time.
    pub real_time: bool,
    pub fast_start: bool,
    /// GitHub is asked once a day for a newer release (`crate::update`).
    pub update_check: bool,
    /// Which of the TX-6's two finishes is drawn.
    pub tx6_finish: Finish,
    /// The Settings window's category last viewed.
    pub category: Category,
    /// The panel is shown.
    pub panel: bool,
    /// What the bar under the device shows while it is not.
    pub bar_load: bool,
    pub bar_speed: bool,
    pub bar_audio: bool,
    pub kept: Kept,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            theme: Theme::default(),
            audio_view: AudioView::default(),
            display_zoom: None,
            orientation: Orientation::default(),
            swap_rb: false,
            invert: false,
            text_size: 1,
            sound: true,
            audio_delay_ms: 80,
            midi_in: MidiIn::default(),
            usb_midi: false,
            screenshots_dir: None,
            videos_dir: None,
            real_time: true,
            fast_start: true,
            update_check: true,
            tx6_finish: Finish::default(),
            category: Category::default(),
            panel: false,
            bar_load: true,
            bar_speed: true,
            bar_audio: true,
            kept: Kept::default(),
        }
    }
}

/// The largest panel scale (`--ui-scale`) and audio delay (ms) the page and the file take.
pub const MAX_TEXT_SIZE: u32 = 4;
pub const MAX_AUDIO_DELAY_MS: u64 = 2000;

/// The names of the settings file, in its order.
pub const FILE_KEYS: [&str; 25] = [
    "audio_view",
    "theme",
    "display_under",
    "display_direction",
    "swap_red_blue",
    "invert_colours",
    "text_size",
    "sound",
    "audio_delay_ms",
    "midi_in",
    "usb_midi",
    "screenshots_folder",
    "videos_folder",
    "real_time",
    "fast_start",
    "check_for_updates",
    "tx6_finish",
    "settings_page",
    "panel",
    "bar_load",
    "bar_speed",
    "bar_audio",
    "device_size",
    "panel_height",
    "tx6_size",
];

/// One setting's new value: what the page, a menu item or a hotkey asks for, and what a
/// command-line option gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Theme(Theme),
    AudioView(AudioView),
    DisplayUnder(DisplayZoom),
    Direction(Orientation),
    SwapRb(bool),
    Invert(bool),
    TextSize(u32),
    Sound(bool),
    AudioDelay(u64),
    MidiIn(MidiIn),
    UsbMidi(bool),
    Screenshots(Option<PathBuf>),
    Videos(Option<PathBuf>),
    RealTime(bool),
    FastStart(bool),
    UpdateCheck(bool),
    Finish(Finish),
    Category(Category),
    Panel(bool),
    BarLoad(bool),
    BarSpeed(bool),
    BarAudio(bool),
    DeviceSize(Option<(u32, u32)>),
    PanelHeight(Option<u32>),
    Tx6Size(Option<(u32, u32)>),
}

/// A setting, without its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Theme,
    AudioView,
    DisplayUnder,
    Direction,
    SwapRb,
    Invert,
    TextSize,
    Sound,
    AudioDelay,
    MidiIn,
    UsbMidi,
    Screenshots,
    Videos,
    RealTime,
    FastStart,
    UpdateCheck,
    Finish,
    Category,
    Panel,
    BarLoad,
    BarSpeed,
    BarAudio,
    DeviceSize,
    PanelHeight,
    Tx6Size,
}

impl Change {
    /// The setting it is of.
    pub fn key(&self) -> Key {
        match self {
            Change::Theme(_) => Key::Theme,
            Change::AudioView(_) => Key::AudioView,
            Change::DisplayUnder(_) => Key::DisplayUnder,
            Change::Direction(_) => Key::Direction,
            Change::SwapRb(_) => Key::SwapRb,
            Change::Invert(_) => Key::Invert,
            Change::TextSize(_) => Key::TextSize,
            Change::Sound(_) => Key::Sound,
            Change::AudioDelay(_) => Key::AudioDelay,
            Change::MidiIn(_) => Key::MidiIn,
            Change::UsbMidi(_) => Key::UsbMidi,
            Change::Screenshots(_) => Key::Screenshots,
            Change::Videos(_) => Key::Videos,
            Change::RealTime(_) => Key::RealTime,
            Change::FastStart(_) => Key::FastStart,
            Change::UpdateCheck(_) => Key::UpdateCheck,
            Change::Finish(_) => Key::Finish,
            Change::Category(_) => Key::Category,
            Change::Panel(_) => Key::Panel,
            Change::BarLoad(_) => Key::BarLoad,
            Change::BarSpeed(_) => Key::BarSpeed,
            Change::BarAudio(_) => Key::BarAudio,
            Change::DeviceSize(_) => Key::DeviceSize,
            Change::PanelHeight(_) => Key::PanelHeight,
            Change::Tx6Size(_) => Key::Tx6Size,
        }
    }
}

/// A line's value: in quotes, what is between the first and the last (a path may hold a `#`);
/// else up to a `#`.
fn value(v: &str) -> &str {
    let v = v.trim();
    if let Some(q) = v.strip_prefix('"') {
        return q.rfind('"').map_or(q, |end| &q[..end]);
    }
    v.split('#').next().unwrap_or("").trim()
}

/// The sides a window's part can have, points.
const SIDES: std::ops::RangeInclusive<u32> = 100..=8000;

/// A size as `WIDTH x HEIGHT`.
fn size(v: &str) -> Result<(u32, u32), &'static str> {
    let side = |v: &str| v.trim().parse().ok().filter(|n| SIDES.contains(n));
    v.split_once('x')
        .and_then(|(w, h)| Some((side(w)?, side(h)?)))
        .ok_or("a size in points, as 1252 x 489")
}

fn on_off(v: &str) -> Result<bool, &'static str> {
    match v {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("on or off"),
    }
}

impl Settings {
    /// Set what `c` says.
    pub fn apply(&mut self, c: &Change) {
        match c.clone() {
            Change::Theme(t) => self.theme = t,
            Change::AudioView(v) => self.audio_view = v,
            Change::DisplayUnder(z) => self.display_zoom = Some(z),
            Change::Direction(o) => self.orientation = o,
            Change::SwapRb(b) => self.swap_rb = b,
            Change::Invert(b) => self.invert = b,
            Change::TextSize(n) => self.text_size = n,
            Change::Sound(b) => self.sound = b,
            Change::AudioDelay(ms) => self.audio_delay_ms = ms,
            Change::MidiIn(m) => self.midi_in = m,
            Change::UsbMidi(b) => self.usb_midi = b,
            Change::Screenshots(d) => self.screenshots_dir = d,
            Change::Videos(d) => self.videos_dir = d,
            Change::RealTime(b) => self.real_time = b,
            Change::FastStart(b) => self.fast_start = b,
            Change::UpdateCheck(b) => self.update_check = b,
            Change::Finish(f) => self.tx6_finish = f,
            Change::Category(c) => self.category = c,
            Change::Panel(b) => self.panel = b,
            Change::BarLoad(b) => self.bar_load = b,
            Change::BarSpeed(b) => self.bar_speed = b,
            Change::BarAudio(b) => self.bar_audio = b,
            Change::DeviceSize(s) => self.kept.device = s,
            Change::PanelHeight(h) => self.kept.panel = h,
            Change::Tx6Size(s) => self.kept.tx6 = s,
        }
    }

    /// The display under the face.
    pub fn zoom(&self) -> DisplayZoom {
        self.display_zoom.unwrap_or_default()
    }

    /// Read from the text of a settings file, with a line for each name it does not know and
    /// each value it cannot read (those settings are at their defaults).
    pub fn parse(text: &str) -> (Settings, Vec<String>) {
        let mut s = Settings::default();
        let mut bad = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                bad.push(format!("\"{line}\" is not a name = value line"));
                continue;
            };
            let (k, v) = (k.trim(), value(v));
            match s.read(k, v) {
                Ok(true) => {}
                Ok(false) => bad.push(format!("{k} is not a setting")),
                Err(want) => bad.push(format!("{k} = {v}: not {want}; the default is used")),
            }
        }
        (s, bad)
    }

    /// The value `v` of the name `k`: whether the name is known; what a value should be when it
    /// cannot be read.
    fn read(&mut self, k: &str, v: &str) -> Result<bool, &'static str> {
        let folder = |v: &str| {
            let p = PathBuf::from(v);
            p.is_absolute().then_some(p).ok_or("a full folder path")
        };
        let c = match k {
            "audio_view" => Change::AudioView(match v {
                "waveform" => AudioView::Waveform,
                "spectrum" => AudioView::Spectrum,
                _ => return Err("waveform or spectrum"),
            }),
            "theme" => Change::Theme(
                Theme::ALL
                    .into_iter()
                    .find(|t| t.name() == v)
                    .ok_or("system, light or dark")?,
            ),
            "display_under" => {
                Change::DisplayUnder(DisplayZoom::parse(v).ok_or("off, 1, 1.5 or 2")?)
            }
            "display_direction" => Change::Direction(match v {
                "landscape" => Orientation::Landscape,
                "panel" => Orientation::Panel,
                _ => return Err("landscape or panel"),
            }),
            "swap_red_blue" => Change::SwapRb(on_off(v)?),
            "invert_colours" => Change::Invert(on_off(v)?),
            "text_size" => Change::TextSize(
                v.parse()
                    .ok()
                    .filter(|n| (1..=MAX_TEXT_SIZE).contains(n))
                    .ok_or("1 to 4")?,
            ),
            "sound" => Change::Sound(on_off(v)?),
            "audio_delay_ms" => Change::AudioDelay(
                v.parse()
                    .ok()
                    .filter(|n| *n <= MAX_AUDIO_DELAY_MS)
                    .ok_or("0 to 2000")?,
            ),
            "midi_in" => Change::MidiIn(match v {
                "all" => MidiIn::All,
                "off" => MidiIn::Off,
                _ => match v.strip_prefix("port:") {
                    Some(n) if !n.is_empty() => MidiIn::Named(n.into()),
                    _ => return Err("all, off or port:NAME"),
                },
            }),
            "usb_midi" => Change::UsbMidi(on_off(v)?),
            "screenshots_folder" => Change::Screenshots(Some(folder(v)?)),
            "videos_folder" => Change::Videos(Some(folder(v)?)),
            "real_time" => Change::RealTime(on_off(v)?),
            "fast_start" => Change::FastStart(on_off(v)?),
            "check_for_updates" => Change::UpdateCheck(on_off(v)?),
            "tx6_finish" => Change::Finish(
                Finish::ALL
                    .into_iter()
                    .find(|f| f.name() == v)
                    .ok_or("silver or black")?,
            ),
            "settings_page" => Change::Category(
                Category::ALL
                    .into_iter()
                    .find(|c| c.name() == v)
                    .ok_or("a page of the Settings window")?,
            ),
            "panel" => Change::Panel(on_off(v)?),
            "bar_load" => Change::BarLoad(on_off(v)?),
            "bar_speed" => Change::BarSpeed(on_off(v)?),
            "bar_audio" => Change::BarAudio(on_off(v)?),
            "device_size" => Change::DeviceSize(Some(size(v)?)),
            "panel_height" => Change::PanelHeight(Some(
                v.parse()
                    .ok()
                    .filter(|n| SIDES.contains(n))
                    .ok_or("a height in points, 100 to 8000")?,
            )),
            "tx6_size" => Change::Tx6Size(Some(size(v)?)),
            "display_zoom" => return Ok(true),
            _ => return Ok(false),
        };
        self.apply(&c);
        Ok(true)
    }

    /// As a settings file: the audio view, and what is not at its default.
    pub fn to_text(&self) -> String {
        let d = Settings::default();
        let onoff = |b: bool| if b { "on" } else { "off" }.to_string();
        let differs = |a: bool, d: bool| (a != d).then(|| onoff(a));
        // a line is one line: a name with a line end in it cannot be kept
        let quoted = |s: String| (!s.contains(['\n', '\r'])).then(|| format!("\"{s}\""));
        let sides = |(w, h): (u32, u32)| format!("{w} x {h}");
        let folder = |p: &Option<PathBuf>| p.as_ref().and_then(|p| quoted(p.display().to_string()));
        let values: [Option<String>; FILE_KEYS.len()] = [
            Some(self.audio_view.name().into()),
            (self.theme != d.theme).then(|| self.theme.name().into()),
            self.display_zoom
                .map(|z| z.name().trim_end_matches('x').into()),
            (self.orientation != d.orientation).then(|| "panel".into()),
            differs(self.swap_rb, d.swap_rb),
            differs(self.invert, d.invert),
            (self.text_size != d.text_size).then(|| self.text_size.to_string()),
            differs(self.sound, d.sound),
            (self.audio_delay_ms != d.audio_delay_ms).then(|| self.audio_delay_ms.to_string()),
            match &self.midi_in {
                MidiIn::All => None,
                MidiIn::Off => Some("off".into()),
                MidiIn::Named(n) => quoted(format!("port:{n}")),
            },
            differs(self.usb_midi, d.usb_midi),
            folder(&self.screenshots_dir),
            folder(&self.videos_dir),
            differs(self.real_time, d.real_time),
            differs(self.fast_start, d.fast_start),
            differs(self.update_check, d.update_check),
            (self.tx6_finish != d.tx6_finish).then(|| self.tx6_finish.name().into()),
            (self.category != d.category).then(|| self.category.name().into()),
            differs(self.panel, d.panel),
            differs(self.bar_load, d.bar_load),
            differs(self.bar_speed, d.bar_speed),
            differs(self.bar_audio, d.bar_audio),
            self.kept.device.map(sides),
            self.kept.panel.map(|h| h.to_string()),
            self.kept.tx6.map(sides),
        ];
        let mut t = String::from("# emu-xy window settings (written by the window)\n");
        for (k, v) in FILE_KEYS.iter().zip(values) {
            if let Some(v) = v {
                t.push_str(&format!("{k} = {v}\n"));
            }
        }
        t
    }

    /// Read from `path`, with [`Settings::parse`]'s lines; the defaults when it cannot be read.
    pub fn load(path: Option<&Path>) -> (Settings, Vec<String>) {
        path.and_then(|p| std::fs::read(p).ok())
            .map_or_else(Default::default, |b| {
                Settings::parse(&String::from_utf8_lossy(&b))
            })
    }

    /// Write to `path`, creating its directory; written to a temporary file beside it and
    /// renamed, so a reader never sees half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("txt.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, path)
    }
}

/// The settings as the window uses them: the file's, with what the command line gave for this
/// run over them. Every change, from the page, a menu or a hotkey, goes through [`Prefs::set`].
#[derive(Clone, Debug, Default)]
pub struct Prefs {
    /// As the file has them (what [`Prefs::set`] writes).
    file: Settings,
    /// As they are in use.
    now: Settings,
    given: Vec<Change>,
    path: Option<PathBuf>,
}

impl Prefs {
    /// The file's settings `file` (at `path`; `None`: nothing is saved) under the command
    /// line's `given`.
    pub fn new(file: Settings, given: Vec<Change>, path: Option<PathBuf>) -> Prefs {
        let mut now = file.clone();
        for c in &given {
            now.apply(c);
        }
        Prefs {
            file,
            now,
            given,
            path,
        }
    }

    /// The settings in use.
    pub fn now(&self) -> &Settings {
        &self.now
    }

    /// The settings of the file.
    pub fn file(&self) -> &Settings {
        &self.file
    }

    /// Whether `k` is as the command line set it for this run.
    pub fn given(&self, k: Key) -> bool {
        self.given.iter().any(|c| c.key() == k)
    }

    /// Change a setting and write the file; a change made in the window takes the place of what
    /// the command line gave. Why it was not saved, if it was not (it is in use all the same).
    pub fn set(&mut self, c: &Change) -> Result<(), String> {
        self.given.retain(|g| g.key() != c.key());
        self.now.apply(c);
        let before = self.file.clone();
        self.file.apply(c);
        match &self.path {
            Some(p) if self.file != before => self
                .file
                .save(p)
                .map_err(|e| format!("settings: not saved: {}: {e}", p.display())),
            _ => Ok(()),
        }
    }
}

/// Where the settings are: `settings.txt` beside the key map file. `None` without a home
/// directory.
pub fn settings_path() -> Option<PathBuf> {
    crate::keymap::user_map_path().map(|p| p.with_file_name("settings.txt"))
}

/// The folder the window saves into when no path is given: `saves` in the per-user folder
/// (`board::boot::config_dir`), so that a window started from Finder or Explorer, whose working
/// directory is `/` or the program's folder, does not write there.
pub const SAVES_DIR: &str = "saves";

/// Where a file named `name` goes by default (the machine snapshot `emu-xy.snap`, the input
/// recording `emu-xy.rec`): in [`SAVES_DIR`] of the per-user folder, else (no per-user folder) in
/// the working directory.
pub fn default_save(name: &str) -> PathBuf {
    default_save_in(board::boot::config_dir().as_deref(), name)
}

/// [`default_save`] with the per-user folder `config` (tests).
pub fn default_save_in(config: Option<&Path>, name: &str) -> PathBuf {
    match config {
        Some(d) => d.join(SAVES_DIR).join(name),
        None => PathBuf::from(name),
    }
}

/// The command-line runner (`emu-xy`, `emu-xy.exe` on Windows) beside the window's program
/// `exe`, when it is there: inside the macOS app bundle (`Contents/MacOS`) or in the Windows
/// release's folder, neither of which is on `PATH`.
pub fn cli_beside(exe: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "emu-xy.exe"
    } else {
        "emu-xy"
    };
    Some(exe.parent()?.join(name)).filter(|p| p.is_file())
}

/// `p` for display, with the home folder `home` written `~` (macOS and Linux), so that a
/// path in the per-user folder fits a panel row.
pub fn short_path(p: &Path, home: Option<&Path>) -> String {
    match home
        .filter(|_| !cfg!(windows))
        .and_then(|h| p.strip_prefix(h).ok())
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

/// Start one of the system's programs, which runs on its own; its failure to start is the error.
fn start(c: &mut std::process::Command) -> Result<(), String> {
    let name = c.get_program().to_string_lossy().into_owned();
    c.spawn().map(drop).map_err(|e| format!("{name}: {e}"))
}

/// The program that opens a folder or an address: Finder and the browser through `open`,
/// Explorer, or `xdg-open`.
const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else if cfg!(windows) {
    "explorer"
} else {
    "xdg-open"
};

/// Open the folder `dir` in the system's file manager, making it first.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    start(std::process::Command::new(OPENER).arg(dir))
        .map_err(|e| format!("{e} ({})", dir.display()))
}

/// Open the address `url`, one this program made, in the user's browser.
pub fn open_url(url: &str) -> Result<(), String> {
    start(std::process::Command::new(OPENER).arg(url)).map_err(|e| format!("{e} ({url})"))
}

/// Show the file `p` in Finder or Explorer, selected in its folder (elsewhere: the folder).
pub fn show_file(p: &Path) -> Result<(), String> {
    let mut c = std::process::Command::new(OPENER);
    #[cfg(target_os = "macos")]
    c.arg("-R").arg(p);
    // Explorer reads its own command line: the quotes go round the path alone
    #[cfg(windows)]
    {
        let mut a = std::ffi::OsString::from("/select,\"");
        a.push(p);
        a.push("\"");
        std::os::windows::process::CommandExt::raw_arg(&mut c, a);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    c.arg(p.parent().unwrap_or(p));
    start(&mut c).map_err(|e| format!("{e} ({})", p.display()))
}

impl crate::ui::Hotkey {
    /// The setting this hotkey (and the menu item that does the same) changes, `s` being the
    /// settings now and `real_time` the emulator's pacing; `None`: it is not a setting's.
    pub fn change(self, s: &Settings, real_time: bool) -> Option<Change> {
        use crate::ui::Hotkey;
        Some(match self {
            Hotkey::ToggleThrottle => Change::RealTime(!real_time),
            Hotkey::CycleOrientation => Change::Direction(match s.orientation {
                Orientation::Landscape => Orientation::Panel,
                Orientation::Panel => Orientation::Landscape,
            }),
            Hotkey::CycleZoom => Change::DisplayUnder(s.zoom().next()),
            Hotkey::SwapRb => Change::SwapRb(!s.swap_rb),
            Hotkey::Invert => Change::Invert(!s.invert),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every setting away from its default.
    fn all_changed() -> Vec<Change> {
        // an absolute path on the host the test runs on, with a comment sign and a space in it
        let dir = std::env::temp_dir().join("My #1 shots");
        vec![
            Change::AudioView(AudioView::Spectrum),
            Change::Theme(Theme::Light),
            Change::DisplayUnder(DisplayZoom::X1_5),
            Change::Direction(Orientation::Panel),
            Change::SwapRb(true),
            Change::Invert(true),
            Change::TextSize(2),
            Change::Sound(false),
            Change::AudioDelay(120),
            Change::MidiIn(MidiIn::Named("Keys #2 \"USB\"".into())),
            Change::UsbMidi(true),
            Change::Screenshots(Some(dir.clone())),
            Change::Videos(Some(dir.join("v"))),
            Change::RealTime(false),
            Change::FastStart(false),
            Change::UpdateCheck(false),
            Change::Finish(Finish::Black),
            Change::Category(Category::Folders),
            Change::Panel(true),
            Change::BarLoad(false),
            Change::BarSpeed(false),
            Change::BarAudio(false),
            Change::DeviceSize(Some((1400, 600))),
            Change::PanelHeight(Some(333)),
            Change::Tx6Size(Some((900, 700))),
        ]
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-xy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn each_setting_is_saved_and_read_back_and_an_untouched_file_says_little() {
        let dir = tmp("each-setting");
        let path = dir.join("sub").join("settings.txt");
        assert_eq!(all_changed().len(), FILE_KEYS.len(), "every setting");
        for (c, k) in all_changed().iter().zip(FILE_KEYS) {
            let _ = std::fs::remove_file(&path);
            let mut p = Prefs::new(Settings::default(), Vec::new(), Some(path.clone()));
            p.set(c).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains(&format!("\n{k} = ")), "{k}: {text}");
            let (back, bad) = Settings::load(Some(&path));
            assert_eq!(bad, Vec::<String>::new());
            assert_eq!(&back, p.now(), "{k}");
            assert_ne!(back, Settings::default(), "{k}");
        }
        // all at once
        let mut s = Settings::default();
        all_changed().iter().for_each(|c| s.apply(c));
        assert_eq!(Settings::parse(&s.to_text()), (s, Vec::new()));
        assert_eq!(
            Settings::default().to_text().lines().count(),
            2,
            "the defaults are not written, but for the audio view"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_settings_file_reads_as_it_did() {
        let old = "# emu-xy window settings (written by the window)\naudio_view = spectrum\n\
                   display_under = 1.5\n";
        let (s, bad) = Settings::parse(old);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(s.audio_view, AudioView::Spectrum);
        assert_eq!(s.display_zoom, Some(DisplayZoom::X1_5));
        assert_eq!(s.to_text(), old, "and is written the same");
        // the older key is not read, and is no error
        assert_eq!(
            Settings::parse("display_zoom = 2\n"),
            (Settings::default(), Vec::new())
        );
        assert_eq!(
            Settings::parse("audio_view = spectrum # here\n")
                .0
                .audio_view,
            AudioView::Spectrum
        );
        assert_eq!(
            Settings::parse("display_under = 2x\n").0.display_zoom,
            Some(DisplayZoom::X2)
        );
        // off is kept as a choice
        let off = Settings {
            display_zoom: Some(DisplayZoom::Off),
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&off.to_text()).0, off);
        assert_eq!(Settings::load(Some(Path::new("/no/such/file"))).1.len(), 0);
    }

    #[test]
    fn a_bad_value_falls_back_to_the_default_and_says_so() {
        for (line, says) in [
            ("audio_view = sideways", "waveform or spectrum"),
            ("theme = blue", "system, light or dark"),
            ("display_under = 7", "off, 1, 1.5 or 2"),
            ("display_direction = up", "landscape or panel"),
            ("swap_red_blue = maybe", "on or off"),
            ("invert_colours = 1", "on or off"),
            ("text_size = 9", "1 to 4"),
            ("panel = 1", "on or off"),
            ("device_size = 1252", "a size in points, as 1252 x 489"),
            ("tx6_size = 9 x 700", "a size in points, as 1252 x 489"),
            ("panel_height = tall", "a height in points, 100 to 8000"),
            ("sound =", "on or off"),
            ("audio_delay_ms = -3", "0 to 2000"),
            ("audio_delay_ms = 99999", "0 to 2000"),
            ("midi_in = port:", "all, off or port:NAME"),
            ("usb_midi = yes", "on or off"),
            ("screenshots_folder = \"pictures\"", "a full folder path"),
            ("videos_folder = \"\"", "a full folder path"),
            ("real_time = 0.5", "on or off"),
            ("fast_start = later", "on or off"),
            ("check_for_updates = weekly", "on or off"),
            ("settings_page = 3", "a page"),
            ("unknown = 3", "unknown is not a setting"),
            ("what is this", "not a name = value line"),
        ] {
            let (s, bad) = Settings::parse(&format!("# c\n{line}\ninvert_colours = on\n"));
            assert_eq!(bad.len(), 1, "{line}: {bad:?}");
            assert!(bad[0].contains(says), "{line}: {bad:?}");
            assert_eq!(
                s,
                Settings {
                    invert: true,
                    ..Settings::default()
                },
                "{line}: the others are read"
            );
        }
        // not even text
        let dir = tmp("bad-settings");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.txt");
        std::fs::write(&p, [0xff, 0xfe, 0, 1]).unwrap();
        assert_eq!(Settings::load(Some(&p)).0, Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_command_line_wins_for_the_run_and_is_not_written() {
        let dir = tmp("given");
        let path = dir.join("settings.txt");
        let keys: Vec<Key> = all_changed().iter().map(Change::key).collect();
        for given in all_changed() {
            let _ = std::fs::remove_file(&path);
            let k = given.key();
            let mut p = Prefs::new(Settings::default(), vec![given.clone()], Some(path.clone()));
            let mut want = Settings::default();
            want.apply(&given);
            assert_eq!(p.now(), &want, "{k:?}: in use");
            for other in &keys {
                assert_eq!(p.given(*other), *other == k, "{k:?} {other:?}");
            }
            // another setting saved: the file does not get the command line's value
            let other = all_changed().into_iter().find(|c| c.key() != k).unwrap();
            p.set(&other).unwrap();
            let mut file = Settings::default();
            file.apply(&other);
            assert_eq!(Settings::load(Some(&path)).0, file, "{k:?}");
            // changed in the window: the change is used, saved, and no longer the command line's
            p.set(&given).unwrap();
            assert!(!p.given(k));
            file.apply(&given);
            assert_eq!(Settings::load(Some(&path)).0, file, "{k:?}");
        }
        // over a file that says otherwise
        let mut file = Settings::default();
        file.apply(&Change::DisplayUnder(DisplayZoom::X2));
        let p = Prefs::new(
            file.clone(),
            vec![Change::DisplayUnder(DisplayZoom::Off)],
            None,
        );
        assert_eq!(p.now().zoom(), DisplayZoom::Off);
        assert_eq!(p.file(), &file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cannot_be_written_is_said_and_the_change_is_in_use() {
        let dir = tmp("unwritable");
        std::fs::create_dir_all(&dir).unwrap();
        // a folder where the file should be
        let path = dir.join("settings.txt");
        std::fs::create_dir_all(path.join("x")).unwrap();
        let mut p = Prefs::new(Settings::default(), Vec::new(), Some(path));
        let e = p.set(&Change::Invert(true)).unwrap_err();
        assert!(e.contains("not saved"), "{e}");
        assert!(p.now().invert);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_command_line_runner_is_found_beside_the_window() {
        let dir = std::env::temp_dir().join(format!("emu-xy-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("emu-xy-gui");
        assert_eq!(cli_beside(&exe), None);
        let name = if cfg!(windows) {
            "emu-xy.exe"
        } else {
            "emu-xy"
        };
        std::fs::write(dir.join(name), b"").unwrap();
        assert_eq!(cli_beside(&exe), Some(dir.join(name)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_in_the_home_folder_is_shortened() {
        let h = Path::new("/h");
        let p = Path::new("/h/Library/Application Support/emu-xy");
        let want = if cfg!(windows) {
            p.display().to_string()
        } else {
            "~/Library/Application Support/emu-xy".into()
        };
        assert_eq!(short_path(p, Some(h)), want);
        assert_eq!(short_path(Path::new("/opt/x"), Some(h)), "/opt/x");
        assert_eq!(short_path(p, None), p.display().to_string());
    }

    #[test]
    fn saves_go_into_the_per_user_folder() {
        assert_eq!(
            default_save_in(Some(Path::new("/c")), "emu-xy.snap"),
            Path::new("/c/saves/emu-xy.snap")
        );
        assert_eq!(default_save_in(None, "emu-xy.rec"), Path::new("emu-xy.rec"));
    }
}
