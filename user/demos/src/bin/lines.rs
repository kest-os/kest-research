//! Counts the lines, words and bytes of the file it is given.
#![no_std]
#![no_main]

use kest::map::Mapping;
use kest::object::Memory;
use kest::{println, startup};

kest::main!(main);

fn main() -> u64 {
    let Some(input) = startup::grant("input") else {
        println!("Usage: lines < FILE");
        return 2;
    };
    let space = startup::space();
    let Ok(input) = Mapping::new(&space, &Memory::from_raw(input), false) else {
        return 1;
    };
    let length = (input.read::<u64>(0) as usize).min(input.len() - 8);
    let (mut lines, mut words, mut inside) = (0, 0, false);
    for index in 0..length {
        let byte: u8 = input.read(8 + index);
        lines += u64::from(byte == b'\n');
        let space = byte.is_ascii_whitespace() || byte == 0x0b;
        words += u64::from(inside && space);
        inside = !space;
    }
    println!("{lines} {} {length}", words + u64::from(inside));
    0
}
