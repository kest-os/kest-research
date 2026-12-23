//! Tests that a service can tell the programs apart that the shell starts.
//!
//! One copy of this program is a service that tells its callers their badges.
//! The shell starts the others. One of them only visits the service, so that
//! the next one can compare its own badge with that of an earlier program.
#![no_std]
#![no_main]

use kest::object::{Channel, Message};
use kest::startup::{self, LISTEN};
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{Error, FOREVER, system};

kest::main!(main);

/// The name of the service.
const NAME: &str = "clients";
/// The argument of the program that only visits.
const VISIT: &[u8] = b"visit";

const OWN: &str = "each program has a badge of its own";
const APART: &str = "no program has a badge that init gives to services";

fn main() -> u64 {
    if let Some(listen) = startup::grant(LISTEN) {
        return serve(&Channel::from_raw(listen)) as u64;
    }
    let answer = startup::channel(NAME).call([0; 4]);
    if startup::arguments() == VISIT {
        return u64::from(answer.is_err());
    }
    let answer = answer.map_err(|_| "the service does not answer");
    u64::from(matches!(check(answer), Err(Broken)))
}

/// Answer with the badges of this caller and of the one before it.
fn serve(listen: &Channel) -> Error {
    let mut last = 0;
    loop {
        match listen.receive(FOREVER) {
            Ok(Message::Call { badge, token, .. }) => {
                let _ = token.reply([badge, last, 0, 0]);
                last = badge;
            }
            Ok(_) => {}
            Err(error) => return error,
        }
    }
}

fn check(answer: Outcome<[u64; 4]>) -> Result<(), Broken> {
    let mut report = Report::new(NAME, 0);
    let [own, last, ..] = report.still(OWN, answer)?;
    report.holds(OWN, ensure(own != last, "two programs have the same badge"))?;
    let apart = own >= system::FIRST_BADGE;
    report.holds(APART, ensure(apart, "a service could have the same badge"))?;
    report.finish();
    Ok(())
}
