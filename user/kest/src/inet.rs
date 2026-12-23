//! The internet service: datagrams to and from other machines.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`ATTACH`] | and memory for transfers | its pages, the number of the attachment, the revision |
//! | [`OPEN`] | attachment, [`Kind`], port | endpoint, its port |
//! | [`SEND`] | attachment, endpoint, span | |
//! | [`RECEIVE`] | attachment, endpoint, span | length |
//! | [`WAIT`] | attachment, revision, deadline | revision |
//! | [`CLOSE`] | attachment, endpoint | |
//!
//! The first word of every answer is zero or a [`Failure`]. A span is a place in
//! the memory: its offset in the high 32 bits, its length in the low ones.
//!
//! In memory, a datagram begins with the address of the other side. This takes
//! [`ADDRESS`] bytes: an IPv6 address and a port, each with the most significant
//! byte first. An IPv4 address is written as an IPv6 address that stands for it,
//! such as `::ffff:10.0.2.2`. The data follows. Lengths count both.
//!
//! An endpoint of [`Kind::Udp`] has a port of this machine. It sends UDP
//! datagrams from there, and receives those that anyone sends there. Zero stands
//! for any port that is free.
//!
//! An endpoint of [`Kind::Echo`] sends pings and receives the answers to them.
//! It has no port, so that word is zero in both directions. In an address,
//! the number of the ping takes the place of the port. An answer has the
//! same number and the same data. A provider adds the number of the endpoint to
//! each ping, because an answer to an old one can arrive much later. So the data
//! of a ping has room for only [`LONGEST_ECHO`] bytes.
//!
//! # What a provider promises
//!
//! - Each client, told apart by its badge, attaches its own memory. Nothing that
//!   it does to this memory can harm the provider or another client. There is
//!   room for at least 32 clients at a time, and another is refused with
//!   [`Failure::Busy`]. A client whose memory is gone, for example because it
//!   has ended, makes room for others.
//! - Every attachment has a number that no other one has had since the machine
//!   was started. Attaching again ends the old attachment, closes what it had
//!   opened and answers a wait with [`Failure::Replaced`]. A request that names
//!   another attachment than that of its client is refused with
//!   [`Failure::NotAttached`]. So no request that was meant for an old endpoint
//!   reaches a new one, not even after another provider has taken over. The same
//!   is true of answers to pings. But a UDP datagram that was sent to an old
//!   endpoint can reach the next one with the same port.
//! - A client can have at least 8 endpoints, and all together at least 64. One
//!   more is refused with [`Failure::Busy`]. The number of an endpoint never
//!   names another one. That of a closed one, or of another client, is refused
//!   with [`Failure::NotFound`].
//! - A port of UDP belongs to one endpoint at a time, on all addresses of this
//!   machine. Until it is closed, another client that asks for the port is
//!   refused with [`Failure::InUse`]. A port that the provider picked is
//!   [`FIRST_PICKED`] or a later one, and nobody can predict it.
//! - Only a wait keeps its client waiting. All other requests are answered at
//!   once, and a request that is refused has changed nothing.
//! - When a send succeeds, the whole datagram has been taken from the memory. It
//!   can still get lost on its way. If there is no room for it now, the send is
//!   refused with [`Failure::Again`]. No way leads to some addresses, which are
//!   refused with [`Failure::Unreachable`]. Data that is too long is refused
//!   with [`Failure::TooLong`]. No client can use up the room of all others.
//! - Datagrams are received whole, in the order in which they arrived, and each
//!   one at most once for each time it arrived. At least 4 are kept for each
//!   endpoint. After that new ones are dropped. If there is none, a receive is
//!   refused with [`Failure::Again`].
//! - A receive tells the whole length of the datagram. If the span is shorter,
//!   the rest is lost. A span always has room for the address.
//! - The revision changes whenever a request that was refused with
//!   [`Failure::Again`] could succeed now, and maybe at other times. A wait ends
//!   as soon as the revision differs from the one that it names, and at its
//!   deadline. So a client first remembers the revision, then tries everything
//!   that it is interested in, and then waits. One wait can be open for each
//!   client, and another is refused with [`Failure::Busy`].
//!
//! A provider implements [`Network`] and hands it to [`serve`]. The program
//! `check-inet` tests a provider against the router that QEMU simulates.

