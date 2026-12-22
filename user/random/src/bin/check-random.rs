//! Tests whichever random service it was started with.
#![no_std]
#![no_main]

use kest::object::Channel;
use kest::random::{NAME, fill};
use kest::{Error, println, startup};

kest::main!(main);

const ROUNDS: usize = 200;

fn main() -> u64 {
    let service = Channel::from_raw(startup::require(NAME));
    let mut seen = [0; ROUNDS * 3];
    let mut ones = 0;
    for round in 0..ROUNDS {
        // A driver may end at any time. The next one answers as well.
        let mut words = fill(&service);
        while words == Err(Error::Lost) {
            words = fill(&service);
        }
        let words = match words {
            Ok(words) => words,
            Err(error) => {
                println!("random: refused: {error:?}");
                return 1;
            }
        };
        for word in words {
            ones += word.count_ones();
        }
        seen[round * 3..][..3].copy_from_slice(&words);
    }
    seen.sort_unstable();
    if seen.windows(2).any(|pair| pair[0] == pair[1]) {
        println!("random: the same word came twice");
        return 1;
    }
    // Half of all bits, give or take six standard deviations.
    let bits = seen.len() as u32 * 64;
    if ones.abs_diff(bits / 2) > 600 {
        println!("random: {ones} of {bits} bits are set");
        return 1;
    }
    println!("random: {} words, none twice", seen.len());
    0
}
