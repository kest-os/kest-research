//! Prepare a private address space and hold it until the program stops.

use super::{Frames, bundle_byte};
use crate::arch;
use core::iter::repeat_n;
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::output::{Accepted, Output};
use kest_kernel_core::paging::ENTRIES;
use kest_kernel_core::paging::user::{CODE_SLOT, Plan, STACK_SLOT, Table};
use kest_kernel_core::program::{Outcome, Reservation};
use kest_kernel_core::reject::Reject;

/// Only a completed readback makes the private root available.
#[must_use = "the prepared address space owns its private frames"]
pub(crate) struct Prepared(Reservation);

/// The only way to resume is to keep the context, budget and all six
/// frames together. A completed turn returns this owner only on pause.
#[must_use = "the runnable program owns its private frames"]
pub(crate) struct Runnable {
    prepared: Prepared,
    context: arch::Context,
    turns: NonZeroU8,
    output: Output,
}

impl Prepared {
    pub(crate) fn root(&self) -> u64 {
        self.0.frames[Table::Root.slot()].address()
    }

    pub(crate) fn start(self, turns: NonZeroU8, output: Output) -> Runnable {
        Runnable {
            prepared: self,
            context: arch::Context::INITIAL,
            turns,
            output,
        }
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
        let (outcome, reclaimed, output) = self
            .start(NonZeroU8::MIN, Output::default())
            .turn(frames, inspect)
            .break_value()
            .expect("a single turn must end the program");
        assert!(output.is_none());
        (outcome, reclaimed)
    }
}

impl Runnable {
    pub(crate) fn remaining(&self) -> NonZeroU8 {
        self.turns
    }

    /// Inspect the inactive frames only on permanent stop, just before
    /// release. A pause keeps the original reservation intact.
    pub(crate) fn turn(
        mut self,
        frames: &mut Frames<'_>,
        inspect: impl FnOnce(&mut Frames<'_>, &Reservation, Outcome),
    ) -> ControlFlow<(Outcome, u32, Option<Accepted>), Self> {
        // Another program may have run and released its frames since
        // preparation. Check every claim before loading the private root.
        frames.assert_program_charged(&self.prepared.0);
        // SAFETY: Only the boot CPU runs here, after the switch with
        // interrupts masked. Preparation verified every private frame and
        // the supervisor link to the kernel. We hold all six throughout.
        // The context and output belong to this program across all turns.
        let outcome =
            unsafe { arch::run_program(self.prepared.root(), &mut self.context, &mut self.output) };
        frames.assert_program_inactive();
        if let Some(left) = outcome.turns_left(self.remaining()) {
            self.turns = left;
            return ControlFlow::Continue(self);
        }
        let output = self.output.finish();
        inspect(frames, &self.prepared.0, outcome);
        ControlFlow::Break((outcome, frames.release_program(self.prepared.0), output))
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
