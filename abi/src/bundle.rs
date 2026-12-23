//! The bundle contains the first program and the files available at boot.
//!
//! The first page holds the header and directory. Files start on page
//! boundaries so the kernel can map the bundle read-only. The first program
//! needs a fixed layout because it starts before any user-space loader.

use crate::PAGE;

pub const MAGIC: [u8; 8] = *b"KESTBND1";
pub const MAX_FILES: usize = 48;
pub const NAME_BYTES: usize = 24;
const HEADER_WORDS: usize = 8;
const ENTRY_BYTES: usize = NAME_BYTES + 16;

/// Where the first program's code and constants are mapped.
pub const INIT_CODE: u64 = 0x40_0000;
/// Where its zeroed and initialised data is mapped.
pub const INIT_DATA: u64 = 0x80_0000;
/// One past the top of its stack.
pub const INIT_STACK_TOP: u64 = 0xc0_0000;
pub const INIT_STACK_PAGES: u64 = 16;
/// Where the bundle itself is mapped, read-only.
pub const INIT_BUNDLE: u64 = 0x1000_0000;

/// The first program. Offsets and lengths count pages of the bundle.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Init {
    pub code: u64,
    pub code_pages: u64,
    pub data: u64,
    /// Pages of initialised data stored in the bundle.
    pub data_pages: u64,
    /// Pages mapped at [`INIT_DATA`], at least `data_pages`. The rest is zero.
    pub total_data_pages: u64,
    pub files: usize,
}

fn word(page: &[u8], index: usize) -> u64 {
    let bytes = page[index * 8..][..8].try_into();
    u64::from_le_bytes(bytes.expect("eight bytes"))
}

/// Check the first page of a bundle of `pages` pages.
pub fn init(page: &[u8; PAGE as usize], pages: u64) -> Option<Init> {
    if page[..8] != MAGIC {
        return None;
    }
    let init = Init {
        code: word(page, 1),
        code_pages: word(page, 2),
        data: word(page, 3),
        data_pages: word(page, 4),
        total_data_pages: word(page, 5),
        files: usize::try_from(word(page, 6)).ok()?,
    };
    let inside =
        |start: u64, count: u64| start >= 1 && start.checked_add(count).is_some_and(|e| e <= pages);
    let room = (INIT_DATA - INIT_CODE) / PAGE;
    let stack = (INIT_STACK_TOP - INIT_DATA) / PAGE - INIT_STACK_PAGES;
    (inside(init.code, init.code_pages)
        && inside(init.data, init.data_pages)
        && (1..=room).contains(&init.code_pages)
        && init.data_pages <= init.total_data_pages
        // Leave at least one unmapped page below the stack.
        && init.total_data_pages < stack
        && init.files <= MAX_FILES)
        .then_some(init)
}

/// One named file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct File<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// The files of a bundle, skipping any entry that is not well formed.
pub fn files(bundle: &[u8]) -> impl Iterator<Item = File<'_>> {
    let count = bundle
        .first_chunk::<{ PAGE as usize }>()
        .and_then(|page| init(page, bundle.len() as u64 / PAGE))
        .map_or(0, |init| init.files);
    (0..count).filter_map(move |index| {
        let entry = &bundle[HEADER_WORDS * 8 + index * ENTRY_BYTES..][..ENTRY_BYTES];
        let (name, span) = entry.split_at(NAME_BYTES);
        let end = name.iter().position(|&b| b == 0).unwrap_or(NAME_BYTES);
        let start = usize::try_from(word(span, 0)).ok()?;
        let length = usize::try_from(word(span, 1)).ok()?;
        Some(File {
            name: core::str::from_utf8(&name[..end]).ok()?,
            bytes: bundle.get(start..start.checked_add(length)?)?,
        })
    })
}

