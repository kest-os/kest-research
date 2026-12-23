//! The [internet service](kest::inet) on a network card:
//! `inet ADDRESS/PREFIX [ROUTER]`.
//!
//! One loop serves the clients, the frames that arrive and what is due, so
//! nothing here needs a lock. It begins once the random service has answered.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::net::SocketAddrV4;
use kest::inet::{Change, Failure, Kind, Network, Result, serve};
use kest::map::Buffer;
use kest::net;
use kest::object::Channel;
use kest::{Error, FOREVER, now, println, random, startup};
use kest_inet::card::{ARRIVED, Card};
use kest_inet::endpoints::{self, Endpoints};
use kest_inet::host::{Host, Neighbours, Settings};
use kest_inet::secret::Secret;
use kest_inet::streams::Streams;
use kest_inet::wire::{Frame, Hardware, LONGEST, Message};

kest::main!(main);

/// This program's codes when it cannot go on.
const WRONG_ARGUMENTS: u64 = 1;
const NO_CARD: u64 = 2;
const NO_MEMORY: u64 = 3;
const NO_RANDOM_NUMBERS: u64 = 4;

/// Too large for the stack.
struct Large {
    endpoints: Endpoints,
    streams: Streams,
    neighbours: Neighbours,
}

struct Once(UnsafeCell<Large>);
// SAFETY: Only `main` uses it, and only one thread runs `main`, once.
unsafe impl Sync for Once {}

static LARGE: Once = Once(UnsafeCell::new(Large {
    endpoints: Endpoints::EMPTY,
    streams: Streams::EMPTY,
    neighbours: Neighbours::EMPTY,
}));

struct Internet<'a> {
    card: Card<'a>,
    host: Host<'a>,
    endpoints: &'a mut Endpoints,
    streams: &'a mut Streams,
    secret: Secret,
    /// How many ports this service has picked.
    picked: u64,
}

fn main() -> u64 {
    let Some(settings) = settings(startup::arguments()) else {
        println!("inet ADDRESS/PREFIX [ROUTER]");
        return WRONG_ARGUMENTS;
    };
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let (space, budget) = (startup::space(), startup::budget());
    let scratch = budget.memory(1);
    let Ok(scratch) = scratch.and_then(|memory| Buffer::new(&space, memory)) else {
        return NO_MEMORY;
    };
    let Ok(card) = Card::new(&space, &budget, &listen) else {
        return NO_CARD;
    };
    let Ok(description) = card.describe() else {
        return NO_CARD;
    };
    // A port that others can predict makes it easy to forge an answer.
    let random = startup::grant(random::NAME).map(Channel::from_raw);
    let Some(Ok([a, b, _])) = random.map(|random| random::fill(&random)) else {
        return NO_RANDOM_NUMBERS;
    };
    // SAFETY: This is the only reference, because `main` runs once.
    let Large {
        endpoints,
        streams,
        neighbours,
    } = unsafe { &mut *LARGE.0.get() };
    let card_address = Hardware(description.address);
    let Some(host) = Host::new(card_address, settings, neighbours) else {
        return WRONG_ARGUMENTS;
    };
    // An earlier run began earlier and opened less than one in a nanosecond.
    endpoints.count_from(now());
    let mut internet = Internet {
        card,
        host,
        endpoints,
        streams,
        secret: Secret::new([a, b]),
        picked: 0,
    };
    serve(&listen, &scratch, &mut internet) as u64
}

fn settings(arguments: &[u8]) -> Option<Settings> {
    let mut words = core::str::from_utf8(arguments).ok()?.split_whitespace();
    let (address, prefix) = words.next()?.split_once('/')?;
    let settings = Settings {
        address: address.parse().ok()?,
        prefix: prefix.parse().ok()?,
        router: match words.next() {
            Some(word) => Some(word.parse().ok()?),
            None => None,
        },
    };
    (words.next().is_none() && settings.are_usable()).then_some(settings)
}

