//! The network service sends and receives Ethernet frames. The first reply
//! word is zero on success or a [`Failure`]. The table lists the remaining words.
//!
//! | Request | Arguments | Result |
//! | --- | --- | --- |
//! | [`DESCRIBE`] | | card address, maximum frame length |
//! | [`ATTACH`] | yield flag (0 or 1), transfer memory | pages |
//! | [`SEND`] | byte offset, length | |
//! | [`RECEIVE`] | byte offset, capacity | frame length |
//!
//! # What a provider promises
//!
//! - The last client to attach owns the card. Attaching cancels a pending
//!   receive with [`Failure::Replaced`]. The previous client, identified by
//!   its badge, gets the same error on sends and receives. It cannot access
//!   the new client's memory.
//! - Attachments end with the provider. To reconnect, set the yield flag
//!   to 1. If another client already attached and still has its memory, the
//!   request fails with [`Failure::Replaced`] instead of displacing it.
//! - Sending or receiving without an attachment gives [`Failure::NotAttached`].
//!   Changes to the client's memory cannot harm the provider.
//! - The frame includes the 14-byte header (two addresses and a type) and
//!   excludes the checksum. Its length must be between 14 and the advertised
//!   maximum. Invalid requests, including transfers outside the buffer,
//!   return [`Failure::Invalid`].
//! - After a successful send the client can reuse the buffer. The network
//!   can still lose the frame. A full card returns [`Failure::Busy`].
//! - A receive waits for a frame. Sends can continue, but a second receive
//!   fails with [`Failure::Busy`].
//! - The provider delivers whole frames in order, at most once. It queues
//!   at least 32 frames and drops new arrivals when full. If the offered
//!   buffer is too small, it drops the frame and returns [`Failure::Invalid`].
//!
//! Implement [`Card`] and pass it to [`serve`]. The `check-net` program tests
//! the provider against QEMU's simulated router.

use crate::map::{Lent, Mapping, Taken};
use crate::object::{Channel, Memory, Message, Space, Token};
use crate::{Error, PAGE, clients, rights};

pub const DESCRIBE: u64 = 1;
pub const ATTACH: u64 = 2;
pub const SEND: u64 = 3;
pub const RECEIVE: u64 = 4;

pub const HEADER: usize = 14;
/// The name under which programs receive the service.
pub const NAME: &str = "net";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Failure {
    Invalid = 1,
    /// Another receive is waiting, or the card has no room for this frame.
    Busy = 2,
    /// A new attachment replaced this one.
    Replaced = 3,
    Device = 4,
    /// The provider accepted the request but stopped before replying.
    /// The operation may already have taken effect.
    Lost = 5,
    /// The provider is unavailable or never received the request.
    Gone = 6,
    /// No memory is attached to this provider, or it has been destroyed.
    NotAttached = 7,
}

impl Failure {
    const ALL: [Self; 7] = [
        Self::Invalid,
        Self::Busy,
        Self::Replaced,
        Self::Device,
        Self::Lost,
        Self::Gone,
        Self::NotAttached,
    ];

    /// The failure that a status other than zero stands for.
    pub fn from_word(word: u64) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|failure| *failure as u64 == word)
    }
}

impl From<Taken> for Failure {
    fn from(_: Taken) -> Self {
        Self::NotAttached
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        if error == Error::Lost {
            Self::Lost
        } else {
            Self::Gone
        }
    }
}

pub type Result<T> = core::result::Result<T, Failure>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Description {
    pub address: [u8; 6],
    /// Bytes in the largest frame, with its header.
    pub largest: usize,
}

/// One thread can send while another waits for a frame.
pub struct Net<'a> {
    service: Channel,
    pub memory: Mapping<'a>,
}

impl<'a> Net<'a> {
    /// Lend a buffer while keeping its cost in the client's budget.
    pub fn new(service: Channel, space: &'a Space, memory: &Memory) -> Result<Self> {
        let net = Self {
            service,
            memory: Mapping::new(space, memory, true)?,
        };
        net.attach(memory)?;
        Ok(net)
    }

    /// Take over the card, replacing any current client.
    pub fn attach(&self, memory: &Memory) -> Result<()> {
        self.lend(memory, false)
    }

    /// Reconnect after a restart without displacing a new client.
    pub fn attach_again(&self, memory: &Memory) -> Result<()> {
        self.lend(memory, true)
    }

    fn lend(&self, memory: &Memory, give_way: bool) -> Result<()> {
        let lent = memory.duplicate(rights::READ | rights::WRITE)?;
        let words = [ATTACH, give_way.into(), 0, 0];
        let ([status, ..], _) = self.service.call_with(lent.into_raw(), words)?;
        check(status)
    }

    fn ask(&self, words: [u64; 4]) -> Result<[u64; 3]> {
        let [status, a, b, c] = self.service.call(words)?;
        check(status)?;
        Ok([a, b, c])
    }

    pub fn describe(&self) -> Result<Description> {
        let [address, largest, _] = self.ask([DESCRIBE, 0, 0, 0])?;
        let mut bytes = [0; 6];
        bytes.copy_from_slice(&address.to_le_bytes()[..6]);
        Ok(Description {
            address: bytes,
            largest: largest as usize,
        })
    }

    /// Send a frame from the attached buffer.
    pub fn send(&self, offset: usize, length: usize) -> Result<()> {
        self.ask([SEND, offset as u64, length as u64, 0])
            .map(|_| ())
    }

