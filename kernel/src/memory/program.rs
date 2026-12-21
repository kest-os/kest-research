//! Prepare a private address space and hold it until the program stops.

use super::Frames;
use crate::arch;
use core::iter::repeat_n;
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::frames::Frame;
use kest_kernel_core::output::{Accepted, Output};
use kest_kernel_core::paging::ENTRIES;
use kest_kernel_core::paging::user::{CODE_SLOT, Plan, STACK_SLOT, Table};
use kest_kernel_core::program::{FRAME_LIMIT, Outcome, Program, Refusal, Reservation};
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
        let root = self.root();
        let grant = self.0.program.output();
        let (outcome, reclaimed, output) = self
            .start(NonZeroU8::MIN, grant)
            .turn(frames, inspect)
            .break_value()
            .expect("a single turn must end the program");
        if let Some(accepted) = output {
            crate::report_output(root, accepted.bytes());
        }
        (outcome, reclaimed)
    }
}

/// A wait can keep the owner alive only while the program is eligible
/// to resume. Cancellation and budget exhaustion release it immediately.
type Dispatch = ControlFlow<(Result<Outcome, Wait>, u32, Option<Accepted>), (Wait, Runnable)>;

impl Runnable {
    fn enter(&mut self, role: Role<'_>) -> Result<Outcome, Wait> {
        // SAFETY: The boot CPU owns the verified frames with interrupts
        // masked. The context and grants stay with this launch across
        // waits. A copied reply changes only the designated result registers.
        unsafe {
            arch::run_program(
                self.prepared.root(),
                &mut self.context,
                &mut self.output,
                role,
            )
        }
    }

    /// Only the inspector can hold this read grant. Map the frozen
    /// frame on each request and remove it before resuming user mode.
    pub(super) fn inspect_result(
        mut self,
        frames: &mut Frames<'_>,
        frame: &Frame,
        len: usize,
    ) -> (Outcome, u32) {
        frames.assert_program_charged(&self.prepared.0);
        let mut read = |offset| {
            frames.assert_program_inactive();
            frames.inspect(frame, |word| {
                kest_kernel_core::dispatch::snapshot(0..len, offset, |i| {
                    word(i / 8).to_le_bytes()[i % 8]
                })
            })
        };
        let Ok(outcome) = self.enter(Role::Inspector(&mut read)) else {
            unreachable!("inspection cannot wait")
        };
        let (count, output) = self.release(frames);
        assert!(output.is_none());
        (outcome, count)
    }

    /// Each suspension keeps its original context, root and charge.
    /// A final return consumes the only way to resume this program.
    pub(crate) fn dispatch(
        mut self,
        frames: &mut Frames<'_>,
        role: Role<'_>,
        reply: Option<u64>,
        inspect: impl FnOnce(&mut Frames<'_>, &Reservation, Outcome),
    ) -> Dispatch {
        if let Some(value) = reply {
            self.context.reply(value);
        }
        // A peer may have released frames since the last dispatch.
        frames.assert_program_charged(&self.prepared.0);
        let result = self.enter(role);
        frames.assert_program_inactive();
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(reason @ (Wait::Cancelled | Wait::Exhausted)) => {
                let (count, output) = self.release(frames);
                return ControlFlow::Break((Err(reason), count, output));
            }
            Err(wait) => return ControlFlow::Continue((wait, self)),
        };
        if let Some(left) = outcome.turns_left(self.remaining()) {
            self.turns = left;
            return ControlFlow::Continue((Wait::Paused, self));
        }
        inspect(frames, &self.prepared.0, outcome);
        let (reclaimed, output) = self.release(frames);
        ControlFlow::Break((Ok(outcome), reclaimed, output))
    }

    pub(crate) fn release(self, frames: &mut Frames<'_>) -> (u32, Option<Accepted>) {
        let output = self.output.finish();
        (frames.release_program(self.prepared.0), output)
    }

    pub(crate) fn remaining(&self) -> NonZeroU8 {
        self.turns
    }

    /// Inspect the inactive frames only on permanent stop, just before
    /// release. A pause keeps the original reservation intact.
    pub(crate) fn turn(
        self,
        frames: &mut Frames<'_>,
        inspect: impl FnOnce(&mut Frames<'_>, &Reservation, Outcome),
    ) -> ControlFlow<(Outcome, u32, Option<Accepted>), Self> {
        // Only a validated session entry can carry a snapshot. The
        // binding follows this reservation, never the reusable root.
        let read = frames.bundle_reader();
        let role = match self.prepared.0.program.input() {
            Some(range) => Role::Snapshot(range, &read),
            None => Role::Ordinary,
        };
        match self.dispatch(frames, role, None, inspect) {
            ControlFlow::Break((Ok(outcome), count, output)) => {
                ControlFlow::Break((outcome, count, output))
            }
            ControlFlow::Continue((Wait::Paused, program)) => ControlFlow::Continue(program),
            _ => unreachable!("an ordinary program cannot wait"),
        }
    }
}

impl Frames<'_> {
    pub(crate) fn prepare(&mut self, reservation: Reservation) -> Result<Prepared, Reject> {
        self.prepare_with(reservation, self.bundle_reader())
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

/// Give every inline program the same reader type so the image needs
/// only one copy of the code that prepares and verifies its frames.
pub(crate) fn kex1(code: &[u8]) -> impl Fn(usize) -> u8 + Copy + '_ {
    move |offset| {
        if offset < 4 {
            b"KEX1"[offset]
        } else if offset < 8 {
            (code.len() as u32).to_le_bytes()[offset - 4]
        } else {
            code[offset - 8]
        }
    }
}

pub(crate) fn prepare_inline(
    frames: &mut Frames<'_>,
    code: &[u8],
) -> Result<Prepared, &'static str> {
    let reservation = reserve_inline(frames, code)?;
    Ok(frames
        .prepare_with(reservation, kex1(code))
        .unwrap_or_else(|reason| crate::reject::report(reason)))
}

pub(crate) fn reserve_inline(
    frames: &mut Frames<'_>,
    code: &[u8],
) -> Result<Reservation, &'static str> {
    let Ok(program) = Program::parse(8 + code.len(), kex1(code)) else {
        return Err("invalid inline program");
    };
    frames.reserve(program, FRAME_LIMIT).map_err(Refusal::name)
}
