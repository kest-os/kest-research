//! Asks a name server for the IPv4 addresses of a name: `lookup NAME SERVER`.
#![no_std]
#![no_main]

use kest::inet::{Inet, NAME};
use kest::object::Channel;
use kest::{now, println, startup};
use kest_names::{Failure, lookup};

kest::main!(main);

/// Enough time for `inet` to send again what got lost, in nanoseconds.
const PATIENCE: u64 = 5_000_000_000;

const NO_ADDRESS: u64 = 1;
const CANNOT_RUN: u64 = 2;

fn main() -> u64 {
    let arguments = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let mut words = arguments.split_whitespace();
    let name = words.next();
    let server = words.next().and_then(|word| word.parse().ok());
    let (Some(name), Some(server), None) = (name, server, words.next()) else {
        println!("lookup NAME SERVER");
        return CANNOT_RUN;
    };
    let Some(service) = startup::grant(NAME) else {
        println!("lookup: it needs the network, as in `with inet lookup`");
        return CANNOT_RUN;
    };
    let (space, budget) = (startup::space(), startup::budget());
    let memory = budget.memory(1).map_err(Into::into);
    let service = Channel::from_raw(service);
    let addresses = memory
        .and_then(|memory| Inet::new(service, &space, memory))
        .map_err(Failure::Inet)
        .and_then(|mut inet| lookup(&mut inet, server, name, now() + PATIENCE));
    match addresses {
        Ok(addresses) => {
            for address in addresses.iter() {
                println!("{name}: {address}");
            }
            0
        }
        Err(failure) => {
            println!("lookup: {name}: {failure}");
            match failure {
                Failure::NoSuchName | Failure::NoAddress => NO_ADDRESS,
                _ => CANNOT_RUN,
            }
        }
    }
}
