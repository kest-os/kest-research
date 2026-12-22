//! Tests that whoever waits for the console hears only what happened.
//!
//! Nobody types and nobody presses Ctrl-C, so every wait must go on or be
//! refused. No refusal may look like input.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU64, Ordering};
use kest::console::{CHUNK, Console, NAME};
use kest::object::{Channel, sleep};
use kest::startup::Own;
use kest::{Error, Result, println, startup, thread};

kest::main!(main);

/// More than the driver has room for.
const CROWD: usize = 12;
/// Time for every thread to ask and hear the answer.
const MOMENT: u64 = 100_000_000;

/// How many waits ended as if something had happened.
static HEARD: AtomicU64 = AtomicU64::new(0);
/// How many were refused because there was no room.
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn wait(ask: impl Fn(&Console) -> Result<()>) -> ! {
    let console = Own::new(Console::new(Channel::from_raw(startup::require(NAME))));
    loop {
        match ask(&console) {
            Err(Error::Lost) => continue,
            Err(_) => REFUSED.fetch_add(1, Ordering::Relaxed),
            Ok(()) => HEARD.fetch_add(1, Ordering::Relaxed),
        };
        kest::end_thread()
    }
}

extern "C" fn read(_: u64) -> ! {
    wait(|console| console.read(&mut [0; CHUNK]).map(|_| ()))
}

extern "C" fn interrupt(_: u64) -> ! {
    wait(Console::interrupt)
}

type Outcome = core::result::Result<(), &'static str>;

fn main() -> u64 {
    for (what, waiting) in [
        ("read", read as extern "C" fn(u64) -> !),
        ("wait for Ctrl-C", interrupt),
    ] {
        if let Err(problem) = check(waiting) {
            println!("console: to {what}: {problem}");
            return 1;
        }
    }
    println!("console: nobody heard what did not happen");
    0
}

fn check(waiting: extern "C" fn(u64) -> !) -> Outcome {
    gather(CROWD, waiting)?;
    // The driver cannot know that they have ended.
    REFUSED.store(0, Ordering::Relaxed);
    gather(1, waiting)?;
    if REFUSED.load(Ordering::Relaxed) != 0 {
        return Err("those who have ended leave no room");
    }
    Ok(())
}

/// Let `count` threads wait for a moment and end them.
fn gather(count: usize, waiting: extern "C" fn(u64) -> !) -> Outcome {
    let own = startup::budget();
    let timer = own.channel().map_err(|_| "no timer")?;
    let mut threads = [const { None }; CROWD];
    for slot in &mut threads[..count] {
        let thread = thread::spawn(&startup::space(), &own, waiting, 0);
        *slot = Some(thread.map_err(|_| "no thread")?);
    }
    sleep(&timer, MOMENT);
    for thread in threads.into_iter().flatten() {
        // One that was refused has ended by itself.
        let _ = thread.destroy();
    }
    if HEARD.load(Ordering::Relaxed) != 0 {
        return Err("a refusal looked like an answer");
    }
    Ok(())
}
