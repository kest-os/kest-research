//! The random service returns 24 bytes per [`FILL`] request. The first reply
//! word is zero on success or an [`Error`]. The next three words hold the bytes.
//!
//! # What a provider promises
//!
//! - Each request gets fresh bytes from the device. The provider never reuses
//!   a sample. Knowing the other samples must not make one predictable.
//! - Other requests return [`Error::UnknownCall`].
//! - If the provider stops, the client can ask its replacement for fresh bytes.
//!
//! Implement [`Source`] and pass it to [`serve`]. The `check-random` program
//! tests observable behaviour. Passing it cannot prove unpredictability.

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
        // A caller can exit before the device supplies the bytes.
        let _ = token.reply(answer);
    }
}
