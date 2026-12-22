//! Prints its arguments.
#![no_std]
#![no_main]

use kest::{println, startup};

kest::main!(main);

fn main() -> u64 {
    match core::str::from_utf8(startup::arguments()) {
        Ok("") | Err(_) => println!("Hello from user space."),
        Ok(text) => println!("Hello, {text}."),
    }
    0
}
