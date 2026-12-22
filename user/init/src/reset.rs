//! Stopping PCI functions without waiting for it.
//!
//! The PCI service is supervised like any other. If this program's first
//! thread waited for an answer, it could not hear that the service has
//! ended. A second thread asks instead and signals the outcome.

use crate::SERVICES;
use core::sync::atomic::{AtomicU64, Ordering};
use kest::object::{Budget, Channel, Message, Space};
use kest::{FOREVER, Result, pci, rights, thread};

/// The function that each service drives.
static FUNCTIONS: [AtomicU64; SERVICES] = [const { AtomicU64::new(0) }; SERVICES];
/// Handle values for the second thread.
static PCI: AtomicU64 = AtomicU64::new(0);
static OUTCOME: AtomicU64 = AtomicU64::new(0);

/// The signals that the first thread receives for the service at `index`.
pub const fn stopped(index: usize) -> u64 {
    1 << index
}
pub const fn failed(index: usize) -> u64 {
    1 << (index + SERVICES)
}

pub struct Resets(Channel);

extern "C" fn work(requests: u64) -> ! {
    let requests = Channel::from_raw(requests);
    let pci = Channel::from_raw(PCI.load(Ordering::Relaxed));
    let outcome = Channel::from_raw(OUTCOME.load(Ordering::Relaxed));
    while let Ok(message) = requests.receive(FOREVER) {
        let Message::Signal(wanted) = message else {
            continue;
        };
        for (index, function) in FUNCTIONS.iter().enumerate() {
            if wanted & stopped(index) != 0 {
                let result = pci::reset(&pci, function.load(Ordering::Acquire));
                let bit = if result.is_ok() { stopped } else { failed };
                let _ = outcome.signal(bit(index));
            }
        }
    }
    kest::end_thread()
}

impl Resets {
    /// Start the thread. It signals `supervisor`.
    pub fn new(
        space: &Space,
        budget: &Budget,
        pci: &Channel,
        supervisor: &Channel,
    ) -> Result<Self> {
        let requests = budget.channel()?;
        PCI.store(pci.duplicate(rights::CALL)?.into_raw(), Ordering::Relaxed);
        let outcome = supervisor.duplicate(rights::SIGNAL)?;
        OUTCOME.store(outcome.into_raw(), Ordering::Relaxed);
        let receiver = requests.duplicate(rights::RECEIVE)?.into_raw();
        thread::spawn(space, budget, work, receiver)?;
        Ok(Self(requests))
    }

    /// Stop the function of the service at `index`.
    pub fn request(&self, index: usize, function: u64) {
        FUNCTIONS[index].store(function, Ordering::Release);
        let _ = self.0.signal(stopped(index));
    }
}
