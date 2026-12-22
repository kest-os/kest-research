//! The console service: a stream of bytes in each direction.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`WRITE`] | operation, length, 16 bytes | zero |
//! | [`READ`] | operation | length, 16 bytes. Waits for at least one byte. |
//! | [`INTERRUPT`] | operation | zero. Waits until someone presses Ctrl-C. |
//!
//! A line that a client has begun is not mixed with what others write, unless
//! it takes long to end. Reading ends it as well.
//!
//! Ctrl-C does not appear as input. The service remembers nothing about its
//! clients between calls. If its driver is replaced, those who wait learn
//! that their call was lost and simply ask again.

use crate::object::Channel;
use crate::{Error, Result, startup};
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

pub const WRITE: u64 = 1;
pub const READ: u64 = 2;
pub const INTERRUPT: u64 = 3;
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

    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(CHUNK) {
            let [a, b] = pack(chunk);
            self.0.call([WRITE, chunk.len() as u64, a, b])?;
        }
        Ok(())
    }

    /// Wait for input. Returns how many bytes arrived.
    pub fn read(&self, buffer: &mut [u8; CHUNK]) -> Result<usize> {
        let [length, a, b, _] = self.0.call([READ, 0, 0, 0])?;
        *buffer = unpack([a, b]);
        Ok((length as usize).min(CHUNK))
    }

    /// Wait until someone presses Ctrl-C.
    pub fn interrupt(&self) -> Result<()> {
        self.0.call([INTERRUPT, 0, 0, 0]).map(|_| ())
    }
}

/// The handle that `print!` uses, or zero.
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// Send `print!` output to a console, for a program that was not started
/// with one.
pub fn set_output(channel: Channel) {
    OUTPUT.store(channel.into_raw(), Ordering::Relaxed);
}

pub struct Output;

impl fmt::Write for Output {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let handle = match OUTPUT.load(Ordering::Relaxed) {
            0 => startup::grant(NAME).ok_or(fmt::Error)?,
            handle => handle,
        };
        // The handle stays open for the life of the program.
        let console = core::mem::ManuallyDrop::new(Console(Channel::from_raw(handle)));
        match console.write(text.as_bytes()) {
            Ok(()) => Ok(()),
            // The driver ended. Its supervisor may start another, but this
            // text is gone.
            Err(Error::Lost | Error::Gone) => Err(fmt::Error),
            Err(_) => Err(fmt::Error),
        }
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
