//! Send four echo requests and report each round-trip time.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{Endpoint, Failure, Inet, NAME, Result};
use kest::object::Channel;
use kest::{now, println, startup};

kest::main!(main);

const PINGS: u16 = 4;
/// Send one request per second. Only replies within that second count.
const SECOND: u64 = 1_000_000_000;
const TEXT: &[u8] = b"Is anybody there? Kest asks.";

const NO_ANSWER: u64 = 1;
const CANNOT_RUN: u64 = 2;

fn main() -> u64 {
    let target = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let Ok(target) = target.trim().parse() else {
        if target.trim().is_empty() {
            println!("usage: with inet ping IPV4");
        } else {
            println!("ping: expected an IPv4 address, got '{target}'");
        }
        return CANNOT_RUN;
    };
    let Some(service) = startup::grant(NAME) else {
        println!("ping: no network access. Try `with inet ping {target}`");
        return CANNOT_RUN;
    };
    match run(Channel::from_raw(service), target) {
        Ok(0) => NO_ANSWER,
        Ok(_) => 0,
        Err(Failure::Unreachable) => {
            println!("ping: cannot reach {target}");
            CANNOT_RUN
        }
        Err(failure) => {
            println!("ping: cannot ping {target} ({failure})");
            CANNOT_RUN
        }
    }
}

struct Ping<'a> {
    inet: Inet<'a>,
    endpoint: Endpoint,
    target: Ipv4Addr,
    number: u16,
    start: u64,
    is_sent: bool,
}

/// Returns how many pings were answered.
fn run(service: Channel, target: Ipv4Addr) -> Result<u32> {
    let (space, budget) = (startup::space(), startup::budget());
    let inet = Inet::new(service, &space, budget.memory(1)?)?;
    let mut ping = Ping {
        endpoint: inet.open_echo()?,
        inet,
        target,
        number: 0,
        start: 0,
        is_sent: false,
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
                    ping.endpoint = ping.inet.open_echo()?;
                }
                Err(failure) => return Err(failure),
            }
        }
        if missing {
            println!("{target}: no answer {number}");
        }
    }
    Ok(answered)
}

impl Ping<'_> {
    /// Send at most once, then wait for a reply or the deadline. A late reply
    /// carries its sequence number but no time for the current request.
    fn step(&mut self) -> Result<Option<(u16, Option<u64>)>> {
        const TIME: usize = size_of::<u64>();
        let mut data = [0; TIME + TEXT.len()];
        if !self.is_sent {
            data[..TIME].copy_from_slice(&self.start.to_le_bytes());
            data[TIME..].copy_from_slice(TEXT);
            let to = SocketAddrV4::new(self.target, self.number);
            match self.inet.send(self.endpoint, to, &data) {
                Err(Failure::Again) => {}
                // The service may have sent the request before it stopped.
                // Retrying on `Lost` could send a duplicate.
                result => {
                    self.is_sent = matches!(result, Ok(()) | Err(Failure::Lost));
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
