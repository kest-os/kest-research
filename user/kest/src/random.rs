//! The random service: bytes that nobody can predict.
//!
//! The only request is [`FILL`]. Its answer is zero or an [`Error`], and
//! then 24 random bytes in three words.
//!
//! # What a provider promises
//!
//! - Nobody can predict the bytes, not even with all others at hand. They
//!   come from the device each time and are never handed out twice.
//! - Any other request is refused with [`Error::UnknownCall`].
//! - If the provider ends, a client can simply ask the next one.
//!
//! A provider implements [`Source`] and hands it to [`serve`]. The program
//! `check-random` tests what can be seen from outside.

use crate::object::{Channel, Message};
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

/// What a provider adds to [`serve`].
pub trait Source {
    /// Get 24 bytes that were never handed out. An error ends the provider.
    fn fill(&mut self) -> Result<[u64; 3]>;
}

/// Answer clients one at a time until the channel or the source is gone.
pub fn serve(listen: &Channel, source: &mut impl Source) -> Error {
    loop {
        let (words, token) = match listen.receive(crate::FOREVER) {
            Ok(Message::Call { words, token, .. }) => (words, token),
            Ok(_) => continue,
            Err(error) => return error,
        };
        let answer = if words[0] == FILL {
            match source.fill() {
                Ok([a, b, c]) => [0, a, b, c],
                Err(error) => return error,
            }
        } else {
            [Error::UnknownCall as u64, 0, 0, 0]
        };
        // A client that has ended no longer cares.
        let _ = token.reply(answer);
    }
}
