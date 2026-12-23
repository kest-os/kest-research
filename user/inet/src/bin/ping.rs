//! Asks another machine for an answer and says how long it took:
//! `ping ADDRESS`.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{Endpoint, Failure, Inet, Kind, NAME, Result};
use kest::object::{Channel, Memory};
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

/// Returns how many pings were answered.
fn run(service: Channel, target: Ipv4Addr) -> Result<u32> {
    let (space, budget) = (startup::space(), startup::budget());
    let memory = budget.memory(1)?;
    let mut inet = Inet::new(service, &space, &memory)?;
    let mut endpoint = inet.open(Kind::Echo)?;
    let mut answered = 0;
    for number in 1..=PINGS {
        let start = now();
        let mut missing = true;
        let mut sent = false;
        // Until the next ping is due, late answers can still arrive.
        while now() < start + SECOND && (missing || number < PINGS) {
            match step(&mut inet, endpoint, target, number, start, &mut sent) {
                Ok(None) => {}
                Ok(Some(late)) if late != number || !missing => {
                    println!("{target}: late answer {late}");
                }
                Ok(Some(_)) => {
                    missing = false;
                    answered += 1;
                    let time = (now() - start) / 1000;
                    println!("{target}: answer {number} after {time} us");
                }
                // Another service has taken over. What was on its way is lost.
                Err(Failure::Lost | Failure::NotAttached) => {
                    endpoint = attach_again(&mut inet, &memory)?;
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

fn attach_again(inet: &mut Inet<'_>, memory: &Memory) -> Result<Endpoint> {
    inet.attach(memory)?;
    inet.open(Kind::Echo)
}

/// Send the ping unless that is done, and look for an answer. If there is none,
/// wait until something happens. Returns the number of the ping that was
/// answered.
fn step(
    inet: &mut Inet<'_>,
    endpoint: Endpoint,
    target: Ipv4Addr,
    number: u16,
    start: u64,
    sent: &mut bool,
) -> Result<Option<u16>> {
    if !*sent {
        match inet.send(endpoint, SocketAddrV4::new(target, number), TEXT) {
            Ok(()) => *sent = true,
            Err(Failure::Again) => {}
            Err(failure) => return Err(failure),
        }
    }
    match inet.receive(endpoint, &mut []) {
        Ok((from, _)) => Ok((*from.ip() == target).then_some(from.port())),
        Err(Failure::Again) => inet.wait(start + SECOND).map(|_| None),
        Err(failure) => Err(failure),
    }
}