use crate::map::{Buffer, Lent, Mapping, Taken};
use crate::object::{Carried, Channel, Memory, Message, Space, Token};
use crate::{Error, FOREVER, PAGE, clients, now, rights};
use core::net::{IpAddr, Ipv6Addr, SocketAddrV4};

pub const ATTACH: u64 = 1;
pub const OPEN: u64 = 2;
pub const SEND: u64 = 3;
pub const RECEIVE: u64 = 4;
pub const WAIT: u64 = 5;
pub const CLOSE: u64 = 6;

/// The name under which programs receive the service.
pub const NAME: &str = "inet";
/// Bytes of the address at the start of a datagram.
pub const ADDRESS: usize = 18;
/// The most data in one datagram, and in a ping.
pub const LONGEST: usize = 1472;
pub const LONGEST_ECHO: usize = LONGEST - 8;

/// The first port that a provider may pick. Smaller ones have a meaning that
/// everyone knows, or are for programs that ask for them.
pub const FIRST_PICKED: u16 = 49152;

/// What an endpoint sends and receives.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Kind {
    Echo = 1,
    Udp = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Failure {
    /// The request makes no sense.
    Invalid = 1,
    /// There is no such endpoint.
    NotFound = 2,
    /// Nothing has arrived, or there is no room to send. Wait and try again.
    Again = 3,
    /// No room for another client or endpoint, or another wait is open.
    Busy = 4,
    /// No way leads to this address.
    Unreachable = 5,
    TooLong = 6,
    /// The client attached again while it waited.
    Replaced = 7,
    /// The provider ended after taking the request.
    Lost = 8,
    /// The provider is gone, or never saw the request.
    Gone = 9,
    /// This is not the attachment of this client, or its memory is gone.
    NotAttached = 10,
    /// Another endpoint has this port.
    InUse = 11,
}

impl Failure {
    const ALL: [Self; 11] = [
        Self::Invalid,
        Self::NotFound,
        Self::Again,
        Self::Busy,
        Self::Unreachable,
        Self::TooLong,
        Self::Replaced,
        Self::Lost,
        Self::Gone,
        Self::NotAttached,
        Self::InUse,
    ];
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

/// Write an address as it stands at the start of a datagram.
fn pack(address: SocketAddrV4) -> [u8; ADDRESS] {
    let mut bytes = [0; ADDRESS];
    bytes[..16].copy_from_slice(&address.ip().to_ipv6_mapped().octets());
    bytes[16..].copy_from_slice(&address.port().to_be_bytes());
    bytes
}

/// Returns `None` for an IPv6 address that does not stand for an IPv4 address.
fn unpack(bytes: &[u8; ADDRESS]) -> Option<SocketAddrV4> {
    let (address, port) = bytes.split_first_chunk::<16>()?;
    let IpAddr::V4(address) = Ipv6Addr::from(*address).to_canonical() else {
        return None;
    };
    Some(SocketAddrV4::new(
        address,
        u16::from_be_bytes(*port.first_chunk()?),
    ))
}

/// Pack a place in the memory into one word.
fn span(offset: usize, length: usize) -> u64 {
    (offset as u64) << 32 | length as u64
}

/// An endpoint of this client, until it closes it or attaches again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Endpoint(pub u64);

/// The client's end, for one thread.
pub struct Inet<'a> {
    service: Channel,
    lent: Memory,
    memory: Mapping<'a>,
    attachment: u64,
    /// The revision before anything that this client has tried since.
    revision: u64,
}

impl<'a> Inet<'a> {
    /// Attach `memory`. One page is enough.
    pub fn new(service: Channel, space: &'a Space, memory: Memory) -> Result<Self> {
        let mut inet = Self {
            service,
            memory: Mapping::new(space, &memory, true)?,
            lent: memory,
            attachment: 0,
            revision: 0,
        };
        inet.attach_again()?;
        Ok(inet)
    }

    /// Attach again, for example after another provider took over. All endpoints
    /// are gone.
    pub fn attach_again(&mut self) -> Result<()> {
        let lent = self.lent.duplicate(rights::READ | rights::WRITE)?;
        let words = [ATTACH, 0, 0, 0];
        let ([status, _, attachment, revision], _) =
            self.service.call_with(lent.into_raw(), words)?;
        check(status)?;
        (self.attachment, self.revision) = (attachment, revision);
        Ok(())
    }

