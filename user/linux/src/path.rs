//! Names of files.
//!
//! There are three directories: the root with the files of the file service,
//! `/bin` with those of the bundle, and `/dev`. None can be created.

/// Longer paths are refused.
pub const LONGEST: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Directory {
    /// Holds the files of the file service, and the other two.
    Root,
    /// Holds the files of the bundle.
    Programs,
    Devices,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place<'a> {
    Directory(Directory),
    /// Something with this name in a directory, if it exists.
    Entry(Directory, &'a [u8]),
    /// The path goes on after such an entry, as if it were a directory.
    Below(Directory, &'a [u8]),
    /// An empty path leads nowhere.
    Nowhere,
}

/// Follow a path from the root, where every program is.
pub fn resolve(path: &[u8]) -> Place<'_> {
    if path.is_empty() {
        return Place::Nowhere;
    }
    let mut directory = Directory::Root;
    let mut entry = None;
    for name in path.split(|&byte| byte == b'/') {
        if let Some(entry) = entry {
            return Place::Below(directory, entry);
        }
        match (directory, name) {
            (_, b"" | b".") => {}
            (_, b"..") => directory = Directory::Root,
            (Directory::Root, b"bin") => directory = Directory::Programs,
            (Directory::Root, b"dev") => directory = Directory::Devices,
            _ => entry = Some(name),
        }
    }
    entry.map_or(Place::Directory(directory), |name| {
        Place::Entry(directory, name)
    })
}

#[cfg(test)]
#[test]
fn paths_lead_where_linux_would_go() {
    use Directory::{Devices, Programs, Root};
    for (path, place) in [
        (&b"/"[..], Place::Directory(Root)),
        (b"", Place::Nowhere),
        (b".", Place::Directory(Root)),
        (b"/..", Place::Directory(Root)),
        (b"notes", Place::Entry(Root, b"notes")),
        (b"//notes", Place::Entry(Root, b"notes")),
        (b"./bin/../notes", Place::Entry(Root, b"notes")),
        (b"/bin/", Place::Directory(Programs)),
        (b"bin/shell", Place::Entry(Programs, b"shell")),
        (b"/bin/bin", Place::Entry(Programs, b"bin")),
        (b"/dev/./null", Place::Entry(Devices, b"null")),
        (b"/dev", Place::Directory(Devices)),
        (b"notes/", Place::Below(Root, b"notes")),
        (b"notes/.", Place::Below(Root, b"notes")),
        (b"notes/../other", Place::Below(Root, b"notes")),
        (b"/etc/passwd", Place::Below(Root, b"etc")),
        (b"/bin/shell/", Place::Below(Programs, b"shell")),
        (b"/bin/a/../b", Place::Below(Programs, b"a")),
    ] {
        assert_eq!(resolve(path), place, "{}", path.escape_ascii());
    }
}
