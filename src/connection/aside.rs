//! Moving what the tool did not write out of a directory that is the tool's,
//! into the sidecar's `.state/`, where nothing publishes it. Nothing is ever
//! overwritten or copied: a copy removed afterwards would lose what was
//! written to the original meanwhile.

use std::io;

use super::standing::{Standing, standing};
use crate::base::digest::sha256;
use crate::base::posix_path::{basename, join, realpath};
use crate::fsx::{Component, Dir, Mode};
use crate::git::Git;

/// The sidecar's directory for what stays on this machine, as Git is asked
/// about it.
const STATE: &str = ".state/";

const PRIVATE: Mode = Mode::from_raw_mode(0o700);

/// The place in the sidecar for what is moved out of one worktree.
#[derive(Debug)]
pub struct Aside {
    dir: Dir,
    path: String,
}

impl Aside {
    /// The place in the sidecar at `store` for the worktree with the Git
    /// directory `git_dir`, of the clone with `common_dir`. The sidecar has
    /// to ignore it, and no symlink in it is followed.
    pub fn open(git: &Git, store: &str, common_dir: &str, git_dir: &str) -> io::Result<Aside> {
        let why = match standing(git, store, &[STATE]).map_err(io::Error::other)? {
            Standing::Ignored => None,
            Standing::Shown => Some("does not ignore /.state/; add that to its .gitignore"),
            Standing::Tracked => Some("tracks files in .state/"),
            Standing::Blocked => Some("has something else at .state than a directory"),
        };
        if let Some(why) = why {
            return Err(io::Error::other(format!("the sidecar {store} {why}")));
        }
        let clone = &sha256(realpath(common_dir)?.as_bytes())[..16];
        let worktree = if git_dir == common_dir {
            "main"
        } else {
            basename(git_dir)
        };
        Aside::under(store, &[clone, worktree])
    }

    /// The place `.state/moved/<parts>/` in the sidecar at `store`, whose
    /// caller made sure that the sidecar ignores `.state/`. No symlink in it
    /// is followed.
    pub fn under(store: &str, parts: &[&str]) -> io::Result<Aside> {
        let mut dir = Dir::open(store)?;
        let mut path = store.to_owned();
        for part in [".state", "moved"].iter().chain(parts) {
            path = join(&path, part);
            let part = Component::new(part).ok_or(io::ErrorKind::InvalidFilename)?;
            dir = dir
                .child(part, Some(PRIVATE))
                .map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))?;
        }
        Ok(Aside { dir, path })
    }

    /// Moves `name` out of `from`, into a new directory of its own, and
    /// returns its new path. When it cannot be moved, it stays.
    pub fn take(&self, from: &Dir, name: Component) -> io::Result<String> {
        self.hold(from, name).map(|held| held.path)
    }

    /// [`Aside::take`], returning what was moved with its directory open.
    pub fn hold(&self, from: &Dir, name: Component) -> io::Result<Held> {
        let mut n = 1;
        let (number, place) = loop {
            let number = n.to_string();
            match self.dir.make(Component::of(&number), PRIVATE) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                made => break (number, made?),
            }
        };
        if let Err(e) = from.rename_into(name, &place) {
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
        Ok(Held {
            path: join(&join(&self.path, &number), name.as_str()),
            dir: place,
            number,
            name: name.as_str().to_owned(),
        })
    }

    /// Removes the directory of what was held, once nothing is in it.
    pub fn clear(&self, held: Held) -> io::Result<()> {
        self.dir.remove_dir(Component::of(&held.number))
    }
}

/// What [`Aside::hold`] moved: the directory of its own, open, and its
/// path there.
#[derive(Debug)]
pub struct Held {
    pub dir: Dir,
    pub path: String,
    number: String,
    name: String,
}

impl Held {
    /// Its name, in its directory as where it was.
    pub fn name(&self) -> Component<'_> {
        Component::of(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::base::testdir::names;
    use crate::git::fixture::Fixture;

    /// A sidecar that ignores `.state/`, beside the directory `from`.
    fn sidecar() -> Fixture {
        let fx = Fixture::repo();
        fs::write(fx.dir.at(".gitignore"), "/.state/\n").unwrap();
        fs::create_dir(fx.dir.at("from")).unwrap();
        fx
    }

    fn open(fx: &Fixture, git_dir: &str) -> io::Result<Aside> {
        Aside::open(&fx.git(), fx.path(), "/c/.git", git_dir)
    }

    #[test]
    fn nothing_moved_takes_the_place_of_another() {
        let fx = sidecar();
        let from = Dir::open(&fx.dir.at("from")).unwrap();
        let moved = ["one", "two"].map(|content| {
            fs::write(fx.dir.at("from/a"), content).unwrap();
            let aside = open(&fx, "/c/.git").unwrap();
            aside.take(&from, Component::of("a")).unwrap()
        });
        let place = sha256(b"/c/.git")[..16].to_owned();
        let place = fx.dir.at(&format!(".state/moved/{place}/main"));
        assert_eq!(moved, [format!("{place}/1/a"), format!("{place}/2/a")]);
        assert_eq!(fs::read(&moved[0]).unwrap(), b"one");
        assert_eq!(fs::read(&moved[1]).unwrap(), b"two");
        // A directory goes with what it holds.
        fs::create_dir(fx.dir.at("from/rules")).unwrap();
        fs::write(fx.dir.at("from/rules/x"), "").unwrap();
        let aside = open(&fx, "/c/.git/worktrees/wt").unwrap();
        let rules = aside.take(&from, Component::of("rules")).unwrap();
        assert!(rules.ends_with("/wt/1/rules"), "{rules}");
        assert_eq!(names(&rules), ["x"]);
        assert!(names(&fx.dir.at("from")).is_empty());
    }

    #[test]
    fn what_cannot_be_moved_stays_and_leaves_no_trace() {
        let fx = sidecar();
        let from = Dir::open(&fx.dir.at("from")).unwrap();
        let aside = open(&fx, "/c/.git").unwrap();
        let gone = aside.take(&from, Component::of("gone")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        assert!(names(&aside.path).is_empty());
    }

    #[test]
    fn only_a_directory_the_sidecar_ignores_takes_anything() {
        let refused = |fx: &Fixture| open(fx, "/c/.git").unwrap_err().to_string();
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