    /// The attached memory.
    pub fn memory(&self) -> &Mapping<'a> {
        &self.memory
    }

    /// The number that the provider gave to this attachment.
    pub fn attachment(&self) -> u64 {
        self.attachment
    }

    fn ask(&self, request: u64, a: u64, b: u64) -> Result<[u64; 2]> {
        let words = [request, self.attachment, a, b];
        let [status, first, second, _] = self.service.call(words)?;
        check(status).map(|()| [first, second])
    }

    /// Open an endpoint for pings.
    pub fn open_echo(&self) -> Result<Endpoint> {
        let [endpoint, _] = self.ask(OPEN, Kind::Echo as u64, 0)?;
        Ok(Endpoint(endpoint))
    }

    /// Open an endpoint for UDP at this port, or at any free one if it is zero.
    /// Returns its port too.
    pub fn open_udp(&self, port: u16) -> Result<(Endpoint, u16)> {
        let [endpoint, port] = self.ask(OPEN, Kind::Udp as u64, port.into())?;
        Ok((Endpoint(endpoint), port as u16))
    }

    pub fn close(&self, endpoint: Endpoint) -> Result<()> {
        self.ask(CLOSE, endpoint.0, 0).map(|_| ())
    }

    pub fn send(&self, endpoint: Endpoint, to: SocketAddrV4, data: &[u8]) -> Result<()> {
        let length = ADDRESS + data.len();
        if length > self.memory.len() {
            return Err(Failure::TooLong);
        }
        self.memory.copy_in(0, &pack(to));
        self.memory.copy_in(ADDRESS, data);
        self.ask(SEND, endpoint.0, span(0, length)).map(|_| ())
    }

    /// Take the oldest datagram. Returns who sent it, and the length of its
    /// data. If that is more than `data` has room for, the rest is lost.
    pub fn receive(&self, endpoint: Endpoint, data: &mut [u8]) -> Result<(SocketAddrV4, usize)> {
        let room = data.len().min(self.memory.len() - ADDRESS);
        let [length, _] = self.ask(RECEIVE, endpoint.0, span(0, ADDRESS + room))?;
        let length = length as usize;
        let mut from = [0; ADDRESS];
        self.memory.copy_out(0, &mut from);
        let length = length.checked_sub(ADDRESS).ok_or(Failure::Invalid)?;
        self.memory.copy_out(ADDRESS, &mut data[..length.min(room)]);
        Ok((unpack(&from).ok_or(Failure::Invalid)?, length))
    }

    /// Wait until something has changed since the last wait began, or until the
    /// deadline. Returns whether something has.
    pub fn wait(&mut self, deadline: u64) -> Result<bool> {
        let [revision, _] = self.ask(WAIT, self.revision, deadline)?;
        let before = core::mem::replace(&mut self.revision, revision);
        Ok(revision != before)
    }
}

fn check(status: u64) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let known = Failure::ALL.into_iter().find(|f| *f as u64 == status);
    Err(known.unwrap_or(Failure::Gone))
}

/// Whose requests may succeed now that were refused with [`Failure::Again`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    /// The owner of an endpoint.
    One(u64),
    Everyone,
}

/// What a provider implements. [`serve`] has checked each request before.
///
/// An `owner` is the badge of a client. If an endpoint does not belong to the
/// owner, it is [`Failure::NotFound`].
pub trait Network {
    /// Returns the number of the endpoint and its port. For pings, the port is
    /// zero.
    fn open(&mut self, owner: u64, kind: Kind, port: u16) -> Result<(u64, u16)>;
    fn close(&mut self, owner: u64, endpoint: u64) -> Result<()>;
    /// Close whatever this owner has.
    fn close_all(&mut self, owner: u64);
    /// `data` has at most [`LONGEST`] bytes.
    fn send(&mut self, owner: u64, endpoint: u64, to: SocketAddrV4, data: &[u8]) -> Result<()>;
    /// The oldest datagram that has arrived.
    fn first(&self, owner: u64, endpoint: u64) -> Result<(SocketAddrV4, &[u8])>;
    /// The oldest datagram was received.
    fn remove_first(&mut self, owner: u64, endpoint: u64);
    /// Do what the signals stand for and what is due. Returns when to call this
    /// again, or why the provider cannot go on.
    fn work(
        &mut self,
        signals: u64,
        changed: &mut impl FnMut(Change),
    ) -> core::result::Result<u64, Error>;
}

