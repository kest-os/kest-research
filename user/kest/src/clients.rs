//! Track the transfer buffer each client lent to a service, keyed by badge.

use crate::PAGE;
use crate::map::Lent;
use crate::object::{Carried, Memory, Token};

/// Reclaim a former client's slot only when a new client needs it.
pub(crate) const MOST: usize = 32;

pub struct Clients([Option<(u64, Lent)>; MOST]);

/// Why a client's memory was not attached.
pub enum Refusal {
    /// There is no room for another client.
    Full,
    /// The client sent no memory.
    NoMemory,
}

impl Clients {
    pub const fn new() -> Self {
        Self([const { None }; MOST])
    }

    pub(crate) fn known(&self, badge: u64) -> Option<usize> {
        let is =
            |client: &Option<(u64, Lent)>| matches!(client, Some((owner, _)) if *owner == badge);
        self.0.iter().position(is)
    }

    /// A revoked buffer makes its slot reusable even if the client is still running.
    fn free(&self) -> Option<usize> {
        let ended = |(_, memory): &(u64, Lent)| memory.is_gone();
        let mut places = self.0.iter();
        places.position(|place| place.as_ref().is_none_or(ended))
    }

    pub(crate) fn live(&self, slot: usize) -> bool {
        self.0[slot]
            .as_ref()
            .is_some_and(|(_, memory)| !memory.is_gone())
    }

    pub fn memory(&self, badge: u64) -> Option<&Lent> {
        self.attached(badge).map(|(_, memory)| memory)
    }

    pub(crate) fn attached(&self, badge: u64) -> Option<(usize, &Lent)> {
        let slot = self.known(badge)?;
        let (_, memory) = self.0[slot].as_ref()?;
        Some((slot, memory))
    }

    /// Replace the current buffer only after validating the new one. Return its page count.
    pub fn attach(&mut self, badge: u64, handle: Option<Carried>) -> Result<u64, Refusal> {
        let place = self.known(badge).or_else(|| self.free());
        let place = place.ok_or(Refusal::Full)?;
        let memory = handle
            .map(|handle| Memory::from_raw(handle.into_raw()))
            .and_then(|memory| Lent::new(memory).ok())
            .ok_or(Refusal::NoMemory)?;
        let pages = memory.len() as u64 / PAGE;
        self.0[place] = Some((badge, memory));
        Ok(pages)
    }
}

/// Answer with zero and three words, or with what went wrong.
pub fn answer(token: Token, result: Result<[u64; 3], u64>) {
    // The caller may have exited while the provider handled the request.
    let _ = token.reply(match result {
        Ok([a, b, c]) => [0, a, b, c],
        Err(failure) => [failure, 0, 0, 0],
    });
}
