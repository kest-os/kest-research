//! Reading the executables that `user/program.ld` produces.

use crate::PAGE;

/// A part of a program to load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Segment<'a> {
    pub address: u64,
    /// The bytes stored in the file. The rest of the segment is zero.
    pub bytes: &'a [u8],
    pub pages: u64,
    pub writable: bool,
    pub executable: bool,
}

pub struct Program<'a> {
    file: &'a [u8],
    pub entry: u64,
    headers: usize,
    count: usize,
}

const HEADER: usize = 64;
const SEGMENT: usize = 56;
const LOAD: u32 = 1;

fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn word(bytes: &[u8], at: usize) -> Option<u64> {
    number(bytes, at).map(u64::from_le_bytes)
}

impl<'a> Program<'a> {
    /// Accept a static 64-bit x86 executable.
    pub fn parse(file: &'a [u8]) -> Option<Self> {
        let identity = file.get(..HEADER)?;
        let half = |at| number(file, at).map(u16::from_le_bytes);
        let supported = identity[..7] == *b"\x7fELF\x02\x01\x01"
            && half(16)? == 2
            && half(18)? == 62
            && usize::from(half(54)?) == SEGMENT;
        supported.then_some(Self {
            file,
            entry: word(file, 24)?,
            headers: usize::try_from(word(file, 32)?).ok()?,
            count: half(56)?.into(),
        })
    }

    /// The loadable segments, or `None` for one that makes no sense.
    pub fn segments(&self) -> impl Iterator<Item = Option<Segment<'a>>> + '_ {
        (0..self.count)
            .map(|index| self.segment(index))
            .filter(|segment| !matches!(segment, Some(None)))
            .map(Option::flatten)
    }

    fn segment(&self, index: usize) -> Option<Option<Segment<'a>>> {
        let at = self.headers.checked_add(index.checked_mul(SEGMENT)?)?;
        let flags = u32::from_le_bytes(number(self.file, at.checked_add(4)?)?);
        if u32::from_le_bytes(number(self.file, at)?) != LOAD {
            return Some(None);
        }
        let start = usize::try_from(word(self.file, at + 8)?).ok()?;
        let address = word(self.file, at + 16)?;
        let stored = usize::try_from(word(self.file, at + 32)?).ok()?;
        let size = word(self.file, at + 40)?;
        let bytes = self.file.get(start..start.checked_add(stored)?)?;
        if size == 0 {
            return Some(None);
        }
        let fits = address.is_multiple_of(PAGE)
            && stored as u64 <= size
            && address
                .checked_add(size)
                .is_some_and(|end| end <= kest_abi::USER_END);
        fits.then_some(Some(Segment {
            address,
            bytes,
            pages: size.div_ceil(PAGE),
            writable: flags & 2 != 0,
            executable: flags & 1 != 0,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Kind, flags, file offset, address, stored bytes and size in memory.
    type Header = (u32, u32, u64, u64, u64, u64);

    fn file(headers: &[Header]) -> Vec<u8> {
        let mut file = b"\x7fELF\x02\x01\x01".to_vec();
        file.resize(HEADER, 0);
        file[16..20].copy_from_slice(&[2, 0, 62, 0]);
        file[24..32].copy_from_slice(&0x40_0000_u64.to_le_bytes());
        file[32] = HEADER as u8;
        file[54] = SEGMENT as u8;
        file[56] = headers.len() as u8;
        for &(kind, flags, offset, address, stored, size) in headers {
            file.extend(kind.to_le_bytes());
            file.extend(flags.to_le_bytes());
            for word in [offset, address, address, stored, size, 1] {
                file.extend(word.to_le_bytes());
            }
        }
        file.resize(1024, 0xab);
        file
    }

    const CODE: Header = (LOAD, 5, 1000, 0x40_0000, 24, 24);

    #[test]
    fn segments_keep_their_bytes_sizes_and_permissions() {
        let file = file(&[
            CODE,
            (4, 4, 0, 0, 9, 9),
            (LOAD, 6, 1020, 0x80_0000, 4, 4097),
        ]);
        let program = Program::parse(&file).unwrap();
        assert_eq!(program.entry, 0x40_0000);
        let found: Vec<_> = program.segments().map(Option::unwrap).collect();
        assert_eq!(found.len(), 2, "only loadable segments count");
        assert_eq!(
            found[0],
            Segment {
                address: 0x40_0000,
                bytes: &[0xab; 24],
                pages: 1,
                writable: false,
                executable: true,
            }
        );
        assert_eq!((found[1].pages, found[1].bytes.len()), (2, 4));
        assert!(found[1].writable && !found[1].executable);
    }

    #[test]
    fn a_segment_that_makes_no_sense_is_reported() {
        for bad in [
            (LOAD, 5, 1001, 0x40_0000, 24, 24),
            (LOAD, 5, u64::MAX, 0x40_0000, 2, 24),
            (LOAD, 5, 1000, 0x40_0001, 24, 24),
            (LOAD, 5, 1000, 0x40_0000, 24, 23),
            (LOAD, 5, 1000, kest_abi::USER_END, 24, 24),
            (LOAD, 5, 1000, 0x40_0000, 24, u64::MAX),
        ] {
            let file = file(&[bad]);
            let program = Program::parse(&file).unwrap();
            assert!(program.segments().eq([None]), "{bad:?}");
        }
    }

    #[test]
    fn a_file_for_another_machine_is_refused() {
        let good = file(&[CODE]);
        assert!(Program::parse(&good).is_some());
        assert!(Program::parse(&good[..63]).is_none());
        for at in [0, 4, 5, 16, 18, 54] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(Program::parse(&bad).is_none(), "byte {at}");
        }
    }
}
