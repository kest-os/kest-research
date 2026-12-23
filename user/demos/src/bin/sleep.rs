//! Waits for as many seconds as its argument says.
#![no_std]
#![no_main]

use kest::{object, startup};

kest::main!(main);

const SECOND: u64 = 1_000_000_000;

fn main() -> u64 {
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let seconds: u64 = text.trim().parse().unwrap_or(0);
    let Ok(channel) = startup::budget().channel() else {
        return 1;
    };
    object::sleep(&channel, seconds.saturating_mul(SECOND));
    0
}
