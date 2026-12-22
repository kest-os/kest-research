//! What a program is given when it starts.
//!
//! The launcher maps one read-only page and passes its address to the first
//! thread. It names every handle the program holds. Anything not listed
//! there was not granted.

use crate::PAGE;

pub const MAGIC: u64 = u64::from_le_bytes(*b"KESTARGS");
/// Where launchers map the page.
pub const ADDRESS: u64 = 0x20_0000;
pub const MAX_GRANTS: usize = 32;
const GRANTS: usize = 32;
const ARGUMENTS: usize = GRANTS + MAX_GRANTS * 16;
pub const MAX_ARGUMENTS: usize = PAGE as usize - ARGUMENTS;

/// The names of handles every launcher uses the same way.
pub mod names {
    pub const SPACE: &str = "space";
    pub const BUDGET: &str = "budget";
}

fn word(page: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(page[at..][..8].try_into().expect("eight bytes"))
}

fn pack(name: &str) -> Option<[u8; 8]> {
    let mut packed = [0; 8];
    packed
        .get_mut(..name.len())?
        .copy_from_slice(name.as_bytes());
    (!name.is_empty() && !name.contains('\0')).then_some(packed)
}

/// Fill in a startup page. Names hold at most eight bytes.
pub fn write(
    page: &mut [u8; PAGE as usize],
    grants: &[(&str, u64)],
    arguments: &[u8],
) -> Option<()> {
    if grants.len() > MAX_GRANTS || arguments.len() > MAX_ARGUMENTS {
        return None;
    }
    page.fill(0);
    let counts = [MAGIC, grants.len() as u64, arguments.len() as u64];
    for (index, value) in counts.into_iter().enumerate() {
        page[index * 8..][..8].copy_from_slice(&value.to_le_bytes());
    }
    for (index, (name, handle)) in grants.iter().enumerate() {
        let entry = &mut page[GRANTS + index * 16..][..16];
        entry[..8].copy_from_slice(&pack(name)?);
        entry[8..].copy_from_slice(&handle.to_le_bytes());
    }
    page[ARGUMENTS..][..arguments.len()].copy_from_slice(arguments);
    Some(())
}

/// The handle granted under `name`.
pub fn grant(page: &[u8; PAGE as usize], name: &str) -> Option<u64> {
    let count = usize::try_from(word(page, 8)).ok()?.min(MAX_GRANTS);
    let name = pack(name)?;
    (word(page, 0) == MAGIC).then_some(())?;
    (0..count)
        .map(|index| &page[GRANTS + index * 16..][..16])
        .find(|entry| entry[..8] == name)
        .map(|entry| word(entry, 8))
}

pub fn arguments(page: &[u8; PAGE as usize]) -> &[u8] {
    let length = word(page, 16).min(MAX_ARGUMENTS as u64) as usize;
    &page[ARGUMENTS..][..length]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_are_found_by_their_whole_name() {
        let mut page = [0xff; 4096];
        write(&mut page, &[("space", 7), ("consoles", 9)], b"a b").unwrap();
        assert_eq!(grant(&page, "space"), Some(7));
        assert_eq!(grant(&page, "consoles"), Some(9));
        for absent in ["console", "spac", "spaces", "", "a name too long"] {
            assert_eq!(grant(&page, absent), None, "{absent}");
        }
        assert_eq!(arguments(&page), b"a b");
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let mut page = [0; 4096];
        assert!(write(&mut page, &[("ninebytes", 1)], b"").is_none());
        assert!(write(&mut page, &[("a", 1); MAX_GRANTS + 1], b"").is_none());
        assert!(write(&mut page, &[], &[0; MAX_ARGUMENTS + 1]).is_none());
        assert!(write(&mut page, &[("a", 1); MAX_GRANTS], &[1; MAX_ARGUMENTS]).is_some());
        page[0] = 0;
        assert_eq!(grant(&page, "a"), None);
    }
}
