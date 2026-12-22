//! The fatal path: one best-effort report on the serial port, then halt.
//!
//! A panic and a kernel exception both end here. Whichever claims the reporter
//! first writes the only report. Anything that fails while that report is
//! being written halts silently, so a fault inside the fatal path can never
//! loop or interleave a second message.

use crate::arch::{cpus, halt, image, serial};
use core::panic::{Location, PanicInfo};
use core::sync::atomic::{AtomicU8, Ordering, compiler_fence};

/// How far boot has come. A fatal report names the phase it interrupted.
#[repr(u8)]
pub(crate) enum Phase {
    /// From the first instruction until the exception handlers are in place.
    Entry = 0,
    /// Reading the loader's handoff and preparing memory, on the loader's
    /// stack and page tables.
    Handoff = 1,
    /// After the switch, for as long as programs run.
    Ready = 2,
}

/// Marks the reporter as claimed. The exception stub swaps this value in
/// with a single atomic XCHG before reporting an exception in the kernel.
pub(crate) const REPORTING: u8 = 3;
pub(crate) static PHASE: AtomicU8 = AtomicU8::new(Phase::Entry as u8);

// The entry stub treats every value from `REPORTING` up as taken.
const _: () = assert!(REPORTING > Phase::Ready as u8);

pub(crate) fn enter(phase: Phase) {
    // Compiler fences stop reordering across this store, so a report names
    // the phase actually in progress.
    compiler_fence(Ordering::SeqCst);
    PHASE.store(phase as u8, Ordering::Relaxed);
    compiler_fence(Ordering::SeqCst);
}

/// Start the report. `previous` is the phase value the caller swapped out
/// when it claimed the reporter. If the reporter was already taken, halt.
/// Every other CPU halts as well.
pub(crate) fn begin(previous: u8) -> serial::Record {
    let phase: &[u8] = match previous {
        0 => b"entry",
        1 => b"handoff",
        2 => b"ready",
        _ => halt(),
    };
    cpus::stop_others();
    let mut line = serial::record();
    // Start on a fresh line in case the fault interrupted another record.
    line.bytes(b"\r\nkest: fatal build=");
    line.hex(&image::build_id());
    line.bytes(b" phase=");
    line.bytes(phase);
    line.bytes(b" ");
    line
}

/// What the CPU reported for one exception.
pub(crate) struct Exception {
    pub vector: u32,
    pub rip: Option<u64>,
    pub error: Option<u32>,
    /// Faulting virtual address for a page fault (from register CR2).
    pub address: Option<u64>,
}

impl Exception {
    pub(crate) fn describe(&self, line: &mut serial::Record) {
        line.bytes(b"exception vector=");
        line.decimal(self.vector.into());
        if let Some(rip) = self.rip {
            line.bytes(b" rip=");
            line.hex(&rip.to_be_bytes());
        }
        if let Some(error) = self.error {
            line.bytes(b" error=");
            line.hex(&error.to_be_bytes());
        }
        if let Some(address) = self.address {
            line.bytes(b" cr2=");
            line.hex(&address.to_be_bytes());
        }
    }
}

/// Write where a panic happened. The message itself is never printed: it
/// could run arbitrary formatting code inside the fatal path.
pub(crate) fn describe_panic(location: Option<&Location<'_>>, line: &mut serial::Record) {
    line.bytes(b"panic at ");
    let Some(site) = location else {
        line.bytes(b"unknown");
        return;
    };
    // Keep the useful end of a long path and never emit control characters.
    let file = site.file().as_bytes();
    for &byte in &file[file.len().saturating_sub(64)..] {
        line.bytes(&[if byte.is_ascii_graphic() { byte } else { b'?' }]);
    }
    line.bytes(b":");
    line.decimal(site.line().into());
    line.bytes(b":");
    line.decimal(site.column().into());
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    let mut line = begin(PHASE.swap(REPORTING, Ordering::AcqRel));
    describe_panic(info.location(), &mut line);
    line.finish();
    halt()
}
