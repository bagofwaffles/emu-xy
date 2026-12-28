//! What a TX-6 keeps between runs, in a folder of its own: its memories, written when the unit
//! has changed them, and how its controls stand.

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use board::Tx6Section;

use super::unit::Unit;
use super::{Listen, Look, TRACKS};

/// What the memories were made from ([`made_from`]).
const MADE_FROM: &str = "made-from.txt";
/// The file with the controls.
const CONTROLS: &str = "controls.txt";

/// The folder of the unit that the board file at `board` gives, in the storage folder `dir`.
pub fn folder(dir: &Path, board: &Path) -> PathBuf {
    let name = crate::storage::storage_file(dir, board);
    name.with_extension("tx-6")
}

/// What `t` makes a unit's memories from: each file's name and length, and a sum of its bytes.
pub fn made_from(t: &Tx6Section) -> Result<String, String> {
    let mut files = Vec::new();
    for d in t
        .firmware
        .iter()
        .flat_map(|f| ["blackfin/bin", "ble/bin"].map(|d| f.join(d)))
    {
        let all = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        files.extend(
            all.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file()),
        );
    }
    files.sort();
    files.extend(t.flash.clone());
    let mut text = String::new();
    for f in files {
        let data = std::fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        // FNV-1a
        let sum = data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
        });
        text.push_str(&format!("{name} {} {sum:016x}\n", data.len()));
    }
    Ok(text)
}

/// Whether the memories in `folder` are of the unit that `made_from` makes. When they are another
/// unit's, its files are put into the folder `before` there, and this one starts as new.
pub fn same_unit(folder: &Path, made_from: &str) -> Result<bool, String> {
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let stamp = folder.join(MADE_FROM);
    if std::fs::read_to_string(&stamp).is_ok_and(|t| t == made_from) {
        return Ok(true);
    }
    std::fs::create_dir_all(folder).map_err(|e| err(folder, e))?;
    let all = std::fs::read_dir(folder).map_err(|e| err(folder, e))?;
    let old: Vec<PathBuf> = all
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "bin"))
        .collect();
    if !old.is_empty() {
        let before = folder.join("before");
        std::fs::create_dir_all(&before).map_err(|e| err(&before, e))?;
        for p in old {
            let to = before.join(p.file_name().unwrap_or_default());
            std::fs::rename(&p, &to).map_err(|e| err(&p, e))?;
        }
    }
    write(&stamp, made_from.as_bytes()).map(|()| false)
}

/// All of the file or nothing.
fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    let new = path.with_extension("new");
    std::fs::write(&new, data)
        .and_then(|()| std::fs::rename(&new, path))
        .map_err(|e| {
            format!(
                "the device's memory cannot be kept: {}: {e}",
                path.display()
            )
        })
}

/// Writes a unit's memories down.
pub struct Keeper {
    folder: PathBuf,
    /// As they are in the files.
    saved: Vec<Vec<u8>>,
    controls: String,
    writing: Option<JoinHandle<Result<(), String>>>,
}

impl Keeper {
    /// For a unit that has just been made from the files in `folder`.
    pub fn new(folder: &Path, unit: &dyn Unit) -> Keeper {
        Keeper {
            folder: folder.to_path_buf(),
            saved: unit.memories().iter().map(|m| m.1.to_vec()).collect(),
            controls: std::fs::read_to_string(folder.join(CONTROLS)).unwrap_or_default(),
            writing: None,
        }
    }

    /// The controls as they were left.
    pub fn controls(&self) -> Option<Placed> {
        Placed::read(&self.controls)
    }

    /// Writes what has changed, on a thread of its own; an error is of the last time.
    pub fn keep(&mut self, unit: &dyn Unit, placed: &Placed) -> Result<(), String> {
        if self.writing.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(());
        }
        let last = self.done();
        let mut files: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        for ((name, now), was) in unit.memories().into_iter().zip(&mut self.saved) {
            if now != was.as_slice() {
                was.clear();
                was.extend_from_slice(now);
                files.push((self.folder.join(name), was.clone()));
            }
        }
        let text = placed.text();
        if text != self.controls {
            files.push((self.folder.join(CONTROLS), text.clone().into_bytes()));
            self.controls = text;
        }
        if !files.is_empty() {
            let folder = self.folder.clone();
            self.writing = Some(std::thread::spawn(move || {
                std::fs::create_dir_all(&folder)
                    .map_err(|e| format!("{}: {e}", folder.display()))?;
                files.iter().try_for_each(|(path, data)| write(path, data))
            }));
        }
        last
    }

    /// Waits for what is being written.
    pub fn done(&mut self) -> Result<(), String> {
        match self.writing.take().map(JoinHandle::join) {
            None => Ok(()),
            Some(Ok(r)) => r,
            Some(Err(_)) => Err("the device's memory cannot be kept".into()),
        }
    }
}

