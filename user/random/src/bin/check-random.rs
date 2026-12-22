//! Tests whichever random service it was started with.
//!
//! Nobody can test that bytes are unpredictable. This finds bytes that come
//! twice, also from two providers, and bytes that are far from evenly mixed.
#![no_std]
#![no_main]

use kest::object::Channel;
use kest::random::{FILL, NAME, fill};
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{Error, println, startup, system};

kest::main!(main);

const ROUNDS: usize = 200;
const WORDS: usize = ROUNDS * 3;

const FRESH: &str = "no word is handed out twice";
const MIXED: &str = "half of all bits are set";
const REFUSED: &str = "an unknown request is refused";
const OTHERS: &str = "the next provider starts afresh";

fn main() -> u64 {
    let service = startup::channel(NAME);
    if let Err(error) = ask(&service) {
        println!("random: refused: {error:?}");
        return 1;
    }
    let mut report = Report::new("random", 0);
    match run(&service, &mut report) {
        Ok(()) => {
            report.finish();
            0
        }
        Err(Broken) => 1,
    }
}

fn run(service: &Channel, report: &mut Report) -> Result<(), Broken> {
    let mut words = [0; 2 * WORDS];
    let (first, second) = words.split_at_mut(WORDS);
    report.holds(FRESH, collect(service, first).and_then(|()| differ(first)))?;
    report.holds(MIXED, mixed(first))?;
    report.holds(REFUSED, unknown(service))?;
    // One that makes up its bytes from a fixed start would repeat them.
    let restarted = system::restart(&startup::channel(system::NAME), NAME);
    let restarted = restarted.map_err(|_| "it could not be restarted");
    let again = restarted.and_then(|()| collect(service, second));
    report.holds(OTHERS, again.and_then(|()| differ(&mut words)))
}

/// A driver may end at any time. The next one answers as well.
fn ask(service: &Channel) -> kest::Result<[u64; 3]> {
    loop {
        let words = fill(service);
        if words != Err(Error::Lost) {
            return words;
        }
    }
}

fn collect(service: &Channel, words: &mut [u64]) -> Outcome {
    for place in words.as_chunks_mut::<3>().0 {
        *place = ask(service).map_err(|_| "a request was refused")?;
    }
    Ok(())
}

fn differ(words: &mut [u64]) -> Outcome {
    words.sort_unstable();
    let twice = words.windows(2).any(|pair| pair[0] == pair[1]);
    ensure(!twice, "a word came twice")
}

fn mixed(words: &[u64]) -> Outcome {
    let ones: u32 = words.iter().map(|word| word.count_ones()).sum();
    // Six standard deviations.
    let bits = words.len() as u32 * 64;
    ensure(ones.abs_diff(bits / 2) <= 600, "they are not")
}

fn unknown(service: &Channel) -> Outcome {
    loop {
        let answer = service.call([FILL + 1, 0, 0, 0]);
        if answer != Err(Error::Lost) {
            let refused = answer == Ok([Error::UnknownCall as u64, 0, 0, 0]);
            return ensure(refused, "it was answered");
        }
    }
}
