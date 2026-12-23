//! Asks another machine for an answer and says how long it took:
//! `ping ADDRESS`.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{Endpoint, Failure, Inet, Kind, NAME, Result};
use kest::object::Channel;
use kest::{now, println, startup};

kest::main!(main);

const PINGS: u16 = 4;
/// Pings begin this far apart, in nanoseconds. An answer that takes longer
/// does not count.
const SECOND: u64 = 1_000_000_000;
const TEXT: &[u8] = b"Is anybody there? Kest asks.";

const NO_ANSWER: u64 = 1;
const CANNOT_RUN: u64 = 2;

fn main() -> u64 {
    let target = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let Ok(target) = target.trim().parse() else {
        println!("ping ADDRESS");
        return CANNOT_RUN;
    };
    let Some(service) = startup::grant(NAME) else {
        println!("ping: it needs the network, as in `with inet ping`");
        return CANNOT_RUN;
    };
    match run(Channel::from_raw(service), target) {
        Ok(0) => NO_ANSWER,
        Ok(_) => 0,
        Err(Failure::Unreachable) => {
            println!("ping: no way leads to {target}");
            CANNOT_RUN
        }
        Err(failure) => {
            println!("ping: the network does not work: {failure:?}");
            CANNOT_RUN
        }
    }
}

struct Ping<'a> {
    inet: Inet<'a>,
    endpoint: Endpoint,
    target: Ipv4Addr,
    /// Counts the pings, and when this one began.
    number: u16,
    start: u64,
    is_sent: bool,
    /// How many were sent.
    sent: u32,
}

/// Returns how many pings were answered.
fn run(service: Channel, target: Ipv4Addr) -> Result<u32> {
    let (space, budget) = (startup::space(), startup::budget());
    let inet = Inet::new(service, &space, budget.memory(1)?)?;
    let mut ping = Ping {
        endpoint: inet.open(Kind::Echo)?,
        inet,
        target,
        number: 0,
        start: 0,
        is_sent: false,
        sent: 0,
    };
    let mut answered = 0;
    while ping.number < PINGS {
        ping.number += 1;
        ping.start = now();
        ping.is_sent = false;
        let number = ping.number;
        let mut missing = true;
        // Until the next ping is due, late answers can still arrive.
        while now() < ping.start + SECOND && (missing || number < PINGS) {
            match ping.step() {
                Ok(None) => {}
                Ok(Some((_, Some(time)))) if missing && time < SECOND => {
                    missing = false;
                    answered += 1;
                    println!("{target}: answer {number} after {} us", time / 1000);
                }
                Ok(Some((late, _))) => println!("{target}: late answer {late}"),
                // Another service has taken over.
                Err(Failure::Lost | Failure::NotAttached) => {
                    ping.inet.attach_again()?;
                    ping.endpoint = ping.inet.open(Kind::Echo)?;
                }
                Err(failure) => return Err(failure),
            }
        }
        if missing {
            println!("{target}: no answer {number}");
        }
    }
    println!("{target}: {} sent, {answered} answered", ping.sent);
    Ok(answered)
}

impl Ping<'_> {
    /// Send the ping unless that is done, and look for an answer. If there is
    /// none, wait until something happens. Returns the number of the ping that
    /// was answered and, if that is this one, how long it took.
    fn step(&mut self) -> Result<Option<(u16, Option<u64>)>> {
        const TIME: usize = size_of::<u64>();
        let mut data = [0; TIME + TEXT.len()];
        if !self.is_sent {
            data[..TIME].copy_from_slice(&self.start.to_le_bytes());
            data[TIME..].copy_from_slice(TEXT);
            let to = SocketAddrV4::new(self.target, self.number);
            match self.inet.send(self.endpoint, to, &data) {
                Err(Failure::Again) => {}
                // If the service was lost, nobody knows whether it has sent
                // this one. Another try could send it twice.
                result => {
                    self.is_sent = matches!(result, Ok(()) | Err(Failure::Lost));
                    self.sent += u32::from(self.is_sent);
                    result?;
                }
            }
        }
        let (from, length) = match self.inet.receive(self.endpoint, &mut data) {
            Err(Failure::Again) => return self.inet.wait(self.start + SECOND).map(|_| None),
            received => received?,
        };
        let (start, text) = data.split_at(TIME);
        if *from.ip() != self.target || length != data.len() || text != TEXT {
            return Ok(None);
        }
        let same = from.port() == self.number && start == self.start.to_le_bytes();
        Ok(Some((from.port(), same.then(|| now() - self.start))))
    }
}
