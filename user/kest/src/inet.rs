//! The internet service: datagrams and connections to other machines.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`ATTACH`] | and memory for transfers | its pages, the number of the attachment, the revision |
//! | [`OPEN`] | attachment, [`Kind`], port | endpoint, its port |
//! | [`SEND`] | attachment, endpoint, span | |
//! | [`RECEIVE`] | attachment, endpoint, span | length |
//! | [`CONNECT`] | attachment, endpoint, span | |
//! | [`WRITE`] | attachment, endpoint, span | how many bytes were taken |
//! | [`READ`] | attachment, endpoint, span | how many bytes were returned |
//! | [`FINISH`] | attachment, endpoint | |
//! | [`WAIT`] | attachment, revision, deadline | revision |
//! | [`CLOSE`] | attachment, endpoint | |
//!
//! The first word of every answer is zero or a [`Failure`]. A span is a place in
//! the memory: its offset in the high 32 bits, its length in the low ones.
//!
//! In memory, a datagram begins with the address of the other side. This takes
//! [`ADDRESS`] bytes: an IPv6 address and a port, each with the most significant
//! byte first. An IPv4 address is written as an IPv6 address that stands for it,
//! such as `::ffff:10.0.2.2`. The data follows. Lengths count both. To connect,
//! the span holds only the address.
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
//! An endpoint of [`Kind::Tcp`] is one end of a connection. It carries a stream
//! of bytes in each direction, without any marks where one write ends and the
//! next begins. [`SEND`] and [`RECEIVE`] are only for the other kinds, and
//! [`CONNECT`], [`WRITE`], [`READ`] and [`FINISH`] only for this one. All other
//! endpoints are refused with [`Failure::NotFound`].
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
//!   more is refused with [`Failure::Busy`]. Connections may be counted apart
//!   from the other kinds. The number of an endpoint never names another one.
//!   That of a closed one, or of another client, is refused with
//!   [`Failure::NotFound`].
//! - A port of UDP belongs to one endpoint at a time, on all addresses of this
//!   machine. Until it is closed, another client that asks for the port is
//!   refused with [`Failure::InUse`]. The same is true of the ports of TCP, which
//!   are others. A port that the provider picked is [`FIRST_PICKED`] or a later
//!   one, and nobody can predict it.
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
//! - An endpoint connects at most once. Before that, writes and reads are
//!   refused with [`Failure::Invalid`], and then with [`Failure::Again`] until
//!   the connection stands. A write of nothing succeeds as soon as it stands.
//! - A connection delivers all bytes in order and each of them once, or it
//!   fails. A write takes as many bytes as there is room for, and is refused
//!   with [`Failure::Again`] if there is none. That they were taken does not
//!   mean that they have arrived. Only the other side can say so. While the
//!   other side answers that it has no room, this can take any time.
//! - A read returns at least one byte, or [`Failure::Again`]. It returns nothing
//!   once the other side has finished and all bytes before that were read. This
//!   stays so, even if the connection fails later. The other direction still
//!   works then.
//! - After a finish, writes are refused with [`Failure::Invalid`]. The other
//!   side reads what was written before, and then the end. An endpoint can
//!   finish as soon as it connects, and doing it again changes nothing.
//! - If a connection fails, writes are refused at once, also after a finish, and
//!   reads as soon as the bytes that have arrived were read. Both are refused with
//!   the same failure from then on: [`Failure::Refused`] if nobody takes the
//!   connection, [`Failure::Reset`] if the other side ends it early, and
//!   [`Failure::TimedOut`] if it has not confirmed for about 3 minutes what was
//!   sent. If nothing is sent, nobody notices that the other side is gone.
//! - When an endpoint is closed, the provider still delivers what was written.
//!   But if bytes have arrived that nobody has read, or arrive later, it ends the
//!   connection early. Until both sides know the end, and for about 2 minutes at
//!   most, the endpoint counts towards the limits. Its port can stay in use for a
//!   minute after the other side was last heard of, so nothing from the old
//!   connection can reach a new one. If a client ends or attaches again, all its
//!   endpoints are closed. A provider notices within about a second that a client
//!   with connections has ended.
//! - The revision changes whenever a request that was refused with
//!   [`Failure::Again`] would get another answer now, and maybe at other times.
//!   But it need not change for what the client did itself, such as closing the
//!   endpoint. A wait ends as soon as the revision differs from the one that it
//!   names, and at its deadline. So a client first remembers the revision, then
//!   tries everything that it is interested in, and then waits. One wait can be
//!   open for each client, and another is refused with [`Failure::Busy`].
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
pub const CONNECT: u64 = 7;
pub const WRITE: u64 = 8;
pub const READ: u64 = 9;
pub const FINISH: u64 = 10;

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
    Tcp = 3,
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
    /// Nobody takes connections there.
    Refused = 12,
    /// The other side has ended the connection early.
    Reset = 13,
    /// The other side does not answer any more.
    TimedOut = 14,
}

