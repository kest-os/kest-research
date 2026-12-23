//! The console service carries input, output and Ctrl-C. The first reply
//! word is zero on success or an [`Error`]. The table lists the remaining words.
//!
//! | Request | Arguments | Result |
//! | --- | --- | --- |
//! | [`WRITE`] | length, up to 16 bytes | |
//! | [`READ`] | | length, up to 16 bytes. Waits for at least one byte. |
//! | [`INTERRUPT`] | | Waits for Ctrl-C. |
//!
//! Any client can write. A badge with [`READER`] set lets a program read
//! input. Badge zero lets the main program both read and wait for Ctrl-C.
//! Other attempts return [`Error::Denied`]. Ctrl-C never appears in the input.
//!
//! Once a client starts a line, the driver normally keeps other writers
//! waiting until that client finishes the line, reads input or runs out of
//! time. This keeps output from different programs legible.
//!
//! A replacement driver needs no client registration. Pending calls fail with
//! [`Error::Lost`] and clients can ask again. The driver has limited room for
//! waiting readers and cannot tell when they exit. When full, it cancels the
//! oldest wait with [`Error::Lost`] to make room. If all waits are recent, the
//! new request gets [`Error::Limit`].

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
