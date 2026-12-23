//! Putting things into a folder (added from the computer, moved, copied): what goes there under
//! which name, what is in the way, and what the user chose for it. The names are settled here,
//! before anything changes, so the emulator is told exactly what to do ([`Edit`]).

use std::path::PathBuf;

use images::card::{self, Kind, Volume};

use crate::storage::{Edit, Entry};

/// What happens to the things a [`Plan`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Add,
    Move,
    Copy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A file or folder of the computer's.
    Host(PathBuf),
    Card(Entry),
}

/// What to do about a name that is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Put it in the other's place; a folder's files go in among the other folder's.
    Replace,
    /// Put it there under a free name.
    KeepBoth,
    /// Leave it where it is.
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    source: Source,
    name: String,
    folder: bool,
    choice: Option<Choice>,
}

/// Things on their way into the folder `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub verb: Verb,
    pub to: Entry,
    steps: Vec<Step>,
    /// The choices made for every name still to come: the first that can be done counts.
    rest: Vec<Choice>,
}

/// A name that is taken, for the user to choose about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clash {
    step: usize,
    pub name: String,
    /// The one arriving, and the one there, is a folder.
    pub folder: bool,
    pub onto_folder: bool,
    /// How many more are taken after this one (at least).
    pub more: usize,
}

impl Clash {
    /// A file cannot take a folder's place, nor a folder a file's.
    pub fn can_replace(&self) -> bool {
        self.folder == self.onto_folder
    }
}

/// `path` in `dir`.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Whether `path` is `folder` or in it, on volume `v`.
pub fn inside(v: Volume, folder: &str, path: &str) -> bool {
    let mut p = path.split('/').filter(|c| !c.is_empty());
    folder
        .split('/')
        .filter(|c| !c.is_empty())
        .all(|f| p.next().is_some_and(|c| card::same_entry(v, f, c)))
}

