//! Tests that the internet service keeps its network card.
//!
//! This program takes the card for itself, more often than init would restart a
//! service that ends because of it.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{self, Inet, Kind};
use kest::net::{self, Failure, HEADER, Net};
use kest::object::Channel;
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{now, startup};

kest::main!(main);

const ROUTER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const ROUNDS: u16 = 20;
/// Longer than any answer from the router takes, in nanoseconds.
const PATIENCE: u64 = 5_000_000_000;

const KEPT: &str = "the service takes its card back";

fn main() -> u64 {
    let mut report = Report::new("takeover", 0);
    if let Err(Broken) = report.holds(KEPT, kept()) {
        return 1;
    }
    report.finish();
    0
}

fn kept() -> Outcome {
    let failed = |_| "the test cannot run";
    let (space, budget) = (startup::space(), startup::budget());
    let [own, lent] = [budget.memory(1), budget.memory(1)];
    let (own, lent) = (own.map_err(failed)?, lent.map_err(failed)?);
    let service = Channel::from_raw(startup::require(inet::NAME));
    let mut inet = Inet::new(service, &space, &own).map_err(|_| "no service")?;
    let before = inet.attachment();
    let endpoint = inet.open(Kind::Echo).map_err(|_| "no endpoint")?;
    let card = Channel::from_raw(startup::require(net::NAME));
    let card = Net::new(card, &space, &lent).map_err(|_| "no card")?;
    for number in 1..=ROUNDS {
        card.attach(&lent).map_err(|_| "the card cannot be taken")?;
        // Whatever was on its way is lost, so ask until an answer comes.
        let end = now() + PATIENCE;
        loop {
            let _ = inet.send(endpoint, SocketAddrV4::new(ROUTER, number), &[]);
            let _ = inet.wait(now() + PATIENCE / 100);
            let answer = inet.receive(endpoint, &mut []);
            if answer.is_ok_and(|(from, _)| from.port() == number) {
                break;
            }
            ensure(now() < end, "the service has lost its card")?;
        }
        let refused = card.send(0, HEADER) == Err(Failure::Replaced);
        ensure(refused, "two programs use the card")?;
    }
    ensure(inet.attachment() == before, "the service was restarted")
}