/// How the controls stand that stay where they are put, and which output is heard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub knob: [[u8; TRACKS as usize]; 3],
    pub fader: [u8; TRACKS as usize],
    pub adapter: bool,
    pub listen: Listen,
}

impl Placed {
    pub fn of(l: &Look, listen: Listen) -> Placed {
        Placed {
            knob: l.knob,
            fader: l.fader,
            adapter: l.adapter,
            listen,
        }
    }

    fn text(&self) -> String {
        let row = |r: &[u8]| r.iter().map(u8::to_string).collect::<Vec<_>>().join(" ");
        let knobs: String = self
            .knob
            .iter()
            .map(|r| format!("knobs {}\n", row(r)))
            .collect();
        format!(
            "{knobs}faders {}\nadapter {}\nlisten {}\n",
            row(&self.fader),
            u8::from(self.adapter),
            self.listen.name()
        )
    }

    /// `None` when something is missing or not a place.
    fn read(text: &str) -> Option<Placed> {
        let mut rows = Vec::new();
        let (mut adapter, mut listen) = (None, None);
        for l in text.lines() {
            let (what, rest) = l.split_once(' ')?;
            match what {
                "knobs" | "faders" => {
                    let v: Vec<u8> = rest.split(' ').map_while(|v| v.parse().ok()).collect();
                    rows.push(<[u8; TRACKS as usize]>::try_from(v).ok()?);
                }
                "adapter" => adapter = Some(rest == "1"),
                "listen" => listen = Listen::ALL.into_iter().find(|l| l.name() == rest),
                _ => {}
            }
        }
        let [a, b, c, fader] = rows.try_into().ok()?;
        Some(Placed {
            knob: [a, b, c],
            fader,
            adapter: adapter?,
            listen: listen?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::unit::FakeUnit;
    use super::*;

    #[test]
    fn the_controls_are_read_as_they_were_written() {
        let p = Placed {
            knob: [[1; 6], [2, 3, 4, 5, 6, 7], [255; 6]],
            fader: [0, 9, 200, 7, 8, 255],
            adapter: true,
            listen: Listen::Cue,
        };
        assert_eq!(Placed::read(&p.text()), Some(p));
        for bad in ["", "knobs 1 2\n", "knobs 1 2 3 4 5 256\n"] {
            assert_eq!(Placed::read(bad), None);
        }
    }

    #[test]
    fn another_firmware_makes_a_new_unit_and_keeps_the_old_ones_memories() {
        let dir = std::env::temp_dir().join(format!("emu-xy-tx6-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = |d: &str| dir.join("fw").join(d);
        for d in ["blackfin/bin", "ble/bin"] {
            std::fs::create_dir_all(bin(d)).unwrap();
        }
        std::fs::write(bin("blackfin/bin/os.ldr"), b"one").unwrap();
        let t = Tx6Section {
            firmware: Some(dir.join("fw")),
            flash: None,
        };
        let kept = dir.join("kept");
        let one = made_from(&t).unwrap();
        assert_eq!(same_unit(&kept, &one), Ok(false), "never ran");
        std::fs::write(kept.join("flash.bin"), b"mine").unwrap();
        assert_eq!(same_unit(&kept, &one), Ok(true));
        std::fs::write(bin("blackfin/bin/os.ldr"), b"two").unwrap();
        assert_eq!(same_unit(&kept, &made_from(&t).unwrap()), Ok(false));
        assert!(!kept.join("flash.bin").exists());
        assert_eq!(
            std::fs::read(kept.join("before/flash.bin")).unwrap(),
            b"mine"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_changed_is_written_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("emu-xy-tx6-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut u = FakeUnit::new();
        let mut k = Keeper::new(&dir, &u);
        assert_eq!(k.controls(), None);
        let p = Placed::of(&u.look(), Listen::Main);
        k.keep(&u, &p).and_then(|()| k.done()).unwrap();
        assert!(dir.join("controls.txt").is_file() && !dir.join("flash.bin").exists());
        u.button(3, true);
        k.keep(&u, &p).and_then(|()| k.done()).unwrap();
        assert_eq!(std::fs::read(dir.join("flash.bin")).unwrap()[3], 1);
        assert_eq!(Keeper::new(&dir, &u).controls(), Some(p));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
