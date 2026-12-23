//! A network with one other side, for tests of programs that connect to it.
//!
//! [`play`] takes the place of the internet service. It has room for only one
//! connection. It takes and returns only a few bytes at a time, and lets the
//! client wait before each time. What the other side answers is up to the test.

use crate::inet::{Change, Failure, Kind, Network, Result, serve};
use crate::map::Buffer;
use crate::object::Channel;
use crate::{Error, FOREVER, now, startup};
use core::cell::Cell;
use core::net::SocketAddrV4;

/// The most bytes that it takes or returns at once.
const FEW: usize = 5;
/// If a client waits for something that never comes, it has to notice that
/// itself. It has this long, in nanoseconds.
const PATIENCE: u64 = 3_000_000_000;
/// A client that asks for something more often than this does not wait.
const TRIES: u32 = 10;
/// The most bytes in each direction of a connection.
const ROOM: usize = 1024;

/// What the other side does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Then {
    /// It waits for more.
    Listen,
    /// It takes no connections.
    Refuse,
    /// It sends its answer and finishes.
    Finish,
    /// It sends its answer and ends the connection early.
    Reset,
    /// It never answers. Only when the client does not give up, the connection
    /// ends early.
    Stay,
}

/// Bytes that arrive one after the other.
pub struct Bytes {
    places: [u8; ROOM],
    length: usize,
}

impl Bytes {
    const NONE: Self = Self {
        places: [0; ROOM],
        length: 0,
    };

    /// Add more. What there is no room for is left out.
    pub fn push(&mut self, bytes: &[u8]) {
        let room = &mut self.places[self.length..];
        let count = bytes.len().min(room.len());
        room[..count].copy_from_slice(&bytes[..count]);
        self.length += count;
    }

    /// Leave out what follows.
    pub fn truncate(&mut self, length: usize) {
        self.length = self.length.min(length);
    }

    fn get(&self) -> &[u8] {
        &self.places[..self.length]
    }
}

struct Connection {
    owner: u64,
    to: Option<SocketAddrV4>,
    asked: Bytes,
    answer: Bytes,
    /// How much of the answer the client has read.
    read: usize,
    then: Then,
    /// When a client that waits for nothing has waited too long.
    end: u64,
    /// How often it has asked for something that does not come.
    tries: Cell<u32>,
    /// The next request is answered. The one after it has to wait again.
    is_ready: bool,
    /// A request was refused, so the client waits.
    waits: Cell<bool>,
}

struct Partner<A> {
    answer: A,
    connection: Option<Connection>,
    /// The number of the last endpoint.
    last: u64,
}

/// Serve the clients of this program until it ends, and return its exit code.
///
/// `answer` gets the address that a client has connected to, and everything that
/// it has written so far. It can add to the answer and decides what is next.
pub fn play(answer: impl FnMut(SocketAddrV4, &[u8], &mut Bytes) -> Then) -> u64 {
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let (space, budget) = (startup::space(), startup::budget());
    let scratch = budget.memory(1);
    let mut partner = Partner {
        answer,
        connection: None,
        last: 0,
    };
    match scratch.and_then(|memory| Buffer::new(&space, memory)) {
        Ok(scratch) => serve(&listen, &scratch, &mut partner) as u64,
        Err(error) => error as u64,
    }
}

impl Connection {
    /// Let the client wait before every request that is answered.
    fn check(&self) -> Result<()> {
        if self.to.is_none() {
            return Err(Failure::Invalid);
        }
        if self.then == Then::Refuse {
            return Err(Failure::Refused);
        }
        if !self.is_ready {
            self.waits.set(true);
            return Err(Failure::Again);
        }
        Ok(())
    }
}

impl<A> Partner<A> {
    fn find(&self, owner: u64, endpoint: u64) -> Result<&Connection> {
        let connection = self.connection.as_ref();
        let known = connection.filter(|it| (it.owner, self.last) == (owner, endpoint));
        known.ok_or(Failure::NotFound)
    }

    fn find_mut(&mut self, owner: u64, endpoint: u64) -> Result<&mut Connection> {
        self.find(owner, endpoint)?;
        self.connection.as_mut().ok_or(Failure::NotFound)
    }
}