/// Fill in the first page. `files` gives each name, byte offset and length.
/// Returns `None` if something does not fit.
pub fn write_header(
    page: &mut [u8; PAGE as usize],
    init: Init,
    files: &[(&str, u64, u64)],
) -> Option<()> {
    if files.len() > MAX_FILES || init.files != files.len() {
        return None;
    }
    page.fill(0);
    page[..8].copy_from_slice(&MAGIC);
    let words = [
        init.code,
        init.code_pages,
        init.data,
        init.data_pages,
        init.total_data_pages,
        init.files as u64,
    ];
    for (index, value) in words.into_iter().enumerate() {
        page[8 + index * 8..][..8].copy_from_slice(&value.to_le_bytes());
    }
    for (index, (name, start, length)) in files.iter().enumerate() {
        let entry = &mut page[HEADER_WORDS * 8 + index * ENTRY_BYTES..][..ENTRY_BYTES];
        if name.is_empty() || name.len() > NAME_BYTES || name.contains('\0') {
            return None;
        }
        entry[..name.len()].copy_from_slice(name.as_bytes());
        entry[NAME_BYTES..][..8].copy_from_slice(&start.to_le_bytes());
        entry[NAME_BYTES + 8..].copy_from_slice(&length.to_le_bytes());
    }
    Some(())
}

const _: () = assert!(HEADER_WORDS * 8 + MAX_FILES * ENTRY_BYTES <= PAGE as usize);

#[cfg(test)]
mod tests {
    use super::*;

    const INIT: Init = Init {
        code: 1,
        code_pages: 2,
        data: 3,
        data_pages: 1,
        total_data_pages: 4,
        files: 2,
    };

    fn page(init: Init) -> [u8; 4096] {
        let mut page = [0; 4096];
        let all = [("hello", 16384, 5), ("exactly-twenty-four-char", 16390, 3)];
        write_header(&mut page, init, &all[..init.files]).unwrap();
        page
    }

    #[test]
    fn a_written_header_reads_back() {
        assert_eq!(init(&page(INIT), 5), Some(INIT));
        let mut bundle = [0; 5 * 4096];
        bundle[..4096].copy_from_slice(&page(INIT));
        bundle[16384..16393].copy_from_slice(b"abcde\0xyz");
        let mut found = files(&bundle);
        let expected = |name, bytes| Some(File { name, bytes });
        assert_eq!(found.next(), expected("hello", b"abcde"));
        assert_eq!(found.next(), expected("exactly-twenty-four-char", b"xyz"));
        assert_eq!(found.next(), None);
    }

    #[test]
    fn a_layout_outside_the_bundle_or_its_region_is_refused() {
        for bad in [
            Init { code: 0, ..INIT },
            Init { code: 4, ..INIT },
            Init {
                code: u64::MAX,
                ..INIT
            },
            Init {
                code_pages: 0,
                ..INIT
            },
            Init { data: 5, ..INIT },
            Init {
                data_pages: 5,
                ..INIT
            },
            Init {
                total_data_pages: 0,
                ..INIT
            },
            Init {
                total_data_pages: 1008,
                ..INIT
            },
        ] {
            assert_eq!(init(&page(bad), 5), None, "{bad:?}");
        }
        let mut other = page(INIT);
        other[7] ^= 1;
        assert_eq!(init(&other, 5), None);
    }

    #[test]
    fn a_file_outside_the_bundle_is_skipped() {
        let mut bundle = [0; 5 * 4096];
        let mut header = [0; 4096];
        for (start, length) in [(20480, 1), (0, 20481), (u64::MAX, 2), (1, u64::MAX)] {
            write_header(&mut header, INIT, &[("bad", start, length), ("ok", 0, 1)]).unwrap();
            bundle[..4096].copy_from_slice(&header);
            assert!(files(&bundle).map(|file| file.name).eq(["ok"]));
        }
        assert_eq!(files(&bundle[..4096]).count(), 0);
        assert_eq!(files(&[]).count(), 0);
    }
}
