//! Tests that programs can use the file store at the same time.
//!
//! The shell starts this program three times. The first one keeps writing a
//! file of its own and reads back what it wrote. The second one does the same
//! with another file until someone stops it, in the middle of whatever it is
//! doing. The third one tells the first to finish.
#![no_std]
#![no_main]

use kest::files::{self, Failure, File, Files, Kind, Result};
use kest::object::Channel;
use kest::startup;
use kest::testing::{Outcome, Report, ensure};
use kest::{PAGE, println};

kest::main!(main);

const LENGTH: usize = 4 * PAGE as usize;
/// Enough for the two programs to get in each other's way.
const ROUNDS: u64 = 200;
/// The first program finishes when a file with this name exists.
const ENOUGH: &[u8] = b"enough";

const APART: &str = "programs that use the store together keep their data apart";

fn main() -> u64 {
    let space = startup::space();
    let memory = startup::budget().memory(LENGTH as u64 / PAGE).unwrap();
    let service = Channel::from_raw(startup::require(files::NAME));
    let store = Files::new(service, &space, &memory).unwrap();
    match startup::arguments() {
        b"first" => {
            let mut report = Report::new("files", 0);
            let outcome = first(&store);
            // The prompt of the shell may be on the current line.
            println!();
            if report.holds(APART, outcome).is_err() {
                return 1;
            }
            report.finish();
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
            store.find(File::ROOT, ENOUGH, Some(Kind::File)).unwrap();
        }
    }
    0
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
