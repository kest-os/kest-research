//! Tests that programs can use the file store at the same time.
//!
//! The shell starts this program three times. The first one keeps writing a
//! file of its own and reads back what it wrote. The second one does the same
//! with another file until someone stops it, in the middle of whatever it is
//! doing. The third one tells the first to finish and reports what it found.
//! The first could not do that itself, because it runs in the background, and
//! the shell may print its prompt between two lines.
#![no_std]
#![no_main]

use kest::files::{self, Failure, File, Files, Kind, Result};
use kest::object::{Channel, sleep};
use kest::startup;
use kest::testing::{Outcome, Report, ensure};
use kest::{PAGE, now, println};

kest::main!(main);

const LENGTH: usize = 4 * PAGE as usize;
/// Enough for the two programs to get in each other's way.
const ROUNDS: u64 = 200;
/// The first program finishes when a file with this name exists.
const ENOUGH: &[u8] = b"enough";
/// The first program then leaves a file with this name, which is empty if it
/// found nothing wrong.
const VERDICT: &[u8] = b"verdict";
/// How long the third program waits for the verdict, in nanoseconds.
const PATIENCE: u64 = 5_000_000_000;

const APART: &str = "programs that use the store together keep their data apart";

fn main() -> u64 {
    let space = startup::space();
    let memory = startup::budget().memory(LENGTH as u64 / PAGE).unwrap();
    let service = Channel::from_raw(startup::require(files::NAME));
    let store = Files::new(service, &space, &memory).unwrap();
    match startup::arguments() {
        b"first" => {
            let outcome = first(&store);
            if let Err(reason) = outcome {
                println!("The first program found that {reason}.");
            }
            return u64::from(leave_verdict(&store, outcome).is_err());
        }
        b"second" => {
            // Nothing that this one writes looks like what the first writes.
            let written = (ROUNDS..).try_for_each(|round| {
                if round == 2 * ROUNDS {
                    println!("The second program is busy.");
                }
                write_and_read(&store, b"second", !round).map(|_| ())
            });
            println!("The second program ended by itself: {written:?}");
            return 1;
        }
        _ => {
            let mut report = Report::new("files", 0);
            if report.holds(APART, third(&store)).is_err() {
                return 1;
            }
            report.finish();
        }
    }
    0
}

/// Give the file its name last, so that nobody sees it half written.
fn leave_verdict(store: &Files<'_>, outcome: Outcome) -> Result<()> {
    let (file, _) = store.find(File::ROOT, b"draft", Some(Kind::File))?;
    if outcome.is_err() {
        store.write(file, 0, 1)?;
    }
    store.rename(file, File::ROOT, VERDICT)
}

fn third(store: &Files<'_>) -> Outcome {
    let enough = store.find(File::ROOT, ENOUGH, Some(Kind::File));
    enough.map_err(|_| "a request failed")?;
    let timer = startup::budget().channel().map_err(|_| "no timer")?;
    let end = now() + PATIENCE;
    while now() < end {
        if let Ok((_, facts)) = store.find(File::ROOT, VERDICT, None) {
            return ensure(facts.size == 0, "the first program found a mistake");
        }
        sleep(&timer, PATIENCE / 1000);
    }
    Err("the first program does not finish")
}

fn first(store: &Files<'_>) -> Outcome {
    for round in 0.. {
        let same = write_and_read(store, b"first", round);
        ensure(
            same.map_err(|_| "a request failed")?,
            "the file holds something else",
        )?;
        match store.find(File::ROOT, ENOUGH, None) {
            Err(Failure::NotFound) => {}
            Ok(_) if round >= ROUNDS => break,
            Ok(_) => {}
            Err(_) => return Err("looking for a file failed"),
        }
    }
    Ok(())
}

/// Fill a file with a value. Returns whether it then holds this value.
fn write_and_read(store: &Files<'_>, name: &[u8], value: u64) -> Result<bool> {
    let (file, _) = store.find(File::ROOT, name, Some(Kind::File))?;
    let words = (0..LENGTH).step_by(8);
    for at in words.clone() {
        store.memory.write(at, value);
    }
    store.write(file, 0, LENGTH)?;
    for at in words.clone() {
        store.memory.write(at, 0_u64);
    }
    let length = store.read(file, 0, LENGTH)?;
    let same = words
        .clone()
        .all(|at| store.memory.read::<u64>(at) == value);
    Ok(length == LENGTH && same)
}