/// Clients that a provider remembers at the same time.
const CLIENTS: usize = 32;

struct Client {
    badge: u64,
    memory: Lent,
    attachment: u64,
    revision: u64,
    waiting: Option<Waiting>,
}

/// A wait that has not been answered.
struct Waiting {
    token: Token,
    revision: u64,
    deadline: u64,
}

struct Clients {
    places: [Option<Client>; CLIENTS],
    /// The number of the last attachment.
    last: u64,
}

/// Answer clients until the channel is gone or the provider cannot go on. The
/// signals of the provider must arrive on `listen` too.
///
/// `scratch` is a buffer of one page that datagrams pass through.
pub fn serve(listen: &Channel, scratch: &Buffer<'_>, network: &mut impl Network) -> Error {
    let mut clients = Clients {
        places: [const { None }; CLIENTS],
        last: 0,
    };
    let mut signals = 0;
    loop {
        let due = match network.work(signals, &mut |change| clients.change(change)) {
            Ok(due) => due.min(clients.end_waits(now())),
            Err(error) => return error,
        };
        signals = 0;
        let (badge, words, handle, token) = match listen.receive(due) {
            Ok(Message::Call {
                badge,
                words,
                handle,
                token,
            }) => (badge, words, handle, token),
            Ok(Message::Signal(bits)) => {
                signals = bits;
                continue;
            }
            Ok(_) | Err(Error::TimedOut) => continue,
            Err(error) => return error,
        };
        let result = match words[0] {
            ATTACH => clients.attach(badge, handle, network),
            WAIT => match clients.wait(badge, words, token) {
                // It is answered later.
                Ok(()) => continue,
                Err((token, failure)) => {
                    clients::answer(token, Err(failure as u64));
                    continue;
                }
            },
            _ => clients.perform(badge, words, scratch, network),
        };
        clients::answer(token, result.map_err(|failure| failure as u64));
    }
}

impl Clients {
    /// The place of a client.
    fn find(&self, badge: u64) -> Option<usize> {
        let same = |place: &Option<Client>| place.as_ref().is_some_and(|it| it.badge == badge);
        self.places.iter().position(same)
    }

    /// The client that made a request, if it names its attachment.
    fn client(&mut self, badge: u64, attachment: u64) -> Result<&mut Client> {
        let mut clients = self.places.iter_mut().flatten();
        let client = clients.find(|it| (it.badge, it.attachment) == (badge, attachment));
        client.ok_or(Failure::NotAttached)
    }

    fn attach(
        &mut self,
        badge: u64,
        handle: Option<Carried>,
        network: &mut impl Network,
    ) -> Result<[u64; 3]> {
        let memory = handle
            .map(|handle| Memory::from_raw(handle.into_raw()))
            .and_then(|memory| Lent::new(memory).ok())
            .ok_or(Failure::Invalid)?;
        let free = |place: &Option<Client>| place.as_ref().is_none_or(|it| it.memory.is_gone());
        let place = self.find(badge);
        let place = place.or_else(|| self.places.iter().position(free));
        let place = place.ok_or(Failure::Busy)?;
        self.remove(place, network);
        // Later providers start later, so the time also makes the number unique
        // among theirs.
        self.last = now().max(self.last + 1);
        let pages = memory.len() as u64 / PAGE;
        self.places[place] = Some(Client {
            badge,
            memory,
            attachment: self.last,
            revision: 0,
            waiting: None,
        });
        Ok([pages, self.last, 0])
    }

    fn wait(
        &mut self,
        badge: u64,
        [_, attachment, revision, deadline]: [u64; 4],
        token: Token,
    ) -> core::result::Result<(), (Token, Failure)> {
        let client = match self.client(badge, attachment) {
            Ok(client) => client,
            Err(failure) => return Err((token, failure)),
        };
        if client.waiting.is_some() {
            return Err((token, Failure::Busy));
        }
        client.waiting = Some(Waiting {
            token,
            revision,
            deadline,
        });
        Ok(())
    }

    /// Note that waiting is over for some.
    fn change(&mut self, change: Change) {
        for client in self.places.iter_mut().flatten() {
            if [Change::Everyone, Change::One(client.badge)].contains(&change) {
                client.revision += 1;
            }
        }
    }

