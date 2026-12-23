//! Ends at the times in its arguments, in seconds since the machine started.
//! It waits for the first time that has not passed yet, so if init always
//! starts it again, it ends once at each of them. Then it waits for ever.
#![no_std]
#![no_main]

use kest::{FOREVER, now, object, startup};

kest::main!(main);

const SECOND: u64 = 1_000_000_000;

fn main() -> u64 {
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let started = now();
    let wait = text
        .split_whitespace()
        .filter_map(|time| time.parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(SECOND))
        .find(|&time| time > started)
        .map_or(FOREVER, |time| time - started);
    let Ok(channel) = startup::budget().channel() else {
        return 1;
    };
    object::sleep(&channel, wait);
    0
}
