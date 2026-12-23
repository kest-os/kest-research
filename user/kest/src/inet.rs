//! The `inet` service sends UDP datagrams and pings and opens TCP connections.
//! Attach a transfer buffer, then open an endpoint for each port or connection.
//! The first reply word is zero on success or a [`Failure`]. The table lists
//! the remaining words.
//!
//! | Request | Arguments | Result |
//! | --- | --- | --- |
//! | [`ATTACH`] | transfer memory | pages, attachment ID, revision |
//! | [`OPEN`] | attachment, [`Kind`], port | endpoint, port |
//! | [`SEND`] | attachment, endpoint, span | |
//! | [`RECEIVE`] | attachment, endpoint, span | length |
//! | [`CONNECT`] | attachment, endpoint, span | |
//! | [`WRITE`] | attachment, endpoint, span | bytes accepted |
//! | [`READ`] | attachment, endpoint, span | bytes read |
//! | [`FINISH`] | attachment, endpoint | |
//! | [`WAIT`] | attachment, revision, deadline | revision |
//! | [`CLOSE`] | attachment, endpoint | |
//!
//! A span packs the byte offset in the high 32 bits and the length in the low
//! 32 bits. Each datagram starts with [`ADDRESS`] bytes for the peer's IPv6
//! address and port in network byte order. Encode IPv4 addresses as mapped
//! addresses such as `::ffff:10.0.2.2`. The length includes both the address
//! and the data. [`CONNECT`] takes just the address.
//!
//! - [`Kind::Udp`] sends and receives datagrams on a local port. Request port
//!   zero to let the provider pick a free port.
//! - [`Kind::Echo`] sends pings. Both port fields in [`OPEN`] are zero. In a
//!   datagram, the port holds the ping number. Replies echo the number and
//!   data. The provider includes the endpoint ID to recognise late replies,
//!   leaving [`LONGEST_ECHO`] bytes for data.
//! - [`Kind::Tcp`] carries a byte stream in each direction. Reads can cross
//!   write boundaries. Only TCP supports [`CONNECT`], [`WRITE`], [`READ`]
//!   and [`FINISH`]. Only UDP and echo support [`SEND`] and [`RECEIVE`].
//!   An endpoint of the wrong kind gives [`Failure::NotFound`].
//!
//! # What a provider promises
//!
//! ## Ownership and limits
//!
//! - Each badge identifies a client with its own buffer. Changes to the
//!   buffer cannot harm the provider or another client. At least 32 clients
//!   can attach at once. The provider can reuse a slot once its memory is gone.
//! - Attachment IDs are unique since boot. Attaching again closes the old
//!   endpoints and ends a pending wait with [`Failure::Replaced`]. An old ID
//!   or another client's ID gives [`Failure::NotAttached`]. A request or ping
//!   reply for an old endpoint cannot reach its replacement, even after a
//!   restart. A late UDP datagram can reach a new endpoint on the same port.
//! - The provider supports at least 8 endpoints per client and 64 in total.
//!   TCP can have separate limits. Exceeding a client or endpoint limit gives
//!   [`Failure::Busy`]. Endpoint IDs are never reused. A closed endpoint or
//!   one owned by another client gives [`Failure::NotFound`].
//! - A port belongs to one endpoint across all local addresses until close.
//!   A second claim gives [`Failure::InUse`]. TCP and UDP have separate port
//!   spaces. Ports chosen by the provider must be unpredictable and at least
//!   [`FIRST_PICKED`].
//!
//! ## Waiting
//!
//! Only [`WAIT`] can block. A refused request changes nothing. Save the
//! revision, try the operations you need, then wait with the saved revision.
//! This avoids missing a change between an attempt and the wait.
//!
//! The revision changes when a request that returned [`Failure::Again`] could
//! now give a different result. It can change at other times too and need
//! not change for the client's own actions. A wait ends when the revision
//! differs or the deadline passes. A second wait by the same client returns
//! [`Failure::Busy`].
//!
//! ## Datagrams
//!
//! - A successful send takes the whole datagram. It can still be lost.
//!   A full queue gives [`Failure::Again`], an unreachable address gives
//!   [`Failure::Unreachable`] and oversized data gives [`Failure::TooLong`].
//!   One client cannot exhaust the space available to all others.
//! - Each endpoint queues at least four whole datagrams in arrival order.
//!   A full queue drops new arrivals. Each arrival is delivered at most once.
//!   An empty queue gives [`Failure::Again`].
//! - A receive span must fit the address. The reply gives the full length
//!   even if the span was shorter. Any excess data is discarded.
//!
//! ## TCP
//!
//! - An endpoint can connect once. Reads and writes give [`Failure::Invalid`]
//!   before [`CONNECT`] and [`Failure::Again`] while connecting. An empty
//!   write succeeds once connected.
//! - TCP delivers bytes once and in order or reports failure. A write takes
//!   as many bytes as fit and gives [`Failure::Again`] if none fit. Success
//!   confirms local acceptance only. A peer can keep its receive window
//!   closed indefinitely.
//! - A read returns at least one byte or [`Failure::Again`]. After the peer
//!   finishes and all buffered bytes have been read, reads return zero even
//!   if the connection later fails. The local end can still send.
//! - [`FINISH`] can follow [`CONNECT`] immediately. Repeating it has no
//!   effect. The peer reads all prior data before seeing the end of the
//!   stream. Further writes return [`Failure::Invalid`] unless the connection
//!   fails.
//! - Failure affects writes immediately, even after [`FINISH`], and reads once
//!   buffered data runs out. Both keep reporting the same error. An unaccepted
//!   connection gives [`Failure::Refused`], an early reset [`Failure::Reset`]
//!   and unacknowledged data [`Failure::TimedOut`] after about three minutes.
//!   An idle connection may never detect a lost peer.
//! - After close, the provider keeps delivering queued writes. Unread data
//!   or new incoming data causes a reset. The endpoint still counts towards
//!   the limits until both sides finish or about two minutes pass. Its port
//!   can stay reserved for a minute after the last packet from the peer to
//!   keep old traffic out of new connections.
//! - The provider closes all endpoints when a client exits or attaches again.
//!   It detects the exit of a client with connections within about a second.
//!
//! Implement [`Network`] and pass it to [`serve`]. The `check-inet` program
//! tests the provider against QEMU's simulated router.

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
/// Maximum UDP payload in bytes.
pub const LONGEST: usize = 1472;
pub const LONGEST_ECHO: usize = LONGEST - 8;