impl Plan {
    /// `sources` (each with whether it is a folder) into the folder `to`. What is there
    /// already stays out of a move, and gets a free name in a copy (a duplicate).
    pub fn new(verb: Verb, to: Entry, sources: Vec<(Source, bool)>) -> Result<Plan, String> {
        let mut steps = Vec::new();
        for (source, folder) in sources {
            let mut choice = None;
            let name = match &source {
                Source::Host(p) => {
                    let Some(n) = p.file_name() else {
                        return Err(format!("{} has no name to add it under.", p.display()));
                    };
                    card::fitting_name(to.0, &n.to_string_lossy())
                }
                Source::Card((v, path)) => {
                    let (dir, name) = card::split_path(path);
                    if *v == to.0 && dir == to.1 {
                        match verb {
                            Verb::Move => continue,
                            _ => choice = Some(Choice::KeepBoth),
                        }
                    }
                    if verb == Verb::Move && *v == to.0 && inside(*v, path, &to.1) {
                        return Err(format!(
                            "\u{201c}{name}\u{201d} can't be moved into itself."
                        ));
                    }
                    card::fitting_name(to.0, name)
                }
            };
            steps.push(Step {
                source,
                name,
                folder,
                choice,
            });
        }
        Ok(Plan {
            verb,
            to,
            steps,
            rest: Vec::new(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Answers `clash`, and with `all` every later one it can answer.
    pub fn choose(&mut self, clash: &Clash, choice: Choice, all: bool) {
        self.steps[clash.step].choice = Some(choice);
        if all {
            self.rest.push(choice);
        }
    }

    /// The changes to make, given what the folder holds (name and kind); or the first name that
    /// is taken with nothing chosen for it.
    pub fn edits(&self, there: &[(String, Kind)]) -> Result<Vec<Edit>, Clash> {
        let v = self.to.0;
        let mut taken: Vec<(String, bool)> = there
            .iter()
            .map(|(n, k)| (n.clone(), *k == Kind::Dir))
            .collect();
        let find = |taken: &[(String, bool)], name: &str| {
            taken
                .iter()
                .find(|(n, _)| card::same_entry(v, n, name))
                .map(|x| x.1)
        };
        let mut out = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            let mut name = s.name.clone();
            let mut over = false;
            if let Some(onto_folder) = find(&taken, &name) {
                let clash = Clash {
                    step: i,
                    name: name.clone(),
                    folder: s.folder,
                    onto_folder,
                    more: self.steps[i + 1..]
                        .iter()
                        .filter(|t| t.choice.is_none() && find(&taken, &t.name).is_some())
                        .count(),
                };
                let choice = s
                    .choice
                    .iter()
                    .chain(&self.rest)
                    .find(|c| **c != Choice::Replace || clash.can_replace());
                match choice {
                    None => return Err(clash),
                    Some(Choice::Skip) => continue,
                    Some(Choice::Replace) => over = true,
                    Some(Choice::KeepBoth) => {
                        name = card::free_name(&name, |n| find(&taken, n).is_some());
                    }
                }
            }
            taken.push((name.clone(), s.folder));
            let to = (v, join(&self.to.1, &name));
            out.push(match (&s.source, self.verb) {
                (Source::Host(p), _) => Edit::Add {
                    source: p.clone(),
                    to,
                    over,
                },
                (Source::Card(from), Verb::Move) => Edit::Move {
                    from: from.clone(),
                    to,
                    over,
                },
                (Source::Card(from), _) => Edit::Copy {
                    from: from.clone(),
                    to,
                    over,
                },
            });
        }
        Ok(out)
    }
}

/// Where an edit puts its thing.
pub fn target(e: &Edit) -> &Entry {
    match e {
        Edit::NewFolder(to) => to,
        Edit::Add { to, .. } | Edit::Move { to, .. } | Edit::Copy { to, .. } => to,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Volume::{Fat, Yaffs};

    fn card(v: Volume, p: &str) -> (Source, bool) {
        (Source::Card((v, p.into())), false)
    }

    fn there(names: &[&str]) -> Vec<(String, Kind)> {
        names
            .iter()
            .map(|n| match n.strip_suffix('/') {
                Some(n) => (n.to_string(), Kind::Dir),
                None => (n.to_string(), Kind::File),
            })
            .collect()
    }

    fn names(e: &[Edit]) -> Vec<(String, bool)> {
        e.iter()
            .map(|e| {
                let over = match e {
                    Edit::Add { over, .. } | Edit::Move { over, .. } | Edit::Copy { over, .. } => {
                        *over
                    }
                    Edit::NewFolder(_) => false,
                };
                (target(e).1.clone(), over)
            })
            .collect()
    }

    #[test]
    fn free_names_go_straight_in() {
        let host = |p: &str| (Source::Host(p.into()), false);
        let p = Plan::new(
            Verb::Add,
            (Fat, "samples".into()),
            vec![host("/x/a.wav"), host("/x/what?.wav")],
        )
        .unwrap();
        let e = p.edits(&there(&["b.wav"])).unwrap();
        assert_eq!(
            e[0],
            Edit::Add {
                source: "/x/a.wav".into(),
                to: (Fat, "samples/a.wav".into()),
                over: false
            }
        );
        assert_eq!(target(&e[1]).1, "samples/what_.wav");
    }

    #[test]
    fn a_taken_name_asks_and_each_choice_does_what_it_says() {
        let sources = || vec![card(Fat, "x/A.wav"), card(Fat, "x/b.wav"), card(Fat, "x/c")];
        let there = there(&["a.wav", "b.wav", "b 2.wav", "c/"]);
        let mut p = Plan::new(Verb::Move, (Fat, "y".into()), sources()).unwrap();
        let q = p.edits(&there).unwrap_err();
        assert_eq!((q.name.as_str(), q.more), ("A.wav", 2), "without case");
        assert!(q.can_replace());
        p.choose(&q, Choice::Replace, false);
        let q = p.edits(&there).unwrap_err();
        assert_eq!((q.name.as_str(), q.more), ("b.wav", 1));
        p.choose(&q, Choice::KeepBoth, false);
        // a file where a folder is: it cannot be replaced
        let q = p.edits(&there).unwrap_err();
        assert!(!q.can_replace() && q.more == 0);
        p.choose(&q, Choice::Skip, false);
        assert_eq!(
            names(&p.edits(&there).unwrap()),
            [("y/A.wav".into(), true), ("y/b 3.wav".into(), false)]
        );
        // for all: replace what can be, and ask again for what cannot
        let mut p = Plan::new(Verb::Move, (Fat, "y".into()), sources()).unwrap();
        let q = p.edits(&there).unwrap_err();
        p.choose(&q, Choice::Replace, true);
        let q = p.edits(&there).unwrap_err();
        assert_eq!(q.name, "c");
        p.choose(&q, Choice::KeepBoth, true);
        let e = names(&p.edits(&there).unwrap());
        assert_eq!(e[2], ("y/c 2".into(), false));
        assert_eq!((e[0].1, e[1].1), (true, true), "the first choice stands");
        // the system files tell A from a
        let p = Plan::new(Verb::Copy, (Yaffs, "y".into()), vec![card(Fat, "x/A.wav")]).unwrap();
        assert!(p.edits(&there).is_ok());
    }

    /// Two of one name from two folders (a search's selection): the second asks about the first.
    #[test]
    fn two_of_one_name_do_not_replace_each_other_unasked() {
        let two = vec![card(Fat, "x/a.wav"), card(Fat, "z/a.wav")];
        let mut p = Plan::new(Verb::Move, (Fat, "".into()), two).unwrap();
        let q = p.edits(&[]).unwrap_err();
        p.choose(&q, Choice::KeepBoth, false);
        assert_eq!(
            names(&p.edits(&[]).unwrap()),
            [("a.wav".into(), false), ("a 2.wav".into(), false)]
        );
    }

    #[test]
    fn staying_put_and_going_into_itself() {
        // a move to where it is does nothing; a copy there is a duplicate, unasked
        let p = Plan::new(Verb::Move, (Fat, "x".into()), vec![card(Fat, "x/a.wav")]).unwrap();
        assert!(p.is_empty());
        let p = Plan::new(Verb::Copy, (Fat, "x".into()), vec![card(Fat, "x/a.wav")]).unwrap();
        let e = p.edits(&there(&["a.wav"])).unwrap();
        assert_eq!(names(&e), [("x/a 2.wav".into(), false)]);
        for to in ["x", "x/deep", "X/deep"] {
            let kit = (Source::Card((Fat, "x".into())), true);
            assert!(Plan::new(Verb::Move, (Fat, to.into()), vec![kit]).is_err());
        }
        let kit = (Source::Card((Fat, "x".into())), true);
        assert!(Plan::new(Verb::Move, (Fat, "xy".into()), vec![kit]).is_ok());
    }
}
