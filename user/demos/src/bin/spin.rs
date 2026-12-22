//! Uses the CPU until someone stops it.
#![no_std]
#![no_main]

use kest::println;

kest::main!(main);

fn main() -> u64 {
    println!("Spinning. Press Ctrl-C.");
    loop {
        core::hint::spin_loop();
    }
}