    /// Wait for a frame. Returns its length.
    pub fn receive(&self, offset: usize, room: usize) -> Result<usize> {
        receive(&self.service, offset, room)
    }
}

/// Wait for a frame, which goes to the memory that this program attached. This
/// needs only the service, for a thread that does nothing else.
pub fn receive(service: &Channel, offset: usize, room: usize) -> Result<usize> {
    let words = [RECEIVE, offset as u64, room as u64, 0];
    let [status, length, ..] = service.call(words)?;
    check(status).map(|()| length as usize)
}

fn check(status: u64) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    Err(Failure::from_word(status).unwrap_or(Failure::Device))
}

/// What a provider adds to [`serve`]. Offsets and lengths are valid.
pub trait Card {
    fn describe(&self) -> Description;

    /// Take a frame from `memory`. Must not wait for long. If the card has
    /// no room, refuse with [`Failure::Busy`].
    fn send(&mut self, memory: &Lent, offset: usize, length: usize) -> Result<()>;

    /// The length of the oldest frame that has arrived, if there is one.
    fn waiting(&mut self) -> Option<usize>;

    /// Copy the oldest frame to `memory` at `offset`, or just drop it if
    /// `None`. It is gone from the card either way.
    fn take(&mut self, into: Option<(&Lent, usize)>) -> Result<()>;

    /// An interrupt has arrived. There may be new frames, or the card may need
    /// something to go on, such as buffers for more frames.
    fn signal(&mut self);
}

/// Answer the client until the channel is gone. The interrupts of the device
/// must arrive on `listen` too, because this loop waits only there.
pub fn serve(listen: &Channel, card: &mut impl Card) -> Error {
    // The badge of the client, and its memory.
    let mut client: Option<(u64, Lent)> = None;
    let mut receiver: Option<(Token, usize, usize)> = None;
    let answer = |token: Token, result: Result<[u64; 3]>| {
        clients::answer(token, result.map_err(|failure| failure as u64));
    };
    loop {
        match listen.receive(crate::FOREVER) {
            Ok(Message::Signal(_)) => card.signal(),
            Ok(Message::Call {
                badge,
                words,
                handle,
                token,
            }) => {
                let memory = client.as_ref().map(|(_, memory)| memory);
                let place = valid(words, memory.map_or(0, Lent::len));
                let other = client.as_ref().is_some_and(|(owner, _)| *owner != badge);
                match words[0] {
                    SEND | RECEIVE if client.is_none() => {
                        answer(token, Err(Failure::NotAttached));
                    }
                    SEND | RECEIVE if other => answer(token, Err(Failure::Replaced)),
                    DESCRIBE => {
                        let Description { address, largest } = card.describe();
                        let mut packed = [0; 8];
                        packed[..6].copy_from_slice(&address);
                        let address = u64::from_le_bytes(packed);
                        answer(token, Ok([address, largest as u64, 0]));
                    }
                    ATTACH if words[1] != 0 && other && memory.is_some_and(|it| !it.is_gone()) => {
                        answer(token, Err(Failure::Replaced));
                    }
                    ATTACH => {
                        let attached = handle
                            .map(|handle| Memory::from_raw(handle.into_raw()))
                            .and_then(|memory| Lent::new(memory).ok());
                        let Some(memory) = attached else {
                            answer(token, Err(Failure::Invalid));
                            continue;
                        };
                        if let Some((old, ..)) = receiver.take() {
                            answer(old, Err(Failure::Replaced));
                        }
                        let pages = memory.len() as u64 / PAGE;
                        client = Some((badge, memory));
                        answer(token, Ok([pages, 0, 0]));
                    }
                    SEND => {
                        let result = match (memory, place) {
                            (Some(memory), Some((offset, length)))
                                if (HEADER..=card.describe().largest).contains(&length) =>
                            {
                                card.send(memory, offset, length)
                            }
                            _ => Err(Failure::Invalid),
                        };
                        answer(token, result.map(|()| [0; 3]));
                    }
                    RECEIVE => match place {
                        None => answer(token, Err(Failure::Invalid)),
                        Some(_) if receiver.is_some() => answer(token, Err(Failure::Busy)),
                        Some((offset, room)) => receiver = Some((token, offset, room)),
                    },
                    _ => answer(token, Err(Failure::Invalid)),
                }
            }
            Ok(_) => {}
            Err(error) => return error,
        }
        if receiver.is_some()
            && let Some(length) = card.waiting()
            && let Some((token, offset, room)) = receiver.take()
        {
            if length <= room {
                let memory = client.as_ref().map(|(_, memory)| (memory, offset));
                let result = card.take(memory);
                answer(token, result.map(|()| [length as u64, 0, 0]));
            } else {
                let _ = card.take(None);
                answer(token, Err(Failure::Invalid));
            }
        }
    }
}

/// The offset and length in a request, if they lie inside the memory.
fn valid(words: [u64; 4], memory: usize) -> Option<(usize, usize)> {
    let end = words[1].checked_add(words[2])?;
    (end <= memory as u64 && words[2] > 0).then_some((words[1] as usize, words[2] as usize))
}

#[cfg(test)]
#[test]
fn a_place_must_lie_inside_the_memory() {
    assert_eq!(valid([SEND, 10, 20, 0], 30), Some((10, 20)));
    for (offset, length) in [(11, 20), (0, 0), (0, 31), (u64::MAX, 1), (1, u64::MAX)] {
        assert_eq!(valid([SEND, offset, length, 0], 30), None);
    }
}
