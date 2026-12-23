//! The console service: a stream of bytes in each direction.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`WRITE`] | length, 16 bytes | |
//! | [`READ`] | | length, 16 bytes. Waits for at least one byte. |
//! | [`INTERRUPT`] | | Waits until someone presses Ctrl-C. |
//!
//! The first word of every answer is zero or an [`Error`].
//!
//! A client's badge says what it may do. Every client may write. One whose
//! badge has the bit [`READER`] may also read, so whoever starts programs
//! decides which of them gets what is typed. Only a client without a badge can
//! wait for Ctrl-C. This is the main program, which stops the others. Other
//! requests are refused with [`Error::Denied`].
//!
//! A line that a client has begun is not mixed with what others write, unless
//! it takes long to end. Reading ends it as well.
//!
//! Ctrl-C does not appear as input. The service remembers nothing about its
//! clients between calls. If the driver is replaced, calls that wait fail with
//! [`Error::Lost`], and the clients ask again.
//!
//! A driver has room for a limited number of clients that wait. It cannot
//! tell whether one of them has ended meanwhile. So if the room is used up, it
//! answers the one that has waited longest with [`Error::Lost`] to make room.
//! If none has waited for long, it refuses the new one with [`Error::Limit`].

use crate::object::Channel;
use crate::startup::{self, Own};
use crate::{Error, Result};
use core::fmt;

pub const WRITE: u64 = 1;
pub const READ: u64 = 2;
pub const INTERRUPT: u64 = 3;
/// The bit in a badge that lets its client read what is typed.
pub const READER: u64 = 1 << 63;
/// Bytes in one message.
pub const CHUNK: usize = 16;
/// The name under which programs receive the service.
pub const NAME: &str = "console";

/// Pack up to 16 bytes into two words.
pub fn pack(bytes: &[u8]) -> [u64; 2] {
    let mut packed = [0; CHUNK];
    packed[..bytes.len()].copy_from_slice(bytes);
    let word = |at: usize| u64::from_le_bytes(packed[at..at + 8].try_into().unwrap());
    [word(0), word(8)]
}

pub fn unpack(words: [u64; 2]) -> [u8; CHUNK] {
    let mut bytes = [0; CHUNK];
    bytes[..8].copy_from_slice(&words[0].to_le_bytes());
    bytes[8..].copy_from_slice(&words[1].to_le_bytes());
    bytes
}

/// A client of the console service.
pub struct Console(Channel);

impl Console {
    pub fn new(channel: Channel) -> Self {
        Self(channel)
    }

    pub fn channel(&self) -> &Channel {
        &self.0
    }

    fn ask(&self, words: [u64; 4]) -> Result<[u64; 3]> {
        let [status, a, b, c] = self.0.call(words)?;
        match status {
            0 => Ok([a, b, c]),
            _ => Err(Error::from_raw(status).unwrap_or(Error::Invalid)),
        }
    }

    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(CHUNK) {
            let [a, b] = pack(chunk);
            self.ask([WRITE, chunk.len() as u64, a, b])?;
        }
        Ok(())
    }

    /// Wait for input. Returns how many bytes arrived.
    pub fn read(&self, buffer: &mut [u8; CHUNK]) -> Result<usize> {
        let [length, a, b] = self.ask([READ, 0, 0, 0])?;
        *buffer = unpack([a, b]);
        Ok((length as usize).min(CHUNK))
    }

    /// Wait until someone presses Ctrl-C.
    pub fn interrupt(&self) -> Result<()> {
        self.ask([INTERRUPT, 0, 0, 0]).map(|_| ())
    }
}

impl fmt::Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        // If the driver ended, another may take over, but this text is gone.
        self.write(text.as_bytes()).map_err(|_| fmt::Error)
    }
}

/// Where `print!` writes: the console that this program was given.
pub struct Output;

impl fmt::Write for Output {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let handle = startup::grant(NAME).ok_or(fmt::Error)?;
        // The handle stays open for the life of the program.
        Own::new(Console(Channel::from_raw(handle))).write_str(text)
    }
}

/// Write to the console, if this program was given one.
#[macro_export]
macro_rules! print {
    ($($argument:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::console::Output, $($argument)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($argument:tt)*) => {{
        $crate::print!($($argument)*);
        $crate::print!("\n");
    }};
}

#[cfg(test)]
#[test]
fn packed_bytes_unpack_in_order() {
    let all: [u8; CHUNK] = core::array::from_fn(|i| i as u8 + 1);
    for length in 0..=CHUNK {
        let unpacked = unpack(pack(&all[..length]));
        assert_eq!(unpacked[..length], all[..length]);
        assert!(unpacked[length..].iter().all(|&byte| byte == 0));
    }
}
