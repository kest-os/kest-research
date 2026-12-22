//! The random service: bytes that nobody can predict.
//!
//! The only request is [`FILL`]. Its answer is zero or an [`Error`], and
//! then 24 random bytes in three words. Two answers never share bytes.

use crate::object::Channel;
use crate::{Error, Result};

pub const FILL: u64 = 1;
/// The name under which programs receive the service.
pub const NAME: &str = "random";

/// Get 24 random bytes.
pub fn fill(service: &Channel) -> Result<[u64; 3]> {
    match service.call([FILL, 0, 0, 0])? {
        [0, a, b, c] => Ok([a, b, c]),
        [error, ..] => Err(Error::from_raw(error).unwrap_or(Error::Invalid)),
    }
}