impl Network for Internet<'_> {
    fn open(&mut self, owner: u64, kind: Kind, port: u16) -> Result<(u64, u16)> {
        let pick = kind != Kind::Echo && port == 0;
        let port = if pick {
            endpoints::pick(self.secret.number(self.picked), |port| match kind {
                Kind::Tcp => self.streams.is_in_use(port),
                _ => self.endpoints.is_in_use(port),
            })?
        } else {
            port
        };
        let endpoint = match kind {
            Kind::Echo => self.endpoints.open(owner, None)?,
            Kind::Udp => self.endpoints.open(owner, Some(port))?,
            Kind::Tcp => {
                let number = self.endpoints.next_number();
                self.streams.open(owner, number, port)?;
                number
            }
        };
        self.picked += u64::from(pick);
        Ok((endpoint, port))
    }

    fn close(&mut self, owner: u64, endpoint: u64) -> Result<()> {
        match self.endpoints.close(owner, endpoint) {
            Err(Failure::NotFound) => self.streams.close(owner, endpoint, now()),
            closed => closed,
        }
    }

    fn close_all(&mut self, owner: u64) {
        self.endpoints.close_all(owner);
        self.streams.close_all(owner, now());
    }

    fn connect(&mut self, owner: u64, endpoint: u64, to: SocketAddrV4) -> Result<()> {
        let stream = self.streams.find_mut(owner, endpoint)?;
        // Nobody has port zero. It stands for having none.
        if to.port() == 0 || !self.host.is_reachable(*to.ip()) {
            return Err(Failure::Unreachable);
        }
        let first = self.secret.first(stream.port(), to, now());
        stream.connect(to, first)
    }

    fn write(&mut self, owner: u64, endpoint: u64, data: &[u8]) -> Result<usize> {
        self.streams.find_mut(owner, endpoint)?.write(data)
    }

    fn received(&self, owner: u64, endpoint: u64) -> Result<&[u8]> {
        self.streams.find(owner, endpoint)?.received()
    }

    fn remove(&mut self, owner: u64, endpoint: u64, count: usize) {
        if let Ok(stream) = self.streams.find_mut(owner, endpoint) {
            stream.remove(count);
        }
    }

    fn finish(&mut self, owner: u64, endpoint: u64) -> Result<()> {
        self.streams.find_mut(owner, endpoint)?.finish()
    }

    fn send(&mut self, owner: u64, endpoint: u64, to: SocketAddrV4, data: &[u8]) -> Result<()> {
        let mut space = [0; _];
        let endpoints = &self.endpoints;
        let message = endpoints.message(owner, endpoint, to.port(), data, &mut space)?;
        let card = &self.card;
        let send = &mut |frame: &Frame| card.send(frame);
        self.host.send(owner, *to.ip(), &message, now(), send)
    }

    fn first(&self, owner: u64, endpoint: u64) -> Result<(SocketAddrV4, &[u8])> {
        self.endpoints.first(owner, endpoint)
    }

    fn remove_first(&mut self, owner: u64, endpoint: u64) {
        self.endpoints.remove_first(owner, endpoint);
    }

    fn work(
        &mut self,
        signals: u64,
        changed: &mut impl FnMut(Change),
    ) -> core::result::Result<u64, Error> {
        if signals & ARRIVED != 0 {
            let mut frame = [0; LONGEST];
            let frame = match self.card.take(&mut frame) {
                // Another program has taken the card, but many depend on this
                // one.
                Err(net::Failure::Replaced) => self.card.take_back().map(|()| None),
                frame => frame,
            };
            let frame = frame.map_err(|_| Error::Gone)?;
            if let Some(frame) = frame {
                self.arrive(frame, changed);
            }
        }
        self.card.want();
        let (host, card, now) = (&mut self.host, &self.card, now());
        let send = &mut |frame: &Frame| card.send(frame);
        host.tick(now, send);
        if host.has_room() {
            self.streams.release();
            changed(Change::Everyone);
        }
        let next = self.streams.work(
            now,
            |owner, to, segment| host.send(owner, to, &Message::Tcp(segment), now, send),
            |owner| changed(Change::One(owner)),
        );
        // Some of that may now wait for a new neighbour.
        let due = [host.tick(now, send), next].into_iter().flatten().min();
        Ok(due.unwrap_or(FOREVER))
    }
}

impl Internet<'_> {
    /// Take a frame, and give what it brings to its endpoint.
    fn arrive(&mut self, frame: &[u8], changed: &mut impl FnMut(Change)) {
        let (card, now) = (&self.card, now());
        let send = &mut |frame: &Frame| card.send(frame);
        let Some(arrived) = self.host.receive(frame, now, send) else {
            return;
        };
        let owner = if let Message::Tcp(segment) = &arrived.message {
            let (owner, answer) = self.streams.arrive(arrived.from, segment, now);
            if let Some(answer) = answer {
                let answer = Message::Tcp(answer);
                self.host.answer(&arrived, &answer, now, send);
            }
            owner
        } else {
            self.endpoints.arrive(arrived.from, &arrived.message)
        };
        if let Some(owner) = owner {
            changed(Change::One(owner));
        }
    }
}
