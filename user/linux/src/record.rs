//! What Linux programs learn about a file, in the layouts of the kernel.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    File,
    Directory,
    /// Something to talk to, like a terminal.
    Stream,
    Pipe,
}

/// Facts about a file. Kest keeps no times, owners or permissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Facts {
    pub kind: Kind,
    /// Distinguishes files.
    pub number: u64,
    pub size: u64,
    pub writable: bool,
}

const BLOCK: u64 = 4096;
/// Sizes on disk are counted in these.
const SECTOR: u64 = 512;

impl Facts {
    fn mode(&self) -> u64 {
        let kind = match self.kind {
            Kind::File => 0o100_000,
            Kind::Directory => 0o040_000,
            Kind::Stream => 0o020_000,
            Kind::Pipe => 0o010_000,
        };
        kind | match self.kind {
            Kind::File if self.writable => 0o644,
            Kind::Stream => 0o666,
            Kind::Pipe => 0o600,
            _ => 0o755,
        }
    }

    /// `struct stat`: device, number, links, mode and user, group, device
    /// kind, size, block size, blocks, and three times.
    pub fn stat(&self) -> [u64; 18] {
        let mut words = [0; 18];
        words[..3].copy_from_slice(&[1, self.number, 1]);
        words[3] = self.mode();
        words[6..9].copy_from_slice(&[self.size, BLOCK, self.size.div_ceil(SECTOR)]);
        words
    }

    /// `struct statx`, with a mask that says which fields hold something.
    pub fn statx(&self) -> [u64; 32] {
        const BASIC: u64 = 0x7ff;
        let mut words = [0; 32];
        words[0] = BASIC | BLOCK << 32;
        // Links and user, then group and mode.
        words[2] = 1;
        words[3] = self.mode() << 32;
        words[4..7].copy_from_slice(&[self.number, self.size, self.size.div_ceil(SECTOR)]);
        // The minor number of the device.
        words[17] = 1 << 32;
        words
    }
}

/// Write one entry of a directory listing. `next` continues after it.
/// Returns its length, or `None` if it does not fit.
pub fn entry(buffer: &mut [u8], number: u64, next: u64, kind: Kind, name: &[u8]) -> Option<usize> {
    const NAME: usize = 19;
    let length = (NAME + name.len() + 1).next_multiple_of(8);
    let entry = buffer.get_mut(..length)?;
    entry.fill(0);
    entry[..8].copy_from_slice(&number.to_le_bytes());
    entry[8..16].copy_from_slice(&next.to_le_bytes());
    entry[16..18].copy_from_slice(&(length as u16).to_le_bytes());
    entry[18] = match kind {
        Kind::File => 8,
        Kind::Directory => 4,
        Kind::Stream => 2,
        Kind::Pipe => 1,
    };
    entry[NAME..NAME + name.len()].copy_from_slice(name);
    Some(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: Facts = Facts {
        kind: Kind::File,
        number: 77,
        size: 5000,
        writable: true,
    };

    fn half(words: &[u64], at: usize) -> u32 {
        (words[at / 8] >> (at % 8 * 8)) as u32
    }

    #[test]
    fn facts_lie_where_c_programs_look() {
        // Offsets from the headers of Linux for x86-64.
        let stat = FILE.stat();
        assert_eq!(size_of_val(&stat), 144);
        assert_eq!(stat[8 / 8], 77);
        assert_eq!(half(&stat, 24), 0o100_644);
        assert_eq!((stat[48 / 8], stat[56 / 8], stat[64 / 8]), (5000, 4096, 10));

        let statx = FILE.statx();
        assert_eq!(size_of_val(&statx), 256);
        assert_eq!((half(&statx, 0), half(&statx, 4)), (0x7ff, 4096));
        assert_eq!(half(&statx, 16), 1);
        assert_eq!(half(&statx, 28) as u16, 0o100_644);
        assert_eq!(
            (statx[32 / 8], statx[40 / 8], statx[48 / 8]),
            (77, 5000, 10)
        );
        assert_eq!(half(&statx, 140), 1);
    }

    #[test]
    fn entries_follow_each_other_until_the_buffer_is_full() {
        let mut buffer = [0xff; 64];
        let first = entry(&mut buffer, 5, 1, Kind::File, b"four").unwrap();
        assert_eq!(first, 24);
        assert_eq!(buffer[..8], 5_u64.to_le_bytes());
        assert_eq!(buffer[16..24], [24, 0, 8, b'f', b'o', b'u', b'r', 0]);
        let rest = &mut buffer[first..];
        assert_eq!(entry(rest, 6, 2, Kind::Directory, b"fives"), Some(32));
        assert_eq!(rest[18], 4);
        assert_eq!(entry(&mut rest[32..], 7, 3, Kind::File, b"x"), None);
    }
}
