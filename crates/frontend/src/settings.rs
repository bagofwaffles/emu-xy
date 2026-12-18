//! The window's remembered settings: `settings.txt` beside the key editor's `keymap.txt`
//! (`crate::keymap::user_map_path`: `$EMU_XY_CONFIG_DIR`, else the per-user configuration
//! directory), `name = value` lines, `#` comments. What is in it: the Audio section's view
//! (`audio_view = waveform` or `spectrum`) and the display under the face (`display_under =
//! off`, `1`, `1.5` or `2`; `--display-zoom` overrides it). A missing file, a line it does not
//! know or a value it cannot read leaves that setting at its default. (The older
//! `display_zoom` line, from when the display under the face was always shown, is ignored, so
//! the face's own display, now drawn 1:1, is what a window first shows.)

use std::path::{Path, PathBuf};

use crate::ui::DisplayZoom;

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

/// The settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub audio_view: AudioView,
    /// `None`: not set (the default zoom).
    pub display_zoom: Option<DisplayZoom>,
}

impl Settings {
    /// Read from the text of a settings file.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match (k.trim(), v.trim()) {
                ("audio_view", "waveform") => s.audio_view = AudioView::Waveform,
                ("audio_view", "spectrum") => s.audio_view = AudioView::Spectrum,
                ("display_under", z) => {
                    if let Some(z) = DisplayZoom::parse(z) {
                        s.display_zoom = Some(z);
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// As a settings file.
    pub fn to_text(&self) -> String {
        let mut t = String::from("# emu-xy window settings (written by the window)\n");
        t.push_str(&format!("audio_view = {}\n", self.audio_view.name()));
        if let Some(z) = self.display_zoom {
            t.push_str(&format!(
                "display_under = {}\n",
                z.name().trim_end_matches('x')
            ));
        }
        t
    }

    /// Read from `path`; the defaults when it cannot be read.
    pub fn load(path: Option<&Path>) -> Settings {
        path.and_then(|p| std::fs::read_to_string(p).ok())
            .map_or_else(Settings::default, |t| Settings::parse(&t))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_round_trip_and_ignore_what_they_do_not_know() {
        let s = Settings {
            audio_view: AudioView::Spectrum,
            display_zoom: Some(DisplayZoom::X1_5),
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
        let t = "# c\nunknown = 3\naudio_view = sideways\ndisplay_zoom = 7\n";
        assert_eq!(Settings::parse(t), Settings::default());
        assert_eq!(
            Settings::parse("audio_view = spectrum # here\n").audio_view,
            AudioView::Spectrum
        );
        // off round-trips; the older key is not read
        let off = Settings {
            display_zoom: Some(DisplayZoom::Off),
            ..s
        };
        assert_eq!(Settings::parse(&off.to_text()), off);
        assert_eq!(Settings::parse("display_zoom = 2\n").display_zoom, None);
        assert_eq!(
            Settings::parse("display_under = 2x\n").display_zoom,
            Some(DisplayZoom::X2)
        );
    }

    #[test]
    fn saves_go_into_the_per_user_folder() {
        assert_eq!(
            default_save_in(Some(Path::new("/c")), "emu-xy.snap"),
            Path::new("/c/saves/emu-xy.snap")
        );
        assert_eq!(default_save_in(None, "emu-xy.rec"), Path::new("emu-xy.rec"));
    }

    #[test]
    fn the_audio_view_is_saved_and_read_back() {
        let dir = std::env::temp_dir().join(format!("emu-xy-settings-{}", std::process::id()));
        let path = dir.join("sub").join("settings.txt");
        assert_eq!(Settings::load(Some(&path)), Settings::default(), "no file");
        let mut s = Settings::load(Some(&path));
        s.audio_view = s.audio_view.other();
        s.save(&path).unwrap();
        assert_eq!(Settings::load(Some(&path)).audio_view, AudioView::Spectrum);
        s.audio_view = s.audio_view.other();
        s.save(&path).unwrap();
        assert_eq!(Settings::load(Some(&path)).audio_view, AudioView::Waveform);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
