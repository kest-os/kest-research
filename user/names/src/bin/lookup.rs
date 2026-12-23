//! Print the IPv4 addresses a DNS server returns for a host.
#![no_std]
#![no_main]

use kest::inet::{Inet, NAME};
use kest::object::Channel;
use kest::{now, println, startup};
use kest_names::{Failure, lookup};

kest::main!(main);

/// Allow five seconds for the query, including TCP retries.
const PATIENCE: u64 = 5_000_000_000;

const NO_ADDRESS: u64 = 1;
const CANNOT_RUN: u64 = 2;

fn main() -> u64 {
    let arguments = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let mut words = arguments.split_whitespace();
    let (Some(name), Some(server), None) = (words.next(), words.next(), words.next()) else {
        println!("usage: with inet lookup NAME DNS_IP");
        return CANNOT_RUN;
    };
    let Ok(server) = server.parse() else {
        println!("lookup: expected an IPv4 address for the DNS server, got '{server}'");
        return CANNOT_RUN;
    };
    let Some(service) = startup::grant(NAME) else {
        println!("lookup: no network access. Try `with inet lookup {name} {server}`");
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
