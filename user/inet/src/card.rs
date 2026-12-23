//! The network card, for a program that must never wait for it.
//!
//! The driver answers a receive when a frame arrives, which can take for ever.
//! So a second thread asks, and it reports with a signal. [`kest::input`]
//! reads the console in the same way.

use crate::wire::{Frame, LONGEST};
use core::sync::atomic::{AtomicU64, Ordering};
use kest::net::{self, Description, Failure, NAME, Net, Result};
use kest::object::{Budget, Channel, Memory, Message, Space};
use kest::startup;
use kest::{FOREVER, PAGE, rights, thread};

/// The signal that a frame has arrived, or that receiving failed.
pub const ARRIVED: u64 = 1;

/// The driver uses one page of memory for each direction.
const RECEIVING: usize = 0;
const SENDING: usize = PAGE as usize;
const PAGES: u64 = 2;
const _: () = assert!(LONGEST <= PAGE as usize);

/// The receiving thread's two handles.
static WANTED: AtomicU64 = AtomicU64::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);
/// How receiving failed or, if this is zero, how long the frame is. Only one
/// side uses these and the first page at a time: the channels hand them back
/// and forth.
static FAILURE: AtomicU64 = AtomicU64::new(0);
static LENGTH: AtomicU64 = AtomicU64::new(0);

pub struct Card<'a> {
    net: Net<'a>,
    memory: Memory,
    wanted: Channel,
    /// The thread is receiving.
    busy: bool,
}

impl<'a> Card<'a> {
    /// Use the card that this program was given. The thread sends [`ARRIVED`]
    /// to `events`. A program can only have one such thread.
    pub fn new(space: &'a Space, budget: &Budget, events: &Channel) -> Result<Self> {
        let memory = budget.memory(PAGES)?;
        let service = Channel::from_raw(startup::require(NAME));
        let net = Net::new(service, space, &memory)?;
        let wanted = budget.channel()?;
        let hear = wanted.duplicate(rights::RECEIVE)?;
        let tell = events.duplicate(rights::SIGNAL)?;
        WANTED.store(hear.into_raw(), Ordering::Relaxed);
        EVENTS.store(tell.into_raw(), Ordering::Relaxed);
        thread::spawn(space, budget, receive, 0)?;
        Ok(Self {
            net,
            memory,
            wanted,
            busy: false,
        })
    }

    pub fn describe(&self) -> Result<Description> {
        self.net.describe()
    }

    /// Wait for the next frame, unless that has already begun.
    pub fn want(&mut self) {
        if !self.busy {
            self.busy = self.wanted.signal(1).is_ok();
        }
    }

    /// The frame that arrived with the signal. There is none if the driver was
    /// replaced, but the next one is told where to put frames. If another
    /// program has taken the card, this fails with [`Failure::Replaced`].
    pub fn take<'b>(&mut self, frame: &'b mut [u8; LONGEST]) -> Result<Option<&'b [u8]>> {
        self.busy = false;
        match Failure::from_word(FAILURE.load(Ordering::Acquire)) {
            None => {
                let frame = &mut frame[..LENGTH.load(Ordering::Acquire) as usize];
                self.net.memory.copy_out(RECEIVING, frame);
                Ok(Some(frame))
            }
            Some(Failure::Lost | Failure::NotAttached) => {
                self.net.attach_again(&self.memory)?;
                Ok(None)
            }
            Some(failure) => Err(failure),
        }
    }

    /// Take the card back from another program.
    pub fn take_back(&self) -> Result<()> {
        self.net.attach(&self.memory)
    }

    /// Send a frame. If the card has no room or no driver, the frame is lost,
    /// which can happen to it anywhere on its way.
    pub fn send(&self, frame: &Frame) {
        let bytes = frame.bytes();
        self.net.memory.copy_in(SENDING, bytes);
        let _ = self.net.send(SENDING, bytes.len());
    }
}

extern "C" fn receive(_: u64) -> ! {
    let wanted = Channel::from_raw(WANTED.load(Ordering::Relaxed));
    let events = Channel::from_raw(EVENTS.load(Ordering::Relaxed));
    let service = startup::channel(NAME);
    while let Ok(message) = wanted.receive(FOREVER) {
        if !matches!(message, Message::Signal(_)) {
            continue;
        }
        let (failure, length) = loop {
            match net::receive(&service, RECEIVING, LONGEST) {
                Ok(length) => break (0, length),
                // The driver has dropped a frame that is too long.
                Err(Failure::Invalid) => {}
                Err(failure) => break (failure as u64, 0),
            }
        };
        FAILURE.store(failure, Ordering::Release);
        LENGTH.store(length as u64, Ordering::Release);
        let _ = events.signal(ARRIVED);
    }
    kest::end_thread()
}
