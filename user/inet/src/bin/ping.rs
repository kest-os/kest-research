//! Asks another machine for an answer and says how long it took:
//! `ping TARGET ADDRESS/PREFIX [ROUTER]`.
//!
//! No service gives out addresses yet, so this program uses the network card
//! alone and has to be told which address it may use.
#![no_std]
#![no_main]

use core::net::Ipv4Addr;
use kest::net::{Failure, NAME};
use kest::object::Message;
use kest::{now, println, startup};
use kest_inet::card::Card;
use kest_inet::host::{Host, Settings};
use kest_inet::wire::{Echo, Hardware, LONGEST};

kest::main!(main);

const PINGS: u16 = 4;
/// Pings begin this far apart, in nanoseconds. An answer that takes longer
/// does not count.
const SECOND: u64 = 1_000_000_000;
const TEXT: &[u8; 28] = b"Is anybody there? Kest asks.";

const NO_ANSWER: u64 = 1;
const CANNOT_RUN: u64 = 2;

fn main() -> u64 {
    let Some((target, settings)) = request(startup::arguments()) else {
        println!("ping TARGET ADDRESS/PREFIX [ROUTER]");
        return CANNOT_RUN;
    };
    match run(target, settings) {
        Ok(0) => NO_ANSWER,
        Ok(_) => 0,
        Err(reason) => {
            println!("ping: {reason}");
            CANNOT_RUN
        }
    }
}

/// What the arguments say: whom to ask, and the place of this host.
fn request(arguments: &[u8]) -> Option<(Ipv4Addr, Settings)> {
    let mut words = core::str::from_utf8(arguments).ok()?.split_whitespace();
    let target = words.next()?.parse().ok()?;
    let (address, prefix) = words.next()?.split_once('/')?;
    let router = match words.next() {
        Some(word) => Some(word.parse().ok()?),
        None => None,
    };
    let settings = Settings {
        address: address.parse().ok()?,
        prefix: prefix.parse().ok()?,
        router,
    };
    words.next().is_none().then_some((target, settings))
}

/// Returns how many pings were answered.
fn run(target: Ipv4Addr, settings: Settings) -> Result<u32, &'static str> {
    // Look for mistakes first, because taking the card stops whoever uses it.
    if !settings.are_usable() {
        return Err("no host can have this address or router");
    }
    let no_way = "no way leads to this address";
    settings.next_hop(target).ok_or(no_way)?;
    if startup::grant(NAME).is_none() {
        return Err("it needs the network card, as in `with net ping`");
    }

    let (space, budget) = (startup::space(), startup::budget());
    let events = budget.channel().map_err(|_| "no memory")?;
    let no_card = |failure| match failure {
        Failure::Replaced => "another program uses the network card",
        _ => "the network card does not work",
    };
    let mut card = Card::new(&space, &budget, &events).map_err(no_card)?;
    let hardware = Hardware(card.describe().map_err(no_card)?.address);
    let mut host = Host::new(hardware, settings).ok_or(no_way)?;
    let mut frame = [0; LONGEST];
    let mut answered = 0;
    for number in 1..=PINGS {
        let start = now();
        // The time tells the answer from those to earlier pings, which can
        // still arrive.
        let mut data = [0; 8 + TEXT.len()];
        data[..8].copy_from_slice(&start.to_le_bytes());
        data[8..].copy_from_slice(TEXT);
        let ping = Echo {
            answer: false,
            sender: 0,
            number,
            data: &data,
        };
        let sent = host.send_echo(target, &ping, start, &mut |frame| card.send(frame));
        sent.map_err(|_| no_way)?;
        let mut missing = true;
        // Until the next ping is due, this also answers those of others.
        while now() < start + SECOND && (missing || number < PINGS) {
            card.want();
            let due = host.tick(now(), &mut |frame| card.send(frame));
            let due = due.unwrap_or(u64::MAX).min(start + SECOND);
            let Ok(Message::Signal(_)) = events.receive(due) else {
                continue;
            };
            let Some(frame) = card.take(&mut frame).map_err(no_card)? else {
                continue;
            };
            let answer = host.receive(frame, now(), &mut |frame| card.send(frame));
            let Some(answer) = answer.filter(|answer| answer.from == target) else {
                continue;
            };
            let expected = Echo {
                answer: true,
                ..ping
            };
            let time = now() - start;
            if missing && answer.echo == expected && time < SECOND {
                missing = false;
                answered += 1;
                println!("{target}: answer {number} after {} us", time / 1000);
            } else {
                println!("{target}: late answer {}", answer.echo.number);
            }
        }
        if missing {
            println!("{target}: no answer {number}");
        }
    }
    Ok(answered)
}
