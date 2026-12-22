//! Just enough of the ELF format for the files this repository builds.

use crate::Result;

const HEADER: usize = 64;
const SEGMENT: usize = 56;
const LOAD: u32 = 1;
pub const READ: u32 = 4;
pub const READ_EXECUTE: u32 = 5;
pub const READ_WRITE: u32 = 6;

/// One loadable segment.
#[derive(Debug)]
pub struct Segment<'a> {
    pub address: u64,
    pub flags: u32,
    /// The bytes stored in the file. The rest is zero.
    pub bytes: &'a [u8],
    pub size: u64,
}

fn word(bytes: &[u8], at: usize) -> Result<u64> {
    let bytes = bytes.get(at..at + 8).ok_or("truncated ELF file")?;
    Ok(u64::from_le_bytes(bytes.try_into()?))
}

pub fn entry(file: &[u8]) -> Result<u64> {
    word(file, 24)
}

/// Every loadable segment that is not empty, in file order.
pub fn segments(file: &[u8]) -> Result<Vec<Segment<'_>>> {
    let bad = "expected a static 64-bit x86 executable";
    let header = file.get(..HEADER).ok_or(bad)?;
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || header[16..20] != [2, 0, 62, 0]
        || header[54..56] != (SEGMENT as u16).to_le_bytes()
    {
        return Err(bad.into());
    }
    let first = usize::try_from(word(file, 32)?)?;
    let count = u16::from_le_bytes([header[56], header[57]]);
    let mut segments = Vec::new();
    for index in 0..usize::from(count) {
        let at = first + index * SEGMENT;
        let kind = word(file, at)?;
        let (start, stored) = (word(file, at + 8)?, word(file, at + 32)?);
        let size = word(file, at + 40)?;
        if kind as u32 != LOAD || size == 0 {
            continue;
        }
        let end = start.checked_add(stored).ok_or(bad)?;
        segments.push(Segment {
            address: word(file, at + 16)?,
            flags: (kind >> 32) as u32,
            bytes: file.get(start as usize..end as usize).ok_or(bad)?,
            size,
        });
    }
    Ok(segments)
}

/// The same program without symbols, debug information or padding.
pub fn strip(file: &[u8]) -> Result<Vec<u8>> {
    let segments = segments(file)?;
    let mut stripped = file[..HEADER].to_vec();
    stripped[32..40].copy_from_slice(&(HEADER as u64).to_le_bytes());
    // No section table: its offset, entry size, count and name index.
    stripped[40..48].fill(0);
    stripped[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());
    stripped[58..64].fill(0);
    let mut offset = HEADER + segments.len() * SEGMENT;
    for segment in &segments {
        let stored = segment.bytes.len() as u64;
        for word in [
            u64::from(LOAD) | u64::from(segment.flags) << 32,
            offset as u64,
            segment.address,
            segment.address,
            stored,
            segment.size,
            // Loaders copy the bytes, so the offset needs no alignment.
            1,
        ] {
            stripped.extend_from_slice(&word.to_le_bytes());
        }
        offset += segment.bytes.len();
    }
    for segment in &segments {
        stripped.extend_from_slice(segment.bytes);
    }
    Ok(stripped)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Address, flags, stored bytes and size in memory.
    pub type Part<'a> = (u64, u32, &'a [u8], u64);

    pub fn program(parts: &[Part<'_>]) -> Vec<u8> {
        let mut file = b"\x7fELF\x02\x01\x01".to_vec();
        file.resize(HEADER, 0);
        file[16..20].copy_from_slice(&[2, 0, 62, 0]);
        let entry = parts.first().map_or(0, |part| part.0);
        file[24..32].copy_from_slice(&entry.to_le_bytes());
        file[32] = 80; // leave a gap before the segment table
        file[54] = SEGMENT as u8;
        file[56] = parts.len() as u8;
        file.resize(80, 0xee);
        let mut offset = 80 + parts.len() * SEGMENT + 5;
        for &(address, flags, bytes, size) in parts {
            let words = [
                1 | u64::from(flags) << 32,
                offset as u64,
                address,
                address,
                bytes.len() as u64,
                size,
                4096,
            ];
            file.extend(words.iter().flat_map(|word| word.to_le_bytes()));
            offset += bytes.len();
        }
        file.extend([0xee; 5]);
        for part in parts {
            file.extend_from_slice(part.2);
        }
        file
    }

    #[test]
    fn stripping_keeps_exactly_what_is_loaded() {
        let parts: [Part; 2] = [(0x1000, 5, b"code", 4), (0x8000, 6, b"data", 5000)];
        let mut original = program(&parts);
        original.extend([0xcc; 999]);
        let stripped = strip(&original).unwrap();
        assert_eq!(stripped.len(), HEADER + 2 * SEGMENT + 8);
        for file in [&original, &stripped] {
            assert_eq!(entry(file).unwrap(), 0x1000);
            let found = segments(file).unwrap();
            assert_eq!(found.len(), 2);
            for (segment, part) in found.iter().zip(parts) {
                let segment = (segment.address, segment.flags, segment.bytes, segment.size);
                assert_eq!(segment, part);
            }
        }
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let good = program(&[(0x1000, 5, b"code", 4)]);
        assert!(segments(&good[..good.len() - 1]).is_err());
        assert!(segments(&good[..HEADER - 1]).is_err());
        for at in [0, 4, 16, 18, 54] {
            let mut bad = good.clone();
            bad[at] ^= 0xff;
            assert!(segments(&bad).is_err(), "byte {at}");
        }
    }
}
