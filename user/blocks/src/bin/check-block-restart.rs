//! Tests what a block provider promises about its own end.
//!
//! Start it with a provider that ends in the middle of its work now and
//! then. After each lost request it attaches its memory to the next provider
//! and checks what the last one left behind.
#![no_std]
#![no_main]

use core::ops::RangeInclusive;
use kest::block::{Block, Failure, NAME, SECTOR};
use kest::object::Channel;
use kest::{PAGE, println, startup};

kest::main!(main);

const ROUNDS: u32 = 40;
const SECTORS: usize = 64;
const BYTES: usize = SECTORS * SECTOR;

/// Why a round did not finish.
enum Stop {
    /// The provider ended. The next one can go on.
    Lost,
    Broken(&'static str),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Lost => Self::Lost,
            _ => Self::Broken("a request failed"),
        }
    }
}

fn main() -> u64 {
    match run() {
        Ok(lost) => {
            println!("block: {ROUNDS} rounds survived {lost} lost requests");
            0
        }
        Err(reason) => {
            println!("block: {reason}");
            1
        }
    }
}

fn run() -> Result<u32, &'static str> {
    let service = Channel::from_raw(startup::require(NAME));
    let space = startup::space();
    let memory = startup::budget().memory(BYTES as u64 / PAGE);
    let memory = memory.map_err(|_| "no memory for the test")?;
    let block = Block::new(service, &space, &memory).map_err(|_| "attaching memory failed")?;
    let mut bytes = [0; BYTES];
    let mut lost = 0;
    for round in 1..=ROUNDS {
        // The oldest round whose sectors may still be there.
        let mut oldest = round - 1;
        while let Err(stop) = attempt(&block, &mut bytes, round, &mut oldest, lost) {
            match stop {
                Stop::Lost => lost += 1,
                Stop::Broken(reason) => return Err(reason),
            }
            block
                .attach(&memory)
                .map_err(|_| "attaching again failed")?;
        }
    }
    Ok(lost)
}

/// Check what is there, replace it and flush.
fn attempt(
    block: &Block<'_>,
    bytes: &mut [u8; BYTES],
    round: u32,
    oldest: &mut u32,
    lost: u32,
) -> Result<(), Stop> {
    // Providers that all end after the same number of requests should not all
    // end at the same step.
    for _ in 0..lost {
        block.read(0, &mut bytes[..SECTOR])?;
    }
    // Nothing is known about the sectors before the first round.
    if *oldest > 0 {
        block.read(0, bytes)?;
        if !holds(bytes, *oldest..=round) {
            return Err(Stop::Broken("the end of a provider damaged a sector"));
        }
    }
    for (place, word) in bytes.as_chunks_mut().0.iter_mut().enumerate() {
        *word = pattern(round, place);
    }
    block.write(0, bytes)?;
    block.flush()?;
    *oldest = round;
    block.read(0, bytes)?;
    if !holds(bytes, round..=round) {
        return Err(Stop::Broken("a read did not return the last write"));
    }
    Ok(())
}

/// The word at `place`, which names the round that wrote it.
fn pattern(round: u32, place: usize) -> [u8; 8] {
    (u64::from(round) << 32 | place as u64).to_le_bytes()
}

/// Whether each sector was written as a whole by one of `rounds`.
fn holds(bytes: &[u8; BYTES], rounds: RangeInclusive<u32>) -> bool {
    const WORDS: usize = SECTOR / 8;
    let (words, _) = bytes.as_chunks();
    words.chunks(WORDS).enumerate().all(|(sector, words)| {
        rounds.clone().any(|round| {
            let mut words = words.iter().zip(sector * WORDS..);
            words.all(|(word, place)| *word == pattern(round, place))
        })
    })
}