/// Reserve lower port numbers for clients that request them explicitly.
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
    Invalid = 1,
    /// There is no such endpoint.
    NotFound = 2,
    /// Nothing has arrived, or there is no room to send. Wait and try again.
    Again = 3,
    /// No room for another client or endpoint, or another wait is open.
    Busy = 4,
    /// The provider cannot route packets to this address.
    Unreachable = 5,
    TooLong = 6,
    /// The client attached again while it waited.
    Replaced = 7,
    /// The provider accepted the request but stopped before replying.
    /// The operation may already have taken effect.
    Lost = 8,
    /// The provider is unavailable or never received the request.
    Gone = 9,
    /// This is not the attachment of this client, or its memory is gone.
    NotAttached = 10,
    InUse = 11,
    Refused = 12,
    Reset = 13,
    TimedOut = 14,
}

impl core::fmt::Display for Failure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid network request",
            Self::NotFound => "no matching endpoint",
            Self::Again => "operation would block",
            Self::Busy => "network service busy",
            Self::Unreachable => "address unreachable",
            Self::TooLong => "datagram too long",
            Self::Replaced => "network attachment replaced",
            Self::Lost => "no reply from the network service, outcome unknown",
            Self::Gone => "network service unavailable",
            Self::NotAttached => "no transfer buffer attached",
            Self::InUse => "port already in use",
            Self::Refused => "connection refused",
            Self::Reset => "connection reset by peer",
            Self::TimedOut => "network operation timed out",
        })
    }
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

/// Encode a peer address in network byte order.
fn pack(address: SocketAddrV4) -> [u8; ADDRESS] {
    let mut bytes = [0; ADDRESS];
    bytes[..16].copy_from_slice(&address.ip().to_ipv6_mapped().octets());
    bytes[16..].copy_from_slice(&address.port().to_be_bytes());
    bytes
}

