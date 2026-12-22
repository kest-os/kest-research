//! Arguments and environment on their way to a new program.

use crate::{Errno, Result};

/// Strings one after the other, each with a zero at its end.
pub struct Strings {
    bytes: &'static mut [u8],
    used: usize,
}

impl Strings {
    /// They have to fit into `bytes`.
    pub const fn new(bytes: &'static mut [u8]) -> Self {
        Self { bytes, used: 0 }
    }

    pub fn clear(&mut self) {
        self.used = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    /// Go on with the last string. A zero ends it.
    pub fn extend(&mut self, bytes: &[u8]) -> Result<()> {
        let end = self.used + bytes.len();
        let room = self.bytes.get_mut(self.used..end).ok_or(Errno::TOOBIG)?;
        room.copy_from_slice(bytes);
        self.used = end;
        Ok(())
    }

    /// Without the zeros.
    pub fn iter(&self) -> impl Iterator<Item = &[u8]> + Clone {
        let strings = self.bytes[..self.used].split_inclusive(|&byte| byte == 0);
        strings.map(|string| string.strip_suffix(&[0]).unwrap_or(string))
    }
}

#[cfg(test)]
#[test]
fn strings_come_back_until_there_is_no_room() {
    let mut strings = Strings::new(std::vec![0; 8].leak());
    assert_eq!(strings.iter().count(), 0);
    for part in [&b"a"[..], b"b\0", b"\0", b"cd\0"] {
        strings.extend(part).unwrap();
    }
    assert!(strings.iter().eq([&b"ab"[..], b"", b"cd"]));
    assert_eq!(strings.extend(b"e\0"), Err(Errno::TOOBIG));
    assert!(strings.iter().eq([&b"ab"[..], b"", b"cd"]));
    strings.clear();
    assert!(strings.is_empty());
    strings.extend(b"\0").unwrap();
    assert!(strings.iter().eq([b""]) && !strings.is_empty());
}
