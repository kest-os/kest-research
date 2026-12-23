//! The [internet service](kest::inet) on a network card:
//! `inet ADDRESS/PREFIX [ROUTER]`.
//!
//! One loop serves the clients, the frames that arrive and what is due, so
//! nothing here needs a lock.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::net::SocketAddrV4;
use kest::inet::{Change, Kind, Network, Result, serve};
use kest::map::Buffer;
use kest::net::Failure;
use kest::object::Channel;
use kest::{Error, FOREVER, now, println, startup};
use kest_inet::card::{ARRIVED, Card};
use kest_inet::endpoints::Endpoints;
use kest_inet::host::{Host, Neighbours, Settings};
use kest_inet::wire::{Echo, Frame, Hardware, LONGEST};

kest::main!(main);

/// This program's codes when it cannot go on.
const WRONG_ARGUMENTS: u64 = 1;
const NO_CARD: u64 = 2;
const NO_MEMORY: u64 = 3;

/// Too large for the stack.
struct Large {
    endpoints: Endpoints,
    neighbours: Neighbours,
}

struct Once(UnsafeCell<Large>);
// SAFETY: Only `main` uses it, and only one thread runs `main`, once.
unsafe impl Sync for Once {}

static LARGE: Once = Once(UnsafeCell::new(Large {
    endpoints: Endpoints::EMPTY,
    neighbours: Neighbours::EMPTY,
}));

struct Internet<'a> {
    card: Card<'a>,
    host: Host<'a>,
    endpoints: &'a mut Endpoints,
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
    // SAFETY: This is the only reference, because `main` runs once.
    let Large {
        endpoints,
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
    fn open(&mut self, owner: usize, kind: Kind) -> Result<u64> {
        match kind {
            Kind::Echo => self.endpoints.open(owner),
        }
    }

    fn close(&mut self, owner: usize, endpoint: u64) -> Result<()> {
        self.endpoints.close(owner, endpoint)
    }

    fn close_all(&mut self, owner: usize) {
        self.endpoints.close_all(owner);
    }

    fn send(&mut self, owner: usize, endpoint: u64, to: SocketAddrV4, data: &[u8]) -> Result<()> {
        let mut carried = [0; _];
        let echo = Echo {
            answer: false,
            // Only the number of the endpoint in the data counts.
            sender: endpoint as u16,
            number: to.port(),
            data: self.endpoints.carry(owner, endpoint, data, &mut carried)?,
        };
        let card = &self.card;
        let send = &mut |frame: &Frame| card.send(frame);
        self.host.send_echo(owner, *to.ip(), &echo, now(), send)
    }

    fn first(&self, owner: usize, endpoint: u64) -> Result<(SocketAddrV4, &[u8])> {
        self.endpoints.first(owner, endpoint)
    }

    fn remove_first(&mut self, owner: usize, endpoint: u64) {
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
                Err(Failure::Replaced) => self.card.take_back().map(|()| None),
                frame => frame,
            };
            let frame = frame.map_err(|_| Error::Gone)?;
            let card = &self.card;
            let answer = frame.and_then(|frame| {
                self.host
                    .receive(frame, now(), &mut |frame| card.send(frame))
            });
            if let Some(owner) = answer.and_then(|answer| self.endpoints.arrive(&answer)) {
                changed(Change::One(owner));
            }
        }
        self.card.want();
        let card = &self.card;
        let due = self.host.tick(now(), &mut |frame| card.send(frame));
        if self.host.has_room() {
            changed(Change::Everyone);
        }
        Ok(due.unwrap_or(FOREVER))
    }
}