/// Accept only IPv4-mapped IPv6 addresses.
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

/// Pack the byte offset and length into one request word.
fn span(offset: usize, length: usize) -> u64 {
    (offset as u64) << 32 | length as u64
}

/// Valid until the client closes the endpoint or attaches again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Endpoint(pub u64);

/// A single-threaded client of the network service.
pub struct Inet<'a> {
    service: Channel,
    lent: Memory,
    memory: Mapping<'a>,
    attachment: u64,
    /// Save this before trying an operation so a later wait cannot miss a change.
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

    /// Reattach the buffer after a restart. This invalidates every endpoint.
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

    /// A new attachment ID invalidates all previous endpoints.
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

    /// Bind a UDP port and return the chosen port. Zero requests any free port.
    pub fn open_udp(&self, port: u16) -> Result<(Endpoint, u16)> {
        let [endpoint, port] = self.ask(OPEN, Kind::Udp as u64, port.into())?;
        Ok((Endpoint(endpoint), port as u16))
    }

    /// Open an endpoint for a connection, from any free port of this machine.
    pub fn open_tcp(&self) -> Result<Endpoint> {
        let [endpoint, _] = self.ask(OPEN, Kind::Tcp as u64, 0)?;
        Ok(Endpoint(endpoint))
    }

    /// Start a TCP connection. An empty [`write`](Self::write) succeeds once connected.
    pub fn connect(&self, endpoint: Endpoint, to: SocketAddrV4) -> Result<()> {
        self.memory.copy_in(0, &pack(to));
        let span = span(0, ADDRESS);
        self.ask(CONNECT, endpoint.0, span).map(|_| ())
    }

    /// Return the number of bytes accepted into the send buffer.
    pub fn write(&self, endpoint: Endpoint, data: &[u8]) -> Result<usize> {
        let length = data.len().min(self.memory.len());
        self.memory.copy_in(0, &data[..length]);
        let [taken, _] = self.ask(WRITE, endpoint.0, span(0, length))?;
        Ok(length.min(taken as usize))
    }

    /// Read into a nonempty buffer. Zero means the peer finished sending.
    pub fn read(&self, endpoint: Endpoint, data: &mut [u8]) -> Result<usize> {
        let room = data.len().min(self.memory.len());
        let [length, _] = self.ask(READ, endpoint.0, span(0, room))?;
        let length = room.min(length as usize);
        self.memory.copy_out(0, &mut data[..length]);
        Ok(length)
    }

    /// End the outgoing stream while keeping the incoming stream open.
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

    /// Return the sender and original payload length of the oldest datagram.
    /// Discard any bytes that do not fit in `data`.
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

    /// Wait for a revision change or the deadline. Return true if the revision changed.
    pub fn wait(&mut self, deadline: u64) -> Result<bool> {
        let [revision, _] = self.ask(WAIT, self.revision, deadline)?;
        let before = core::mem::replace(&mut self.revision, revision);
        Ok(revision != before)
    }
}

/// A blocking TCP connection. Dropping it closes the endpoint.
pub struct Connection<'i, 'a> {
    inet: &'i mut Inet<'a>,
    endpoint: Endpoint,
    /// When to stop waiting for the other side. After that, a request that would
    /// have to wait fails with [`Failure::TimedOut`].
    pub deadline: u64,
}

impl<'i, 'a> Connection<'i, 'a> {
    /// Wait for the TCP handshake to complete.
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

    /// Queue all bytes for sending. The peer may still be waiting for them.
    pub fn write_all(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let taken = self.repeat(|inet, endpoint| inet.write(endpoint, data))?;
            data = &data[taken..];
        }
        Ok(())
    }

    /// Wait for data or the end of the stream. Supply a nonempty buffer.
    pub fn read(&mut self, data: &mut [u8]) -> Result<usize> {
        self.repeat(|inet, endpoint| inet.read(endpoint, data))
    }

    /// Retry [`Failure::Again`] until the operation completes or its deadline passes.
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

/// Which clients should retry a request that returned [`Failure::Again`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    /// The owner of an endpoint.
    One(u64),
    Everyone,
}

/// The network operations a provider supplies after [`serve`] validates a request.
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
                    // Reclaiming slots can also remove the caller's attachment.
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
