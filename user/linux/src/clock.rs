//! Time as Linux programs write it.

use kest_linux::{Errno, Result};

const SECOND: u64 = 1_000_000_000;

const REALTIME: u64 = 0;
const PROCESS_CPU: u64 = 2;
/// Kest only knows how long all threads of all processes ran together.
const THREAD_CPU: u64 = 3;
/// The last of the others, which all count from the start of the machine.
const BOOT: u64 = 7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Clock {
    SinceBoot,
    Cpu,
}

/// Kest does not know the date. The clock that should tell it starts at
/// zero when the machine does.
pub fn named(clock: u64) -> Result<Clock> {
    match clock {
        PROCESS_CPU | THREAD_CPU => Ok(Clock::Cpu),
        REALTIME..=BOOT => Ok(Clock::SinceBoot),
        _ => Err(Errno::INVAL),
    }
}

pub fn split(nanoseconds: u64) -> [u64; 2] {
    [nanoseconds / SECOND, nanoseconds % SECOND]
}

pub fn join([seconds, nanoseconds]: [u64; 2]) -> Result<u64> {
    if nanoseconds >= SECOND || seconds > i64::MAX as u64 {
        return Err(Errno::INVAL);
    }
    Ok(seconds.saturating_mul(SECOND).saturating_add(nanoseconds))
}