impl Failure {
    const ALL: [Self; 14] = [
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
        Self::Refused,
        Self::Reset,
        Self::TimedOut,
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

    /// Open an endpoint for a connection, from any free port of this machine.
    pub fn open_tcp(&self) -> Result<Endpoint> {
        let [endpoint, _] = self.ask(OPEN, Kind::Tcp as u64, 0)?;
        Ok(Endpoint(endpoint))
    }

    /// Begin to connect. A [`write`](Self::write) of nothing tells how far that
    /// has come.
    pub fn connect(&self, endpoint: Endpoint, to: SocketAddrV4) -> Result<()> {
        self.memory.copy_in(0, &pack(to));
        let span = span(0, ADDRESS);
        self.ask(CONNECT, endpoint.0, span).map(|_| ())
    }

    /// Write to a connection. Returns how many bytes were taken.
    pub fn write(&self, endpoint: Endpoint, data: &[u8]) -> Result<usize> {
        let length = data.len().min(self.memory.len());
        self.memory.copy_in(0, &data[..length]);
        let [taken, _] = self.ask(WRITE, endpoint.0, span(0, length))?;
        Ok(length.min(taken as usize))
    }

    /// Read from a connection. Returns how many bytes there were, or zero if the
    /// other side has finished. `data` must have room for something.
    pub fn read(&self, endpoint: Endpoint, data: &mut [u8]) -> Result<usize> {
        let room = data.len().min(self.memory.len());
        let [length, _] = self.ask(READ, endpoint.0, span(0, room))?;
        let length = room.min(length as usize);
        self.memory.copy_out(0, &mut data[..length]);
        Ok(length)
    }

    /// Say that nothing more will be written.
    pub fn finish(&self, endpoint: Endpoint) -> Result<()> {
        self.ask(FINISH, endpoint.0, 0).map(|_| ())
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

/// A connection for a program that does nothing else while it waits. Dropping it
/// closes the connection.
pub struct Connection<'i, 'a> {
    inet: &'i mut Inet<'a>,
    endpoint: Endpoint,
    /// When to stop waiting for the other side. After that, a request that would
    /// have to wait fails with [`Failure::TimedOut`].
    pub deadline: u64,
}

impl<'i, 'a> Connection<'i, 'a> {
    /// Connect, and wait until the connection stands.
    pub fn new(inet: &'i mut Inet<'a>, to: SocketAddrV4, deadline: u64) -> Result<Self> {
        let mut connection = Self {
            endpoint: inet.open_tcp()?,
            inet,
            deadline,
        };
        connection.inet.connect(connection.endpoint, to)?;
        connection.repeat(|inet, endpoint| inet.write(endpoint, &[]))?;
        Ok(connection)
    }

    /// Write everything. The other side may not have it yet when this returns.
    pub fn write_all(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let taken = self.repeat(|inet, endpoint| inet.write(endpoint, data))?;
            data = &data[taken..];
        }
        Ok(())
    }

    /// Wait for something to read. Returns how many bytes there were, or zero if
    /// the other side has finished. `data` must have room for something.
    pub fn read(&mut self, data: &mut [u8]) -> Result<usize> {
        self.repeat(|inet, endpoint| inet.read(endpoint, data))
    }

    /// Repeat a request until it gets another answer than [`Failure::Again`].
    fn repeat<T>(
        &mut self,
        mut request: impl FnMut(&Inet<'a>, Endpoint) -> Result<T>,
    ) -> Result<T> {
        loop {
            match request(self.inet, self.endpoint) {
                Err(Failure::Again) if self.deadline <= now() => return Err(Failure::TimedOut),
                Err(Failure::Again) => self.inet.wait(self.deadline)?,
                answer => return answer,
            };
        }
    }
}

impl Drop for Connection<'_, '_> {
    fn drop(&mut self) {
        // If this fails, the endpoint is gone already.
        let _ = self.inet.close(self.endpoint);
    }
}

fn check(status: u64) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let known = Failure::ALL.into_iter().find(|f| *f as u64 == status);
    Err(known.unwrap_or(Failure::Gone))
}

/// Whose requests may get another answer now than [`Failure::Again`].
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
    fn connect(&mut self, owner: u64, endpoint: u64, to: SocketAddrV4) -> Result<()>;
    /// Returns how many bytes were taken.
    fn write(&mut self, owner: u64, endpoint: u64, data: &[u8]) -> Result<usize>;
    /// The next bytes that have arrived on a connection. There are none if the
    /// other side has finished.
    fn received(&self, owner: u64, endpoint: u64) -> Result<&[u8]>;
    /// So many of these bytes were read.
    fn remove(&mut self, owner: u64, endpoint: u64, count: usize);
    fn finish(&mut self, owner: u64, endpoint: u64) -> Result<()>;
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
/// How often to look whether a client has ended whose connections would have to be
/// closed, in nanoseconds.
const LOOK: u64 = 1_000_000_000;

struct Client {
    badge: u64,
    memory: Lent,
    attachment: u64,
    revision: u64,
    waiting: Option<Waiting>,
    /// It has asked for a connection, so someone on another machine may wait for
    /// it.
    connects: bool,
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
    let mut look = 0;
    loop {
        if clients.places.iter().flatten().any(|it| it.connects) && look <= now() {
            clients.forget_ended(network);
            look = now() + LOOK;
        }
        let due = match network.work(signals, &mut |change| clients.change(change)) {
            Ok(due) => due.min(clients.end_waits(now())),
            Err(error) => return error,
        };
        let connects = clients.places.iter().flatten().any(|it| it.connects);
        let due = if connects { due.min(look) } else { due };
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
            connects: false,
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
                let mut kinds = [Kind::Echo, Kind::Udp, Kind::Tcp].into_iter();
                let kind = kinds.find(|kind| *kind as u64 == a);
                let port = u16::try_from(b).ok();
                let port = port.filter(|port| *port == 0 || kind != Some(Kind::Echo));
                let (kind, port) = kind.zip(port).ok_or(Failure::Invalid)?;
                self.client(badge, attachment)?.connects |= kind == Kind::Tcp;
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
            CONNECT | WRITE | READ => {
                let (offset, length) = ((b >> 32) as usize, b as u32 as usize);
                // To read nothing would look like the end of the stream.
                let empty = request == READ && length == 0;
                if empty || offset + length > memory.len() {
                    return Err(Failure::Invalid);
                }
                // Whoever has more asks again.
                let length = length.min(scratch.mapping.len());
                if request == READ {
                    let received = network.received(owner, a)?;
                    let count = received.len().min(length);
                    scratch.mapping.copy_in(0, &received[..count]);
                    // If the memory is gone, the bytes stay.
                    memory.put(offset, &scratch.memory, 0, count)?;
                    network.remove(owner, a, count);
                    return Ok([count as u64, 0, 0]);
                }
                memory.get(offset, &scratch.memory, 0, length)?;
                let mut bytes = [0; PAGE as usize];
                let bytes = &mut bytes[..length];
                scratch.mapping.copy_out(0, bytes);
                if request == WRITE {
                    let taken = network.write(owner, a, bytes)?;
                    return Ok([taken as u64, 0, 0]);
                }
                let to = <&[u8; ADDRESS]>::try_from(&*bytes).map_err(|_| Failure::Invalid)?;
                let to = unpack(to).ok_or(Failure::Unreachable)?;
                network.connect(owner, a, to).map(|()| [0; 3])
            }
            FINISH => network.finish(owner, a).map(|()| [0; 3]),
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
