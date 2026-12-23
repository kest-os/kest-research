//! Tests that programs can share a file store and keep separate project limits.
//!
//! With `full`, `save`, `verify` and `recovered`, the shell gives each job
//! one directory. BusyBox has filled one. The other can still save a file
//! under the same name. Check both directories again after a store restart.
//!
//! # Concurrent writers
//!
//! The shell starts this program three times. The first one keeps writing a
//! file of its own and reads back what it wrote. The second one does the same
//! with another file until someone stops it, in the middle of whatever it is
//! doing. The third one tells the first to finish and reports what it found.
//! The first could not do that itself, because it runs in the background, and
//! the shell may print its prompt between two lines.
//!
//! The store may be replaced meanwhile. The first program then goes on with
//! the next store, and its file must hold what it had when it was last synced.
#![no_std]
#![no_main]

use kest::files::{self, Failure, File, Files, Kind, Result};
use kest::object::{Channel, Memory, sleep};
use kest::startup;
use kest::testing::{Outcome, Report, ensure};
use kest::{PAGE, now, println};

kest::main!(main);

const LENGTH: usize = 4 * PAGE as usize;
/// Enough for the two programs to get in each other's way.
const ROUNDS: u64 = 200;
/// How many rounds come between two syncs.
const SYNCED: u64 = 16;
/// The file that the first program writes.
const FIRST: &[u8] = b"first";
/// The first program finishes when a file with this name exists.
const ENOUGH: &[u8] = b"enough";
/// The first program then leaves a file with this name, which is empty if it
/// found nothing wrong.
const VERDICT: &[u8] = b"verdict";
/// How long the third program waits for the verdict, in nanoseconds.
const PATIENCE: u64 = 5_000_000_000;

const FULL: &str = "a new job cannot spend a full project's allowance again";
const DATA: &[u8] = b"data";
const NATIVE: &[u8] = b"native";

const APART: &str = "programs that use the store together keep their data apart";

struct Worker<'a> {
    store: Files<'a>,
    memory: Memory,
}

fn main() -> u64 {
    let space = startup::space();
    let memory = startup::budget().memory(LENGTH as u64 / PAGE).unwrap();
    let service = Channel::from_raw(startup::require(files::NAME));
    let store = Files::new(service, &space, &memory).unwrap();
    let worker = Worker { store, memory };
    match startup::arguments() {
        b"full" => {
            let mut report = Report::new("files", 0);
            if report.holds(FULL, full(&worker.store)).is_err() {
                return 1;
            }
            report.finish();
        }
        b"recovered" => {
            full(&worker.store).unwrap();
            println!("writer recovered its own data and limits");
        }
        b"save" => {
            let file = worker.store.create_new(File::ROOT, DATA).unwrap();
            worker.store.memory.copy_in(0, NATIVE);
            worker.store.write(file, 0, NATIVE.len()).unwrap();
            worker.store.sync().unwrap();
            check(&worker.store, NATIVE).unwrap();
            println!("native job saved its own data");
            // Stay in the job list until the shell stops us.
            let _ = startup::budget().channel().unwrap().receive(kest::FOREVER);
        }
        b"verify" => {
            check(&worker.store, NATIVE).unwrap();
            println!("native job recovered its own data");
        }
        b"first" => {
            let outcome = worker.first();
            match outcome {
                Ok(0) => {}
                Ok(stores) => println!("The first program went on with {stores} other stores."),
                Err(reason) => println!("The first program found that {reason}."),
            }
            return u64::from(worker.leave_verdict(outcome.is_ok()).is_err());
        }
        b"second" => {
            // Nothing that this one writes looks like what the first writes.
            let written = (0..).try_for_each(|round: u64| {
                if round == ROUNDS {
                    println!("The second program is busy.");
                }
                worker.write_and_read(b"second", !round).map(|_| ())
            });
            println!("The second program ended by itself: {written:?}");
            return 1;
        }
        _ => {
            let mut report = Report::new("files", 0);
            if report.holds(APART, worker.third()).is_err() {
                return 1;
            }
            report.finish();
        }
    }
    0
}

