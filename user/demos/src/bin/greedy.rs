//! Takes memory until its budget runs out.
#![no_std]
#![no_main]

use kest::{println, startup};

kest::main!(main);

fn main() -> u64 {
    let budget = startup::budget();
    let mut pages = 0;
    let mut size = 1024;
    while size > 0 {
        match budget.memory(size) {
            Ok(memory) => {
                pages += size;
                // Keep it without a wrapper that would close it.
                memory.into_raw();
            }
            Err(_) => size /= 2,
        }
    }
    println!("Got {pages} pages. Everyone else still has theirs.");
    0
}
