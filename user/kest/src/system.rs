//! What the first program does for the main one.
//!
//! The only request is [`RESTART`]: end the service whose name is packed
//! into the second word and start it again. The answer is zero or an
//! [`Error`], and it comes once the new one has been started.

use crate::object::Channel;
use crate::{Error, Result};

pub const RESTART: u64 = 1;
/// The first badge that the main program may give to a program of its own.
///
/// Services tell their clients apart by badges. init gives lower ones to the
/// services that call each other. The main program receives its handles to the
/// services without a badge, so it can choose one for each program it starts.
pub const FIRST_BADGE: u64 = 1 << 32;
/// The name under which the main program receives this service.
pub const NAME: &str = "system";

/// Names have at most eight bytes, like every grant.
pub fn pack(name: &str) -> Option<u64> {
    let mut bytes = [0; 8];
    bytes
        .get_mut(..name.len())?
        .copy_from_slice(name.as_bytes());
    Some(u64::from_le_bytes(bytes))
}

pub fn restart(system: &Channel, name: &str) -> Result<()> {
    let name = pack(name).ok_or(Error::Invalid)?;
    match system.call([RESTART, name, 0, 0])?[0] {
        0 => Ok(()),
        error => Err(Error::from_raw(error).unwrap_or(Error::Invalid)),
    }
}