impl Worker<'_> {
    /// Returns how many times the store was replaced.
    fn first(&self) -> Outcome<u64> {
        let mut stores = 0;
        // What the file held at the last sync, and at one that was cut short.
        let mut synced = [None; 2];
        for round in 0.. {
            match self.round(round, &mut synced) {
                Ok(enough) if enough && round >= ROUNDS => break,
                Ok(_) => {}
                Err(Failure::Lost | Failure::NotAttached) => {
                    let attached = self.store.attach(&self.memory);
                    attached.map_err(|_| "the next store cannot be used")?;
                    let found = self.value(FIRST);
                    let found = found.map_err(|_| "the file cannot be read again")?;
                    ensure(synced.contains(&found), "the last sync was lost")?;
                    synced = [found; 2];
                    stores += 1;
                }
                Err(Failure::Invalid) => return Err("the file holds something else"),
                Err(_) => return Err("a request failed"),
            }
        }
        Ok(stores)
    }

    /// Returns whether the third program said that it is enough.
    fn round(&self, round: u64, synced: &mut [Option<u64>; 2]) -> Result<bool> {
        if !self.write_and_read(FIRST, round)? {
            return Err(Failure::Invalid);
        }
        if round.is_multiple_of(SYNCED) {
            synced[1] = Some(round);
            self.store.sync()?;
            synced[0] = Some(round);
        }
        match self.store.find(File::ROOT, ENOUGH, None) {
            Err(Failure::NotFound) => Ok(false),
            found => found.map(|_| true),
        }
    }

    /// Give the file its name last, so that nobody sees it half written.
    fn leave_verdict(&self, good: bool) -> Result<()> {
        let (file, _) = self.store.find(File::ROOT, b"draft", Some(Kind::File))?;
        if !good {
            self.store.write(file, 0, 1)?;
        }
        self.store.rename(file, File::ROOT, VERDICT)
    }

    fn third(&self) -> Outcome {
        let enough = self.store.find(File::ROOT, ENOUGH, Some(Kind::File));
        enough.map_err(|_| "a request failed")?;
        let timer = startup::budget().channel().map_err(|_| "no timer")?;
        let end = now() + PATIENCE;
        while now() < end {
            if let Ok((_, facts)) = self.store.find(File::ROOT, VERDICT, None) {
                return ensure(facts.size == 0, "the first program found a mistake");
            }
            sleep(&timer, PATIENCE / 1000);
        }
        Err("the first program does not finish")
    }

    /// Fill a file with a value. Returns whether it then holds this value.
    fn write_and_read(&self, name: &[u8], value: u64) -> Result<bool> {
        let (file, _) = self.store.find(File::ROOT, name, Some(Kind::File))?;
        for at in (0..LENGTH).step_by(8) {
            self.store.memory.write(at, value);
        }
        self.store.write(file, 0, LENGTH)?;
        self.value(name).map(|found| found == Some(value))
    }

    /// The value that fills a file, or nothing if there is no such file. A
    /// mixture of two counts as [`Failure::Invalid`].
    fn value(&self, name: &[u8]) -> Result<Option<u64>> {
        let file = match self.store.find(File::ROOT, name, None) {
            Err(Failure::NotFound) => return Ok(None),
            found => found?.0,
        };
        for at in (0..LENGTH).step_by(8) {
            self.store.memory.write(at, 0_u64);
        }
        let length = self.store.read(file, 0, LENGTH)?;
        let word = |at| self.store.memory.read::<u64>(at);
        let same = (0..LENGTH).step_by(8).all(|at| word(at) == word(0));
        if length != LENGTH || !same {
            return Err(Failure::Invalid);
        }
        Ok(Some(word(0)))
    }
}

fn check(store: &Files<'_>, expected: &[u8]) -> Outcome<File> {
    let (file, facts) = store
        .find(File::ROOT, DATA, None)
        .map_err(|_| "missing data")?;
    ensure(facts.size == expected.len() as u64, "wrong length")?;
    let mut bytes = [0; 16];
    let read = store
        .read(file, 0, bytes.len())
        .map_err(|_| "read failed")?;
    store.memory.copy_out(0, &mut bytes);
    ensure(bytes.get(..read) == Some(expected), "wrong contents")?;
    ensure(
        store.allowance(b"writer") == Err(Failure::Invalid),
        "a view disclosed project limits",
    )?;
    Ok(file)
}

fn full(store: &Files<'_>) -> Outcome {
    let file = check(store, b"/\n")?;
    ensure(
        store.create_new(File::ROOT, b"more") == Err(Failure::NoSpace),
        "created an extra file",
    )?;
    ensure(
        store.write(file, PAGE, 1) == Err(Failure::NoSpace),
        "wrote into a second block",
    )?;
    ensure(
        store.append(file, PAGE as usize) == Err(Failure::NoSpace),
        "appended into a second block",
    )?;
    ensure(
        store.resize(file, PAGE + 1) == Err(Failure::NoSpace),
        "grew into a second block",
    )?;
    check(store, b"/\n")?;
    Ok(())
}
