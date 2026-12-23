//! The main program asks `init` to restart a service by sending [`RESTART`]
//! and the [packed name](pack) in the first two words. A zero reply means
//! the replacement started. Otherwise the reply gives an [`Error`].

use crate::object::Channel;
use crate::{Error, Result};

pub const RESTART: u64 = 1;
/// The main program assigns badges starting here so its children cannot
/// be mistaken for services. `init` reserves lower numbers for services
/// and gives the main program unbadged handles.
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
