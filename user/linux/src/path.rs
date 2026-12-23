//! Names of files.
//!
//! The root and what is below it are the directories of the file service. The
//! root also shows two that nobody can change: `/bin` with the files of the
//! bundle, and `/dev`. They hide what has the same name there.

use crate::{Errno, Result};
use kest::files::File;

/// Longer paths are refused.
pub const LONGEST: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Directory {
    /// One of the file service.
    Stored(File),
    /// Holds the files of the bundle.
    Programs,
    Devices,
}

impl Directory {
    pub const ROOT: Self = Self::Stored(File::ROOT);

    /// The directories that the root shows besides its own.
    pub const SHOWN: [(&'static [u8], Self); 2] =
        [(b"bin", Self::Programs), (b"dev", Self::Devices)];

    fn shown(self, name: &[u8]) -> Option<Self> {
        let mut shown = Self::SHOWN.iter().filter(|_| self == Self::ROOT);
        shown.find(|(known, _)| *known == name).map(|shown| shown.1)
    }
}

/// Where a path leads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place<'a> {
    Directory(Directory),
    /// Something with this name in a directory, if it exists. If a slash
    /// follows, it can only be a directory.
    Entry {
        directory: Directory,
        name: &'a [u8],
        slash: bool,
    },
}

/// The directories that paths lead through.
pub trait Tree {
    /// The directory with this name in another one.
    fn enter(&mut self, directory: Directory, name: &[u8]) -> Result<Directory>;
    /// The one that a directory is in. The root is in itself.
    fn above(&mut self, directory: Directory) -> Result<Directory>;
}

/// Follow a path from a directory, or from the root if it starts with a slash.
pub fn follow<'a>(start: Directory, path: &'a [u8], tree: &mut impl Tree) -> Result<Place<'a>> {
    let mut directory = match path.first() {
        None => return Err(Errno::NOENT),
        Some(b'/') => Directory::ROOT,
        Some(_) => start,
    };
    let mut last = None;
    let mut slash = false;
    for name in path.split(|&byte| byte == b'/') {
        slash = name.is_empty();
        if slash {
            continue;
        }
        // Something follows, so what came before must be a directory.
        if let Some(name) = last.take() {
            directory = tree.enter(directory, name)?;
        }
        match name {
            b"." => {}
            b".." => directory = tree.above(directory)?,
            _ => match directory.shown(name) {
                Some(shown) => directory = shown,
                None => last = Some(name),
            },
        }
    }
    Ok(
        last.map_or(Place::Directory(directory), |name| Place::Entry {
            directory,
            name,
            slash,
        }),
    )
}

#[cfg(test)]
const ROOT: Directory = Directory::ROOT;
#[cfg(test)]
const A: Directory = Directory::Stored(File(1));
#[cfg(test)]
const B: Directory = Directory::Stored(File(2));

/// Follow a path where `/a` is a directory with another one, `b`, in it.
/// There is also a file `/notes`.
#[cfg(test)]
fn follow_in_small(start: Directory, path: &[u8]) -> Result<Place<'_>> {
    struct Small;

    impl Tree for Small {
        fn enter(&mut self, directory: Directory, name: &[u8]) -> Result<Directory> {
            match (directory, name) {
                (ROOT, b"a") => Ok(A),
                (A, b"b") => Ok(B),
                (ROOT, b"notes") | (Directory::Programs, b"shell") => Err(Errno::NOTDIR),
                _ => Err(Errno::NOENT),
            }
        }

        fn above(&mut self, directory: Directory) -> Result<Directory> {
            Ok(if directory == B { A } else { ROOT })
        }
    }

    follow(start, path, &mut Small)
}

#[cfg(test)]
fn entry(directory: Directory, name: &[u8], slash: bool) -> Result<Place<'_>> {
    Ok(Place::Entry {
        directory,
        name,
        slash,
    })
}

#[test]
fn paths_lead_where_linux_would_go() {
    use Directory::{Devices, Programs};
    for (path, place) in [
        (&b"/"[..], Ok(Place::Directory(ROOT))),
        (b"", Err(Errno::NOENT)),
        (b".", Ok(Place::Directory(ROOT))),
        (b"/..", Ok(Place::Directory(ROOT))),
        (b"notes", entry(ROOT, b"notes", false)),
        (b"//notes", entry(ROOT, b"notes", false)),
        (b"./bin/../notes", entry(ROOT, b"notes", false)),
        (b"/bin/", Ok(Place::Directory(Programs))),
        (b"bin/shell", entry(Programs, b"shell", false)),
        (b"/bin/bin", entry(Programs, b"bin", false)),
        (b"/dev/./null", entry(Devices, b"null", false)),
        (b"/dev", Ok(Place::Directory(Devices))),
        (b"notes/", entry(ROOT, b"notes", true)),
        (b"notes//", entry(ROOT, b"notes", true)),
        (b"notes/.", Err(Errno::NOTDIR)),
        (b"notes/../other", Err(Errno::NOTDIR)),
        (b"/etc/passwd", Err(Errno::NOENT)),
        (b"/bin/shell/", entry(Programs, b"shell", true)),
        (b"/bin/shell/../b", Err(Errno::NOTDIR)),
        (b"a", entry(ROOT, b"a", false)),
        (b"a/.", Ok(Place::Directory(A))),
        (b"a/b/", entry(A, b"b", true)),
        (b"/a//b/c", entry(B, b"c", false)),
        (b"a/b/..", Ok(Place::Directory(A))),
        (b"a/b/../../notes", entry(ROOT, b"notes", false)),
        // Only the root shows them.
        (b"a/bin", entry(A, b"bin", false)),
    ] {
        let found = follow_in_small(ROOT, path);
        assert_eq!(found, place, "{}", path.escape_ascii());
    }
}

#[test]
fn paths_start_where_the_program_is() {
    use Directory::{Devices, Programs};
    use follow_in_small as from;
    assert_eq!(from(A, b"b"), entry(A, b"b", false));
    assert_eq!(from(B, b"."), Ok(Place::Directory(B)));
    assert_eq!(from(B, b".."), Ok(Place::Directory(A)));
    assert_eq!(from(B, b"../../dev/tty"), entry(Devices, b"tty", false));
    assert_eq!(from(Programs, b"shell"), entry(Programs, b"shell", false));
    assert_eq!(from(Programs, b".."), Ok(Place::Directory(ROOT)));
    assert_eq!(from(B, b"/a"), entry(ROOT, b"a", false));
}
