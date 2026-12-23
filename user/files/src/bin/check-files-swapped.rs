//! Tests that a program limited to one directory cannot leave it when the
//! file store is replaced at the worst moment.
//!
//! `within` looks up its directory and then attaches its client's memory. If
//! another store takes over in between, the number of the directory can name
//! another one there. One copy of this program plays a store that does this:
//! it claims to be a new one each time someone attaches memory. The other copy
//! is the client.
#![no_std]
#![no_main]

use kest::files::{self, ATTACH, DESCRIBE, FIND, Failure, Kind};
use kest::object::{Channel, Message};
use kest::startup::{self, LISTEN};
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{Error, FOREVER};

kest::main!(main);

const SWAPPED: &str = "a directory of one store is never used in the next";

fn main() -> u64 {
    if let Some(listen) = startup::grant(LISTEN) {
        return play_store(&Channel::from_raw(listen)) as u64;
    }
    let mut report = Report::new("files within", 0);
    if let Err(Broken) = report.holds(SWAPPED, client()) {
        return 1;
    }
    report.finish();
    0
}

/// Every name exists and every request succeeds.
fn play_store(listen: &Channel) -> Error {
    let mut stores = 0;
    loop {
        match listen.receive(FOREVER) {
            Ok(Message::Call { words, token, .. }) => {
                let directory = Kind::Directory as u64;
                let _ = token.reply(match words[0] {
                    ATTACH => {
                        stores += 1;
                        [0, 1, stores, 0]
                    }
                    FIND => [0, 7, 0, directory],
                    DESCRIBE => [0, 0, directory, 0],
                    _ => [0; 4],
                });
            }
            Ok(_) => {}
            Err(error) => return error,
        }
    }
}

fn client() -> Outcome {
    let failed = |_| "a call failed";
    let memory = startup::budget().memory(1).map_err(failed)?;
    let store = startup::channel(files::NAME);
    let answer = store.call_with(memory.into_raw(), [ATTACH, 0, 0, 0]);
    let ([status, ..], _) = answer.map_err(failed)?;
    let refused = status == Failure::Lost as u64;
    ensure(refused, "the client was not told of the new store")?;
    let [status, ..] = store.call([DESCRIBE, 0, 0, 0]).map_err(failed)?;
    let refused = status == Failure::NotAttached as u64;
    ensure(refused, "a request was carried out")
}
