//! Linux executables.

use kest::PAGE;

const HEADER: usize = 64;
/// Size of one entry of the segment table.
pub const ENTRY: usize = 56;
const LOAD: u32 = 1;
const INTERPRETER: u32 = 3;
const FIXED: u16 = 2;
const MOVABLE: u16 = 3;
const X86_64: u16 = 62;

/// A part of the file that belongs into memory. It need not start or end
/// at a page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Segment<'a> {
    pub address: u64,
    pub bytes: &'a [u8],
    /// In memory. What the file does not hold is zero.
    pub size: u64,
    /// Permissions as [`crate::regions`] numbers them.
    pub access: u8,
}

pub struct Image<'a> {
    file: &'a [u8],
    /// Added to every address in the file.
    base: u64,
    table: usize,
    pub count: usize,
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

impl<'a> Image<'a> {
    /// Reject executables that need an interpreter. Load position-independent
    /// executables at `base`.
    pub fn parse(file: &'a [u8], base: u64) -> Option<Self> {
        let half = |at| number(file, at).map(u16::from_le_bytes);
        let kind = half(16)?;
        let known = file[..7] == *b"\x7fELF\x02\x01\x01"
            && matches!(kind, FIXED | MOVABLE)
            && half(18)? == X86_64
            && usize::from(half(54)?) == ENTRY;
        let table = u64::from_le_bytes(number(file, 32)?);
        let image = Self {
            file,
            base: if kind == MOVABLE { base } else { 0 },
            table: usize::try_from(table).ok()?,
            count: half(56)?.into(),
        };
        let bytes = image.count.checked_mul(ENTRY)?;
        let inside = file.len() >= HEADER && file.len().checked_sub(bytes)? >= image.table;
        let alone = (0..image.count).all(|index| image.kind(index) != Some(INTERPRETER));
        (known && inside && alone).then_some(image)
    }

    fn word(&self, index: usize, at: usize) -> Option<u64> {
        number(self.file, self.table + index * ENTRY + at).map(u64::from_le_bytes)
    }

    fn kind(&self, index: usize) -> Option<u32> {
        number(self.file, self.table + index * ENTRY).map(u32::from_le_bytes)
    }

    pub fn entry(&self) -> Option<u64> {
        u64::from_le_bytes(number(self.file, 24)?).checked_add(self.base)
    }

    /// Yield `None` for a malformed loadable segment.
    pub fn segments(&self) -> impl Iterator<Item = Option<Segment<'a>>> + '_ {
        (0..self.count)
            .filter(|&index| self.kind(index) == Some(LOAD) && self.word(index, 40) != Some(0))
            .map(|index| self.segment(index))
    }

    fn segment(&self, index: usize) -> Option<Segment<'a>> {
        let flags = (self.word(index, 0)? >> 32) as u8;
        let start = usize::try_from(self.word(index, 8)?).ok()?;
        let stored = usize::try_from(self.word(index, 32)?).ok()?;
        let size = self.word(index, 40)?;
        let address = self.word(index, 16)?.checked_add(self.base)?;
        address.checked_add(size)?.checked_add(PAGE)?;
        let segment = Segment {
            address,
            bytes: self.file.get(start..start.checked_add(stored)?)?,
            size,
            // The file orders the three bits the other way round.
            access: flags >> 2 & 1 | flags & 2 | (flags & 1) << 2,
        };
        (stored as u64 <= size).then_some(segment)
    }

    /// Where the program finds its own segment table.
    pub fn table_address(&self) -> Option<u64> {
        let bytes = self.count * ENTRY;
        (0..self.count).find_map(|index| {
            let start = usize::try_from(self.word(index, 8)?).ok()?;
            let stored = usize::try_from(self.word(index, 32)?).ok()?;
            let inside = self.kind(index)? == LOAD
                && self.table >= start
                && self.table + bytes <= start.checked_add(stored)?;
            let segment = inside.then(|| self.segment(index))??;
            Some(segment.address + (self.table - start) as u64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regions::{EXECUTE, READ, WRITE};
    use std::vec::Vec;

    fn file(kind: u16, headers: &[(u32, u32, [u64; 4])]) -> Vec<u8> {
        let mut file = b"\x7fELF\x02\x01\x01".to_vec();
        file.resize(HEADER, 0);
        file[16..18].copy_from_slice(&kind.to_le_bytes());
        file[18] = 62;
        file[24..32].copy_from_slice(&0x1234_u64.to_le_bytes());
        file[32] = HEADER as u8;
        file[54] = ENTRY as u8;
        file[56] = headers.len() as u8;
        for &(kind, flags, [offset, address, stored, size]) in headers {
            file.extend(kind.to_le_bytes());
            file.extend(flags.to_le_bytes());
            for word in [offset, address, address, stored, size, PAGE] {
                file.extend(word.to_le_bytes());
            }
        }
        file.resize(0x1000, 0xab);
        file
    }

    const CODE: (u32, u32, [u64; 4]) = (LOAD, 5, [0, 0x40_0000, 0x300, 0x300]);
    const DATA: (u32, u32, [u64; 4]) = (LOAD, 6, [0x300, 0x40_1300, 0x10, 0x5000]);

    #[test]
    fn segments_and_the_table_are_found() {
        let fixed = file(FIXED, &[CODE, DATA, (LOAD, 4, [0; 4])]);
        let movable = file(MOVABLE, &[CODE, DATA]);
        for (file, base) in [(&fixed, 0), (&movable, 0x5000_0000)] {
            let image = Image::parse(file, 0x5000_0000).unwrap();
            assert_eq!(image.entry(), Some(0x1234 + base));
            assert_eq!(image.table_address(), Some(0x40_0040 + base));
            let segments: Vec<_> = image.segments().map(Option::unwrap).collect();
            assert_eq!(segments.len(), 2);
            assert_eq!(segments[0].access, READ | EXECUTE);
            assert_eq!(segments[1].access, READ | WRITE);
            assert_eq!(segments[1].address, 0x40_1300 + base);
            assert_eq!(segments[1].bytes, &file[0x300..0x310]);
            assert_eq!(segments[1].size, 0x5000);
        }
    }

    #[test]
    fn damaged_and_foreign_files_are_refused() {
        let good = file(FIXED, &[CODE]);
        for (at, value) in [(0, 0), (4, 1), (16, 1), (18, 3), (54, 1), (33, 0xff)] {
            let mut bad = good.clone();
            bad[at] = value;
            assert!(Image::parse(&bad, 0).is_none(), "byte {at}");
        }
        for length in 0..HEADER + ENTRY {
            assert!(Image::parse(&good[..length], 0).is_none(), "{length}");
        }
        let dynamic = file(FIXED, &[CODE, (INTERPRETER, 4, [0, 0, 1, 1])]);
        assert!(Image::parse(&dynamic, 0).is_none());
        for wrong in [
            [0xfff, 0x40_0000, 2, 2],
            [u64::MAX, 0x40_0000, 2, 2],
            [0, 0x40_0000, 2, 1],
            [0, u64::MAX, 2, 2],
        ] {
            let bad = file(FIXED, &[(LOAD, 4, wrong)]);
            let image = Image::parse(&bad, 0).unwrap();
            assert_eq!(image.segments().next(), Some(None), "{wrong:?}");
        }
    }
}
