//! Tests whichever block provider it was started with.
#![no_std]
#![no_main]

use kest::block::{NAME, verify};
use kest::object::Channel;
use kest::{now, println, rights, startup, system};

kest::main!(main);

fn main() -> u64 {
    let service = Channel::from_raw(startup::require(NAME));
    let client = |badge| service.badged(rights::CALL, badge);
    let (Ok(first), Ok(second)) = (client(1), client(2)) else {
        return 1;
    };
    let seed = now();
    let system = Channel::from_raw(startup::require(system::NAME));
    let result = verify(
        [first, second],
        &startup::space(),
        &startup::budget(),
        seed,
        || system::restart(&system, NAME).is_ok(),
    );
    match result {
        Ok(()) => {
            println!("block: every promise held");
            0
        }
        Err(promise) => {
            println!("block: {promise} (seed {seed})");
            1
        }
    }
}
