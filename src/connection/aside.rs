//! Moving what the tool did not write out of a directory that is the tool's,
//! into the sidecar's `.state/`, where nothing publishes it. Nothing is ever
//! overwritten or copied: a copy removed afterwards would lose what was
//! written to the original meanwhile.

use std::fs;
use std::io::{
    self,
    ErrorKind::{NotADirectory, NotFound},
};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::standing::{STATE, Standing, standing};
use crate::base::posix_path::join;
use crate::fsx::{Component, Dir, Mode};
use crate::git::Git;

const PRIVATE: Mode = Mode::from_raw_mode(0o700);
/// Where the place is in the sidecar.
pub const MOVED: &str = ".state/moved";

/// The place in the sidecar for what is moved out of a worktree.
#[derive(Debug)]
pub struct Aside {
    dir: Dir,
    path: String,
}

impl Aside {
    /// The place in the sidecar at `store`, which has to ignore it. No
    /// symlink in it is followed.
    pub fn open(git: &Git, store: &str) -> io::Result<Aside> {
        let why = match standing(git, store, STATE).map_err(io::Error::other)? {
            Standing::Ignored => None,
            Standing::Shown => Some("does not ignore /.state/; add that to its .gitignore"),
            Standing::Tracked => Some("tracks files in .state/"),
            Standing::Blocked | Standing::Apart => {
                Some("has something else at .state than a directory")
            }
        };
        if let Some(why) = why {
            return Err(io::Error::other(format!("the sidecar {store} {why}")));
        }
        let mut dir = Dir::open(store)?;
        let mut path = store.to_owned();
        for part in MOVED.split('/') {
            path = join(&path, part);
            dir = dir
                .child(Component::of(part), Some(PRIVATE))
                .map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))?;
        }
        Ok(Aside { dir, path })
    }

    /// Moves `name` out of `from`, into a new directory of its own, and
    /// returns its new path. When it cannot be moved, it stays.
    ///
    /// The directory's number starts from the time, so that a path that the
    /// user was told of is not used again once it was deleted.
    pub fn take(&self, from: &Dir, name: Component) -> io::Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let mut n = now.map_or(1, |now| now.as_secs());
        let (number, place) = loop {
            let number = n.to_string();
            match self.dir.make(Component::of(&number), PRIVATE) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                made => break (number, made?),
            }
        };
        if let Err(e) = from.rename_into(name, &place, name) {
            let _ = self.dir.remove_dir(Component::of(&number));
            return Err(match e.kind() {
                io::ErrorKind::CrossesDevices => io::Error::new(
                    e.kind(),
                    format!(
                        "{} is on another file system; move {} away by hand and try again",
                        self.path,
                        name.as_str()
                    ),
                ),
                _ => e,
            });
        }
        Ok(join(&join(&self.path, &number), name.as_str()))
    }
}

/// What was moved into the sidecar at `store` and is still there, whichever
/// clone it is from.
pub fn moved(store: &str) -> io::Result<Vec<String>> {
    let below = |path: &str| match Dir::open(path).and_then(|dir| dir.names()) {
        Ok(names) => Ok(names.iter().map(|name| join(path, name)).collect()),
        // Nothing was moved yet, or this is not the tool's, such as a .DS_Store.
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(Vec::new()),
        Err(e) => Err(io::Error::new(e.kind(), format!("{path}: {e}"))),
    };
    let mut found = Vec::new();
    for number in below(&join(store, MOVED))? {
        found.extend(below(&number)?);
    }
    Ok(found)
}

/// Removes the sidecar at `store`, which was never finished, unless something
/// was moved into it, which is returned. What is moved there meanwhile, by a link
/// of whichever clone, stays too: only directories that are empty by then go
/// from there.
pub fn remove_unless_moved(store: &str) -> io::Result<Vec<String>> {
    let found = moved(store)?;
    if !found.is_empty() {
        return Ok(found);
    }
    let way: Vec<&str> = MOVED.split('/').collect();
    match remove_but(store.as_ref(), &way) {
        Ok(()) => Ok(Vec::new()),
        Err(e) => match moved(store)? {
            found if found.is_empty() => Err(e),
            found => Ok(found),
        },
    }
}

