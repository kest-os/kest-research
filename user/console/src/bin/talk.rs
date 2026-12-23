//! Two copies print at the same time, to show that lines stay whole. Either
//! one is a service that begins when the other calls it, or the shell starts
//! both, each with its name as the argument.
#![no_std]
#![no_main]

use kest::object::{Channel, Message};
use kest::{FOREVER, println, startup};

kest::main!(main);

const LINES: u32 = 30;

fn talk(name: &str) {
    for line in 1..=LINES {
        println!("{name} says line {line} of {LINES}, all in one piece");
    }
}

fn main() -> u64 {
    if let Some(listen) = startup::grant(startup::LISTEN) {
        let listen = Channel::from_raw(listen);
        while let Ok(Message::Call { token, .. }) = listen.receive(FOREVER) {
            let _ = token.reply([0; 4]);
            talk("the service");
        }
        return 1;
    }
    let Some(other) = startup::grant("talk").map(Channel::from_raw) else {
        talk(core::str::from_utf8(startup::arguments()).unwrap_or(""));
        return 0;
    };
    let begun = other.call([0; 4]);
    talk("the program");
    // It answers again once it has said everything.
    u64::from(begun.and_then(|_| other.call([0; 4])).is_err())
}
