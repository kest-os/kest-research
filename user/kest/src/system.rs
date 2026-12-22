//! What the first program does for the main one.
//!
//! The only request is [`RESTART`]: end the service whose name is packed
//! into the second word and start it again, exactly as if it had ended by
//! itself. The answer is zero or an [`Error`], given before the new one runs.

use crate::object::Channel;
use crate::{Error, Result};

pub const RESTART: u64 = 1;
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
