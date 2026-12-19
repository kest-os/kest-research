//! Prepare a private address space and hold it through a program's exit.

use super::{Frames, bundle_byte};
use crate::arch;
use core::iter::repeat_n;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::paging::user::{CODE_SLOT, Plan, STACK_SLOT, Table};
use kest_kernel_core::paging::{self, ENTRIES};
use kest_kernel_core::program::Reservation;
use kest_kernel_core::reject::Reject;

/// Only a completed readback makes the private root available.
#[must_use = "the prepared address space owns its private frames"]
pub(crate) struct Prepared(Reservation);

impl Prepared {
    pub(crate) fn root(&self) -> u64 {
        self.0.frames[Table::Root.slot()].address()
    }

    pub(crate) fn run(self, frames: &mut Frames<'_>) -> u32 {
        let kernel = frames.kernel.address(paging::Table::Root);
        // SAFETY: Only the boot CPU runs here, after the switch with
        // interrupts masked. Preparation verified every private frame and
        // the supervisor link to the kernel. We hold all six throughout.
        let value = unsafe { arch::run_program(self.root()) };
        // With global pages and PCID disabled, reloading the kernel root
        // also discards the CPU's cached program translations.
        arch::assert_switched(kernel);
        frames.release_program(self.0);
        value
    }
}

impl Frames<'_> {
    pub(crate) fn prepare(&mut self, mut reservation: Reservation) -> Result<Prepared, Reject> {
        if self.populate(&mut reservation) {
            Ok(Prepared(reservation))
        } else {
            // No private root was installed. Every temporary mapping has
            // ended, including the one that failed its comparison.
            self.release_program(reservation);
            Err(Reject::ProgramSpace)
        }
    }

    fn populate(&mut self, reservation: &mut Reservation) -> bool {
        let Reservation { program, frames } = reservation;
        let Ok(plan) = Plan::new(self.kernel, frames.each_ref().map(Frame::address)) else {
            // Contradictory ownership makes even a release unsafe.
            panic!("invalid backing for a program");
        };
        let code = || program.words(bundle_byte);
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
