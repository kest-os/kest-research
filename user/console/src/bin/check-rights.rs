//! Tests who may do what at the console.
//!
//! The shell starts one copy of this program in front, which waits for someone
//! to type. Another copy is a service, and with the argument `behind` one runs
//! in the background. Both of them may do less.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering};
use kest::console::{CHUNK, Console, NAME};
use kest::object::{Channel, Message, sleep};
use kest::startup::{self, LISTEN, Own};
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{Error, FOREVER, Result, println, thread};

kest::main!(main);

/// The name of the service.
const SERVICE: &str = "rights";
/// Time for the console to refuse a request.
const MOMENT: u64 = 100_000_000;

const READING: &str = "only the program in front can read what is typed";
const CTRL_C: &str = "only the main program can wait for Ctrl-C";

fn main() -> u64 {
    if let Some(listen) = startup::grant(LISTEN) {
        return serve(&Channel::from_raw(listen)) as u64;
    }
    if startup::arguments() == b"behind" {
        return u64::from(matches!(check_behind(), Err(Broken)));
    }
    u64::from(matches!(check(), Err(Broken)))
}

/// Tell the caller whether this service was refused to read and to wait.
fn serve(listen: &Channel) -> Error {
    loop {
        match listen.receive(FOREVER) {
            Ok(Message::Call { token, .. }) => {
                let refused = [refused(read), refused(wait)];
                let [read, wait] = refused.map(u64::from);
                let _ = token.reply([read, wait, 0, 0]);
            }
            Ok(_) => {}
            Err(error) => return error,
        }
    }
}

fn console() -> Own<Console> {
    Own::new(Console::new(Channel::from_raw(startup::require(NAME))))
}

/// Whether the console refused the last request of a second thread.
static REFUSED: AtomicBool = AtomicBool::new(false);

extern "C" fn read(_: u64) -> ! {
    note(console().read(&mut [0; CHUNK]))
}

extern "C" fn wait(_: u64) -> ! {
    note(console().interrupt())
}

fn note<T>(answer: Result<T>) -> ! {
    let refused = matches!(answer, Err(Error::Denied));
    REFUSED.store(refused, Ordering::Relaxed);
    kest::end_thread()
}

/// Let a second thread ask. If the console does not refuse, the thread may
/// wait for ever.
fn refused(ask: extern "C" fn(u64) -> !) -> bool {
    REFUSED.store(false, Ordering::Relaxed);
    let (space, budget) = (startup::space(), startup::budget());
    let asking = thread::spawn(&space, &budget, ask, 0);
    let (Ok(asking), Ok(timer)) = (asking, budget.channel()) else {
        return false;
    };
    sleep(&timer, MOMENT);
    // It has already ended if it was refused.
    let _ = asking.destroy();
    REFUSED.load(Ordering::Relaxed)
}

/// Say nothing unless a promise is broken, because the copy in front reports.
fn check_behind() -> core::result::Result<(), Broken> {
    let report = Report::new("console", 0);
    let read = ensure(refused(read), "one in the background could read");
    report.still(READING, read)?;
    let wait = ensure(refused(wait), "one in the background could wait");
    report.still(CTRL_C, wait)
}

fn check() -> core::result::Result<(), Broken> {
    let mut report = Report::new("console", 0);
    println!("Type a letter.");
    let mut typed = [0; CHUNK];
    let count = console().read(&mut typed);
    let service = startup::channel(SERVICE).call([0; 4]);
    let service = service.map_err(|_| "the service does not answer");
    let [service_read, service_wait, ..] = report.still(READING, service)?;

    let read: Outcome = match count {
        Ok(count) if typed[..count].starts_with(b"x") => {
            ensure(service_read == 1, "a service could read")
        }
        Ok(_) => Err("something else arrived"),
        Err(_) => Err("the program in front was refused"),
    };
    report.holds(READING, read)?;
    let waited = ensure(service_wait == 1, "a service could wait");
    let waited = waited.and_then(|()| ensure(refused(wait), "a program could wait"));
    report.holds(CTRL_C, waited)?;
    report.finish();
    Ok(())
}
