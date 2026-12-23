//! The system's file dialogs, all opened here, so that a `--ui-script` run can answer them
//! ([`super::script`]): a native dialog takes no scripted input.

use rfd::FileDialog;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;

/// A script's answers, the next first: the paths picked, none for Cancel.
#[derive(Debug, Default)]
struct Answers {
    next: VecDeque<Vec<PathBuf>>,
    /// A dialog was asked for with no answer waiting.
    missing: bool,
}

/// `None`: the dialogs are the system's.
static SCRIPTED: Mutex<Option<Answers>> = Mutex::new(None);

/// From now on no dialog opens: each takes the next [`answer`], or is cancelled.
pub fn scripted() {
    if let Ok(mut s) = SCRIPTED.lock() {
        s.get_or_insert_default();
    }
}

/// The next dialog's answer: these paths, or Cancel when there are none.
pub fn answer(paths: Vec<PathBuf>) {
    if let Ok(mut s) = SCRIPTED.lock() {
        s.get_or_insert_default().next.push_back(paths);
    }
}

/// Whether a dialog was asked for without an answer since the last call.
pub fn unanswered() -> bool {
    let mut s = SCRIPTED.lock().ok();
    let a = s.as_mut().and_then(|s| s.as_mut());
    a.is_some_and(|a| std::mem::take(&mut a.missing))
}

/// What the script answers; `None` when the system is to be asked.
fn from_script() -> Option<Option<Vec<PathBuf>>> {
    let mut s = SCRIPTED.lock().ok()?;
    let a = s.as_mut()?;
    let paths = a.next.pop_front();
    a.missing |= paths.is_none();
    Some(paths.filter(|p| !p.is_empty()))
}

fn one(d: FileDialog, ask: fn(FileDialog) -> Option<PathBuf>) -> Option<PathBuf> {
    match from_script() {
        Some(a) => a.and_then(|p| p.into_iter().next()),
        None => ask(d),
    }
}

/// [`FileDialog::pick_file`].
pub fn pick_file(d: FileDialog) -> Option<PathBuf> {
    one(d, FileDialog::pick_file)
}

/// [`FileDialog::pick_folder`].
pub fn pick_folder(d: FileDialog) -> Option<PathBuf> {
    one(d, FileDialog::pick_folder)
}

/// [`FileDialog::save_file`].
pub fn save_file(d: FileDialog) -> Option<PathBuf> {
    one(d, FileDialog::save_file)
}

/// [`FileDialog::pick_files`].
pub fn pick_files(d: FileDialog) -> Option<Vec<PathBuf>> {
    from_script().unwrap_or_else(|| d.pick_files())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scripted_run_opens_no_dialog() {
        scripted();
        answer(vec!["a".into(), "b".into()]);
        answer(vec!["dir".into()]);
        answer(Vec::new());
        let d = FileDialog::new;
        assert_eq!(pick_files(d()), Some(vec!["a".into(), "b".into()]));
        assert_eq!(pick_folder(d()), Some("dir".into()));
        assert_eq!(pick_file(d()), None);
        assert!(!unanswered(), "cancelled by the script");
        assert_eq!(save_file(d()), None);
        assert!(unanswered());
        assert!(!unanswered(), "said once");
    }
}
