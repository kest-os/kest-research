//! Reading the console without waiting for it.
//!
//! A read waits until someone types. So that the rest of the program goes on,
//! a second thread does it and reports with a signal.

use crate::console::{CHUNK, Console, NAME, pack, unpack};
use crate::object::{Budget, Channel, Message, Space};
use crate::startup::{self, Own};
use crate::{Error, FOREVER, Result, rights, thread};
use core::sync::atomic::{AtomicU64, Ordering};

/// The signal that something was typed, or that the console is gone.
pub const ARRIVED: u64 = 1;

/// The reading thread's two handles.
static WANTED: AtomicU64 = AtomicU64::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);
/// What it read. Only one side uses these at a time: the channels hand them
/// back and forth.
static LENGTH: AtomicU64 = AtomicU64::new(0);
static BYTES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub struct Input {
    wanted: Channel,
    /// The thread is reading.
    busy: bool,
}

impl Input {
    /// Start the thread. It sends [`ARRIVED`] to `events`. A program can only
    /// have one such thread.
    pub fn start(space: &Space, budget: &Budget, events: &Channel) -> Result<Self> {
        let wanted = budget.channel()?;
        let hear = wanted.duplicate(rights::RECEIVE)?;
        let tell = events.duplicate(rights::SIGNAL)?;
        WANTED.store(hear.into_raw(), Ordering::Relaxed);
        EVENTS.store(tell.into_raw(), Ordering::Relaxed);
        thread::spawn(space, budget, read, 0)?;
        Ok(Self {
            wanted,
            busy: false,
        })
    }

    /// Ask for more, unless that has already been done.
    pub fn want(&mut self) {
        if !self.busy {
            self.busy = self.wanted.signal(1).is_ok();
        }
    }

    /// What arrived with the signal. Nothing means that no more will.
    pub fn take(&mut self) -> ([u8; CHUNK], usize) {
        self.busy = false;
        let words = BYTES.each_ref().map(|word| word.load(Ordering::Acquire));
        (unpack(words), LENGTH.load(Ordering::Acquire) as usize)
    }
}

extern "C" fn read(_: u64) -> ! {
    let wanted = Channel::from_raw(WANTED.load(Ordering::Relaxed));
    let events = Channel::from_raw(EVENTS.load(Ordering::Relaxed));
    let console: Own<Console> = Own::new(Console::new(Channel::from_raw(startup::require(NAME))));
    while let Ok(message) = wanted.receive(FOREVER) {
        if !matches!(message, Message::Signal(_)) {
            continue;
        }
        let mut bytes = [0; CHUNK];
        let length = loop {
            match console.read(&mut bytes) {
                Ok(length) => break length,
                // The driver was replaced or needs room.
                Err(Error::Lost | Error::Limit) => {}
                Err(_) => break 0,
            }
        };
        for (word, value) in BYTES.iter().zip(pack(&bytes)) {
            word.store(value, Ordering::Release);
        }
        LENGTH.store(length as u64, Ordering::Release);
        let _ = events.signal(ARRIVED);
    }
    crate::end_thread()
}