/// Removes the directory at `path`, but nothing that is in a directory of the
/// one that the names `way` lead to from there.
fn remove_but(path: &Path, way: &[&str]) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let (at, directory) = (entry.path(), entry.file_type()?.is_dir());
        match way {
            [] => fs::remove_dir(at)?,
            [next, rest @ ..] if directory && entry.file_name() == *next => remove_but(&at, rest)?,
            _ if directory => fs::remove_dir_all(at)?,
            _ => fs::remove_file(at)?,
        }
    }
    fs::remove_dir(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::{TestDir, names};
    use crate::git::fixture::Fixture;

    /// A sidecar that ignores `.state/`, beside the directory `from`.
    fn sidecar() -> Fixture {
        let fx = Fixture::repo();
        fs::write(fx.dir.at(".gitignore"), "/.state/\n").unwrap();
        fs::create_dir(fx.dir.at("from")).unwrap();
        fx
    }

    fn open(fx: &Fixture) -> io::Result<Aside> {
        Aside::open(&fx.git(), fx.path())
    }

    #[test]
    fn what_is_moved_into_it_outlives_a_sidecar_that_was_not_finished() {
        let make = |moved: bool| {
            let dir = TestDir::new();
            fs::create_dir_all(dir.at("s/.state/moved/1")).unwrap();
            for path in ["s/.git/objects", "s/.state/sessions"] {
                fs::create_dir_all(dir.at(path)).unwrap();
            }
            for path in ["s/config.md", "s/.git/HEAD", "s/.state/log"] {
                fs::write(dir.at(path), "").unwrap();
            }
            if moved {
                fs::write(dir.at("s/.state/moved/1/mine"), "mine").unwrap();
            }
            dir
        };
        let dir = make(false);
        assert!(remove_unless_moved(&dir.at("s")).unwrap().is_empty());
        assert!(names(dir.path()).is_empty());
        let (dir, mine) = (make(true), "s/.state/moved/1/mine");
        assert_eq!(remove_unless_moved(&dir.at("s")).unwrap(), [dir.at(mine)]);
        assert!(fs::exists(dir.at("s/.git/HEAD")).unwrap());
        // As where it came after that was looked for.
        let way: Vec<&str> = MOVED.split('/').collect();
        remove_but(dir.at("s").as_ref(), &way).unwrap_err();
        assert_eq!(fs::read(dir.at(mine)).unwrap(), b"mine");
    }

    #[test]
    fn nothing_moved_takes_the_place_of_another() {
        let fx = sidecar();
        let from = Dir::open(&fx.dir.at("from")).unwrap();
        let moved = ["one", "two"].map(|content| {
            fs::write(fx.dir.at("from/a"), content).unwrap();
            let aside = open(&fx).unwrap();
            aside.take(&from, Component::of("a")).unwrap()
        });
        assert_ne!(moved[0], moved[1]);
        assert!(moved[0].starts_with(&fx.dir.at(".state/moved/")));
        // Nor of one that was deleted since, whose path the user was told.
        assert!(!fs::exists(fx.dir.at(".state/moved/1")).unwrap());
        assert_eq!(fs::read(&moved[0]).unwrap(), b"one");
        assert_eq!(fs::read(&moved[1]).unwrap(), b"two");
        // A directory goes with what it holds.
        fs::create_dir(fx.dir.at("from/rules")).unwrap();
        fs::write(fx.dir.at("from/rules/x"), "").unwrap();
        let aside = open(&fx).unwrap();
        let rules = aside.take(&from, Component::of("rules")).unwrap();
        assert_eq!(names(&rules), ["x"]);
        assert!(names(&fx.dir.at("from")).is_empty());

        fs::write(fx.dir.at(".state/moved/.DS_Store"), "").unwrap();
        let mut held = super::moved(fx.path()).unwrap();
        held.sort();
        let mut want = [&moved[..], &[rules]].concat();
        want.sort();
        assert_eq!(held, want);
        assert!(super::moved(&fx.dir.at("gone")).unwrap().is_empty());
    }

    #[test]
    fn what_cannot_be_moved_stays_and_leaves_no_trace() {
        let fx = sidecar();
        let from = Dir::open(&fx.dir.at("from")).unwrap();
        let aside = open(&fx).unwrap();
        let gone = aside.take(&from, Component::of("gone")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        assert!(names(&aside.path).is_empty());
    }

    #[test]
    fn only_a_directory_the_sidecar_ignores_takes_anything() {
        let refused = |fx: &Fixture| open(fx).unwrap_err().to_string();
        let fx = sidecar();
        fs::write(fx.dir.at(".gitignore"), "").unwrap();
        assert!(refused(&fx).contains("does not ignore /.state/"));

        let fx = sidecar();
        symlink("from", fx.dir.at(".state")).unwrap();
        assert!(refused(&fx).contains("something else at .state"));
        fs::remove_file(fx.dir.at(".state")).unwrap();
        fs::create_dir(fx.dir.at(".state")).unwrap();
        symlink("../from", fx.dir.at(".state/moved")).unwrap();
        assert!(refused(&fx).contains(".state/moved: "));
        assert!(names(&fx.dir.at("from")).is_empty());

        let fx = sidecar();
        fs::create_dir(fx.dir.at(".state")).unwrap();
        fs::write(fx.dir.at(".state/x"), "").unwrap();
        fx.setup(&["add", "-f", ".state/x"]);
        assert!(refused(&fx).contains("tracks files in .state/"));
    }
}
