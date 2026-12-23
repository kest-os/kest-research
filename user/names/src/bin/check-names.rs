//! Tests name lookup with a server that makes trouble, see `check-name-server`.
//! The tests on the host cover what an answer can say.
#![no_std]
#![no_main]

use core::net::Ipv4Addr;
use kest::inet::{self, Inet, NAME};
use kest::object::Channel;
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{now, startup};
use kest_names::{Failure, lookup};

kest::main!(main);

const SERVER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// Longer than any answer takes, in nanoseconds.
const PATIENCE: u64 = 10_000_000_000;
/// Shorter than the server needs to give up.
const MOMENT: u64 = 200_000_000;
/// How late a lookup may end on a busy computer.
const DELAY: u64 = 1_000_000_000;

const READY: &str = "the test can run";
const PARTS: &str = "a question and its answer can take many parts";
const CLOSED: &str = "a lookup leaves no connection behind";
const WHOLE: &str = "an answer that ends early or is too long is refused";
const TOLD: &str = "the reason is told if the server cannot be reached";
const DEADLINE: &str = "a lookup ends at its deadline, and not before";

fn main() -> u64 {
    let mut report = Report::new("names", 0);
    match run(&mut report) {
        Ok(()) => {
            report.finish();
            0
        }
        Err(Broken) => 1,
    }
}

fn run(report: &mut Report) -> Result<(), Broken> {
    let (space, budget) = (startup::space(), startup::budget());
    let service = Channel::from_raw(startup::require(NAME));
    let memory = report.still(READY, budget.memory(1).map_err(|_| "no memory"))?;
    let inet = Inet::new(service, &space, memory).map_err(|_| "no attachment");
    let inet = &mut report.still(READY, inet)?;
    report.holds(PARTS, found(inet))?;
    // The server has room for only one connection.
    report.holds(CLOSED, found(inet))?;
    report.holds(WHOLE, whole(inet))?;
    report.holds(TOLD, told(inet))?;
    report.holds(DEADLINE, deadline(inet))
}

/// Look up a name, and compare why that fails.
fn fails(inet: &mut Inet<'_>, server: Ipv4Addr, name: &str, reason: Failure) -> Outcome {
    match lookup(inet, server, name, now() + PATIENCE) {
        Ok(_) => Err("it found an address"),
        Err(failure) => ensure(failure == reason, "another reason was told"),
    }
}

fn found(inet: &mut Inet<'_>) -> Outcome {
    let addresses = lookup(inet, SERVER, "page.test", now() + PATIENCE);
    let addresses = addresses.map_err(|_| "there was no answer")?;
    let expected = [Ipv4Addr::new(10, 0, 2, 100)];
    ensure(*addresses == expected, "the address is wrong")
}

fn whole(inet: &mut Inet<'_>) -> Outcome {
    fails(inet, SERVER, "short.test", Failure::Damaged)?;
    fails(inet, SERVER, "long.test", Failure::TooLong)
}

fn told(inet: &mut Inet<'_>) -> Outcome {
    let reset = Failure::Inet(inet::Failure::Reset);
    fails(inet, SERVER, "reset.test", reset)?;
    let refused = Failure::Inet(inet::Failure::Refused);
    fails(inet, Ipv4Addr::new(10, 0, 2, 4), "page.test", refused)
}

fn deadline(inet: &mut Inet<'_>) -> Outcome {
    let end = now() + MOMENT;
    let result = lookup(inet, SERVER, "silent.test", end);
    ensure(now() >= end, "it ended early")?;
    ensure(now() < end + DELAY, "it ended late")?;
    let silent = Failure::Inet(inet::Failure::TimedOut);
    ensure(result.is_err_and(|it| it == silent), "it did not wait")?;
    // The server still has room for a connection.
    found(inet)
}
