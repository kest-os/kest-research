//! Names of files.
//!
//! There are three directories: the root with the files of the file service,
//! `/bin` with those of the bundle, and `/dev`. None can be created.

/// Longer paths are refused.
pub const LONGEST: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place<'a> {
    Root,
    Programs,
    Devices,
    /// A file of the file service.
    File(&'a [u8]),
    /// A file of the bundle.
    Program(&'a [u8]),
    Device(&'a [u8]),
    /// Inside a directory that does not exist, or below a file.
    Nowhere,
}

/// Follow a path from the root, where every program is.
pub fn resolve(path: &[u8]) -> Place<'_> {
    if path.is_empty() {
        return Place::Nowhere;
    }
    // Two names lead to every place, so more need not be remembered.
    let mut names: [&[u8]; 2] = [&[]; 2];
    let mut depth = 0;
    for name in path.split(|&byte| byte == b'/') {
        match name {
            b"" | b"." => {}
            b".." if depth <= names.len() => depth = depth.saturating_sub(1),
            b".." => return Place::Nowhere,
            _ => {
                if let Some(place) = names.get_mut(depth) {
                    *place = name;
                }
                depth += 1;
            }
        }
    }
    match (depth, names) {
        (0, _) => Place::Root,
        (1, [b"bin", _]) => Place::Programs,
        (1, [b"dev", _]) => Place::Devices,
        (1, [name, _]) => Place::File(name),
        (2, [b"bin", name]) => Place::Program(name),
        (2, [b"dev", name]) => Place::Device(name),
        _ => Place::Nowhere,
    }
}

#[cfg(test)]
#[test]
fn paths_lead_where_linux_would_go() {
    for (path, place) in [
        (&b"/"[..], Place::Root),
        (b"", Place::Nowhere),
        (b".", Place::Root),
        (b"/..", Place::Root),
        (b"notes", Place::File(b"notes")),
        (b"//notes", Place::File(b"notes")),
        (b"./bin/../notes", Place::File(b"notes")),
        (b"/bin/", Place::Programs),
        (b"bin/shell", Place::Program(b"shell")),
        (b"/dev/./null", Place::Device(b"null")),
        (b"/dev", Place::Devices),
        (b"/etc/passwd", Place::Nowhere),
        (b"/bin/a/b", Place::Nowhere),
        (b"/bin/a/..", Place::Programs),
        (b"/a/b/c/..", Place::Nowhere),
        (b"/a/b/c/../../..", Place::Nowhere),
    ] {
        assert_eq!(resolve(path), place, "{}", path.escape_ascii());
    }
}
