//! Leaves answers to pings behind that nobody has read.
//!
//! It sends what `ping` sends, except that the pings say that they began at
//! boot, and ends without looking at the answers. The driver keeps them, and
//! the next program gets them. A `ping` that finds them must not take them for
//! answers to its own.
#![no_std]
#![no_main]

use core::net::Ipv4Addr;
use kest::object::{Message, sleep};
use kest::{FOREVER, now, startup};
use kest_inet::card::Card;
use kest_inet::host::{Host, Settings};
use kest_inet::wire::{Echo, Hardware, LONGEST};

kest::main!(main);

const ROUTER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);

fn main() -> u64 {
    let (space, budget) = (startup::space(), startup::budget());
    let events = budget.channel().unwrap();
    let mut card = Card::new(&space, &budget, &events).unwrap();
    let hardware = Hardware(card.describe().unwrap().address);
    let settings = Settings {
        address: Ipv4Addr::new(10, 0, 2, 15),
        prefix: 24,
        router: None,
    };
    let mut host = Host::new(hardware, settings).unwrap();
    let ping = |host: &mut Host, card: &Card, number| {
        let mut data = [0; 8 + 28];
        data[8..].copy_from_slice(b"Is anybody there? Kest asks.");
        let echo = Echo {
            answer: false,
            sender: 0,
            number,
            data: &data,
        };
        let sent = host.send_echo(ROUTER, &echo, now(), &mut |frame| card.send(frame));
        sent.unwrap();
    };
    // One ping first, so that the router's card is known.
    ping(&mut host, &card, 0);
    let mut bytes = [0; LONGEST];
    loop {
        card.want();
        while !matches!(events.receive(FOREVER), Ok(Message::Signal(_))) {}
        let frame = card.take(&mut bytes).unwrap().unwrap();
        let answer = host.receive(frame, now(), &mut |frame| card.send(frame));
        if answer.is_some_and(|answer| answer.echo.number == 0) {
            break;
        }
    }
    for number in 1..=4 {
        ping(&mut host, &card, number);
    }
    sleep(&budget.channel().unwrap(), 100_000_000);
    0
}
