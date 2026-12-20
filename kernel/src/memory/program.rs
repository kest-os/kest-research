//! Prepare a private address space and hold it until the program stops.

use super::{Frames, bundle_byte};
use crate::arch;
use core::iter::repeat_n;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::paging::ENTRIES;
use kest_kernel_core::paging::user::{CODE_SLOT, Plan, STACK_SLOT, Table};
use kest_kernel_core::program::{Outcome, Reservation};
use kest_kernel_core::reject::Reject;

/// Only a completed readback makes the private root available.
#[must_use = "the prepared address space owns its private frames"]
pub(crate) struct Prepared(Reservation);

impl Prepared {
    pub(crate) fn root(&self) -> u64 {
        self.0.frames[Table::Root.slot()].address()
    }

    /// Return the program's result and the number of frames reclaimed.
    pub(crate) fn run(self, frames: &mut Frames<'_>) -> (Outcome, u32) {
        self.run_then(frames, |_, _, _| {})
    }

    /// Run the program, inspect its inactive frames while still owned, then
    /// apply the standard release checks and reclaim every private frame.
    pub(crate) fn run_then(
        self,
        frames: &mut Frames<'_>,
        inspect: impl FnOnce(&mut Frames<'_>, &Reservation, Outcome),
    ) -> (Outcome, u32) {
        // Another program may have run and released its frames since
        // preparation. Check every claim before loading the private root.
        frames.assert_program_charged(&self.0);
        // SAFETY: Only the boot CPU runs here, after the switch with
        // interrupts masked. Preparation verified every private frame and
        // the supervisor link to the kernel. We hold all six throughout.
        let outcome = unsafe { arch::run_program(self.root()) };
        frames.assert_program_inactive();
        inspect(frames, &self.0, outcome);
        (outcome, frames.release_program(self.0))
    }
}

impl Frames<'_> {
    pub(crate) fn prepare(&mut self, reservation: Reservation) -> Result<Prepared, Reject> {
        self.prepare_with(reservation, bundle_byte)
    }

    pub(crate) fn prepare_with(
        &mut self,
        mut reservation: Reservation,
        read: impl Fn(usize) -> u8,
    ) -> Result<Prepared, Reject> {
        if self.populate(&mut reservation, read) {
            Ok(Prepared(reservation))
        } else {
            // No private root was installed. Every temporary mapping has
            // ended, including the one that failed its comparison.
            self.release_program(reservation);
            Err(Reject::ProgramSpace)
        }
    }

    fn populate(&mut self, reservation: &mut Reservation, read: impl Fn(usize) -> u8) -> bool {
        let Reservation { program, frames } = reservation;
        let Ok(plan) = Plan::new(self.kernel, frames.each_ref().map(Frame::address)) else {
            // Contradictory ownership makes even a release unsafe.
            panic!("invalid backing for a program");
        };
        let code = || program.words(&read);
        self.write(&mut frames[CODE_SLOT], code());
        for table in Table::BUILD_ORDER {
            self.write(&mut frames[table.slot()], plan.entries(table));
        }

        // Finish every write before checking any frame. A later write
        // must not be able to spoil an earlier successful readback.
        self.matches(&frames[CODE_SLOT], code())
            && self.matches(&frames[STACK_SLOT], repeat_n(0, ENTRIES))
            && Table::BUILD_ORDER
                .into_iter()
                .all(|table| self.matches(&frames[table.slot()], plan.entries(table)))
    }
}
