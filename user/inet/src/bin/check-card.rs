//! Tests that a program gives way when its driver was replaced and another
//! program has taken the network card meanwhile.
#![no_std]
#![no_main]

use kest::net::{Failure, HEADER, NAME, Net};
use kest::object::{Channel, Message, Space};
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{FOREVER, rights, startup, system};
use kest_inet::card::Card;
use kest_inet::wire::LONGEST;

kest::main!(main);

const GIVES_WAY: &str = "a program that lost its driver does not push out another";

fn main() -> u64 {
    let mut report = Report::new("card", 0);
    if let Err(Broken) = report.holds(GIVES_WAY, gives_way(&startup::space())) {
        return 1;
    }
    report.finish();
    0
}

fn gives_way(space: &Space) -> Outcome {
    let failed = |_| "the test cannot run";
    let budget = startup::budget();
    let events = budget.channel().map_err(failed)?;
    let service = startup::channel(NAME);
    let mut card = Card::new(space, &budget, &events).map_err(|_| "no card")?;
    card.want();
    // The receive that waits fails, but this program has not looked yet.
    system::restart(&startup::channel(system::NAME), NAME).map_err(failed)?;
    while !matches!(events.receive(FOREVER).map_err(failed)?, Message::Signal(_)) {}

    let other: Channel = service.badged(rights::CALL, 1).map_err(failed)?;
    let memory = budget.memory(1).map_err(failed)?;
    let other = Net::new(other, space, &memory).map_err(|_| "attaching failed")?;
    let lost = card.take(&mut [0; LONGEST]).err();
    ensure(lost == Some(Failure::Replaced), "it was not told")?;
    let sent = other.send(0, HEADER);
    ensure(sent == Ok(()), "the other one cannot send")
}