impl<A: FnMut(SocketAddrV4, &[u8], &mut Bytes) -> Then> Partner<A> {
    /// Ask the test what is next, unless the other side has answered already.
    fn go_on(&mut self) {
        if let Some(it) = &mut self.connection
            && let (Some(to), Then::Listen) = (it.to, it.then)
        {
            it.then = (self.answer)(to, it.asked.get(), &mut it.answer);
            it.end = now() + PATIENCE;
        }
    }
}

impl<A: FnMut(SocketAddrV4, &[u8], &mut Bytes) -> Then> Network for Partner<A> {
    fn open(&mut self, owner: u64, kind: Kind, _: u16) -> Result<(u64, u16)> {
        if kind != Kind::Tcp {
            return Err(Failure::Invalid);
        }
        if self.connection.is_some() {
            return Err(Failure::Busy);
        }
        self.connection = Some(Connection {
            owner,
            to: None,
            asked: Bytes::NONE,
            answer: Bytes::NONE,
            read: 0,
            then: Then::Listen,
            end: FOREVER,
            tries: Cell::new(0),
            is_ready: false,
            waits: Cell::new(false),
        });
        self.last += 1;
        Ok((self.last, 0))
    }

    fn close(&mut self, owner: u64, endpoint: u64) -> Result<()> {
        self.find(owner, endpoint)?;
        self.connection = None;
        Ok(())
    }

    fn close_all(&mut self, owner: u64) {
        self.connection.take_if(|it| it.owner == owner);
    }

    fn connect(&mut self, owner: u64, endpoint: u64, to: SocketAddrV4) -> Result<()> {
        self.find_mut(owner, endpoint)?.to = Some(to);
        self.go_on();
        Ok(())
    }

    fn write(&mut self, owner: u64, endpoint: u64, data: &[u8]) -> Result<usize> {
        let connection = self.find_mut(owner, endpoint)?;
        connection.check()?;
        connection.is_ready = false;
        let taken = data.len().min(FEW);
        connection.asked.push(&data[..taken]);
        self.go_on();
        Ok(taken)
    }

    fn received(&self, owner: u64, endpoint: u64) -> Result<&[u8]> {
        let connection = self.find(owner, endpoint)?;
        let rest = &connection.answer.get()[connection.read..];
        match connection.then {
            Then::Listen | Then::Stay => {
                let tries = connection.tries.replace(connection.tries.get() + 1);
                let is_over = now() >= connection.end || tries >= TRIES;
                return Err(if is_over {
                    Failure::Reset
                } else {
                    Failure::Again
                });
            }
            Then::Reset if rest.is_empty() => return Err(Failure::Reset),
            _ => connection.check()?,
        }
        Ok(&rest[..rest.len().min(FEW)])
    }

    fn remove(&mut self, owner: u64, endpoint: u64, count: usize) {
        if let Ok(connection) = self.find_mut(owner, endpoint) {
            connection.read += count;
            connection.is_ready = false;
        }
    }

    fn finish(&mut self, _: u64, _: u64) -> Result<()> {
        Err(Failure::Invalid)
    }

    // There are only connections.
    fn send(&mut self, _: u64, _: u64, _: SocketAddrV4, _: &[u8]) -> Result<()> {
        Err(Failure::NotFound)
    }

    fn first(&self, _: u64, _: u64) -> Result<(SocketAddrV4, &[u8])> {
        Err(Failure::NotFound)
    }

    fn remove_first(&mut self, _: u64, _: u64) {}

    fn work(
        &mut self,
        _: u64,
        changed: &mut impl FnMut(Change),
    ) -> core::result::Result<u64, Error> {
        let Some(connection) = &mut self.connection else {
            return Ok(FOREVER);
        };
        if connection.waits.take() {
            connection.is_ready = true;
            changed(Change::One(connection.owner));
        }
        if now() < connection.end {
            return Ok(connection.end);
        }
        changed(Change::One(connection.owner));
        Ok(FOREVER)
    }
}