    /// Answer the waits that are over. Returns when the next one will be.
    fn end_waits(&mut self, now: u64) -> u64 {
        let mut next = FOREVER;
        for client in self.places.iter_mut().flatten() {
            let revision = client.revision;
            let over = |it: &mut Waiting| it.revision != revision || it.deadline <= now;
            if let Some(waiting) = client.waiting.take_if(over) {
                clients::answer(waiting.token, Ok([revision, 0, 0]));
            }
            if let Some(waiting) = &client.waiting {
                next = next.min(waiting.deadline);
            }
        }
        next
    }

    fn perform(
        &mut self,
        badge: u64,
        [request, attachment, a, b]: [u64; 4],
        scratch: &Buffer<'_>,
        network: &mut impl Network,
    ) -> Result<[u64; 3]> {
        let memory = &self.client(badge, attachment)?.memory;
        let owner = badge;
        match request {
            OPEN => {
                let kind = [Kind::Echo, Kind::Udp].into_iter();
                let kind = kind.into_iter().find(|kind| *kind as u64 == a);
                let port = u16::try_from(b).ok();
                let port = port.filter(|port| *port == 0 || kind == Some(Kind::Udp));
                let (kind, port) = kind.zip(port).ok_or(Failure::Invalid)?;
                let mut opened = network.open(owner, kind, port);
                if let Err(Failure::Busy | Failure::InUse) = opened {
                    self.forget_ended(network);
                    // This client may be one of those that have ended.
                    self.client(badge, attachment)?;
                    opened = network.open(owner, kind, port);
                }
                let (endpoint, port) = opened?;
                Ok([endpoint, port.into(), 0])
            }
            CLOSE => network.close(owner, a).map(|()| [0; 3]),
            SEND | RECEIVE => {
                let (offset, length) = ((b >> 32) as usize, b as u32 as usize);
                let inside = offset + length <= memory.len();
                if length < ADDRESS || !inside {
                    return Err(Failure::Invalid);
                }
                if request == SEND {
                    if length > ADDRESS + LONGEST {
                        return Err(Failure::TooLong);
                    }
                    // From here on, what the client does to its memory changes
                    // nothing any more.
                    memory.get(offset, &scratch.memory, 0, length)?;
                    let mut datagram = [0; ADDRESS + LONGEST];
                    let datagram = &mut datagram[..length];
                    scratch.mapping.copy_out(0, datagram);
                    let (to, data) = datagram.split_first_chunk().ok_or(Failure::Invalid)?;
                    let to = unpack(to).ok_or(Failure::Unreachable)?;
                    network.send(owner, a, to, data)?;
                    return Ok([0; 3]);
                }
                let (from, data) = network.first(owner, a)?;
                let whole = ADDRESS + data.len();
                scratch.mapping.copy_in(0, &pack(from));
                scratch.mapping.copy_in(ADDRESS, data);
                // If the memory is gone, the datagram stays.
                memory.put(offset, &scratch.memory, 0, whole.min(length))?;
                network.remove_first(owner, a);
                Ok([whole as u64, 0, 0])
            }
            _ => Err(Failure::Invalid),
        }
    }

    /// Close what clients had that have ended.
    fn forget_ended(&mut self, network: &mut impl Network) {
        for place in 0..CLIENTS {
            let client = self.places[place].as_ref();
            if client.is_some_and(|client| client.memory.is_gone()) {
                self.remove(place, network);
            }
        }
    }

    /// Free a place, if there is a client in it.
    fn remove(&mut self, place: usize, network: &mut impl Network) {
        if let Some(client) = self.places[place].take() {
            network.close_all(client.badge);
            if let Some(waiting) = client.waiting {
                clients::answer(waiting.token, Err(Failure::Replaced as u64));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn addresses_are_packed_as_the_contract_says() {
    let address: SocketAddrV4 = "10.0.2.15:258".parse().unwrap();
    let mut bytes = [0; ADDRESS];
    bytes[10..].copy_from_slice(&[0xff, 0xff, 10, 0, 2, 15, 1, 2]);
    assert_eq!(pack(address), bytes);
    assert_eq!(unpack(&bytes), Some(address));
    // An IPv6 address of its own.
    bytes[0] = 0x20;
    assert_eq!(unpack(&bytes), None);
}
