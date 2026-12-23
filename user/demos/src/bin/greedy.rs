//! Allocate memory in smaller and smaller chunks until even one page fails.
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
                // Keep every allocation until the shell destroys this budget.
                memory.into_raw();
            }
            Err(_) => size /= 2,
        }
    }
    println!("greedy: allocated {pages} pages");
    0
}
