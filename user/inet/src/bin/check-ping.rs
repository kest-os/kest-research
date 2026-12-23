//! Tests `ping` by taking the place of the internet service.
//!
//! It answers the first ping as it should. It ends while it takes the second,
//! so nobody can know whether that was sent. The answers to the third and the
//! fourth are wrong. The scenario compares what `ping` says about each.
#![no_std]
#![no_main]

use core::net::SocketAddrV4;
use kest::inet::{Change, Failure, Kind, Network, Result, serve};
use kest::map::Buffer;
use kest::object::Channel;
use kest::{Error, FOREVER, println, startup};

kest::main!(main);

const ONCE: &str = "no ping is sent twice";

/// The most data in a ping of this test.
const ROOM: usize = 64;

#[derive(Default)]
struct Partner {
    /// The last ping that has arrived, or zero.
    last: u16,
    answer: Option<Answer>,
    /// Who has to hear of the answer.
    news: Option<u64>,
}

struct Answer {
    from: SocketAddrV4,
    data: [u8; ROOM],
    length: usize,
}

fn main() -> u64 {
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let (space, budget) = (startup::space(), startup::budget());
    let scratch = budget.memory(1);
    match scratch.and_then(|memory| Buffer::new(&space, memory)) {
        Ok(scratch) => serve(&listen, &scratch, &mut Partner::default()) as u64,
        Err(error) => error as u64,
    }
}

impl Network for Partner {
    fn open(&mut self, _: u64, _: Kind, _: u16) -> Result<(u64, u16)> {
        Ok((1, 0))
    }

    fn close(&mut self, _: u64, _: u64) -> Result<()> {
        Ok(())
    }

    fn close_all(&mut self, _: u64) {}

    fn send(&mut self, owner: u64, _: u64, to: SocketAddrV4, data: &[u8]) -> Result<()> {
        // The copy of this program that takes over must not see the second one.
        let expected = match self.last {
            0 if to.port() == 1 => 1,
            0 => 3,
            last => last + 1,
        };
        if to.port() != expected {
            println!("check ping: {ONCE}: number {} came again", to.port());
            return Err(Failure::Invalid);
        }
        self.last = expected;
        let mut answer = Answer {
            from: to,
            data: [0; ROOM],
            length: data.len(),
        };
        let copy = answer.data.get_mut(..data.len()).ok_or(Failure::TooLong)?;
        copy.copy_from_slice(data);
        match (expected, copy) {
            (2, _) => kest::exit(Error::Gone as u64),
            // The text is at the end, and the time at the beginning.
            (3, [.., last]) => *last ^= 1,
            (4, [first, ..]) => *first ^= 1,
            _ => {}
        }
        (self.answer, self.news) = (Some(answer), Some(owner));
        Ok(())
    }

    fn first(&self, _: u64, _: u64) -> Result<(SocketAddrV4, &[u8])> {
        let answer = self.answer.as_ref().ok_or(Failure::Again)?;
        Ok((answer.from, &answer.data[..answer.length]))
    }

    fn remove_first(&mut self, _: u64, _: u64) {
        self.answer = None;
    }

    // A ping needs no connection.
    fn connect(&mut self, _: u64, _: u64, _: SocketAddrV4) -> Result<()> {
        Err(Failure::Invalid)
    }

    fn write(&mut self, _: u64, _: u64, _: &[u8]) -> Result<usize> {
        Err(Failure::Invalid)
    }

    fn received(&self, _: u64, _: u64) -> Result<&[u8]> {
        Err(Failure::Invalid)
    }

    fn remove(&mut self, _: u64, _: u64, _: usize) {}

    fn finish(&mut self, _: u64, _: u64) -> Result<()> {
        Err(Failure::Invalid)
    }

    fn work(
        &mut self,
        _: u64,
        changed: &mut impl FnMut(Change),
    ) -> core::result::Result<u64, Error> {
        if let Some(owner) = self.news.take() {
            changed(Change::One(owner));
        }
        Ok(FOREVER)
    }
}
